use crate::config;
use crate::forge::USER_AGENT;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// markers identifying a gui desktop app bundle (electron/chromium, gecko,
// flutter, qt/gtk) so gui tarballs get a launcher by default while cli bundles do not.
const GUI_BUNDLE_MARKERS: [&str; 6] = [
    "resources/app.asar",
    "chrome-sandbox",
    "chrome_100_percent.pak",
    "libxul.so",
    "omni.ja",
    "data/flutter_assets",
];

const GUI_LIB_PREFIXES: [&str; 5] = [
    "libqt5gui.so",
    "libqt6gui.so",
    "libgtk-3.so",
    "libgtk-4.so",
    "libflutter_linux_gtk.so",
];

const FLUTTER_FALLBACK_ICON: &str = "app_icon";

// bounded recursion limits for generic bundle icon discovery so large trees
// (e.g. node_modules, locales, docs) are never scanned.
const ICON_SCAN_MAX_DEPTH: usize = 7;
const ICON_SCAN_SKIP_DIRS: [&str; 12] = [
    "node_modules",
    "locales",
    "locale",
    "i18n",
    "doc",
    "docs",
    "test",
    "tests",
    ".git",
    "__pycache__",
    "man",
    "translations",
];

// squashfs v4 little-endian magic and superblock size used to locate the
// filesystem embedded after a type-2 appimage elf stub without executing it.
const SQUASHFS_MAGIC: [u8; 4] = *b"hsqs";
const SQUASHFS_SUPERBLOCK_LEN: usize = 96;
const SQUASHFS_SCAN_CHUNK: usize = 64 * 1024;

// extract only launcher and icon paths from an appimage squashfs so large
// bundles never unpack hundreds of megabytes into temp storage.
const SQUASHFS_EXTRACT_PATTERNS: [&str; 12] = [
    "*.desktop",
    "*.svg",
    "*.png",
    "*.xpm",
    ".DirIcon",
    "usr/share/applications",
    "share/applications",
    "usr/share/icons",
    "usr/share/pixmaps",
    "share/icons",
    "share/pixmaps",
    "resources/app/resources/linux",
];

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
    let bin_stem = bundle_binary_stem(dest);
    if let Some(desktop_src) = find_desktop(bundle_dir) {
        let content = fs::read_to_string(&desktop_src)?;
        let icon = desktop_value(&content, "Icon")
            .and_then(|name| {
                let stems = collect_primary_stems(&name, Some(pkg), bin_stem.as_deref());
                install_icon_with_stems(bundle_dir, &stems, pkg)
                    .ok()
                    .flatten()
            })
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
    let primary_stems = collect_primary_stems(pkg, bin_stem.as_deref(), None);
    let icon = install_icon_with_stems(bundle_dir, &primary_stems, pkg)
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

fn bundle_binary_stem(dest: &Path) -> Option<String> {
    let target = fs::read_link(dest).ok()?;
    target
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn collect_primary_stems<'a>(
    first: &'a str,
    second: Option<&'a str>,
    third: Option<&'a str>,
) -> Vec<&'a str> {
    let mut out = Vec::new();
    for s in [Some(first), second, third].into_iter().flatten() {
        if !s.is_empty() && !out.iter().any(|e: &&str| e.eq_ignore_ascii_case(s)) {
            out.push(s);
        }
    }
    out
}

// passively list the squashfs payload of an appimage (zero code execution) and
// report partial-bundling abi hazards such as bundling libglib-2.0.so without
// gio/modules or librsvg-2.so without gdk-pixbuf loaders.
pub fn check_appimage_abi(appimage: &Path) -> Vec<String> {
    let Ok(abs) = fs::canonicalize(appimage) else {
        return Vec::new();
    };
    let Ok(offset) = find_squashfs_offset(&abs) else {
        return Vec::new();
    };
    let Ok(out) = Command::new("unsquashfs")
        .arg("-o")
        .arg(offset.to_string())
        .arg("-l")
        .arg(&abs)
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let listing = String::from_utf8_lossy(&out.stdout);
    let paths: Vec<&str> = listing.lines().collect();
    detect_abi_clashes(&paths)
}

