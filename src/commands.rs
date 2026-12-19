use crate::archive::{self, ArchiveOpts};
use crate::cli::{Cli, Cmd, InstallArgs};
use crate::config;
use crate::desktop;
use crate::forge::{self, Asset, DirectMeta, Forge, Probed, Release, Repo};
use crate::state::{self, Package};
use crate::util;
use crate::web;
use anyhow::{Context, Result, anyhow, bail};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

struct Flags {
    yes: bool,
    dry_run: bool,
}

pub fn run(cli: Cli) -> Result<()> {
    let flags = Flags {
        yes: cli.yes,
        dry_run: cli.dry_run,
    };
    let token = cli.token.as_deref();
    match cli.cmd {
        Cmd::Query { url, forge } => query(&url, forge, token),
        Cmd::Install(args) => install(args, &flags, token),
        Cmd::Update { names } => update(names, &flags, token),
        Cmd::List { prefix } => list(prefix),
        Cmd::Info { names } => info(names),
        Cmd::Reintegrate { names } => reintegrate(names, &flags),
        Cmd::Disable { names } => set_disabled(names, true, &flags),
        Cmd::Enable { names } => set_disabled(names, false, &flags),
        Cmd::Uninstall { names } => uninstall(names, &flags),
    }
}

// a plain repo url lists releases (marking the latest, which install would use);
// a release url lists that release's assets (marking the one auto-selected here).
// non-forge html pages are scraped as web listings; direct file urls error.
fn query(url: &str, forge: Option<Forge>, token: Option<&str>) -> Result<()> {
    let url = forge::normalize_url(url);
    if forge.is_none() && forge::is_direct_url(&url) {
        return match forge::probe_url(&url)? {
            Probed::Web { final_url, html } => {
                let releases = web::releases_from_page(&final_url, &html)?;
                let repo = forge::parse_repo(&url, Some(Forge::Web))?;
                query_web_releases(&repo, &releases);
                Ok(())
            }
            Probed::Direct(_) => bail!("'{url}' is a direct download url, not a forge repository"),
        };
    }
    if forge == Some(Forge::Web) {
        let releases = web::list_releases(&url)?;
        let repo = forge::parse_repo(&url, Some(Forge::Web))?;
        query_web_releases(&repo, &releases);
        return Ok(());
    }
    let (repo, tag) = forge::parse_release(&url, forge)?;
    match tag {
        Some(t) => {
            let rel = forge::release_by_tag(&repo, &t, token)?;
            query_assets(&repo, &rel);
        }
        None => query_releases(&repo, token)?,
    }
    Ok(())
}

// web pages often expose a single current release (e.g. a download page); show
// its assets directly so the user can see what install will pick. multi-version
// indexes list all discovered versions like a forge repository.
fn query_web_releases(repo: &Repo, releases: &[Release]) {
    if releases.is_empty() {
        println!("no releases found");
        return;
    }
    if releases.len() == 1 {
        query_assets(repo, &releases[0]);
        return;
    }
    let default = releases.first().map(|r| r.tag.as_str());
    println!("{}/{} ({} releases)", repo.owner, repo.name, releases.len());
    for r in releases {
        let marker = if default == Some(r.tag.as_str()) {
            "*"
        } else {
            " "
        };
        println!("{marker} {:<28} {} assets", r.tag, r.assets.len());
    }
    println!("(* = latest; installed by `reap install`)");
}

fn query_releases(repo: &Repo, token: Option<&str>) -> Result<()> {
    let releases = forge::list_releases(repo, token)?;
    if releases.is_empty() {
        println!("no releases found");
        return Ok(());
    }
    let default = forge::latest_release(repo, token).ok().map(|r| r.tag);
    println!("{}/{} ({} releases)", repo.owner, repo.name, releases.len());
    for r in &releases {
        let marker = if default.as_deref() == Some(&r.tag) {
            "*"
        } else {
            " "
        };
        println!("{marker} {:<28} {} assets", r.tag, r.assets.len());
    }
    if default.is_some() {
        println!("(* = latest; installed by `reap install`)");
    }
    Ok(())
}

fn query_assets(repo: &Repo, rel: &Release) {
    let default = select_asset(&rel.assets, None).ok().map(|a| a.name.clone());
    println!(
        "{}/{} {} ({} assets)",
        repo.owner,
        repo.name,
        rel.tag,
        rel.assets.len()
    );
    for a in &rel.assets {
        let marker = if default.as_deref() == Some(&a.name) {
            "*"
        } else {
            " "
        };
        if a.size > 0 {
            println!("{marker} {:<48} {}", a.name, util::human_size(a.size));
        } else {
            println!("{marker} {}", a.name);
        }
    }
    if rel.assets.is_empty() {
        println!("  (no downloadable assets)");
    } else if default.is_some() {
        println!("(* = selected automatically by `reap install`)");
    }
}

fn install(mut args: InstallArgs, flags: &Flags, token: Option<&str>) -> Result<()> {
    args.url = forge::normalize_url(&args.url);
    if args.forge.is_none() && forge::is_direct_url(&args.url) {
        return match forge::probe_url(&args.url) {
            Ok(Probed::Web { final_url, html }) => {
                let page_icon = web::extract_page_icon(&final_url, &html);
                let releases = web::releases_from_page(&final_url, &html)?;
                let repo = forge::parse_repo(&args.url, Some(Forge::Web))?;
                let rel = pick_release(releases, args.tag.as_deref())?;
                install_release(args, flags, repo, rel, page_icon)
            }
            Ok(Probed::Direct(meta)) => install_direct(args, flags, meta),
            Err(_) => install_direct(args, flags, DirectMeta::default()),
        };
    }
    let repo = forge::parse_repo(&args.url, args.forge)?;
    let page_icon = (repo.forge == Forge::Web)
        .then(|| web::fetch_page_icon(&repo.url))
        .flatten();
    let rel = resolve_release(&repo, args.tag.as_deref(), token)?;
    install_release(args, flags, repo, rel, page_icon)
}

