use crate::config;
use crate::forge::Forge;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;

// every parameter reap needs to reproduce an install during `update`, plus the
// launcher artifacts so they can be cleaned up on `uninstall`.
#[derive(Serialize, Deserialize)]
pub struct Package {
    pub url: String,
    // none for direct-download packages, which have no forge.
    #[serde(default)]
    pub forge: Option<Forge>,
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub r#match: Option<String>,
    // glob restricting which release tag to follow (for monorepos with several
    // release streams); none means the forge's latest release.
    #[serde(default)]
    pub tag_match: Option<String>,
    pub dest: String,
    pub tag: String,
    #[serde(default)]
    pub asset: String,
    #[serde(default)]
    pub binary: Option<String>,
    // keep the full extracted archive tree as a bundle (forced by --bundle or
    // auto-detected for multi-resource archives).
    #[serde(default)]
    pub bundle: bool,
    #[serde(default)]
    pub bundle_dir: Option<String>,
    // installed straight from a download url rather than a forge release.
    #[serde(default)]
    pub direct: bool,
    #[serde(default)]
    pub desktop: bool,
    #[serde(default)]
    pub desktop_file: Option<String>,
    #[serde(default)]
    pub icon_file: Option<String>,
    // skip this package during `update` without uninstalling it.
    #[serde(default)]
    pub disabled: bool,
    // per-package minimum release age override during `update` (e.g. "0", "24h");
    // overrides the global --min-age / REAP_MIN_AGE unless --force is passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age: Option<String>,
    #[serde(default)]
    pub installed_at: u64,
}

#[derive(Serialize, Deserialize)]
pub struct State {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub packages: BTreeMap<String, Package>,
}

fn default_version() -> u32 {
    1
}

impl Default for State {
    fn default() -> Self {
        State {
            version: default_version(),
            packages: BTreeMap::new(),
        }
    }
}

pub fn load() -> Result<State> {
    let path = config::state_file()?;
    if !path.exists() {
        return Ok(State::default());
    }
    let data = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&data).with_context(|| format!("parsing {}", path.display()))
}

pub fn save(state: &State) -> Result<()> {
    config::guard_write(None, &[])?;
    let path = config::state_file()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let data = serde_json::to_string_pretty(state)?;
    fs::write(&path, data).with_context(|| format!("writing {}", path.display()))
}