fn detect_abi_clashes(paths: &[&str]) -> Vec<String> {
    let mut has_glib = false;
    let mut has_gio_modules = false;
    let mut has_rsvg = false;
    let mut has_pixbuf_loaders = false;
    for raw in paths {
        let lower = raw.trim().to_ascii_lowercase();
        let file = lower.rsplit('/').next().unwrap_or("");
        if file.starts_with("libglib-2.0.so") {
            has_glib = true;
        }
        if lower.contains("/gio/modules/") && file.contains(".so") {
            has_gio_modules = true;
        }
        if file.starts_with("librsvg-2.so") {
            has_rsvg = true;
        }
        if file.starts_with("libpixbufloader") && file.contains(".so") {
            has_pixbuf_loaders = true;
        }
    }
    let mut warnings = Vec::new();
    if has_glib && !has_gio_modules {
        warnings.push(
            "bundles libglib-2.0.so without gio/modules (may crash against newer host GLib/GIO)"
                .into(),
        );
    }
    if has_rsvg && !has_pixbuf_loaders {
        warnings.push(
            "bundles librsvg-2.so without libpixbufloader* (may crash against newer host gdk-pixbuf)"
                .into(),
        );
    }
    warnings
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
    let offset = find_squashfs_offset(&abs)?;
    let root = work.join("squashfs-root");
    extract_squashfs(&abs, offset, &root, &SQUASHFS_EXTRACT_PATTERNS, false)?;
    resolve_top_symlinks(&abs, offset, &root);
    let Some(desktop_src) = find_desktop(&root) else {
        return Ok(None);
    };
    if !is_within(&root, &desktop_src) {
        bail!("appimage desktop entry escapes squashfs root");
    }
    let content = fs::read_to_string(&desktop_src)?;
    let icon = desktop_value(&content, "Icon").and_then(|name| {
        if name.contains('/') && !root.join(&name).exists() {
            let _ = extract_relative_path(&abs, offset, &root, &name);
        }
        install_icon(&root, &name, pkg).ok().flatten()
    });
    let icon_value = icon.as_ref().map(|p| p.to_string_lossy().into_owned());
    let exec_target = abs.to_string_lossy().into_owned();
    let rewritten = rewrite_desktop(&content, &exec_target, icon_value.as_deref());
    let dest = write_launcher(pkg, &rewritten)?;
    Ok(Some(Integrated {
        desktop_file: dest,
        icon_file: icon,
    }))
}

// if a top-level .desktop or icon symlink points to an unextracted relative
// path inside the squashfs, pull just that target file passively.
fn resolve_top_symlinks(appimage: &Path, offset: u64, root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_symlink()
            && !p.exists()
            && let Ok(target) = fs::read_link(&p)
            && let Some(rel) = target.to_str()
        {
            let _ = extract_relative_path(appimage, offset, root, rel);
        }
    }
}

fn extract_squashfs(
    appimage: &Path,
    offset: u64,
    root: &Path,
    paths: &[&str],
    no_wildcards: bool,
) -> Result<()> {
    let mut cmd = Command::new("unsquashfs");
    cmd.arg("-o")
        .arg(offset.to_string())
        .arg("-d")
        .arg(root)
        .arg("-f")
        .arg("-no-progress");
    if no_wildcards {
        cmd.arg("-no-wildcards");
    }
    let status = cmd
        .arg(appimage)
        .args(paths)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("running unsquashfs (install squashfs-tools for appimage desktop integration)")?;
    if !status.success() {
        bail!("unsquashfs failed for {}", appimage.display());
    }
    Ok(())
}

fn extract_relative_path(appimage: &Path, offset: u64, root: &Path, rel: &str) -> Result<()> {
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Ok(());
    }
    extract_squashfs(appimage, offset, root, &[rel], true)
}

