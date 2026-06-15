use crate::config;
use anyhow::{Context, Result, bail};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Integrated {
    pub desktop_file: PathBuf,
    pub icon_file: Option<PathBuf>,
}

// extract the embedded .desktop entry and icon from an appimage and install a
// launcher that points at the installed binary. returns Ok(None) when the
// appimage carries no desktop entry (e.g. a cli-only appimage). the extraction
// happens in a throwaway directory that is always cleaned up.
pub fn integrate(appimage: &Path, pkg: &str) -> Result<Option<Integrated>> {
    let work = std::env::temp_dir().join(format!("reap-extract-{pkg}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    let result = extract_and_install(appimage, pkg, &work);
    let _ = fs::remove_dir_all(&work);
    result
}

// remove a previously installed launcher and icon, refreshing desktop and icon
// caches so the entry disappears from menus.
pub fn remove(desktop_file: Option<&str>, icon_file: Option<&str>) {
    if let Some(d) = desktop_file {
        let _ = fs::remove_file(d);
    }
    if let Some(i) = icon_file {
        let _ = fs::remove_file(i);
    }
    refresh_caches();
}

fn extract_and_install(appimage: &Path, pkg: &str, work: &Path) -> Result<Option<Integrated>> {
    let abs = fs::canonicalize(appimage)?;
    let status = Command::new(&abs)
        .arg("--appimage-extract")
        .current_dir(work)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("running {} --appimage-extract", abs.display()))?;
    if !status.success() {
        bail!("appimage extraction failed");
    }
    let root = work.join("squashfs-root");
    let Some(desktop_src) = find_desktop(&root) else {
        return Ok(None);
    };
    let content = fs::read_to_string(&desktop_src)?;
    let icon = desktop_value(&content, "Icon")
        .and_then(|name| install_icon(&root, &name, pkg).ok().flatten());
    let icon_value = icon.as_ref().map(|p| p.to_string_lossy().into_owned());
    let exec_target = abs.to_string_lossy().into_owned();
    let rewritten = rewrite_desktop(&content, &exec_target, icon_value.as_deref());
    let dest = config::applications_dir()?.join(format!("reap-{pkg}.desktop"));
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, rewritten).with_context(|| format!("writing {}", dest.display()))?;
    refresh_caches();
    Ok(Some(Integrated {
        desktop_file: dest,
        icon_file: icon,
    }))
}

fn find_desktop(root: &Path) -> Option<PathBuf> {
    first_desktop_in(root).or_else(|| first_desktop_in(&root.join("usr/share/applications")))
}

fn first_desktop_in(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        (p.extension()? == "desktop").then_some(p)
    })
}

// read a plain `Key=value` from the desktop entry, ignoring localized variants.
fn desktop_value(content: &str, key: &str) -> Option<String> {
    content.lines().find_map(|line| {
        line.trim()
            .strip_prefix(key)?
            .strip_prefix('=')
            .map(|v| v.trim().to_string())
    })
}

// copy the best icon the appimage ships (a scalable svg, else the highest-res
// png) into icons/reap and let the launcher reference it by absolute path.
// gnome loads and scales the file directly, so this needs none of the icon-theme
// machinery (size-matched directories, index.theme, icon cache).
fn install_icon(root: &Path, icon: &str, pkg: &str) -> Result<Option<PathBuf>> {
    let Some(src) = best_icon(root, icon) else {
        return Ok(None);
    };
    let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("png");
    let dest = config::icons_dir()?.join(format!("{pkg}.{ext}"));
    copy_into(&src, &dest)?;
    Ok(Some(dest))
}

fn copy_into(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, dest).with_context(|| format!("copying icon to {}", dest.display()))?;
    Ok(())
}

// appimages ship a small top-level icon and a .DirIcon thumbnail next to the
// full-size icons under usr/share/icons. prefer a scalable svg, then the
// highest-resolution png, so launchers match the quality the app intended
// (the top-level/.DirIcon route gave noticeably lower resolution than gearlever).
fn best_icon(root: &Path, icon: &str) -> Option<PathBuf> {
    if icon.contains('/') {
        let explicit = root.join(icon);
        if explicit.is_file() {
            return Some(explicit);
        }
    }
    let mut found = Vec::new();
    collect_icons(&root.join("usr/share/icons"), icon, &mut found);
    collect_icons(&root.join("usr/share/pixmaps"), icon, &mut found);
    for ext in ["svg", "png", "xpm"] {
        let top = root.join(format!("{icon}.{ext}"));
        if top.is_file() {
            found.push(top);
        }
    }
    if let Some(svg) = found.iter().find(|p| has_extension(p, "svg")) {
        return Some(svg.clone());
    }
    if let Some(png) = found
        .iter()
        .filter(|p| has_extension(p, "png"))
        .max_by_key(|p| icon_size_hint(p))
    {
        return Some(png.clone());
    }
    let diricon = root.join(".DirIcon");
    if diricon.is_file() {
        return Some(diricon);
    }
    found.into_iter().find(|p| has_extension(p, "xpm"))
}

fn collect_icons(dir: &Path, icon: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            collect_icons(&p, icon, out);
        } else if icon_stem_matches(&p, icon) {
            out.push(p);
        }
    }
}

fn icon_stem_matches(p: &Path, icon: &str) -> bool {
    let stem_ok = p
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case(icon))
        .unwrap_or(false);
    stem_ok && ["png", "svg", "xpm"].iter().any(|e| has_extension(p, e))
}

fn has_extension(p: &Path, ext: &str) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(ext))
        .unwrap_or(false)
}

// infer pixel size from an "NxN" path component (e.g. .../512x512/apps/x.png),
// so the largest raster icon wins. unsized paths sort lowest.
fn icon_size_hint(p: &Path) -> u32 {
    p.components()
        .filter_map(|c| c.as_os_str().to_str())
        .filter_map(|s| s.split_once('x'))
        .filter_map(|(w, _)| w.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
}

fn rewrite_desktop(content: &str, exec_target: &str, icon: Option<&str>) -> String {
    let mut out: String = content
        .lines()
        .map(|line| rewrite_line(line, exec_target, icon))
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out
}

fn rewrite_line(line: &str, exec_target: &str, icon: Option<&str>) -> String {
    let t = line.trim_start();
    if t.starts_with("Exec=") {
        rewrite_exec(line, exec_target)
    } else if t.starts_with("TryExec=") {
        format!("TryExec={}", quote_path(exec_target))
    } else if t.starts_with("Icon=") {
        match icon {
            Some(value) => format!("Icon={value}"),
            None => line.to_string(),
        }
    } else {
        line.to_string()
    }
}

// replace the program in an Exec line while preserving any trailing arguments
// and field codes (e.g. %U) so file-association launches keep working.
fn rewrite_exec(line: &str, target: &str) -> String {
    let value = line.split_once('=').map(|(_, v)| v).unwrap_or("");
    let args: String = value
        .split_whitespace()
        .skip(1)
        .collect::<Vec<_>>()
        .join(" ");
    if args.is_empty() {
        format!("Exec={}", quote_path(target))
    } else {
        format!("Exec={} {args}", quote_path(target))
    }
}

fn quote_path(p: &str) -> String {
    if p.contains(char::is_whitespace) {
        format!("\"{p}\"")
    } else {
        p.to_string()
    }
}

// refresh the desktop entry database so a new/removed launcher is registered.
// absolute-path icons need no icon-theme cache. best-effort.
fn refresh_caches() {
    if let Ok(dir) = config::applications_dir() {
        let _ = Command::new("update-desktop-database")
            .arg(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
