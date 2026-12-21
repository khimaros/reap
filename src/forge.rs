use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::sync::OnceLock;

pub const USER_AGENT: &str = concat!("reap/", env!("CARGO_PKG_VERSION"));

// api statuses that reject the client itself: bad token, rate limit (github
// answers an exhausted unauthenticated quota with 403), or too many requests.
const REFUSED_STATUSES: [u16; 3] = [401, 403, 429];

// the release forges we know how to query. github and gitea share a release
// json shape; gitlab uses a different api and asset model; web scrapes links
// from arbitrary html (or js-rendered) release pages.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Forge {
    #[value(name = "github")]
    GitHub,
    #[value(name = "gitlab")]
    GitLab,
    #[value(name = "gitea")]
    Gitea,
    #[value(name = "web")]
    Web,
}

#[derive(Debug, Clone)]
pub struct Repo {
    pub url: String,
    pub forge: Forge,
    pub host: String,
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub tag: String,
    pub assets: Vec<Asset>,
    pub published_at: Option<u64>,
}

// add a default scheme so a bare "github.com/owner/repo" works and is stored
// consistently.
pub fn normalize_url(url: &str) -> String {
    let t = url.trim();
    if t.contains("://") {
        t.to_string()
    } else {
        format!("https://{t}")
    }
}

