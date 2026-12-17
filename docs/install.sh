#!/bin/sh
# Install or update Cove:
#
#   curl -fsSL https://m-akcan.github.io/cove/install.sh | sh
#
# It downloads the newest Cove release from GitHub, checks its SHA-256, and
# puts Cove.app in /Applications (or ~/Applications) and the `cove` command on
# your PATH. If the `docker` command, or its compose and buildx plugins, are
# missing, it gets them: with Homebrew if you have it, otherwise Docker's own
# builds. If no other Docker engine is around, it makes `cove` your docker
# context. Then it opens Cove.
#
# Settings, as environment variables:
#   COVE_VERSION=0.2.0   a release other than the newest
#   COVE_APPDIR=dir      where Cove.app goes
#   COVE_BINDIR=dir      where the commands go
#   COVE_NO_OPEN=1       don't open Cove at the end
#
# Files downloaded with curl don't get macOS's quarantine flag, so the
# unsigned app opens without a Gatekeeper prompt.
set -eu

REPO=m-akcan/cove

say() { printf '%s\n' "$*"; }
die() { printf 'cove install: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || die "Cove runs on macOS only"
[ "$(uname -m)" = arm64 ] || die "Cove needs an Apple silicon Mac"
major=$(sw_vers -productVersion | cut -d. -f1)
[ "$major" -ge 15 ] || die "Cove needs macOS 15 or later (this Mac has $(sw_vers -productVersion))"

TMP=$(mktemp -d)
cleanup() {
    hdiutil detach -quiet "$TMP/mnt" 2>/dev/null || true
    rm -rf "$TMP"
}
trap cleanup EXIT INT TERM

sha256() { shasum -a 256 "$1" | awk '{print $1}'; }

# --- which release ---------------------------------------------------------
if [ -n "${COVE_VERSION:-}" ]; then
    TAG="v${COVE_VERSION#v}"
else
    # the newest published release, prereleases included (unsigned builds
    # ship as prereleases); drafts aren't listed
    TAG=$(curl -fsSL "https://api.github.com/repos/$REPO/releases?per_page=10" |
        sed -n 's/^ *"tag_name": *"\([^"]*\)".*/\1/p' | head -1)
    [ -n "$TAG" ] || die "couldn't find a Cove release on github.com/$REPO"
fi
V=${TAG#v}
URL="https://github.com/$REPO/releases/download/$TAG/Cove-$V.dmg"

# --- download and check ----------------------------------------------------
say "Downloading Cove $V"
curl -fL --progress-bar -o "$TMP/Cove.dmg" "$URL" || die "download failed: $URL"
want=$(curl -fsSL "$URL.sha256" | awk '{print $1}') || die "no checksum at $URL.sha256"
got=$(sha256 "$TMP/Cove.dmg")
[ "$want" = "$got" ] || die "checksum mismatch: expected $want, got $got"

mkdir "$TMP/mnt"
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$TMP/mnt" "$TMP/Cove.dmg" || die "couldn't open the DMG"
[ -d "$TMP/mnt/Cove.app" ] || die "Cove.app isn't in the DMG"

# --- the app ---------------------------------------------------------------
if [ -n "${COVE_APPDIR:-}" ]; then
    APPDIR=$COVE_APPDIR
elif [ -w /Applications ]; then
    APPDIR=/Applications
else
    APPDIR=$HOME/Applications
fi
mkdir -p "$APPDIR"
APP="$APPDIR/Cove.app"

if [ -d "$APP" ]; then
    # an update: quit the app and stop the engine first; containers with a
    # restart policy start again with the new engine
    osascript -e 'tell application id "dev.cove.app" to quit' >/dev/null 2>&1 || true
    if "$APP/Contents/Helpers/cove" status 2>/dev/null | grep -q '^state: *running'; then
        say "Stopping the running engine for the update"
        "$APP/Contents/Helpers/cove" stop >/dev/null 2>&1 || true
    fi
    rm -rf "$APP"
fi
ditto "$TMP/mnt/Cove.app" "$APP"
xattr -dr com.apple.quarantine "$APP" 2>/dev/null || true
say "Installed $APP"

# --- commands --------------------------------------------------------------
if [ -n "${COVE_BINDIR:-}" ]; then
    BINDIR=$COVE_BINDIR
elif [ -d /opt/homebrew/bin ] && [ -w /opt/homebrew/bin ]; then
    BINDIR=/opt/homebrew/bin
elif [ -d /usr/local/bin ] && [ -w /usr/local/bin ]; then
    BINDIR=/usr/local/bin
else
    BINDIR=$HOME/.local/bin
fi
mkdir -p "$BINDIR"
case ":$PATH:" in
    *":$BINDIR:"*) ;;
    *) PATH="$BINDIR:$PATH"; export PATH; NOT_ON_PATH=1 ;;