// locate the squashfs v4 payload inside an appimage passively (never executing
// the binary). tries the exact elf section-table end offset first, then falls
// back to scanning for a validated squashfs superblock.
fn find_squashfs_offset(path: &Path) -> Result<u64> {
    let mut f = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let file_len = f.metadata()?.len();
    if file_len < SQUASHFS_SUPERBLOCK_LEN as u64 {
        bail!("appimage too small to contain squashfs: {}", path.display());
    }
    let mut hdr = [0u8; 64];
    if f.read_exact(&mut hdr).is_ok()
        && let Some(end) = elf_end_offset(&hdr)
        && end + SQUASHFS_SUPERBLOCK_LEN as u64 <= file_len
        && check_squashfs_at(&mut f, end, file_len)?
    {
        return Ok(end);
    }
    scan_squashfs_offset(&mut f, file_len)?
        .with_context(|| format!("no squashfs payload found in {}", path.display()))
}

fn elf_end_offset(hdr: &[u8; 64]) -> Option<u64> {
    if &hdr[..4] != b"\x7fELF" {
        return None;
    }
    let le = match hdr[5] {
        1 => true,
        2 => false,
        _ => return None,
    };
    let (shoff, shentsize, shnum) = match hdr[4] {
        1 => (
            read_u32(hdr, 32, le) as u64,
            read_u16(hdr, 46, le) as u64,
            read_u16(hdr, 48, le) as u64,
        ),
        2 => (
            read_u64(hdr, 40, le),
            read_u16(hdr, 58, le) as u64,
            read_u16(hdr, 60, le) as u64,
        ),
        _ => return None,
    };
    let end = shoff.checked_add(shentsize.checked_mul(shnum)?)?;
    (end > 0).then_some(end)
}

fn read_u16(b: &[u8], off: usize, le: bool) -> u16 {
    let arr: [u8; 2] = [b[off], b[off + 1]];
    if le {
        u16::from_le_bytes(arr)
    } else {
        u16::from_be_bytes(arr)
    }
}

fn read_u32(b: &[u8], off: usize, le: bool) -> u32 {
    let arr: [u8; 4] = [b[off], b[off + 1], b[off + 2], b[off + 3]];
    if le {
        u32::from_le_bytes(arr)
    } else {
        u32::from_be_bytes(arr)
    }
}

fn read_u64(b: &[u8], off: usize, le: bool) -> u64 {
    let arr: [u8; 8] = [
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ];
    if le {
        u64::from_le_bytes(arr)
    } else {
        u64::from_be_bytes(arr)
    }
}

fn check_squashfs_at(f: &mut fs::File, offset: u64, file_len: u64) -> Result<bool> {
    f.seek(SeekFrom::Start(offset))?;
    let mut sb = [0u8; SQUASHFS_SUPERBLOCK_LEN];
    if f.read_exact(&mut sb).is_err() {
        return Ok(false);
    }
    Ok(is_valid_squashfs_superblock(&sb, file_len - offset))
}

fn scan_squashfs_offset(f: &mut fs::File, file_len: u64) -> Result<Option<u64>> {
    f.seek(SeekFrom::Start(0))?;
    let overlap = SQUASHFS_SUPERBLOCK_LEN - 1;
    let mut buf = vec![0u8; SQUASHFS_SCAN_CHUNK + overlap];
    let mut carry = 0usize;
    let mut base = 0u64;
    loop {
        let n = f.read(&mut buf[carry..])?;
        if n == 0 {
            return Ok(None);
        }
        let valid = carry + n;
        if valid >= SQUASHFS_SUPERBLOCK_LEN {
            let last_start = valid - SQUASHFS_SUPERBLOCK_LEN;
            for i in 0..=last_start {
                if buf[i..i + 4] == SQUASHFS_MAGIC {
                    let offset = base + i as u64;
                    if is_valid_squashfs_superblock(
                        &buf[i..i + SQUASHFS_SUPERBLOCK_LEN],
                        file_len - offset,
                    ) {
                        return Ok(Some(offset));
                    }
                }
            }
            buf.copy_within(valid - overlap..valid, 0);
            base += (valid - overlap) as u64;
            carry = overlap;
        } else {
            carry = valid;
        }
    }
}

