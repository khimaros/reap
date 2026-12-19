#!/usr/bin/env bash
#
# end-to-end integration tests for the reap cli.
#
# run with: ./tests/e2e_cli.sh
#
# these tests drive the real binary against a local http server that mimics the
# github release api, so no network access is required. a fake appimage exercises
# the desktop launcher integration. python3 is required.

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

REAP="${REAP:-./target/debug/reap}"
INSTALL_SH="$(dirname "$0")/../install.sh"
TEST_DIR="$(mktemp -d /tmp/reap-e2e-XXXXXX)"
SERVE_ROOT="$TEST_DIR/serve"
HTTP_LOG="$TEST_DIR/http.log"

# redirect every install location under the fake home.
export HOME="$TEST_DIR/home"
export XDG_STATE_HOME="$HOME/.local/state"
export XDG_DATA_HOME="$HOME/.local/share"
unset REAP_BIN_DIR

BIN_DIR="$HOME/.local/bin"
APPS_DIR="$XDG_DATA_HOME/applications"
ICONS_DIR="$XDG_DATA_HOME/icons/reap"
BUNDLES_DIR="$XDG_DATA_HOME/reap/bundles"
STATE_FILE="$XDG_STATE_HOME/reap/state.json"

REPO_URL="https://github.com/refactoringhq/tolaria"
RELEASE_FILE="$SERVE_ROOT/repos/refactoringhq/tolaria/releases/latest"
TOOL_URL="https://github.com/acme/tool"
ZIP_URL="https://github.com/acme/ztool"
WRAP_URL="https://github.com/acme/wrapped"
QUIET_URL="https://github.com/acme/quiet"
RENAMED_URL="https://github.com/acme/renamed"

PASS=0
FAIL=0
HTTP_PID=""

log() { echo -e "${YELLOW}[INFO]${NC} $*"; }
pass() { echo -e "${GREEN}[PASS]${NC} $*"; PASS=$((PASS + 1)); }
fail() { echo -e "${RED}[FAIL]${NC} $*"; FAIL=$((FAIL + 1)); }

cleanup() {
    [ -n "$HTTP_PID" ] && kill "$HTTP_PID" 2>/dev/null || true
    rm -rf "$TEST_DIR"
}
trap cleanup EXIT

# assert helpers
check() { if eval "$2"; then pass "$1"; else fail "$1"; fi; }
check_not() { if eval "$2"; then fail "$1"; else pass "$1"; fi; }

make_appimage() {
    # a fake appimage that, like the real type-2 runtime, can extract its
    # contents (a .desktop and an icon) in response to --appimage-extract.
    cat > "$1" <<'APPIMAGE'
#!/usr/bin/env bash
if [ "${1:-}" = "--appimage-extract" ]; then
    mkdir -p squashfs-root
    cat > squashfs-root/tolaria.desktop <<DESKTOP
[Desktop Entry]
Type=Application
Name=Tolaria
Exec=AppRun %U
Icon=tolaria
Categories=Utility;
DESKTOP
    # mimic a real appimage icon layout: a low-res top-level icon and .DirIcon
    # thumbnail next to full-size and scalable icons under usr/share/icons.
    printf 'low-res-png' > squashfs-root/tolaria.png
    cp squashfs-root/tolaria.png squashfs-root/.DirIcon
    mkdir -p squashfs-root/usr/share/icons/hicolor/256x256/apps
    mkdir -p squashfs-root/usr/share/icons/hicolor/512x512/apps
    mkdir -p squashfs-root/usr/share/icons/hicolor/scalable/apps
    printf 'png-256' > squashfs-root/usr/share/icons/hicolor/256x256/apps/tolaria.png
    printf 'png-512' > squashfs-root/usr/share/icons/hicolor/512x512/apps/tolaria.png
    printf '<svg>scalable</svg>' > squashfs-root/usr/share/icons/hicolor/scalable/apps/tolaria.svg
    exit 0
fi
echo "tolaria fake appimage"
APPIMAGE
    chmod +x "$1"
}

make_png_appimage() {
    # an appimage whose only icon is a png (no svg), to exercise the png path.
    cat > "$1" <<'APPIMAGE'
#!/usr/bin/env bash
if [ "${1:-}" = "--appimage-extract" ]; then
    mkdir -p squashfs-root/usr/share/icons/hicolor/256x256/apps
    cat > squashfs-root/bigicon.desktop <<DESKTOP
[Desktop Entry]
Type=Application
Name=BigIcon
Exec=AppRun
Icon=bigicon
DESKTOP
    printf 'png-bytes' > squashfs-root/usr/share/icons/hicolor/256x256/apps/bigicon.png
    exit 0
fi
echo "bigicon fake appimage"
APPIMAGE
    chmod +x "$1"
}

write_release() {
    # $1 = version. serves the release as /releases/latest, /releases/tags/<v>,
    # and (via an index.html) the /releases list, mirroring the github api.
    local version="$1"
    local asset="Tolaria_${version}_amd64.AppImage"
    local rdir="$SERVE_ROOT/repos/refactoringhq/tolaria/releases"
    mkdir -p "$rdir/tags" "$SERVE_ROOT/assets"
    make_appimage "$SERVE_ROOT/assets/$asset"
    local obj
    obj=$(cat <<JSON
{ "tag_name": "v${version}", "assets": [ {"name": "${asset}", "browser_download_url": "http://127.0.0.1:${PORT}/assets/${asset}", "size": 8} ] }
JSON
)
    printf '%s\n' "$obj" > "$rdir/latest"
    printf '%s\n' "$obj" > "$rdir/tags/v${version}"
    printf '[%s]\n' "$obj" > "$rdir/index.html"
}

write_archive_release() {
    # a release shipping per-platform tarballs plus a checksums file. the linux
    # tarball holds one executable binary and a readme, so reap must select the
    # host-matching archive and extract just the binary.
    local ver="$1"
    local arch; arch="$(uname -m)"
    local linux="tool-${ver}-${arch}-unknown-linux-gnu.tar.gz"
    local mac="tool-${ver}-${arch}-apple-darwin.tar.gz"
    local release="$SERVE_ROOT/repos/acme/tool/releases/latest"
    local stage="$TEST_DIR/tool-stage"
    mkdir -p "$(dirname "$release")" "$SERVE_ROOT/assets"
    rm -rf "$stage"; mkdir -p "$stage/tool-${ver}"
    printf '#!/bin/sh\necho "tool %s"\n' "$ver" > "$stage/tool-${ver}/tool"
    chmod +x "$stage/tool-${ver}/tool"
    printf 'the manual\n' > "$stage/tool-${ver}/README.md"
    tar -C "$stage" -czf "$SERVE_ROOT/assets/$linux" "tool-${ver}"
    cp "$SERVE_ROOT/assets/$linux" "$SERVE_ROOT/assets/$mac"
    printf 'deadbeef\n' > "$SERVE_ROOT/assets/sha256sums.txt"
    cat > "$release" <<JSON
{
  "tag_name": "v${ver}",
  "assets": [
    {"name": "${linux}", "browser_download_url": "http://127.0.0.1:${PORT}/assets/${linux}", "size": 1},
    {"name": "${mac}", "browser_download_url": "http://127.0.0.1:${PORT}/assets/${mac}", "size": 1},
    {"name": "sha256sums.txt", "browser_download_url": "http://127.0.0.1:${PORT}/assets/sha256sums.txt", "size": 1}
  ]
}
JSON
}

