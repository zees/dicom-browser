//! Folder naming for DICOM instances written to disk (plan-34).
//!
//! One implementation shared by the two places that lay files out on a
//! filesystem: the ZIP export ([`crate::ui::create_zip_tab`]) and the
//! filesystem backend's store path
//! ([`crate::backend::filesystem`]). They produced the same shape by
//! coincidence before; sharing the code is what keeps them from drifting.
//!
//! Folder names are **cosmetic**: the filesystem index is built by parsing each
//! file's contents, never by interpreting its path, so a sanitization collision
//! or a truncated component costs a confusing folder name and nothing more.

use crate::config::StoreLayout;

/// Longest a single path component may become. Three components plus a
/// 64-character SOP Instance UID plus a realistic root have to fit inside
/// [`MAX_STORE_PATH_LEN`], and series descriptions run long.
const MAX_COMPONENT_LEN: usize = 64;

/// Hex characters of identity digest appended by [`unique_component`].
/// 8 hex = 32 bits; across the studies and series of one patient a digest
/// collision is not a practical concern, where a *label* collision (same date
/// and description) very much is.
const DIGEST_LEN: usize = 8;

/// Longest full path we are willing to write. Windows' `MAX_PATH` is 260 and
/// the app does not opt into long paths; elsewhere the limit is the filesystem's
/// and 4096 is the common `PATH_MAX`.
#[cfg(windows)]
pub const MAX_STORE_PATH_LEN: usize = 260;
#[cfg(not(windows))]
pub const MAX_STORE_PATH_LEN: usize = 4096;

/// The DICOM values a folder name can be built from.
#[derive(Debug, Default, Clone, Copy)]
pub struct PathParts<'a> {
    pub patient_id: &'a str,
    pub patient_name: &'a str,
    pub study_date: &'a str,
    pub study_description: &'a str,
    pub study_uid: &'a str,
    pub modality: &'a str,
    pub series_description: &'a str,
    pub series_uid: &'a str,
}

/// Replace characters that are illegal in path components, trim trailing
/// dots/whitespace (Windows), and cap the length. Returns `_` for an otherwise
/// empty result.
/// Truncate to `max` **characters** on a char boundary, then re-trim: the cut
/// can expose a trailing dot or space, which Windows silently strips from a
/// directory name.
fn cap(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((byte_idx, _)) => s[..byte_idx].trim_end().trim_end_matches('.').trim_end(),
        None => s,
    }
}

pub fn sanitize(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if "\\/:*?\"<>|".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = mapped.trim().trim_end_matches('.').trim();
    let capped = cap(trimmed, MAX_COMPONENT_LEN);
    if capped.is_empty() {
        "_".to_owned()
    } else {
        capped.to_owned()
    }
}

/// FNV-1a, 64 bit, truncated to [`DIGEST_LEN`] hex characters.
///
/// Hand-rolled on purpose: `std`'s `DefaultHasher` explicitly does not
/// guarantee the same value across Rust releases, and a folder name must not
/// change when the toolchain does.
fn identity_digest(s: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")[..DIGEST_LEN].to_owned()
}

/// One folder component: a readable label, made unique by the identity it
/// belongs to.
///
/// A label does not identify anything — two studies of one patient can share a
/// date and description, and two series a modality and description, which would
/// otherwise merge two distinct objects into one folder. So a short digest of
/// `identity` (the level's UID, or the patient ID) is appended **unless the
/// sanitized label already contains `identity` verbatim**, which covers both
/// the empty-label case (where the UID *is* the fallback name) and an ID that
/// survived sanitization unchanged. Distinct identities therefore get distinct
/// folders, and the common readable case keeps its clean name.
fn unique_component(label: &str, identity: &str) -> String {
    let base = sanitize_or(label, identity);
    if identity.is_empty() || base.contains(identity) {
        return base;
    }
    // Reserve room for the separator and the digest inside the length cap.
    let head = cap(&base, MAX_COMPONENT_LEN - DIGEST_LEN - 1);
    format!("{head}_{}", identity_digest(identity))
}

