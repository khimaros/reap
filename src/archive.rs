use crate::config;
use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

// archive suffixes we can unpack. tar handles its own compression detection, so
// every tarball variant routes through the same command.
const TARBALL_SUFFIXES: [&str; 9] = [
    ".tar.gz",
    ".tgz",
    ".tar.xz",
    ".txz",
    ".tar.bz2",
    ".tbz2",
    ".tar.zst",
    ".tar.zstd",
    ".tar",
];

const SHARED_LIB_EXTS: [&str; 3] = [".so", ".dylib", ".dll"];

// runtime helper executables shipped alongside electron/chromium/gecko apps
// that are never the user-facing entrypoint binary.
const HELPER_BINS: [&str; 8] = [
    "chrome-sandbox",
    "chrome_crashpad_handler",
    "crashreporter",
    "minidump-analyzer",
    "pingsender",
    "updater",
    "glxtest",
    "vaapitest",
];

// packaging and documentation files that frequently sit next to a single cli
// binary in a tarball and should not trigger bundle mode.
const AUX_DIRS: [&str; 8] = [
    "doc",
    "docs",
    "man",
    "complete",
    "completions",
    "autocomplete",
    "bash-completion",
    "zsh",
];

const AUX_STEMS: [&str; 15] = [
    "readme",
    "license",
    "licence",
    "copying",
    "notice",
    "authors",
    "changelog",
    "history",
    "news",
    "install",
    "todo",
    "unlicense",
    "patents",
    "third_party",
    "credits",
];

const AUX_EXTS: [&str; 22] = [
    ".md", ".txt", ".rst", ".1", ".2", ".3", ".4", ".5", ".6", ".7", ".8", ".bash", ".fish",
    ".zsh", ".ps1", ".elv", ".nu", ".sig", ".asc", ".sha256", ".sha512", ".html",
];

pub struct ArchiveOpts<'a> {
    pub bin_hint: Option<&'a str>,
    pub pkg: &'a str,
    pub fallback_name: Option<&'a str>,
    pub force_bundle: bool,
}

pub struct Installed {
    pub bundle_dir: Option<PathBuf>,
}

pub fn is_tarball(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    TARBALL_SUFFIXES.iter().any(|s| n.ends_with(s))
}

pub fn is_archive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".zip") || is_tarball(&n)
}

// strip a trailing archive suffix (e.g. ".tar.gz" or ".zip") so direct urls
// derive clean package names instead of leaving ".tar".
pub fn strip_archive_ext(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        return &name[..name.len() - 4];
    }
    for s in TARBALL_SUFFIXES {
        if lower.ends_with(s) {
            return &name[..name.len() - s.len()];
        }
    }
    name
}

// download an archive, extract it in a staging dir on disk, and install either
// the single binary or the full bundle (symlinked at dest).
pub fn install_from_archive(
    url: &str,
    asset_name: &str,
    dest: &Path,
    opts: &ArchiveOpts,
) -> Result<Installed> {
    with_work(opts.pkg, |work| {
        let archive = work.join(file_name_of(asset_name));
        crate::forge::download(url, &archive, asset_name)?;
        extract_and_install(&archive, work, dest, opts)
    })
}

// extract an already-downloaded archive and install its binary or bundle. used
// by the direct-download path, where the body is fetched before its type is known.
pub fn install_from_local_archive(
    archive: &Path,
    dest: &Path,
    opts: &ArchiveOpts,
) -> Result<Installed> {
    with_work(opts.pkg, |work| {
        extract_and_install(archive, work, dest, opts)
    })
}

// stage archives under the bundles dir so large downloads stay off /tmp ramfs
// and bundle installation is an atomic same-filesystem rename.
pub fn work_dir(tag: &str, pkg: &str) -> Result<PathBuf> {
    let base = config::bundles_dir()?;
    fs::create_dir_all(&base).with_context(|| format!("creating {}", base.display()))?;
    Ok(base.join(format!(".{tag}-{pkg}-{}", std::process::id())))
}

fn with_work<T, F: FnOnce(&Path) -> Result<T>>(pkg: &str, f: F) -> Result<T> {
    let work = work_dir("work", pkg)?;
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let result = f(&work);
    let _ = fs::remove_dir_all(&work);
    result
}