// split a repository url into forge/owner/name. owner keeps any gitlab
// subgroups joined by '/'. forge is taken from the override or the host.
pub fn parse_repo(url: &str, forge: Option<Forge>) -> Result<Repo> {
    let normalized = normalize_url(url);
    let rest = normalized
        .split_once("://")
        .map_or(normalized.as_str(), |(_, r)| r);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let resolved = match forge {
        Some(f) => f,
        None => detect_forge(host)?,
    };
    if resolved == Forge::Web {
        return Ok(web_repo(&normalized, host, path));
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let segs: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() < 2 {
        bail!("could not parse owner/repo from url: {url}");
    }
    let name = segs[segs.len() - 1].trim_end_matches(".git").to_string();
    let owner = segs[..segs.len() - 1].join("/");
    let host = host.to_string();
    Ok(Repo {
        url: normalized,
        forge: resolved,
        host,
        owner,
        name,
    })
}

// parse a forge url into its repo and an optional release tag. a plain repo url
// yields no tag (list releases); a release page url (".../releases/tag/<t>",
// gitlab ".../-/releases/<t>", or ".../releases/latest") yields the tag.
pub fn parse_release(url: &str, forge: Option<Forge>) -> Result<(Repo, Option<String>)> {
    let normalized = normalize_url(url);
    let rest = normalized
        .split_once("://")
        .map_or(normalized.as_str(), |(_, r)| r);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let resolved = match forge {
        Some(f) => f,
        None => detect_forge(host)?,
    };
    if resolved == Forge::Web {
        return Ok((web_repo(&normalized, host, path), None));
    }
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let segs: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let mut repo_segs: Vec<&str> = Vec::new();
    let mut tag: Option<String> = None;
    let mut i = 0;
    while i < segs.len() {
        match segs[i] {
            "-" => {}
            "releases" => {
                match segs.get(i + 1).copied() {
                    Some("tag") => tag = segs.get(i + 2).map(|s| s.to_string()),
                    Some("download") => {}
                    Some(t) => tag = Some(t.to_string()),
                    None => {}
                }
                break;
            }
            "tree" | "commit" | "blob" => break,
            s => repo_segs.push(s),
        }
        i += 1;
    }
    if repo_segs.len() < 2 {
        bail!("could not parse owner/repo from url: {url}");
    }
    let name = repo_segs[repo_segs.len() - 1]
        .trim_end_matches(".git")
        .to_string();
    let owner = repo_segs[..repo_segs.len() - 1].join("/");
    let host = host.to_string();
    Ok((
        Repo {
            url: normalized,
            forge: resolved,
            host,
            owner,
            name,
        },
        tag,
    ))
}

pub fn web_repo(normalized: &str, host: &str, path: &str) -> Repo {
    let clean = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .trim_matches('/');
    let name = if clean.is_empty() {
        host.to_string()
    } else {
        clean.to_string()
    };
    Repo {
        url: normalized.to_string(),
        forge: Forge::Web,
        host: host.to_string(),
        owner: host.to_string(),
        name,
    }
}

fn detect_forge(host: &str) -> Result<Forge> {
    let h = host.to_ascii_lowercase();
    if h == "github.com" || h.starts_with("github.") {
        Ok(Forge::GitHub)
    } else if h == "codeberg.org" || h.contains("gitea") || h.contains("forgejo") {
        Ok(Forge::Gitea)
    } else if h.contains("gitlab") {
        Ok(Forge::GitLab)
    } else {
        bail!("unknown forge for host '{host}'; pass --forge github|gitlab|gitea|web")
    }
}

// the optional token overrides the forge's environment variable, letting users
// pass a personal api key per invocation (e.g. for rate limits or private repos).
pub fn latest_release(repo: &Repo, token: Option<&str>) -> Result<Release> {
    match repo.forge {
        Forge::GitHub => {
            let t = resolve_token(token, "GITHUB_TOKEN");
            gitea_like_latest(&github_base(), &repo.owner, &repo.name, t.as_deref())
        }
        Forge::Gitea => {
            let t = resolve_token(token, "GITEA_TOKEN");
            gitea_like_latest(
                &gitea_base(&repo.host),
                &repo.owner,
                &repo.name,
                t.as_deref(),
            )
        }
        Forge::GitLab => {
            let t = resolve_token(token, "GITLAB_TOKEN");
            gitlab_latest(repo, t.as_deref())
        }
        Forge::Web => crate::web::latest_release(&repo.url),
    }
}

// list a repository's releases (newest first, as returned by the forge).
pub fn list_releases(repo: &Repo, token: Option<&str>) -> Result<Vec<Release>> {
    match repo.forge {
        Forge::GitHub => gitea_like_list(
            &github_base(),
            &repo.owner,
            &repo.name,
            resolve_token(token, "GITHUB_TOKEN").as_deref(),
        ),
        Forge::Gitea => gitea_like_list(
            &gitea_base(&repo.host),
            &repo.owner,
            &repo.name,
            resolve_token(token, "GITEA_TOKEN").as_deref(),
        ),
        Forge::GitLab => gitlab_list(repo, resolve_token(token, "GITLAB_TOKEN").as_deref()),
        Forge::Web => crate::web::list_releases(&repo.url),
    }
}

// fetch one release by tag; "latest" resolves to the forge's latest release.
pub fn release_by_tag(repo: &Repo, tag: &str, token: Option<&str>) -> Result<Release> {
    if tag == "latest" {
        return latest_release(repo, token);
    }
    match repo.forge {
        Forge::GitHub => gitea_like_tag(
            &github_base(),
            &repo.owner,
            &repo.name,
            tag,
            resolve_token(token, "GITHUB_TOKEN").as_deref(),
        ),
        Forge::Gitea => gitea_like_tag(
            &gitea_base(&repo.host),
            &repo.owner,
            &repo.name,
            tag,
            resolve_token(token, "GITEA_TOKEN").as_deref(),
        ),
        Forge::GitLab => gitlab_tag(repo, tag, resolve_token(token, "GITLAB_TOKEN").as_deref()),
        Forge::Web => crate::web::release_by_tag(&repo.url, tag),
    }
}

fn resolve_token(explicit: Option<&str>, env: &str) -> Option<String> {
    if let Some(t) = explicit
        && !t.is_empty()
    {
        return Some(t.to_string());
    }
    std::env::var(env).ok().filter(|t| !t.is_empty())
}

// download follows redirects (github asset urls redirect to a cdn) and streams
// the body via a sibling temp file before atomically renaming into dest,
// showing an in-place progress indicator on a tty.
pub fn download(url: &str, dest: &Path, label: &str) -> Result<()> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("downloading {url}"))?;
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok());
    let mut reader = resp.into_reader();
    crate::util::atomic_replace(dest, |tmp| {
        let mut file =
            fs::File::create(tmp).with_context(|| format!("creating {}", tmp.display()))?;
        copy_with_progress(&mut reader, &mut file, total, label)
            .with_context(|| format!("writing {}", tmp.display()))
    })
}

const PROGRESS_STEP: u64 = 256 * 1024;

// stream reader -> writer, refreshing a single progress line on an interactive
// terminal. on a non-tty stderr it stays silent so pipes and logs are clean.
fn copy_with_progress(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    total: Option<u64>,
    label: &str,
) -> std::io::Result<()> {
    let show = std::io::stderr().is_terminal();
    let mut buf = [0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        done += n as u64;
        if show && done - last >= PROGRESS_STEP {
            print_progress(label, done, total);
            last = done;
        }
    }
    if show {
        print_progress(label, done, total);
        eprintln!();
    }
    Ok(())
}

