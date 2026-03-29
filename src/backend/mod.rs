pub mod dummy;

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DicomAttribute {
    pub tag: String,   // e.g. "(0010,0010)"
    pub name: String,  // e.g. "Patient Name"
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

/// Attributes for each query level, accumulated top-down.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct QueryAttributes {
    pub patient: Vec<DicomAttribute>,
    pub study: Vec<DicomAttribute>,
    pub series: Vec<DicomAttribute>,
    pub instance: Vec<DicomAttribute>,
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
    #[allow(dead_code)]
    pub series_instance_uid: String,
    pub series_number: String,
    pub modality: String,
    pub series_description: String,
    pub instances: Vec<Instance>,
    pub attributes: Vec<DicomAttribute>,
}

#[derive(Debug, Clone)]
pub struct Study {
    #[allow(dead_code)]
    pub study_instance_uid: String,
    pub study_date: String,
    pub study_description: String,
    pub accession_number: String,
    pub series: Vec<Series>,
    pub attributes: Vec<DicomAttribute>,
}

#[derive(Debug, Clone)]
pub struct Patient {
    pub patient_id: String,
    pub patient_name: String,
    #[allow(dead_code)]
    pub birth_date: String,
    #[allow(dead_code)]
    pub sex: String,
    pub studies: Vec<Study>,
    pub attributes: Vec<DicomAttribute>,
}

// ---------------------------------------------------------------------------
// Backend trait
// ---------------------------------------------------------------------------

pub trait DicomBackend: Send {
    fn name(&self) -> &str;
    fn query_patients(&self) -> Vec<Patient>;
}

// ---------------------------------------------------------------------------
// Address parsing helper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum AddressKind {
    Dimse,     // AET@host:port
    DICOMweb,  // http(s)://...
    FileSystem, // /path/...  or  C:\...
}

pub fn classify_address(addr: &str) -> AddressKind {
    if addr.starts_with("http://") || addr.starts_with("https://") {
        AddressKind::DICOMweb
    } else if addr.contains('@') {
        AddressKind::Dimse
    } else {
        AddressKind::FileSystem
    }
}
