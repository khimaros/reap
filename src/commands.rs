use crate::archive;
use crate::cli::{Cli, Cmd, InstallArgs};
use crate::config;
use crate::desktop;
use crate::forge::{self, Asset, Forge, Release, Repo};
use crate::state::{self, Package};
use crate::util;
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
        Cmd::Uninstall { names } => uninstall(names, &flags),
    }
}

// a plain repo url lists releases (marking the latest, which install would use);
// a release url lists that release's assets (marking the one auto-selected here).
fn query(url: &str, forge: Option<Forge>, token: Option<&str>) -> Result<()> {
    let url = forge::normalize_url(url);
    if forge.is_none() && forge::is_direct_url(&url) {
        bail!("'{url}' is a direct download url, not a forge repository");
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
        println!("{marker} {:<48} {}", a.name, util::human_size(a.size));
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
        return install_direct(args, flags);
    }
    let repo = forge::parse_repo(&args.url, args.forge)?;
    let rel = resolve_release(&repo, args.tag.as_deref(), token)?;
    let asset = select_asset(&rel.assets, args.r#match.as_deref())?.clone();
    let pkg = derive_pkg_name(&args, &repo.name);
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
        args.bin.as_deref(),
    );
    if !proceed(flags, "proceed with install?")? {
        return Ok(());
    }
    perform_install(Plan {
        repo: &repo,
        rel: &rel,
        asset: &asset,
        pkg: &pkg,
        dest: &dest,
        desktop: want_desktop,
        match_pat: args.r#match,
        tag_match: args.tag,
        bin: args.bin,
    })?;
    println!("installed {pkg} {}", rel.tag);
    Ok(())
}

// resolve which release to install: the latest whose tag matches the pattern
// (for monorepos that publish several release streams), else the forge's latest.
fn resolve_release(repo: &Repo, tag_pat: Option<&str>, token: Option<&str>) -> Result<Release> {
    match tag_pat {
        Some(p) => {
            let m =
                util::Matcher::parse(p).with_context(|| format!("invalid tag pattern '{p}'"))?;
            forge::list_releases(repo, token)?
                .into_iter()
                .find(|r| m.matches(&r.tag))
                .ok_or_else(|| anyhow!("no release tag matched '{p}'"))
        }
        None => forge::latest_release(repo, token),
    }
}

fn print_plan(
    pkg: &str,
    repo: &Repo,
    rel: &Release,
    asset: &Asset,
    dest: &Path,
    desktop: bool,
    bin: Option<&str>,
) {
    println!("install {pkg}:");
    println!("  source : {}", repo.url);
    println!("  release: {}", rel.tag);
    println!(
        "  asset  : {} ({})",
        asset.name,
        util::human_size(asset.size)
    );
    if archive::is_archive(&asset.name) {
        let what = bin
            .map(|b| format!("binary '{b}'"))
            .unwrap_or_else(|| "single binary".into());
        println!("  extract: {what}");
    }
    println!("  dest   : {}", dest.display());
    println!(
        "  desktop: {}",
        if desktop { "integrate launcher" } else { "no" }
    );
}

// the inputs needed to install or reinstall one package, shared by the install
// and update commands.
struct Plan<'a> {
    repo: &'a Repo,
    rel: &'a Release,
    asset: &'a Asset,
    pkg: &'a str,
    dest: &'a Path,
    desktop: bool,
    match_pat: Option<String>,
    tag_match: Option<String>,
    bin: Option<String>,
}

// fetch the asset (extracting archives down to a single binary), mark it
// executable, optionally integrate a launcher, then record every parameter so a
// later `update` can reproduce this exact install.
fn perform_install(p: Plan) -> Result<()> {
    if let Some(parent) = p.dest.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    println!("fetching {} ...", p.asset.name);
    if archive::is_archive(&p.asset.name) {
        archive::install_from_archive(
            &p.asset.url,
            &p.asset.name,
            p.dest,
            p.bin.as_deref(),
            p.pkg,
        )?;
    } else {
        forge::download(&p.asset.url, p.dest, &p.asset.name)?;
    }
    let (desktop_file, icon_file) = finalize(p.dest, p.pkg, p.desktop)?;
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
            tag: p.rel.tag.clone(),
            asset: p.asset.name.clone(),
            binary: p.bin,
            direct: false,
            desktop: p.desktop,
            desktop_file,
            icon_file,
            installed_at: util::unix_now(),
        },
    )
}