fn extract_and_install(
    archive: &Path,
    work: &Path,
    dest: &Path,
    opts: &ArchiveOpts,
) -> Result<Installed> {
    let root = work.join("extract");
    fs::create_dir_all(&root)?;
    extract(archive, &root)?;
    let content = unwrap_root(&root)?;
    let bundle = opts.force_bundle || is_bundle(&content)?;
    let mut names = vec![opts.pkg];
    if let Some(fb) = opts.fallback_name
        && !fb.is_empty()
        && !fb.eq_ignore_ascii_case(opts.pkg)
    {
        names.push(fb);
    }
    let binary = find_binary(&content, opts.bin_hint, &names)?;
    if bundle {
        let dir = install_bundle(&content, &binary, dest, opts.pkg)?;
        Ok(Installed {
            bundle_dir: Some(dir),
        })
    } else {
        install_single(&binary, dest)?;
        Ok(Installed { bundle_dir: None })
    }
}

fn install_single(binary: &Path, dest: &Path) -> Result<()> {
    crate::util::atomic_replace(dest, |tmp| {
        fs::copy(binary, tmp).with_context(|| format!("installing to {}", dest.display()))?;
        crate::util::make_executable(tmp)
            .with_context(|| format!("chmod +x {}", dest.display()))?;
        Ok(())
    })
}

// move the extracted bundle tree into bundles_dir/<pkg> and symlink dest ->
// the chosen entry-point binary inside it. swaps via a backup dir so an error
// leaves any prior install intact.
fn install_bundle(content: &Path, binary: &Path, dest: &Path, pkg: &str) -> Result<PathBuf> {
    let rel_bin = binary
        .strip_prefix(content)
        .context("resolving binary path inside bundle")?
        .to_path_buf();
    let bundles = config::bundles_dir()?;
    fs::create_dir_all(&bundles).with_context(|| format!("creating {}", bundles.display()))?;
    let target = bundles.join(pkg);
    let backup = bundles.join(format!(".backup-{pkg}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&backup);
    let had_old = target.exists();
    if had_old {
        fs::rename(&target, &backup).with_context(|| format!("backing up {}", target.display()))?;
    }
    if let Err(e) = fs::rename(content, &target) {
        if had_old {
            let _ = fs::rename(&backup, &target);
        }
        return Err(e).with_context(|| format!("installing bundle to {}", target.display()));
    }
    if had_old {
        let _ = fs::remove_dir_all(&backup);
    }
    let bin_path = target.join(&rel_bin);
    crate::util::atomic_symlink(&bin_path, dest)?;
    Ok(target)
}

// strip a lone top-level directory (e.g. "Antigravity-x64/") so bundle paths
// stay stable across versions.
fn unwrap_root(root: &Path) -> Result<PathBuf> {
    let entries: Vec<_> = fs::read_dir(root)?.filter_map(|e| e.ok()).collect();
    if entries.len() == 1 && entries[0].file_type()?.is_dir() {
        return Ok(entries[0].path());
    }
    Ok(root.to_path_buf())
}

// an archive is a bundle when it ships runtime resources (shared libraries,
// data packs, app resources) alongside one or more runnable binaries. an
// archive holding an appimage stays single-binary so appimage integration runs.
fn is_bundle(root: &Path) -> Result<bool> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    if files.iter().any(|p| is_appimage_path(p)) {
        return Ok(false);
    }
    let mut has_runnable = false;
    let mut has_resource = false;
    for f in &files {
        let rel = f.strip_prefix(root).unwrap_or(f);
        if is_shared_lib(f) {
            has_resource = true;
        } else if is_executable(f) {
            has_runnable = true;
        } else if !is_auxiliary_file(rel) {
            has_resource = true;
        }
    }
    Ok(has_runnable && has_resource)
}

fn is_appimage_path(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase().contains(".appimage"))
        .unwrap_or(false)
}

fn is_shared_lib(p: &Path) -> bool {
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    SHARED_LIB_EXTS.iter().any(|e| lower.ends_with(e)) || lower.contains(".so.")
}

fn is_helper_bin(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .map(|n| HELPER_BINS.iter().any(|h| n.eq_ignore_ascii_case(h)))
        .unwrap_or(false)
}

