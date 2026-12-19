# reap

manage installations from github, gitlab, codeberg, and other gitea/forgejo
release pages. reap downloads a release asset, installs it as an executable,
remembers how you installed it, and can update it later with a single command.
for appimage desktop apps it also installs a launcher and icon, gearlever style.

## install

install the latest release (linux x86_64 or aarch64):

    curl -fsSL https://raw.githubusercontent.com/khimaros/reap/master/install.sh | bash

this downloads a static binary into `~/.local/bin` and registers reap with itself,
so a later `reap update` keeps it current alongside everything else it manages. if
that directory is not on your `PATH`, the installer adds it to `~/.bashrc`. set
`REAP_BIN_DIR` to install elsewhere, `REAP_PROFILE` to use a different shell rc, or
`REAP_VERSION` to pin a release:

    curl -fsSL https://raw.githubusercontent.com/khimaros/reap/master/install.sh | REAP_VERSION=v0.1.0 bash

or build from source:

    make
    cp target/debug/reap ~/.local/bin/

## usage

query a repository for its releases (the latest, used by `install`, is marked):

    reap query https://github.com/refactoringhq/tolaria

query a specific release url for its assets (the auto-selected one is marked):

    reap query https://github.com/refactoringhq/tolaria/releases/tag/v1.0.0

install an asset, selecting it with a glob:

    reap install -a 'Tolaria_*_amd64.AppImage' https://github.com/refactoringhq/tolaria

both `--asset` and `--tag` also accept a regex when the value is wrapped in
slashes (`/.../`), for selections a glob cannot express. for example, a release
that ships both `Quiet-<version>.AppImage` and `Quiet-<version>-experimental.AppImage`
is ambiguous to any `Quiet-*.AppImage` glob; an anchored regex picks the stable
build (its name ends in the version, so a digit precedes the extension):

    reap install -a '/Quiet-.*[0-9]\.AppImage$/' https://github.com/TryQuiet/quiet

note reap uses rust's `regex` crate (no lookaround or backreferences), so anchor
with `^`/`$` and be specific rather than trying to exclude a substring.

for a monorepo that publishes several release streams, follow one by tag glob
(reap installs the latest release whose tag matches, not the repo's latest):

    reap install --tag '@quiet/desktop@*' -d ~/AppImages/quiet.appimage https://github.com/TryQuiet/quiet

install to a specific path (the destination filename becomes the package name):

    reap install -d ~/AppImages/tolaria.appimage https://github.com/refactoringhq/tolaria

a bare host is fine; reap normalizes it to https://

    reap install github.com/refactoringhq/tolaria

update everything (or named packages), reusing the original parameters:

    reap update
    reap update tolaria

a package that fails to update (for example because upstream renamed its asset
so the stored `-a` pattern no longer matches) is reported and skipped; the rest
still update and reap exits nonzero. a forge refusing requests (status
401/403/429, usually the unauthenticated github rate limit) aborts the whole
update instead, since every later request would fail too; supply a token (see
below) and retry. to fix a renamed asset, reinstall it to the same destination
with a new pattern:

    reap install -a 'Kelivo-*-x86_64.AppImage' -d ~/AppImages/kelivo.appimage \
        github.com/Chevey339/kelivo

list installed packages, inspect one in detail, pause updates without removing
it, and remove it:

    reap list
    reap info tolaria
    reap disable tolaria     # alias: hold (skipped by `reap update`, shown as [disabled])
    reap enable tolaria      # alias: unhold
    reap uninstall tolaria

`list` takes an optional path prefix to show only packages installed under it,
which is handy when binaries and appimages live in different directories:

    reap list ~/.local/bin/
    reap list ~/AppImages/

`info` prints every parameter reap recorded (forge, match glob, bin, dest,
asset, tag, launcher/icon paths), i.e. exactly what `update` will reuse.

## naming

each installed package is keyed by a unique name: `--name` if given, otherwise
the destination filename's stem (so `-d ~/AppImages/poncho_wonky.appimage` is
`poncho_wonky`), otherwise the repository name. this keeps forks that share a
repository name distinct; a genuine clash gets a numeric suffix (`name-2`).

## archives, bundles, and platform selection

assets can be archives that contain a single binary or a full multi-resource
application bundle (binaries plus shared libraries, data packs, or resource
directories). reap extracts `.tar.gz`/`.tgz`/`.tar.xz`/`.tar.bz2`/`.tar.zst`/
`.tar` and `.zip`. single-binary archives extract that binary to `dest`, and an
appimage shipped inside a tarball (e.g. `foo-x86_64.AppImage.tar.gz`) is
unpacked and still gets a desktop launcher:

    reap install https://github.com/tontinton/maki

