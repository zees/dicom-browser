//! Who is running the application, and on which machine — for the run report
//! of a Strict de-identification, which records both as evidence.
//!
//! The user name is asked of the operating system for the account the process
//! runs under, not read from environment variables: those can be set to
//! anything when the application is started. Only when the system cannot
//! answer does the environment serve, and the name then says so.

/// The logged-in user. Windows: `DOMAIN\user` of the process token
/// (`MACHINE\user` for a local account). Linux and macOS: the login name of
/// the real user ID, with the invoking user added when run through `sudo`.
pub fn operator_name() -> String {
    if let Some(name) = system_user() {
        return name;
    }
    match environment_user() {
        Some(name) => format!("{name} (from the environment)"),
        None => "unknown".to_owned(),
    }
}

/// The workstation's host name.
pub fn workstation_name() -> String {
    let name = gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_owned();
    if name.is_empty() {
        "unknown".to_owned()
    } else {
        name
    }
}

/// The fallback: what the session environment claims.
fn environment_user() -> Option<String> {
    let var = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let user = var("USERNAME")
        .or_else(|| var("USER"))
        .or_else(|| var("LOGNAME"))?;
    Some(match var("USERDOMAIN") {
        Some(domain) if cfg!(windows) => format!("{domain}\\{user}"),
        _ => user,
    })
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn system_user() -> Option<String> {
    // EXTENDED_NAME_FORMAT::NameSamCompatible — `DOMAIN\user`.
    const NAME_SAM_COMPATIBLE: i32 = 2;
    let mut size: u32 = 256;
    // A second try with the size the first call asked for.
    for _ in 0..2 {
        let mut buffer = vec![0u16; size as usize];
        let ok = unsafe { GetUserNameExW(NAME_SAM_COMPATIBLE, buffer.as_mut_ptr(), &mut size) };
        if ok != 0 {
            let name = String::from_utf16_lossy(&buffer[..size as usize]);
            let name = name.trim_end_matches('\0').trim().to_owned();
            return (!name.is_empty()).then_some(name);
        }
        if size as usize <= buffer.len() {
            // Failed for another reason than the buffer: no second try.
            return None;
        }
    }
    None
}

#[cfg(windows)]
#[link(name = "secur32")]
unsafe extern "system" {
    /// Returns a `BOOLEAN`; on success `size` is the length without the NUL,
    /// on `ERROR_MORE_DATA` the size needed.
    fn GetUserNameExW(name_format: i32, name_buffer: *mut u16, size: *mut u32) -> u8;
}

// ---------------------------------------------------------------------------
// Linux, macOS
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn system_user() -> Option<String> {
    let uid = unsafe { libc::getuid() };
    let name = login_name(uid)?;
    // `sudo` makes the real user root; the user who ran it is the operator.
    // SUDO_UID is set by sudo itself, and only root could have set it
    // otherwise, so it is resolved through the password database as well.
    if uid == 0
        && let Some(by) = std::env::var("SUDO_UID")
            .ok()
            .and_then(|v| v.trim().parse::<libc::uid_t>().ok())
            .and_then(login_name)
    {
        return Some(format!("{name} (sudo by {by})"));
    }
    Some(name)
}

/// The password-database login name of `uid`.
#[cfg(unix)]
fn login_name(uid: libc::uid_t) -> Option<String> {
    let mut size = 1024usize;
    while size <= 1 << 20 {
        let mut buffer = vec![0 as libc::c_char; size];
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut entry, buffer.as_mut_ptr(), size, &mut found) };
        if rc == libc::ERANGE {
            size *= 2;
            continue;
        }
        if rc != 0 || found.is_null() || entry.pw_name.is_null() {
            return None;
        }
        // `pw_name` points into `buffer`, which is alive here.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) }
            .to_string_lossy()
            .trim()
            .to_owned();
        return (!name.is_empty()).then_some(name);
    }
    None
}

#[cfg(not(any(windows, unix)))]
fn system_user() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test runner is a logged-in process: the system knows its user,
    /// and the name does not come from the environment.
    #[test]
    fn the_system_names_the_user() {
        let name = system_user().expect("the system knows who runs the tests");
        assert!(!name.is_empty());
        assert!(!operator_name().contains("from the environment"));
        if cfg!(windows) {
            assert!(name.contains('\\'), "DOMAIN\\user expected, got {name}");
        }
    }

    #[test]
    fn the_workstation_has_a_name() {
        assert!(!workstation_name().is_empty());
    }
}