// docs, licenses, manpages, and shell completions are not runtime resources.
fn is_auxiliary_file(rel: &Path) -> bool {
    let comps: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    if comps.len() > 1 {
        let dir = comps[0].to_ascii_lowercase();
        if AUX_DIRS.iter().any(|d| *d == dir) {
            return true;
        }
        // files inside runtime subdirectories (resources/, locales/, lib/, ...)
        // are never treated as top-level docs.
        return false;
    }
    let Some(name) = comps.first().map(|s| s.to_ascii_lowercase()) else {
        return true;
    };
    if name.starts_with('_') {
        return true;
    }
    AUX_STEMS.iter().any(|s| name.starts_with(s)) || AUX_EXTS.iter().any(|e| name.ends_with(e))
}

pub fn file_name_of(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

fn extract(archive: &Path, into: &Path) -> Result<()> {
    let lower = archive.to_string_lossy().to_ascii_lowercase();
    let ok = if lower.ends_with(".zip") {
        run(
            "unzip",
            &[
                OsStr::new("-q"),
                OsStr::new("-o"),
                archive.as_os_str(),
                OsStr::new("-d"),
                into.as_os_str(),
            ],
        )?
    } else {
        run(
            "tar",
            &[
                OsStr::new("-xf"),
                archive.as_os_str(),
                OsStr::new("-C"),
                into.as_os_str(),
            ],
        )?
    };
    if !ok {
        bail!("failed to extract {}", archive.display());
    }
    Ok(())
}

fn run(cmd: &str, args: &[&OsStr]) -> Result<bool> {
    let status = Command::new(cmd)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("running '{cmd}'; is it installed?"))?;
    Ok(status.success())
}

// choose the entry-point binary from the extracted tree. with a hint, match by
// relative path or file name; otherwise prefer runnable executables (excluding
// shared libraries), matching the package or fallback name, and favoring bin/
// entrypoints over root or deeply nested helper binaries.
fn find_binary(root: &Path, hint: Option<&str>, names: &[&str]) -> Result<PathBuf> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    if files.is_empty() {
        bail!("archive contained no files");
    }
    let pool = match hint {
        Some(h) => match_hint(root, &files, h)?,
        None => {
            let execs: Vec<PathBuf> = files
                .iter()
                .filter(|f| is_executable(f) && !is_shared_lib(f))
                .cloned()
                .collect();
            let non_helpers: Vec<PathBuf> = execs
                .iter()
                .filter(|f| !is_helper_bin(f))
                .cloned()
                .collect();
            if !non_helpers.is_empty() {
                non_helpers
            } else if !execs.is_empty() {
                execs
            } else {
                files
            }
        }
    };
    if pool.len() == 1 {
        return Ok(pool.into_iter().next().unwrap());
    }
    if hint.is_some()
        && let Some(best) = best_ranked(root, &pool)
    {
        return Ok(best);
    }
    for name in names {
        let named: Vec<PathBuf> = pool
            .iter()
            .filter(|f| file_name_eq_ci(f, name))
            .cloned()
            .collect();
        if let Some(best) = best_ranked(root, &named) {
            return Ok(best);
        }
    }
    let shallow: Vec<PathBuf> = pool
        .iter()
        .filter(|f| binary_rank(root, f) <= 1)
        .cloned()
        .collect();
    if shallow.len() == 1 {
        return Ok(shallow.into_iter().next().unwrap());
    }
    let display = if shallow.is_empty() { &pool } else { &shallow };
    bail!(
        "archive contains multiple files; choose one with --bin:\n{}",
        display
            .iter()
            .map(|f| format!("  {}", rel_display(root, f)))
            .collect::<Vec<_>>()
            .join("\n")
    )
}

fn match_hint(root: &Path, files: &[PathBuf], hint: &str) -> Result<Vec<PathBuf>> {
    let matches: Vec<PathBuf> = if hint.contains('/') {
        let want = Path::new(hint.trim_start_matches("./"));
        files
            .iter()
            .filter(|f| f.strip_prefix(root).ok() == Some(want))
            .cloned()
            .collect()
    } else {
        files
            .iter()
            .filter(|f| file_name_eq(f, hint))
            .cloned()
            .collect()
    };
    if matches.is_empty() {
        bail!("no binary named '{hint}' found in archive");
    }
    Ok(matches)
}

