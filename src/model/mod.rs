pub mod cursor;
pub mod deface;
pub mod deformation_field;
pub mod extract_data;
pub mod fluence;
pub mod image_volume;
pub mod matrix4;
pub mod metaimage;
pub mod mlc_dynamics;
pub mod mr_acquisition;
pub mod object_download;
pub mod overlay;
pub mod overview_view;
pub mod patient_position;
pub mod pdf_doc;
pub mod pdf_text;
pub mod phantom;
pub mod phantom_structures;
pub mod radial_series;
pub mod raw_frame;
pub mod registration_graph;
pub mod rigid_transform;
pub mod rt_bundle;
pub mod rt_bundle_detail;
pub mod rt_dose_ref;
pub mod rt_image;
pub mod rt_plan;
pub mod seg_mask;
pub mod series_overview;
pub mod slice_lattice;
pub mod structures;
pub mod timeline;
pub mod volume_geometry;
pub mod windowing;

// Convenient re-exports used throughout the crate.
pub use cursor::Cursor3D;
pub use deformation_field::{
    DeformableInfo, DeformableMapping, DeformationField, DeformationGrid, FieldStats, RegMapping,
};
pub use fluence::{
    FluenceGrid, FluenceMap, FluenceOptions, FluenceStats, compute_fluence, empty_map,
};
pub use image_volume::{ImageVolume, SliceOrigin};
pub use mlc_dynamics::{BeamDynamics, LeafSpeed, SegmentDynamics, beam_dynamics};
pub use mr_acquisition::{AnatomicRegion, MrAcquisition, SequenceWeighting};
pub use object_download::ObjectDownload;
pub use overlay::{
    Colormap, DOSE_EXT_MAGENTA, DOSE_EXT_WHITE, DecodedDose, DoseColorStop, OverlayLayer,
    default_dose_stops, extend_dose_stops,
};
pub use overview_view::{
    OverviewSort, OverviewViewMode, OverviewViewOptions, sort_key as overview_sort_key,
};
pub use patient_position::PatientPosition;
pub use radial_series::{RadialSeries, Spoke, detect_radial};
pub use raw_frame::RawFrame;
pub use registration_graph::{
    ImageSetCandidate, ParsedRegistration, RegKind, RegLink, RegPartner, RegSide, RegTree,
    RegistrationBatch, RegistrationState, Unplaceable, build_forest, partners_of,
    registered_image_sets,
};
pub use rigid_transform::{RigidAdjustment, RigidComponents, decompose_rigid};
pub use rt_bundle::{
    BaselineImageSeries, BaselineInfo, BundleRtImage, DoseEncoding, DoseFrame, DoseGrid,
    DosePlacement, KosInfo, KosRefInfo, PlanDoseTopology, RtBundle, RtBundlePhase, RtBundleState,
    RtDoseInfo, RtFetchProgress, RtFetchStage, RtImageLocations, RtImageRef, RtPlanImageRef,
    RtPlanInfo, RtPreviewPass, RtStructInfo, RtTransferProgress, assemble_bundles,
    classify_plan_doses, extents_identical, extents_overlap, located_plan_images,
};
pub use rt_bundle_detail::{
    BeamSummary, DoseRefSummary, FractionGroupSummary, RoiGroup, RoiLink, RoiSummary,
    RtObjectDetail, RtPlanDetail, RtStructDetail,
};
pub use rt_dose_ref::{BeamDoseContribution, DoseReferenceEntry, DoseReferenceOverview};
pub use rt_image::{
    BeamToImageMap, ImageToBeamMap, RtImage2d, RtImageBld, RtImageExposure, RtImageHeader,
    RtImageKind, RtImageMlc, RtImagePlane, bld_to_gantry, field_outline, image_shown_at,
    magnification_to_iso, rotate_cs, rt_image_to_iso_plane,
};
pub use rt_plan::{
    BeamTrajectory, DosimeterUnit, LEAF_MOVE_EPS_MM, MetersetSource, MetersetUnit, MlcEncoding,
    MlcStrip, PlanPatient, PlanSite, PlanSiteCode, RtControlPoint, RtDoseRefPoint, RtMlcDefinition,
    RtMlcLayer, RtPlan, RtPlanBeam, RtPrescriptionTarget, Run, SegmentMeterset,
};
pub use series_overview::{
    SeriesOverviewPhase, SeriesOverviewState, SeriesPreviewRow, ThumbImage, ThumbState,
    sort_newest_first,
};
pub use slice_lattice::{SliceLattice, StackLayout, plan_slice_lattice};
pub use structures::{
    ContourGeometricType, ContourGeometry, ContourSamplingMetadata, RoiKind, SamplingGeometry,
    SamplingGeometrySource, SegMask, Structure3D, StructureGeometry, StructureSource,
};
pub use volume_geometry::{RowBlend, SliceAxis, SliceRaster, VolumeGeometry};
pub use windowing::{compute_auto_window, frame_to_color_image, hu_slice_to_color_image};
