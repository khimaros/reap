use crate::config;
use crate::forge::USER_AGENT;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// markers identifying a gui desktop app bundle (electron/chromium, gecko,
// qt/gtk) so gui tarballs get a launcher by default while cli bundles do not.
const GUI_BUNDLE_MARKERS: [&str; 5] = [
    "resources/app.asar",
    "chrome-sandbox",
    "chrome_100_percent.pak",
    "libxul.so",
    "omni.ja",
];

const GUI_LIB_PREFIXES: [&str; 4] = ["libqt5gui.so", "libqt6gui.so", "libgtk-3.so", "libgtk-4.so"];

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

// whether an extracted bundle looks like a linux desktop gui application.
pub fn is_gui_bundle(root: &Path) -> bool {
    if find_desktop(root).is_some() {
        return true;
    }
    if GUI_BUNDLE_MARKERS.iter().any(|m| root.join(m).exists()) {
        return true;
    }
    has_gui_lib(root) || has_gui_lib(&root.join("lib"))
}

fn has_gui_lib(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .map(|n| {
                let lower = n.to_ascii_lowercase();
                GUI_LIB_PREFIXES.iter().any(|p| lower.starts_with(p))
            })
            .unwrap_or(false)
    })
}

// integrate a launcher for an extracted bundle directory without invoking
// --appimage-extract. uses an embedded .desktop file when present; otherwise,
// for gui bundles (or when --desktop is forced), synthesizes a launcher using
// electron app.asar metadata/icons or a web page icon fallback.
pub fn integrate_bundle(
    bundle_dir: &Path,
    dest: &Path,
    pkg: &str,
    force: bool,
    fallback_icon_url: Option<&str>,
) -> Result<Option<Integrated>> {
    let exec_target = abs_link_path(dest)?;
    if let Some(desktop_src) = find_desktop(bundle_dir) {
        let content = fs::read_to_string(&desktop_src)?;
        let icon = desktop_value(&content, "Icon")
            .and_then(|name| install_icon(bundle_dir, &name, pkg).ok().flatten())
            .or_else(|| fallback_icon_url.and_then(|u| download_icon(u, pkg).ok().flatten()));
        let icon_value = icon.as_ref().map(|p| p.to_string_lossy().into_owned());
        let rewritten = rewrite_desktop(&content, &exec_target, icon_value.as_deref());
        let written = write_launcher(pkg, &rewritten)?;
        return Ok(Some(Integrated {
            desktop_file: written,
            icon_file: icon,
        }));
    }
    if !force && !is_gui_bundle(bundle_dir) {
        return Ok(None);
    }
    let asar = read_asar_info(bundle_dir, pkg);
    let display_name = asar
        .as_ref()
        .and_then(|a| a.name.clone())
        .unwrap_or_else(|| title_case(pkg));
    let comment = asar.as_ref().and_then(|a| a.comment.as_deref());
    let icon = install_icon(bundle_dir, pkg, pkg)
        .ok()
        .flatten()
        .or_else(|| {
            asar.as_ref()
                .and_then(|a| a.icon.as_ref())
                .and_then(|(ext, bytes)| write_icon_bytes(pkg, ext, bytes).ok())
        })
        .or_else(|| fallback_icon_url.and_then(|u| download_icon(u, pkg).ok().flatten()));
    let mut entry = format!("[Desktop Entry]\nType=Application\nName={display_name}\n");
    if let Some(c) = comment
        && !c.is_empty()
    {
        entry.push_str(&format!("Comment={c}\n"));
    }
    entry.push_str(&format!(
        "Exec={} %U\nTryExec={}\nTerminal=false\nCategories=Utility;\n",
        quote_path(&exec_target),
        quote_path(&exec_target)
    ));
    if let Some(i) = &icon {
        entry.push_str(&format!("Icon={}\n", i.display()));
    }
    let written = write_launcher(pkg, &entry)?;
    Ok(Some(Integrated {
        desktop_file: written,
        icon_file: icon,
    }))
}

fn title_case(pkg: &str) -> String {
    pkg.split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), cs.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn write_icon_bytes(pkg: &str, ext: &str, bytes: &[u8]) -> Result<PathBuf> {
    let dest = config::icons_dir()?.join(format!("{pkg}.{ext}"));
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, bytes).with_context(|| format!("writing icon to {}", dest.display()))?;
    Ok(dest)
}

