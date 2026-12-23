#!/usr/bin/env bash
# Build a macOS installer package from the app tools/macos/bundle.sh assembled.
#
#   tools/macos/build_pkg.sh                     # unsigned
#   PKG_SIGN_IDENTITY="Developer ID Installer: …" tools/macos/build_pkg.sh
#   PKG_SIGN_IDENTITY=… PKG_SIGN_KEYCHAIN=/path/signing.keychain-db tools/macos/build_pkg.sh
#
# Input:  target/macos/DICOM Browser.app (run bundle.sh first; sign the app before this, since
#         the package carries the app as it is)
# Output: target/macos/DICOM-Browser-<version>.pkg
#
# What the user sees when a "DICOM Browser.app" is already in /Applications (the same behaviour as
# midst-editor's installer):
#   - a warning naming the installed version, saying it will be KEPT, renamed
#     "DICOM Browser <version>.app", and that they can delete it instead;
#   - under Customize, an unticked choice "Delete the DICOM Browser that's already installed".
# Unticked (the default), the old app is kept under its versioned name. Ticked, it is deleted once
# the new app is installed and checked.
#
# The package is two components inside one product archive:
#   <bundle id>.pkg                  the app, installed to /Applications, with installer/app-scripts
#                                    (preinstall renames the old app aside, postinstall checks the new
#                                    one and moves the old one back if the new one is not there)
#   <bundle id>.remove-previous.pkg  no payload; its postinstall (installer/remove-previous) deletes
#                                    the renamed app. It runs only when its choice is ticked.
#
# The app component is built NOT relocatable and NOT version-checked; check_pkg_not_relocatable.sh
# and check_pkg_not_version_checked.sh say why. A signed package must still be notarised and stapled
# AFTER this script, since notarisation is of this exact file.
set -euo pipefail

repo="$(cd "$(dirname "$0")/../.." && pwd)"
here="$repo/tools/macos"
fail() {
  echo "build_pkg: FAILED: $*" >&2
  exit 1
}

[ "$(uname -s)" = "Darwin" ] || { echo "build_pkg: macOS only" >&2; exit 2; }
for tool in pkgbuild productbuild pkgutil plutil lipo ditto xmllint; do
  command -v "$tool" > /dev/null || fail "$tool is not installed"
done

app="$repo/target/macos/DICOM Browser.app"
[ -d "$app" ] || fail "$app has not been built: run tools/macos/bundle.sh first"

