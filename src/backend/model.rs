// ---------------------------------------------------------------------------
// Lazy-load state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub enum LoadState {
    #[default]
    NotLoaded,
    Loading,
    Loaded,
    Error(String),
}

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DicomAttribute {
    pub tag: String,  // e.g. "(0010,0010)"
    pub name: String, // e.g. "Patient Name"
    pub value: String,
}

impl DicomAttribute {
    pub fn new(tag: &str, name: &str, value: &str) -> Self {
        Self {
            tag: tag.to_owned(),
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Instance {
    pub sop_instance_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
    pub attributes: Vec<DicomAttribute>,
}

#[derive(Debug, Clone)]
pub struct Series {
    pub series_instance_uid: String,
    pub series_number: String,
    pub modality: String,
    pub series_description: String,
    /// Raw DICOM DA string (0008,0021), empty when not available.
    pub series_date: String,
    /// Raw DICOM TM string (0008,0031), empty when not available.
    pub series_time: String,
    pub instances: Vec<Instance>,
    pub attributes: Vec<DicomAttribute>,
    /// Server-reported instance count (NumberOfSeriesRelatedInstances, 0020,1209).
    /// `None` when the source did not provide it.
    pub number_of_series_related_instances: Option<usize>,
    /// Whether instance-level data has been fetched.
    pub load_state: LoadState,
}

#[derive(Debug, Clone)]
pub struct Study {
    pub study_instance_uid: String,
    pub study_date: String,
    pub study_description: String,
    /// Populated from the study query but not shown in the tree label; kept as
    /// part of the data model (also available via `attributes`).
    #[allow(dead_code)]
    pub accession_number: String,
    pub series: Vec<Series>,
    pub attributes: Vec<DicomAttribute>,
    /// Whether series-level data has been fetched.
    pub load_state: LoadState,
}

#[derive(Debug, Clone)]
pub struct Patient {
    pub patient_id: String,
    pub patient_name: String,
    pub birth_date: String,
    pub sex: String,
    pub studies: Vec<Study>,
    pub attributes: Vec<DicomAttribute>,
}

// ---------------------------------------------------------------------------
// Query filter for Study Root C-FIND at STUDY level
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct StudyQuery {
    /// Patient name, supports DICOM wildcards (* and ?).
    pub patient_name: Option<String>,
    pub patient_id: Option<String>,
    /// Study date range start YYYYMMDD (inclusive).
    pub date_from: Option<String>,
    /// Study date range end YYYYMMDD (inclusive).
    pub date_to: Option<String>,
    /// Modality filter, e.g. "CT" or "MR".
    pub modality: Option<String>,
    pub accession_number: Option<String>,
    pub study_description: Option<String>,
}

impl StudyQuery {
    /// Build the DICOM DA range string for QueryRetrieveLevel STUDY.
    /// Returns `None` if no date filter is set, or a string like
    /// "20240101", "20240101-20241231", "-20241231", "20240101-".
    pub fn date_range(&self) -> Option<String> {
        match (&self.date_from, &self.date_to) {
            (None, None) => None,
            (Some(f), None) => Some(format!("{}-", f)),
            (None, Some(t)) => Some(format!("-{}", t)),
            (Some(f), Some(t)) => Some(format!("{}-{}", f, t)),
        }
    }
}

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BackendError(pub String);

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<String> for BackendError {
    fn from(s: String) -> Self {
        BackendError(s)
    }
}

impl From<&str> for BackendError {
    fn from(s: &str) -> Self {
        BackendError(s.to_owned())
    }
}
