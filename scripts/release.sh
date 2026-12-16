#!/bin/sh
# Build a release: Cove.app signed with a Developer ID, notarized by Apple,
# in a DMG, plus its SHA-256 and a filled-in Homebrew cask.
#
#   make release
#
# Needs guest/out/Image and guest/out/rootfs.erofs (make guest) and:
#
#   COVE_SIGN_IDENTITY  "Developer ID Application: Name (TEAMID)". If unset,
#                       the one Developer ID Application identity in the
#                       keychain is used.
#   and, to notarize, either
#   COVE_NOTARY_PROFILE a profile saved with
#                       `xcrun notarytool store-credentials <name>`
#   or COVE_NOTARY_KEY, COVE_NOTARY_KEY_ID, COVE_NOTARY_ISSUER
#                       an App Store Connect API key (.p8 path), as in CI.
#
# COVE_SIGN_IDENTITY=- builds the same DMG signed for this Mac only and skips
# notarization: for testing the pipeline, not for giving to anyone.
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd)
DIST=$ROOT/dist
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)

die() { echo "release: $*" >&2; exit 1; }

for f in guest/out/Image guest/out/rootfs.erofs; do
    [ -f "$f" ] || die "missing $f (run make guest)"
done

IDENTITY=${COVE_SIGN_IDENTITY:-}
if [ -z "$IDENTITY" ]; then
    found=$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application: .*\)"/\1/p')
    case $(printf '%s' "$found" | grep -c .) in
    1) IDENTITY=$found ;;
    0) die "no Developer ID Application certificate in the keychain.
  Get one at https://developer.apple.com/account/resources/certificates
  (Apple Developer Program), install it, and run make release again.
  COVE_SIGN_IDENTITY=- make release builds an unsigned test DMG instead." ;;
    *) die "several Developer ID identities; pick one with COVE_SIGN_IDENTITY:
$found" ;;
    esac
fi

NOTARY=""
if [ "$IDENTITY" != "-" ]; then
    if [ -n "${COVE_NOTARY_PROFILE:-}" ]; then
        NOTARY="--keychain-profile $COVE_NOTARY_PROFILE"
    elif [ -n "${COVE_NOTARY_KEY:-}" ]; then
        [ -n "${COVE_NOTARY_KEY_ID:-}" ] && [ -n "${COVE_NOTARY_ISSUER:-}" ] ||
            die "COVE_NOTARY_KEY needs COVE_NOTARY_KEY_ID and COVE_NOTARY_ISSUER"
        NOTARY="--key $COVE_NOTARY_KEY --key-id $COVE_NOTARY_KEY_ID --issuer $COVE_NOTARY_ISSUER"
    else
        die "set COVE_NOTARY_PROFILE (xcrun notarytool store-credentials) or the COVE_NOTARY_KEY* variables"
    fi
fi

notarize() {
    echo "notarizing $(basename "$1") (usually a few minutes)…"
    # shellcheck disable=SC2086
    xcrun notarytool submit "$1" $NOTARY --wait --timeout 30m --output-format json >"$DIST/notary.json" || true
    status=$(sed -n 's/.*"status" *: *"\([^"]*\)".*/\1/p' "$DIST/notary.json")
    if [ "$status" != "Accepted" ]; then
        id=$(sed -n 's/.*"id" *: *"\([^"]*\)".*/\1/p' "$DIST/notary.json" | head -1)
        cat "$DIST/notary.json" >&2
        # shellcheck disable=SC2086
        [ -n "$id" ] && xcrun notarytool log "$id" $NOTARY >&2
        die "notarization of $(basename "$1") failed (status: ${status:-none})"
    fi
}

echo "building Cove $VERSION, signed by: $IDENTITY"
# keep this machine's paths (home folder, user name) out of the binaries
CARGO_HOME_DIR=${CARGO_HOME:-$HOME/.cargo}
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$ROOT=/cove" \
    make build sign  # signs target/release/cove too, for dev use
COVE_SIGN_IDENTITY=$IDENTITY app/bundle.sh
APP=$DIST/Cove.app
codesign --verify --strict --deep "$APP"
for b in "$APP/Contents/MacOS/Cove" "$APP/Contents/Helpers/cove"; do
    if strings "$b" | grep -qF "$HOME"; then
        strings "$b" | grep -F "$HOME" | head -3 >&2
        die "$b contains paths under $HOME"
    fi
done

# Notarize the app and staple its ticket first, so the app copied out of the
# DMG opens without a network check too.
if [ -n "$NOTARY" ]; then
    ditto -c -k --keepParent "$APP" "$DIST/Cove.zip"
    notarize "$DIST/Cove.zip"
    rm "$DIST/Cove.zip"
    xcrun stapler staple "$APP"
fi

DMG=$DIST/Cove-$VERSION.dmg
STAGE=$(mktemp -d)
ditto "$APP" "$STAGE/Cove.app"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "Cove $VERSION" -srcfolder "$STAGE" -fs APFS -format ULFO "$DMG"
rm -rf "$STAGE"
if [ "$IDENTITY" != "-" ]; then
    codesign --force --timestamp -s "$IDENTITY" "$DMG"
    notarize "$DMG"
    xcrun stapler staple "$DMG"
    spctl --assess --type open --context context:primary-signature -v "$DMG"
    spctl --assess --type execute -v "$APP"
fi

SHA=$(shasum -a 256 "$DMG" | cut -d' ' -f1)
echo "$SHA  $(basename "$DMG")" >"$DMG.sha256"
sed -e "s/@VERSION@/$VERSION/" -e "s/@SHA256@/$SHA/" packaging/homebrew/cove.rb >"$DIST/cove.rb"
rm -f "$DIST/notary.json"

echo
echo "$DMG ($(du -h "$DMG" | cut -f1 | tr -d ' '))"
echo "sha256 $SHA"
echo "Homebrew cask: $DIST/cove.rb"
[ "$IDENTITY" = "-" ] && echo "unsigned build: ad-hoc signed, not notarized; users must run xattr -dr com.apple.quarantine on the app"
exit 0
