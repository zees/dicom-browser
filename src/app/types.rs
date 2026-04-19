use dicom_object::DefaultDicomObject;

use crate::backend::{BackendError, Instance, Patient, Series};
use crate::backend::references::InstanceReference;
use crate::volume::{ImageVolume, RawFrame, RtStructure};
use crate::ui::{
    attribute_editor::AttributeEditorDialog,
    diff_viewer::DicomDiffViewer,
    mpr_viewer::MprViewer,
    series_viewer::SeriesViewer,
    sr_viewer::SrViewer,
};

pub(super) enum TaskResult {
    /// Filesystem scan progress while loading studies.
    PatientsLoadProgress {
        processed: usize,
        total: usize,
        parsed: usize,
    },
    /// Initial patient/study list loaded from the backend.
    PatientsLoaded {
        result: Result<Vec<Patient>, BackendError>,
    },
    SeriesStreamItem {
        pi: usize,
        si: usize,
        series: Series,
    },
    SeriesStreamDone {
        pi: usize,
        si: usize,
        result: Result<(), BackendError>,
    },
    InstancesLoaded {
        pi: usize,
        si: usize,
        ri: usize,
        /// Set to the active search generation when triggered by a search query;
        /// `None` for normal tree-expand loads.
        search_gen: Option<u64>,
        result: Result<Vec<Instance>, BackendError>,
    },
    InstanceFileReady {
        tab_idx: usize,
        series_desc: String,
        inst_num: String,
        result: Result<DefaultDicomObject, BackendError>,
    },
    /// Initial window/level determined for a series viewer tab.
    SeriesViewerWl {
        tab_idx: usize,
        wc: f64,
        ww: f64,
    },
    /// One decoded frame ready to append to the series viewer.
    SeriesViewerFrame {
        tab_idx: usize,
        instance_order: usize,
        frame_in_instance: usize,
        frame: RawFrame,
    },
    /// Pixel data absent or decode failed.
    SeriesViewerError {
        tab_idx: usize,
        error: String,
    },
    /// Total number of frames expected for a series viewer tab.
    SeriesViewerTotal {
        tab_idx: usize,
        total: usize,
    },
    /// Progress of DICOM instance retrieval for a series viewer tab.
    SeriesViewerRetrieveProgress {
        tab_idx: usize,
        retrieved: usize,
        total: usize,
    },
    /// All frames have been sent; series viewer is complete.
    SeriesViewerDone {
        tab_idx: usize,
    },
    /// Physical voxel spacing extracted from the first decoded instance.
    /// Tuple: (slice_distance_mm, row_spacing_mm, col_spacing_mm).
    SeriesViewerSpacing {
        tab_idx:    usize,
        spacing_mm: (f32, f32, f32),
    },
    /// ImageOrientationPatient extracted from the first decoded instance.
    /// Six direction cosines: [row_x, row_y, row_z, col_x, col_y, col_z].
    SeriesViewerIop {
        tab_idx: usize,
        iop:     [f32; 6],
    },
    /// Slice-by-slice progress while the MPR volume is being assembled.
    MprBuildProgress {
        tab_idx: usize,
        done:    usize,
        total:   usize,
    },
    /// Volume build finished on a background thread; ready to apply to the MPR viewer.
    MprVolumeReady {
        tab_idx: usize,
        volume:  ImageVolume,
    },
    /// Parsed RTSTRUCT contours, converted into MPR-local millimetres.
    RtStructContoursReady {
        tab_idx: usize,
        structures: Vec<RtStructure>,
    },
    /// Reference data loaded for a single SOP instance.
    ReferencesLoaded {
        sop_uid: String,
        result: Result<(Vec<InstanceReference>, Vec<InstanceReference>), BackendError>,
    },
    /// Two DICOM files are ready to load into the diff viewer.
    DiffViewerReady {
        tab_idx: usize,
        left_path: std::path::PathBuf,
        right_path: std::path::PathBuf,
        result: Result<(), String>,
    },
    /// REG DICOM parsed: primary + secondary series UIDs and matrix extracted.
    /// The primary series is loaded via the standard MPR pipeline; the secondary
    /// is loaded in the same background thread and arrives as RegSecondaryVolumeReady.
    RegParsed {
        tab_idx:              usize,
        primary_series_uid:   String,
        primary_study_uid:    String,
        secondary_series_uid: String,
        secondary_study_uid:  String,
        /// Secondary-space → primary-space 4×4 matrix (forward).
        reg_matrix:     [[f32; 4]; 4],
        /// Pre-computed inverse: primary-space → secondary-space.
        reg_matrix_inv: [[f32; 4]; 4],
    },
    /// Secondary series volume built and ready to attach as MPR registration overlay.
    RegSecondaryVolumeReady {
        tab_idx:        usize,
        volume:         ImageVolume,
        iop:            [f32; 6],
        reg_matrix:     [[f32; 4]; 4],
        reg_matrix_inv: [[f32; 4]; 4],
        wc:             f64,
        ww:             f64,
    },
    /// Loading failed.
    RegViewerError {
        tab_idx: usize,
        error: String,
    },
    /// Intermediate status message while loading.
    RegViewerStatus {
        tab_idx: usize,
        message: String,
    },
}

#[derive(Clone)]
pub(super) enum PendingNavigation {
    Remote {
        study_uid: Option<String>,
        series_uid: Option<String>,
        sop_uid: Option<String>,
    },
}

pub(super) enum TabContent {
    Attribute {
        /// SOP Instance UID - used for deduplication.
        sop_uid: String,
        /// The downloaded file path (empty while loading).
        path: std::path::PathBuf,
        viewer: AttributeEditorDialog,
        loading: bool,
    },
    Series {
        /// Series Instance UID - used for deduplication.
        series_uid: String,
        viewer: SeriesViewer,
        /// Still fetching/decoding frames.
        loading: bool,
        /// Total expected frame count (0 = unknown).
        total_frames: usize,
        /// Number of DICOM instances retrieved so far.
        retrieved_instances: usize,
        /// Total number of DICOM instances to retrieve.
        total_instances: usize,
    },
    Mpr {
        /// Series Instance UID - used for deduplication.
        series_uid: String,
        viewer: MprViewer,
        /// Still fetching/decoding frames.
        loading: bool,
        /// Total expected frame count (0 = unknown).
        total_frames: usize,
        /// Number of DICOM instances retrieved so far.
        retrieved_instances: usize,
        /// Total number of DICOM instances to retrieve.
        total_instances: usize,
        /// When this tab was opened from a REG instance, the REG SOP UID (for dedup).
        reg_sop_uid: Option<String>,
    },
    Diff {
        left_sop_uid: String,
        right_sop_uid: String,
        viewer: Option<DicomDiffViewer>,
        loading: bool,
        error: Option<String>,
    },
    StructuredReport {
        /// SOP Instance UID – used for deduplication.
        sop_uid: String,
        viewer: SrViewer,
        loading: bool,
    },
}

pub(super) struct ViewerTab {
    /// Short display label shown on the tab strip.
    pub label: String,
    pub content: TabContent,
}

#[derive(Clone)]
pub(super) struct DiffSelection {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub label: String,
}