write_renamed_release() {
    # $1 = asset name, $2 = version. lets a test rename the asset between
    # releases (as kelivo did) so the stored -a glob stops matching.
    local release="$SERVE_ROOT/repos/acme/renamed/releases/latest"
    mkdir -p "$(dirname "$release")" "$SERVE_ROOT/assets"
    make_appimage "$SERVE_ROOT/assets/$1"
    cat > "$release" <<JSON
{ "tag_name": "v$2", "assets": [
  {"name": "$1", "browser_download_url": "http://127.0.0.1:${PORT}/assets/$1", "size": 8}
]}
JSON
}

write_zip_release() {
    # a zip holding two executables, so installing requires --bin to disambiguate.
    local release="$SERVE_ROOT/repos/acme/ztool/releases/latest"
    local stage="$TEST_DIR/ztool-stage"
    mkdir -p "$(dirname "$release")" "$SERVE_ROOT/assets"
    rm -rf "$stage"; mkdir -p "$stage"
    printf '#!/bin/sh\necho "ztool ok"\n' > "$stage/ztool"
    printf '#!/bin/sh\necho other\n' > "$stage/other"
    chmod +x "$stage/ztool" "$stage/other"
    ( cd "$stage" && zip -q "$SERVE_ROOT/assets/ztool-1.0.0.zip" ztool other )
    cat > "$release" <<JSON
{ "tag_name": "v1.0.0", "assets": [
  {"name": "ztool-1.0.0.zip", "browser_download_url": "http://127.0.0.1:${PORT}/assets/ztool-1.0.0.zip", "size": 1}
]}
JSON
}

write_wrapped_release() {
    # an appimage delivered inside a tarball, surrounded by decoy assets (docs, a
    # distro package, another os) that must all be ignored on a linux host.
    local release="$SERVE_ROOT/repos/acme/wrapped/releases/latest"
    local stage="$TEST_DIR/wrap-stage"
    mkdir -p "$(dirname "$release")" "$SERVE_ROOT/assets"
    rm -rf "$stage"; mkdir -p "$stage"
    make_appimage "$stage/wrapped.AppImage"
    tar -C "$stage" -czf "$SERVE_ROOT/assets/wrapped-x86_64.AppImage.tar.gz" wrapped.AppImage
    printf 'doc\n' > "$SERVE_ROOT/assets/README.txt"
    printf 'pkg\n' > "$SERVE_ROOT/assets/wrapped_1.0.0_amd64.deb"
    printf 'mac\n' > "$SERVE_ROOT/assets/wrapped-Darwin-x86_64.dmg"
    cat > "$release" <<JSON
{ "tag_name": "v1.0.0", "assets": [
  {"name":"wrapped-x86_64.AppImage.tar.gz","browser_download_url":"http://127.0.0.1:${PORT}/assets/wrapped-x86_64.AppImage.tar.gz","size":1},
  {"name":"README.txt","browser_download_url":"http://127.0.0.1:${PORT}/assets/README.txt","size":1},
  {"name":"wrapped_1.0.0_amd64.deb","browser_download_url":"http://127.0.0.1:${PORT}/assets/wrapped_1.0.0_amd64.deb","size":1},
  {"name":"wrapped-Darwin-x86_64.dmg","browser_download_url":"http://127.0.0.1:${PORT}/assets/wrapped-Darwin-x86_64.dmg","size":1}
]}
JSON
}

write_monorepo_release() {
    # a monorepo whose newest release is mobile-only (an .apks), with an older
    # desktop release carrying the linux appimage. mirrors TryQuiet/quiet.
    local rel="$SERVE_ROOT/repos/acme/monomix/releases"
    mkdir -p "$rel" "$SERVE_ROOT/assets"
    make_appimage "$SERVE_ROOT/assets/monomix-desktop-1.0.0-x86_64.AppImage"
    printf 'apks' > "$SERVE_ROOT/assets/app-standard-release.apks"
    local mobile desktop
    mobile='{ "tag_name": "@acme/mobile@2.0.0", "assets": [ {"name": "app-standard-release.apks", "browser_download_url": "http://127.0.0.1:'"$PORT"'/assets/app-standard-release.apks", "size": 4} ] }'
    desktop='{ "tag_name": "@acme/desktop@1.0.0", "assets": [ {"name": "monomix-desktop-1.0.0-x86_64.AppImage", "browser_download_url": "http://127.0.0.1:'"$PORT"'/assets/monomix-desktop-1.0.0-x86_64.AppImage", "size": 8} ] }'
    printf '%s\n' "$mobile" > "$rel/latest"
    printf '[%s,%s]\n' "$mobile" "$desktop" > "$rel/index.html"
}

write_experimental_release() {
    # two appimages differing only by an -experimental infix, like TryQuiet
    # releases. a glob (Quiet-*.AppImage) matches both and stays ambiguous; only
    # an anchored regex can pick the stable build version-independently.
    local rel="$SERVE_ROOT/repos/acme/quiet/releases/latest"
    local stable="Quiet-7.4.1-alpha.1.AppImage"
    local experimental="Quiet-7.4.1-alpha.1-experimental.AppImage"
    mkdir -p "$(dirname "$rel")" "$SERVE_ROOT/assets"
    make_appimage "$SERVE_ROOT/assets/$stable"
    make_appimage "$SERVE_ROOT/assets/$experimental"
    cat > "$rel" <<JSON
{ "tag_name": "v7.4.1-alpha.1", "assets": [
  {"name": "$experimental", "browser_download_url": "http://127.0.0.1:${PORT}/assets/$experimental", "size": 8},
  {"name": "$stable", "browser_download_url": "http://127.0.0.1:${PORT}/assets/$stable", "size": 8}
]}
JSON
}

