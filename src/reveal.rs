//! Showing a path in the operating system's file manager.
//!
//! Three operations over one per-platform matrix: [`open_folder`] opens a
//! directory, [`open_file`] opens a file in its associated application, and
//! [`reveal_in_file_manager`] opens the directory *containing* a file with
//! that file selected.
//!
//! Both are best-effort and never fatal: a missing or misconfigured file
//! manager comes back as an `Err` for the caller to put in the status line.
//!
//! Nothing here waits on a file-manager *window*: the children are `spawn()`ed
//! and dropped, so the UI thread is never held by a window the user may leave
//! open — and `explorer.exe`, which reports a nonzero exit code even on
//! success, cannot be mistaken for a failure. The one child whose status is
//! read is the Linux `dbus-send` probe, which carries an explicit short
//! timeout for that reason.

use std::path::Path;
use std::process::Command;

/// Label for the [`reveal_in_file_manager`] command, in the platform's own
/// wording — users look for the name their OS uses, not a neutral one.
pub fn reveal_label() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Show in Explorer"
    }
    #[cfg(target_os = "macos")]
    {
        "Reveal in Finder"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        "Show in File Manager"
    }
}

/// Open `dir` in the file manager.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let program = "explorer.exe";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let program = "xdg-open";

    Command::new(program)
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open {}: {e}", dir.display()))
}

/// Open `path` in the application the OS associates with it — for a PDF, the
/// user's PDF viewer (plan-63 §5.1).
pub fn open_file(path: &Path) -> Result<(), String> {
    // `explorer.exe <file>` opens a file with its associated program.
    #[cfg(target_os = "windows")]
    let program = "explorer.exe";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let program = "xdg-open";

    Command::new(program)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open {}: {e}", path.display()))
}

/// Open the folder containing `path` with `path` itself selected.
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    reveal_impl(path)
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// `explorer.exe` does not parse its command line the way `CommandLineToArgvW`
/// does: the switch and its value have to arrive as a single token with only
/// the path quoted. Handing `/select,<path>` to `Command::arg` would quote the
/// whole token (`"/select,C:\a b\f.dcm"`) as soon as the path contains a
/// space, and Explorer then fails to recognise the switch at all — it silently
/// opens Documents instead of the file. Hence the hand-built token below,
/// passed through `raw_arg`. Windows forbids `"` in a filename, so the quoting
/// needs no escaping.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn select_arg(path: &Path) -> String {
    format!("/select,\"{}\"", path.display())
}

#[cfg(target_os = "windows")]
fn reveal_impl(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    Command::new("explorer.exe")
        .raw_arg(select_arg(path))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start Explorer: {e}"))
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn reveal_impl(path: &Path) -> Result<(), String> {
    Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start Finder: {e}"))
}

// ---------------------------------------------------------------------------
// Linux / other unix
// ---------------------------------------------------------------------------

/// Percent-encode a path into a `file://` URI. Everything outside the RFC 3986
/// unreserved set (plus `/`) is encoded byte-wise, which is what
/// `org.freedesktop.FileManager1.ShowItems` expects — an unencoded space or
/// `#` makes the call fail rather than select the wrong file.
#[cfg_attr(any(target_os = "windows", target_os = "macos"), allow(dead_code))]
fn file_uri(path: &Path) -> String {
    use std::fmt::Write as _;

    let mut out = String::from("file://");
    for b in path.to_string_lossy().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(*b as char)
            }
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn reveal_impl(path: &Path) -> Result<(), String> {
    // Freedesktop's `ShowItems` is the only portable way to get the file
    // *selected*; Nautilus, Dolphin, Nemo and Thunar all implement it. This is
    // the one place we wait on a child process, because its exit status is
    // what decides whether the fallback below is needed.
    //
    // `--reply-timeout` is not optional: D-Bus defaults to 25 s, and this call
    // runs on the UI thread. A file manager that has not answered the session
    // bus in three seconds is not going to. Answering *after* the timeout only
    // means the fallback also ran, so the user gets the folder either way.
    let shown = Command::new("dbus-send")
        .args([
            "--session",
            "--reply-timeout=3000",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
        ])
        .arg(format!("array:string:{}", file_uri(path)))
        .arg("string:")
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if shown {
        return Ok(());
    }

    // No session bus, no `dbus-send`, or no file manager registered on it:
    // open the containing folder instead. The file ends up unselected, which
    // is the weaker result but still puts the user in the right directory.
    let dir = path
        .parent()
        .ok_or_else(|| format!("No containing folder for {}", path.display()))?;
    open_folder(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn select_arg_quotes_only_the_path() {
        let arg = select_arg(Path::new(r"C:\dicom data\CT\img.dcm"));
        assert_eq!(arg, r#"/select,"C:\dicom data\CT\img.dcm""#);
        // The switch itself must stay outside the quotes, or Explorer ignores it.
        assert!(arg.starts_with("/select,\""));
    }

    #[test]
    fn file_uri_encodes_spaces_and_keeps_separators() {
        assert_eq!(
            file_uri(Path::new("/data/dicom set/img #1.dcm")),
            "file:///data/dicom%20set/img%20%231.dcm"
        );
    }

    #[test]
    fn file_uri_encodes_non_ascii_bytewise() {
        // 'ü' is two UTF-8 bytes and must come out as two escapes.
        assert_eq!(
            file_uri(Path::new("/data/Müller")),
            "file:///data/M%C3%BCller"
        );
    }

    #[test]
    fn file_uri_leaves_unreserved_characters_alone() {
        assert_eq!(
            file_uri(Path::new("/a-b_c.d~e/f0.dcm")),
            "file:///a-b_c.d~e/f0.dcm"
        );
    }
}
