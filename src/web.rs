use crate::archive;
use crate::forge::{Asset, Release, USER_AGENT, version_from_filename};
use anyhow::{Context, Result, bail};
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

// override the headless browser command used to render js-driven pages (set to
// "none" to disable browser rendering).
const ENV_BROWSER: &str = "REAP_BROWSER";

const BROWSER_CANDIDATES: [&str; 6] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "brave-browser",
    "microsoft-edge",
];

// file extensions considered downloadable release artifacts when scraping a
// web page. archive suffixes are checked separately via archive::is_archive.
const DOWNLOAD_EXTS: [&str; 10] = [
    ".appimage",
    ".dmg",
    ".pkg",
    ".exe",
    ".msi",
    ".deb",
    ".rpm",
    ".flatpak",
    ".snap",
    ".apk",
];

// os/arch keywords used to decide whether a parent url path segment carries
// platform metadata missing from the bare filename (e.g. linux-x64/App.tar.gz).
const PLATFORM_HINTS: [&str; 17] = [
    "linux", "darwin", "macos", "mac", "osx", "windows", "win", "win32", "win64", "x86_64",
    "amd64", "x64", "aarch64", "arm64", "arm", "386", "x86",
];

const NON_NAME_TOKENS: [&str; 28] = [
    "linux", "darwin", "macos", "mac", "apple", "osx", "windows", "win", "win32", "win64",
    "freebsd", "openbsd", "netbsd", "x86_64", "amd64", "x64", "aarch64", "arm64", "arm", "armv7",
    "armv7l", "armv6l", "armhf", "i686", "i386", "x86", "386", "musl",
];

pub fn is_html_content_type(ct: Option<&str>) -> bool {
    let Some(ct) = ct else { return false };
    let mime = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime == "text/html" || mime == "application/xhtml+xml"
}

// fetch a web page and discover its downloadable releases. tries the static
// html response first; if that yields no downloadable links (a js-rendered
// page), falls back to dumping the dom with a headless chromium browser.
pub fn list_releases(url: &str) -> Result<Vec<Release>> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("fetching {url}"))?;
    let final_url = resp.get_url().to_string();
    let html = resp.into_string().context("reading page body")?;
    releases_from_page(&final_url, &html)
}

// discover releases from an already-fetched html page, falling back to a
// headless browser if static html contains no downloadable links.
pub fn releases_from_page(page_url: &str, html: &str) -> Result<Vec<Release>> {
    let releases = parse_releases(page_url, html);
    if !releases.is_empty() {
        return Ok(releases);
    }
    let Some(dom) = render_dom(page_url)? else {
        bail!(
            "no downloadable links found on '{page_url}'\n\
             (if the page renders links with javascript, install chromium or chrome, \
             or set {ENV_BROWSER})"
        );
    };
    let releases = parse_releases(page_url, &dom);
    if releases.is_empty() {
        bail!("no downloadable links found on '{page_url}'");
    }
    Ok(releases)
}

pub fn latest_release(url: &str) -> Result<Release> {
    list_releases(url)?
        .into_iter()
        .next()
        .with_context(|| format!("no releases found on '{url}'"))
}

pub fn release_by_tag(url: &str, tag: &str) -> Result<Release> {
    let wanted = tag.trim_start_matches(['v', 'V']);
    list_releases(url)?
        .into_iter()
        .find(|r| r.tag == wanted || r.tag == tag)
        .with_context(|| format!("release '{tag}' not found on '{url}'"))
}

struct RawLink {
    url: String,
    name: String,
}