write_reap_release() {
    # stage a real reap release so install.sh can bootstrap a binary and then hand
    # off to `reap install`, which records reap in its own state for `reap update`.
    # the github-api release lists both musl triples (+ a checksum) so reap's own
    # selector must pick the host one; the asset is the bare binary.
    local ver="v9.9.9" host other
    case "$(uname -m)" in
        x86_64 | amd64) host=x86_64 ;;
        aarch64 | arm64) host=aarch64 ;;
        *) host="$(uname -m)" ;;
    esac
    other="aarch64-unknown-linux-musl"
    [ "$host" = "aarch64" ] && other="x86_64-unknown-linux-musl"
    host="$host-unknown-linux-musl"
    local dl="$SERVE_ROOT/khimaros/reap/releases/download/$ver"
    local api="$SERVE_ROOT/repos/khimaros/reap/releases/latest"
    mkdir -p "$dl" "$(dirname "$api")"
    cp "$REAP" "$dl/reap-$ver-$host"
    sha256sum "$dl/reap-$ver-$host" > "$dl/reap-$ver-$host.sha256"
    local base="http://127.0.0.1:${PORT}/khimaros/reap/releases/download/$ver"
    cat > "$api" <<JSON
{ "tag_name": "$ver", "assets": [
  {"name": "reap-$ver-$host", "browser_download_url": "$base/reap-$ver-$host", "size": 1},
  {"name": "reap-$ver-$other", "browser_download_url": "$base/reap-$ver-$other", "size": 1},
  {"name": "reap-$ver-$host.sha256", "browser_download_url": "$base/reap-$ver-$host.sha256", "size": 1}
]}
JSON
}

start_server() {
    mkdir -p "$SERVE_ROOT"
    # -u keeps stdout unbuffered so the "Serving HTTP on ... port N" line
    # reaches the log immediately and we can read the chosen ephemeral port. the
    # helper serves files like `http.server` but also issues the 302 redirects
    # the direct-download tests need.
    python3 -u "$(dirname "$0")/server.py" "$SERVE_ROOT" >"$HTTP_LOG" 2>&1 &
    HTTP_PID=$!
    for _ in $(seq 1 50); do
        PORT="$(sed -n 's/.*port \([0-9]\{1,\}\).*/\1/p' "$HTTP_LOG" | head -n1)"
        [ -n "${PORT:-}" ] && return 0
        sleep 0.1
    done
    echo "http server failed to start" >&2
    cat "$HTTP_LOG" >&2
    exit 1
}