// prefer bin/<name> wrapper scripts (rank 0, e.g. vscode/antigravity ide), then
// top-level binaries (rank 1, e.g. electron apps), then deeper paths by depth.
fn binary_rank(root: &Path, p: &Path) -> usize {
    let rel = p.strip_prefix(root).unwrap_or(p);
    let comps: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    match comps.as_slice() {
        ["bin", _] => 0,
        [_] => 1,
        _ => comps.len() + 1,
    }
}

fn best_ranked(root: &Path, pool: &[PathBuf]) -> Option<PathBuf> {
    if pool.is_empty() {
        return None;
    }
    let min = pool.iter().map(|p| binary_rank(root, p)).min()?;
    let top: Vec<&PathBuf> = pool
        .iter()
        .filter(|p| binary_rank(root, p) == min)
        .collect();
    (top.len() == 1).then(|| top[0].clone())
}

fn rel_display(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .into_owned()
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        let ft = e.file_type()?;
        if ft.is_dir() {
            collect_files(&e.path(), out)?;
        } else if ft.is_file() || ft.is_symlink() {
            out.push(e.path());
        }
    }
    Ok(())
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn file_name_eq(p: &Path, name: &str) -> bool {
    p.file_name() == Some(OsStr::new(name))
}

fn file_name_eq_ci(p: &Path, name: &str) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case(name))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn touch(root: &Path, rel: &str, exec: bool) {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, "x").unwrap();
        if exec {
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn temp_tree(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("reap-archive-test-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detects_bundle_vs_single_binary_archives() {
        // single binary + docs + manpage + completions is not a bundle.
        let single = temp_tree("single");
        touch(&single, "rg", true);
        touch(&single, "README.md", false);
        touch(&single, "LICENSE-MIT", false);
        touch(&single, "doc/rg.1", false);
        touch(&single, "complete/rg.bash", false);
        assert!(!is_bundle(&single).unwrap());
        let _ = fs::remove_dir_all(&single);

        // electron-style bundle with shared libs and resources is a bundle.
        let bundle = temp_tree("bundle");
        touch(&bundle, "antigravity", true);
        touch(&bundle, "chrome-sandbox", true);
        touch(&bundle, "libffmpeg.so", true);
        touch(&bundle, "icudtl.dat", false);
        touch(&bundle, "resources/app.asar", false);
        assert!(is_bundle(&bundle).unwrap());
        let bin = find_binary(&bundle, None, &["agy", "antigravity"]).unwrap();
        assert_eq!(bin, bundle.join("antigravity"));
        let _ = fs::remove_dir_all(&bundle);

        // ide-style bundle prefers bin/<name> wrapper over root <name>.
        let ide = temp_tree("ide");
        touch(&ide, "antigravity-ide", true);
        touch(&ide, "bin/antigravity-ide", true);
        touch(&ide, "libEGL.so", true);
        touch(&ide, "resources/app/package.json", false);
        assert!(is_bundle(&ide).unwrap());
        let bin = find_binary(&ide, None, &["antigravity-ide"]).unwrap();
        assert_eq!(bin, ide.join("bin/antigravity-ide"));
        let _ = fs::remove_dir_all(&ide);

        // electron bundle with renamed main binary ignores chromium helper binaries.
        let renamed = temp_tree("electron-renamed");
        touch(&renamed, "antigravity-app", true);
        touch(&renamed, "chrome-sandbox", true);
        touch(&renamed, "chrome_crashpad_handler", true);
        touch(&renamed, "libffmpeg.so", true);
        touch(&renamed, "resources/app.asar", false);
        touch(&renamed, "resources/bin/language_server", true);
        assert!(is_bundle(&renamed).unwrap());
        let bin = find_binary(&renamed, None, &["antigravity"]).unwrap();
        assert_eq!(bin, renamed.join("antigravity-app"));
        let _ = fs::remove_dir_all(&renamed);
    }

    #[test]
    fn strip_archive_ext_removes_tarball_and_zip_suffixes() {
        assert_eq!(strip_archive_ext("Antigravity.tar.gz"), "Antigravity");
        assert_eq!(strip_archive_ext("tool-1.0.zip"), "tool-1.0");
        assert_eq!(strip_archive_ext("plain.AppImage"), "plain.AppImage");
    }
}
