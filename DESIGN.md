# DESIGN

`reap` is a single binary crate that installs and updates executables from
forge release pages.

## modules

- `cli` -- clap definitions for the command line.
- `commands` -- the command handlers (query, install, update, list, info,
  reintegrate, uninstall) plus the confirmation/dry-run gate, asset selection,
  and package naming.
- `forge` -- url normalization/parsing, forge detection, the release api clients
  (latest, by-tag, list), url probing (web page vs direct file), asset and
  direct downloads (with a tty progress indicator).
- `web` -- scraping downloadable release links from arbitrary html pages, with
  a headless chromium fallback for js-rendered pages.
- `archive` -- extracting `.tar.*`/`.zip` assets into either a single binary or
  a full bundle directory symlinked from `dest`.
- `state` -- the on-disk record of installed packages and their parameters.
- `desktop` -- appimage and bundle launcher extraction and installation/removal.
- `config` -- resolution of xdg paths.
- `util` -- small pure helpers (timestamps, sizes, tilde expansion, chmod).

## forges

urls are normalized first (a bare `github.com/owner/repo` gains an `https://`
scheme). a repository url is parsed into `forge`, `host`, `owner`, and `name`;
the forge is detected from the host (github.com, codeberg.org/gitea/forgejo,
gitlab) and can be overridden with `--forge` for self-hosted instances. owner
keeps gitlab subgroups joined by '/'. a release url
(`.../releases/tag/<tag>`, gitlab `.../-/releases/<tag>`, or
`.../releases/latest`) additionally yields a tag.

each forge resolves a release into a normalized
`Release { tag, assets: [{ name, url, size }], published_at }`, and exposes
latest, by-tag, and list-all operations:

- github and gitea share `/repos/{owner}/{name}/releases{,/latest,/tags/<t>}`
  (parsing `published_at`, falling back to `created_at`).
- gitlab uses `/projects/{id}/releases{,/<t>}` with `assets.links`, where the
  project id is the percent-encoded `owner/name` (parsing `released_at`, falling
  back to `created_at`).

`query` uses these: a repo url lists releases (marking the latest), a release url
lists that release's assets (marking the one selection would pick).

api base urls are overridable via `REAP_GITHUB_API_BASE`,
`REAP_GITEA_API_BASE`, and `REAP_GITLAB_API_BASE`, which is how the e2e tests
point the client at a local server. an optional auth token is sent as a bearer
header: the global `--token` flag wins, otherwise the forge's `GITHUB_TOKEN`,
`GITEA_TOKEN`, or `GITLAB_TOKEN` environment variable is used. tokens are never
persisted, so `update` reads them from the flag or environment at run time.

## asset selection

with `-a`, assets are filtered by a `util::Matcher`: a `/.../`-delimited value is
a regex, anything else is a glob (the same matcher backs `--tag`). regex covers
selections globs cannot, e.g. anchoring with `$` to pick `Foo-<version>.AppImage`
but not `Foo-<version>-experimental.AppImage`. without `-a`, an asset is dropped unless it
is plausibly a single-binary install for the host: checksum/signature/doc/metadata
sidecars (`.sha256`, `.asc`, `.txt`, `.md`, `.yml`, `.blockmap`,
license/readme/changelog, ...), artifacts for another os (tokens like
`darwin`/`mac`/`windows` or extensions like `.dmg`/`.msi`, relative to
`std::env::consts::OS`), distro packages (`.deb`/`.rpm`/`.flatpak`/`.snap`/...),
and builds tagged with a non-host cpu arch (plus macos `.app.tar.*` bundles on
linux) are all excluded. an ambiguous result is then narrowed by dropping
foreign-arch builds and preferring the host arch; an asset with no arch token
survives (e.g. an arch-less `Foo-1.2.3.AppImage`). when auto-selecting without
`-a`, a matching native linux `.tar.*` bundle (excluding `.AppImage.tar.*` and
`.app.tar.*`; on `x86_64` linux, also keeping arch-unspecified tarballs tagged
with `linux` when no explicit-arch tarball exists) is preferred over `.AppImage`,
and a bare `.AppImage` is preferred over a wrapped `.AppImage.tar.*`. only a single remaining asset is accepted;
anything else is an error listing the candidates.

