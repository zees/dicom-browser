//! Consistent UID replacement (plan-33 §4).
//!
//! The hard requirement is that references survive: an RTSTRUCT's
//! `ReferencedSOPInstanceUID`, a REG's `FrameOfReferenceUID` and a KOS's
//! evidence sequence must all land on the same new UIDs as the objects they
//! point at. One [`UidMapper`] is shared by every instance of a job — behind a
//! mutex, because the worker anonymizes in parallel — so a source UID seen in
//! two different objects maps to one replacement.
//!
//! # Derivation
//!
//! ```text
//! new = "2.25." + u128_be(sha256(seed || 0x00 || original)[..16])
//! ```
//!
//! `2.25.` is the UUID-derived root of PS3.5 §B.2, which needs no registration.
//! Deriving rather than drawing at random buys two things: anonymizing a
//! follow-up study months later with the same seed yields the same UIDs, so the
//! two link up, and a whole job is reproducible from its seed.
//!
//! The seed is therefore **re-identification material** whenever the originals
//! are also to hand — treat a saved seed like the UID map itself.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use dicom_core::Tag;
use sha2::{Digest, Sha256};

use super::UidSource;
use dicom_dictionary_std::tags;

/// UIDs under the DICOM-defined root are assigned by the standard — SOP
/// classes, transfer syntaxes, coding schemes, well-known instances. Remapping
/// one would make the object unreadable, not anonymous.
const DICOM_ROOT: &str = "1.2.840.10008.";

/// The UUID-derived root of PS3.5 §B.2.
const UUID_ROOT: &str = "2.25.";

/// A UID must fit 64 characters (PS3.5 §9.1); `2.25.` plus a 39-digit u128 is
/// 44, so the derivation always fits, but a collision suffix must not push it
/// over.
const MAX_UID_LEN: usize = 64;

/// Attributes whose UID value must never be remapped even though their VR is
/// `UI`. Rule 1 (the DICOM root) already covers the standard values; this list
/// is what protects *private* SOP class UIDs, which do not sit under that root.
const NEVER_MAPPED: [Tag; 5] = [
    tags::SOP_CLASS_UID,                    // SOPClassUID
    tags::MEDIA_STORAGE_SOP_CLASS_UID,      // MediaStorageSOPClassUID
    tags::TRANSFER_SYNTAX_UID,              // TransferSyntaxUID
    tags::IMPLEMENTATION_CLASS_UID,         // ImplementationClassUID
    tags::REFERENCED_SOP_CLASS_UID_IN_FILE, // ReferencedSOPClassUIDInFile
];

/// Whether a `UI` value at `tag` should be replaced.
pub fn is_mappable(tag: Tag, value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && !value.starts_with(DICOM_ROOT) && !NEVER_MAPPED.contains(&tag)
}

/// The job-wide UID map.
#[derive(Debug)]
pub struct UidMapper {
    seed: String,
    state: Mutex<MapperState>,
}

#[derive(Debug, Default)]
struct MapperState {
    map: HashMap<String, String>,
    /// The replacements handed out so far, so a collision is detected without
    /// scanning the map.
    assigned: HashSet<String>,
}

impl UidMapper {
    pub fn new(seed: impl Into<String>) -> Self {
        Self {
            seed: seed.into(),
            state: Mutex::new(MapperState::default()),
        }
    }

    /// A mapper with a fresh random seed, for a job that did not specify one.
    pub fn random_seed() -> Self {
        Self::new(uuid::Uuid::new_v4().to_string())
    }

    pub fn seed(&self) -> &str {
        &self.seed
    }

    /// Every mapping made so far, sorted by original — for the optional
    /// "Save UID map…" export. This is re-identification material.
    pub fn mappings(&self) -> Vec<(String, String)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<(String, String)> = state
            .map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.sort();
        out
    }

    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl UidSource for UidMapper {
    fn map_uid(&self, original: &str) -> String {
        let original = original.trim();
        // A poisoned mutex must not abort a job midway through a data set: the
        // map is plain data, and a panic in another thread leaves it consistent.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = state.map.get(original) {
            return existing.clone();
        }
        // Already a replacement this mapper issued: mapping it again must be a
        // no-op. An attribute the profile table marks `U` is mapped by the
        // profile stage and then seen again by the UID sweep, while one the
        // table does not list is only seen by the sweep. Without this, the same
        // source UID would come out of those two paths with different values
        // and every reference between them would break.
        if state.assigned.contains(original) {
            return original.to_owned();
        }
        // At 128 bits a collision is not expected to occur; the counter is here
        // so that if one ever does, two different originals cannot silently
        // become the same UID.
        let mut counter: u32 = 0;
        let candidate = loop {
            let candidate = derive(&self.seed, original, counter);
            if !state.assigned.contains(&candidate) {
                break candidate;
            }
            log::warn!("UID collision deriving a replacement; retrying (attempt {counter})");
            counter += 1;
        };
        state.assigned.insert(candidate.clone());
        state.map.insert(original.to_owned(), candidate.clone());
        candidate
    }
}

