# reap

install and update Linux binaries, AppImages, and desktop bundles directly from git forges and web release pages.

![reap CLI query and install dry-run](docs/media/hero.png)

status: active | tags: linux, cli

software shipped as GitHub release assets, AppImages, or standalone tarballs usually ends up manually downloaded into `~/.local/bin` and forgotten. reap fetches the host-matching asset, unpacks archives or multi-resource bundles, integrates desktop launchers, and records every install parameter so a single `reap update` keeps everything current.

## features

- **multi-forge and web discovery**: installs from GitHub, GitLab, Codeberg, Gitea/Forgejo (including self-hosted `--forge` instances), static or JS-rendered web release pages, and direct download URLs.
- **host-aware asset selection**: skips checksum/signature/doc sidecars, other-OS builds, and distro packages by default, preferring your CPU architecture and native Linux `.tar.*` bundles over `.AppImage`; override with `-a` globs or `/regex/` patterns and `--tag` stream filters for monorepos.
- **archives and multi-resource bundles**: unpacks `.tar.*` and `.zip` single binaries, AppImages inside archives, and multi-resource application bundles (unpacked under `~/.local/share/reap/bundles/<name>` and symlinked into `~/.local/bin`, swapped atomically on update).
- **desktop launcher integration**: creates `.desktop` launchers and extracts high-resolution SVG/PNG icons for AppImages and GUI bundles (including Electron `app.asar` and web `<link rel="icon">` fallbacks), cleans them up on `uninstall`, and rebuilds them with `reap reintegrate`.
- **predictable updates and lifecycle**: prompts before changing disk (`-y` to accept, `-n` for dry-run), updates everything with `reap update`, supports global and per-package release cooldowns (`--min-age 72h` / `REAP_MIN_AGE`, `reap set <pkg> --min-age 0`, bypassed with `--force`), pauses individual packages with `disable`/`enable` (`hold`/`unhold`), and self-registers so `reap update` updates reap too.

## quick start

install the latest static Linux binary (`x86_64` or `aarch64`) and self-register reap for future updates:

```sh
curl -fsSL https://raw.githubusercontent.com/khimaros/reap/master/install.sh | bash
```

or download a binary and `SHA256SUMS` manually from [GitHub Releases](https://github.com/khimaros/reap/releases), verify the checksum, and place it on `PATH`:

```sh
sha256sum -c SHA256SUMS --ignore-missing
install -m 0755 reap-v<version>-<target> ~/.local/bin/reap
```

verify the install and inspect or install a release:

```sh
reap --version
reap query github.com/khimaros/reap
reap install github.com/tontinton/maki
```

`install.sh` honors `REAP_BIN_DIR`, `REAP_PROFILE`, and `REAP_VERSION` (for pinning a specific tag).

## usage

common day-to-day commands (see [DESIGN.md](DESIGN.md) for regex matchers, monorepo `--tag` globs, `--forge` overrides, `REAP_BROWSER`, API tokens, and XDG paths):

```sh
# inspect releases for a repo or assets for a specific release URL
reap query github.com/refactoringhq/tolaria
reap query https://github.com/refactoringhq/tolaria/releases/tag/v1.0.0

# dry-run or install with asset glob, regex, custom destination, or bundle mode
reap -n install -a 'Tolaria_*_amd64.AppImage' github.com/refactoringhq/tolaria
reap install -a '/Quiet-.*[0-9]\.AppImage$/' --tag '@quiet/desktop@*' \
  -d ~/AppImages/quiet.appimage github.com/TryQuiet/quiet
reap install --bin maki github.com/tontinton/maki
reap install --bundle https://antigravity.google/releases

# update, configure per-package overrides, inspect, pause, and remove
reap update                      # update all enabled packages (add -y to skip prompts)
reap update --min-age 72h        # skip releases published less than 72h ago (or set REAP_MIN_AGE=72h)
reap set tolaria --min-age 0     # override global cooldown for one package (--clear-min-age to reset)
reap update --force              # bypass global and per-package cooldowns
reap list                        # list enabled packages (-a/--all, --disabled, or path prefix)
reap info tolaria                # print recorded install parameters and launcher paths
reap disable tolaria             # pause updates (re-enable with `reap enable tolaria`)
reap reintegrate tolaria         # rebuild .desktop launcher and icon
reap uninstall tolaria           # remove binary, bundle directory, launcher, and icon
```

## architecture

```text
URL / forge API / web page  ->  asset selection (-a / host arch)  ->  fetch & extract (bin / bundle)
                                                                              |
state.json  <-  atomic swap into ~/.local/bin + desktop launcher/icon  <------+
```

reap is a single Rust binary split across `cli`, `commands`, `forge`, `web`, `archive`, `desktop`, `state`, `config`, and `util`. package parameters live in `~/.local/state/reap/state.json` (override with `--state-dir` / `REAP_STATE_DIR`), binaries land in `~/.local/bin` (or `REAP_BIN_DIR`) via atomic `rename(2)` to avoid `ETXTBSY`, bundles unpack under `~/.local/share/reap/bundles/<name>`, and launchers/icons live under `~/.local/share/applications` and `~/.local/share/icons/reap` (override with `--data-dir` / `REAP_DATA_DIR`). write guards block mismatched `HOME`/`XDG_*` leaks and refuse loopback URLs in the default state DB unless `--allow-loopback` or an isolated state directory is used.

caveats:
- **forge rate limits and private repos**: unauthenticated GitHub API requests hit low hourly rate limits (401/403/429 aborts `update`); pass `--token` or set `GITHUB_TOKEN`, `GITLAB_TOKEN`, or `GITEA_TOKEN` (tokens are never written to disk).
- **asset checksums**: reap's own releases ship `SHA256SUMS` for manual verification and reap ignores checksum sidecars during selection, while automatic checksum/signature verification of downloaded third-party assets is planned on [ROADMAP.md](ROADMAP.md) and not yet built in.
- **external system tools**: archive extraction uses `tar`/`unzip` on `PATH`, passive AppImage desktop integration extracts launcher and icon metadata with `unsquashfs` (`squashfs-tools`) and `update-desktop-database` without executing the downloaded AppImage, and JS-rendered web release pages fall back to an installed headless Chromium/Chrome binary (override with `REAP_BROWSER` or disable with `REAP_BROWSER=none`).

## development

toolchains (`rust` and `python`) are pinned in [mise.toml](mise.toml):

```sh
mise install
make                      # build release binary (target/release/reap)
make build-debug          # fast debug build
make lint                 # cargo clippy -D warnings
make test                 # unit tests and release workflow tests
make test-e2e             # offline end-to-end CLI suite (tests/e2e_cli.sh)
make precommit            # fmt + lint + check + test + test-e2e
make media                # regenerate docs/media/hero.png deterministically
make release              # local release packaging into dist/ with SHA256SUMS
make bump                 # file-only version bump (LEVEL=minor|patch|major or VERSION=X.Y.Z)
make clean-intermediates  # remove debug/intermediate build outputs, keep target/release/reap
```

see [REQUIREMENTS.md](REQUIREMENTS.md), [DESIGN.md](DESIGN.md), [ROADMAP.md](ROADMAP.md), and [CONTRIBUTING.md](CONTRIBUTING.md).