main() {
    command -v python3 >/dev/null || { echo "python3 is required" >&2; exit 1; }
    [ -x "$REAP" ] || { echo "binary not found at $REAP (run make build)" >&2; exit 1; }
    mkdir -p "$HOME"

    start_server
    export REAP_GITHUB_API_BASE="http://127.0.0.1:${PORT}"
    write_release "1.0.0"

    log "query on a repo url lists releases (marking the latest)"
    out="$("$REAP" query "$REPO_URL")"
    check "query lists release tag" '[[ "$out" == *"v1.0.0"* ]]'
    check "query marks the latest release" '[[ "$out" == *"* v1.0.0"* ]]'

    log "query on a release url lists its assets (marking the default)"
    out="$("$REAP" query "$REPO_URL/releases/tag/v1.0.0")"
    check "query lists the asset" '[[ "$out" == *"Tolaria_1.0.0_amd64.AppImage"* ]]'
    check "query marks the default asset" '[[ "$out" == *"* Tolaria_1.0.0_amd64.AppImage"* ]]'

    log "dry-run install changes nothing"
    "$REAP" -n install -a 'Tolaria_*_amd64.AppImage' "$REPO_URL" >/dev/null
    check_not "dry-run wrote no binary" '[ -e "$BIN_DIR/tolaria" ]'
    check_not "dry-run wrote no state" '[ -e "$STATE_FILE" ]'

    log "install downloads, installs, and integrates a launcher"
    "$REAP" install -y -a 'Tolaria_*_amd64.AppImage' "$REPO_URL" >/dev/null
    check "binary installed" '[ -x "$BIN_DIR/tolaria" ]'
    check "state recorded" '[ -e "$STATE_FILE" ]'
    check "desktop launcher created" '[ -e "$APPS_DIR/reap-tolaria.desktop" ]'
    check "scalable icon preferred over raster" '[ -e "$ICONS_DIR/tolaria.svg" ]'
    check "icon is the scalable source" '[ "$(cat "$ICONS_DIR/tolaria.svg")" = "<svg>scalable</svg>" ]'
    check_not "low-res raster not used" '[ -e "$ICONS_DIR/tolaria.png" ]'
    check "launcher Icon is the absolute icon path" 'grep -q "^Icon=$ICONS_DIR/tolaria.svg$" "$APPS_DIR/reap-tolaria.desktop"'
    check "launcher Exec points at binary" 'grep -q "Exec=$BIN_DIR/tolaria" "$APPS_DIR/reap-tolaria.desktop"'
    check "launcher preserves field code" 'grep -q "%U" "$APPS_DIR/reap-tolaria.desktop"'
    check "state stores match pattern" 'grep -q "Tolaria_\*_amd64.AppImage" "$STATE_FILE"'

    log "list reports the installed package"
    out="$("$REAP" list)"
    check "list shows name" '[[ "$out" == *"tolaria"* ]]'
    check "list shows version" '[[ "$out" == *"v1.0.0"* ]]'

    log "update is a no-op when up to date"
    out="$("$REAP" update -y)"
    check "update reports up to date" '[[ "$out" == *"up to date"* ]]'

    log "update installs a newer release reusing stored parameters"
    write_release "1.1.0"
    "$REAP" update -y >/dev/null
    check "state updated to new tag" 'grep -q "v1.1.0" "$STATE_FILE"'
    check_not "old tag gone from state" 'grep -q "v1.0.0" "$STATE_FILE"'

    log "install honors an explicit -d destination"
    "$REAP" install -y --name tol2 -d "$TEST_DIR/custom/mytol.appimage" \
        -a 'Tolaria_*_amd64.AppImage' "$REPO_URL" >/dev/null
    check "custom dest installed" '[ -x "$TEST_DIR/custom/mytol.appimage" ]'

    log "package key derives from the dest filename, not the repo name"
    "$REAP" install -y -d "$TEST_DIR/named/viaclient.appimage" \
        -a 'Tolaria_*_amd64.AppImage' "$REPO_URL" >/dev/null
    check "key is the dest stem" 'grep -q "\"viaclient\":" "$STATE_FILE"'

    log "same-named package at a different path gets a unique state key"
    "$REAP" install -y -d "$TEST_DIR/alt/tolaria.appimage" \
        -a 'Tolaria_*_amd64.AppImage' "$REPO_URL" >/dev/null
    check "second copy installed" '[ -x "$TEST_DIR/alt/tolaria.appimage" ]'
    check "unique key allocated" 'grep -q "\"tolaria-2\":" "$STATE_FILE"'
    check "original key intact" 'grep -q "\"tolaria\":" "$STATE_FILE"'

    log "list filters to packages under a path prefix"
    out="$("$REAP" list "$TEST_DIR/custom/")"
    check "prefix includes a matching dest" '[[ "$out" == *"custom/mytol.appimage"* ]]'
    check_not "prefix excludes other dests" '[[ "$out" == *"alt/tolaria.appimage"* ]]'
    out="$("$REAP" list "$BIN_DIR/")"
    check "bin prefix includes bin dest" '[[ "$out" == *"$BIN_DIR/tolaria"* ]]'
    check_not "bin prefix excludes custom dest" '[[ "$out" == *"mytol.appimage"* ]]'
    out="$("$REAP" list "$TEST_DIR/none/")"
    check "empty prefix reports none under path" '[[ "$out" == *"no packages under"* ]]'

    log "reintegrate recreates a removed desktop launcher and icon"
    rm -f "$APPS_DIR/reap-tolaria.desktop" "$ICONS_DIR/tolaria.svg"
    "$REAP" reintegrate -y tolaria >/dev/null
    check "launcher recreated" '[ -e "$APPS_DIR/reap-tolaria.desktop" ]'
    check "icon recreated as svg" '[ -e "$ICONS_DIR/tolaria.svg" ]'

    log "uninstall removes the binary and launcher"
    "$REAP" uninstall -y tolaria >/dev/null
    check_not "binary removed" '[ -e "$BIN_DIR/tolaria" ]'
    check_not "launcher removed" '[ -e "$APPS_DIR/reap-tolaria.desktop" ]'
    check_not "icon removed" '[ -e "$ICONS_DIR/tolaria.svg" ]'
    check_not "uninstalled package gone from state" 'grep -q "\"tolaria\":" "$STATE_FILE"'
    check "other package remains" 'grep -q "\"tol2\":" "$STATE_FILE"'

    log "info dumps the recorded configuration"
    out="$("$REAP" info tol2)"
    check "info shows match config" '[[ "$out" == *"Tolaria_*_amd64.AppImage"* ]]'
    check "info shows dest" '[[ "$out" == *"mytol.appimage"* ]]'
    check "info shows forge" '[[ "$out" == *"GitHub"* ]]'

    log "install selects the host archive and extracts its single binary"
    write_archive_release "2.0.0"
    "$REAP" install -y "$TOOL_URL" >/dev/null
    check "archive binary installed" '[ -x "$BIN_DIR/tool" ]'
    check "archive binary runs" '[ "$("$BIN_DIR/tool")" = "tool 2.0.0" ]'
    check "archive recorded in state" 'grep -q "\"tool\":" "$STATE_FILE"'

    log "update reuses auto-selection for archive packages"
    write_archive_release "2.1.0"
    "$REAP" update -y tool >/dev/null
    check "archive package updated" '[ "$("$BIN_DIR/tool")" = "tool 2.1.0" ]'
    check "archive state tag updated" 'grep -q "v2.1.0" "$STATE_FILE"'

    log "update continues past a package whose asset was renamed upstream"
    write_renamed_release "Renamed_linux_1.0.0.AppImage" "1.0.0"
    "$REAP" install -y -a 'Renamed_linux_*.AppImage' "$RENAMED_URL" >/dev/null
    write_renamed_release "Renamed-1.1.0-x86_64.AppImage" "1.1.0"
    write_archive_release "2.2.0"
    if "$REAP" update -y >"$TEST_DIR/update.out" 2>"$TEST_DIR/update.err"; then
        fail "update with a failed package should exit nonzero"
    else
        pass "update with a failed package exits nonzero"
    fi
    check "failure names the package" 'grep -q "renamed: no assets matched" "$TEST_DIR/update.err"'
    check "other packages still updated" '[ "$("$BIN_DIR/tool")" = "tool 2.2.0" ]'
    check "failed package keeps its old tag" 'grep -q "Renamed_linux_1.0.0.AppImage" "$STATE_FILE"'

    log "update aborts when the forge refuses requests (rate limit)"
    refused="$SERVE_ROOT/repos/acme/renamed/releases/latest.status"
    echo 403 > "$refused"
    write_archive_release "2.3.0"
    if "$REAP" update -y >"$TEST_DIR/update.out" 2>"$TEST_DIR/update.err"; then
        fail "update refused by the forge should exit nonzero"
    else
        pass "update refused by the forge exits nonzero"
    fi
    check "refusal suggests a token" 'grep -q "token" "$TEST_DIR/update.err"'
    check "refusal is reported once" '[ "$(grep -c "error" "$TEST_DIR/update.err")" -eq 1 ]'
    check "refusal aborts before later packages update" '[ "$("$BIN_DIR/tool")" = "tool 2.2.0" ]'
    rm -f "$refused"
    "$REAP" uninstall -y renamed >/dev/null

    log "install an appimage shipped inside a tarball, ignoring decoy assets"
    write_wrapped_release
    "$REAP" install -y "$WRAP_URL" >/dev/null
    check "wrapped binary installed" '[ -x "$BIN_DIR/wrapped" ]'
    check "wrapped launcher created" '[ -e "$APPS_DIR/reap-wrapped.desktop" ]'
    check "wrapped icon created" '[ -e "$ICONS_DIR/wrapped.svg" ]'

    if command -v zip >/dev/null && command -v unzip >/dev/null; then
        log "install extracts the chosen binary from a multi-file zip via --bin"
        write_zip_release
        "$REAP" install -y --name zt --bin ztool -d "$BIN_DIR/" "$ZIP_URL" >/dev/null
        check "zip binary installed" '[ -x "$BIN_DIR/ztool" ]'
        check "zip binary runs" '[ "$("$BIN_DIR/ztool")" = "ztool ok" ]'
    else
        log "skipping zip test (zip/unzip not available)"
    fi

    log "install directly from a download url (appimage)"
    make_appimage "$SERVE_ROOT/assets/ledger-x86_64.AppImage"
    "$REAP" install -y -d "$BIN_DIR/ledger.appimage" \
        "http://127.0.0.1:${PORT}/assets/ledger-x86_64.AppImage" >/dev/null
    check "direct binary installed" '[ -x "$BIN_DIR/ledger.appimage" ]'
    check "direct package marked direct" 'grep -q "\"direct\": true" "$STATE_FILE"'
    check "direct launcher created" '[ -e "$APPS_DIR/reap-ledger.desktop" ]'
    check "direct icon installed" '[ -e "$ICONS_DIR/ledger.svg" ]'

    log "direct package update is a no-op when unchanged"
    out="$("$REAP" update -y ledger)"
    check "direct update reports up to date" '[[ "$out" == *"up to date"* ]]'

    log "direct download records the version from a 302 redirect destination"
    make_appimage "$SERVE_ROOT/assets/ledgerish-3.2.1-x86_64.AppImage"
    "$REAP" install -y -d "$BIN_DIR/ledgerish.appimage" \
        "http://127.0.0.1:${PORT}/latest/linux" >/dev/null
    check "redirect binary installed" '[ -x "$BIN_DIR/ledgerish.appimage" ]'
    check "version parsed from redirect destination" 'grep -q "\"tag\": \"3.2.1\"" "$STATE_FILE"'
    out="$("$REAP" list "$BIN_DIR/")"
    check "list shows the parsed version" '[[ "$out" == *"3.2.1"* ]]'
    out="$("$REAP" update -y ledgerish)"
    check "redirect update reports up to date" '[[ "$out" == *"up to date"* ]]'

    log "install directly from a download url (tarball with a single binary)"
    dstage="$TEST_DIR/direct-stage"; rm -rf "$dstage"; mkdir -p "$dstage"
    printf '#!/bin/sh\necho dtool-direct\n' > "$dstage/dtool"; chmod +x "$dstage/dtool"
    tar -C "$dstage" -czf "$SERVE_ROOT/assets/dtool.tar.gz" dtool
    "$REAP" install -y --name dtool -d "$BIN_DIR/" \
        "http://127.0.0.1:${PORT}/assets/dtool.tar.gz" >/dev/null
    check "direct tarball binary installed" '[ -x "$BIN_DIR/dtool" ]'
    check "direct tarball binary runs" '[ "$("$BIN_DIR/dtool")" = "dtool-direct" ]'

    log "install refuses a mobile-only (.apks) latest release"
    write_monorepo_release
    if "$REAP" install -y -d "$BIN_DIR/monomix.appimage" \
        "https://github.com/acme/monomix" >/dev/null 2>&1; then
        fail "should not install an .apks on linux"
    else
        pass "refuses apks-only latest release"
    fi

    log "install --tag selects the latest matching release stream"
    "$REAP" install -y --tag '@acme/desktop@*' -d "$BIN_DIR/monomix.appimage" \
        "https://github.com/acme/monomix" >/dev/null
    check "tagged release installed" '[ -x "$BIN_DIR/monomix.appimage" ]'
    check "tag filter recorded in state" 'grep -q "@acme/desktop@\*" "$STATE_FILE"'

    log "install --tag accepts a /regex/ (inner slashes stay literal)"
    "$REAP" install -y --name monomixrx --tag '/@acme/desktop@/' \
        -d "$BIN_DIR/monomixrx.appimage" "https://github.com/acme/monomix" >/dev/null
    check "regex-tagged release installed" '[ -x "$BIN_DIR/monomixrx.appimage" ]'
    check "regex tag filter recorded in state" 'grep -qF "/@acme/desktop@/" "$STATE_FILE"'

    log "install -a /regex/ picks the stable appimage over the -experimental one"
    write_experimental_release
    if "$REAP" install -y -a 'Quiet-*.AppImage' -d "$BIN_DIR/quiet-glob.appimage" \
        "$QUIET_URL" >/dev/null 2>&1; then
        fail "a glob matching both appimages must stay ambiguous"
    else
        pass "glob matching both appimages stays ambiguous"
    fi
    "$REAP" install -y -a '/Quiet-.*[0-9]\.AppImage$/' -d "$BIN_DIR/quiet.appimage" \
        "$QUIET_URL" >/dev/null
    check "regex asset selection installed the stable build" '[ -x "$BIN_DIR/quiet.appimage" ]'
    check "regex selected the non-experimental asset" 'grep -q "\"asset\": \"Quiet-7.4.1-alpha.1.AppImage\"" "$STATE_FILE"'
    check_not "experimental build was not selected" 'grep -q "experimental" "$STATE_FILE"'

    log "a png-only appimage installs its icon by absolute path"
    make_png_appimage "$SERVE_ROOT/assets/bigicon-x86_64.AppImage"
    "$REAP" install -y -d "$BIN_DIR/bigicon.appimage" \
        "http://127.0.0.1:${PORT}/assets/bigicon-x86_64.AppImage" >/dev/null
    check "png icon installed" '[ -e "$ICONS_DIR/bigicon.png" ]'
    check "launcher Icon is the absolute icon path" 'grep -q "^Icon=$ICONS_DIR/bigicon.png$" "$APPS_DIR/reap-bigicon.desktop"'

    log "install.sh bootstraps reap and self-registers it for updates"
    write_reap_release
    ish_bin="$TEST_DIR/installsh"
    REAP_BASE_URL="http://127.0.0.1:${PORT}" REAP_REPO="khimaros/reap" \
        REAP_BIN_DIR="$ish_bin" bash "$INSTALL_SH" >/dev/null 2>&1
    check "install.sh installed the reap binary" '[ -x "$ish_bin/reap" ]'
    check "install.sh added bin dir to PATH in bashrc" 'grep -qF "export PATH=\"$ish_bin:\$PATH\"" "$HOME/.bashrc"'
    check "installed reap runs" '"$ish_bin/reap" --version >/dev/null 2>&1'
    check "reap registered itself in state" 'grep -q "\"reap\":" "$STATE_FILE"'
    check "state records the reap repo url" 'grep -q "github.com/khimaros/reap" "$STATE_FILE"'
    check "state records the install dest" 'grep -q "installsh/reap" "$STATE_FILE"'
    out="$("$ish_bin/reap" update -y reap)"
    check "reap update keeps reap up to date" '[[ "$out" == *"up to date"* ]]'

    log "static html web listing discovers versions and installs a multi-resource bundle"
    host_arch="$(uname -m)"
    case "$host_arch" in
        x86_64|amd64) web_arch=x64; other_arch=arm ;;
        aarch64|arm64) web_arch=arm64; other_arch=x64 ;;
        *) web_arch="$host_arch"; other_arch=arm64 ;;
    esac
    make_web_bundle() {
        local ver="$1" out_tar="$2"
        local stage="$TEST_DIR/web-bundle-stage"
        rm -rf "$stage"; mkdir -p "$stage/webapp-${ver}/resources"
        cat > "$stage/webapp-${ver}/webapp" <<'SH'
#!/usr/bin/env bash
dir="$(dirname "$(readlink -f "$0")")"
cat "$dir/resources/version.dat"
SH
        chmod +x "$stage/webapp-${ver}/webapp"
        printf 'lib-bytes' > "$stage/webapp-${ver}/libcore.so"
        chmod +x "$stage/webapp-${ver}/libcore.so"
        printf 'webapp %s\n' "$ver" > "$stage/webapp-${ver}/resources/version.dat"
        mkdir -p "$(dirname "$out_tar")"
        tar -C "$stage" -czf "$out_tar" "webapp-${ver}"
    }
    make_web_bundle "1.9.0" "$SERVE_ROOT/web/dl/webapp-1.9.0-linux-${web_arch}.tar.gz"
    make_web_bundle "1.10.0" "$SERVE_ROOT/web/dl/webapp-1.10.0-linux-${web_arch}.tar.gz"
    cp "$SERVE_ROOT/web/dl/webapp-1.10.0-linux-${web_arch}.tar.gz" \
       "$SERVE_ROOT/web/dl/webapp-1.10.0-linux-${other_arch}.tar.gz"
    printf 'dmg' > "$SERVE_ROOT/web/dl/webapp-1.10.0-darwin-arm64.dmg"
    cat > "$SERVE_ROOT/web/releases.html" <<HTML
