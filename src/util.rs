use anyhow::{Context, Result, bail};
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

// inverse of format_utc: convert a civil utc date to unix days using howard
// hinnant's algorithm.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = u64::from(if m > 2 { m - 3 } else { m + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

// parse an rfc3339 timestamp (e.g. "2026-04-10T12:34:56Z" or with fractional
// seconds / numeric timezone offset) into unix seconds.
pub fn parse_rfc3339(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let mo: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    let h: u32 = s[11..13].parse().ok()?;
    let mi: u32 = s[14..16].parse().ok()?;
    let sec: u32 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let tz_offset: i64 = match rest.as_bytes() {
        [b'Z'] | [b'z'] => 0,
        [sign @ (b'+' | b'-'), ..] => {
            let off = &rest[1..];
            let (oh, om) = match off.len() {
                5 if off.as_bytes()[2] == b':' => (
                    off[0..2].parse::<i64>().ok()?,
                    off[3..5].parse::<i64>().ok()?,
                ),
                4 => (
                    off[0..2].parse::<i64>().ok()?,
                    off[2..4].parse::<i64>().ok()?,
                ),
                _ => return None,
            };
            if oh > 23 || om > 59 {
                return None;
            }
            let total = oh * 3600 + om * 60;
            if *sign == b'+' { total } else { -total }
        }
        _ => return None,
    };
    let days = days_from_civil(y, mo, d);
    let secs =
        days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(sec) - tz_offset;
    u64::try_from(secs).ok()
}

// parse an rfc7231 http date ("Wed, 21 Oct 2015 07:28:00 GMT") into unix seconds.
pub fn parse_http_date(raw: &str) -> Option<u64> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() != 6 || parts[5] != "GMT" {
        return None;
    }
    let d: u32 = parts[1].parse().ok()?;
    let mo: u32 = match parts[2] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let y: i64 = parts[3].parse().ok()?;
    let t: Vec<&str> = parts[4].split(':').collect();
    if t.len() != 3 {
        return None;
    }
    let (h, mi, sec): (u32, u32, u32) =
        (t[0].parse().ok()?, t[1].parse().ok()?, t[2].parse().ok()?);
    if !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let secs = days_from_civil(y, mo, d) * 86_400
        + i64::from(h) * 3600
        + i64::from(mi) * 60
        + i64::from(sec);
    u64::try_from(secs).ok()
}

// parse a human duration like "72h", "3d", "1d12h", "30m", "3600s", or "0".
// bare nonzero numbers without a unit are rejected to avoid ambiguity.
pub fn parse_duration(raw: &str) -> Result<u64> {
    let s = raw.trim();
    if s.is_empty() {
        bail!("duration cannot be empty");
    }
    if s == "0" {
        return Ok(0);
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut total = 0u64;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            bail!("invalid duration '{raw}': expected e.g. '72h', '3d', '30m', or '0'");
        }
        if i >= bytes.len() {
            bail!("invalid duration '{raw}': specify a unit (s, m, h, d, w), e.g. '72h' or '3d'");
        }
        let n: u64 = s[start..i]
            .parse()
            .with_context(|| format!("invalid duration '{raw}'"))?;
        let mult: u64 = match bytes[i].to_ascii_lowercase() {
            b's' => 1,
            b'm' => 60,
            b'h' => 3600,
            b'd' => 86_400,
            b'w' => 604_800,
            u => bail!(
                "unknown duration unit '{}' in '{raw}' (use s, m, h, d, w)",
                u as char
            ),
        };
        i += 1;
        let part = n
            .checked_mul(mult)
            .with_context(|| format!("duration overflow in '{raw}'"))?;
        total = total
            .checked_add(part)
            .with_context(|| format!("duration overflow in '{raw}'"))?;
    }
    Ok(total)
}

pub fn format_duration(secs: u64) -> String {
    if secs == 0 {
        return "0s".into();
    }
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs.is_multiple_of(3600) {
        return format!("{}h", secs / 3600);
    }
    if secs >= 86_400 {
        let d = secs / 86_400;
        let h = (secs % 86_400) / 3600;
        return if h > 0 {
            format!("{d}d{h}h")
        } else {
            format!("{d}d")
        };
    }
    if secs >= 3600 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        return if m > 0 {
            format!("{h}h{m}m")
        } else {
            format!("{h}h")
        };
    }
    format!("{}m", secs / 60)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations_and_rejects_ambiguous_bare_numbers() {
        assert_eq!(parse_duration("0").unwrap(), 0);
        assert_eq!(parse_duration("0h").unwrap(), 0);
        assert_eq!(parse_duration("45s").unwrap(), 45);
        assert_eq!(parse_duration("30m").unwrap(), 1800);
        assert_eq!(parse_duration("72h").unwrap(), 72 * 3600);
        assert_eq!(parse_duration("3d").unwrap(), 72 * 3600);
        assert_eq!(parse_duration("1d12h").unwrap(), 36 * 3600);
        assert_eq!(parse_duration("1w").unwrap(), 7 * 86_400);
        assert!(parse_duration("72").is_err());
        assert!(parse_duration("").is_err());
        assert!(parse_duration("-5h").is_err());
        assert!(parse_duration("10y").is_err());
    }

    #[test]
    fn parses_rfc3339_and_roundtrips_format_utc() {
        for ts in [0u64, 951_782_400, 1_709_164_800, 1_776_000_000] {
            let formatted = format_utc(ts);
            assert_eq!(
                parse_rfc3339(&formatted),
                Some(ts),
                "failed for {formatted}"
            );
        }
        assert_eq!(
            parse_rfc3339("2026-04-10T12:34:56.789Z"),
            parse_rfc3339("2026-04-10T12:34:56Z")
        );
        assert_eq!(
            parse_rfc3339("2026-04-10T14:34:56+02:00"),
            parse_rfc3339("2026-04-10T12:34:56Z")
        );
        assert_eq!(
            parse_rfc3339("2026-04-10T05:34:56-07:00"),
            parse_rfc3339("2026-04-10T12:34:56Z")
        );
        assert_eq!(parse_rfc3339("not-a-date"), None);
    }

    #[test]
    fn parses_http_last_modified() {
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            parse_rfc3339("2015-10-21T07:28:00Z")
        );
        assert_eq!(parse_http_date("invalid"), None);
    }
}
