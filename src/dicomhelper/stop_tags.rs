//! Parse-stop sentinels shared by several header reads (plan-77 phase 4).
//!
//! A read with a stop tag keeps every element *before* it and nothing at or
//! after it. A sentinel is usually not a real attribute: it is the first tag
//! past the last one the read needs. Sentinels used by one read only stay
//! next to that read (the RT bundle sweep's in `rt_bundle_worker::extract`,
//! the folder index's in `backend::filesystem::parser`).

use dicom_core::Tag;

/// An image's header up to and including its Frame of Reference UID
/// (0020,0052).
pub const AFTER_FRAME_OF_REFERENCE: Tag = Tag(0x0020, 0x0053);

/// A Parametric Map's header (plan-73): through the Per-frame Functional
/// Groups (5200,9230), which hold every frame's position — the extent — and
/// never the float pixels (7FE0,0008) after them.
pub const PARAMETRIC_MAP_HEADER: Tag = Tag(0x5200, 0x9231);

/// Through the Referenced Structure Set Sequence (300C,0060) — an RT Plan's
/// link to its structure set, and everything before it.
pub const AFTER_REFERENCED_STRUCTURE_SET: Tag = Tag(0x300C, 0x0061);
