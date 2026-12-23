#!/usr/bin/env bash
# Tests the installer's scripts against stand-in volumes in a temporary directory. Nothing is
# installed and nothing outside that directory is touched: each script gets a scratch directory as
# its target volume ($3) and its own INSTALLER_TEMP, as macOS Installer would give it.
#
#   tools/macos/test_installer.sh
#
# Covers installer/app-scripts/preinstall and postinstall, installer/remove-previous/postinstall,
# and installer/previous-check.js (the warning), run in JavaScriptCore with stand-ins for
# Installer's `system` and `my`. The warning and the preinstall must name an old app the same way.
#
# Exit 0: every test passed. 1: at least one failed. macOS only.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
pre="$here/installer/app-scripts/preinstall"
post_src="$here/installer/app-scripts/postinstall"
remove="$here/installer/remove-previous/postinstall"
check_js="$here/installer/previous-check.js"
jsc=/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc
bundle_id=nz.co.sjstargetedsolutions.dicom-browser
new_version=26.12.1

[ "$(uname -s)" = "Darwin" ] || { echo "test_installer: macOS only" >&2; exit 2; }
[ -x "$jsc" ] || { echo "test_installer: $jsc not found" >&2; exit 2; }

work=$(mktemp -d "${TMPDIR:-/tmp}/test_installer.XXXXXX")
trap 'rm -rf "$work"' EXIT

passed=0
failed=0
pass() {
  passed=$((passed + 1))
  echo "ok   $*"
}
failure() {
  failed=$((failed + 1))
  echo "FAIL $*"
}

# Per test: a fresh volume ($vol, with $vol/Applications), INSTALLER_TEMP ($tmp) and a postinstall
# copy beside an expected-version file, as the built package has it.
n=0
fresh() {
  n=$((n + 1))
  vol="$work/t$n/volume"
  tmp="$work/t$n/installer-temp"
  apps="$vol/Applications"
  mkdir -p "$apps" "$tmp" "$work/t$n/scripts"
  post="$work/t$n/scripts/postinstall"
  cp "$post_src" "$post"
  printf '%s' "$new_version" > "$work/t$n/scripts/expected-version"
  record="$tmp/$bundle_id.previous-apps"
  log="$work/t$n/log"
}

make_app() { # <path> <version or "-" for no version key> [<bundle id>]
  mkdir -p "$1/Contents/MacOS"
  plutil -create xml1 "$1/Contents/Info.plist"
  plutil -insert CFBundleIdentifier -string "${3:-$bundle_id}" "$1/Contents/Info.plist"
  if [ "$2" != - ]; then plutil -insert CFBundleShortVersionString -string "$2" "$1/Contents/Info.plist"; fi
}

run() { # <script> : runs it as Installer would, output to $log; sets $rc
  rc=0
  INSTALLER_TEMP="$tmp" "$1" "$work/pkg" "$vol" "$vol" "$vol" >> "$log" 2>&1 || rc=$?
}

expect_rc() { # <want> <test name>
  if [ "$rc" = "$1" ]; then pass "$2"; else
    failure "$2: exit $rc, wanted $1"
    sed 's/^/     | /' "$log"
  fi
}

expect() { # <test name> <command...>: passes when the command succeeds
  local name=$1
  shift
  if "$@"; then pass "$name"; else failure "$name"; fi
}

exists() { [ -e "$1" ] || [ -L "$1" ]; }
absent() { ! exists "$1"; }
version_at() { plutil -extract CFBundleShortVersionString raw -o - "$1/Contents/Info.plist"; }

# The new app arriving, as the payload would write it.
payload() { make_app "$apps/DICOM Browser.app" "${1:-$new_version}"; }

echo "== preinstall"

fresh
run "$pre"
expect_rc 0 "no old app: exits 0"
expect "no old app: record is empty" test ! -s "$record"
expect "no old app: completion marker written" test -f "$record.done"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
expect_rc 0 "old 26.0.0: exits 0"
expect "old 26.0.0: renamed to 'DICOM Browser 26.0.0.app'" test -d "$apps/DICOM Browser 26.0.0.app"
expect "old 26.0.0: 'DICOM Browser.app' is free" absent "$apps/DICOM Browser.app"
expect "old 26.0.0: recorded" test "$(cat "$record")" = "$apps/DICOM Browser 26.0.0.app"
expect "old 26.0.0: restore line" test "$(cat "$record.restore")" = "DICOM Browser.app	$apps/DICOM Browser 26.0.0.app"

