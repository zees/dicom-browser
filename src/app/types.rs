use dicom_object::DefaultDicomObject;

use super::tree_update::StudyKey;
use crate::backend::delete::DeleteTarget;
use crate::backend::references::InstanceReference;
use crate::backend::{BackendError, Instance, Patient, Series};
use crate::model::{
    DecodedDose, DoseReferenceOverview, ImageVolume, OverlayLayer, RawFrame, RegistrationBatch,
    RtBundle, RtPlan, SeriesPreviewRow, Structure3D, ThumbState,
};
use crate::ui::{
    anonymize_tab::AnonymizeTab,
    attribute_editor::AttributeEditorDialog,
    create_zip_tab::CreateZipTab,
    delete_tab::DeleteTab,
    diff_viewer::DicomDiffViewer,
    dose_ref_viewer::DoseRefViewer,
    extract_data_tab::ExtractDataTab,
    mpr_viewer::{LoadedInstanceRef, MprViewer},
    radial_viewer::RadialViewer,
    rt_image_viewer::{RtImageSetItem, RtImageViewer},
    sr_viewer::SrViewer,
};

/// One RT bundle discovery update, carried by all three RT bundle phases.
///
/// `generation` is bumped per RT sweep and dropped by the UI when it
/// does not match the tab's current run: with a cached phase painting
/// instantly, a slow Phase 2 from a superseded run could otherwise overwrite
/// the fresh one.
#[derive(Debug, Clone)]
pub struct RtBundleUpdate {
    pub generation: u64,
    pub bundles: Vec<RtBundle>,
    /// SOP UID → error for objects whose retrieval failed. Cached as failures
    /// and not retried until the user rescans, so the panel says so.
    pub failed: Vec<(String, String)>,
    /// Card previews, keyed by the SOP UID they were rendered from (the RTDOSE
    /// for a bundle that has one, the RTSTRUCT otherwise). Already decoded to
    /// RGBA on the worker thread — the UI only uploads a texture.
    pub previews: std::collections::HashMap<String, std::sync::Arc<crate::model::ThumbImage>>,
    /// Plan / structure set contents for the bundle tree, by SOP UID
    /// (plan-72): every one the run holds so far.
    pub details: std::collections::HashMap<String, std::sync::Arc<crate::model::RtObjectDetail>>,
    /// Retrieval progress: set on every `RtBundlesProgress`, `None` on the
    /// cached and final updates.
    pub progress: Option<crate::model::RtFetchProgress>,
    /// Every RT Image the live query listed in the scope, located but never
    /// retrieved. A viewed bundle resolves its plan's DRR references against
    /// it once the plan has loaded (plan-57 §7). Empty before Phase A.
    pub image_locations: std::sync::Arc<crate::model::RtImageLocations>,
}

/// Everything the in-place tree update needs, gathered on a worker thread so
/// the UI thread never queries (plan-35 4.3).
///
/// Node content is fetched through the ordinary scan-free calls
/// (`refresh_studies`, `query_series`) rather than reconstructed from the
/// delta, which is what keeps the update path from drifting away from the
/// query path.
#[derive(Debug, Default)]
pub(super) struct FolderUpdate {
    /// Study UIDs the delta mentioned, in stable order.
    pub touched_studies: Vec<String>,
    /// Patients/studies that still have instances, from `refresh_studies`.
    pub fresh: Vec<crate::backend::Patient>,
    /// Refreshed series lists for studies that are currently expanded, as
    /// `(patient_id, study_uid, series)`.
    pub series: Vec<(String, String, Vec<crate::backend::Series>)>,
    /// The update could not be gathered; show the badge instead.
    pub failed: bool,
}