<!doctype html><html><body>
<a href="/web/dl/webapp-1.9.0-linux-${web_arch}.tar.gz">1.9.0</a>
<a href="/web/dl/webapp-1.10.0-linux-${web_arch}.tar.gz">1.10.0 linux</a>
<a href="/web/dl/webapp-1.10.0-linux-${other_arch}.tar.gz">1.10.0 other</a>
<a href="/web/dl/webapp-1.10.0-darwin-arm64.dmg">1.10.0 mac</a>
</body></html>
HTML
    WEB_URL="http://127.0.0.1:${PORT}/web/releases.html"
    out="$("$REAP" query "$WEB_URL")"
    check "web query lists versions" '[[ "$out" == *"1.9.0"* && "$out" == *"1.10.0"* ]]'
    check "web query marks highest numeric version latest" '[[ "$out" == *"* 1.10.0"* ]]'
    "$REAP" install -y "$WEB_URL" >/dev/null
    check "web bundle symlink created" '[ -L "$BIN_DIR/webapp" ]'
    check "web bundle directory installed" '[ -d "$BUNDLES_DIR/webapp" ]'
    check "web bundle binary reads sibling resource" '[ "$("$BIN_DIR/webapp")" = "webapp 1.10.0" ]'
    out="$("$REAP" info webapp)"
    check "web info shows Web forge" '[[ "$out" == *"Web"* ]]'
    check "web info shows bundle path" '[[ "$out" == *"$BUNDLES_DIR/webapp"* ]]'
    out="$("$REAP" update -y webapp)"
    check "web update is a no-op when up to date" '[[ "$out" == *"up to date"* ]]'
    make_web_bundle "1.11.0" "$SERVE_ROOT/web/dl/webapp-1.11.0-linux-${web_arch}.tar.gz"
    cat >> "$SERVE_ROOT/web/releases.html" <<HTML