// extract downloadable links from html and group them into versioned releases
// (newest version first). unversioned links are grouped under "latest".
pub fn parse_releases(page_url: &str, html: &str) -> Vec<Release> {
    let base = find_base_href(html)
        .map(|b| resolve_url(page_url, &b))
        .unwrap_or_else(|| page_url.to_string());
    let mut seen = HashSet::new();
    let mut groups: BTreeMap<String, (usize, Vec<RawLink>)> = BTreeMap::new();
    let mut idx = 0usize;
    for href in extract_hrefs(html) {
        let resolved = resolve_url(&base, &href);
        if !is_download_url(&resolved) || !seen.insert(resolved.clone()) {
            continue;
        }
        let tag = version_from_url(&resolved).unwrap_or_else(|| "latest".to_string());
        let name = decoded_basename(&resolved);
        groups
            .entry(tag)
            .or_insert_with(|| (idx, Vec::new()))
            .1
            .push(RawLink {
                url: resolved,
                name,
            });
        idx += 1;
    }
    let mut ordered: Vec<(String, usize, Vec<RawLink>)> = groups
        .into_iter()
        .map(|(tag, (first, items))| (tag, first, items))
        .collect();
    ordered.sort_by(|a, b| compare_versions_desc(&a.0, &b.0).then(a.1.cmp(&b.1)));
    ordered
        .into_iter()
        .map(|(tag, _, items)| Release {
            tag,
            assets: build_assets(items),
            published_at: None,
        })
        .collect()
}

// name each asset cleanly: keep the bare filename when unique and platform-
// descriptive, otherwise prefix its parent url path segment (e.g.
// "linux-x64/Antigravity.tar.gz") so host selection can tell builds apart.
fn build_assets(items: Vec<RawLink>) -> Vec<Asset> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for item in &items {
        *counts.entry(item.name.as_str()).or_insert(0) += 1;
    }
    items
        .iter()
        .map(|item| {
            let duplicate = counts.get(item.name.as_str()).copied().unwrap_or(0) > 1;
            let parent = parent_segment(&item.url);
            let need_parent = duplicate
                || (!has_platform_hint(&item.name)
                    && parent.as_deref().is_some_and(has_platform_hint));
            let name = match parent {
                Some(p) if need_parent => format!("{p}/{}", item.name),
                _ => item.name.clone(),
            };
            Asset {
                name,
                url: item.url.clone(),
                size: 0,
            }
        })
        .collect()
}

fn has_platform_hint(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    PLATFORM_HINTS.iter().any(|t| contains_token(&lower, t))
}

fn contains_token(name: &str, token: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = name[from..].find(token) {
        let start = from + pos;
        let end = start + token.len();
        let before = start == 0 || !name.as_bytes()[start - 1].is_ascii_alphanumeric();
        let after = end == name.len() || !name.as_bytes()[end].is_ascii_alphanumeric();
        if before && after {
            return true;
        }
        from = start + 1;
    }
    false
}

fn extract_hrefs(html: &str) -> Vec<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?is)<a\b[^>]*\bhref\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s"'=<>`]+))"#).unwrap()
    });
    re.captures_iter(html)
        .filter_map(|c| c.get(1).or(c.get(2)).or(c.get(3)))
        .map(|m| unescape_html(m.as_str().trim()))
        .filter(|h| !h.is_empty() && !is_ignored_scheme(h))
        .collect()
}

// extract the best icon url advertised by a web page via <link rel="*icon*">.
// prefers scalable svg, then the largest png, falling back to other formats.
pub fn extract_page_icon(page_url: &str, html: &str) -> Option<String> {
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    let link_re = LINK_RE.get_or_init(|| Regex::new(r"(?is)<link\b[^>]*>").unwrap());
    let base = find_base_href(html)
        .map(|b| resolve_url(page_url, &b))
        .unwrap_or_else(|| page_url.to_string());
    let mut best: Option<(u32, String)> = None;
    for m in link_re.find_iter(html) {
        let tag = m.as_str();
        let Some(rel) = attr_value(tag, "rel") else {
            continue;
        };
        if !rel.to_ascii_lowercase().contains("icon") {
            continue;
        }
        let Some(href) = attr_value(tag, "href") else {
            continue;
        };
        if href.is_empty() || is_ignored_scheme(&href) {
            continue;
        }
        let url = resolve_url(&base, &href);
        let ty = attr_value(tag, "type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let sizes = attr_value(tag, "sizes").unwrap_or_default();
        let score = icon_link_score(&url, &ty, &sizes);
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, url));
        }
    }
    best.map(|(_, u)| u)
}

pub fn fetch_page_icon(page_url: &str) -> Option<String> {
    let resp = ureq::get(page_url)
        .set("User-Agent", USER_AGENT)
        .call()
        .ok()?;
    let final_url = resp.get_url().to_string();
    let html = resp.into_string().ok()?;
    extract_page_icon(&final_url, &html)
}

