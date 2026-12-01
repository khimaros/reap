use anyhow::{Context, Result};
use std::path::PathBuf;

// allows tests and users to redirect the binary install directory; xdg has no
// standard variable for an executable home, so ~/.local/bin is the default.
const ENV_BIN_DIR: &str = "REAP_BIN_DIR";

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

// resolve an xdg base dir, honoring its environment override when non-empty.
fn xdg_dir(var: &str, default_suffix: &str) -> Result<PathBuf> {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Ok(home()?.join(default_suffix)),
    }
}

fn state_dir() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_STATE_HOME", ".local/state")?.join("reap"))
}

pub fn state_file() -> Result<PathBuf> {
    Ok(state_dir()?.join("state.json"))
}

pub fn bin_dir() -> Result<PathBuf> {
    match std::env::var_os(ENV_BIN_DIR) {
        Some(v) if !v.is_empty() => Ok(PathBuf::from(v)),
        _ => Ok(home()?.join(".local/bin")),
    }
}

pub fn applications_dir() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_DATA_HOME", ".local/share")?.join("applications"))
}

// launcher icons are copied here and referenced by absolute path.
pub fn icons_dir() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_DATA_HOME", ".local/share")?.join("icons/reap"))
}

// multi-resource archive bundles live here, symlinked from their install dest.
pub fn bundles_dir() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_DATA_HOME", ".local/share")?.join("reap/bundles"))
}
