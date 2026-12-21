use anyhow::{Context, Result, bail};
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

// allows tests and users to redirect the binary install directory; xdg has no
// standard variable for an executable home, so ~/.local/bin is the default.
const ENV_BIN_DIR: &str = "REAP_BIN_DIR";
const ENV_STATE_DIR: &str = "REAP_STATE_DIR";
const ENV_DATA_DIR: &str = "REAP_DATA_DIR";
const ENV_ALLOW_LOOPBACK: &str = "REAP_ALLOW_LOOPBACK";

#[derive(Default, Clone)]
pub struct Overrides {
    pub state_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub allow_loopback: bool,
}

static OVERRIDES: OnceLock<Overrides> = OnceLock::new();

pub fn init(overrides: Overrides) {
    let _ = OVERRIDES.set(overrides);
}

fn overrides() -> &'static Overrides {
    static DEFAULT: Overrides = Overrides {
        state_dir: None,
        data_dir: None,
        allow_loopback: false,
    };
    OVERRIDES.get().unwrap_or(&DEFAULT)
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

// resolve an xdg base dir, honoring its environment override when non-empty.
fn xdg_dir(var: &str, default_suffix: &str) -> Result<PathBuf> {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Ok(home()?.join(default_suffix)),
    }
}

fn non_empty_env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn state_override() -> Option<PathBuf> {
    overrides()
        .state_dir
        .clone()
        .or_else(|| non_empty_env_path(ENV_STATE_DIR))
        .map(crate::util::expand_tilde)
}

fn data_override() -> Option<PathBuf> {
    overrides()
        .data_dir
        .clone()
        .or_else(|| non_empty_env_path(ENV_DATA_DIR))
        .map(crate::util::expand_tilde)
}

pub fn state_dir() -> Result<PathBuf> {
    if let Some(dir) = state_override() {
        return Ok(dir);
    }
    Ok(xdg_dir("XDG_STATE_HOME", ".local/state")?.join("reap"))
}

pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = data_override() {
        return Ok(dir);
    }
    xdg_dir("XDG_DATA_HOME", ".local/share")
}

pub fn state_file() -> Result<PathBuf> {
    Ok(state_dir()?.join("state.json"))
}

pub fn bin_dir() -> Result<PathBuf> {
    match std::env::var_os(ENV_BIN_DIR) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Ok(home()?.join(".local/bin")),
    }
}

pub fn applications_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("applications"))
}

// launcher icons are copied here and referenced by absolute path.
pub fn icons_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("icons/reap"))
}

// multi-resource archive bundles live here, symlinked from their install dest.
pub fn bundles_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("reap/bundles"))
}

fn allow_loopback() -> bool {
    if overrides().allow_loopback {
        return true;
    }
    std::env::var(ENV_ALLOW_LOOPBACK)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

// read the real user's home directory from /etc/passwd via /proc/self/status
// effective uid so we can detect tests that override HOME while inheriting the
// host shell's XDG_STATE_HOME / XDG_DATA_HOME without adding libc.
fn passwd_home() -> Option<PathBuf> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let uid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|rest| {
            let mut cols = rest.split_whitespace();
            let real = cols.next()?;
            Some(cols.next().unwrap_or(real))
        })?;
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let _name = fields.next()?;
        let _pw = fields.next()?;
        let puid = fields.next()?;
        let _gid = fields.next()?;
        let _gecos = fields.next()?;
        let dir = fields.next()?;
        (puid == uid && !dir.is_empty()).then(|| PathBuf::from(dir))
    })
}