fn attr_value(tag: &str, name: &str) -> Option<String> {
    let pat = format!(r#"(?is)\b{name}\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s"'=<>`]+))"#);
    let re = Regex::new(&pat).ok()?;
    let caps = re.captures(tag)?;
    let val = caps.get(1).or(caps.get(2)).or(caps.get(3))?.as_str().trim();
    Some(unescape_html(val))
}

fn icon_link_score(url: &str, ty: &str, sizes: &str) -> u32 {
    let lower = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    if ty.contains("svg") || lower.ends_with(".svg") {
        return 100_000;
    }
    let px = sizes
        .split_whitespace()
        .filter_map(|s| s.split_once(['x', 'X']))
        .filter_map(|(w, _)| w.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    if ty.contains("png") || lower.ends_with(".png") {
        return 10_000 + px;
    }
    if lower.ends_with(".ico") {
        return 100 + px;
    }
    1_000 + px
}

fn find_base_href(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r#"(?is)<base\b[^>]*\bhref\s*=\s*(?:"([^"]+)"|'([^']+)'|([^\s"'=<>`]+))"#)
            .unwrap()
    });
    let caps = re.captures(html)?;
    let href = caps.get(1).or(caps.get(2)).or(caps.get(3))?.as_str().trim();
    (!href.is_empty()).then(|| unescape_html(href))
}

fn is_ignored_scheme(href: &str) -> bool {
    let lower = href.to_ascii_lowercase();
    lower.starts_with('#')
        || lower.starts_with("javascript:")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
}

fn unescape_html(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

// resolve a relative or protocol-relative href against the base page url.
pub fn resolve_url(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if href.starts_with("//") {
        return format!("{scheme}:{href}");
    }
    let (authority, base_path_q) = rest.split_once('/').unwrap_or((rest, ""));
    let base_path = base_path_q.split(['?', '#']).next().unwrap_or("");
    let joined = if let Some(abs) = href.strip_prefix('/') {
        abs.to_string()
    } else {
        let dir = match base_path.rfind('/') {
            Some(pos) => &base_path[..=pos],
            None => "",
        };
        format!("{dir}{href}")
    };
    let (path_part, suffix) = split_path_suffix(&joined);
    let norm = normalize_path(path_part);
    format!("{scheme}://{authority}/{norm}{suffix}")
}

fn split_path_suffix(s: &str) -> (&str, &str) {
    match s.find(['?', '#']) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

fn normalize_path(path: &str) -> String {
    let mut segs: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            s => segs.push(s),
        }
    }
    segs.join("/")
}

fn is_download_url(url: &str) -> bool {
    let base = decoded_basename(url).to_ascii_lowercase();
    if base.is_empty() {
        return false;
    }
    archive::is_archive(&base) || DOWNLOAD_EXTS.iter().any(|e| base.ends_with(e))
}

fn url_path_segments(url: &str) -> Vec<&str> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest
        .split_once('/')
        .map_or("", |(_, p)| p)
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    path.split('/').filter(|s| !s.is_empty()).collect()
}

fn decoded_basename(url: &str) -> String {
    url_path_segments(url)
        .last()
        .map(|s| percent_decode(s))
        .unwrap_or_default()
}

fn parent_segment(url: &str) -> Option<String> {
    let segs = url_path_segments(url);
    (segs.len() >= 2).then(|| percent_decode(segs[segs.len() - 2]))
}

fn version_from_url(url: &str) -> Option<String> {
    let segs = url_path_segments(url);
    for seg in segs.iter().rev() {
        let decoded = percent_decode(seg);
        if let Some(v) = version_from_filename(&decoded) {
            return Some(v);
        }
    }
    None
}

// derive a clean default package name from a web asset name (e.g.
// "linux-x64/Antigravity IDE.tar.gz" -> "antigravity-ide",
// "go1.27.4.linux-amd64.tar.gz" -> "go").
pub fn asset_pkg_name(asset_name: &str, fallback_url: &str) -> String {
    let file = asset_name.rsplit('/').next().unwrap_or(asset_name);
    let mut stem = archive::strip_archive_ext(file).to_string();
    for ext in DOWNLOAD_EXTS {
        if stem.to_ascii_lowercase().ends_with(ext) {
            stem.truncate(stem.len() - ext.len());
            break;
        }
    }
    let normalized = stem.trim().replace(' ', "-").to_ascii_lowercase();
    let stripped = strip_trailing_meta(&normalized);
    if !stripped.is_empty() {
        return stripped;
    }
    host_label(fallback_url)
}