// Fields are hand-aligned into columns for readability; keep rustfmt off this
// enum so the alignment survives.
#[rustfmt::skip]
pub(super) enum TaskResult {
    /// A worker started by `spawn::spawn_task` / `spawn_stream` panicked. The
    /// panic hook has logged it; this puts it in the status line.
    WorkerPanicked {
        name:    &'static str,
        message: String,
    },
    /// Decoded traffic for a trace tab (plan-65).
    TraceBatch {
        tab_id: TabId,
        batch: Box<dicom_trace::EventBatch>,
    },
    /// Whether live capture can work (startup probe, *Check again*).
    TraceLiveProbed(dicom_trace::LiveAvailability),
    /// A live capture is running; libpcap's warnings.
    TraceLiveStarted {
        tab_id: TabId,
        warnings: Vec<String>,
    },
    /// A live capture could not start; actionable message.
    TraceLiveFailed {
        tab_id: TabId,
        message: String,
    },
    /// *Grant rights…* finished (`pkexec setcap`).
    TraceRightsGranted {
        tab_id: TabId,
        result: Result<(), String>,
    },
    /// A trace export or *Send to* finished; the status-bar text.
    TraceStatus(String),
    /// *Help → Check for updates…* finished.
    UpdateChecked(Result<super::update_check::UpdateCheckOutcome, String>),
    ExternalOpenPaths {
        paths: Vec<std::path::PathBuf>,
        focus: bool,
    },
    /// Filesystem scan progress while loading studies.
    PatientsLoadProgress {
        /// Id of the browser tab whose query produced this result. Results for
        /// a closed tab are discarded.
        browser_id: u64,
        /// Generation of that tab's top-level query. A result whose generation
        /// no longer matches the tab's is stale (superseded or timed out).
        query_gen: u64,
        processed: usize,
        total: usize,
        parsed: usize,
    },
    /// A watched folder was reconciled with the index, and everything the
    /// tree update needs has been fetched off the UI thread (plan-35).
    FolderSynced {
        browser_ids: Vec<u64>,
        update: Box<FolderUpdate>,
    },
    /// An archive's change feed reported patients whose server-side data this
    /// tree does not show (plan-41).
    ChangesPolled {
        browser_ids: Vec<u64>,
        scopes: Vec<crate::backend::watch::ChangedScope>,
        /// Entries were lost, so no per-scope claim can be trusted.
        truncated: bool,
    },
    /// A drag-and-drop copy between the split Tree View's panes finished
    /// (plan-81 §6): refresh the target tab by the studies it touched.
    DropCopied {
        target_browser_id: u64,
        scopes: Vec<crate::backend::watch::ChangedScope>,
        done: usize,
        errors: usize,
    },
    /// The scan of files dropped to import (plan-85 §5.1) has got this far.
    /// `id` names the scan; a result for any but the open dialog's is dropped.
    DropImportProgress {
        id: u64,
        phase: super::drop_import::ScanPhase,
        files: usize,
    },
    /// The dropped zips are extracted (plan-85 §6): *Open* can use them
    /// without a second extraction.
    DropImportExtracted {
        id: u64,
        extracted: Vec<super::drop_import::Extracted>,
    },
    /// The scan of dropped files finished.
    DropImportScanned {
        id: u64,
        result: Result<Box<super::drop_import::ImportScan>, String>,
    },
    /// This archive's stored patient/study snapshot, read off disk at connect
    /// (plan-46 §4.3).
    ///
    /// While a query is running this is an unusually early *partial*: it goes
    /// into the same inbox a backend's own partials go into, is merged by
    /// identity, and sets `partial_applied_at` — so the final result
    /// reconciles rather than rebuilds, with no new merge code and no
    /// `seeded_from_cache` flag for anyone to remember to set. With no query
    /// running (*Show last known view*) there is no partial pipeline to ride,
    /// so it is merged straight in.
    CachedTreeLoaded {
        browser_id: u64,
        query_gen: u64,
        patients: Vec<Patient>,
        fetched_at: std::time::SystemTime,
        complete: bool,
    },
    /// A delta probe answered, and — for a scoped answer — the targeted
    /// re-query it implied has already run (plan-46 §4.4). This *replaces* the
    /// full top-level query for this connect; an `Unknown` outcome, or a
    /// targeted query that failed, sweeps instead and comes back through
    /// [`TaskResult::PatientsLoaded`] as always.
    ArchiveDeltaApplied {
        browser_id: u64,
        query_gen: u64,
        /// What the probe actually checked and found, for the status line. Never
        /// more than was checked: a feed can say "up to date", a census can only
        /// say "no new or removed studies" (plan-46 §5).
        summary: String,
        /// Empty for an "up to date" answer.
        scopes: Vec<crate::backend::watch::ChangedScope>,
        /// What the targeted re-query returned for those scopes; empty for an
        /// "up to date" answer.
        fresh: Vec<Patient>,
    },
    /// Patients/studies the running top-level query has found so far
    /// (plan-45). Merged into the tree by identity; may repeat.
    PatientsPartial {
        browser_id: u64,
        query_gen: u64,
        patients: Vec<Patient>,
    },
    /// A study's series (and the instances of series that were loaded) read
    /// again after a filesystem scan finished, because they were first read
    /// from a half-built index (plan-45 §3.5).
    StudyReloaded {
        browser_id: u64,
        query_gen: u64,
        study: StudyKey,
        series: Vec<Series>,
        /// `(series_uid, instances)` for the series whose instance list was
        /// loaded before.
        instances: Vec<(String, Vec<Instance>)>,
    },
    /// A patient-scoped (or study-scoped) re-query finished (plan-47 §4.3).
    /// Addressed by `patient_id`, never by position: the reload can run for
    /// seconds while the tree gains or loses patients above the row.
    PatientReloaded {
        browser_id: u64,
        query_gen: u64,
        patient_id: String,
        /// The study the reload was narrowed to, or `None` for the whole
        /// patient. This is the reconcile scope (plan-47 §4.4).
        study_uid: Option<String>,
        /// The tab's search filter was applied to the query, so an empty
        /// answer means "no longer matches" rather than "deleted"
        /// (plan-47 §4.5).
        filtered: bool,
        /// Filesystem only: the index could not be narrowed to this patient,
        /// so nothing was rescanned and the rows are only as fresh as the last
        /// scan (plan-47 §4.6).
        index_only: bool,
        /// `Ok(vec![])` is a real answer — the patient is gone, or no longer
        /// matches the filter. `Err` is not: it removes nothing.
        result: Result<Vec<Patient>, BackendError>,
    },
    /// The study a query tab asked to reveal, looked up because the tree
    /// did not hold it (plan-83 phase 6). Dropped when the tree was replaced
    /// meanwhile (`query_gen`).
    QueryStudyFetched {
        browser_id: u64,
        query_gen: u64,
        result: Result<Vec<Patient>, String>,
        target: PendingNavigation,
    },
    /// Initial patient/study list loaded from the backend.
    PatientsLoaded {
        browser_id: u64,
        query_gen: u64,
        result: Result<Vec<Patient>, BackendError>,
    },
    /// Result of a "connect without querying" availability probe (C-ECHO / HTTP
    /// probe / folder check). Carries the query generation so a stale probe is
    /// ignored.
    AvailabilityChecked {
        browser_id: u64,
        query_gen: u64,
        result: Result<String, String>,
    },
    /// Tree results below are addressed by identity, not position: the tree
    /// can gain or lose patients while the worker runs (plan-45 §3.1).
    SeriesStreamItem {
        browser_id: u64,
        query_gen: u64,
        study: StudyKey,
        series: Series,
    },
    SeriesStreamDone {
        browser_id: u64,
        query_gen: u64,
        study: StudyKey,
        result: Result<(), BackendError>,
    },
    InstancesLoaded {
        browser_id: u64,
        query_gen: u64,
        study: StudyKey,
        series_uid: String,
        /// Set to the active search generation when triggered by a search query;
        /// `None` for normal tree-expand loads.
        search_gen: Option<u64>,
        result: Result<Vec<Instance>, BackendError>,
    },
    InstanceFileReady {
        tab_id: TabId,
        series_desc: String,
        inst_num: String,
        result: Result<DefaultDicomObject, BackendError>,
        /// The instance's own file, when it was opened from a folder
        /// connection that may edit it (plan-55 §1).
        edit_path: Option<std::path::PathBuf>,
        /// Its encoded bytes for the hex pane (plan-74), already cut for
        /// keeping; `None` when the backend had none.
        raw: Option<crate::dicomhelper::raw_bytes::RawInstance>,
    },
    /// The tree's *Open in PDF viewer* finished (plan-63 §6): the status-line
    /// text, or why it failed.
    PdfExternalOpened {
        result: Result<String, String>,
    },
    /// A structure set read and resolved for the phantom form `tab_id`
    /// (plan-90 §2.1), or why it could not be.
    PhantomSourceReady {
        tab_id: TabId,
        /// What the form does with it.
        purpose: crate::ui::phantom_tab::SourcePurpose,
        result: Result<std::sync::Arc<crate::model::phantom_structures::ResolvedStructureSet>, String>,
    },
    /// Initial window/level determined for a series viewer tab.
    SeriesViewerWl {
        tab_id: TabId,
        wc: f64,
        ww: f64,
    },
    /// One decoded frame ready to append to the series viewer.
    SeriesViewerFrame {
        tab_id: TabId,
        instance_order: usize,
        frame_in_instance: usize,
        frame: RawFrame,
        /// SOPInstanceUID of the instance this frame belongs to.
        sop_uid: String,
    },
    /// Pixel data absent or decode failed.
    SeriesViewerError {
        tab_id: TabId,
        error: String,
    },
    /// A non-fatal problem during the load (referenced images that could not be
    /// read and were skipped, …). The viewer shows it as a dismissible banner
    /// and stays usable; first line is the summary, the rest are details.
    SeriesViewerWarning {
        tab_id: TabId,
        message: String,
    },
    /// Total number of frames expected for a series viewer tab.
    SeriesViewerTotal {
        tab_id: TabId,
        total: usize,
    },
    /// Progress of DICOM instance retrieval for a series viewer tab.
    SeriesViewerRetrieveProgress {
        tab_id: TabId,
        retrieved: usize,
        total: usize,
    },
    /// All frames have been sent; series viewer is complete.
    SeriesViewerDone {
        tab_id: TabId,
    },
    /// *Header* spacing of the first decoded instance — SpacingBetweenSlices /
    /// SliceThickness and PixelSpacing: `(slice_mm, row_mm, col_mm)`. Input to
    /// `ImageVolume::build` only, which measures the slice axis from the
    /// positions and reports a disagreement (plan-76); never a position.
    SeriesViewerSpacing {
        tab_id: TabId,
        spacing_mm: (f32, f32, f32),
    },
    /// ImageOrientationPatient extracted from the first decoded instance.
    /// Six direction cosines: [row_x, row_y, row_z, col_x, col_y, col_z].
    SeriesViewerIop {
        tab_id: TabId,
        iop:     [f32; 6],
    },
    /// PatientPosition (0018,5100) of the series — how the patient lay in the
    /// scanner. The RT beam frame needs it to turn machine angles into patient
    /// coordinates; the plan's own patient setup wins where it has one.
    SeriesViewerPatientPosition {
        tab_id: TabId,
        patient_position: crate::model::PatientPosition,
    },
    /// DICOM Modality (0008,0060) for the series viewer. Used to pick
    /// modality-specific iso-surface thresholds for the 3D pane (CT uses
    /// Hounsfield-Unit thresholds; non-CT data uses an Otsu-derived envelope).
    SeriesViewerModality {
        tab_id: TabId,
        modality: String,
    },
    /// What kind of MR acquisition the series is (plan-38), probed from the
    /// first decoded instance. Only MR series send it.
    ///
    /// Separate from [`TaskResult::SeriesViewerModality`] rather than folded
    /// into it: modality is seeded early from *series-level* metadata, which
    /// carries no instance tags, so widening that message would force the
    /// seeding site to invent empty acquisition parameters.
    SeriesViewerMrAcquisition {
        tab_id: TabId,
        mr:      crate::model::MrAcquisition,
    },
    /// A representative instance from the native (acquired) plane of the series.
    /// Used to populate the eye-button shortcut in the Axial viewport so the
    /// user can jump straight to the DICOM attributes of the current series.
    SeriesViewerNativeRef {
        tab_id: TabId,
        instance:     crate::backend::InstanceRef,
        modality:     String,
        /// The series' FrameOfReferenceUID, read from the same first
        /// instance; empty when it has none (plan-57 §5.1).
        frame_of_reference_uid: String,
    },
    /// Slice-by-slice progress while the MPR volume is being assembled.
    MprBuildProgress {
        tab_id: TabId,
        done:    usize,
        total:   usize,
    },
    /// A generated volume's build (a phantom) moved to the stage `label`;
    /// `MprBuildProgress` then counts that stage.
    MprBuildStage {
        tab_id: TabId,
        label: String,
    },
    /// Volume build finished on a background thread; ready to apply to the MPR viewer.
    MprVolumeReady {
        tab_id: TabId,
        volume:  ImageVolume,
    },
    /// SOPInstanceUIDs in the same order as the volume's Z slices (sorted by IPP·normal).
    /// Sent immediately after `MprVolumeReady` from the same build thread.
    MprSliceSopUids {
        tab_id: TabId,
        sop_uids: Vec<String>,
    },
    /// Parsed 3D structures (RTSTRUCT contours or SEG voxel masks), converted
    /// into MPR-local millimetres and ready to reconstruct as meshes.
    Structures3DReady {
        tab_id: TabId,
        structures: Vec<Structure3D>,
        /// Display label for the tab (StructureSetLabel / SEG series desc);
        /// empty when absent.
        label: String,
    },
    /// RT Dose pixel grid decoded and ready to display as a dose-wash overlay.
    DoseOverlayReady {
        tab_id: TabId,
        overlay: Box<OverlayLayer>,
        /// DoseComment (3004,0006); empty when absent.
        dose_comment: String,
    },
    /// A (re-)selected set of RT Doses decoded, combined, and ready to display.
    DoseSelectionReady {
        tab_id: TabId,
        /// The combined dose as an overlay; `None` in dose-only (primary) mode,
        /// where the volume is delivered via `MprVolumeReady` instead.
        overlay: Option<Box<OverlayLayer>>,
        /// Freshly decoded grids (sop_uid → grid) for the viewer's dose cache.
        decoded: Vec<(String, DecodedDose)>,
        /// Indices into the viewer's `RtDoseSelection::available` now shown.
        shown_indices: Vec<usize>,
        /// Tab / status label: dose comment or "Sum of N doses"; may be empty.
        label: String,
    },
    /// How a dose-baseline tab (plan-73) places the bundle's doses from other
    /// frames of reference, and whether its dose is the primary volume (no
    /// image set shares the dose's frame). Kept for every later re-selection.
    DosePlacementReady {
        tab_id: TabId,
        placement: crate::model::DosePlacement,
        as_primary: bool,
    },
    /// Tab label update for viewers that have no dedicated ready-result
    /// (e.g. dose-only primary volumes).
    RtTabLabel {
        tab_id: TabId,
        label: String,
    },
    /// Parsed RT Plan beam/control-point data ready to attach to the MPR viewer.
    RtPlanReady {
        tab_id: TabId,
        plan: RtPlan,
        /// The DRRs the plan's beams reference (plan-57 §7), resolved by the
        /// tab against the RT Images its bundle located.
        image_refs: Vec<crate::model::RtPlanImageRef>,
    },
    /// Parsed RT Plan for the in-pane MLC Viewer tab. `None` when the plan could
    /// not be fetched or parsed — the tab reports that rather than spinning.
    RtPlanForMlcTab {
        tab_id: TabId,
        plan: Option<RtPlan>,
    },
    /// Parsed dose-reference overview ready for the in-pane DoseReference Viewer tab.
    DoseRefOverviewReady {
        tab_id: TabId,
        overview: DoseReferenceOverview,
    },
    /// A fetched FHIR resource (ImagingStudy) is ready for its viewer tab.
    FhirResourceReady {
        tab_id: TabId,
        result: Result<serde_json::Value, String>,
    },
    /// Reference data loaded for a single SOP instance.
    ReferencesLoaded {
        browser_id: u64,
        sop_uid: String,
        result: Result<(Vec<InstanceReference>, Vec<InstanceReference>), BackendError>,
    },
    /// Two DICOM objects are ready to load into the diff viewer.
    DiffViewerReady {
        tab_id: TabId,
        result: Box<Result<(String, DefaultDicomObject, String, DefaultDicomObject), String>>,
    },
    /// REG DICOM parsed: the primary (rigid) / Registered (deformable) series
    /// is known. It is loaded via the standard MPR pipeline; the secondary is
    /// loaded in the same background thread and arrives as
    /// RegSecondaryVolumeReady together with the mapping.
    RegParsed {
        tab_id: TabId,
        /// Backend the REG instance came from; the primary series is loaded
        /// from the same backend (which may not be the active tab's).
        backend:              std::sync::Arc<dyn crate::backend::DicomBackend>,
        primary_series_uid:   String,
        primary_study_uid:    String,
    },
    /// Secondary series volume built and ready to attach as MPR registration overlay.
    RegSecondaryVolumeReady {
        tab_id: TabId,
        volume:  ImageVolume,
        iop:     [f32; 6],
        /// Primary → secondary mapping, rigid or deformable (plan-51).
        mapping: crate::model::RegMapping,
        wc:      f64,
        ww:      f64,
    },
    /// Loading failed.
    RegViewerError {
        tab_id: TabId,
        error: String,
    },
    /// Alternate background image sets for a KOS composite tab. The native
    /// (overlay-frame) volume is index 0 (the current `self.volume`); these are
    /// the other referenced image sets the user can swap in via the base-image
    /// selector. Each carries the transform placing it under the fixed overlays.
    BaseImageSetsReady {
        tab_id: TabId,
        sets:    Vec<BaseImageSetMsg>,
    },
    /// An RT bundle tab's on-demand background image set finished loading
    /// (plan-52). Applied only if that set is still `Loading` on the tab.
    BaseImageSetLoaded {
        tab_id: TabId,
        series_uid: String,
        result: Result<crate::ui::mpr_viewer::LoadedBaseSet, String>,
    },
    /// A plan-referenced RT Image for the MLC pane finished loading (plan-53).
    RtImageReady {
        tab_id: TabId,
        sop_uid: String,
        image:   Box<crate::model::RtImage2d>,
    },
    /// A plan-referenced RT Image could not be loaded. Noted in the MLC pane's
    /// overlay only; never the viewer's error.
    RtImageFailed {
        tab_id: TabId,
        sop_uid: String,
        error:   String,
    },
    /// The number of instances an RT Image set tab will receive (plan-87).
    RtImageSetTotal {
        tab_id: TabId,
        total:  usize,
    },
    /// One decoded RT Image of an RT Image set tab, with its thumbnail.
    RtImageSetItem {
        tab_id: TabId,
        item:   Box<RtImageSetItem>,
    },
    /// One RT Image of the set could not be decoded. A row in the filmstrip,
    /// never the tab's error.
    RtImageSetFailed {
        tab_id:  TabId,
        sop_uid: String,
        error:   String,
    },
    /// The RT Image set worker finished; `error` when nothing could be
    /// retrieved at all.
    RtImageSetDone {
        tab_id: TabId,
        error:  Option<String>,
    },
    /// Intermediate status message while loading.
    RegViewerStatus {
        tab_id: TabId,
        message: String,
    },
    /// Phase 0: bundles rebuilt from the RT bundle cache, sent before any query
    /// runs so the panel is never blank on a scope that has been seen before
    /// (plan-37). Superseded by Phase 1/2 the moment the live sweep lands.
    RtBundlesCached {
        /// The `PatientOverview` viewer tab this run was started from.
        tab_id: TabId,
        update: RtBundleUpdate,
    },
    /// Retrieval under way: the bundles re-assembled with every object
    /// retrieved so far, so plans, structure sets and doses appear as they
    /// arrive instead of all at the end. `update.progress` says which stage.
    /// Throttled by the worker; completion is `RtBundlesPhase2`.
    RtBundlesProgress {
        tab_id: TabId,
        update: RtBundleUpdate,
    },
    /// Bytes arriving within the current stage, between two
    /// `RtBundlesProgress` steps. Throttled by the backend's transfer meter;
    /// dropped by the UI unless it matches the run and the stage on screen.
    RtBundlesTransfer {
        tab_id: TabId,
        generation: u64,
        transfer: crate::model::RtTransferProgress,
    },
    /// An RT object (dose, structure set) a viewer tab is downloading:
    /// `download` is its progress, `None` once it has arrived or failed.
    ObjectDownload {
        tab_id: TabId,
        sop_uid: String,
        download: Option<crate::model::ObjectDownload>,
    },
    /// The background pass after the sweep: `pass` is its status (`None` once
    /// it is over), `previews` the cards rendered and `details` the plan /
    /// structure set contents collected since the last message (plan-72).
    /// Dropped unless `generation` is the tab's current run.
    RtBundlePreviewPass {
        tab_id: TabId,
        generation: u64,
        pass: Option<crate::model::RtPreviewPass>,
        previews: Vec<(String, std::sync::Arc<crate::model::ThumbImage>)>,
        details: Vec<(String, std::sync::Arc<crate::model::RtObjectDetail>)>,
    },
    /// Phase 2 complete: RT Dose instances sorted into bundles; final state.
    RtBundlesPhase2 {
        tab_id: TabId,
        update: RtBundleUpdate,
    },
    /// RT bundle query failed unrecoverably (e.g. all series queries failed).
    /// Any bundles already painted from the cache stay on screen.
    RtBundlesError {
        tab_id: TabId,
        generation: u64,
        message: String,
    },
    /// Series Overview rows. `replace` marks the one-shot batch rebuilt from
    /// the preview cache (painted before any query returns); later batches are
    /// one study's live series list and are merged in by series UID.
    SeriesOverviewRows {
        /// The `PatientOverview` viewer tab this run was started from.
        tab_id: TabId,
        generation: u64,
        replace: bool,
        rows: Vec<SeriesPreviewRow>,
        /// Study these rows came from; empty for the cached batch, which spans
        /// every study in scope.
        study_uid: String,
        /// The same series as `rows`, in the browser tree's own type, so a
        /// study the user never expanded can be filled in from this query
        /// rather than queried a second time when they act on a card. Empty
        /// for the cached batch.
        tree_series: Vec<Series>,
    },
    /// Every study in scope has been queried. `live_uids` is the authoritative
    /// series list: cached rows the archive no longer reports are dropped.
    SeriesOverviewQueryDone {
        tab_id: TabId,
        generation: u64,
        live_uids: Vec<String>,
        /// Set only when every study query failed.
        error: Option<String>,
    },
    /// One series' thumbnail changed state.
    SeriesOverviewThumb {
        tab_id: TabId,
        generation: u64,
        series_uid: String,
        thumb: ThumbState,
        /// Instance the thumbnail came from, once known.
        sop_uid: Option<String>,
    },
    /// A patient the change feed named that the tree did not have, queried
    /// through the ordinary study query so the node content matches what a
    /// reload would produce (plan-43). Empty `fresh` means the archive did not
    /// return them — they do not belong in this tab's current view.
    TreePatientDiscovered {
        browser_ids: Vec<u64>,
        touched_studies: Vec<String>,
        fresh: Vec<crate::backend::Patient>,
        /// Patient IDs the archive did not place in this view — they do not
        /// match the tab's filter, or the query failed. These raise the tab
        /// badge, since the tree cannot point at them.
        missing: Vec<String>,
    },
    /// Refreshed series lists for studies the change feed named, as
    /// `(patient_id, study_uid, series)` (plan-43). Only studies whose series
    /// were already loaded are re-queried: an unloaded study fetches on expand.
    TreeSeriesRefreshed {
        browser_ids: Vec<u64>,
        entries: Vec<(String, String, Vec<crate::backend::Series>)>,
    },
    /// A per-study refresh finished querying (plan-43). Carries no
    /// `live_uids`: a partial run has not enumerated the scope, so it has no
    /// authority to drop rows.
    SeriesOverviewRefreshDone {
        tab_id: TabId,
        generation: u64,
        study_uids: Vec<String>,
    },
    /// The thumbnail pool drained (or was stopped). `pool_id` distinguishes a
    /// stopped pool finishing from the one a Resume started after it.
    SeriesOverviewThumbsDone {
        tab_id: TabId,
        generation: u64,
        pool_id: u64,
    },
    /// One registration scan's results for the Series Overview's registration
    /// view (plan-44), merged by REG SOP UID.
    SeriesOverviewRegistrations {
        tab_id: TabId,
        generation: u64,
        batch: RegistrationBatch,
    },
    /// A ZIP file was successfully extracted to a temp directory; ready to open
    /// as a filesystem backend.
    ZipExtracted {
        temp_guard: std::sync::Arc<crate::app::TempDirGuard>,
        zip_name: String,
    },
    /// ZIP extraction failed.
    ZipExtractFailed {
        error: String,
    },
    /// A self-contained workspace archive (`.dwz`) was extracted and its recipe
    /// parsed; ready for the Replace-vs-Merge prompt. The guard keeps the
    /// extraction alive until the bundle's browser tab adopts it.
    WorkspaceBundleReady {
        path: std::path::PathBuf,
        result: Result<
            (
                std::sync::Arc<crate::app::TempDirGuard>,
                Box<crate::workspace::Workspace>,
            ),
            String,
        >,
    },
    /// The delete set for a Delete / Delete-tree tab has been enumerated on a
    /// background thread and is ready to seed the confirmation tree.
    DeleteSetReady {
        /// Identifies the Delete tab to seed. Not a tab index: tabs may be
        /// closed or reordered while the enumeration runs.
        delete_id: u64,
        /// The enumerated set, or the error to show in place of the tree.
        result: Result<Vec<DeleteTarget>, String>,
    },
    /// *Select with references…* (plan-78) or a Shift-drop (plan-81 §5.4):
    /// the outgoing-reference closure has been collected from the index.
    ReferenceClosureReady {
        target: super::reference_selection_worker::ClosureTarget,
        /// The setting it was collected with; a result for a setting the
        /// user has since toggled away from is dropped.
        complete_image_series: bool,
        result: Result<crate::backend::reference_closure::ResolvedClosure, String>,
    },
    /// A delete operation finished; the originating browser tab should be
    /// refreshed.
    DeleteDone {
        browser_id: u64,
        deleted: usize,
        failed: usize,
    },
    /// A *replace the originals* anonymization rewrote files in a folder
    /// connection. The browser tab is refreshed so the index — which still
    /// holds the original patient name and id until it is re-scanned — stops
    /// describing data that no longer exists (plan-33 §9.3).
    AnonymizeDone {
        browser_id: u64,
        written: usize,
        failed: usize,
        /// The targeted update gathered after re-indexing the rewritten files
        /// (plan-56 §2). `None` falls back to a full refresh of the tab.
        rewrite: Option<Box<Rewrite>>,
    },
    /// An attribute tab's *Save* / *Save As* finished (plan-55 §7).
    AttributeSaved {
        tab_id: TabId,
        result: Result<Box<SavedInstance>, String>,
    },
}