// mark the installed file executable and (optionally) build a launcher; shared
// by the forge and direct install paths.
fn finalize(
    dest: &Path,
    pkg: &str,
    want_desktop: bool,
) -> Result<(Option<String>, Option<String>)> {
    util::make_executable(dest).with_context(|| format!("chmod +x {}", dest.display()))?;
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
fn install_direct(args: InstallArgs, flags: &Flags) -> Result<()> {
    let url = args.url.clone();
    let probe = forge::probe_direct(&url).unwrap_or_default();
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
        let what = args
            .bin
            .as_deref()
            .map(|b| format!("binary '{b}'"))
            .unwrap_or_else(|| "single binary".into());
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
    let version = fetch_direct(&url, &dest, &pkg, args.bin.as_deref(), want_desktop)?;
    println!("installed {pkg} {version}");
    Ok(())
}

// download the url to dest (extracting an archive to its binary), integrate a
// launcher, and record the package. returns the version token for messaging.
fn fetch_direct(
    url: &str,
    dest: &Path,
    pkg: &str,
    bin: Option<&str>,
    want_desktop: bool,
) -> Result<String> {
    let work = std::env::temp_dir().join(format!("reap-direct-{pkg}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let placed = place_direct(url, dest, pkg, bin, &work);
    let _ = fs::remove_dir_all(&work);
    let (filename, version) = placed?;

    let (desktop_file, icon_file) = finalize(dest, pkg, want_desktop)?;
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
            direct: true,
            desktop: want_desktop,
            desktop_file,
            icon_file,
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
    work: &Path,
) -> Result<(String, String)> {
    let tmp = work.join("download");
    println!("fetching {url} ...");
    let meta = forge::download_direct(url, &tmp, pkg)?;
    let filename = meta.filename.unwrap_or_else(|| pkg.to_string());
    let version = meta.version.unwrap_or_else(|| filename.clone());
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    if archive::is_archive(&filename) {
        let archive_path = work.join(archive::file_name_of(&filename));
        fs::rename(&tmp, &archive_path)?;
        archive::install_from_local_archive(&archive_path, dest, bin, pkg)?;
    } else {
        fs::copy(&tmp, dest).with_context(|| format!("installing to {}", dest.display()))?;
    }
    Ok((filename, version))
}

fn direct_pkg_name(args: &InstallArgs, filename: &str) -> String {
    let fallback = Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);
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
        Ok(Some(d)) => {
            println!("  launcher: {}", d.desktop_file.display());
            if let Some(i) = &d.icon_file {
                println!("  icon    : {}", i.display());
            }
            (
                Some(path_str(&d.desktop_file)),
                d.icon_file.as_deref().map(path_str),
            )
        }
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

struct UpdatePlan {
    name: String,
    repo: Repo,
    rel: Release,
    asset: Asset,
    dest: PathBuf,
    desktop: bool,
    match_pat: Option<String>,
    tag_match: Option<String>,
    bin: Option<String>,
}

struct DirectUpdate {
    name: String,
    url: String,
    dest: PathBuf,
    desktop: bool,
    bin: Option<String>,
}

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
    let mut plans = Vec::new();
    let mut direct_plans = Vec::new();
    for name in &targets {
        let pkg = state
            .packages
            .get(name)
            .with_context(|| format!("'{name}' is not installed"))?;
        if pkg.direct {
            if direct_up_to_date(pkg) {
                println!("{name}: up to date");
                continue;
            }
            println!("{name}: update available (direct)");
            direct_plans.push(DirectUpdate {
                name: name.clone(),
                url: pkg.url.clone(),
                dest: PathBuf::from(&pkg.dest),
                desktop: pkg.desktop,
                bin: pkg.binary.clone(),
            });
            continue;
        }
        let repo = forge::parse_repo(&pkg.url, pkg.forge)?;
        let rel = resolve_release(&repo, pkg.tag_match.as_deref(), token)?;
        if rel.tag == pkg.tag {
            println!("{name}: up to date ({})", pkg.tag);
            continue;
        }
        let asset = select_asset(&rel.assets, pkg.r#match.as_deref())?.clone();
        println!("{name}: {} -> {} ({})", pkg.tag, rel.tag, asset.name);
        plans.push(UpdatePlan {
            name: name.clone(),
            repo,
            rel,
            asset,
            dest: PathBuf::from(&pkg.dest),
            desktop: pkg.desktop,
            match_pat: pkg.r#match.clone(),
            tag_match: pkg.tag_match.clone(),
            bin: pkg.binary.clone(),
        });
    }
    if plans.is_empty() && direct_plans.is_empty() {
        println!("everything up to date");
        return Ok(());
    }
    if !proceed(flags, "apply updates?")? {
        return Ok(());
    }
    for p in plans {
        perform_install(Plan {
            repo: &p.repo,
            rel: &p.rel,
            asset: &p.asset,
            pkg: &p.name,
            dest: &p.dest,
            desktop: p.desktop,
            match_pat: p.match_pat,
            tag_match: p.tag_match,
            bin: p.bin,
        })?;
        println!("updated {} to {}", p.name, p.rel.tag);
    }
    for d in direct_plans {
        let version = fetch_direct(&d.url, &d.dest, &d.name, d.bin.as_deref(), d.desktop)?;
        println!("updated {} to {}", d.name, version);
    }
    Ok(())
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
        println!(
            "{name} {} (installed {})",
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
    println!("  desktop    : {}", p.desktop);
    if let Some(d) = &p.desktop_file {
        println!("  launcher   : {d}");
    }
    if let Some(i) = &p.icon_file {
        println!("  icon       : {i}");
    }
    println!("  installed  : {}", util::format_utc(p.installed_at));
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
            .filter(|(_, p)| is_appimage(&p.asset) || p.desktop)
            .map(|(n, _)| n.clone())
            .collect()
    } else {
        names
    };
    if targets.is_empty() {
        println!("no appimage packages to integrate");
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
        let (desktop_file, icon_file) = integrate_desktop(&dest, name);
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
    ALL_ARCH_TOKENS
        .iter()
        .any(|t| !host.contains(t) && contains_token(n, t))
}

fn foreign_markers() -> (&'static [&'static str], &'static [&'static str]) {
    match std::env::consts::OS {
        "linux" => (
            &[
                "darwin", "macos", "mac", "apple", "osx", "windows", "win", "win32", "win64",
                "android",
            ],
            &[".dmg", ".pkg", ".exe", ".msi"],
        ),
        "macos" => (
            &["linux", "windows", "win", "android"],
            &[".exe", ".msi", ".deb", ".rpm", ".appimage"],
        ),
        "windows" => (
            &["linux", "darwin", "macos", "mac", "apple", "osx", "android"],
            &[".dmg", ".pkg", ".deb", ".rpm", ".appimage"],
        ),
        _ => (&[], &[]),
    }
}

fn arch_tokens() -> &'static [&'static str] {
    match std::env::consts::ARCH {
        "x86_64" => &["x86_64", "amd64", "x64"],
        "aarch64" => &["aarch64", "arm64"],
        "x86" => &["i686", "i386", "x86"],
        "arm" => &["armv7l", "armv7", "armhf", "armv6l", "arm"],
        _ => &[],
    }
}

const ALL_ARCH_TOKENS: &[&str] = &[
    "x86_64", "amd64", "x64", "aarch64", "arm64", "i686", "i386", "x86", "armv7l", "armv7",
    "armhf", "armv6l", "ppc64le", "riscv64", "s390x",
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
        let bin = Path::new("/home/u/.local/bin");
        assert!(under_prefix("/home/u/.local/bin/maki", bin));
        assert!(under_prefix("/home/u/.local/bin", bin));
        assert!(under_prefix(
            "/home/u/.local/bin/maki",
            Path::new("/home/u/.local/bin/")
        ));
        assert!(!under_prefix("/home/u/.local/binary/x", bin));
        assert!(!under_prefix("/home/u/AppImages/x.appimage", bin));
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
