// Installer JavaScript. tools/macos/build_pkg.sh puts this file, unchanged, into the package's
// Distribution, where macOS Installer runs it with its own `system` and `my` objects. It is not
// part of the app. Ported from midst-editor's installer/previous-midst-check.js.
//
// It decides "is there an older DICOM Browser?" by the same rule as installer/app-scripts/preinstall,
// which is what actually renames it: a "DICOM Browser.app" in Applications, whatever is inside it.
// The warning names the app by its version, read by the same rule the preinstall uses to name the
// kept copy (^[0-9][0-9A-Za-z.+-]*$, else "(version unknown)"). tools/macos/test_installer.sh holds
// the two to the same answers.

/* global system, my */

var DB_PREVIOUS_APP = '/Applications/DICOM Browser.app';

// The version an installed app reports, if it is one the preinstall would put in a name.
function dicomBrowserVersionOf(path) {
  var info = system.files.bundleAtPath(path);
  var version = info ? String(info.CFBundleShortVersionString || '') : '';
  return /^[0-9][0-9A-Za-z.+-]*$/.test(version) ? version : null;
}

// Named in the Distribution: the delete choice's visible="dicomBrowserHasPrevious()".
function dicomBrowserHasPrevious() {
  return system.files.fileExistsAtPath(DB_PREVIOUS_APP);
}

// Named in the Distribution: <installation-check script="dicomBrowserPreviousCheck()"/>.
// A Warning lets the user continue; it is not an error.
function dicomBrowserPreviousCheck() {
  if (!dicomBrowserHasPrevious()) return true;
  var version = dicomBrowserVersionOf(DB_PREVIOUS_APP);
  var label = version ? 'DICOM Browser ' + version : 'DICOM Browser (version unknown)';
  var kept = version
    ? 'It will be kept, renamed “' + label + '”.'
    : 'It will be kept, renamed “' + label + '”, because its version could not be read.';
  my.result.type = 'Warning';
  my.result.title = label + ' is already in your Applications folder';
  my.result.message =
    'The new DICOM Browser will be installed as “DICOM Browser”. ' + kept + '\n\n' +
    'To delete ' + label + ' instead, click Customize at the Installation Type step and tick ' +
    '“Delete the DICOM Browser that’s already installed”.';
  return false;
}