fn strip_trailing_meta(s: &str) -> String {
    let mut cur = s.split('+').next().unwrap_or(s);
    loop {
        if let Some(prefix) = strip_attached_version(cur) {
            cur = prefix;
            continue;
        }
        // prefer '-'/'_' boundaries so dotted versions stay whole (e.g.
        // "foo2-1.0.0" strips "1.0.0" rather than leaving "foo2-1").
        let cut = cur
            .rfind(['-', '_'])
            .filter(|&i| is_meta_token(&cur[i + 1..]))
            .or_else(|| {
                cur.rfind('.')
                    .filter(|&i| is_meta_token(&cur[i + 1..]) && !is_pure_digits(&cur[i + 1..]))
            });
        match cut {
            Some(i) => cur = &cur[..i],
            None => break,
        }
    }
    cur.trim_matches(['-', '_', '.']).to_string()
}

fn is_meta_token(tok: &str) -> bool {
    tok.is_empty()
        || NON_NAME_TOKENS.contains(&tok)
        || is_version_token(tok)
        || is_prerelease_token(tok)
}

fn is_prerelease_token(tok: &str) -> bool {
    const TAGS: [&str; 7] = ["dev", "alpha", "beta", "rc", "pre", "nightly", "canary"];
    TAGS.iter().any(|p| {
        tok.strip_prefix(p).is_some_and(|rest| {
            rest.is_empty()
                || rest.starts_with('.')
                || rest.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        })
    })
}

fn is_pure_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

// handle versions glued directly onto the app name, e.g. "go1.27.4" -> "go".
fn strip_attached_version(s: &str) -> Option<&str> {
    let idx = s.find(|c: char| c.is_ascii_digit())?;
    let (prefix, rest) = s.split_at(idx);
    if !prefix.is_empty()
        && !prefix.ends_with(['-', '_', '.'])
        && rest.contains('.')
        && is_version_token(rest)
    {
        Some(prefix)
    } else {
        None
    }
}

