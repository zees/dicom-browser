//! Private attribute removal (plan-33 §8 step 2).
//!
//! Private attributes are the largest uncontrolled surface in a DICOM object:
//! a vendor may put anything in them, including the patient's name, and no
//! dictionary can promise otherwise. The Basic Profile removes them all.
//!
//! # Blocks
//!
//! A private data element `(gggg,bbee)` belongs to the block `bb` of odd group
//! `gggg`, and that block is owned by the Private Creator element `(gggg,00bb)`
//! whose value names the vendor. Removing a block therefore also means removing
//! its creator — a creator left behind declares a block that no longer exists.
//!
//! # Retain Safe Private
//!
//! PS3.15 Table E.3.10-1 lists the private attributes known to carry no
//! identifying information (b-values, table speed, SUV factors …). They are
//! keyed by group + low-byte offset + Private Creator, because the block byte
//! is assigned per data set. The table is generated into `safe_private.csv`
//! alongside the profile table.
//!
//! Anything not on that list is removed, so a vendor block this build has never
//! heard of is dropped rather than kept.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use dicom_core::Tag;

use super::config::PrivateMode;

const SAFE_CSV: &str = include_str!("safe_private.csv");

/// Groups that are reserved by PS3.5 §7.1 and are *not* private data elements
/// even though their number is odd. They are left to the profile table.
const RESERVED_ODD_GROUPS: [u16; 5] = [0x0001, 0x0003, 0x0005, 0x0007, 0xFFFF];

/// True for an odd group that really is a private group.
pub fn is_private_group(group: u16) -> bool {
    group % 2 == 1 && !RESERVED_ODD_GROUPS.contains(&group)
}

/// True when `tag` is a Private Creator element `(gggg,00bb)`, `bb` in
/// `10..=FF`. Offsets `00..=0F` are reserved and never name a block.
pub fn is_private_creator(tag: Tag) -> bool {
    is_private_group(tag.group()) && (0x0010..=0x00FF).contains(&tag.element())
}

/// The block byte of a private data element `(gggg,bbee)`.
pub fn block_of(tag: Tag) -> u8 {
    (tag.element() >> 8) as u8
}

/// The tag of the Private Creator that owns `tag`'s block.
pub fn creator_tag(tag: Tag) -> Tag {
    // Same rule as `private_attributes::private_creator_tag`, restated here so
    // the removal logic does not depend on the display dictionary being loaded.
    Tag(tag.group(), tag.element() >> 8)
}

// ---------------------------------------------------------------------------
// The safe list
// ---------------------------------------------------------------------------

/// Table E.3.10-1, keyed by `(group, offset, creator)`.
#[derive(Debug, Default)]
pub struct SafePrivateList {
    entries: HashSet<(u16, u8, String)>,
    creators: HashSet<String>,
}