<a href="/web/dl/webapp-1.11.0-linux-${web_arch}.tar.gz">1.11.0 linux</a>
HTML
    "$REAP" update -y webapp >/dev/null
    check "web update installs newer bundle" '[ "$("$BIN_DIR/webapp")" = "webapp 1.11.0" ]'
    "$REAP" uninstall -y webapp >/dev/null
    check_not "web uninstall removes symlink" '[ -L "$BIN_DIR/webapp" ]'
    check_not "web uninstall removes bundle dir" '[ -d "$BUNDLES_DIR/webapp" ]'

    log "js-rendered web release page (antigravity-style) via headless browser fallback"
    mkdir -p "$SERVE_ROOT/spa" "$SERVE_ROOT/cdn/2.37.0-6712985268387840/linux-${web_arch}"
    printf '<svg>agy-icon</svg>' > "$SERVE_ROOT/spa/favicon.svg"
    cat > "$SERVE_ROOT/spa/releases.html" <<'HTML'
<!doctype html><html><head>
<link rel="icon" type="image/svg+xml" href="/spa/favicon.svg" sizes="any">
</head><body><div id="versions-target"></div></body></html>
HTML
    stage="$TEST_DIR/agy-stage"; rm -rf "$stage"
    mkdir -p "$stage/Antigravity-${web_arch}/resources/bin"
    cat > "$stage/Antigravity-${web_arch}/antigravity" <<'SH'
#!/usr/bin/env bash
dir="$(dirname "$(readlink -f "$0")")"
cat "$dir/resources/app.asar"
SH
    printf '#!/bin/sh\necho sandbox\n' > "$stage/Antigravity-${web_arch}/chrome-sandbox"
    printf '#!/bin/sh\necho ls\n' > "$stage/Antigravity-${web_arch}/resources/bin/language_server"
    chmod +x "$stage/Antigravity-${web_arch}/antigravity" \
             "$stage/Antigravity-${web_arch}/chrome-sandbox" \
             "$stage/Antigravity-${web_arch}/resources/bin/language_server"
    printf 'ffmpeg-so' > "$stage/Antigravity-${web_arch}/libffmpeg.so"
    chmod +x "$stage/Antigravity-${web_arch}/libffmpeg.so"
    printf 'antigravity 2.37.0\n' > "$stage/Antigravity-${web_arch}/resources/app.asar"
    tar -C "$stage" -czf \
        "$SERVE_ROOT/cdn/2.37.0-6712985268387840/linux-${web_arch}/Antigravity.tar.gz" \
        "Antigravity-${web_arch}"
    FAKE_BROWSER="$TEST_DIR/fake-browser.sh"
    cat > "$FAKE_BROWSER" <<SH
#!/usr/bin/env bash
cat <<HTML
<!doctype html><html><head>
<link rel="icon" type="image/svg+xml" href="/spa/favicon.svg" sizes="any">
</head><body>
<a href="http://127.0.0.1:${PORT}/cdn/2.37.0-6712985268387840/darwin-arm/Antigravity.dmg">macOS</a>
<a href="http://127.0.0.1:${PORT}/cdn/2.37.0-6712985268387840/windows-x64/Antigravity-x64.exe">Win</a>
<a href="http://127.0.0.1:${PORT}/cdn/2.37.0-6712985268387840/linux-${web_arch}/Antigravity.tar.gz">Linux</a>
<a href="http://127.0.0.1:${PORT}/cdn/2.37.0-6712985268387840/linux-${other_arch}/Antigravity.tar.gz">Linux other</a>
</body></html>
HTML
SH
    chmod +x "$FAKE_BROWSER"
    SPA_URL="http://127.0.0.1:${PORT}/spa/releases.html"
    out="$(REAP_BROWSER="$FAKE_BROWSER" "$REAP" query "$SPA_URL")"
    check "spa query shows single release assets" '[[ "$out" == *"2.37.0"* ]]'
    check "spa query auto-selects host platform asset" \
        '[[ "$out" == *"* linux-${web_arch}/Antigravity.tar.gz"* ]]'
    check_not "spa query omits unknown 0 B size" '[[ "$out" == *"0 B"* ]]'
    plan="$(REAP_BROWSER="$FAKE_BROWSER" "$REAP" -n install "$SPA_URL")"
    check_not "spa dry-run plan does not show 0 B" '[[ "$plan" == *"(0 B)"* ]]'
    check "spa dry-run plan probes real asset size" '[[ "$plan" == *" B)"* || "$plan" == *" KiB)"* ]]'
    REAP_BROWSER="$FAKE_BROWSER" "$REAP" install -y "$SPA_URL" >/dev/null
    check "spa bundle symlink installed" '[ -L "$BIN_DIR/antigravity" ]'
    check "spa bundle runs with resources" '[ "$("$BIN_DIR/antigravity")" = "antigravity 2.37.0" ]'
    check "spa version recorded in state" 'grep -q "\"tag\": \"2.37.0\"" "$STATE_FILE"'
    check "gui bundle auto-creates desktop launcher" '[ -e "$APPS_DIR/reap-antigravity.desktop" ]'
    check "gui bundle fetches web page svg icon" '[ -e "$ICONS_DIR/antigravity.svg" ]'
    check "gui bundle launcher references icon" 'grep -q "^Icon=$ICONS_DIR/antigravity.svg$" "$APPS_DIR/reap-antigravity.desktop"'
    check "gui bundle launcher Exec points at dest" 'grep -q "Exec=$BIN_DIR/antigravity" "$APPS_DIR/reap-antigravity.desktop"'
    REAP_BROWSER="$FAKE_BROWSER" "$REAP" install -y --no-desktop --name agy -d "$BIN_DIR/agy" "$SPA_URL" >/dev/null
    check "renamed spa bundle finds binary via fallback name" '[ "$("$BIN_DIR/agy")" = "antigravity 2.37.0" ]'
    check_not "--no-desktop suppresses gui bundle launcher" '[ -e "$APPS_DIR/reap-agy.desktop" ]'

    log "electron bundle update ignores chrome-sandbox and crashpad helpers when main binary is renamed"
    mkdir -p "$SERVE_ROOT/cdn/2.42.0-7000000000000000/linux-${web_arch}"
    stage="$TEST_DIR/agy-stage-242"; rm -rf "$stage"
    mkdir -p "$stage/Antigravity-${web_arch}/resources/bin"
    cat > "$stage/Antigravity-${web_arch}/antigravity-app" <<'SH'