fresh
make_app "$apps/DICOM Browser.app" "$new_version"
run "$pre"
expect "same version as the new one: still kept" test -d "$apps/DICOM Browser $new_version.app"

for bad in "beta" "" $'1\n' "1/2" "-" ; do
  fresh
  make_app "$apps/DICOM Browser.app" "$bad"
  run "$pre"
  expect "version $(printf '%q' "$bad"): kept as '(version unknown)'" test -d "$apps/DICOM Browser (version unknown).app"
done

fresh
mkdir -p "$apps/DICOM Browser.app"
run "$pre"
expect_rc 0 "old app with no Info.plist: exits 0"
expect "old app with no Info.plist: kept as '(version unknown)'" test -d "$apps/DICOM Browser (version unknown).app"

fresh
make_app "$work/t$n/elsewhere.app" 25.1.0
ln -s "$work/t$n/elsewhere.app" "$apps/DICOM Browser.app"
run "$pre"
expect "symlink: moved as a symlink, target untouched" test -L "$apps/DICOM Browser 25.1.0.app" -a -d "$work/t$n/elsewhere.app"

fresh
make_app "$apps/DICOM Browser 26.0.0.app" 26.0.0
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
expect "name taken: kept as '(2)'" test -d "$apps/DICOM Browser 26.0.0 (2).app"
expect "name taken: the earlier one untouched" test -d "$apps/DICOM Browser 26.0.0.app"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
mkdir "$apps/DICOM Browser 26.0.0.app"
for i in $(seq 2 99); do mkdir "$apps/DICOM Browser 26.0.0 ($i).app"; done
run "$pre"
expect_rc 1 "all 99 names taken: fails"
expect "all 99 names taken: nothing moved" test -d "$apps/DICOM Browser.app"
expect "all 99 names taken: no completion marker" absent "$record.done"

fresh
run "$pre"
payload
rc=0
run "$pre"
expect_rc 0 "second run after the payload: exits 0"
expect "second run after the payload: new app left alone" test -d "$apps/DICOM Browser.app"

fresh
: > "$record"
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
expect_rc 1 "record without completion marker: refuses"
expect "record without completion marker: nothing moved" test -d "$apps/DICOM Browser.app"

fresh
mkdir "$record"
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
expect_rc 1 "directory where the record goes: refuses"
expect "directory where the record goes: nothing moved" test -d "$apps/DICOM Browser.app"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
rc=0
env -u INSTALLER_TEMP "$pre" "$work/pkg" "$vol" "$vol" "$vol" >> "$log" 2>&1 || rc=$?
expect_rc 1 "no INSTALLER_TEMP: refuses"
expect "no INSTALLER_TEMP: nothing moved" test -d "$apps/DICOM Browser.app"

echo "== postinstall"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
payload
run "$post"
expect_rc 0 "new app in place: exits 0"
expect "new app in place: .installed names its version" test "$(cat "$record.installed")" = "$new_version"
expect "new app in place: old one still kept" test -d "$apps/DICOM Browser 26.0.0.app"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
run "$post"
expect_rc 1 "new app missing: fails"
expect "new app missing: old one moved back" test "$(version_at "$apps/DICOM Browser.app")" = 26.0.0
expect "new app missing: kept name gone" absent "$apps/DICOM Browser 26.0.0.app"
expect "new app missing: no .installed" absent "$record.installed"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
payload 26.11.0
run "$post"
expect_rc 1 "app at the wrong version: fails"
expect "app at the wrong version: nothing moved onto it" test "$(version_at "$apps/DICOM Browser.app")" = 26.11.0
expect "app at the wrong version: old one still kept" test -d "$apps/DICOM Browser 26.0.0.app"

fresh
run "$pre"
make_app "$apps/DICOM Browser.app" "$new_version" com.example.other
run "$post"
expect_rc 1 "another app's identifier: fails"

fresh
run "$pre"
payload "$new_version"$'\n'
run "$post"
expect_rc 1 "app version with a trailing newline: not the expected version"

fresh
run "$pre"
payload
printf '%s\n' "$new_version" > "$work/t$n/scripts/expected-version"
run "$post"
expect_rc 1 "expected-version with a trailing newline: not the app's version"