fn install_release(
    args: InstallArgs,
    flags: &Flags,
    repo: Repo,
    rel: Release,
    page_icon: Option<String>,
) -> Result<()> {
    let mut asset = select_asset(&rel.assets, args.r#match.as_deref())?.clone();
    if asset.size == 0
        && let Some(size) = forge::probe_size(&asset.url)
    {
        asset.size = size;
    }
    let fallback = if repo.forge == Forge::Web {
        web::asset_pkg_name(&asset.name, &repo.url)
    } else {
        repo.name.clone()
    };
    let pkg = derive_pkg_name(&args, &fallback);
    let dest = resolve_dest(args.dest.clone(), &pkg, &asset.name, args.bin.as_deref())?;
    let pkg = unique_key(&pkg, &dest)?;
    let want_desktop = decide_desktop(args.desktop, args.no_desktop, &asset.name, &dest);

    print_plan(
        &pkg,
        &repo,
        &rel,
        &asset,
        &dest,
        want_desktop,
        args.no_desktop,
        args.bin.as_deref(),
        args.bundle,
    );
    if !proceed(flags, "proceed with install?")? {
        return Ok(());
    }
    let installed_tag = perform_install(Plan {
        repo: &repo,
        rel: &rel,
        asset: &asset,
        pkg: &pkg,
        fallback_name: &fallback,
        dest: &dest,
        desktop: want_desktop,
        no_desktop: args.no_desktop,
        page_icon: page_icon.as_deref(),
        match_pat: args.r#match,
        tag_match: args.tag,
        bin: args.bin,
        bundle: args.bundle,
    })?;
    println!("installed {pkg} {installed_tag}");
    Ok(())
}

fn pick_release(releases: Vec<Release>, tag_pat: Option<&str>) -> Result<Release> {
    match tag_pat {
        Some(p) => {
            let m =
                util::Matcher::parse(p).with_context(|| format!("invalid tag pattern '{p}'"))?;
            releases
                .into_iter()
                .find(|r| m.matches(&r.tag))
                .ok_or_else(|| anyhow!("no release tag matched '{p}'"))
        }
        None => releases
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("no releases found")),
    }
}

// resolve which release to install: the latest whose tag matches the pattern
// (for monorepos that publish several release streams), else the forge's latest.
fn resolve_release(repo: &Repo, tag_pat: Option<&str>, token: Option<&str>) -> Result<Release> {
    match tag_pat {
        Some(p) => pick_release(forge::list_releases(repo, token)?, Some(p)),
        None => forge::latest_release(repo, token),
    }
}

#[allow(clippy::too_many_arguments)]
fn print_plan(
    pkg: &str,
    repo: &Repo,
    rel: &Release,
    asset: &Asset,
    dest: &Path,
    desktop: bool,
    no_desktop: bool,
    bin: Option<&str>,
    bundle: bool,
) {
    println!("install {pkg}:");
    println!("  source : {}", repo.url);
    println!("  release: {}", rel.tag);
    if asset.size > 0 {
        println!(
            "  asset  : {} ({})",
            asset.name,
            util::human_size(asset.size)
        );
    } else {
        println!("  asset  : {}", asset.name);
    }
    if archive::is_archive(&asset.name) {
        let mode = if bundle { "bundle" } else { "auto" };
        let what = bin
            .map(|b| format!("binary '{b}' ({mode})"))
            .unwrap_or_else(|| {
                if bundle {
                    "bundle".into()
                } else {
                    "binary or bundle".into()
                }
            });
        println!("  extract: {what}");
    }
    println!("  dest   : {}", dest.display());
    let desktop_plan = if desktop {
        "integrate launcher"
    } else if !no_desktop && archive::is_archive(&asset.name) {
        "auto (if desktop app)"
    } else {
        "no"
    };
    println!("  desktop: {desktop_plan}");
}

// the inputs needed to install or reinstall one package, shared by the install
// and update commands.
struct Plan<'a> {
    repo: &'a Repo,
    rel: &'a Release,
    asset: &'a Asset,
    pkg: &'a str,
    fallback_name: &'a str,
    dest: &'a Path,
    desktop: bool,
    no_desktop: bool,
    page_icon: Option<&'a str>,
    match_pat: Option<String>,
    tag_match: Option<String>,
    bin: Option<String>,
    bundle: bool,
}

// fetch the asset (extracting archives into a single binary or bundle), mark
// executable, optionally integrate a launcher, then record every parameter so
// a later `update` can reproduce this exact install.
fn perform_install(p: Plan) -> Result<String> {
    if let Some(parent) = p.dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let prev_bundle = state::load()
        .ok()
        .and_then(|s| s.packages.get(p.pkg).and_then(|old| old.bundle_dir.clone()));
    let tag = if p.repo.forge == Forge::Web && p.rel.tag == "latest" {
        forge::probe_direct(&p.asset.url)
            .ok()
            .and_then(|m| m.version)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| p.rel.tag.clone())
    } else {
        p.rel.tag.clone()
    };
    println!("fetching {} ...", p.asset.name);
    let bundle_dir = if archive::is_archive(&p.asset.name) {
        let opts = ArchiveOpts {
            bin_hint: p.bin.as_deref(),
            pkg: p.pkg,
            fallback_name: Some(p.fallback_name),
            force_bundle: p.bundle,
        };
        let installed = archive::install_from_archive(&p.asset.url, &p.asset.name, p.dest, &opts)?;
        if let Some(dir) = &installed.bundle_dir {
            println!("  bundle : {}", dir.display());
        }
        installed.bundle_dir
    } else {
        forge::download(&p.asset.url, p.dest, &p.asset.name)?;
        None
    };
    cleanup_stale_bundle(prev_bundle.as_deref(), bundle_dir.as_deref());
    let (desktop_file, icon_file) = finalize(
        p.dest,
        p.pkg,
        bundle_dir.as_deref(),
        p.desktop,
        p.no_desktop,
        p.page_icon,
    )?;
    let desktop_recorded = p.desktop || desktop_file.is_some();
    save_package(
        p.pkg,
        Package {
            url: p.repo.url.clone(),
            forge: Some(p.repo.forge),
            owner: p.repo.owner.clone(),
            repo: p.repo.name.clone(),
            r#match: p.match_pat,
            tag_match: p.tag_match,
            dest: path_str(p.dest),
            tag: tag.clone(),
            asset: p.asset.name.clone(),
            binary: p.bin,
            bundle: p.bundle || bundle_dir.is_some(),
            bundle_dir: bundle_dir.as_deref().map(path_str),
            direct: false,
            desktop: desktop_recorded,
            desktop_file,
            icon_file,
            disabled: false,
            installed_at: util::unix_now(),
        },
    )?;
    Ok(tag)
}