#!/usr/bin/env bash
dir="$(dirname "$(readlink -f "$0")")"
cat "$dir/resources/app.asar"
SH
    printf '#!/bin/sh\necho sandbox\n' > "$stage/Antigravity-${web_arch}/chrome-sandbox"
    printf '#!/bin/sh\necho crashpad\n' > "$stage/Antigravity-${web_arch}/chrome_crashpad_handler"
    printf '#!/bin/sh\necho ls\n' > "$stage/Antigravity-${web_arch}/resources/bin/language_server"
    chmod +x "$stage/Antigravity-${web_arch}/antigravity-app" \
             "$stage/Antigravity-${web_arch}/chrome-sandbox" \
             "$stage/Antigravity-${web_arch}/chrome_crashpad_handler" \
             "$stage/Antigravity-${web_arch}/resources/bin/language_server"
    printf 'ffmpeg-so' > "$stage/Antigravity-${web_arch}/libffmpeg.so"
    chmod +x "$stage/Antigravity-${web_arch}/libffmpeg.so"
    printf 'antigravity 2.42.0\n' > "$stage/Antigravity-${web_arch}/resources/app.asar"
    tar -C "$stage" -czf \
        "$SERVE_ROOT/cdn/2.42.0-7000000000000000/linux-${web_arch}/Antigravity.tar.gz" \
        "Antigravity-${web_arch}"
    cat > "$FAKE_BROWSER" <<SH
#!/usr/bin/env bash
cat <<HTML
<!doctype html><html><head>
<link rel="icon" type="image/svg+xml" href="/spa/favicon.svg" sizes="any">
</head><body>
<a href="http://127.0.0.1:${PORT}/cdn/2.42.0-7000000000000000/linux-${web_arch}/Antigravity.tar.gz">Linux</a>
<a href="http://127.0.0.1:${PORT}/cdn/2.42.0-7000000000000000/linux-${other_arch}/Antigravity.tar.gz">Linux other</a>
</body></html>
HTML
SH
    chmod +x "$FAKE_BROWSER"
    check "electron bundle updates when main binary is renamed" \
        'REAP_BROWSER="$FAKE_BROWSER" "$REAP" update -y antigravity >/dev/null 2>&1'
    check "renamed electron binary runs new version" \
        '[ "$("$BIN_DIR/antigravity")" = "antigravity 2.42.0" ]'

    "$REAP" uninstall -y antigravity agy >/dev/null
    check_not "spa bundle dir removed on uninstall" '[ -d "$BUNDLES_DIR/antigravity" ]'
    check_not "gui bundle launcher removed on uninstall" '[ -e "$APPS_DIR/reap-antigravity.desktop" ]'
    check_not "gui bundle icon removed on uninstall" '[ -e "$ICONS_DIR/antigravity.svg" ]'

    log "bundle prefers bin/<name> wrapper and integrates desktop launchers"
    stage="$TEST_DIR/ide-stage"; rm -rf "$stage"
    mkdir -p "$stage/MyIDE/bin" "$stage/MyIDE/resources"
    printf '#!/bin/sh\necho raw-binary\n' > "$stage/MyIDE/myide"
    printf '#!/bin/sh\necho bin-wrapper\n' > "$stage/MyIDE/bin/myide"
    chmod +x "$stage/MyIDE/myide" "$stage/MyIDE/bin/myide"
    printf 'so' > "$stage/MyIDE/libEGL.so"
    printf 'pak' > "$stage/MyIDE/resources/data.pak"
    tar -C "$stage" -czf "$SERVE_ROOT/assets/myide-1.0.0.tar.gz" MyIDE
    "$REAP" install -y --name myide --desktop \
        "http://127.0.0.1:${PORT}/assets/myide-1.0.0.tar.gz" >/dev/null
    check "ide bundle prefers bin/ wrapper" '[ "$("$BIN_DIR/myide")" = "bin-wrapper" ]'
    check "ide bundle --desktop creates launcher" '[ -e "$APPS_DIR/reap-myide.desktop" ]'
    check "ide launcher Exec points at dest" 'grep -q "Exec=$BIN_DIR/myide" "$APPS_DIR/reap-myide.desktop"'
    rm -f "$APPS_DIR/reap-myide.desktop"
    "$REAP" reintegrate -y myide >/dev/null
    check "reintegrate rebuilds bundle launcher" '[ -e "$APPS_DIR/reap-myide.desktop" ]'
    "$REAP" uninstall -y myide >/dev/null
    check_not "ide bundle removed on uninstall" '[ -d "$BUNDLES_DIR/myide" ]'
    check_not "ide launcher removed on uninstall" '[ -e "$APPS_DIR/reap-myide.desktop" ]'

    log "bundle with embedded .desktop and icon auto-integrates"
    stage="$TEST_DIR/desk-stage"; rm -rf "$stage"
    mkdir -p "$stage/deskapp"
    printf '#!/bin/sh\necho deskapp-ok\n' > "$stage/deskapp/deskapp"
    chmod +x "$stage/deskapp/deskapp"
    printf 'so' > "$stage/deskapp/libapp.so"
    cat > "$stage/deskapp/deskapp.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=DeskApp
