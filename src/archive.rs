use anyhow::{Context, Result, bail};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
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

pub fn is_archive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".zip") || TARBALL_SUFFIXES.iter().any(|s| n.ends_with(s))
}

// download an archive, extract it to a throwaway directory, locate the single
// binary it contains, and install that binary at dest. bin_hint disambiguates
// archives that ship more than one executable. the work dir is always removed.
pub fn install_from_archive(
    url: &str,
    asset_name: &str,
    dest: &Path,
    bin_hint: Option<&str>,
    pkg: &str,
) -> Result<()> {
    with_work(pkg, |work| {
        let archive = work.join(file_name_of(asset_name));
        crate::forge::download(url, &archive, asset_name)?;
        extract_find_copy(&archive, work, dest, bin_hint, pkg)
    })
}

// extract an already-downloaded archive and install its single binary. used by
// the direct-download path, where the body is fetched before its type is known.
pub fn install_from_local_archive(
    archive: &Path,
    dest: &Path,
    bin_hint: Option<&str>,
    pkg: &str,
) -> Result<()> {
    with_work(pkg, |work| {
        extract_find_copy(archive, work, dest, bin_hint, pkg)
    })
}

fn with_work<F: FnOnce(&Path) -> Result<()>>(pkg: &str, f: F) -> Result<()> {
    let work = std::env::temp_dir().join(format!("reap-archive-{pkg}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let result = f(&work);
    let _ = fs::remove_dir_all(&work);
    result
}

fn extract_find_copy(
    archive: &Path,
    work: &Path,
    dest: &Path,
    bin_hint: Option<&str>,
    pkg: &str,
) -> Result<()> {
    let root = work.join("extract");
    fs::create_dir_all(&root)?;
    extract(archive, &root)?;
    let binary = find_binary(&root, bin_hint, pkg)?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&binary, dest).with_context(|| format!("installing to {}", dest.display()))?;
    Ok(())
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

// choose the binary to install from the extracted tree. with a hint, match by
// file name; otherwise prefer the executable files, then a name matching the
// package. an empty or ambiguous result is an error so installs stay predictable.
fn find_binary(root: &Path, hint: Option<&str>, pkg: &str) -> Result<PathBuf> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    if files.is_empty() {
        bail!("archive contained no files");
    }
    let pool: Vec<PathBuf> = match hint {
        Some(h) => files
            .iter()
            .filter(|f| file_name_eq(f, h))
            .cloned()
            .collect(),
        None => {
            let execs: Vec<PathBuf> = files.iter().filter(|f| is_executable(f)).cloned().collect();
            if execs.is_empty() { files } else { execs }
        }
    };
    if pool.is_empty() {
        bail!(
            "no binary named '{}' found in archive",
            hint.unwrap_or_default()
        );
    }
    if let Some(named) = pool.iter().find(|f| file_name_eq_ci(f, pkg)) {
        return Ok(named.clone());
    }
    match pool.len() {
        1 => Ok(pool.into_iter().next().unwrap()),
        _ => bail!(
            "archive contains multiple files; choose one with --bin:\n{}",
            pool.iter()
                .filter_map(|f| f.file_name())
                .map(|n| format!("  {}", n.to_string_lossy()))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(dir)?.flatten() {
        let ft = e.file_type()?;
        if ft.is_dir() {
            collect_files(&e.path(), out)?;
        } else if ft.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p)
        .map(|m| m.permissions().mode() & 0o111 != 0)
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
