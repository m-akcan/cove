#!/bin/sh
# Assemble Cove.app: the SwiftUI app, the engine (signed with the hypervisor
# entitlement) and the guest kernel + rootfs. No Xcode needed.
#
# COVE_SIGN_IDENTITY: codesign identity, "-" (default) signs for this Mac
# only; a "Developer ID Application: …" identity makes a build others can
# run once notarized (see scripts/release.sh).
set -eu
cd "$(dirname "$0")"
ROOT=$(cd .. && pwd)
OUT=${OUT:-$ROOT/dist}
APP=$OUT/Cove.app
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
[ -n "$VERSION" ] || { echo "no version in Cargo.toml"; exit 1; }
IDENTITY=${COVE_SIGN_IDENTITY:--}
# hardened runtime always, so local builds behave like released ones;
# a secure timestamp only with a real identity (notarization requires it)
SIGN="--force --options runtime"
[ "$IDENTITY" = "-" ] || SIGN="$SIGN --timestamp"

for f in "$ROOT/target/release/cove" "$ROOT/guest/out/Image" "$ROOT/guest/out/rootfs.erofs"; do
    [ -f "$f" ] || { echo "missing $f (run make, make guest)"; exit 1; }
done

swift build -c release --product Cove
BIN=$(swift build -c release --product Cove --show-bin-path)/Cove

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Helpers" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/Cove"
# The engine lives in Helpers: MacOS/cove would collide with MacOS/Cove on a
# case-insensitive volume. It finds the guest in ../Resources.
cp "$ROOT/target/release/cove" "$APP/Contents/Helpers/cove"
cp "$ROOT/guest/out/Image" "$ROOT/guest/out/rootfs.erofs" "$APP/Contents/Resources/"
# SwiftTerm (MIT) is linked into the app: ship its license with it.
mkdir -p "$APP/Contents/Resources/Licenses"
# install, not cp: SwiftPM checkouts are read-only, and `xattr -dr` needs write access
install -m 0644 .build/checkouts/SwiftTerm/LICENSE "$APP/Contents/Resources/Licenses/SwiftTerm.txt"
# the VM's packages and licenses (packages.txt comes from `make rootfs`)
[ -f "$ROOT/guest/out/packages.txt" ] || { echo "guest/out/packages.txt is missing: run make rootfs" >&2; exit 1; }
cat "$ROOT/packaging/licenses/Guest.txt" "$ROOT/guest/out/packages.txt" > "$APP/Contents/Resources/Licenses/Guest.txt"
# brand logos on container tiles (Simple Icons; see app/scripts/brand-logos.py)
install -m 0644 "$ROOT/packaging/licenses/Logos.txt" "$APP/Contents/Resources/Licenses/Logos.txt"

ICON=$(mktemp -d)/Cove.iconset
mkdir -p "$ICON"
"$BIN" --icon "$ICON/../icon.png"
for s in 16 32 128 256 512; do
    sips -z $s $s "$ICON/../icon.png" --out "$ICON/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$ICON/../icon.png" --out "$ICON/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICON" -o "$APP/Contents/Resources/Cove.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Cove</string>
    <key>CFBundleDisplayName</key><string>Cove</string>
    <key>CFBundleIdentifier</key><string>dev.cove.app</string>
    <key>CFBundleExecutable</key><string>Cove</string>
    <key>CFBundleIconFile</key><string>Cove</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VERSION}</string>
    <key>CFBundleVersion</key><string>${VERSION}</string>
    <key>LSMinimumSystemVersion</key><string>15.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticTermination</key><false/>
</dict>
</plist>
PLIST

# Inside out: the engine keeps its entitlement; the bundle seal covers it
# without re-signing (no --deep).
# shellcheck disable=SC2086 # $SIGN is a list of flags
codesign $SIGN -s "$IDENTITY" --entitlements "$ROOT/entitlements.plist" "$APP/Contents/Helpers/cove"
# shellcheck disable=SC2086
codesign $SIGN -s "$IDENTITY" "$APP"
codesign --verify --strict "$APP"
echo "$APP"