token matching is word-boundary aware (`contains_token`), so `mac` matches
`App-mac.zip` but not `macchanger`, and `arm` does not match `armv7l`. this makes
`reap install <url>` work for messy real-world releases (electron-builder,
cargo-dist, goreleaser); the cases are pinned in unit tests in `commands`.

an asset is treated as an appimage (for default launcher integration) when
`.appimage` appears anywhere in the asset or destination name, which also covers
appimages delivered inside an archive (`foo.AppImage.tar.gz`).

## install flow

1. parse url -> fetch latest release -> select the asset (see above).
2. resolve the destination: `-d` file/dir, else `~/.local/bin/<name>`.
3. print the plan and gate on confirmation (`-y` / `-n`).
4. fetch the asset, showing a progress indicator on a tty. archives are
   extracted (shelling out to `tar`/`unzip`) and reduced to their single binary
   or installed as a bundle: the `--bin` hint, else the lone runnable
   executable (ignoring shared libraries and known chromium/gecko helper
   binaries such as `chrome-sandbox` and `chrome_crashpad_handler`), else the
   file matching the package or fallback name. single-file installs write via a
   sibling temp file and `rename(2)` atomically into `dest` (avoiding `ETXTBSY`
   when replacing a currently-executing binary), and `chmod +x` the installed
   file.
5. for appimages (unless `--no-desktop`), integrate a launcher and report the
   paths written.
6. record all parameters (including the `bin` hint) in the state file.

`update` reconstructs each repo from the stored url and forge, refetches the
latest release, and re-runs the same install path with the stored match,
destination, and desktop choice. packages marked `disabled: true` (via
`disable`/`hold` or by editing `state.json`) are skipped without contacting the
upstream source and reported as `<name>: skipped (disabled)`; `enable`/`unhold`
clears the flag. when a minimum release age cooldown is configured (via
`--min-age <duration>`, e.g. `72h` or `3d`, or `REAP_MIN_AGE`, bypassed with
`--min-age 0` or `update --force`), releases whose `published_at` (or direct
`Last-Modified`) is newer than the window are skipped without failing the run.
each package can also store its own `min_age` override (set via
`install --min-age <duration>` or `set`/`config <name> --min-age <duration>`,
cleared via `--clear-min-age` or `--min-age none`), which takes precedence over
the global `--min-age` / `REAP_MIN_AGE` cooldown; `update --force` bypasses both
global and per-package cooldowns. only packages whose tag changed are touched.
each package is planned and applied independently: a failure is reported as
`error: <name>: ...` and skipped, and the command exits nonzero after the rest
have been processed. the exception is a forge api refusing the client (401, 403,
429: a bad token or an exhausted rate limit), surfaced by `get_json` as a typed
`forge::Refused` error; it would fail every package alike, so it aborts.

## web release pages

when a non-forge url responds with `text/html` (or `--forge web` is passed),
reap treats it as a web release listing rather than a direct file download.
`web` parses `<a href>` links from the static html first, resolving relative
urls against the page url; if static html contains no downloadable artifact
links (a js-rendered page such as `antigravity.google/releases`), it shells out
to an installed chromium-family browser (`--headless=new --dump-dom`, override
with `REAP_BROWSER` or disable with `REAP_BROWSER=none`) and parses the
rendered dom.

discovered links are grouped by dotted version parsed from the url path and
sorted descending so the newest version is selected. when multiple links share
a filename or the filename omits platform tokens while its parent path segment
carries them (e.g. `linux-x64/Antigravity.tar.gz`), the parent segment is
prefixed so host selection and `-a` globs can distinguish builds. the package
name defaults to the selected asset's stripped stem (e.g. `antigravity`, `go`,
`zig`). web packages are recorded with `forge: "web"`, so `reap update`
re-scrapes the page and updates whenever a newer version appears.

## bundle archives