esac

if [ -e "$BINDIR/cove" ] && [ ! -L "$BINDIR/cove" ]; then
    say "Not linking $BINDIR/cove: a file is already there"
else
    ln -sf "$APP/Contents/Helpers/cove" "$BINDIR/cove"
fi

PLUGINS=${DOCKER_CONFIG:-$HOME/.docker}/cli-plugins

if ! command -v docker >/dev/null 2>&1; then
    if command -v brew >/dev/null 2>&1; then
        say "Installing the docker command with Homebrew"
        brew install docker
    else
        say "Installing the docker command"
        dv=$(curl -fsSL https://download.docker.com/mac/static/stable/aarch64/ |
            grep -o 'docker-[0-9][0-9.]*\.tgz' | sort -uV | tail -1)
        [ -n "$dv" ] || die "couldn't find the docker command on download.docker.com"
        curl -fsSL -o "$TMP/docker.tgz" "https://download.docker.com/mac/static/stable/aarch64/$dv"
        tar -xzf "$TMP/docker.tgz" -C "$TMP" docker/docker
        install -m 755 "$TMP/docker/docker" "$BINDIR/docker"
    fi
fi

# A docker CLI plugin from the newest GitHub release of <repo>: the file whose
# name ends in <suffix>, checked against the SHA-256 GitHub lists for it.
plugin() { # plugin <name> <repo> <suffix>
    curl -fsSL -o "$TMP/release.json" "https://api.github.com/repos/$2/releases/latest" ||
        die "couldn't read github.com/$2's releases"
    found=$(awk -v suf="$3" '
        function ends(s) { return length(s) >= length(suf) && substr(s, length(s) - length(suf) + 1) == suf }
        /"name": "/ { cur = $0; sub(/.*"name": "/, "", cur); sub(/".*/, "", cur); dig = "" }
        /"digest": "sha256:/ { if (ends(cur)) { dig = $0; sub(/.*sha256:/, "", dig); sub(/".*/, "", dig) } }
        /"browser_download_url": "/ { if (ends(cur) && dig != "") { u = $0; sub(/.*": "/, "", u); sub(/".*/, "", u); print dig, u; exit } }' "$TMP/release.json")
    [ -n "$found" ] || die "couldn't find $3 in github.com/$2's newest release"
    want=${found%% *}
    url=${found#* }
    curl -fsSL -o "$TMP/$1" "$url" || die "download failed: $url"
    [ "$want" = "$(sha256 "$TMP/$1")" ] || die "checksum mismatch for $url"
    mkdir -p "$PLUGINS"
    install -m 755 "$TMP/$1" "$PLUGINS/$1"
}
if ! docker compose version >/dev/null 2>&1; then
    say "Installing docker compose"
    plugin docker-compose docker/compose docker-compose-darwin-aarch64
fi
if ! docker buildx version >/dev/null 2>&1; then
    say "Installing docker buildx"
    plugin docker-buildx docker/buildx .darwin-arm64
fi

# --- docker context --------------------------------------------------------
docker context inspect cove >/dev/null 2>&1 ||
    docker context create cove --description Cove \
        --docker "host=unix://$HOME/.cove/run/docker.sock" >/dev/null 2>&1
current=$(docker context show 2>/dev/null || echo default)
if [ "$current" = cove ]; then
    :
elif [ "$current" = default ] && [ -z "${DOCKER_HOST:-}" ] && [ ! -e /var/run/docker.sock ]; then
    docker context use cove >/dev/null 2>&1
    say "docker now uses Cove (docker context use cove)"
else
    say "Another Docker engine is set up (context: $current). To use Cove:"
    say "  docker context use cove"
fi

# --- done ------------------------------------------------------------------
if [ -z "${COVE_NO_OPEN:-}" ]; then
    open "$APP"
    say "Cove is starting. Then try:  docker run --rm hello-world"
fi
if [ -n "${NOT_ON_PATH:-}" ]; then
    say ""
    say "Add $BINDIR to your PATH for the cove and docker commands, e.g. in ~/.zshrc:"
    say "  export PATH=\"$BINDIR:\$PATH\""
fi