fn print_progress(label: &str, done: u64, total: Option<u64>) {
    match total {
        Some(t) if t > 0 => eprint!(
            "\r  {label}: {:>3}% {} / {}",
            done * 100 / t,
            crate::util::human_size(done),
            crate::util::human_size(t)
        ),
        _ => eprint!("\r  {label}: {}", crate::util::human_size(done)),
    }
    let _ = std::io::stderr().flush();
}

#[derive(Default, Clone)]
pub struct DirectMeta {
    pub filename: Option<String>,
    pub version: Option<String>,
    pub published_at: Option<u64>,
}

pub enum Probed {
    Web { final_url: String, html: String },
    Direct(DirectMeta),
}

// a url is not a known forge repo when its host is not a known forge, or when
// a known-forge url points straight at a release file.
pub fn is_direct_url(url: &str) -> bool {
    let rest = url.trim().split_once("://").map_or(url, |(_, r)| r);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if detect_forge(host).is_err() {
        return true;
    }
    let base = path
        .split(['?', '#'])
        .next()
        .unwrap_or(path)
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    path.contains("/releases/download/")
        || crate::archive::is_archive(&base)
        || base.ends_with(".appimage")
        || base.ends_with(".exe")
}

// probe a non-forge url in one request: html pages are returned for web
// release discovery, while binary/archive responses return header metadata
// without reading the body.
pub fn probe_url(url: &str) -> Result<Probed> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("probing {url}"))?;
    if crate::web::is_html_content_type(resp.header("Content-Type")) {
        let final_url = resp.get_url().to_string();
        let html = resp.into_string().context("reading page body")?;
        return Ok(Probed::Web { final_url, html });
    }
    Ok(Probed::Direct(meta_from_response(&resp)))
}

// fetch the byte size of an asset url via Content-Length (HEAD first, falling
// back to an unread GET for servers that reject HEAD). returns None if unknown.
pub fn probe_size(url: &str) -> Option<u64> {
    let head = ureq::head(url).set("User-Agent", USER_AGENT).call().ok();
    if let Some(len) = head.as_ref().and_then(content_length) {
        return Some(len);
    }
    let get = ureq::get(url).set("User-Agent", USER_AGENT).call().ok();
    get.as_ref().and_then(content_length)
}

fn content_length(resp: &ureq::Response) -> Option<u64> {
    resp.header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&n| n > 0)
}

// resolve the filename and change-detection token, following redirects to see
// the real destination. a get (not a head) is used because some servers, e.g.
// ledger, redirect head to an error page while get reaches the versioned file;
// the body is never read, so ureq drops the connection unread and only headers
// and the resolved url cross the wire.
pub fn probe_direct(url: &str) -> Result<DirectMeta> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("probing {url}"))?;
    Ok(meta_from_response(&resp))
}

// download a direct url (following redirects) to dest with a progress indicator,
// returning the resolved filename and a version token for update comparisons.
pub fn download_direct(url: &str, dest: &Path, label: &str) -> Result<DirectMeta> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("downloading {url}"))?;
    let meta = meta_from_response(&resp);
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok());
    let mut reader = resp.into_reader();
    let mut file =
        fs::File::create(dest).with_context(|| format!("creating {}", dest.display()))?;
    copy_with_progress(&mut reader, &mut file, total, label)
        .with_context(|| format!("writing {}", dest.display()))?;
    Ok(meta)
}

fn meta_from_response(resp: &ureq::Response) -> DirectMeta {
    let filename = content_disposition_filename(resp).or_else(|| url_basename(resp.get_url()));
    // a dotted version in the (redirect-resolved) filename is more meaningful than
    // an opaque etag, so prefer it; fall back to etag/last-modified otherwise.
    let version = filename
        .as_deref()
        .and_then(version_from_filename)
        .or_else(|| resp.header("ETag").map(str::to_string))
        .or_else(|| resp.header("Last-Modified").map(str::to_string))
        .or_else(|| filename.clone());
    let published_at = resp
        .header("Last-Modified")
        .and_then(crate::util::parse_http_date);
    DirectMeta {
        filename,
        version,
        published_at,
    }
}