fn is_version_token(s: &str) -> bool {
    let s = s.strip_prefix('v').unwrap_or(s);
    !s.is_empty()
        && s.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn host_label(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or(rest);
    host.split('.')
        .find(|p| !p.is_empty() && *p != "www")
        .unwrap_or("app")
        .to_ascii_lowercase()
}

// sort dotted numeric versions descending so latest is first; "latest" /
// non-numeric tags sort after concrete versions.
fn compare_versions_desc(a: &str, b: &str) -> std::cmp::Ordering {
    match (parse_version_tuple(a), parse_version_tuple(b)) {
        (Some(va), Some(vb)) => vb.cmp(&va),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

fn parse_version_tuple(s: &str) -> Option<Vec<u64>> {
    let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
    let nums: Option<Vec<u64>> = s.split('.').map(|p| p.parse::<u64>().ok()).collect();
    nums.filter(|v| !v.is_empty())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// render a js-driven page by shelling out to a headless chromium browser.
// returns Ok(None) if no browser is installed or rendering is disabled.
fn render_dom(url: &str) -> Result<Option<String>> {
    let Some(browser) = find_browser() else {
        return Ok(None);
    };
    for mode in ["--headless=new", "--headless"] {
        let out = Command::new(&browser)
            .args([
                mode,
                "--disable-gpu",
                "--dump-dom",
                "--virtual-time-budget=5000",
                url,
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(o) = out
            && o.status.success()
            && !o.stdout.is_empty()
        {
            return Ok(Some(String::from_utf8_lossy(&o.stdout).into_owned()));
        }
    }
    Ok(None)
}

fn find_browser() -> Option<String> {
    if let Ok(v) = std::env::var(ENV_BROWSER) {
        let v = v.trim();
        if v.is_empty() || v.eq_ignore_ascii_case("none") {
            return None;
        }
        return Some(v.to_string());
    }
    BROWSER_CANDIDATES
        .iter()
        .find(|b| command_exists(b))
        .map(|b| (*b).to_string())
}

fn command_exists(cmd: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let p = dir.join(cmd);
        p.is_file()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_and_absolute_urls() {
        assert_eq!(
            resolve_url("https://go.dev/dl/", "/dl/go1.27.4.linux-amd64.tar.gz"),
            "https://go.dev/dl/go1.27.4.linux-amd64.tar.gz"
        );
        assert_eq!(
            resolve_url(
                "https://example.com/app/releases/index.html",
                "../files/app.tar.gz"
            ),
            "https://example.com/app/files/app.tar.gz"
        );
        assert_eq!(
            resolve_url("https://example.com/dl/", "//cdn.example.com/a.zip"),
            "https://cdn.example.com/a.zip"
        );
    }

    #[test]
    fn parses_static_and_rendered_release_pages() {
        // antigravity-style rendered dom: same basename per platform, version in parent dir.
        let dom = r#"
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.37.0-6712985268387840/darwin-arm/Antigravity.dmg">mac</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.37.0-6712985268387840/linux-x64/Antigravity.tar.gz">linux x64</a>
            <a href="https://storage.googleapis.com/antigravity-public/antigravity-hub/2.37.0-6712985268387840/linux-arm/Antigravity.tar.gz">linux arm</a>
            <a href="/pricing">pricing</a>
        "#;
        let rels = parse_releases("https://antigravity.google/releases", dom);
        assert_eq!(rels.len(), 1);
        assert_eq!(rels[0].tag, "2.37.0");
        let names: Vec<&str> = rels[0].assets.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "darwin-arm/Antigravity.dmg",
                "linux-x64/Antigravity.tar.gz",
                "linux-arm/Antigravity.tar.gz",
            ]
        );

        // multi-version static listing sorted numerically descending.
        let index = r#"
            <a href="/dl/go1.9.0.linux-amd64.tar.gz">1.9</a>
            <a href="/dl/go1.10.2.linux-amd64.tar.gz">1.10</a>
            <a href="/dl/go1.10.2.darwin-arm64.tar.gz">1.10 mac</a>
        "#;
        let rels = parse_releases("https://go.dev/dl/", index);
        assert_eq!(rels.len(), 2);
        assert_eq!(rels[0].tag, "1.10.2");
        assert_eq!(rels[0].assets.len(), 2);
        assert_eq!(rels[1].tag, "1.9.0");
    }

    #[test]
    fn derives_clean_pkg_names_from_web_assets() {
        assert_eq!(
            asset_pkg_name(
                "linux-x64/Antigravity.tar.gz",
                "https://antigravity.google/releases"
            ),
            "antigravity"
        );
        assert_eq!(
            asset_pkg_name(
                "linux-x64/Antigravity IDE.tar.gz",
                "https://antigravity.google/releases?tab=ide"
            ),
            "antigravity-ide"
        );
        assert_eq!(
            asset_pkg_name("go1.27.4.linux-amd64.tar.gz", "https://go.dev/dl/"),
            "go"
        );
        assert_eq!(
            asset_pkg_name(
                "zig-x86_64-linux-0.17.1.tar.xz",
                "https://ziglang.org/download/"
            ),
            "zig"
        );
        assert_eq!(
            asset_pkg_name(
                "agy_cli_linux_x64.tar.gz",
                "https://antigravity.google/releases"
            ),
            "agy_cli"
        );
    }

    #[test]
    fn extracts_best_icon_from_page_html() {
        let html = r#"
            <link rel="icon" type="image/x-icon" href="/favicon.ico" sizes="48x48">
            <link rel="icon" type="image/png" href="/logo.png" sizes="276x276">
            <link rel="icon" type="image/svg+xml" href="/favicon.svg" sizes="any">
        "#;
        assert_eq!(
            extract_page_icon("https://antigravity.google/releases", html).as_deref(),
            Some("https://antigravity.google/favicon.svg")
        );

        let png_only = r#"
            <link rel="apple-touch-icon" href="/180.png" sizes="180x180">
            <link rel="icon" type="image/png" href="/276.png" sizes="276x276">
        "#;
        assert_eq!(
            extract_page_icon("https://example.com/releases", png_only).as_deref(),
            Some("https://example.com/276.png")
        );
    }
}
