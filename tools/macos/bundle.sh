#!/usr/bin/env bash
# Build "DICOM Browser.app" for macOS from a release build.
#
#   tools/macos/bundle.sh                 # ad-hoc signed, for this Mac
#   SIGN_IDENTITY="Developer ID Application: …" tools/macos/bundle.sh
#   UNIVERSAL=1 tools/macos/bundle.sh     # Apple Silicon + Intel in one binary
#   SIGN_ONLY=1 SIGN_IDENTITY=… tools/macos/bundle.sh   # sign an app built earlier
#
# Output: target/macos/DICOM Browser.app
# The version comes from Cargo.toml. Notarising is a separate step after this
# script; this script only signs.
set -euo pipefail

repo="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo"

[ "$(uname -s)" = "Darwin" ] || { echo "bundle.sh: macOS only" >&2; exit 2; }

bundle_id="${BUNDLE_ID:-nz.co.sjstargetedsolutions.dicom-browser}"
sign_identity="${SIGN_IDENTITY:--}" # "-" = ad hoc
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[ -n "$version" ] || { echo "bundle.sh: no version in Cargo.toml" >&2; exit 1; }

app="target/macos/DICOM Browser.app"

# Build the binary and assemble the bundle (everything except signing).
assemble() {
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

# UNIVERSAL=1: one binary for Apple Silicon and Intel (needs rustup and both
# targets installed). Otherwise this Mac's architecture only.
if [ "${UNIVERSAL:-0}" = "1" ]; then
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  lipo -create -output "$app/Contents/MacOS/dicom_browser" \
    target/aarch64-apple-darwin/release/dicom_browser \
    target/x86_64-apple-darwin/release/dicom_browser
else
  cargo build --release
  cp target/release/dicom_browser "$app/Contents/MacOS/dicom_browser"
fi

# Icon: the 1024 px PNG scaled into an iconset, then packed with iconutil.
iconset="target/macos/AppIcon.iconset"
rm -rf "$iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" icon/dicom_browser_logo.png --out "$iconset/icon_${size}x${size}.png" > /dev/null
  double=$((size * 2))
  sips -z "$double" "$double" icon/dicom_browser_logo.png --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"
rm -rf "$iconset"

sed -e "s/@VERSION@/$version/g" -e "s/@BUNDLE_ID@/$bundle_id/g" \
  tools/macos/Info.plist.in > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" > /dev/null
}

# SIGN_ONLY=1: sign the app an earlier run assembled.
if [ "${SIGN_ONLY:-0}" = "1" ]; then
  [ -d "$app" ] || { echo "bundle.sh: SIGN_ONLY=1, but $app has not been built" >&2; exit 1; }
else
  assemble
fi

# Hardened runtime only for a real identity: notarisation requires it, and an
# ad-hoc build doesn't need it.
if [ "$sign_identity" = "-" ]; then
  codesign --force --sign - "$app"
else
  codesign --force --options runtime --timestamp --sign "$sign_identity" "$app"
fi
codesign --verify --strict --verbose=2 "$app"

echo "built: $repo/$app ($version, $bundle_id)"
