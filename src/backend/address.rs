// ---------------------------------------------------------------------------
// Address parsing helper
// ---------------------------------------------------------------------------

use std::path::{Path, PathBuf};

use crate::config::{Connection, DicomWebConfig, DimseConfig, FileSystemConfig};

#[derive(Debug, Clone, PartialEq)]
pub enum AddressKind {
    Dimse,      // AET@host:port
    DICOMweb,   // http(s)://...
    FileSystem, // /path/...  or  C:\...
}

pub fn classify_address(addr: &str) -> AddressKind {
    let addr = addr.trim();
    if addr.starts_with("http://") || addr.starts_with("https://") {
        AddressKind::DICOMweb
    } else if addr.starts_with("dimse://") || addr.starts_with("dimses://") || addr.contains('@') {
        AddressKind::Dimse
    } else {
        AddressKind::FileSystem
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NavigationTarget {
    BrowseRoot,
    BrowseStudy {
        study_instance_uid: String,
    },
    BrowseSeries {
        study_instance_uid: String,
        series_instance_uid: String,
    },
    ViewInstance {
        study_instance_uid: String,
        series_instance_uid: String,
        sop_instance_uid: String,
    },
    LocalBrowse {
        path: PathBuf,
    },
    LocalInstance {
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub struct ResolvedAddress {
    /// Fully-populated connection config for the backend.
    /// For ad-hoc addresses not in the saved list, defaults are filled in.
    pub connection: Connection,
    pub target: NavigationTarget,
}

pub fn looks_like_address_input(input: &str) -> bool {
    let value = input.trim();
    if value.is_empty() {
        return false;
    }

    if value.starts_with("http://")
        || value.starts_with("https://")
        || value.starts_with("dimse://")
        || value.starts_with("dimses://")
    {
        return true;
    }

    if value.contains('@') && value.contains(':') {
        return true;
    }

    // Windows drive path (C:\...)
    if value.len() > 2 {
        let bytes = value.as_bytes();
        if bytes[1] == b':' && (bytes[0] as char).is_ascii_alphabetic() {
            return true;
        }
    }

    value.starts_with("\\\\") || value.starts_with('\\') || value.starts_with('/')
}

/// Why `input` must not be connected to, or `None` when it may be.
///
/// Anything not recognisably a server address falls back to a filesystem path,
/// and a path that does not exist roots the filesystem backend at its parent.
/// For a bare name like `localhost:104` that parent is empty, i.e. the working
/// directory — `/` for a macOS app bundle — so the backend would index the
/// whole disk.
pub fn address_problem(input: &str) -> Option<String> {
    let addr = input.trim();
    if classify_address(addr) != AddressKind::FileSystem || addr.starts_with("dicomfile://") {
        return None;
    }
    if is_host_port(addr) {
        return Some(format!(
            "'{addr}' has no AE title — use AET@{addr} (e.g. ANY-SCP@{addr})"
        ));
    }
    if !Path::new(addr).exists() {
        return Some(format!("Path not found: {addr}"));
    }
    None
}

/// `host:port` with a numeric port, as opposed to a path. A one-letter host is
/// a Windows drive (`C:` …), never a host.
fn is_host_port(addr: &str) -> bool {
    let Some((host, port)) = addr.rsplit_once(':') else {
        return false;
    };
    host.len() > 1
        && !host.contains(['/', '\\'])
        && (1..=5).contains(&port.len())
        && port.bytes().all(|b| b.is_ascii_digit())
}

/// Build a default `Connection` for an ad-hoc address string (no saved config).
pub fn default_connection_for_address(addr: &str) -> Connection {
    let addr = addr.trim().to_owned();
    let mut connection = match classify_address(&addr) {
        AddressKind::Dimse => {
            let (base, use_tls) = if let Some(stripped) = addr.strip_prefix("dimses://") {
                (stripped.trim_end_matches('/').to_owned(), true)
            } else if let Some(stripped) = addr.strip_prefix("dimse://") {
                (stripped.trim_end_matches('/').to_owned(), false)
            } else {
                (addr, false)
            };
            let mut cfg = DimseConfig::new(base);
            cfg.use_tls = use_tls;
            Connection::Dimse(cfg)
        }
        AddressKind::DICOMweb => Connection::DicomWeb(DicomWebConfig::new(addr)),
        AddressKind::FileSystem => Connection::FileSystem(FileSystemConfig::new(addr)),
    };
    connection.ensure_name();
    connection
}

/// Resolve an address string into a `ResolvedAddress`.
///
/// `saved` is searched first: if an entry whose `address()` matches the base
/// portion of `input` is found, its full config (including expert settings) is
/// used.  Otherwise a default config for the detected type is created.
pub fn resolve_address(input: &str, saved: &[Connection]) -> ResolvedAddress {
    let addr = input.trim();
    let mut resolved = match classify_address(addr) {
        AddressKind::DICOMweb => resolve_dicomweb(addr, saved),
        AddressKind::Dimse => resolve_dimse(addr, saved),
        AddressKind::FileSystem if addr.starts_with("dicomfile://") => {
            resolve_dicomfile(addr, saved)
        }
        AddressKind::FileSystem => resolve_filesystem(addr, saved),
    };
    // Connection names are mandatory (tab labels); ad-hoc addresses get one
    // derived from the address.
    resolved.connection.ensure_name();
    resolved
}

fn resolve_dicomweb(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let (base, nav_path) = split_base_and_navigation(addr);
    let connection = saved
        .iter()
        .find(|c| c.address() == base)
        .cloned()
        .unwrap_or_else(|| Connection::DicomWeb(DicomWebConfig::new(base)));
    ResolvedAddress {
        connection,
        target: parse_remote_navigation(nav_path),
    }
}

fn resolve_dimse(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let use_tls = addr.starts_with("dimses://");
    let stripped = addr
        .strip_prefix("dimse://")
        .or_else(|| addr.strip_prefix("dimses://"))
        .unwrap_or(addr)
        .trim_end_matches('/');
    let (base, nav_path) = split_base_and_navigation(stripped);
    let connection = saved
        .iter()
        .find(|c| c.address() == base)
        .cloned()
        .map(|mut c| {
            if use_tls && let Connection::Dimse(cfg) = &mut c {
                cfg.use_tls = true;
            }
            c
        })
        .unwrap_or_else(|| {
            let mut cfg = DimseConfig::new(base);
            cfg.use_tls = use_tls;
            Connection::Dimse(cfg)
        });
    ResolvedAddress {
        connection,
        target: parse_remote_navigation(nav_path),
    }
}

fn resolve_dicomfile(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let stripped = addr.strip_prefix("dicomfile://").unwrap_or(addr);
    let (base, nav_path) = split_base_and_navigation(stripped);
    let connection = saved
        .iter()
        .find(|c| c.address() == base)
        .cloned()
        .unwrap_or_else(|| Connection::FileSystem(FileSystemConfig::new(base)));
    ResolvedAddress {
        connection,
        target: parse_remote_navigation(nav_path),
    }
}

fn resolve_filesystem(addr: &str, saved: &[Connection]) -> ResolvedAddress {
    let path = PathBuf::from(addr);
    let is_dir = path.is_dir();
    let is_file = path.is_file();
    let slash_terminated = addr.ends_with('\\') || addr.ends_with('/');

    if is_dir || (!is_file && slash_terminated) {
        let base = path.to_string_lossy().into_owned();
        let connection = saved
            .iter()
            .find(|c| c.address() == base)
            .cloned()
            .unwrap_or_else(|| Connection::FileSystem(FileSystemConfig::new(base)));
        ResolvedAddress {
            connection,
            target: NavigationTarget::LocalBrowse { path },
        }
    } else {
        // A bare file name has an empty parent; never root the backend at "".
        let root = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| {
                std::path::absolute(&path)
                    .ok()?
                    .parent()
                    .map(Path::to_path_buf)
            })
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| addr.to_owned());
        let connection = saved
            .iter()
            .find(|c| c.address() == root)
            .cloned()
            .unwrap_or_else(|| Connection::FileSystem(FileSystemConfig::new(root)));
        ResolvedAddress {
            connection,
            target: NavigationTarget::LocalInstance { path },
        }
    }
}

fn split_base_and_navigation(input: &str) -> (String, &str) {
    if let Some(idx) = find_navigation_index(input) {
        let base = input[..idx].trim_end_matches('/').to_owned();
        (base, &input[idx..])
    } else {
        (input.trim_end_matches('/').to_owned(), "")
    }
}

fn find_navigation_index(input: &str) -> Option<usize> {
    let lower = input.to_ascii_lowercase();
    let candidates = ["/study/", "/studies/", "/study", "/studies"];
    candidates
        .into_iter()
        .filter_map(|needle| lower.find(needle))
        .min()
}

fn parse_remote_navigation(path: &str) -> NavigationTarget {
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();

    if segments.is_empty() {
        return NavigationTarget::BrowseRoot;
    }

    let Some(study_idx) = segments
        .iter()
        .position(|s| s.eq_ignore_ascii_case("study") || s.eq_ignore_ascii_case("studies"))
    else {
        return NavigationTarget::BrowseRoot;
    };

    let Some(study_uid) = segments.get(study_idx + 1).copied() else {
        return NavigationTarget::BrowseRoot;
    };

    if study_uid.is_empty() {
        return NavigationTarget::BrowseRoot;
    }

    let Some(series_marker) = segments.get(study_idx + 2).copied() else {
        return NavigationTarget::BrowseStudy {
            study_instance_uid: study_uid.to_owned(),
        };
    };

    if !series_marker.eq_ignore_ascii_case("series") {
        return NavigationTarget::BrowseStudy {
            study_instance_uid: study_uid.to_owned(),
        };
    }

    let Some(series_uid) = segments.get(study_idx + 3).copied() else {
        return NavigationTarget::BrowseStudy {
            study_instance_uid: study_uid.to_owned(),
        };
    };

    let Some(instance_marker) = segments.get(study_idx + 4).copied() else {
        return NavigationTarget::BrowseSeries {
            study_instance_uid: study_uid.to_owned(),
            series_instance_uid: series_uid.to_owned(),
        };
    };

    if !instance_marker.eq_ignore_ascii_case("instance") {
        return NavigationTarget::BrowseSeries {
            study_instance_uid: study_uid.to_owned(),
            series_instance_uid: series_uid.to_owned(),
        };
    }

    let Some(sop_uid) = segments.get(study_idx + 5).copied() else {
        return NavigationTarget::BrowseSeries {
            study_instance_uid: study_uid.to_owned(),
            series_instance_uid: series_uid.to_owned(),
        };
    };

    NavigationTarget::ViewInstance {
        study_instance_uid: study_uid.to_owned(),
        series_instance_uid: series_uid.to_owned(),
        sop_instance_uid: sop_uid.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_without_ae_title_is_rejected() {
        for addr in [
            "localhost:104",
            "10.20.38.200:104",
            " pacs.example.org:11112 ",
            "[::1]:104",
        ] {
            let problem = address_problem(addr).unwrap_or_default();
            assert!(problem.contains("no AE title"), "{addr}: {problem:?}");
        }
    }

    #[test]
    fn server_addresses_pass() {
        for addr in [
            "PROXY@localhost:104",
            "dimse://10.20.38.200:104",
            "https://pacs.example.org/dicomweb",
        ] {
            assert_eq!(address_problem(addr), None, "{addr}");
        }
    }

    #[test]
    fn missing_path_is_rejected_existing_one_passes() {
        let dir = std::env::temp_dir();
        assert_eq!(address_problem(&dir.to_string_lossy()), None);
        let missing = dir.join("dicom-browser-surely-missing-7f3a");
        assert!(address_problem(&missing.to_string_lossy()).is_some());
    }

    #[test]
    fn drive_letter_is_not_host_port() {
        assert!(!is_host_port("C:104"));
        assert!(!is_host_port(r"C:\data"));
        assert!(!is_host_port("/srv/a:104/b"));
    }

    #[test]
    fn bare_file_name_never_gets_an_empty_root() {
        let resolved = resolve_address("no-such-file.dcm", &[]);
        assert!(!resolved.connection.address().is_empty());
    }
}
