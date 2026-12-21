use crate::forge::Forge;
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "reap",
    version,
    about = "manage installations from github/gitlab/codeberg release assets"
)]
pub struct Cli {
    /// assume yes; do not prompt for confirmation
    #[arg(short = 'y', long = "yes", global = true)]
    pub yes: bool,
    /// show what would happen without making any changes
    #[arg(short = 'n', long = "dry-run", global = true)]
    pub dry_run: bool,
    /// personal api token (overrides GITHUB_TOKEN/GITLAB_TOKEN/GITEA_TOKEN)
    #[arg(long, global = true)]
    pub token: Option<String>,
    /// skip updates to releases newer than this duration (e.g. 72h, 3d; 0 disables; overrides REAP_MIN_AGE)
    #[arg(long = "min-age", value_name = "DURATION", global = true)]
    pub min_age: Option<String>,
    /// override state directory holding state.json (overrides REAP_STATE_DIR and XDG_STATE_HOME)
    #[arg(long = "state-dir", value_name = "DIR", global = true)]
    pub state_dir: Option<PathBuf>,
    /// override data directory holding bundles, launchers, and icons (overrides REAP_DATA_DIR and XDG_DATA_HOME)
    #[arg(long = "data-dir", value_name = "DIR", global = true)]
    pub data_dir: Option<PathBuf>,
    /// allow recording loopback URLs (127.0.0.1, ::1, localhost) in the default state db
    #[arg(long = "allow-loopback", global = true)]
    pub allow_loopback: bool,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// list a repository's releases, or the assets of a release url
    Query {
        /// repository url, or a release url (.../releases/tag/<tag>)
        url: String,
        /// override forge detection
        #[arg(long)]
        forge: Option<Forge>,
    },
    /// install an asset from the latest release
    Install(InstallArgs),
    /// update installed packages, reusing their original install parameters
    Update {
        /// bypass minimum release age cooldown (overrides --min-age and REAP_MIN_AGE)
        #[arg(long)]
        force: bool,
        /// package names to update (default: all installed packages)
        names: Vec<String>,
    },
    /// list packages installed by reap (enabled packages by default)
    #[command(visible_alias = "installed")]
    List {
        /// show all packages, including disabled ones
        #[arg(short = 'a', long, conflicts_with_all = ["disabled", "enabled"])]
        all: bool,
        /// only show disabled packages
        #[arg(long, conflicts_with = "enabled")]
        disabled: bool,
        /// only show enabled packages (default)
        #[arg(long)]
        enabled: bool,
        /// only show packages whose install path is under this directory
        prefix: Option<PathBuf>,
    },
    /// show the recorded configuration (match, dest, tag, ...) for packages
    Info {
        /// package names to show (default: all installed packages)
        names: Vec<String>,
    },
    /// recreate desktop launchers and icons for installed appimages
    #[command(visible_alias = "integrate")]
    Reintegrate {
        /// package names (default: all appimage packages)
        names: Vec<String>,
    },
    /// skip updates for installed packages without uninstalling them
    #[command(visible_alias = "hold")]
    Disable {
        /// package names to disable
        names: Vec<String>,
    },
    /// re-enable updates for disabled packages
    #[command(visible_alias = "unhold")]
    Enable {
        /// package names to enable
        names: Vec<String>,
    },
    /// configure per-package settings (e.g. --min-age 0 or --clear-min-age)
    #[command(visible_alias = "config")]
    Set {
        /// clear per-package min-age override so updates inherit the global cooldown
        #[arg(long = "clear-min-age")]
        clear_min_age: bool,
        /// package names to configure
        names: Vec<String>,
    },
    /// remove an installed package and its launcher
    #[command(visible_alias = "remove")]
    Uninstall {
        /// package names to remove
        names: Vec<String>,
    },
}

#[derive(Args)]
pub struct InstallArgs {
    /// repository url, or a direct download url
    pub url: String,
    /// glob (or /regex/) selecting the asset to install, e.g.
    /// '*_amd64.AppImage' or '/-[0-9]+\.AppImage$/'
    #[arg(short = 'a', long = "asset")]
    pub r#match: Option<String>,
    /// install the latest release whose tag matches this glob or /regex/ (e.g.
    /// 'v*' or '@scope/desktop@*'), instead of the forge's latest release
    #[arg(short = 't', long = "tag")]
    pub tag: Option<String>,
    /// name of the binary to install from an archive that contains several files
    #[arg(short = 'b', long = "bin")]
    pub bin: Option<String>,
    /// install the entire extracted archive as a bundle and symlink the binary
    #[arg(long)]
    pub bundle: bool,
    /// destination file or directory (default: ~/.local/bin/<name>)
    #[arg(short = 'd', long = "dest")]
    pub dest: Option<PathBuf>,
    /// package name to record (default: repository name)
    #[arg(long)]
    pub name: Option<String>,
    /// override forge detection
    #[arg(long)]
    pub forge: Option<Forge>,
    /// always create a desktop launcher
    #[arg(long = "desktop", conflicts_with = "no_desktop")]
    pub desktop: bool,
    /// never create a desktop launcher
    #[arg(long = "no-desktop")]
    pub no_desktop: bool,
}