archives containing runtime resources (shared libraries, data packs, or resource
subdirectories) alongside runnable binaries are auto-detected as bundles (or
forced with `--bundle`), while single-binary archives and appimage-in-archive
assets keep extracting a single file. archives are staged under
`$XDG_DATA_HOME/reap/bundles` (keeping large downloads off `/tmp` ramfs), any
lone top-level directory is unwrapped, the tree is swapped atomically into
`$XDG_DATA_HOME/reap/bundles/<name>`, and `dest` is symlinked to the chosen
entrypoint binary (preferring `bin/<name>` wrappers over root binaries, then
matching the package or fallback name, or `--bin`). bundles with an embedded
`.desktop` file or gui app runtime markers (electron `resources/app.asar`,
`chrome-sandbox`, gecko, flutter `data/flutter_assets` / `libflutter_linux_gtk.so`,
qt/gtk) auto-integrate unless `--no-desktop` is given, reading metadata and icons
from the bundle (including electron `app.asar`, flutter `data/flutter_assets`
`<pkg>` / `app_icon`, or a web page's `<link rel="icon">` fallback); `--desktop`
synthesizes a launcher for any other bundle. `uninstall` removes both the symlink and the bundle
directory. when a release listing omits asset sizes (e.g. web or gitlab),
`install` probes `Content-Length` for the selected asset before printing the
plan, and `query` omits unknown sizes instead of printing `0 B`.

## direct downloads

a url whose host is not a known forge (or a known-forge url pointing straight at
a release file) is installed directly: reap fetches it once (following
redirects), takes the filename from `Content-Disposition` or the final url,
extracts it if it is an archive, and records the package with `direct: true` and
a version token. the token is a dotted version parsed from the resolved filename
when one is present (so a url like ledger's `/latest/linux`, which 302-redirects
to `ledger-live-desktop-4.8.0-...`, records `4.8.0` rather than the opaque
`ETag`), falling back to the response `ETag`/`Last-Modified`. `update` re-probes
that token to decide whether to re-fetch; the probe is a `GET` that follows
redirects but never reads the body (a `HEAD` would not do, since some servers,
e.g. ledger, redirect `HEAD` to an error page while `GET` reaches the versioned
file). direct packages carry no forge.

## naming

the package key (also the state-map key and the launcher/icon basename) is
unique: `--name`, else the destination file's stem, else the repo/archive name;
on a genuine clash with a different destination, a numeric suffix is appended.
deriving from the destination keeps same-repo-name forks distinct and gives
meaningful keys (e.g. `the-via/releases` installed as `via.appimage` -> `via`).

## state

`~/.local/state/reap/state.json` maps the unique key to its full install record:
url, forge (null for direct), owner, repo, match glob, bin hint, destination,
installed tag, asset name, `direct`, desktop flag, and the launcher/icon paths
(so uninstall can clean up). the `info` command prints this record verbatim.

## desktop integration

an appimage is inspected passively without executing the downloaded binary:
`desktop` locates the embedded squashfs v4 payload from the elf section-table
end offset (falling back to a validated squashfs superblock scan) and shells out
to `unsquashfs -o <offset>` to unpack only launcher and icon paths into a
throwaway directory, rejecting any symlink that escapes the extracted root. on
`install`/`update`, `unsquashfs -l` also inspects the squashfs listing passively
and warns on stderr if the appimage bundles `libglib-2.0.so*` without
`gio/modules` or `librsvg-2.so*` without `libpixbufloader*` (hinting a matching
native `.tar.*` asset when the release ships one). the embedded `.desktop` is
rewritten so `Exec`/`TryExec` point at the installed binary while preserving
trailing field codes. icon discovery walks the extracted appimage or bundle
directory with bounded recursion (skipping noise dirs like `node_modules`,
`locales`, `docs`, `tests`, `.git`) and ranks candidates by name match
(`<pkg>`/binary stem > `app_icon` > `icon` > `logo`), format (svg > png > xpm),
standard freedesktop icon dirs, `NxN` size hint, and file size, falling back to
`.DirIcon`. it is copied into `~/.local/share/icons/reap/<name>.<ext>` and the
launcher's `Icon=` is set to that absolute path, which gnome loads and scales
directly. this deliberately
avoids the icon-theme machinery (size-matched directories, `index.theme`, an icon
cache) -- an absolute-path icon needs none of it. the launcher is
`reap-<name>.desktop` and `update-desktop-database` is refreshed. integration is
best-effort: a failure warns but never aborts the install. `reintegrate` removes
the recorded launcher/icon and rebuilds them, which is how existing installs pick
up icon improvements. (gnome shell caches rendered icons in memory, so a changed
icon may need a shell reload to show.)

## paths

xdg defaults, each overridable: binaries in `~/.local/bin` (or `REAP_BIN_DIR`),
bundles in `$XDG_DATA_HOME/reap/bundles`, launchers in
`$XDG_DATA_HOME/applications`, icons in `$XDG_DATA_HOME/icons/reap` (override
data root with `--data-dir` / `REAP_DATA_DIR`), and state in
`$XDG_STATE_HOME/reap/state.json` (override with `--state-dir` /
`REAP_STATE_DIR`).

to prevent test harnesses from leaking ephemeral installs into a real user's
state or data directories, `config::guard_write` refuses state/data mutations
when (1) `HOME` differs from the user's `/etc/passwd` home while an inherited
`XDG_STATE_HOME` or `XDG_DATA_HOME` still resolves inside the passwd home
(unless `--state-dir`/`REAP_STATE_DIR` or `--data-dir`/`REAP_DATA_DIR` is
explicitly set), (2) a loopback url (`127.0.0.0/8`, `::1`, `localhost`,
`*.localhost`) would be recorded in the default state db (unless
`--allow-loopback` / `REAP_ALLOW_LOOPBACK=1` or a non-default state dir is
used), or (3) a temporary-directory install destination would be recorded in
the default state db.

## releases

pushing a `vX.Y.Z` tag runs `.github/workflows/release.yml` (triggered by the
glob `v[0-9]*.[0-9]*.[0-9]*` with all third-party actions pinned to 40-char
commit shas, `concurrency` per tag, and read-only top-level permissions): a
`check` job validates the exact `^v[0-9]+\.[0-9]+\.[0-9]+$` regex and verifies
that `Cargo.toml`'s version matches `${GITHUB_REF_NAME#v}`; a `build` matrix
compiles a static binary natively on each arch (`x86_64-unknown-linux-musl` on
an x86_64 runner, `aarch64-unknown-linux-musl` on an arm runner) with `--locked`
and `--remap-path-prefix` and stages the stripped binary as
`reap-<tag>-<target>`; a `publish` job checks out `.github/release-notes.md`,
writes a sorted `SHA256SUMS` file, and creates or updates the github release
with `gh` (prepending `.github/release-notes.md` above `--generate-notes`).
`--version` and `USER_AGENT`
use standard `CARGO_PKG_VERSION`, and `make bump` (`scripts/bump.py`, file-only
with no git mutations, defaulting to `LEVEL=minor` or accepting
`LEVEL=patch|minor|major` / `VERSION=X.Y.Z`) updates `Cargo.toml` and patches
local `[[package]]` entries directly in `Cargo.lock` without invoking `cargo`. the rust toolchain is pinned in
`mise.toml` (installed with `MISE_AUTO_INSTALL=0` and `install_args: rust`) so
ci matches local builds, and `musl-tools` supplies the musl c compiler the
`ring` dependency needs for a fully static binary. asset names stay bare
`reap-<tag>-<target-triple>` binaries so `install.sh` needs only `curl` and
`reap install github.com/khimaros/reap` picks the host build with no `-a`
(ignoring `SHA256SUMS`). `tests/test_release_workflow.py` validates the
workflow invariants and `scripts/bump.py` during `make precommit`.

`install.sh` is a `curl | bash` bootstrap: it detects the host target, resolves the
latest tag from the `/releases/latest` redirect (or honors `REAP_VERSION`),
downloads that binary, then hands off to `reap install github.com/khimaros/reap`
so the install runs through the normal flow and is recorded in state -- a later
`reap update` keeps reap itself current. if the hand-off cannot reach the forge it
falls back to installing the downloaded binary without registration. the
`REAP_BASE_URL`/`REAP_REPO`/`REAP_VERSION` overrides mirror `REAP_GITHUB_API_BASE`,
so the e2e suite exercises the whole flow offline.

## dependencies

clap (cli), serde/serde_json (state + api json), ureq (http), glob and regex
(asset/tag matching), anyhow (errors). url encoding and date formatting are implemented
locally to avoid extra dependencies. archive extraction, desktop integration, and js-rendered web pages shell out to
system tools already expected on a linux desktop (`tar`, `unzip`, `unsquashfs`
from `squashfs-tools`, `update-desktop-database`, and optionally chromium/chrome)
rather than adding crates.