// validate squashfs v4 superblock invariants so incidental "hsqs" bytes inside
// an elf runtime stub never produce a false match.
fn is_valid_squashfs_superblock(sb: &[u8], remaining: u64) -> bool {
    if sb.len() < SQUASHFS_SUPERBLOCK_LEN || sb[0..4] != SQUASHFS_MAGIC {
        return false;
    }
    let block_size = u32::from_le_bytes([sb[12], sb[13], sb[14], sb[15]]);
    let block_log = u16::from_le_bytes([sb[22], sb[23]]);
    let s_major = u16::from_le_bytes([sb[28], sb[29]]);
    let s_minor = u16::from_le_bytes([sb[30], sb[31]]);
    let bytes_used = u64::from_le_bytes([
        sb[40], sb[41], sb[42], sb[43], sb[44], sb[45], sb[46], sb[47],
    ]);
    s_major == 4
        && s_minor == 0
        && block_size.is_power_of_two()
        && (4096..=1_048_576).contains(&block_size)
        && block_log <= 20
        && (1u32 << block_log) == block_size
        && bytes_used >= SQUASHFS_SUPERBLOCK_LEN as u64
        && bytes_used <= remaining
}

// reject symlinks inside an untrusted archive/squashfs that resolve outside root.
fn is_within(root: &Path, candidate: &Path) -> bool {
    let Ok(canon_root) = fs::canonicalize(root) else {
        return false;
    };
    let Ok(canon_path) = fs::canonicalize(candidate) else {
        return false;
    };
    canon_path.starts_with(&canon_root)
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
    install_icon_with_stems(root, &[icon], pkg)
}

fn install_icon_with_stems(root: &Path, stems: &[&str], pkg: &str) -> Result<Option<PathBuf>> {
    let Some(src) = best_icon_with_stems(root, stems) else {
        return Ok(None);
    };
    if !is_within(root, &src) {
        return Ok(None);
    }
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

// discover the best icon across an extracted appimage or bundle directory using
// bounded recursion (skipping noise dirs). ranks candidates by name match
// (<pkg>/binary stem > app_icon > icon > logo), format (svg > png > xpm),
// standard freedesktop icon dirs, size hint (NxN), and file size.
#[cfg(test)]
fn best_icon(root: &Path, icon: &str) -> Option<PathBuf> {
    best_icon_with_stems(root, &[icon])
}

type IconScore = (u8, u8, u8, u32, u64);

fn best_icon_with_stems(root: &Path, primary: &[&str]) -> Option<PathBuf> {
    for stem in primary {
        if stem.contains('/') {
            let explicit = root.join(stem);
            if explicit.is_file() {
                return Some(explicit);
            }
        }
    }
    let mut best: Option<(IconScore, PathBuf)> = None;
    scan_bundle_icons(root, root, 0, primary, &mut best);
    if let Some((_, path)) = best {
        return Some(path);
    }
    let diricon = root.join(".DirIcon");
    diricon.is_file().then_some(diricon)
}

fn scan_bundle_icons(
    root: &Path,
    dir: &Path,
    depth: usize,
    primary: &[&str],
    best: &mut Option<(IconScore, PathBuf)>,
) {
    if depth > ICON_SCAN_MAX_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            let skip = e
                .file_name()
                .to_str()
                .map(|n| {
                    let lower = n.to_ascii_lowercase();
                    ICON_SCAN_SKIP_DIRS.contains(&lower.as_str())
                })
                .unwrap_or(false);
            if !skip {
                scan_bundle_icons(root, &p, depth + 1, primary, best);
            }
            continue;
        }
        // skip symlinks to directories; follow file symlinks if inside root.
        if !p.is_file() {
            continue;
        }
        let Some(score) = icon_candidate_score(root, &p, primary) else {
            continue;
        };
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            *best = Some((score, p));
        }
    }
}

