//! Series Overview: one card per series of a patient, thumbnail included.
//!
//! Split in two phases, both on worker threads:
//!
//! * **Metadata** — a series-level query per study in scope. Cheap, and always
//!   re-run: it is the authoritative list, and the answer to "are there new
//!   series?". Cached rows are painted first so the panel is never blank.
//! * **Thumbnails** — the expensive half. One instance per series is retrieved
//!   and decoded, then cached in [`crate::preview_cache`] forever. A shared
//!   [`ThumbQueue`] lets the UI push the rows it is actually showing to the
//!   front, so a 500-series patient fills its visible cards first.
//!
//! Alongside both, once the series list is complete, a **registration scan**
//! reads the patient's REG objects for the registration view (plan-44).
//!
//! See `src/doc/plan-31-series-overview.md`.

mod queue;
mod registrations;
pub(super) mod thumb;
mod worker;

pub(super) use queue::{QueueItem, SeriesMeta, ThumbQueue};
pub(super) use registrations::{RegistrationScanRequest, SeriesRef, run_registration_scan};
pub(super) use worker::{
    SeriesOverviewRequest, StudyScope, refresh_studies, resume_thumbnails,
    run_series_overview_worker,
};