Exec=deskapp %U
Icon=deskapp
DESKTOP
    printf '<svg>desk</svg>' > "$stage/deskapp/deskapp.svg"
    tar -C "$stage" -czf "$SERVE_ROOT/assets/deskapp-1.0.0.tar.gz" deskapp
    "$REAP" install -y --name deskapp \
        "http://127.0.0.1:${PORT}/assets/deskapp-1.0.0.tar.gz" >/dev/null
    check "embedded desktop launcher auto-installed" '[ -e "$APPS_DIR/reap-deskapp.desktop" ]'
    check "embedded icon auto-installed" '[ -e "$ICONS_DIR/deskapp.svg" ]'
    check "embedded launcher Exec rewritten" 'grep -q "Exec=$BIN_DIR/deskapp %U" "$APPS_DIR/reap-deskapp.desktop"'
    check "embedded launcher Icon rewritten" 'grep -q "^Icon=$ICONS_DIR/deskapp.svg$" "$APPS_DIR/reap-deskapp.desktop"'
    "$REAP" uninstall -y deskapp >/dev/null
    check_not "embedded bundle removed" '[ -d "$BUNDLES_DIR/deskapp" ]'
    check_not "embedded launcher removed" '[ -e "$APPS_DIR/reap-deskapp.desktop" ]'
    check_not "embedded icon removed" '[ -e "$ICONS_DIR/deskapp.svg" ]'

    log "updating currently-executing elf binaries avoids ETXTBSY"
    sleep_bin="$(command -v sleep)"
    write_busy_releases() {
        local ver="$1"
        local b_rel="$SERVE_ROOT/repos/acme/busybin/releases/latest"
        local a_rel="$SERVE_ROOT/repos/acme/busyarc/releases/latest"
        mkdir -p "$(dirname "$b_rel")" "$(dirname "$a_rel")" "$SERVE_ROOT/assets"
        cp "$sleep_bin" "$SERVE_ROOT/assets/busybin-${ver}"
        local bstage="$TEST_DIR/busyarc-stage"
        rm -rf "$bstage"; mkdir -p "$bstage"
        cp "$sleep_bin" "$bstage/busyarc"
        tar -C "$bstage" -czf "$SERVE_ROOT/assets/busyarc-${ver}.tar.gz" busyarc
        cat > "$b_rel" <<JSON
{ "tag_name": "v${ver}", "assets": [
  {"name": "busybin-${ver}", "browser_download_url": "http://127.0.0.1:${PORT}/assets/busybin-${ver}", "size": 1}
]}
JSON
        cat > "$a_rel" <<JSON
{ "tag_name": "v${ver}", "assets": [
  {"name": "busyarc-${ver}.tar.gz", "browser_download_url": "http://127.0.0.1:${PORT}/assets/busyarc-${ver}.tar.gz", "size": 1}
]}
JSON
    }
    write_busy_releases "1.0.0"
    "$REAP" install -y "https://github.com/acme/busybin" >/dev/null
    "$REAP" install -y "https://github.com/acme/busyarc" >/dev/null
    "$BIN_DIR/busybin" 30 &
    busy_pid1=$!
    "$BIN_DIR/busyarc" 30 &
    busy_pid2=$!
    sleep 0.1
    write_busy_releases "2.0.0"
    check "update bare elf binary while executing succeeds" \
        '"$REAP" update -y busybin >/dev/null 2>&1'
    check "update archive elf binary while executing succeeds" \
        '"$REAP" update -y busyarc >/dev/null 2>&1'
    kill "$busy_pid1" "$busy_pid2" 2>/dev/null || true
    wait "$busy_pid1" "$busy_pid2" 2>/dev/null || true
    check "busybin updated to v2.0.0" 'grep -q "busybin-2.0.0" "$STATE_FILE"'
    check "busyarc updated to v2.0.0" 'grep -q "busyarc-2.0.0.tar.gz" "$STATE_FILE"'
    "$REAP" uninstall -y busybin busyarc >/dev/null

    log "disable/enable skips packages during update without uninstalling them"
    write_archive_release "3.0.0"
    check "dry-run disable changes nothing" \
        '"$REAP" -n disable tool >/dev/null 2>&1 && ! grep -q "\"disabled\": true" "$STATE_FILE"'
    check "disable marks package disabled" \
        '"$REAP" disable -y tool >/dev/null 2>&1 && grep -q "\"disabled\": true" "$STATE_FILE"'
    out="$("$REAP" list)"
    check "list still shows disabled package" '[[ "$out" == *"tool"* ]]'
    check "list marks package disabled" '[[ "$out" == *"[disabled]"* ]]'
    out="$("$REAP" info tool)"
    check "info shows disabled true" '[[ "$out" == *"disabled"* && "$out" == *"true"* ]]'
    # break upstream for tool to prove disabled packages are skipped without contacting the forge.
    echo 500 > "$SERVE_ROOT/repos/acme/tool/releases/latest.status"
    out="$("$REAP" update -y tool 2>&1 || true)"
    check "update skips disabled package with status line" '[[ "$out" == *"tool: skipped (disabled)"* ]]'
    check "update of disabled package exits zero" '"$REAP" update -y tool >/dev/null 2>&1'
    check "disabled package kept old version" '[ "$("$BIN_DIR/tool")" = "tool 2.2.0" ]'
    rm -f "$SERVE_ROOT/repos/acme/tool/releases/latest.status"
    check "enable re-enables package" \
        '"$REAP" enable -y tool >/dev/null 2>&1 && ! grep -q "\"disabled\": true" "$STATE_FILE"'
    out="$("$REAP" list)"
    check_not "list clears disabled marker after enable" '[[ "$out" == *"[disabled]"* ]]'
    "$REAP" update -y tool >/dev/null
    check "re-enabled package updates normally" '[ "$("$BIN_DIR/tool")" = "tool 3.0.0" ]'
    check "hold/unhold aliases work" \
        '"$REAP" hold -y tool >/dev/null 2>&1 && grep -q "\"disabled\": true" "$STATE_FILE" && "$REAP" unhold -y tool >/dev/null 2>&1 && ! grep -q "\"disabled\": true" "$STATE_FILE"'

    log "bearer token survives same-host redirects for transferred repositories"
    moved_api="$SERVE_ROOT/repos/neworg/moved/releases/latest"
    mkdir -p "$(dirname "$moved_api")" "$SERVE_ROOT/assets"
    printf '#!/bin/sh\necho moved-1.0.0\n' > "$SERVE_ROOT/assets/moved-1.0.0"
    cat > "$moved_api" <<JSON
{ "tag_name": "v1.0.0", "assets": [
  {"name": "moved-1.0.0", "browser_download_url": "http://127.0.0.1:${PORT}/assets/moved-1.0.0", "size": 1}
]}
JSON
    printf 'Bearer secret-pat-token\n' > "${moved_api}.auth"
    check "install across same-host repo redirect keeps auth header" \
        'GITHUB_TOKEN=secret-pat-token "$REAP" install -y "https://github.com/oldorg/moved" >/dev/null 2>&1'
    check "transferred repo binary installed" '[ -x "$BIN_DIR/moved" ]'
    check "update across same-host repo redirect keeps auth header" \
        'GITHUB_TOKEN=secret-pat-token "$REAP" update -y moved >/dev/null 2>&1'
    "$REAP" uninstall -y moved >/dev/null 2>&1 || true

    echo
    log "results: $PASS passed, $FAIL failed"
    [ "$FAIL" -eq 0 ]
}

main "$@"