fn cleanup_stale_bundle(prev: Option<&str>, current: Option<&Path>) {
    if let Some(old) = prev
        && current.map(path_str).as_deref() != Some(old)
    {
        let _ = fs::remove_dir_all(old);
    }
}

// mark the installed binary executable and (optionally) build a launcher;
// shared by the forge, web, and direct install paths.
fn finalize(
    dest: &Path,
    pkg: &str,
    bundle_dir: Option<&Path>,
    want_desktop: bool,
    no_desktop: bool,
    page_icon: Option<&str>,
) -> Result<(Option<String>, Option<String>)> {
    util::make_executable(dest).with_context(|| format!("chmod +x {}", dest.display()))?;
    if let Some(dir) = bundle_dir {
        if no_desktop {
            return Ok((None, None));
        }
        return Ok(integrate_bundle_desktop(
            dir,
            dest,
            pkg,
            want_desktop,
            page_icon,
        ));
    }
    Ok(if want_desktop {
        integrate_desktop(dest, pkg)
    } else {
        (None, None)
    })
}

fn save_package(name: &str, package: Package) -> Result<()> {
    let mut s = state::load()?;
    s.packages.insert(name.to_string(), package);
    state::save(&s)
}

// choose a unique state key: reuse the one already pointing at this dest (an
// in-place reinstall), else the desired name, else desired-2, -3, ... so two
// same-named packages installed to different locations don't clobber each other.
fn unique_key(desired: &str, dest: &Path) -> Result<String> {
    let s = state::load()?;
    let dest_s = path_str(dest);
    if let Some((k, _)) = s.packages.iter().find(|(_, p)| p.dest == dest_s) {
        return Ok(k.clone());
    }
    if !s.packages.contains_key(desired) {
        return Ok(desired.to_string());
    }
    (2..10000)
        .map(|n| format!("{desired}-{n}"))
        .find(|cand| !s.packages.contains_key(cand))
        .with_context(|| format!("could not allocate a unique name for '{desired}'"))
}

// install straight from a download url (no forge release). the body is fetched
// once; the resolved filename decides whether to extract an archive, and the
// version token lets `update` detect changes.
fn install_direct(args: InstallArgs, flags: &Flags, probe: DirectMeta) -> Result<()> {
    let url = args.url.clone();
    let filename = probe
        .filename
        .clone()
        .unwrap_or_else(|| direct_basename(&url));
    let pkg = direct_pkg_name(&args, &filename);
    let dest = resolve_dest(args.dest.clone(), &pkg, &filename, args.bin.as_deref())?;
    let pkg = unique_key(&pkg, &dest)?;
    let want_desktop = decide_desktop(args.desktop, args.no_desktop, &filename, &dest);

    println!("install {pkg}:");
    println!("  source : {url}");
    println!("  file   : {filename}");
    if archive::is_archive(&filename) {
        let mode = if args.bundle { "bundle" } else { "auto" };
        let what = args
            .bin
            .as_deref()
            .map(|b| format!("binary '{b}' ({mode})"))
            .unwrap_or_else(|| {
                if args.bundle {
                    "bundle".into()
                } else {
                    "binary or bundle".into()
                }
            });
        println!("  extract: {what}");
    }
    println!("  dest   : {}", dest.display());
    println!(
        "  desktop: {}",
        if want_desktop {
            "integrate launcher"
        } else {
            "no"
        }
    );
    if !proceed(flags, "proceed with install?")? {
        return Ok(());
    }
    let version = fetch_direct(
        &url,
        &dest,
        &pkg,
        args.bin.as_deref(),
        args.bundle,
        want_desktop,
        args.no_desktop,
    )?;
    println!("installed {pkg} {version}");
    Ok(())
}

// download the url to dest (extracting an archive to its binary or bundle),
// integrate a launcher, and record the package. returns the version token.
fn fetch_direct(
    url: &str,
    dest: &Path,
    pkg: &str,
    bin: Option<&str>,
    bundle: bool,
    want_desktop: bool,
    no_desktop: bool,
) -> Result<String> {
    let prev_bundle = state::load()
        .ok()
        .and_then(|s| s.packages.get(pkg).and_then(|old| old.bundle_dir.clone()));
    let work = archive::work_dir("direct", pkg)?;
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let placed = place_direct(url, dest, pkg, bin, bundle, &work);
    let _ = fs::remove_dir_all(&work);
    let (filename, version, bundle_dir) = placed?;
    cleanup_stale_bundle(prev_bundle.as_deref(), bundle_dir.as_deref());

    let (desktop_file, icon_file) = finalize(
        dest,
        pkg,
        bundle_dir.as_deref(),
        want_desktop,
        no_desktop,
        None,
    )?;
    let desktop_recorded = want_desktop || desktop_file.is_some();
    save_package(
        pkg,
        Package {
            url: url.to_string(),
            forge: None,
            owner: String::new(),
            repo: pkg.to_string(),
            r#match: None,
            tag_match: None,
            dest: path_str(dest),
            tag: version.clone(),
            asset: filename,
            binary: bin.map(str::to_string),
            bundle: bundle || bundle_dir.is_some(),
            bundle_dir: bundle_dir.as_deref().map(path_str),
            direct: true,
            desktop: desktop_recorded,
            desktop_file,
            icon_file,
            disabled: false,
            installed_at: util::unix_now(),
        },
    )?;
    Ok(version)
}

fn place_direct(
    url: &str,
    dest: &Path,
    pkg: &str,
    bin: Option<&str>,
    bundle: bool,
    work: &Path,
) -> Result<(String, String, Option<PathBuf>)> {
    let tmp = work.join("download");
    println!("fetching {url} ...");
    let meta = forge::download_direct(url, &tmp, pkg)?;
    let filename = meta.filename.unwrap_or_else(|| pkg.to_string());
    let version = meta.version.unwrap_or_else(|| filename.clone());
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let bundle_dir = if archive::is_archive(&filename) {
        let archive_path = work.join(archive::file_name_of(&filename));
        fs::rename(&tmp, &archive_path)?;
        let fallback = web::asset_pkg_name(&filename, url);
        let opts = ArchiveOpts {
            bin_hint: bin,
            pkg,
            fallback_name: Some(&fallback),
            force_bundle: bundle,
        };
        let installed = archive::install_from_local_archive(&archive_path, dest, &opts)?;
        if let Some(dir) = &installed.bundle_dir {
            println!("  bundle : {}", dir.display());
        }
        installed.bundle_dir
    } else {
        util::atomic_replace(dest, |staged| {
            fs::copy(&tmp, staged).with_context(|| format!("installing to {}", dest.display()))?;
            util::make_executable(staged)
                .with_context(|| format!("chmod +x {}", dest.display()))?;
            Ok(())
        })?;
        None
    };
    Ok((filename, version, bundle_dir))
}