fn download_icon(url: &str, pkg: &str) -> Result<Option<PathBuf>> {
    let resp = ureq::get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("fetching icon {url}"))?;
    let ct = resp
        .header("Content-Type")
        .unwrap_or("")
        .to_ascii_lowercase();
    let url_ext = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = if ct.contains("svg") || url_ext == "svg" {
        "svg"
    } else if ct.contains("png") || url_ext == "png" {
        "png"
    } else if ct.contains("icon") || url_ext == "ico" {
        "ico"
    } else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(2 * 1024 * 1024)
        .read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(write_icon_bytes(pkg, ext, &bytes)?))
}

struct AsarInfo {
    name: Option<String>,
    comment: Option<String>,
    icon: Option<(String, Vec<u8>)>,
}

// read package.json metadata and an app icon directly from an electron
// resources/app.asar archive (chromium pickle header + json index), so gui
// bundles without a .desktop file still get crisp icons and proper names offline.
fn read_asar_info(bundle_dir: &Path, pkg: &str) -> Option<AsarInfo> {
    let asar_path = bundle_dir.join("resources/app.asar");
    let mut f = fs::File::open(&asar_path).ok()?;
    let mut hdr = [0u8; 16];
    f.read_exact(&mut hdr).ok()?;
    let payload_size = u32::from_le_bytes(hdr[4..8].try_into().ok()?) as u64;
    let json_len = u32::from_le_bytes(hdr[12..16].try_into().ok()?) as usize;
    if json_len == 0 || json_len > 16 * 1024 * 1024 {
        return None;
    }
    let mut json_buf = vec![0u8; json_len];
    f.read_exact(&mut json_buf).ok()?;
    let root: Value = serde_json::from_slice(&json_buf).ok()?;
    let data_base = 8 + payload_size;
    let unpacked = bundle_dir.join("resources/app.asar.unpacked");

    let (name, comment) = read_asar_entry(&mut f, &root, &unpacked, data_base, "package.json")
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .map(|v| {
            let n = v
                .get("productName")
                .or_else(|| v.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let c = v
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            (n, c)
        })
        .unwrap_or((None, None));

    let icon = find_asar_icon(&root, pkg).and_then(|rel| {
        let ext = Path::new(&rel)
            .extension()
            .and_then(|e| e.to_str())?
            .to_ascii_lowercase();
        let bytes = read_asar_entry(&mut f, &root, &unpacked, data_base, &rel)?;
        (!bytes.is_empty()).then_some((ext, bytes))
    });

    Some(AsarInfo {
        name,
        comment,
        icon,
    })
}

fn read_asar_entry(
    f: &mut fs::File,
    root: &Value,
    unpacked_root: &Path,
    data_base: u64,
    rel: &str,
) -> Option<Vec<u8>> {
    let mut node = root;
    for part in rel.split('/') {
        node = node.get("files")?.get(part)?;
    }
    if node.get("unpacked").and_then(Value::as_bool) == Some(true) {
        return fs::read(unpacked_root.join(rel)).ok();
    }
    let offset = node.get("offset")?.as_str()?.parse::<u64>().ok()?;
    let size = node.get("size")?.as_u64()? as usize;
    if size > 8 * 1024 * 1024 {
        return None;
    }
    f.seek(SeekFrom::Start(data_base + offset)).ok()?;
    let mut buf = vec![0u8; size];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn find_asar_icon(root: &Value, pkg: &str) -> Option<String> {
    let mut cands: Vec<(u64, String)> = Vec::new();
    collect_asar_icons(root, "", pkg, &mut cands);
    cands
        .into_iter()
        .max_by_key(|(score, _)| *score)
        .map(|(_, p)| p)
}

fn collect_asar_icons(node: &Value, prefix: &str, pkg: &str, out: &mut Vec<(u64, String)>) {
    let Some(files) = node.get("files").and_then(Value::as_object) else {
        return;
    };
    for (k, v) in files {
        let rel = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}/{k}")
        };
        if v.get("files").is_some() {
            // skip dependency trees when looking for the application icon.
            if k == "node_modules" {
                continue;
            }
            collect_asar_icons(v, &rel, pkg, out);
            continue;
        }
        let lower = k.to_ascii_lowercase();
        if lower.contains("tray") {
            continue;
        }
        let is_svg = lower.ends_with(".svg");
        let is_png = lower.ends_with(".png");
        if !is_svg && !is_png {
            continue;
        }
        let stem = lower.rsplit_once('.').map(|(s, _)| s).unwrap_or("");
        if stem != "icon" && stem != "logo" && !stem.eq_ignore_ascii_case(pkg) {
            continue;
        }
        let size = v.get("size").and_then(Value::as_u64).unwrap_or(0);
        let depth_bonus = if prefix.is_empty() { 10_000_000 } else { 0 };
        let fmt_bonus = if is_svg { 100_000_000 } else { 0 };
        out.push((fmt_bonus + depth_bonus + size, rel));
    }
}