impl SafePrivateList {
    pub fn shipped() -> &'static Self {
        static LIST: OnceLock<SafePrivateList> = OnceLock::new();
        LIST.get_or_init(|| Self::parse(SAFE_CSV))
    }

    fn parse(csv: &str) -> Self {
        let mut list = Self::default();
        for raw in csv.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("group;") {
                continue;
            }
            let fields: Vec<&str> = line.split(';').collect();
            if fields.len() < 3 {
                log::warn!("safe_private.csv: skipping malformed row {line:?}");
                continue;
            }
            let (Ok(group), Ok(offset)) = (
                u16::from_str_radix(fields[0].trim(), 16),
                u8::from_str_radix(fields[1].trim(), 16),
            ) else {
                log::warn!("safe_private.csv: skipping unparsable key in {line:?}");
                continue;
            };
            let creator = fields[2].trim().to_owned();
            list.creators.insert(creator.clone());
            list.entries.insert((group, offset, creator));
        }
        list
    }

    /// Is `tag`, owned by `creator`, on the safe list?
    pub fn is_safe(&self, tag: Tag, creator: &str) -> bool {
        let offset = (tag.element() & 0x00FF) as u8;
        self.entries
            .contains(&(tag.group(), offset, creator.trim().to_owned()))
    }

    /// Does any safe entry belong to `creator`? Used to keep a creator element
    /// whose block still has safe members.
    pub fn knows_creator(&self, creator: &str) -> bool {
        self.creators.contains(creator.trim())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Decisions
// ---------------------------------------------------------------------------

/// The Private Creator values declared in one data set, by `(group, block)`.
///
/// Must be collected *before* anything is removed: once a creator element is
/// gone, the elements of its block can no longer be attributed to a vendor, and
/// an unattributable private element is exactly the kind that must not be kept.
pub type CreatorMap = HashMap<(u16, u8), String>;

/// Whether one private element survives.
pub fn keep_private(
    tag: Tag,
    mode: PrivateMode,
    creators: &CreatorMap,
    safe: &SafePrivateList,
) -> bool {
    match mode {
        PrivateMode::Retain => true,
        PrivateMode::RemoveAll => false,
        PrivateMode::RetainSafe => {
            if is_private_creator(tag) {
                // Keep a creator only while its block still has a safe member;
                // `retained_blocks` decides that and passes creators through
                // this function only when it does.
                let block = (tag.element() & 0x00FF) as u8;
                return creators
                    .get(&(tag.group(), block))
                    .is_some_and(|creator| safe.knows_creator(creator));
            }
            match creators.get(&(tag.group(), block_of(tag))) {
                Some(creator) => safe.is_safe(tag, creator),
                // No creator element means the block is unattributable: there
                // is no way to know whose data this is, so it goes.
                None => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creators() -> CreatorMap {
        let mut map = CreatorMap::new();
        map.insert((0x0019, 0x10), "SIEMENS MR HEADER".to_owned());
        map.insert((0x0029, 0x10), "SIEMENS CSA HEADER".to_owned());
        map
    }

    #[test]
    fn private_groups_exclude_the_reserved_ones() {
        assert!(is_private_group(0x0009));
        assert!(is_private_group(0x0019));
        assert!(is_private_group(0x7053));
        // Even groups are never private.
        assert!(!is_private_group(0x0008));
        assert!(!is_private_group(0x0010));
        // Reserved odd groups are not private data elements.
        for group in RESERVED_ODD_GROUPS {
            assert!(!is_private_group(group), "{group:04X} should be reserved");
        }
    }

    #[test]
    fn creator_elements_are_recognized() {
        assert!(is_private_creator(Tag(0x0019, 0x0010)));
        assert!(is_private_creator(Tag(0x0019, 0x00FF)));
        // Offsets 00..0F are reserved and never name a block.
        assert!(!is_private_creator(Tag(0x0019, 0x000F)));
        // A data element in block 10, not the creator.
        assert!(!is_private_creator(Tag(0x0019, 0x100C)));
        assert!(!is_private_creator(Tag(0x0008, 0x0010)));
    }

    #[test]
    fn block_and_creator_tags() {
        assert_eq!(block_of(Tag(0x0019, 0x100C)), 0x10);
        assert_eq!(block_of(Tag(0x0019, 0x420C)), 0x42);
        assert_eq!(creator_tag(Tag(0x0019, 0x100C)), Tag(0x0019, 0x0010));
        assert_eq!(creator_tag(Tag(0x0019, 0x420C)), Tag(0x0019, 0x0042));
    }

    #[test]
    fn safe_list_loads() {
        let safe = SafePrivateList::shipped();
        assert!(
            safe.len() > 300,
            "expected the full Table E.3.10-1, got {} rows",
            safe.len()
        );
        // A row that is in the table.
        assert!(safe.is_safe(Tag(0x0019, 0x100C), "SIEMENS MR HEADER"));
        // The same offset under a different block byte is the same entry.
        assert!(safe.is_safe(Tag(0x0019, 0x420C), "SIEMENS MR HEADER"));
        // Right offset, wrong vendor.
        assert!(!safe.is_safe(Tag(0x0019, 0x100C), "ACME PRIVATE"));
        // Right vendor, offset that is not listed.
        assert!(!safe.is_safe(Tag(0x0019, 0x10FE), "SIEMENS MR HEADER"));
        assert!(safe.knows_creator("SIEMENS MR HEADER"));
        assert!(!safe.knows_creator("ACME PRIVATE"));
    }

    #[test]
    fn modes_decide_correctly() {
        let safe = SafePrivateList::shipped();
        let creators = creators();
        let listed = Tag(0x0019, 0x100C); // SIEMENS MR HEADER, B Value
        let unlisted = Tag(0x0029, 0x1010); // SIEMENS CSA HEADER, not listed

        for tag in [listed, unlisted] {
            assert!(keep_private(tag, PrivateMode::Retain, &creators, safe));
            assert!(!keep_private(tag, PrivateMode::RemoveAll, &creators, safe));
        }
        assert!(keep_private(
            listed,
            PrivateMode::RetainSafe,
            &creators,
            safe
        ));
        assert!(!keep_private(
            unlisted,
            PrivateMode::RetainSafe,
            &creators,
            safe
        ));
    }

    /// A private element whose creator is missing cannot be attributed to a
    /// vendor, so it can never be judged safe.
    #[test]
    fn unattributable_blocks_are_never_safe() {
        let safe = SafePrivateList::shipped();
        let empty = CreatorMap::new();
        assert!(!keep_private(
            Tag(0x0019, 0x100C),
            PrivateMode::RetainSafe,
            &empty,
            safe
        ));
    }

    #[test]
    fn creator_elements_follow_their_block() {
        let safe = SafePrivateList::shipped();
        let creators = creators();
        // SIEMENS MR HEADER has safe entries, so its creator stays.
        assert!(keep_private(
            Tag(0x0019, 0x0010),
            PrivateMode::RetainSafe,
            &creators,
            safe
        ));
        // SIEMENS CSA HEADER has none, so its creator goes with the block.
        assert!(!keep_private(
            Tag(0x0029, 0x0010),
            PrivateMode::RetainSafe,
            &creators,
            safe
        ));
    }
}