fn direct_pkg_name(args: &InstallArgs, filename: &str) -> String {
    let stripped = archive::strip_archive_ext(filename);
    let fallback = Path::new(stripped)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(stripped);
    derive_pkg_name(args, fallback)
}

// the human name/key for a package: an explicit --name, else the destination
// file's stem (what the user chose to call it), else the fallback (repo or
// archive filename). using the dest filename keeps keys meaningful and distinct
// for forks that would otherwise share a repo name.
fn derive_pkg_name(args: &InstallArgs, fallback: &str) -> String {
    if let Some(n) = &args.name {
        return n.clone();
    }
    dest_file_stem(args.dest.as_ref()).unwrap_or_else(|| fallback.to_ascii_lowercase())
}

fn dest_file_stem(dest: Option<&PathBuf>) -> Option<String> {
    let d = dest?;
    if d.to_string_lossy().ends_with('/') || d.is_dir() {
        return None;
    }
    d.file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

fn direct_basename(url: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("download")
        .to_string()
}

// best-effort: a failure here must not abort an otherwise successful install.
fn integrate_desktop(dest: &Path, pkg: &str) -> (Option<String>, Option<String>) {
    match desktop::integrate(dest, pkg) {
        Ok(Some(d)) => report_integrated(d),
        Ok(None) => {
            eprintln!("note: no .desktop entry in appimage; skipping launcher");
            (None, None)
        }
        Err(e) => {
            eprintln!("warning: desktop integration failed: {e:#}");
            (None, None)
        }
    }
}

fn integrate_bundle_desktop(
    bundle_dir: &Path,
    dest: &Path,
    pkg: &str,
    force: bool,
    fallback_icon_url: Option<&str>,
) -> (Option<String>, Option<String>) {
    match desktop::integrate_bundle(bundle_dir, dest, pkg, force, fallback_icon_url) {
        Ok(Some(d)) => report_integrated(d),
        Ok(None) => (None, None),
        Err(e) => {
            eprintln!("warning: desktop integration failed: {e:#}");
            (None, None)
        }
    }
}

fn report_integrated(d: desktop::Integrated) -> (Option<String>, Option<String>) {
    println!("  launcher: {}", d.desktop_file.display());
    if let Some(i) = &d.icon_file {
        println!("  icon    : {}", i.display());
    }
    (
        Some(path_str(&d.desktop_file)),
        d.icon_file.as_deref().map(path_str),
    )
}

struct UpdatePlan {
    name: String,
    repo: Repo,
    rel: Release,
    asset: Asset,
    fallback_name: String,
    dest: PathBuf,
    desktop: bool,
    match_pat: Option<String>,
    tag_match: Option<String>,
    bin: Option<String>,
    bundle: bool,
}

struct DirectUpdate {
    name: String,
    url: String,
    dest: PathBuf,
    desktop: bool,
    bin: Option<String>,
    bundle: bool,
}

enum Update {
    Forge(Box<UpdatePlan>),
    Direct(DirectUpdate),
}

// a failure on one package (a renamed upstream asset, a missing repo) must not
// block updates to the rest, so each package is planned and applied on its own
// and failures are reported together at the end. a forge refusing the client
// (rate limit, bad token) would fail every package alike, so it aborts.
fn update(names: Vec<String>, flags: &Flags, token: Option<&str>) -> Result<()> {
    let state = state::load()?;
    if state.packages.is_empty() {
        println!("no packages installed");
        return Ok(());
    }
    let targets = if names.is_empty() {
        state.packages.keys().cloned().collect()
    } else {
        names
    };
    let mut failed = Vec::new();
    let mut updates = Vec::new();
    for name in &targets {
        let planned = state
            .packages
            .get(name)
            .with_context(|| format!("'{name}' is not installed"))
            .and_then(|pkg| plan_update(name, pkg, token));
        match planned {
            Ok(Some(u)) => updates.push((name, u)),
            Ok(None) => {}
            Err(e) => report_failure(&mut failed, name, e)?,
        }
    }
    if updates.is_empty() && failed.is_empty() {
        println!("everything up to date");
    } else if !updates.is_empty() && proceed(flags, "apply updates?")? {
        for (name, u) in updates {
            match apply_update(u) {
                Ok(version) => println!("updated {name} to {version}"),
                Err(e) => report_failure(&mut failed, name, e)?,
            }
        }
    }
    if !failed.is_empty() {
        bail!(
            "{} package(s) failed to update: {}",
            failed.len(),
            failed.join(", ")
        );
    }
    Ok(())
}

// record a per-package failure, or hand back a fatal one to abort the update.
fn report_failure(failed: &mut Vec<String>, name: &str, e: anyhow::Error) -> Result<()> {
    if e.downcast_ref::<forge::Refused>().is_some() {
        return Err(e);
    }
    eprintln!("error: {name}: {e:#}");
    failed.push(name.to_string());
    Ok(())
}

// decide whether a package needs updating, reporting its status. none means it
// is already current or disabled.
fn plan_update(name: &str, pkg: &Package, token: Option<&str>) -> Result<Option<Update>> {
    if pkg.disabled {
        println!("{name}: skipped (disabled)");
        return Ok(None);
    }
    if pkg.direct {
        if direct_up_to_date(pkg) {
            println!("{name}: up to date");
            return Ok(None);
        }
        println!("{name}: update available (direct)");
        return Ok(Some(Update::Direct(DirectUpdate {
            name: name.to_string(),
            url: pkg.url.clone(),
            dest: PathBuf::from(&pkg.dest),
            desktop: pkg.desktop,
            bin: pkg.binary.clone(),
            bundle: pkg.bundle,
        })));
    }
    let repo = forge::parse_repo(&pkg.url, pkg.forge)?;
    let rel = resolve_release(&repo, pkg.tag_match.as_deref(), token)?;
    let asset = select_asset(&rel.assets, pkg.r#match.as_deref())?.clone();
    let effective_tag = if repo.forge == Forge::Web && rel.tag == "latest" {
        forge::probe_direct(&asset.url)
            .ok()
            .and_then(|m| m.version)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| rel.tag.clone())
    } else {
        rel.tag.clone()
    };
    if effective_tag == pkg.tag {
        println!("{name}: up to date ({})", pkg.tag);
        return Ok(None);
    }
    let fallback_name = if repo.forge == Forge::Web {
        web::asset_pkg_name(&asset.name, &repo.url)
    } else {
        repo.name.clone()
    };
    println!("{name}: {} -> {} ({})", pkg.tag, effective_tag, asset.name);
    Ok(Some(Update::Forge(Box::new(UpdatePlan {
        name: name.to_string(),
        repo,
        rel,
        asset,
        fallback_name,
        dest: PathBuf::from(&pkg.dest),
        desktop: pkg.desktop,
        match_pat: pkg.r#match.clone(),
        tag_match: pkg.tag_match.clone(),
        bin: pkg.binary.clone(),
        bundle: pkg.bundle,
    }))))
}

// install a planned update, returning the version now installed.
fn apply_update(u: Update) -> Result<String> {
    match u {
        Update::Forge(p) => {
            let page_icon = (p.repo.forge == Forge::Web && p.desktop)
                .then(|| web::fetch_page_icon(&p.repo.url))
                .flatten();
            perform_install(Plan {
                repo: &p.repo,
                rel: &p.rel,
                asset: &p.asset,
                pkg: &p.name,
                fallback_name: &p.fallback_name,
                dest: &p.dest,
                desktop: p.desktop,
                no_desktop: !p.desktop,
                page_icon: page_icon.as_deref(),
                match_pat: p.match_pat,
                tag_match: p.tag_match,
                bin: p.bin,
                bundle: p.bundle,
            })
        }
        Update::Direct(d) => fetch_direct(
            &d.url,
            &d.dest,
            &d.name,
            d.bin.as_deref(),
            d.bundle,
            d.desktop,
            !d.desktop,
        ),
    }
}

// a direct package is current only when we can read a version token and it
// matches the stored one; an unreadable token forces a refresh.
fn direct_up_to_date(pkg: &Package) -> bool {
    match forge::probe_direct(&pkg.url).ok().and_then(|m| m.version) {
        Some(v) if !v.is_empty() => v == pkg.tag,
        _ => false,
    }
}

// a package belongs to a `list` prefix when its install path is the prefix
// itself or sits beneath it. matching is component-wise (Path::starts_with) so a
// "/foo/bin" prefix never captures a "/foo/binary" dest.
fn under_prefix(dest: &str, prefix: &Path) -> bool {
    Path::new(dest).starts_with(prefix)
}

fn list(prefix: Option<PathBuf>) -> Result<()> {
    let s = state::load()?;
    if s.packages.is_empty() {
        println!("no packages installed");
        return Ok(());
    }
    let prefix = prefix.map(util::expand_tilde);
    // dest and url each get their own line so entries do not wrap on an
    // 80-column window; the header carries the install date (info has the full
    // timestamp) to keep that line short even for a long version tag.
    let mut shown = 0;
    for (name, p) in &s.packages {
        if prefix
            .as_deref()
            .is_some_and(|pre| !under_prefix(&p.dest, pre))
        {
            continue;
        }
        if shown > 0 {
            println!();
        }
        let status = if p.disabled { " [disabled]" } else { "" };
        println!(
            "{name} {}{status} (installed {})",
            p.tag,
            &util::format_utc(p.installed_at)[..10]
        );
        println!("    {}", p.dest);
        println!("    {}", p.url);
        shown += 1;
    }
    if shown == 0 {
        println!("no packages under {}", prefix.unwrap().display());
    }
    Ok(())
}

// dump every recorded parameter for the named packages (or all of them), so the
// exact configuration an `update` will reuse is visible.
fn info(names: Vec<String>) -> Result<()> {
    let s = state::load()?;
    if s.packages.is_empty() {
        println!("no packages installed");
        return Ok(());
    }
    let names: Vec<String> = if names.is_empty() {
        s.packages.keys().cloned().collect()
    } else {
        names
    };
    for (i, name) in names.iter().enumerate() {
        let Some(p) = s.packages.get(name) else {
            eprintln!("{name}: not installed");
            continue;
        };
        if i > 0 {
            println!();
        }
        print_package(name, p);
    }
    Ok(())
}

fn print_package(name: &str, p: &Package) {
    let forge = if p.direct {
        "direct".to_string()
    } else {
        p.forge
            .map(|f| format!("{f:?}"))
            .unwrap_or_else(|| "?".into())
    };
    println!("{name}:");
    println!("  url        : {}", p.url);
    println!("  forge      : {forge}");
    println!("  owner/repo : {}/{}", p.owner, p.repo);
    println!(
        "  match      : {}",
        p.r#match.as_deref().unwrap_or("(auto)")
    );
    println!(
        "  tag match  : {}",
        p.tag_match.as_deref().unwrap_or("(latest)")
    );
    println!("  bin        : {}", p.binary.as_deref().unwrap_or("(auto)"));
    println!("  asset      : {}", p.asset);
    println!("  tag        : {}", p.tag);
    println!("  dest       : {}", p.dest);
    if let Some(b) = &p.bundle_dir {
        println!("  bundle     : {b}");
    }
    println!("  desktop    : {}", p.desktop);
    if let Some(d) = &p.desktop_file {
        println!("  launcher   : {d}");
    }
    if let Some(i) = &p.icon_file {
        println!("  icon       : {i}");
    }
    println!("  disabled   : {}", p.disabled);
    println!("  installed  : {}", util::format_utc(p.installed_at));
}

fn set_disabled(names: Vec<String>, disabled: bool, flags: &Flags) -> Result<()> {
    let verb = if disabled { "disable" } else { "enable" };
    let past = if disabled { "disabled" } else { "enabled" };
    if names.is_empty() {
        bail!("specify at least one package to {verb}");
    }
    let mut s = state::load()?;
    for name in &names {
        let Some(pkg) = s.packages.get(name) else {
            eprintln!("{name}: not installed");
            continue;
        };
        if pkg.disabled == disabled {
            println!("{name}: already {past}");
            continue;
        }
        println!("{verb} {name}:");
        println!("  dest : {}", pkg.dest);
        if !proceed(flags, &format!("{verb} updates for {name}?"))? {
            continue;
        }
        if let Some(pkg) = s.packages.get_mut(name) {
            pkg.disabled = disabled;
        }
        state::save(&s)?;
        println!("{past} {name}");
    }
    Ok(())
}

fn uninstall(names: Vec<String>, flags: &Flags) -> Result<()> {
    if names.is_empty() {
        bail!("specify at least one package to uninstall");
    }
    let mut s = state::load()?;
    for name in &names {
        let Some(pkg) = s.packages.get(name) else {
            eprintln!("{name}: not installed");
            continue;
        };
        println!("uninstall {name}:");
        println!("  remove : {}", pkg.dest);
        if let Some(b) = &pkg.bundle_dir {
            println!("  remove : {b}");
        }
        if let Some(d) = &pkg.desktop_file {
            println!("  remove : {d}");
        }
        if let Some(i) = &pkg.icon_file {
            println!("  remove : {i}");
        }
        if !proceed(flags, "proceed?")? {
            continue;
        }
        let _ = fs::remove_file(&pkg.dest);
        if let Some(b) = &pkg.bundle_dir {
            let _ = fs::remove_dir_all(b);
        }
        desktop::remove(pkg.desktop_file.as_deref(), pkg.icon_file.as_deref());
        s.packages.remove(name);
        state::save(&s)?;
        println!("uninstalled {name}");
    }
    Ok(())
}

// rebuild desktop launchers from the recorded binaries, so existing installs
// pick up launcher/icon improvements. with no names, every appimage package is
// refreshed; named packages are attempted regardless.
fn reintegrate(names: Vec<String>, flags: &Flags) -> Result<()> {
    let mut s = state::load()?;
    if s.packages.is_empty() {
        println!("no packages installed");
        return Ok(());
    }
    let targets: Vec<String> = if names.is_empty() {
        s.packages
            .iter()
            .filter(|(_, p)| {
                is_appimage(&p.asset)
                    || p.desktop
                    || p.bundle_dir
                        .as_deref()
                        .is_some_and(|d| desktop::is_gui_bundle(Path::new(d)))
            })
            .map(|(n, _)| n.clone())
            .collect()
    } else {
        names
    };
    if targets.is_empty() {
        println!("no appimage or desktop bundle packages to integrate");
        return Ok(());
    }
    for name in &targets {
        let Some(pkg) = s.packages.get(name) else {
            eprintln!("{name}: not installed");
            continue;
        };
        println!("reintegrate {name}:");
        println!("  binary : {}", pkg.dest);
        if !proceed(flags, "recreate desktop launcher?")? {
            continue;
        }
        desktop::remove(pkg.desktop_file.as_deref(), pkg.icon_file.as_deref());
        let dest = PathBuf::from(&pkg.dest);
        let (desktop_file, icon_file) = match &pkg.bundle_dir {
            Some(bdir) => {
                let page_icon = (pkg.forge == Some(Forge::Web))
                    .then(|| web::fetch_page_icon(&pkg.url))
                    .flatten();
                integrate_bundle_desktop(Path::new(bdir), &dest, name, true, page_icon.as_deref())
            }
            None => integrate_desktop(&dest, name),
        };
        let integrated = desktop_file.is_some();
        if let Some(pkg) = s.packages.get_mut(name) {
            pkg.desktop = integrated;
            pkg.desktop_file = desktop_file;
            pkg.icon_file = icon_file;
        }
        state::save(&s)?;
        if integrated {
            println!("reintegrated {name}");
        }
    }
    Ok(())
}

// pick the single asset to install. with -a, filter by its matcher (a glob, or
// a /.../ regex); without it, drop everything that is not a single-binary install
// for this host (checksums, docs, other-os/other-arch artifacts, distro
// packages). a still-ambiguous set is narrowed by dropping foreign-arch builds
// and preferring the host arch; only a single remaining asset is accepted.
fn select_asset<'a>(assets: &'a [Asset], pat: Option<&str>) -> Result<&'a Asset> {
    if assets.is_empty() {
        bail!("release has no assets");
    }
    let candidates: Vec<&Asset> = match pat {
        Some(p) => {
            let m =
                util::Matcher::parse(p).with_context(|| format!("invalid match pattern '{p}'"))?;
            assets.iter().filter(|a| m.matches(&a.name)).collect()
        }
        None => assets.iter().filter(|a| is_selectable(&a.name)).collect(),
    };
    if candidates.is_empty() {
        match pat {
            Some(p) => bail!("no assets matched '{p}'"),
            None => bail!(
                "no installable asset for this host in this release; \
                 use -a to pick one, or --tag to choose another release"
            ),
        }
    }
    let narrowed = narrow_candidates(candidates);
    match narrowed.len() {
        1 => Ok(narrowed[0]),
        _ => bail!(
            "{} assets matched; narrow with -a (or --bin for archives):\n{}",
            narrowed.len(),
            narrowed
                .iter()
                .map(|a| format!("  {}", a.name))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

// keep the largest set that is still unambiguous: drop foreign-arch builds, then
// prefer ones explicitly tagged with the host arch. each step is skipped if it
// would empty the set, so an arch-less asset (e.g. Foo-1.2.3.AppImage) survives.
fn narrow_candidates(candidates: Vec<&Asset>) -> Vec<&Asset> {
    if candidates.len() == 1 {
        return candidates;
    }
    let native: Vec<&Asset> = candidates
        .iter()
        .copied()
        .filter(|a| !is_foreign_arch(&a.name.to_ascii_lowercase()))
        .collect();
    let pool = if native.is_empty() {
        candidates
    } else {
        native
    };
    if pool.len() == 1 {
        return pool;
    }
    let by_arch: Vec<&Asset> = pool
        .iter()
        .copied()
        .filter(|a| {
            let n = a.name.to_ascii_lowercase();
            arch_tokens().iter().any(|t| contains_token(&n, t))
        })
        .collect();
    if by_arch.is_empty() { pool } else { by_arch }
}

// whether an asset is plausibly a single-binary install for the current host.
fn is_selectable(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !is_auxiliary(&n) && !is_foreign(&n) && !is_package_format(&n) && !is_foreign_arch(&n)
}

// checksums, signatures, documentation, and build metadata are never installed.
fn is_auxiliary(n: &str) -> bool {
    const SUFFIXES: [&str; 15] = [
        ".sha256",
        ".sha512",
        ".sha1",
        ".md5",
        ".asc",
        ".sig",
        ".pem",
        ".sbom",
        ".txt",
        ".md",
        ".rhai",
        ".zsync",
        ".yml",
        ".yaml",
        ".blockmap",
    ];
    if SUFFIXES.iter().any(|s| n.ends_with(s))
        || n.contains("sha256sums")
        || n.contains("checksums")
    {
        return true;
    }
    const STEMS: [&str; 6] = [
        "license",
        "readme",
        "changelog",
        "notice",
        "authors",
        "copying",
    ];
    let stem = n.rsplit('/').next().unwrap_or(n);
    STEMS.iter().any(|s| stem.starts_with(s))
}

// distro and mobile package formats are not single binaries for a linux desktop.
fn is_package_format(n: &str) -> bool {
    const EXTS: [&str; 10] = [
        ".deb", ".rpm", ".flatpak", ".snap", ".appx", ".apk", ".apks", ".aab", ".xapk", ".ipa",
    ];
    EXTS.iter().any(|e| n.ends_with(e))
}

// reject assets built for an operating system other than the host.
fn is_foreign(n: &str) -> bool {
    let (tokens, exts) = foreign_markers();
    tokens.iter().any(|t| contains_token(n, t)) || exts.iter().any(|e| n.ends_with(e))
}

// reject assets explicitly tagged with a non-host cpu arch (e.g. an arm64 build
// on x86_64). assets with no arch token are kept; they are assumed host-native.
fn is_foreign_arch(n: &str) -> bool {
    let host = arch_tokens();
    if host.iter().any(|t| contains_token(n, t)) {
        return false;
    }
    ALL_ARCH_TOKENS.iter().any(|t| {
        if host.contains(t) {
            return false;
        }
        // some download pages label 64-bit arm as "linux-arm"; keep it on
        // aarch64 hosts so it survives when no explicit arm64 build exists.
        if std::env::consts::ARCH == "aarch64" && *t == "arm" {
            return false;
        }
        contains_token(n, t)
    })
}

fn foreign_markers() -> (&'static [&'static str], &'static [&'static str]) {
    match std::env::consts::OS {
        "linux" => (
            &[
                "darwin",
                "macos",
                "mac",
                "apple",
                "osx",
                "windows",
                "win",
                "win32",
                "win64",
                "android",
                "freebsd",
                "openbsd",
                "netbsd",
                "dragonfly",
                "solaris",
                "illumos",
                "aix",
                "plan9",
                "hurd",
            ],
            &[".dmg", ".pkg", ".exe", ".msi"],
        ),
        "macos" => (
            &[
                "linux", "windows", "win", "android", "freebsd", "openbsd", "netbsd",
            ],
            &[".exe", ".msi", ".deb", ".rpm", ".appimage"],
        ),
        "windows" => (
            &[
                "linux", "darwin", "macos", "mac", "apple", "osx", "android", "freebsd", "openbsd",
                "netbsd",
            ],
            &[".dmg", ".pkg", ".deb", ".rpm", ".appimage"],
        ),
        _ => (&[], &[]),
    }
}