/// Size and modification time of a file when it was loaded, to notice that
/// someone else rewrote it before a save overwrites their change (plan-55
/// §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    pub modified: Option<std::time::SystemTime>,
    pub len: u64,
}

impl FileStamp {
    pub fn of(path: &std::path::Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

/// What makes an attribute tab editable: it was opened from a folder
/// connection whose index located the instance's file (plan-55 §1).
#[derive(Clone)]
pub(super) struct EditTarget {
    /// The folder connection's store. Held, not looked up through the browser
    /// tab, so a save still re-indexes after that tab was closed.
    pub store: std::sync::Arc<dyn crate::backend::edit::EditableStore>,
    /// The file as loaded (or last saved), for the external-change check.
    pub opened: Option<FileStamp>,
}

/// Where a bulk run's rewritten files are re-indexed and whose trees learn of
/// them (plan-56 §2). Gathered on the UI thread when the run starts.
#[derive(Clone, Default)]
pub(super) struct RewriteTargets {
    pub reindex: Option<std::sync::Arc<dyn crate::backend::edit::EditableStore>>,
    pub targets: Vec<SaveTreeTarget>,
}

/// What a bulk run's re-index found, for `apply_rewrite`.
pub(super) struct Rewrite {
    pub updates: Vec<(u64, FolderUpdate)>,
    pub touched: Vec<crate::backend::watch::TouchedSeries>,
    /// SOP Instance UIDs before and after, of every rewritten instance.
    pub sops: std::collections::HashSet<String>,
}

/// One folder connection whose index and tree a save has to update.
#[derive(Clone)]
pub(super) struct SaveTreeTarget {
    pub browser_id: u64,
    pub store: std::sync::Arc<dyn crate::backend::edit::EditableStore>,
    pub watch: std::sync::Arc<dyn crate::backend::watch::WatchableRoot>,
}

/// The result of a successful save.
pub(super) struct SavedInstance {
    pub path: std::path::PathBuf,
    /// The file re-read from disk: what the tab shows from now on.
    pub obj: DefaultDicomObject,
    pub stamp: Option<FileStamp>,
    pub save_as: bool,
    /// Nothing was written: the file was re-read, discarding the edits.
    pub reloaded: bool,
    /// Per affected browser tab: the study-level tree update.
    pub updates: Vec<(u64, FolderUpdate)>,
    /// Every series a rewrite touched — where the instance was, and where it
    /// is now.
    pub touched: Vec<crate::backend::watch::TouchedSeries>,
    /// The file lies under an open folder connection and was indexed.
    pub indexed: bool,
}

/// One alternate background image set for a KOS composite tab, carried from the
/// worker to the viewer. The volume is displayed by reslicing it onto the fixed
/// reference grid through `to_ref_inv`.
pub struct BaseImageSetMsg {
    /// Short label for the selector, e.g. `"MR (208 img)"`.
    pub label: String,
    pub study_uid: String,
    pub series_uid: String,
    pub volume: ImageVolume,
    pub iop: [f32; 6],
    /// Reference-patient → this-set-patient transform (per-pixel lookup, row-major).
    pub to_ref_inv: [[f32; 4]; 4],
    pub wc: f64,
    pub ww: f64,
    /// False when no registration path relates this set to the overlay frame; the
    /// selector shows it greyed out.
    pub placeable: bool,
}

/// Message shown in the (otherwise empty) browser tree to explain why no
/// patients are listed. Both non-error states ask the user to search.
#[derive(Clone, PartialEq)]
pub(super) enum BrowseHint {
    /// Normal browsing — show the tree (or nothing) as usual.
    None,
    /// Connected without querying (per-connection "Query on Connect" is off);
    /// the archive responded to the availability probe.
    Available(String),
    /// The user stopped the last top-level query at a check-in, after the
    /// carried number of seconds.
    Stopped(u64),
    /// The tree on screen was painted from this archive's stored snapshot
    /// (plan-46 §5) and is being brought up to date behind it — or, after
    /// *Show last known view*, is not being updated at all.
    ///
    /// A distinct state from the amber `folder_changed` dot, which means
    /// "something changed that this tree cannot show": here we know exactly
    /// what we are doing about it. Cleared once the refresh reconciles.
    Cached {
        fetched_at: std::time::SystemTime,
        /// False when the query that produced the snapshot was stopped or
        /// failed partway, so the list itself may be short.
        complete: bool,
        /// The refresh behind it failed — typically the archive could not be
        /// reached — with this error. The snapshot is then all there is, and
        /// the header must say so rather than look like an ordinary cached view.
        failure: Option<String>,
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

#[derive(Clone)]
pub(super) enum DiffSource {
    Remote {
        selection: DiffSelection,
        /// Backend the instance lives on, captured when the source was
        /// created. Diff sides fetch from their own backend, so two sources
        /// from different browser tabs can be compared.
        backend: std::sync::Arc<dyn crate::backend::DicomBackend>,
        /// Patient this instance belongs to, captured at creation. Travels with
        /// the source so a diff can decide between the patient's own tab and
        /// "Misc." without re-deriving anything.
        group: TabGroup,
    },
    Local {
        sop_uid: String,
        path: std::path::PathBuf,
        label: String,
        group: TabGroup,
    },
}

impl DiffSource {
    pub fn sop_uid(&self) -> &str {
        match self {
            DiffSource::Remote { selection, .. } => &selection.instance.sop_uid,
            DiffSource::Local { sop_uid, .. } => sop_uid,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            DiffSource::Remote { selection, .. } => &selection.label,
            DiffSource::Local { label, .. } => label,
        }
    }

    pub fn group(&self) -> &TabGroup {
        match self {
            DiffSource::Remote { group, .. } | DiffSource::Local { group, .. } => group,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpecializedViewAction {
    Registration,
    StructuredReport,
    RtPlan,
    EncapsulatedPdf,
}

impl SpecializedViewAction {
    pub fn for_instance(modality: &str, sop_class_uid: &str) -> Option<Self> {
        // By SOP Class before anything modality-based: an Encapsulated PDF
        // may carry `SR` or `OT` as its modality (plan-63 §2).
        if crate::dicomhelper::encapsulated_doc::is_encapsulated_pdf(sop_class_uid, None) {
            Some(Self::EncapsulatedPdf)
        } else if crate::backend::is_spatial_reg(modality)
            || sop_class_uid == "1.2.840.10008.5.1.4.1.1.66.1"
            || sop_class_uid == "1.2.840.10008.5.1.4.1.1.66.3"
        {
            Some(Self::Registration)
        } else if crate::backend::is_structured_report(modality)
            || sop_class_uid.starts_with("1.2.840.10008.5.1.4.1.1.88.")
        {
            Some(Self::StructuredReport)
        } else if crate::backend::is_rtplan(modality) {
            Some(Self::RtPlan)
        } else {
            None
        }
    }
}

pub(super) enum TabContent {
    Attribute {
        /// SOP Instance UID - used for deduplication.
        sop_uid: String,
        /// The downloaded file path (empty while loading).
        path: std::path::PathBuf,
        diff_source: DiffSource,
        specialized_view: Option<SpecializedViewAction>,
        viewer: Box<AttributeEditorDialog>,
        loading: bool,
        /// `Some` when opened from a folder connection: the tab may become
        /// editable once its file is located (plan-55).
        edit: Option<EditTarget>,
    },
    Mpr {
        /// Series Instance UID - used for deduplication.
        series_uid: String,
        viewer: Box<MprViewer>,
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
    /// A radial (spoke) series — images rotated about a shared axis rather than
    /// stacked along a normal, so there is no volume and no MPR.
    ///
    /// A series tab always *opens* as [`TabContent::Mpr`]: whether the data is
    /// radial can only be told from the per-instance orientations, which are
    /// not in the archive index. `finalize_completed_mpr_builds` swaps the tab
    /// over once the frames are all in and `detect_radial` fires.
    Radial {
        /// Series Instance UID — used for deduplication, same key as `Mpr` so a
        /// series cannot be opened twice under two variants.
        series_uid: String,
        /// Archive identity of the series, carried over from the MPR tab this
        /// was converted from. A workspace saves a radial tab as an ordinary
        /// series recipe: replaying it re-runs detection, which lands back
        /// here.
        provenance: Option<LoadedInstanceRef>,
        viewer: Box<RadialViewer>,
    },
    /// An RT Image series (plan-87): independent projections, each with its
    /// own beam geometry, in a filmstrip and one large view. Never a volume.
    RtImages {
        /// Series Instance UID — the same dedup key as `Mpr` and `Radial`, so
        /// a series is open at most once whichever viewer holds it.
        series_uid: String,
        /// For the workspace recipe.
        study_uid: String,
        viewer: Box<RtImageViewer>,
    },
    Diff {
        left_sop_uid: String,
        right_sop_uid: String,
        /// The two compared sources, retained so a workspace save can recover
        /// each side's archive + UIDs (the fetched objects live in `viewer`).
        left: DiffSource,
        right: DiffSource,
        viewer: Option<DicomDiffViewer>,
        loading: bool,
        error: Option<String>,
    },
    StructuredReport {
        /// SOP Instance UID – used for deduplication.
        sop_uid: String,
        diff_source: DiffSource,
        viewer: SrViewer,
        loading: bool,
    },
    /// Preview of an Encapsulated PDF instance (plan-63). Shaped like
    /// `StructuredReport`, so dedup, diff, workspaces and *View DICOM
    /// attributes* take the same paths.
    EncapsulatedPdf {
        /// SOP Instance UID – used for deduplication.
        sop_uid: String,
        diff_source: DiffSource,
        viewer: Box<crate::ui::pdf_viewer::PdfViewer>,
        loading: bool,
    },
    ExtractData {
        viewer: Box<ExtractDataTab>,
        /// Backend the scope was picked on, captured at open time like
        /// `Delete`/`Anonymize`: *Extract* must read the archive the study
        /// came from, whichever browser tab is active by then.
        backend: std::sync::Arc<dyn crate::backend::DicomBackend>,
    },
    /// The query editor (plan-83): a C-FIND built and run by hand. It names
    /// its connection by browser-tab id and resolves it on every run (D2).
    Query {
        viewer: Box<crate::ui::query_tab::QueryTab>,
    },
    /// *Tools → Generate Phantom…*: the synthetic-phantom form (plan-58).
    Phantom {
        viewer: Box<crate::ui::phantom_tab::PhantomTab>,
    },
    /// *File → Open MetaImage Folder…*: the folder's `.mha` / `.mhd` files
    /// (plan-79). Opening one makes an in-memory MPR tab.
    MetaImageList {
        viewer: Box<crate::ui::metaimage_list::MetaImageListTab>,
    },
    /// A decoded capture file (plan-65). `spill` holds the captured C-STORE
    /// instances; it is deleted once the tab and its pipeline are both gone.
    Trace {
        viewer: Box<crate::ui::trace_view::TraceViewer>,
        _spill: Option<std::sync::Arc<super::temp_dir::TempDirGuard>>,
    },
    CreateZip {
        viewer: Box<CreateZipTab>,
    },
    /// *Select instances…* (plan-67 §4): a query-only checkbox tree whose
    /// checked set goes to Trans-Move, Zip or Anonymize. Holds the backend it
    /// was opened on, like `Anonymize`: the user selected from *that* source,
    /// whatever the browser tab is connected to by the time they act.
    Selection {
        viewer: Box<crate::ui::selection_tab::SelectionTab>,
        backend: std::sync::Arc<dyn crate::backend::DicomBackend>,
        /// Browser tab the scope came from (its reference index, for
        /// Anonymize).
        browser_id: u64,
    },
    /// De-identification job (plan-33). Holds the backend the scope was
    /// enumerated on so a *replace the originals* run still targets the right
    /// archive if the user switches browser tabs before confirming, and the
    /// browser id so the tree can be refreshed once files have been rewritten.
    Anonymize {
        viewer: Box<AnonymizeTab>,
        backend: std::sync::Arc<dyn crate::backend::DicomBackend>,
        browser_id: u64,
        /// The connection's reference index (folder sources), for the check
        /// of references from outside the scope (plan-56 §4).
        references: Option<std::sync::Arc<dyn crate::backend::references::ReferenceQueryable>>,
    },
    Delete {
        viewer: Box<DeleteTab>,
        /// Backend the delete set was enumerated on, captured at open time so
        /// the delete still targets the right archive if the user switches
        /// browser tabs before confirming.
        backend: std::sync::Arc<dyn crate::backend::delete::DeleteCapable>,
        /// Browser tab the delete originated from (refreshed on completion).
        browser_id: u64,
        /// Identity of this tab for `TaskResult::DeleteSetReady`, which is
        /// delivered after the tab strip may have changed.
        delete_id: u64,
    },
    DoseReference {
        /// SOP Instance UID of the RT Plan – used for deduplication.
        sop_uid: String,
        viewer: Box<DoseRefViewer>,
        loading: bool,
    },
    /// MLC leaf/aperture inspector for an RT Plan.
    MlcLeaves {
        /// SOP Instance UID of the RT Plan – used for deduplication.
        sop_uid: String,
        viewer: Box<crate::ui::mlc_view::MlcView>,
        loading: bool,
    },
    /// FHIR subscription notifications tree. Singleton — reads its data from the
    /// app's shared `FhirState`, so it holds only view state.
    FhirNotifications {
        viewer: Box<crate::ui::fhir_notifications_view::FhirNotificationsView>,
    },
    /// A single FHIR resource (the ImagingStudy for a study), fetched from the
    /// server and shown as formatted header + raw JSON.
    FhirResource {
        /// StudyInstanceUID – used for deduplication.
        study_uid: String,
        viewer: Box<crate::ui::fhir_resource_view::FhirResourceView>,
        loading: bool,
    },
    /// The combined Series Overview / RT Bundles tab for one patient (plan-39).
    /// At most one exists per patient group — `group` (on the enclosing
    /// `ViewerTab`) is the dedup key — and it is always sorted to the front of
    /// its group's tabs (`patient_tab_strip::derive_groups`).
    PatientOverview {
        viewer: Box<crate::ui::patient_overview::PatientOverviewTab>,
        /// Backend this scope was opened against, captured at open time like
        /// `Anonymize`/`Delete` — the tab must keep working even if the user
        /// switches to a different connection tab.
        backend: std::sync::Arc<dyn crate::backend::DicomBackend>,
        /// Browser tab this scope was opened from. Card actions (View,
        /// double-click, …) switch the active browser tab to this one before
        /// dispatching, so they resolve against the tree that knows the
        /// patient rather than whatever tab happens to be active.
        browser_id: u64,
        archive_key: String,
        /// Study UIDs the Series half was run over. The refresh path (plan-43)
        /// narrows to this: a study the overview was never opened across is not
        /// silently added to the tab, because its `StudyScope` description and
        /// date would have to be invented.
        series_scope: Vec<String>,
        /// Studies with a per-study refresh in flight, so two polls naming the
        /// same study do not stack queries. Cleared by
        /// `SeriesOverviewRefreshDone`.
        series_refreshing: std::collections::HashSet<String>,
        /// The server reported a change this tab cannot apply incrementally —
        /// a study outside `series_scope`, or a truncated feed. Drives the
        /// reload banner.
        stale: bool,
        /// Shared thumbnail work queue for the in-flight Series Overview run.
        /// `None` once the pool has drained or been stopped.
        series_queue: Option<std::sync::Arc<super::series_overview::ThumbQueue>>,
        /// Cancellation handle for the in-flight Series Overview run.
        series_cancel: Option<crate::backend::QueryCancel>,
        /// Id of the thumbnail pool currently believed to be running. Stop then
        /// Resume can leave an old pool draining while a new one runs on the
        /// same generation, so completion is matched on this rather than on
        /// generation alone — otherwise the old pool's "done" would clear the
        /// new one's queue.
        series_pool_id: u64,
        /// Cancellation handle for the registration scans (plan-44). Its own,
        /// because Resume replaces `series_cancel`: a fresh run must still be
        /// able to stop a scan started before that.
        series_reg_cancel: Option<crate::backend::QueryCancel>,
        /// The RT Bundles run in flight, if any. Replacing it (the next run)
        /// or dropping it (the tab closing) cancels the run — above all its
        /// background dose-preview pass.
        rt_run: Option<super::rt_bundle_worker::RtRunHandle>,
    },
}

/// Patient demographics carried by a viewer tab so the tab can be filed under
/// a patient tab in the Viewer.
///
/// Grouping identity is `(id, name)` — see [`PatientTag::key`]; `birth_date`
/// and `sex` are display payload for the patient tab's tooltip. The archive a
/// tab came from is deliberately *not* part of the identity: the same patient
/// fetched from two connections shares one patient tab, which is what makes a
/// cross-archive reconciliation diff land in the patient's own tab.
#[derive(Clone, Debug, Default)]
pub(super) struct PatientTag {
    pub id: String,
    pub name: String,
    /// Raw DICOM date string (YYYYMMDD).
    pub birth_date: String,
    pub sex: String,
}

impl PatientTag {
    pub fn from_patient(p: &crate::backend::Patient) -> Self {
        Self {
            id: p.patient_id.clone(),
            name: p.patient_name.clone(),
            birth_date: p.birth_date.clone(),
            sex: p.sex.clone(),
        }
    }

    /// Read the four demographic attributes off a parsed instance. Missing or
    /// unreadable attributes degrade to empty strings.
    pub fn from_object(obj: &DefaultDicomObject) -> Self {
        Self::from_attrs(crate::backend::recording_backend::PatientAttrs::from_object(obj))
    }

    /// Adopt the attributes the recording backend filed for an instance, so an
    /// export's patient scope and this tab grouping resolve the same identity.
    pub fn from_attrs(a: crate::backend::recording_backend::PatientAttrs) -> Self {
        Self {
            id: a.id,
            name: a.name,
            birth_date: a.birth_date,
            sex: a.sex,
        }
    }

    /// Grouping identity: PatientID + PatientName, both trimmed. Must stay
    /// identical to [`PatientAttrs::key`](crate::backend::recording_backend::PatientAttrs::key),
    /// which a `.dwz` export filters its file manifest by.
    pub fn key(&self) -> (&str, &str) {
        (self.id.trim(), self.name.trim())
    }
}

/// Which patient tab a viewer tab is filed under.
///
/// The demographics sit behind an `Arc`: a group is cloned at every tab and
/// diff-source construction, and `TabContent` (which embeds two of them, via
/// `DiffSource`) is kept small enough that its variants stay balanced.
#[derive(Clone, Debug, Default)]
pub(super) enum TabGroup {
    Patient(std::sync::Arc<PatientTag>),
    /// Deliberately not a single patient — a diff across two patients, the FHIR
    /// notifications view, a delete set spanning patients. Shown under "Misc."
    /// and never re-homed.
    Misc,
    /// Patient not known yet. Shown under "Misc." until the object arrives; the
    /// task handler then re-homes the tab to its patient.
    #[default]
    Unresolved,
}

impl TabGroup {
    /// File a tab under a patient.
    pub fn of(tag: PatientTag) -> Self {
        TabGroup::Patient(std::sync::Arc::new(tag))
    }

    /// Demographics when this is a patient group, `None` for "Misc.".
    pub fn patient(&self) -> Option<&PatientTag> {
        match self {
            TabGroup::Patient(tag) => Some(tag),
            _ => None,
        }
    }

    /// Whether two groups belong under the same patient tab. `Misc` and
    /// `Unresolved` share the single "Misc." tab, so they compare equal.
    pub fn same_tab(&self, other: &TabGroup) -> bool {
        match (self.patient(), other.patient()) {
            (Some(a), Some(b)) => a.key() == b.key(),
            (None, None) => true,
            _ => false,
        }
    }
}

/// Stable identity of a viewer tab, never reused. Everything that refers to a
/// tab across frames (task results, pending per-tab state) holds this, never
/// a position in `instance_tabs`, which shifts when a tab is closed.
///
/// `pub(crate)` so a view can remember which tab it talks to (the defacing
/// hand-off of plan-57 §6); only the app can make one or resolve it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct TabId(u64);

impl TabId {
    /// The first id handed out.
    pub(super) const FIRST: TabId = TabId(0);

    /// The id after this one; `DicomBrowserApp::push_tab` hands them out.
    pub(super) fn next(self) -> TabId {
        TabId(self.0 + 1)
    }

    #[cfg(test)]
    pub(crate) fn for_test(n: u64) -> TabId {
        TabId(n)
    }
}

impl std::fmt::Display for TabId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// Everything a new viewer tab needs except its id, which
/// `DicomBrowserApp::push_tab` assigns.
pub(super) struct ViewerTabInit {
    pub label: String,
    pub detail: Option<String>,
    pub content: TabContent,
    pub origin_address: String,
    pub group: TabGroup,
}

impl ViewerTabInit {
    pub(super) fn into_tab(self, id: TabId) -> ViewerTab {
        let ViewerTabInit {
            label,
            detail,
            content,
            origin_address,
            group,
        } = self;
        ViewerTab {
            id,
            label,
            detail,
            content,
            origin_address,
            group,
            source_changed: false,
            load_error: None,
        }
    }
}

pub(super) struct ViewerTab {
    /// Stable identity; see [`TabId`].
    pub id: TabId,
    /// Short display label shown on the tab strip.
    pub label: String,
    /// First line of the tab's tooltip: whatever identifying information didn't
    /// fit into `label` (dates, descriptions, …). `None` while the object is
    /// still loading or when it carries nothing extra; the SOP Instance UID
    /// follows on the next line either way. Filled in from
    /// `crate::app::instance_title` once the object has been parsed.
    pub detail: Option<String>,
    pub content: TabContent,
    /// Address of the archive this tab was opened against (the active browser
    /// tab's connection at open time). Used to record which backend a tab came
    /// from when saving a workspace; empty for tabs with no archive origin.
    pub origin_address: String,
    /// Patient tab this tab is filed under. Purely a display-time partition:
    /// `instance_tabs` stays flat, and task results address tabs by `id`.
    pub group: TabGroup,
    /// An instance this tab shows was rewritten by the attribute editor after
    /// the tab loaded it (plan-55 §7.3). The tab is not reloaded behind the
    /// user's back — that would discard its view state — but says so.
    pub source_changed: bool,
    /// Why the tab's object could not be retrieved — shown in place of the
    /// empty content, so a refused retrieval is not mistaken for an empty
    /// object. `None` while loading and once loaded.
    pub load_error: Option<String>,
}

#[derive(Clone)]
pub(super) struct DiffSelection {
    pub instance: crate::backend::InstanceRef,
    pub label: String,
}
