//! What one instance's de-identification changed.
//!
//! **The report never records values.** It carries tags, actions and value
//! *lengths* only. A report that quoted the original values would be a PHI
//! leak the moment it was exported or shown in a log, which defeats the tool.

use dicom_core::Tag;

use super::profile::Action;

/// One attribute the engine acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeidChange {
    pub tag: Tag,
    /// Sequence nesting depth: 0 for a top-level attribute.
    pub depth: u8,
    pub action: Action,
    /// Value length in bytes before the action.
    pub before_len: usize,
    /// Value length in bytes afterwards; 0 for a removed attribute.
    pub after_len: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeidReport {
    pub changes: Vec<DeidChange>,
    /// SOP Instance UID the object had on the way in, and the one it has now.
    /// The worker needs both to name the output file and to correlate progress
    /// with the instance it started from. The original is linkage material —
    /// it is the one identifier the report carries, and the only reason an
    /// exported run report should be handled as carefully as the UID map.
    pub original_sop_uid: String,
    pub new_sop_uid: String,
    /// Things a custom rule could not do and would not guess at — a missing
    /// intermediate sequence, an out-of-range item index, a value that does not
    /// fit the attribute's VR. Carries tags and reasons, never values.
    pub notes: Vec<String>,
}

impl DeidReport {
    pub fn record(
        &mut self,
        tag: Tag,
        depth: u8,
        action: Action,
        before_len: usize,
        after_len: usize,
    ) {
        self.changes.push(DeidChange {
            tag,
            depth,
            action,
            before_len,
            after_len,
        });
    }

    pub fn note(&mut self, message: String) {
        log::debug!("de-identification: {message}");
        self.notes.push(message);
    }

    /// How many attributes were acted on with `action`.
    pub fn count(&self, action: Action) -> usize {
        self.changes.iter().filter(|c| c.action == action).count()
    }

    /// Total attributes touched.
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}