// prevent external test harnesses from leaking ephemeral installs into the
// real user's state db or xdg data tree:
// 1. refuse inherited XDG_STATE_HOME / XDG_DATA_HOME pointing into passwd_home
//    when HOME has been redirected elsewhere (unless --state-dir/--data-dir or
//    REAP_STATE_DIR/REAP_DATA_DIR explicitly overrides it).
// 2. refuse recording loopback URLs in the default state db unless
//    --allow-loopback or a non-default state dir is used.
// 3. refuse recording a temp-dir install destination in the default state db.
pub fn guard_write(dest: Option<&Path>, urls: &[&str]) -> Result<()> {
    let home_dir = home()?;
    let state = state_dir()?;
    let data = data_dir()?;
    let real_home = passwd_home();
    let state_explicit = state_override().is_some();
    let data_explicit = data_override().is_some();
    let temp_dir = std::env::temp_dir();
    check_write_guards(WriteGuardCtx {
        home: &home_dir,
        passwd_home: real_home.as_deref(),
        state_dir: &state,
        data_dir: &data,
        state_explicit,
        data_explicit,
        allow_loopback: allow_loopback(),
        temp_dir: &temp_dir,
        dest,
        urls,
    })
}

struct WriteGuardCtx<'a> {
    home: &'a Path,
    passwd_home: Option<&'a Path>,
    state_dir: &'a Path,
    data_dir: &'a Path,
    state_explicit: bool,
    data_explicit: bool,
    allow_loopback: bool,
    temp_dir: &'a Path,
    dest: Option<&'a Path>,
    urls: &'a [&'a str],
}

fn check_write_guards(c: WriteGuardCtx<'_>) -> Result<()> {
    if let Some(real) = c.passwd_home
        && c.home != real
    {
        if !c.state_explicit && c.state_dir.starts_with(real) && !c.state_dir.starts_with(c.home) {
            bail!(
                "refusing to write state under '{}' while HOME is '{}' \
                 (XDG_STATE_HOME points into '{}'); set XDG_STATE_HOME, --state-dir, or {ENV_STATE_DIR}",
                c.state_dir.display(),
                c.home.display(),
                real.display()
            );
        }
        if !c.data_explicit && c.data_dir.starts_with(real) && !c.data_dir.starts_with(c.home) {
            bail!(
                "refusing to write data under '{}' while HOME is '{}' \
                 (XDG_DATA_HOME points into '{}'); set XDG_DATA_HOME, --data-dir, or {ENV_DATA_DIR}",
                c.data_dir.display(),
                c.home.display(),
                real.display()
            );
        }
    }
    let default_db = is_default_state_db(c.home, c.passwd_home, c.state_dir, c.state_explicit);
    if default_db && !c.allow_loopback {
        for &u in c.urls {
            if is_loopback_url(u) {
                bail!(
                    "refusing to record loopback url '{u}' in the default state db ({}); \
                     pass --allow-loopback, --state-dir, or {ENV_STATE_DIR}",
                    c.state_dir.display()
                );
            }
        }
    }
    if default_db
        && let Some(dest) = c.dest
        && !c.home.starts_with(c.temp_dir)
        && dest.starts_with(c.temp_dir)
    {
        bail!(
            "refusing to record temporary install destination '{}' in the default state db ({}); \
             pass --state-dir or {ENV_STATE_DIR} for isolated installs",
            dest.display(),
            c.state_dir.display()
        );
    }
    Ok(())
}

fn is_default_state_db(
    home: &Path,
    passwd_home: Option<&Path>,
    state_dir: &Path,
    state_explicit: bool,
) -> bool {
    if state_explicit {
        return false;
    }
    match passwd_home {
        Some(real) => state_dir.starts_with(real),
        None => state_dir == home.join(".local/state/reap"),
    }
}

