#!/usr/bin/env bash
#
# bootstrap installer for reap:
#
#   curl -fsSL https://raw.githubusercontent.com/khimaros/reap/master/install.sh | bash
#
# it downloads a release binary, then hands off to `reap install` so reap records
# itself in its own state and a later `reap update` keeps it current. override the
# defaults below via the REAP_* environment variables (the REAP_BASE_URL/REAP_REPO/
# REAP_VERSION seams also let the e2e suite run this offline against a local server).
set -euo pipefail

REPO="${REAP_REPO:-khimaros/reap}"
BASE_URL="${REAP_BASE_URL:-https://github.com}"
BIN_DIR="${REAP_BIN_DIR:-$HOME/.local/bin}"
VERSION="${REAP_VERSION:-}"

die() { echo "reap install: $*" >&2; exit 1; }

need() {
    local cmd
    for cmd in "$@"; do
        command -v "$cmd" >/dev/null 2>&1 || die "required command not found: $cmd"
    done
}

# resolve the latest release tag from the /releases/latest redirect, whose
# Location is .../releases/tag/<tag>; this avoids the api and any json parser.
latest_version() {
    local loc
    loc="$(curl -fsS -o /dev/null -w '%{redirect_url}' "$BASE_URL/$REPO/releases/latest")" || return 1
    case "$loc" in
        */tag/*) printf '%s\n' "${loc##*/tag/}" ;;
        *) return 1 ;;
    esac
}

need curl

[ "$(uname -s)" = "Linux" ] || die "unsupported os '$(uname -s)'; reap ships linux binaries only"
case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "unsupported architecture '$(uname -m)'" ;;
esac
target="$arch-unknown-linux-musl"

if [ -z "$VERSION" ]; then
    VERSION="$(latest_version)" || die "could not determine the latest version; set REAP_VERSION"
fi

asset="reap-$VERSION-$target"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
boot="$tmp/reap"

echo "downloading $asset ..."
curl -fSL "$BASE_URL/$REPO/releases/download/$VERSION/$asset" -o "$boot" \
    || die "download failed for $asset $VERSION"
chmod +x "$boot"

mkdir -p "$BIN_DIR"
dest="$BIN_DIR/reap"

# hand off to reap so it installs from the forge and records itself in state;
# pass --tag only when a version was pinned. if the hand-off fails (e.g. no
# network or api access), fall back to the downloaded binary, just without the
# auto-update registration.
ok=1
if [ -n "${REAP_VERSION:-}" ]; then
    "$boot" install -y -d "$dest" --tag "$VERSION" "https://github.com/$REPO" || ok=0
else
    "$boot" install -y -d "$dest" "https://github.com/$REPO" || ok=0
fi
if [ "$ok" -ne 1 ]; then
    echo "reap install: forge registration failed; installing the downloaded binary (no auto-update)" >&2
    install -m 0755 "$boot" "$dest"
fi

echo
echo "installed reap to $dest"
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) echo "note: $BIN_DIR is not on PATH; add it to run 'reap'." >&2 ;;
esac
"$dest" --version || true