fn arch_tokens() -> &'static [&'static str] {
    match std::env::consts::ARCH {
        "x86_64" => &["x86_64", "amd64", "x64"],
        "aarch64" => &["aarch64", "arm64"],
        "x86" => &["i686", "i386", "x86", "386"],
        "arm" => &["armv7l", "armv7", "armhf", "armv6l", "arm"],
        _ => &[],
    }
}

const ALL_ARCH_TOKENS: &[&str] = &[
    "x86_64",
    "amd64",
    "x64",
    "aarch64",
    "arm64",
    "arm",
    "i686",
    "i386",
    "x86",
    "386",
    "armv7l",
    "armv7",
    "armhf",
    "armv6l",
    "ppc64le",
    "ppc64",
    "riscv64",
    "s390x",
    "loong64",
    "loongarch64",
    "mips",
    "mips64",
    "mips64le",
    "mipsle",
];

// substring match where the token is bounded by non-alphanumeric characters (or
// string ends), so "mac" matches "App-mac.zip" but not "macchanger", and
// "arm" does not match "armv7l".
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

// a -d ending in '/' or naming an existing directory installs into it; otherwise
// -d is the literal destination file. inside a directory, an archive is stored
// under its binary name (the hint or package), other assets under their own name.
fn resolve_dest(
    dest: Option<PathBuf>,
    pkg: &str,
    asset_name: &str,
    bin: Option<&str>,
) -> Result<PathBuf> {
    match dest {
        Some(d) => {
            let is_dir = d.to_string_lossy().ends_with('/') || d.is_dir();
            let d = util::expand_tilde(d);
            if !is_dir {
                return Ok(d);
            }
            let name = if archive::is_archive(asset_name) {
                bin.unwrap_or(pkg)
            } else {
                asset_name
            };
            Ok(d.join(name))
        }
        None => Ok(config::bin_dir()?.join(pkg)),
    }
}