// extract a dotted numeric version (e.g. "4.8.0") from a release filename such as
// a redirect destination, so direct downloads record a readable version rather
// than an opaque etag. returns the first run of digits and dots that contains a
// dot, skipping arch tokens like "x86_64" and bare extensions.
pub(crate) fn version_from_filename(name: &str) -> Option<String> {
    name.split(|c: char| !c.is_ascii_digit() && c != '.')
        .map(|run| run.trim_matches('.'))
        .find(|run| run.contains('.'))
        .map(str::to_string)
}

fn content_disposition_filename(resp: &ureq::Response) -> Option<String> {
    let cd = resp.header("Content-Disposition")?;
    for part in cd.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("filename*=") {
            return Some(
                v.rsplit("''")
                    .next()
                    .unwrap_or(v)
                    .trim_matches('"')
                    .to_string(),
            );
        }
        if let Some(v) = part.strip_prefix("filename=") {
            return Some(v.trim_matches('"').to_string());
        }
    }
    None
}

fn url_basename(u: &str) -> Option<String> {
    let no_query = u.split(['?', '#']).next().unwrap_or(u);
    let base = no_query.rsplit('/').next().unwrap_or("");
    (!base.is_empty()).then(|| base.to_string())
}

fn github_base() -> String {
    std::env::var("REAP_GITHUB_API_BASE").unwrap_or_else(|_| "https://api.github.com".into())
}

fn gitea_base(host: &str) -> String {
    std::env::var("REAP_GITEA_API_BASE").unwrap_or_else(|_| format!("https://{host}/api/v1"))
}

fn gitlab_base(host: &str) -> String {
    std::env::var("REAP_GITLAB_API_BASE").unwrap_or_else(|_| format!("https://{host}/api/v4"))
}

pub fn api_base_for(repo: &Repo) -> Option<String> {
    match repo.forge {
        Forge::GitHub => Some(github_base()),
        Forge::Gitea => Some(gitea_base(&repo.host)),
        Forge::GitLab => Some(gitlab_base(&repo.host)),
        Forge::Web => None,
    }
}

// a forge api refused us as a client (rate limited or a bad token) rather than
// anything specific to one package, so every later request would fail too.
#[derive(Debug)]
pub struct Refused {
    pub url: String,
    pub status: u16,
    pub detail: Option<String>,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.detail {
            Some(msg) => write!(
                f,
                "forge refused request (status {}: {}): {}\n\
                 supply a token with --token or GITHUB_TOKEN/GITLAB_TOKEN/GITEA_TOKEN",
                self.status, msg, self.url
            ),
            None => write!(
                f,
                "forge refused request (status {}, likely rate limited or a bad token): {}\n\
                 supply a token with --token or GITHUB_TOKEN/GITLAB_TOKEN/GITEA_TOKEN",
                self.status, self.url
            ),
        }
    }
}

impl std::error::Error for Refused {}

// preserve Authorization across same-host redirects (e.g. a transferred github
// repo redirecting /repos/<old> -> /repositories/<id> on api.github.com), while
// still stripping auth on cross-host redirects.
fn api_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .redirect_auth_headers(ureq::RedirectAuthHeaders::SameHost)
            .build()
    })
}

