#!/bin/bash
set -euo pipefail

[[ $(uname -s) == Darwin ]] || { echo "Packaging requires macOS" >&2; exit 1; }
HERE=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$HERE/../../../.." && pwd -P)
OUT_DIR=${OUT_DIR:-"$ROOT/dist/macos"}
BUNDLE_ID=${BUNDLE_ID:-dev.harn.desktop}
SIGN_IDENTITY=${SIGN_IDENTITY:--}
ARCH=$(uname -m)
VERSION=$(awk -F '"' '/^\[/ { pkg = ($0 == "[workspace.package]") }
    pkg && /^version *=/ { print $2; exit }' "$ROOT/Cargo.toml")
[[ $VERSION =~ ^[0-9]+[.][0-9]+[.][0-9]+$ ]] || { echo "Invalid workspace version" >&2; exit 1; }
[[ $BUNDLE_ID =~ ^[A-Za-z0-9.-]+$ ]] || { echo "Invalid BUNDLE_ID" >&2; exit 1; }

mkdir -p "$OUT_DIR"
OUT_DIR=$(cd "$OUT_DIR" && pwd -P)
NAME="Harn-$VERSION-macos-$ARCH"
STAGE_DIR="$OUT_DIR/$NAME"
APP="$STAGE_DIR/Harn.app"
ZIP_PATH="$STAGE_DIR.zip"
TMP=$(mktemp -d /tmp/harn-build.XXXXXX)
trap 'rm -rf "$TMP"' EXIT

cd "$ROOT"
build=(--release --locked)
if [[ ${CARGO_OFFLINE:-0} == 1 ]]; then
    build+=(--offline)
fi
cargo build "${build[@]}" \
    -p harn-desktop --bin harn-desktop \
    -p harn-daemon --bin harnd \
    -p harn-cli --bin harn
release="${CARGO_TARGET_DIR:-target}/release"

iconset="$TMP/Harn.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    for scale in 1 2; do
        pixels=$((size * scale))
        suffix=""
        if [[ $scale == 2 ]]; then suffix="@2x"; fi
        sips -z "$pixels" "$pixels" "$HERE/Harn-1024.png" \
            --out "$iconset/icon_${size}x${size}$suffix.png" >/dev/null
    done
done
iconutil -c icns "$iconset" -o "$TMP/Harn.icns"

rm -rf "$STAGE_DIR"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$release/harn-desktop" "$release/harnd" "$APP/Contents/MacOS/"
install -m 755 "$release/harn" "$STAGE_DIR/harn"
install -m 644 "$TMP/Harn.icns" "$APP/Contents/Resources/Harn.icns"
install -m 644 LICENSE "$STAGE_DIR/LICENSE"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUNDLE_ID@/$BUNDLE_ID/g" \
    "$HERE/Info.plist.in" > "$APP/Contents/Info.plist"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@ARCH@/$ARCH/g" \
    "$HERE/README.txt.in" > "$STAGE_DIR/README.txt"

sign=(--force --sign "$SIGN_IDENTITY")
if [[ $SIGN_IDENTITY != - ]]; then
    sign+=(--options runtime --timestamp)
fi
codesign "${sign[@]}" "$APP/Contents/MacOS/harnd"
codesign "${sign[@]}" "$APP"
codesign "${sign[@]}" "$STAGE_DIR/harn"

if [[ $SIGN_IDENTITY != - && -n ${NOTARY_PROFILE:-} ]]; then
    ditto -c -k --sequesterRsrc --keepParent "$STAGE_DIR" "$TMP/submission.zip"
    xcrun notarytool submit "$TMP/submission.zip" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$APP"
fi

(
    cd "$STAGE_DIR"
    shasum -a 256 Harn.app/Contents/Info.plist Harn.app/Contents/MacOS/harn-desktop \
        Harn.app/Contents/MacOS/harnd Harn.app/Contents/Resources/Harn.icns \
        LICENSE README.txt harn > SHA256SUMS
)
cd "$OUT_DIR"
rm -f "$ZIP_PATH" "$ZIP_PATH.sha256"
ditto -c -k --sequesterRsrc --keepParent "$STAGE_DIR" "$ZIP_PATH"
shasum -a 256 "$NAME.zip" > "$ZIP_PATH.sha256"
printf 'Staged directory: %s\nArchive: %s\nVerify: %q %q\n' \
    "$STAGE_DIR" "$ZIP_PATH" "$HERE/verify-macos.sh" "$ZIP_PATH"