/// `2.25.` + the first 16 bytes of `sha256(seed || 0x00 || original)` read as a
/// big-endian u128. `counter` is folded in only when re-deriving after a
/// collision, so the common case is stable across runs.
fn derive(seed: &str, original: &str, counter: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update([0u8]);
    hasher.update(original.as_bytes());
    if counter > 0 {
        hasher.update([0u8]);
        hasher.update(counter.to_be_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    let uid = format!("{UUID_ROOT}{}", u128::from_be_bytes(bytes));
    debug_assert!(uid.len() <= MAX_UID_LEN, "derived UID too long: {uid}");
    uid
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";

    #[test]
    fn derived_uids_are_well_formed() {
        let mapper = UidMapper::new("seed");
        for original in ["1.2.3.4", "1.3.6.1.4.1.9590.100.1.2.400", "9.9"] {
            let uid = mapper.map_uid(original);
            assert!(uid.starts_with(UUID_ROOT), "{uid} is not UUID-rooted");
            assert!(uid.len() <= MAX_UID_LEN, "{uid} is too long");
            assert!(
                uid.chars().all(|c| c.is_ascii_digit() || c == '.'),
                "{uid} has characters a UI may not hold"
            );
            assert!(!uid.ends_with('.'));
        }
    }

    /// Test 8 — same seed ⇒ same output; different seed ⇒ different.
    #[test]
    fn uid_determinism() {
        let a = UidMapper::new("seed-one");
        let b = UidMapper::new("seed-one");
        let c = UidMapper::new("seed-two");

        assert_eq!(a.map_uid("1.2.3.4"), b.map_uid("1.2.3.4"));
        assert_ne!(a.map_uid("1.2.3.4"), c.map_uid("1.2.3.4"));
        // …and a mapper is stable when asked twice.
        assert_eq!(a.map_uid("1.2.3.4"), a.map_uid("1.2.3.4"));
        // Different originals under one seed do not collide.
        assert_ne!(a.map_uid("1.2.3.4"), a.map_uid("1.2.3.5"));
    }

    #[test]
    fn mapping_is_one_to_one() {
        let mapper = UidMapper::new("seed");
        let originals: Vec<String> = (0..500).map(|i| format!("1.2.3.{i}")).collect();
        let mapped: HashSet<String> = originals.iter().map(|u| mapper.map_uid(u)).collect();
        assert_eq!(mapped.len(), originals.len(), "two originals shared a UID");
        assert_eq!(mapper.len(), originals.len());
    }

    /// Test 7 — the exclusions, at the level of the rule itself.
    #[test]
    fn uid_exclusions() {
        // Anything under the DICOM root: SOP classes, transfer syntaxes, …
        assert!(!is_mappable(tags::REFERENCED_SOP_INSTANCE_UID, SOP_CT));
        assert!(!is_mappable(
            tags::REFERENCED_SOP_CLASS_UID,
            "1.2.840.10008.1.2.1"
        ));
        // The deny list, which is what protects *private* SOP class UIDs — they
        // do not sit under the DICOM root, so rule 1 would let them through.
        assert!(!is_mappable(tags::SOP_CLASS_UID, "1.3.6.1.4.1.5962.99"));
        assert!(!is_mappable(
            tags::MEDIA_STORAGE_SOP_CLASS_UID,
            "1.3.6.1.4.1.5962.99"
        ));
        assert!(!is_mappable(
            tags::TRANSFER_SYNTAX_UID,
            "1.3.6.1.4.1.5962.99"
        ));
        assert!(!is_mappable(
            tags::IMPLEMENTATION_CLASS_UID,
            "1.3.6.1.4.1.5962.99"
        ));
        assert!(!is_mappable(
            tags::REFERENCED_SOP_CLASS_UID_IN_FILE,
            "1.3.6.1.4.1.5962.99"
        ));
        // Empty values have nothing to map.
        assert!(!is_mappable(tags::SOP_INSTANCE_UID, "   "));
        // Anything else is fair game.
        assert!(is_mappable(tags::SOP_INSTANCE_UID, "1.2.3.4"));
        assert!(is_mappable(
            tags::STUDY_INSTANCE_UID,
            "1.3.6.1.4.1.9590.100"
        ));
        // A SOP *Instance* UID that happens to sit under the DICOM root is a
        // well-known instance and is still left alone.
        assert!(!is_mappable(tags::SOP_INSTANCE_UID, "1.2.840.10008.1.1"));
    }

    #[test]
    fn seed_round_trips_and_random_seeds_differ() {
        assert_eq!(UidMapper::new("abc").seed(), "abc");
        assert_ne!(
            UidMapper::random_seed().map_uid("1.2.3"),
            UidMapper::random_seed().map_uid("1.2.3")
        );
    }

    #[test]
    fn export_lists_every_mapping_sorted() {
        let mapper = UidMapper::new("seed");
        let a = mapper.map_uid("1.2.3.2");
        let b = mapper.map_uid("1.2.3.1");
        let export = mapper.mappings();
        assert_eq!(
            export,
            vec![("1.2.3.1".to_owned(), b), ("1.2.3.2".to_owned(), a),]
        );
    }
}