fn abs_link_path(p: &Path) -> Result<String> {
    if p.is_absolute() {
        return Ok(p.to_string_lossy().into_owned());
    }
    Ok(std::env::current_dir()?
        .join(p)
        .to_string_lossy()
        .into_owned())
}

fn write_launcher(pkg: &str, content: &str) -> Result<PathBuf> {
    let dest = config::applications_dir()?.join(format!("reap-{pkg}.desktop"));
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dest, content).with_context(|| format!("writing {}", dest.display()))?;
    refresh_caches();
    Ok(dest)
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
    let dest = write_launcher(pkg, &rewritten)?;
    Ok(Some(Integrated {
        desktop_file: dest,
        icon_file: icon,
    }))
}

fn find_desktop(root: &Path) -> Option<PathBuf> {
    first_desktop_in(root)
        .or_else(|| first_desktop_in(&root.join("share/applications")))
        .or_else(|| first_desktop_in(&root.join("usr/share/applications")))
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
    collect_icons(&root.join("share/icons"), icon, &mut found);
    collect_icons(&root.join("share/pixmaps"), icon, &mut found);
    // vscode / electron unpacked bundles commonly ship a linux icon here.
    collect_any_icons(&root.join("resources/app/resources/linux"), &mut found);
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

fn collect_any_icons(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_file()
            && ["png", "svg", "xpm"]
                .iter()
                .any(|ext| has_extension(&p, ext))
        {
            out.push(p);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_electron_asar_metadata_and_icon() {
        let dir = std::env::temp_dir().join(format!("reap-asar-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("resources")).unwrap();

        let pkg_json = br#"{"name":"demo","productName":"Demo App","description":"A test app"}"#;
        let icon_png = b"\x89PNGfake-png-bytes";
        let index = format!(
            r#"{{"files":{{"package.json":{{"size":{},"offset":"0"}},"icon.png":{{"size":{},"offset":"{}"}}}}}}"#,
            pkg_json.len(),
            icon_png.len(),
            pkg_json.len()
        );
        let json_bytes = index.as_bytes();
        let pad = (4 - (json_bytes.len() % 4)) % 4;
        let payload_size = (8 + json_bytes.len() + pad) as u32;
        let mut asar = Vec::new();
        asar.extend_from_slice(&4u32.to_le_bytes());
        asar.extend_from_slice(&payload_size.to_le_bytes());
        asar.extend_from_slice(&(payload_size - 4).to_le_bytes());
        asar.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        asar.extend_from_slice(json_bytes);
        asar.extend(std::iter::repeat_n(0u8, pad));
        asar.extend_from_slice(pkg_json);
        asar.extend_from_slice(icon_png);
        fs::write(dir.join("resources/app.asar"), &asar).unwrap();

        assert!(is_gui_bundle(&dir));
        let info = read_asar_info(&dir, "demo").unwrap();
        assert_eq!(info.name.as_deref(), Some("Demo App"));
        assert_eq!(info.comment.as_deref(), Some("A test app"));
        let (ext, bytes) = info.icon.unwrap();
        assert_eq!(ext, "png");
        assert_eq!(bytes, icon_png);
        let _ = fs::remove_dir_all(&dir);
    }
}
