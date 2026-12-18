use anyhow::{Context, Result};
use glob::Pattern;
use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// a name matcher compiled from a user-supplied string. a value delimited by
// slashes (/.../) is a regex; anything else is a shell-style glob. the regex
// form lets --asset/--tag anchor (^ $) and alternate (a|b) where globs cannot,
// e.g. to pick Foo-<version>.AppImage but not Foo-<version>-experimental.AppImage.
pub enum Matcher {
    Glob(Pattern),
    Regex(Regex),
}

impl Matcher {
    pub fn parse(pat: &str) -> Result<Self> {
        Ok(match regex_source(pat) {
            Some(src) => Matcher::Regex(Regex::new(src)?),
            None => Matcher::Glob(Pattern::new(pat)?),
        })
    }

    pub fn matches(&self, name: &str) -> bool {
        match self {
            Matcher::Glob(g) => g.matches(name),
            Matcher::Regex(r) => r.is_match(name),
        }
    }
}

// a /.../-delimited string selects regex matching; return its inner source. only
// the outermost slashes are stripped, so inner slashes stay literal (a tag glob
// like @scope/desktop@* is not delimited and stays a glob).
fn regex_source(pat: &str) -> Option<&str> {
    pat.strip_prefix('/')?
        .strip_suffix('/')
        .filter(|s| !s.is_empty())
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// render a unix timestamp as a utc rfc3339 string without pulling in a date
// crate, using howard hinnant's civil-from-days algorithm.
pub fn format_utc(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes == 0 {
        return "0 B".into();
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

// expand a leading ~ using HOME so unquoted shell paths still resolve.
pub fn expand_tilde(p: PathBuf) -> PathBuf {
    if let Ok(rest) = p.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    p
}

pub fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)
}

// write via a sibling temp file in dest's directory and atomically rename into
// place so overwriting a currently-executing binary never fails with ETXTBSY
// and interrupted writes never leave a truncated file behind.
pub fn atomic_replace<F: FnOnce(&Path) -> Result<()>>(dest: &Path, write: F) -> Result<()> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(".reap-tmp-{name}-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    if let Err(e) = write(&tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, dest).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("installing to {}", dest.display()))
    })?;
    Ok(())
}

pub fn atomic_symlink(target: &Path, link: &Path) -> Result<()> {
    atomic_replace(link, |tmp| {
        std::os::unix::fs::symlink(target, tmp)
            .with_context(|| format!("symlinking {} -> {}", link.display(), target.display()))
    })
}