# The version and identifier the package installs are the app's own, so the package can never
# disagree with what it carries.
bundle_id=$(plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist")
version=$(plutil -extract CFBundleShortVersionString raw -o - "$app/Contents/Info.plist")
[[ "$version" =~ ^[0-9][0-9A-Za-z.+-]*$ ]] || fail "unexpected version \"$version\" in $app"
[ "$bundle_id" = nz.co.sjstargetedsolutions.dicom-browser ] \
  || fail "the app's identifier is $bundle_id; the install scripts expect nz.co.sjstargetedsolutions.dicom-browser"

# Offer the package only on the architectures the binary runs on.
archs=$(lipo -archs "$app/Contents/MacOS/dicom_browser")
host_archs=$(printf '%s' "$archs" | tr ' ' ',')

out="$repo/target/macos/DICOM-Browser-$version.pkg"
work="$repo/target/macos/pkg-work"
rm -rf "$work"
mkdir -p "$work/root" "$work/scripts" "$work/pkgs"

# The payload: the app alone. ditto keeps the signature, extended attributes and symlinks.
ditto "$app" "$work/root/DICOM Browser.app"

# The component plist: not relocatable, not version-checked.
pkgbuild --analyze --root "$work/root" "$work/component.plist"
[ "$(plutil -extract 0.RootRelativeBundlePath raw -o - "$work/component.plist")" = "DICOM Browser.app" ] \
  || fail "pkgbuild --analyze did not find DICOM Browser.app as the first bundle"
plutil -replace 0.BundleIsRelocatable -bool false "$work/component.plist"
plutil -replace 0.BundleIsVersionChecked -bool false "$work/component.plist"

# The app's scripts, plus the version its postinstall checks the installed app against: exactly
# the version, with no newline (check_pkg_expected_version.sh).
cp "$here/installer/app-scripts/preinstall" "$here/installer/app-scripts/postinstall" "$work/scripts/"
printf '%s' "$version" > "$work/scripts/expected-version"

pkgbuild --root "$work/root" --component-plist "$work/component.plist" \
  --scripts "$work/scripts" --identifier "$bundle_id" --version "$version" \
  --install-location /Applications "$work/pkgs/$bundle_id.pkg"
pkgbuild --nopayload --scripts "$here/installer/remove-previous" \
  --identifier "$bundle_id.remove-previous" --version "$version" \
  "$work/pkgs/$bundle_id.remove-previous.pkg"

check_js="$here/installer/previous-check.js"
if grep -qF ']]>' "$check_js"; then fail "$check_js cannot contain \"]]>\""; fi

# The Distribution. customize="allow" so the delete choice can be ticked; require-scripts="true"
# because it uses JavaScript. The app's choice is always installed (enabled="false" greys it out,
# ticked). The delete choice comes AFTER the app in the outline, so it runs once the app is in.
{
  cat << XML
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="2">
    <title>DICOM Browser</title>
    <options customize="allow" require-scripts="true" hostArchitectures="$host_archs"/>
    <domains enable_anywhere="false" enable_currentUserHome="false" enable_localSystem="true"/>
    <installation-check script="dicomBrowserPreviousCheck()"/>
    <script><![CDATA[
XML
  cat "$check_js"
  cat << XML
]]></script>
    <choices-outline>
        <line choice="default"/>
        <line choice="$bundle_id.remove-previous"/>
    </choices-outline>
    <choice id="default" title="DICOM Browser" enabled="false">
        <pkg-ref id="$bundle_id"/>
    </choice>
    <choice id="$bundle_id.remove-previous" title="Delete the DICOM Browser that’s already installed" description="PERMANENTLY deletes the DICOM Browser that was already in Applications after the new one is installed. It does not go to the Trash and cannot be undone. Leave this unticked to keep it, renamed to show its version, or “version unknown” if its version cannot be read." start_selected="false" visible="dicomBrowserHasPrevious()">
        <pkg-ref id="$bundle_id.remove-previous"/>
    </choice>
    <pkg-ref id="$bundle_id" version="$version" onConclusion="none">$bundle_id.pkg</pkg-ref>
    <pkg-ref id="$bundle_id.remove-previous" version="$version" onConclusion="none">$bundle_id.remove-previous.pkg</pkg-ref>
    <product id="$bundle_id" version="$version"/>
</installer-gui-script>
XML
} > "$work/Distribution"
xmllint --noout "$work/Distribution" || fail "the Distribution is not well-formed XML"

sign=()
if [ -n "${PKG_SIGN_IDENTITY:-}" ]; then
  sign=(--sign "$PKG_SIGN_IDENTITY")
  if [ -n "${PKG_SIGN_KEYCHAIN:-}" ]; then sign+=(--keychain "$PKG_SIGN_KEYCHAIN"); fi
fi
rm -f "$out"
productbuild --distribution "$work/Distribution" --package-path "$work/pkgs" \
  "${sign[@]+"${sign[@]}"}" "$out"

# Read the result back rather than trusting the steps above.
pkgutil --expand "$out" "$work/check"
for want in 'installation-check script="dicomBrowserPreviousCheck()"' 'customize="allow"' \
  "choice id=\"$bundle_id.remove-previous\"" 'start_selected="false"' "<product id=\"$bundle_id\" version=\"$version\"/>"; do
  grep -qF "$want" "$work/check/Distribution" || fail "the built Distribution lacks: $want"
done
for f in "$work/check/$bundle_id.pkg/Scripts/preinstall" "$work/check/$bundle_id.pkg/Scripts/postinstall" \
  "$work/check/$bundle_id.pkg/Scripts/expected-version" "$work/check/$bundle_id.remove-previous.pkg/Scripts/postinstall"; do
  [ -f "$f" ] || fail "the built package lacks ${f#"$work/check/"}"
done
if [ "${#sign[@]}" -gt 0 ]; then
  pkgutil --check-signature "$out"
fi

rm -rf "$work"
echo "built: $out ($version, $bundle_id, $archs, $([ "${#sign[@]}" -gt 0 ] && echo signed || echo unsigned))"