fn refusal_detail(resp: ureq::Response) -> Option<String> {
    let body = resp.into_string().ok()?;
    let val: serde_json::Value = serde_json::from_str(&body).ok()?;
    val.get("message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn get_json<T: serde::de::DeserializeOwned>(url: &str, token: Option<&str>) -> Result<T> {
    let mut req = api_agent()
        .get(url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/json");
    if let Some(tok) = token {
        req = req.set("Authorization", &format!("Bearer {tok}"));
    }
    let resp = req.call().map_err(|e| match e {
        ureq::Error::Status(status, resp) if REFUSED_STATUSES.contains(&status) => {
            anyhow!(Refused {
                url: url.to_string(),
                status,
                detail: refusal_detail(resp),
            })
        }
        ureq::Error::Status(status, _) => anyhow!("request failed (status {status}): {url}"),
        e => anyhow!(e).context("request failed"),
    })?;
    let body = resp.into_string().context("reading response body")?;
    serde_json::from_str(&body).with_context(|| format!("parsing json from {url}"))
}

#[derive(Deserialize)]
struct GiteaRelease {
    tag_name: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    assets: Vec<GiteaAsset>,
}

#[derive(Deserialize)]
struct GiteaAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn gitea_to_release(r: GiteaRelease) -> Release {
    let published_at = r
        .published_at
        .as_deref()
        .or(r.created_at.as_deref())
        .and_then(crate::util::parse_rfc3339);
    Release {
        tag: r.tag_name,
        published_at,
        assets: r
            .assets
            .into_iter()
            .map(|a| Asset {
                name: a.name,
                url: a.browser_download_url,
                size: a.size,
            })
            .collect(),
    }
}

fn gitea_like_latest(base: &str, owner: &str, name: &str, token: Option<&str>) -> Result<Release> {
    let r: GiteaRelease = get_json(
        &format!("{base}/repos/{owner}/{name}/releases/latest"),
        token,
    )?;
    Ok(gitea_to_release(r))
}

fn gitea_like_tag(
    base: &str,
    owner: &str,
    name: &str,
    tag: &str,
    token: Option<&str>,
) -> Result<Release> {
    let r: GiteaRelease = get_json(
        &format!("{base}/repos/{owner}/{name}/releases/tags/{tag}"),
        token,
    )?;
    Ok(gitea_to_release(r))
}

fn gitea_like_list(
    base: &str,
    owner: &str,
    name: &str,
    token: Option<&str>,
) -> Result<Vec<Release>> {
    let rels: Vec<GiteaRelease> = get_json(
        &format!("{base}/repos/{owner}/{name}/releases?per_page=100"),
        token,
    )?;
    Ok(rels.into_iter().map(gitea_to_release).collect())
}

#[derive(Deserialize)]
struct GitlabRelease {
    tag_name: String,
    #[serde(default)]
    released_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    assets: GitlabAssets,
}

#[derive(Deserialize, Default)]
struct GitlabAssets {
    #[serde(default)]
    links: Vec<GitlabLink>,
}

#[derive(Deserialize)]
struct GitlabLink {
    name: String,
    url: String,
    #[serde(default)]
    direct_asset_url: Option<String>,
}

fn gitlab_to_release(r: GitlabRelease) -> Release {
    let published_at = r
        .released_at
        .as_deref()
        .or(r.created_at.as_deref())
        .and_then(crate::util::parse_rfc3339);
    Release {
        tag: r.tag_name,
        published_at,
        assets: r
            .assets
            .links
            .into_iter()
            .map(|l| Asset {
                name: l.name,
                url: l.direct_asset_url.unwrap_or(l.url),
                size: 0,
            })
            .collect(),
    }
}

fn gitlab_list(repo: &Repo, token: Option<&str>) -> Result<Vec<Release>> {
    let project = urlencode(&format!("{}/{}", repo.owner, repo.name));
    let url = format!("{}/projects/{}/releases", gitlab_base(&repo.host), project);
    let rels: Vec<GitlabRelease> = get_json(&url, token)?;
    Ok(rels.into_iter().map(gitlab_to_release).collect())
}

fn gitlab_latest(repo: &Repo, token: Option<&str>) -> Result<Release> {
    gitlab_list(repo, token)?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no releases found for {}/{}", repo.owner, repo.name))
}

fn gitlab_tag(repo: &Repo, tag: &str, token: Option<&str>) -> Result<Release> {
    let project = urlencode(&format!("{}/{}", repo.owner, repo.name));
    let url = format!(
        "{}/projects/{}/releases/{}",
        gitlab_base(&repo.host),
        project,
        tag
    );
    let r: GitlabRelease = get_json(&url, token)?;
    Ok(gitlab_to_release(r))
}

// percent-encode a gitlab project path so subgroups survive as a single id.
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_from_redirect_filename() {
        let v = |s| version_from_filename(s);
        // the ledger case: version lives in the redirect destination filename.
        assert_eq!(
            v("ledger-live-desktop-4.8.0-linux-x86_64.AppImage").as_deref(),
            Some("4.8.0")
        );
        assert_eq!(v("foo-1.2.3.AppImage").as_deref(), Some("1.2.3"));
        assert_eq!(v("app_2026.06.14_amd64.deb").as_deref(), Some("2026.06.14"));
        // arch tokens and bare extensions are not versions.
        assert_eq!(v("ledger-x86_64.AppImage"), None);
        assert_eq!(v("tool-linux.AppImage"), None);
    }

    #[test]
    fn parses_web_forge_override() {
        let (repo, tag) =
            parse_release("https://antigravity.google/releases", Some(Forge::Web)).unwrap();
        assert_eq!(repo.forge, Forge::Web);
        assert_eq!(repo.host, "antigravity.google");
        assert_eq!(tag, None);
    }
}