fn icon_candidate_score(root: &Path, p: &Path, primary: &[&str]) -> Option<(u8, u8, u8, u32, u64)> {
    let fmt = if has_extension(p, "svg") {
        3
    } else if has_extension(p, "png") {
        2
    } else if has_extension(p, "xpm") {
        1
    } else {
        return None;
    };
    let stem = p.file_stem()?.to_str()?;
    let rel = p.strip_prefix(root).unwrap_or(p);
    let rel_str = rel.to_string_lossy().to_ascii_lowercase();
    let in_linux_res = rel_str.starts_with("resources/app/resources/linux/");
    let name_tier = if primary.iter().any(|s| s.eq_ignore_ascii_case(stem)) {
        4
    } else if stem.eq_ignore_ascii_case(FLUTTER_FALLBACK_ICON)
        || stem.eq_ignore_ascii_case("appicon")
        || stem.eq_ignore_ascii_case("app-icon")
    {
        3
    } else if stem.eq_ignore_ascii_case("icon") || in_linux_res {
        2
    } else if stem.eq_ignore_ascii_case("logo") {
        1
    } else {
        return None;
    };
    let dir_bonus = u8::from(
        rel_str.starts_with("usr/share/icons/")
            || rel_str.starts_with("usr/share/pixmaps/")
            || rel_str.starts_with("share/icons/")
            || rel_str.starts_with("share/pixmaps/"),
    );
    let size_hint = icon_size_hint(p);
    let bytes = p.metadata().map(|m| m.len()).unwrap_or(0);
    Some((name_tier, fmt, dir_bonus, size_hint, bytes))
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

    fn fake_squashfs_superblock(bytes_used: u64) -> [u8; SQUASHFS_SUPERBLOCK_LEN] {
        let mut sb = [0u8; SQUASHFS_SUPERBLOCK_LEN];
        sb[0..4].copy_from_slice(&SQUASHFS_MAGIC);
        sb[12..16].copy_from_slice(&(131_072u32).to_le_bytes());
        sb[22..24].copy_from_slice(&(17u16).to_le_bytes());
        sb[28..30].copy_from_slice(&(4u16).to_le_bytes());
        sb[30..32].copy_from_slice(&(0u16).to_le_bytes());
        sb[40..48].copy_from_slice(&bytes_used.to_le_bytes());
        sb
    }

    #[test]
    fn finds_squashfs_after_elf_and_skips_decoy_magic() {
        let path = std::env::temp_dir().join(format!("reap-sqfs-test-{}", std::process::id()));
        // minimal 64-bit le elf header ending at offset 256, with decoy "hsqs" inside stub.
        let mut blob = vec![0u8; 256];
        blob[0..4].copy_from_slice(b"\x7fELF");
        blob[4] = 2; // 64-bit
        blob[5] = 1; // little-endian
        blob[40..48].copy_from_slice(&(128u64).to_le_bytes()); // e_shoff
        blob[58..60].copy_from_slice(&(64u16).to_le_bytes()); // e_shentsize
        blob[60..62].copy_from_slice(&(2u16).to_le_bytes()); // e_shnum -> end = 256
        blob[80..84].copy_from_slice(b"hsqs"); // decoy bytes inside elf body
        let sb = fake_squashfs_superblock(128);
        blob.extend_from_slice(&sb);
        blob.extend_from_slice(&[0u8; 32]);
        fs::write(&path, &blob).unwrap();

        assert_eq!(find_squashfs_offset(&path).unwrap(), 256);

        // strip section headers to exercise the linear superblock scan fallback.
        blob[40..48].copy_from_slice(&(0u64).to_le_bytes());
        fs::write(&path, &blob).unwrap();
        assert_eq!(find_squashfs_offset(&path).unwrap(), 256);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn rejects_symlink_escaping_root() {
        let base = std::env::temp_dir().join(format!("reap-within-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let outside = base.join("secret.txt");
        fs::write(&outside, "secret").unwrap();
        let inside = root.join("ok.txt");
        fs::write(&inside, "ok").unwrap();
        let link = root.join("escape.txt");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        assert!(is_within(&root, &inside));
        assert!(!is_within(&root, &link));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn discovers_flutter_bundle_icons() {
        let base = std::env::temp_dir().join(format!("reap-flutter-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let icons = base.join("data/flutter_assets/assets/icons");
        fs::create_dir_all(&icons).unwrap();
        let pkg_png = icons.join("kelivo.png");
        let app_png = base.join("data/flutter_assets/assets/app_icon.png");
        fs::write(&pkg_png, b"pkg-icon").unwrap();
        fs::write(&app_png, b"app-icon").unwrap();

        assert!(is_gui_bundle(&base));
        assert_eq!(best_icon(&base, "kelivo"), Some(pkg_png.clone()));

        fs::remove_file(&pkg_png).unwrap();
        assert_eq!(best_icon(&base, "kelivo"), Some(app_png.clone()));

        let app_svg = base.join("data/flutter_assets/assets/app_icon.svg");
        fs::write(&app_svg, b"<svg/>").unwrap();
        assert_eq!(best_icon(&base, "kelivo"), Some(app_svg));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_appimage_glib_and_rsvg_abi_clashes() {
        let partial = [
            "squashfs-root/usr/lib/libglib-2.0.so.0",
            "squashfs-root/usr/lib/librsvg-2.so.2",
        ];
        let w = detect_abi_clashes(&partial);
        assert_eq!(w.len(), 2);
        assert!(w[0].contains("libglib-2.0.so"));
        assert!(w[1].contains("librsvg-2.so"));

        let complete = [
            "squashfs-root/usr/lib/libglib-2.0.so.0",
            "squashfs-root/usr/lib/gio/modules/libgvfsdbus.so",
            "squashfs-root/usr/lib/librsvg-2.so.2",
            "squashfs-root/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-svg.so",
        ];
        assert!(detect_abi_clashes(&complete).is_empty());

        let minimal = ["squashfs-root/AppRun", "squashfs-root/demo.desktop"];
        assert!(detect_abi_clashes(&minimal).is_empty());
    }

    #[test]
    fn generic_icon_discovery_ranks_and_skips_noise_dirs() {
        let base = std::env::temp_dir().join(format!("reap-genicon-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(base.join("locales/en")).unwrap();
        fs::create_dir_all(base.join("docs")).unwrap();
        fs::create_dir_all(base.join("assets/brand")).unwrap();
        fs::write(base.join("node_modules/pkg/myapp.svg"), b"<svg/>").unwrap();
        fs::write(base.join("locales/en/icon.svg"), b"<svg/>").unwrap();
        fs::write(base.join("docs/logo.svg"), b"<svg/>").unwrap();

        assert_eq!(best_icon(&base, "myapp"), None);

        let logo = base.join("assets/brand/logo.png");
        fs::write(&logo, b"logo").unwrap();
        assert_eq!(best_icon(&base, "myapp"), Some(logo));

        let icon = base.join("assets/brand/icon.png");
        fs::write(&icon, b"icon").unwrap();
        assert_eq!(best_icon(&base, "myapp"), Some(icon));

        let app_icon = base.join("assets/brand/app_icon.png");
        fs::write(&app_icon, b"appicon").unwrap();
        assert_eq!(best_icon(&base, "myapp"), Some(app_icon));

        let named = base.join("assets/brand/myapp.png");
        fs::write(&named, b"named").unwrap();
        assert_eq!(best_icon(&base, "myapp"), Some(named));

        let _ = fs::remove_dir_all(&base);
    }
}