multi-resource archives are detected automatically (or forced with `--bundle`),
unpacked into `~/.local/share/reap/bundles/<name>`, and symlinked into `dest`
(default `~/.local/bin/<name>`). gui desktop bundles (those shipping a
`.desktop` file or an electron/gecko/qt/gtk runtime) also get a desktop
launcher and icon automatically (extracted from the bundle, electron
`app.asar`, or the release page icon; skip with `--no-desktop`). `reap update`
replaces the bundle atomically, and `reap uninstall` removes both the symlink
and the bundle directory.

with no `-a`, reap ignores assets that are not a single-binary or bundle
install for your host (checksums, signatures, docs, other-os builds like
`.dmg`/`.msi`, and distro packages like `.deb`/`.rpm`/`.flatpak`) and prefers
the one matching your arch, so the command above just works. if an archive
ships more than one executable, name the one to install (or its relative path
inside a bundle):

    reap install --bin maki https://github.com/tontinton/maki

tarball extraction uses `tar` and zip extraction uses `unzip`, which must be on
PATH. fetches show a progress indicator on an interactive terminal.

## web release pages

reap also works with arbitrary web download and release pages (not just git
forges). when a non-forge url serves html, reap extracts downloadable release
links, groups them by version, selects the host-matching asset, and remembers
the page so `reap update` tracks newer releases:

    reap query https://antigravity.google/releases
    reap install https://antigravity.google/releases
    reap install https://go.dev/dl/
    reap install https://ziglang.org/download/

static html listings work directly over http. for pages that render download
links via javascript (such as `https://antigravity.google/releases`), reap
falls back to an installed headless chromium/chrome binary (`--dump-dom`). set
`REAP_BROWSER` to specify a browser path, or `REAP_BROWSER=none` to disable
browser rendering. pass `--forge web` to force web-page scraping explicitly.

## direct downloads

a url that is not a forge repository (an unknown host, or a link straight to a
release file) is fetched directly, following redirects and using the
`Content-Disposition`/final-url filename. archives are still extracted to their
binary, and appimages still get a launcher:

    reap install -d ~/AppImages/ledger_live.appimage https://download.live.ledger.com/latest/linux?c=1

when the download redirects to a versioned filename (the url above lands on
`ledger-live-desktop-4.8.0-...`), reap records that version (`4.8.0`) as the
package version shown by `list`/`info`. otherwise `update` re-fetches such
packages when the server reports a new `ETag`/`Last-Modified`.

## confirmation and dry-run

reap asks before changing anything; the prompt defaults to yes, so pressing
enter proceeds and only an explicit `n` declines. use `-y` to skip the prompt
and `-n` for a dry run that reports what would happen:

    reap -y update
    reap -n install -a '*.AppImage' https://github.com/refactoringhq/tolaria

## desktop launchers

appimages get a `.desktop` launcher and icon by default, pointing at the
installed binary. the launcher uses the best icon the appimage ships (a scalable
svg, else the largest png), copied into `~/.local/share/icons/reap` and
referenced by absolute path (gnome loads and scales the file directly, so no icon
theme or cache is involved). install reports where the files were written.
control this with `--no-desktop` (skip) or `--desktop` (force for non-appimage
assets). launchers are removed on `uninstall`.

to rebuild launchers and icons for already-installed appimages (for example to
pick up icon-quality improvements), run:

    reap reintegrate          # all appimage packages
    reap reintegrate tolaria  # a specific package

gnome shell keeps an in-memory render cache, so a changed icon may only refresh
after a logout/login (on x11, `Alt+F2` then `r`).

## forges

the forge is detected from the url. for self-hosted instances, override it:

    reap install --forge gitea -a '*.AppImage' https://git.example.org/me/app

## api tokens

to raise api rate limits or reach private releases, pass a personal token with
`--token` (it works with any command and any forge):

    reap --token ghp_xxx install -a '*.AppImage' https://github.com/me/private

alternatively set `GITHUB_TOKEN`, `GITLAB_TOKEN`, or `GITEA_TOKEN` in the
environment. `--token` overrides the environment. tokens are never written to
disk, so supply one again (via flag or environment) when running `update`.

## paths

- binaries: `~/.local/bin` (override with `REAP_BIN_DIR`)
- bundles: `~/.local/share/reap/bundles`
- launchers: `~/.local/share/applications`
- icons: `~/.local/share/icons/reap`
- state: `~/.local/state/reap/state.json`