echo "== remove-previous (the ticked delete)"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
payload
run "$post"
run "$remove"
expect_rc 0 "ticked, after a checked install: exits 0"
expect "ticked: old one deleted" absent "$apps/DICOM Browser 26.0.0.app"
expect "ticked: new one stays" test "$(version_at "$apps/DICOM Browser.app")" = "$new_version"

fresh
make_app "$apps/DICOM Browser.app" "$new_version"
run "$pre"
payload
run "$post"
run "$remove"
expect "ticked over the same version: the kept copy is deleted" absent "$apps/DICOM Browser $new_version.app"
expect "ticked over the same version: new one stays" test -d "$apps/DICOM Browser.app"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
payload
run "$remove"
expect_rc 1 "run before the postinstall checked it: refuses"
expect "run before the postinstall checked it: old one kept" test -d "$apps/DICOM Browser 26.0.0.app"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
payload
run "$post"
printf '%s' 26.11.0 > "$record.installed"
run "$remove"
expect_rc 1 ".installed names another version: refuses"
expect ".installed names another version: old one kept" test -d "$apps/DICOM Browser 26.0.0.app"

fresh
make_app "$apps/DICOM Browser.app" 26.0.0
run "$pre"
run "$remove"
expect_rc 1 "new app missing: refuses"

fresh
run "$pre"
payload
run "$post"
run "$remove"
expect_rc 0 "nothing kept: exits 0"
expect "nothing kept: says nothing was deleted" grep -q "nothing was deleted" "$log"
expect "nothing kept: new one stays" test -d "$apps/DICOM Browser.app"

for planted in "$apps/DICOM Browser.app" "$apps/Other.app" "$vol/DICOM Browser 1.0.app" "$apps/DICOM Browser 1.0 (100).app"; do
  fresh
  run "$pre"
  payload
  run "$post"
  mkdir -p "$planted"
  printf '%s\n' "$planted" > "$record"
  run "$remove"
  expect_rc 1 "record naming ${planted#"$work"/}: refuses"
  expect "record naming ${planted#"$work"/}: still there" test -d "$planted"
done

fresh
payload
run "$remove"
expect_rc 1 "no record: refuses"

echo "== the warning (previous-check.js) agrees with the preinstall"

# Runs the Installer JavaScript with stand-ins. Arguments: <exists: 0|1> <version or "-" for none>.
# Prints "<returned value>|<type>|<title>|<message>".
warn() {
  "$jsc" "$check_js" "$work/harness.js" -- "$@"
}
cat > "$work/harness.js" << 'JS'
var present = arguments[0] === '1';
var version = arguments[1];
var my = { result: {} };
var system = { files: {
  fileExistsAtPath: function (p) { return present && p === '/Applications/DICOM Browser.app'; },
  bundleAtPath: function (p) {
    if (!present || p !== '/Applications/DICOM Browser.app') return null;
    return version === '-' ? {} : { CFBundleShortVersionString: version };
  },
} };
print([dicomBrowserPreviousCheck(), my.result.type, my.result.title, my.result.message].join('|'));
print('visible=' + dicomBrowserHasPrevious());
JS

out=$(warn 0 -)
expect "no old app: check passes, delete choice hidden" test "$out" = $'true|||\nvisible=false'

out=$(warn 1 26.0.0)
expect "old 26.0.0: a Warning naming 'DICOM Browser 26.0.0'" \
  grep -q '^false|Warning|DICOM Browser 26.0.0 is already in your Applications folder|' <<< "$out"
expect "old 26.0.0: delete choice visible" grep -q '^visible=true$' <<< "$out"
expect "old 26.0.0: message points at Customize" grep -q 'click Customize' <<< "$out"

# For each version: the label the warning shows, plus ".app", is the name the preinstall keeps.
for v in 26.0.0 1.2-beta+3 beta "" $'1\n' 1/2 -; do
  fresh
  make_app "$apps/DICOM Browser.app" "$v"
  run "$pre"
  kept=$(cd "$apps" && ls -d DICOM\ Browser*.app)
  if [ "$v" = - ]; then js_v=-; else js_v=$v; fi
  title=$(warn 1 "$js_v" | head -n 1 | cut -d '|' -f 3)
  label=${title% is already in your Applications folder}
  expect "version $(printf '%q' "$v"): warning says '$label', preinstall kept '$kept'" test "$label.app" = "$kept"
done

echo
echo "$passed passed, $failed failed"
[ "$failed" = 0 ]