// true when a url's host is localhost, *.localhost, 127.0.0.0/8, ::1, or an
// ipv4-mapped loopback address.
pub fn is_loopback_url(url: &str) -> bool {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    if hostport.is_empty() {
        return false;
    }
    if let Some(after_bracket) = hostport.strip_prefix('[') {
        let Some((v6, _)) = after_bracket.split_once(']') else {
            return false;
        };
        return v6.parse::<Ipv6Addr>().is_ok_and(|ip| {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        });
    }
    let host = hostport
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_loopback_urls() {
        for u in [
            "http://127.0.0.1:8080/assets/foo.tar.gz",
            "https://127.0.0.2/foo",
            "http://localhost:9999/bar",
            "http://LOCALHOST./bar",
            "http://api.localhost:3000/releases",
            "http://[::1]:8080/assets/foo",
            "http://[::ffff:127.0.0.1]:8080/foo",
            "http://user:pass@127.0.0.1:8000/foo",
        ] {
            assert!(is_loopback_url(u), "expected loopback for {u}");
        }
        for u in [
            "https://github.com/acme/tool",
            "https://192.0.2.1/releases",
            "https://localhost.example.com/tool",
            "https://[2001:db8::1]/tool",
        ] {
            assert!(!is_loopback_url(u), "expected non-loopback for {u}");
        }
    }

    #[test]
    fn blocks_inherited_xdg_into_real_home_when_home_overridden() {
        let real = Path::new("/opt/users/alice");
        let fake = Path::new("/tmp/test-123/home");
        let err = check_write_guards(WriteGuardCtx {
            home: fake,
            passwd_home: Some(real),
            state_dir: &real.join(".local/state/reap"),
            data_dir: &fake.join(".local/share"),
            state_explicit: false,
            data_explicit: false,
            allow_loopback: false,
            temp_dir: Path::new("/tmp"),
            dest: Some(&fake.join(".local/bin/tool")),
            urls: &["https://github.com/acme/tool"],
        })
        .unwrap_err();
        assert!(err.to_string().contains("XDG_STATE_HOME"));

        let err = check_write_guards(WriteGuardCtx {
            home: fake,
            passwd_home: Some(real),
            state_dir: &fake.join(".local/state/reap"),
            data_dir: &real.join(".local/share"),
            state_explicit: false,
            data_explicit: false,
            allow_loopback: false,
            temp_dir: Path::new("/tmp"),
            dest: Some(&fake.join(".local/bin/tool")),
            urls: &["https://github.com/acme/tool"],
        })
        .unwrap_err();
        assert!(err.to_string().contains("XDG_DATA_HOME"));
    }

    #[test]
    fn blocks_loopback_and_temp_dest_in_default_db() {
        let real = Path::new("/opt/users/alice");
        let state = real.join(".local/state/reap");
        let data = real.join(".local/share");
        let err = check_write_guards(WriteGuardCtx {
            home: real,
            passwd_home: Some(real),
            state_dir: &state,
            data_dir: &data,
            state_explicit: false,
            data_explicit: false,
            allow_loopback: false,
            temp_dir: Path::new("/tmp"),
            dest: Some(&real.join(".local/bin/tool")),
            urls: &["http://127.0.0.1:9000/tool"],
        })
        .unwrap_err();
        assert!(err.to_string().contains("loopback"));

        let err = check_write_guards(WriteGuardCtx {
            home: real,
            passwd_home: Some(real),
            state_dir: &state,
            data_dir: &data,
            state_explicit: false,
            data_explicit: false,
            allow_loopback: false,
            temp_dir: Path::new("/tmp"),
            dest: Some(Path::new("/tmp/ephemeral/tool")),
            urls: &["https://github.com/acme/tool"],
        })
        .unwrap_err();
        assert!(err.to_string().contains("temporary install destination"));

        // properly isolated temp state/data dirs (even sibling dirs) are allowed.
        check_write_guards(WriteGuardCtx {
            home: Path::new("/tmp/t/usr"),
            passwd_home: Some(real),
            state_dir: Path::new("/tmp/t/state/reap"),
            data_dir: Path::new("/tmp/t/data"),
            state_explicit: false,
            data_explicit: false,
            allow_loopback: false,
            temp_dir: Path::new("/tmp"),
            dest: Some(Path::new("/tmp/t/usr/.local/bin/tool")),
            urls: &["http://127.0.0.1:9000/tool"],
        })
        .unwrap();
    }
}