/// Sanitize `label`, but fall back to `fallback` (e.g. a UID) when the label has
/// no meaningful content (empty, only separators, or only whitespace).
pub fn sanitize_or(label: &str, fallback: &str) -> String {
    let meaningful = label.chars().any(|c| c.is_alphanumeric());
    if meaningful {
        sanitize(label)
    } else {
        sanitize(fallback)
    }
}

/// Folder components for `layout`, outermost first. Empty for
/// [`StoreLayout::Flat`]. Never includes a file name.
pub fn relative_dirs(layout: StoreLayout, parts: &PathParts<'_>) -> Vec<String> {
    // The patient folder is keyed by PatientID, which normally survives into
    // the name verbatim, so it usually needs no digest; it gains one only if
    // sanitization or the length cap mangled the ID.
    let patient = || {
        let label = format!("{}_{}", parts.patient_id, parts.patient_name);
        if parts.patient_id.is_empty() {
            sanitize_or(&label, "patient")
        } else {
            unique_component(&label, parts.patient_id)
        }
    };
    match layout {
        StoreLayout::Flat => Vec::new(),
        StoreLayout::Patient => vec![patient()],
        StoreLayout::PatientStudySeries => vec![
            patient(),
            unique_component(
                &format!("{}_{}", parts.study_date, parts.study_description),
                parts.study_uid,
            ),
            unique_component(
                &format!("{}_{}", parts.modality, parts.series_description),
                parts.series_uid,
            ),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts() -> PathParts<'static> {
        PathParts {
            patient_id: "PAT001",
            patient_name: "Doe^John",
            study_date: "20260902",
            study_description: "Head",
            study_uid: "1.2.3.4",
            modality: "CT",
            series_description: "Axial",
            series_uid: "1.2.3.4.5",
        }
    }

    #[test]
    fn default_layout_is_hierarchical() {
        // Load-bearing: an existing connections.toml has no `store_layout`
        // field and must come out hierarchical (plan-34 §7.2).
        assert_eq!(StoreLayout::default(), StoreLayout::PatientStudySeries);
    }

    #[test]
    fn config_without_store_layout_deserializes_to_hierarchy() {
        let cfg: crate::config::FileSystemConfig =
            toml::from_str("address = \"/data\"\n").expect("parse");
        assert_eq!(cfg.store_layout, StoreLayout::PatientStudySeries);
    }

    #[test]
    fn layout_component_counts() {
        assert!(relative_dirs(StoreLayout::Flat, &parts()).is_empty());
        assert_eq!(relative_dirs(StoreLayout::Patient, &parts()).len(), 1);

        let dirs = relative_dirs(StoreLayout::PatientStudySeries, &parts());
        assert_eq!(dirs.len(), 3);
        // PatientID survives verbatim, so no digest is appended.
        assert_eq!(dirs[0], "PAT001_Doe^John");
        // Study and series carry a digest of their UID.
        assert!(dirs[1].starts_with("20260902_Head_"), "{}", dirs[1]);
        assert!(dirs[2].starts_with("CT_Axial_"), "{}", dirs[2]);
    }

    /// The bug this guards: two studies of one patient sharing a date and a
    /// description, and two series sharing a modality and a description, used
    /// to land in the same folder.
    #[test]
    fn same_label_different_uid_gets_a_different_folder() {
        let a = parts();
        let b = PathParts {
            study_uid: "1.2.3.9",
            series_uid: "1.2.3.9.5",
            ..parts()
        };
        let da = relative_dirs(StoreLayout::PatientStudySeries, &a);
        let db = relative_dirs(StoreLayout::PatientStudySeries, &b);

        assert_eq!(da[0], db[0], "same patient must share a folder");
        assert_ne!(da[1], db[1], "studies with equal labels must not collide");
        assert_ne!(da[2], db[2], "series with equal labels must not collide");
    }

    #[test]
    fn same_uid_always_gives_the_same_folder() {
        // Stability matters: a re-send must land on the existing folder, not
        // create a sibling.
        let first = relative_dirs(StoreLayout::PatientStudySeries, &parts());
        let again = relative_dirs(StoreLayout::PatientStudySeries, &parts());
        assert_eq!(first, again);
    }

    #[test]
    fn uid_fallback_needs_no_digest() {
        // With no label, the UID *is* the folder name and already identifies
        // the object — appending a digest of it would be noise.
        let p = PathParts {
            study_date: "",
            study_description: "",
            modality: "",
            series_description: "",
            ..parts()
        };
        let dirs = relative_dirs(StoreLayout::PatientStudySeries, &p);
        assert_eq!(dirs[1], "1.2.3.4");
        assert_eq!(dirs[2], "1.2.3.4.5");
    }

    #[test]
    fn patient_id_mangled_by_sanitizing_gets_a_digest() {
        // "PAT/01" and "PAT_01" both sanitize to "PAT_01" — distinct patients
        // that would otherwise share a folder.
        let a = PathParts {
            patient_id: "PAT/01",
            patient_name: "Doe",
            ..parts()
        };
        let b = PathParts {
            patient_id: "PAT_01",
            patient_name: "Doe",
            ..parts()
        };
        let da = relative_dirs(StoreLayout::Patient, &a);
        let db = relative_dirs(StoreLayout::Patient, &b);
        assert_ne!(da[0], db[0]);
        assert_eq!(db[0], "PAT_01_Doe", "an intact ID keeps its clean name");
    }

    #[test]
    fn digest_is_stable_and_bounded() {
        assert_eq!(identity_digest("1.2.3.4").len(), DIGEST_LEN);
        assert_eq!(identity_digest("1.2.3.4"), identity_digest("1.2.3.4"));
        assert_ne!(identity_digest("1.2.3.4"), identity_digest("1.2.3.5"));
        assert!(identity_digest("x").chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn illegal_characters_are_replaced() {
        assert_eq!(sanitize(r#"a\b/c:d*e?f"g<h>i|j"#), "a_b_c_d_e_f_g_h_i_j");
        assert_eq!(sanitize("tab\there"), "tab_here");
    }

    #[test]
    fn trailing_dots_and_spaces_are_trimmed() {
        assert_eq!(sanitize("name."), "name");
        assert_eq!(sanitize("name   "), "name");
        assert_eq!(sanitize("  name.  "), "name");
    }

    #[test]
    fn empty_and_separator_only_labels_fall_back() {
        assert_eq!(sanitize(""), "_");
        // `sanitize` maps each illegal character separately, so a
        // separator-only label survives as underscores rather than collapsing.
        // That is why every *directory* component goes through `sanitize_or`,
        // which rejects a label with no alphanumeric content and uses the UID.
        assert_eq!(sanitize("///"), "___");
        assert_eq!(sanitize_or("///", "1.2.3"), "1.2.3");
        assert_eq!(sanitize_or("", "1.2.3"), "1.2.3");
        assert_eq!(sanitize_or("_ ^ _", "1.2.3"), "1.2.3");
        assert_eq!(sanitize_or("Head", "1.2.3"), "Head");
    }

    #[test]
    fn empty_patient_falls_back_to_literal() {
        let p = PathParts {
            patient_id: "",
            patient_name: "",
            ..parts()
        };
        assert_eq!(relative_dirs(StoreLayout::Patient, &p), vec!["patient"]);
    }

    #[test]
    fn long_components_are_capped_without_breaking_utf8() {
        let long = "Ä".repeat(200);
        let out = sanitize(&long);
        assert_eq!(out.chars().count(), MAX_COMPONENT_LEN);
        assert!(out.is_char_boundary(out.len()));

        let p = PathParts {
            series_description: &long,
            ..parts()
        };
        let dirs = relative_dirs(StoreLayout::PatientStudySeries, &p);
        // Still capped once the digest is appended — and the digest survives,
        // because it is what keeps the folder unique.
        assert!(dirs[2].chars().count() <= MAX_COMPONENT_LEN, "{}", dirs[2]);
        assert!(dirs[2].ends_with(&identity_digest(p.series_uid)));
    }

    #[test]
    fn truncation_does_not_leave_a_trailing_dot() {
        // Cut lands exactly on the dot at index 64.
        let s = format!("{}.tail", "x".repeat(MAX_COMPONENT_LEN));
        assert_eq!(sanitize(&s), "x".repeat(MAX_COMPONENT_LEN));
    }
}