fn decide_desktop(force: bool, disable: bool, asset_name: &str, dest: &Path) -> bool {
    let dest_name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("");
    !disable && (force || is_appimage(asset_name) || is_appimage(dest_name))
}

// matches a bare appimage and one delivered inside an archive (foo.AppImage.tar.gz).
fn is_appimage(name: &str) -> bool {
    name.to_ascii_lowercase().contains(".appimage")
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// returns false when the action should be skipped (dry-run, or a declined
// prompt). -y bypasses the prompt; -n reports intent and changes nothing.
fn proceed(flags: &Flags, prompt: &str) -> Result<bool> {
    if flags.dry_run {
        println!("[dry-run] {prompt} (no changes made)");
        return Ok(false);
    }
    if flags.yes {
        return Ok(true);
    }
    print!("{prompt} [Y/n] ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    // default yes: an empty answer proceeds; only an explicit no declines.
    Ok(!matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "n" | "no"
    ))
}

// pure-function regression tests for asset selection: a table of real-world
// release manifests must each resolve to exactly the intended host binary, with
// no risk of picking up a checksum, doc, or wrong-platform artifact.
#[cfg(test)]
mod tests {
    use super::*;

    fn assets(names: &[&str]) -> Vec<Asset> {
        names
            .iter()
            .map(|n| Asset {
                name: (*n).to_string(),
                url: String::new(),
                size: 0,
            })
            .collect()
    }

    fn pick(list: &[Asset]) -> Option<String> {
        select_asset(list, None).ok().map(|a| a.name.clone())
    }

    #[test]
    fn auto_selects_one_binary_per_real_release() {
        // expectations are written for an x86_64 host.
        if std::env::consts::ARCH != "x86_64" {
            return;
        }
        let cases: &[(&[&str], &str)] = &[
            (&["Foo-1.2.3.AppImage"], "Foo-1.2.3.AppImage"),
            (
                &["Tolaria_1.0.0_amd64.AppImage"],
                "Tolaria_1.0.0_amd64.AppImage",
            ),
            // electron-builder: arch-less linux appimage amid yml/blockmap/other-arch.
            (
                &[
                    "latest-linux.yml",
                    "latest-mac.yml",
                    "latest.yml",
                    "Patchwork-3.18.1-arm64.AppImage",
                    "Patchwork-3.18.1-armv7l.AppImage",
                    "Patchwork-3.18.1-mac.zip",
                    "Patchwork-3.18.1.AppImage",
                    "Patchwork-3.18.1.dmg.blockmap",
                    "Patchwork-Setup-3.18.1.exe.blockmap",
                ],
                "Patchwork-3.18.1.AppImage",
            ),
            // appimage inside a tarball, surrounded by other-os/package assets.
            (
                &[
                    "gossip-0.14.0-Darwin-arm64.dmg",
                    "gossip-0.14.0-Darwin-x86_64.dmg",
                    "gossip-x86_64.AppImage.tar.gz",
                    "gossip.0.14.0.flatpak",
                    "gossip.0.14.0.msi",
                    "gossip_0.14.0-1_amd64.deb",
                    "sha256sums.txt",
                    "changelog-0.14.0.txt",
                    "LICENSE.txt",
                    "README.txt",
                ],
                "gossip-x86_64.AppImage.tar.gz",
            ),
            // cargo-dist style triples for several platforms.
            (
                &[
                    "maki-v0.3.17-aarch64-apple-darwin.tar.gz",
                    "maki-v0.3.17-aarch64-unknown-linux-musl.tar.gz",
                    "maki-v0.3.17-x86_64-apple-darwin.tar.gz",
                    "maki-v0.3.17-x86_64-pc-windows-msvc.zip",
                    "maki-v0.3.17-x86_64-unknown-linux-musl.tar.gz",
                    "sha256sums.txt",
                ],
                "maki-v0.3.17-x86_64-unknown-linux-musl.tar.gz",
            ),
            (
                &[
                    "ripgrep-14.1.0-aarch64-unknown-linux-gnu.tar.gz",
                    "ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz",
                    "ripgrep-14.1.0-x86_64-pc-windows-msvc.zip",
                    "ripgrep-14.1.0-x86_64-apple-darwin.tar.gz",
                ],
                "ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz",
            ),
            // goreleaser style os_arch names plus a checksums file.
            (
                &[
                    "tool_1.0.0_linux_amd64.tar.gz",
                    "tool_1.0.0_linux_arm64.tar.gz",
                    "tool_1.0.0_darwin_amd64.tar.gz",
                    "tool_1.0.0_windows_amd64.zip",
                    "checksums.txt",
                ],
                "tool_1.0.0_linux_amd64.tar.gz",
            ),
            // web release page with parent-prefixed platform dirs (antigravity style).
            (
                &[
                    "darwin-arm/Antigravity.dmg",
                    "darwin-x64/Antigravity.dmg",
                    "windows-x64/Antigravity-x64.exe",
                    "windows-arm/Antigravity-arm64.exe",
                    "linux-x64/Antigravity.tar.gz",
                    "linux-arm/Antigravity.tar.gz",
                ],
                "linux-x64/Antigravity.tar.gz",
            ),
            // go.dev/dl style with src tarball and 386/armv6l/ppc64le/freebsd builds.
            (
                &[
                    "go1.27.4.src.tar.gz",
                    "go1.27.4.darwin-arm64.tar.gz",
                    "go1.27.4.windows-amd64.msi",
                    "go1.27.4.freebsd-amd64.tar.gz",
                    "go1.27.4.linux-386.tar.gz",
                    "go1.27.4.linux-arm64.tar.gz",
                    "go1.27.4.linux-armv6l.tar.gz",
                    "go1.27.4.linux-amd64.tar.gz",
                ],
                "go1.27.4.linux-amd64.tar.gz",
            ),
            // ziglang.org/download style with source, bootstrap, and freebsd builds.
            (
                &[
                    "zig-0.17.1.tar.xz",
                    "zig-bootstrap-0.17.1.tar.xz",
                    "zig-x86_64-freebsd-0.17.1.tar.xz",
                    "zig-aarch64-linux-0.17.1.tar.xz",
                    "zig-arm-linux-0.17.1.tar.xz",
                    "zig-x86_64-linux-0.17.1.tar.xz",
                ],
                "zig-x86_64-linux-0.17.1.tar.xz",
            ),
        ];
        for (names, expected) in cases {
            let list = assets(names);
            assert_eq!(pick(&list).as_deref(), Some(*expected), "assets: {names:?}");
        }
    }

    #[test]
    fn auto_errors_when_genuinely_ambiguous() {
        if std::env::consts::ARCH != "x86_64" {
            return;
        }
        // two distinct host binaries; reap must refuse rather than guess.
        let list = assets(&["app-linux-x86_64.tar.gz", "app-linux-x86_64.AppImage"]);
        assert!(select_asset(&list, None).is_err());
    }

    #[test]
    fn list_prefix_matches_on_path_boundaries() {
        let bin = Path::new("/opt/u/.local/bin");
        assert!(under_prefix("/opt/u/.local/bin/maki", bin));
        assert!(under_prefix("/opt/u/.local/bin", bin));
        assert!(under_prefix(
            "/opt/u/.local/bin/maki",
            Path::new("/opt/u/.local/bin/")
        ));
        assert!(!under_prefix("/opt/u/.local/binary/x", bin));
        assert!(!under_prefix("/opt/u/AppImages/x.appimage", bin));
    }

    #[test]
    fn token_matching_respects_word_boundaries() {
        assert!(contains_token("app-mac.zip", "mac"));
        assert!(!contains_token("macchanger-linux-x86_64", "mac"));
        assert!(!contains_token("patchwork-armv7l.appimage", "arm"));
        assert!(contains_token("patchwork-arm.appimage", "arm"));
        assert!(contains_token("foo-x86_64.tar.gz", "x86_64"));
    }
}
