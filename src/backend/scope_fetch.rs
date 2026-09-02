//! Scope fetching — the description of a "walk this tree scope and pull every
//! instance below it" job, and the worker→tab progress messages.
//!
//! Shared between the tabs that operate on a whole scope
//! ([`crate::ui::create_zip_tab`], and the anonymizer of plan-33) and
//! [`crate::app::scope_fetch_worker`], which does the query + retrieval. The
//! types live here, in `backend`, because both layers depend on them and they
//! are egui-free — the same argument [`crate::backend::trans_move`] makes for
//! itself.

use std::path::PathBuf;

/// What to query / retrieve below the selected tree scope.
pub enum ScopeSpec {
    /// Patient or study scope: query series + instances for these study UIDs.
    Studies(Vec<String>),
    /// Series scope: `(study_uid, series_uid, modality)` — query instances only.
    Series(Vec<(String, String, String)>),
    /// Instance scope: `(study_uid, series_uid, sop_uid, sop_class_uid)` — retrieve directly.
    Instances(Vec<(String, String, String, String)>),
}

/// Series metadata discovered by a SERIES-level query.
pub struct SeriesSeed {
    pub series_uid: String,
    pub modality: String,
    pub description: String,
}

/// Instance metadata discovered by an IMAGE-level query.
pub struct InstanceSeed {
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
}

/// Worker → tab progress. Querying and retrieval overlap in time, so the two
/// halves finish independently (`QueryDone` / `RetrieveDone`).
pub enum ScopeFetchMsg {
    /// Series of a study have been queried.
    SeriesFound {
        study_uid: String,
        series: Vec<SeriesSeed>,
    },
    /// Instances of a series have been queried.
    InstancesFound {
        study_uid: String,
        series_uid: String,
        instances: Vec<InstanceSeed>,
    },
    /// A non-fatal query error (one study/series failed).
    QueryError(String),
    /// All hierarchy querying finished.
    QueryDone,
    /// One instance file has been written into the temp folder.
    Retrieved { sop_uid: String, path: PathBuf },
    /// Retrieval of one instance failed (non-fatal).
    RetrieveError { sop_uid: String, error: String },
    /// All retrieval finished.
    RetrieveDone,
}
