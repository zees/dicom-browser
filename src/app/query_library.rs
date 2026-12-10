//! The query library on disk (plan-83 §7.2): `config_dir()/queries/`, one
//! `<slug>.json` query document per query, so they diff, sync and can be
//! copied by hand. Small local files, read and written on the spot.

use std::path::{Path, PathBuf};

use log::{info, warn};

use crate::dicomhelper::qr_keys::{StoredQuery, parse_query};
use crate::ui::query_tab::LibraryEntry;

pub(super) fn library_dir() -> PathBuf {
    crate::config::config_dir().join("queries")
}

/// The library's queries by name. A file that does not read is listed by its
/// file name, so it can still be deleted.
pub(super) fn scan(dir: &Path) -> Vec<LibraryEntry> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<LibraryEntry> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        })
        .map(|path| {
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            match std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|t| parse_query(&t))
            {
                Ok((q, _)) => LibraryEntry {
                    name: if q.name.is_empty() { stem } else { q.name },
                    description: q.description,
                    path,
                },
                Err(e) => {
                    warn!("query library: {} does not read: {e}", path.display());
                    LibraryEntry {
                        name: format!("{stem} (unreadable)"),
                        description: e,
                        path,
                    }
                }
            }
        })
        .collect();
    entries.sort_by_key(|e| e.name.to_lowercase());
    entries
}

/// Read a query document, or a `.dcm` identifier (which loads as a bare
/// Study Root query).
pub(super) fn read(path: &Path) -> Result<(StoredQuery, Vec<String>), String> {
    let is_dcm = path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("dcm"));
    if is_dcm {
        let file = dicom_object::open_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let identifier = crate::dicomhelper::qr_keys::identifier_from_file(file);
        let level = identifier
            .get(dicom_dictionary_std::tags::QUERY_RETRIEVE_LEVEL)
            .and_then(|e| e.to_str().ok())
            .and_then(|s| crate::dicomhelper::qr_keys::QrLevel::from_code(&s))
            .filter(|l| *l != crate::dicomhelper::qr_keys::QrLevel::Patient)
            .unwrap_or(crate::dicomhelper::qr_keys::QrLevel::Study);
        let mut q = StoredQuery::new(
            crate::dicomhelper::qr_keys::InfoModel::StudyRoot,
            level,
            identifier,
        );
        q.name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Ok((q, Vec::new()));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_query(&text)
}

/// Write `query` to `path`, through a temporary file so a failed write
/// never leaves half a query behind.
pub(super) fn write(path: &Path, query: &StoredQuery) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, query.to_json()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })?;
    info!("query saved to {}", path.display());
    Ok(())
}

/// A new library file for a query named `name`: its slug, numbered when the
/// slug is taken.
pub(super) fn new_path(dir: &Path, name: &str) -> PathBuf {
    let slug = slug(name);
    let mut path = dir.join(format!("{slug}.json"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{slug}-{n}.json"));
        n += 1;
    }
    path
}

/// Lower-case letters, digits and single dashes; `query` when nothing is
/// left.
pub(super) fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "query".to_owned()
    } else {
        out.chars().take(64).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dicomhelper::qr_keys::{InfoModel, QrLevel, TemplateKind, template};

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dcmb-queries-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn slugs_are_file_names() {
        assert_eq!(
            slug("Night shift CTs, broken level!"),
            "night-shift-cts-broken-level"
        );
        assert_eq!(slug("  ***  "), "query");
        assert_eq!(slug("Müller"), "m-ller");
    }

    #[test]
    fn saved_queries_are_listed_by_name_and_read_back() {
        let dir = temp_dir();
        let id = template(
            InfoModel::StudyRoot,
            QrLevel::Series,
            TemplateKind::Required,
            None,
        )
        .unwrap();
        let mut q = StoredQuery::new(InfoModel::StudyRoot, QrLevel::Series, id);
        q.name = "b series".to_owned();
        let first = new_path(&dir, &q.name);
        write(&first, &q).unwrap();
        let second = new_path(&dir, &q.name);
        assert_ne!(first, second, "a taken slug is numbered");
        q.name = "A study".to_owned();
        write(&second, &q).unwrap();
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();

        let names: Vec<String> = scan(&dir).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["A study", "b series", "broken (unreadable)"]);
        let (back, warnings) = read(&first).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(back.name, "b series");
        assert_eq!(back.level, QrLevel::Series);
        assert!(!dir.join("b-series.json.part").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_dcm_identifier_reads_as_a_query() {
        let dir = temp_dir();
        let id = template(
            InfoModel::StudyRoot,
            QrLevel::Image,
            TemplateKind::Minimal,
            None,
        )
        .unwrap();
        let path = dir.join("find.dcm");
        crate::dicomhelper::qr_keys::identifier_file(InfoModel::StudyRoot, &id)
            .unwrap()
            .write_to_file(&path)
            .unwrap();
        let (q, _) = read(&path).unwrap();
        assert_eq!(q.level, QrLevel::Image);
        assert_eq!(q.name, "find");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
