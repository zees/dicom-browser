// ---------------------------------------------------------------------------
// Modality classification helpers (used by all backends)
// ---------------------------------------------------------------------------

use crate::backend::Instance;

pub fn is_rtstruct(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTSTRUCT")
}

pub fn is_rtplan(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTPLAN")
}

pub fn is_rtdose(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTDOSE")
}

pub fn is_rtimage(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("RTIMAGE")
}

pub fn is_spatial_reg(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("REG")
}

pub fn is_segmentation(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("SEG")
}

pub fn is_structured_report(modality: &str) -> bool {
    matches!(modality.to_uppercase().as_str(), "SR" | "KO")
}

/// Key Object Selection Document (modality "KO"). A subset of the structured
/// report family that curates references to other SOP instances.
pub fn is_kos(modality: &str) -> bool {
    modality.eq_ignore_ascii_case("KO")
}

/// Best-effort mapping of a SOP Class UID to a DICOM modality string, used as a
/// fallback label for referenced instances that are not present in the local
/// index (so their real Modality attribute is unavailable). Returns an empty
/// string for unrecognized classes.
pub fn modality_from_sop_class_uid(sop_class_uid: &str) -> &'static str {
    match sop_class_uid {
        "1.2.840.10008.5.1.4.1.1.2" | "1.2.840.10008.5.1.4.1.1.2.1" => "CT",
        "1.2.840.10008.5.1.4.1.1.4" | "1.2.840.10008.5.1.4.1.1.4.1" => "MR",
        "1.2.840.10008.5.1.4.1.1.128" | "1.2.840.10008.5.1.4.1.1.130" => "PT",
        "1.2.840.10008.5.1.4.1.1.20" => "NM",
        "1.2.840.10008.5.1.4.1.1.6.1" | "1.2.840.10008.5.1.4.1.1.6.2" => "US",
        "1.2.840.10008.5.1.4.1.1.1" => "CR",
        "1.2.840.10008.5.1.4.1.1.1.1" | "1.2.840.10008.5.1.4.1.1.1.1.1" => "DX",
        "1.2.840.10008.5.1.4.1.1.1.2" | "1.2.840.10008.5.1.4.1.1.1.2.1" => "MG",
        "1.2.840.10008.5.1.4.1.1.12.1" | "1.2.840.10008.5.1.4.1.1.12.1.1" => "XA",
        "1.2.840.10008.5.1.4.1.1.12.2" | "1.2.840.10008.5.1.4.1.1.12.2.1" => "RF",
        "1.2.840.10008.5.1.4.1.1.7" => "SC",
        "1.2.840.10008.5.1.4.1.1.481.3" => "RTSTRUCT",
        // RT Plan, RT Ion Plan.
        "1.2.840.10008.5.1.4.1.1.481.5" | "1.2.840.10008.5.1.4.1.1.481.8" => "RTPLAN",
        "1.2.840.10008.5.1.4.1.1.481.2" => "RTDOSE",
        "1.2.840.10008.5.1.4.1.1.481.1" => "RTIMAGE",
        "1.2.840.10008.5.1.4.1.1.66.4" => "SEG",
        "1.2.840.10008.5.1.4.1.1.66.1" | "1.2.840.10008.5.1.4.1.1.66.3" => "REG",
        "1.2.840.10008.5.1.4.1.1.88.59" => "KO",
        "1.2.840.10008.5.1.4.1.1.11.1" => "PR",
        uid if uid.starts_with("1.2.840.10008.5.1.4.1.1.88.") => "SR",
        _ => "",
    }
}

/// Whether `sop_class_uid` is an *image* storage class, for which a reference
/// closure completes the whole series (plan-78 §2). Everything that is not a
/// composite storage class, and the non-image families among them — RT objects
/// other than RT Image, SR/KO, registrations, segmentations and other
/// derived-object classes, raw data, encapsulated documents, presentation
/// states, waveforms, parametric maps — are instance-granular.
///
/// An empty or unrecognised UID outside the storage tree is `false`: completion
/// over-collects, so it is only applied where the class says it is an image.
pub fn is_image_storage(sop_class_uid: &str) -> bool {
    const STORAGE: &str = "1.2.840.10008.5.1.4.1.1.";
    let Some(rest) = sop_class_uid.trim().strip_prefix(STORAGE) else {
        return false;
    };
    let family = rest.split('.').next().unwrap_or("");
    match family {
        // RT: only RT Image (481.1) is an image.
        "481" => rest == "481.1",
        // Waveforms, presentation states, parametric map, raw data /
        // registrations / SEG / fiducials / surface seg / …, RWV mapping,
        // surface scans, SR / KO, encapsulated documents, procedure protocols.
        "9" | "11" | "30" | "66" | "67" | "68" | "88" | "104" | "200" => false,
        _ => true,
    }
}

/// Returns true for modalities that produce spatial image data
/// (i.e. where ImagePositionPatient / Rows / Columns are meaningful).
pub fn is_image_modality(modality: &str) -> bool {
    matches!(
        modality.to_uppercase().as_str(),
        "CT" | "MR"
            | "PT"
            | "NM"
            | "CR"
            | "DX"
            | "XR"
            | "RG"
            | "RF"
            | "MG"
            | "US"
            | "OT"
            | "SC"
            | "XA"
            | "XRF"
            | "ES"
            | "OP"
            | "CBCT"
            | "PX"
            | "IO"
    )
}

/// What "view this series" means for a given modality — see [`series_viewer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesViewer {
    /// Decode the instances as an image stack into an MPR volume.
    ImageStack,
    /// SEG: reconstruct all segments of the series over their source images.
    Segmentation,
    /// RTSTRUCT: contours over the referenced image set (one instance).
    StructureSet,
    /// RTDOSE: the dose grid as the primary volume (one instance).
    Dose,
    /// REG: the registration-transformed secondary volume (one instance).
    Registration,
    /// KO: composite of the referenced content (one instance).
    KeyObject,
    /// RTPLAN: MLC leaves and dose references (one instance, two entries).
    RtPlan,
    /// RTIMAGE: independent projection images (DRR, portal, …), each with its
    /// own beam geometry. Never a stack, so never the MPR (plan-87).
    RtImageSet,
}

/// The viewer a series of this modality opens, or `None` when there is no
/// series-level viewer for it (SR, PR, …) and the context menu should not offer
/// one.
///
/// Unrecognised and empty modality strings fail *open* (`ImageStack`): the
/// modality vocabulary is open-ended and some backends omit Modality (0008,0060)
/// entirely, and hiding the only route to the data is worse than a viewer that
/// reports "no image data". The non-viewable set is therefore an explicit list.
pub fn series_viewer(modality: &str) -> Option<SeriesViewer> {
    // RTIMAGE is an image SOP class, it is only kept out of `is_image_modality`
    // because that predicate also drives ImagePositionPatient-based sorting.
    // Its images are projections with a geometry each, not slices of one
    // volume, so it has a viewer of its own (plan-87).
    if is_rtimage(modality) {
        return Some(SeriesViewer::RtImageSet);
    }
    if is_image_modality(modality) {
        return Some(SeriesViewer::ImageStack);
    }
    if is_segmentation(modality) {
        return Some(SeriesViewer::Segmentation);
    }
    if is_rtstruct(modality) {
        return Some(SeriesViewer::StructureSet);
    }
    if is_rtdose(modality) {
        return Some(SeriesViewer::Dose);
    }
    if is_spatial_reg(modality) {
        return Some(SeriesViewer::Registration);
    }
    if is_kos(modality) {
        return Some(SeriesViewer::KeyObject);
    }
    if is_rtplan(modality) {
        return Some(SeriesViewer::RtPlan);
    }
    match modality.to_uppercase().as_str() {
        // Known, and known to have no spatial viewer. "RT" is the retired
        // radiotherapy modality; vendors still put it on raw-data and
        // parametric-map objects, which are not image stacks.
        "SR" | "PR" | "KEY" | "AU" | "DOC" | "FID" | "PLAN" | "RESP" | "HD" | "ECG" | "EPS"
        | "HC" | "LS" | "SMR" | "STAIN" | "TG" | "RT" | "RTRECORD" | "RWV" => None,
        _ => Some(SeriesViewer::ImageStack),
    }
}

/// The parameter an imaging series' instances are ordered (and labelled) by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceSort {
    /// ImagePositionPatient z-position (the slice position).
    ImagePosition,
    /// Instance Number.
    InstanceNumber,
    /// SOP Instance UID.
    SopInstanceUid,
}

/// Extract the z-component (third value) of ImagePositionPatient (0020,0032)
/// from an instance's attributes, if present and parseable. The value is stored
/// as the DICOM multi-value string "x\y\z"; the z position is the third element.
fn image_position_z(inst: &Instance) -> Option<f64> {
    image_position_z_str(inst)?.parse::<f64>().ok()
}

/// The raw z-component string of ImagePositionPatient (0020,0032) for display,
/// if present (see [`image_position_z`] for the format). Kept as the original
/// string so the value shown matches the file exactly, without float rounding.
pub fn image_position_z_str(inst: &Instance) -> Option<String> {
    let ipp = inst.attributes.iter().find(|a| a.tag == "(0020,0032)")?;
    let z = ipp.value.split('\\').nth(2)?.trim();
    (!z.is_empty()).then(|| z.to_owned())
}

/// Decide which parameter the instances of a series should be ordered by.
///
/// Priority (see the module-level ordering rules):
/// 1. [`InstanceSort::ImagePosition`] – image modality with a z-position on
///    every instance.
/// 2. [`InstanceSort::InstanceNumber`] – every instance has a numeric Instance
///    Number.
/// 3. [`InstanceSort::SopInstanceUid`] – fallback.
pub fn instance_sort_key(modality: &str, instances: &[Instance]) -> InstanceSort {
    if is_image_modality(modality)
        && !instances.is_empty()
        && instances.iter().all(|i| image_position_z(i).is_some())
    {
        InstanceSort::ImagePosition
    } else if !instances.is_empty()
        && instances
            .iter()
            .all(|i| i.instance_number.trim().parse::<i64>().is_ok())
    {
        InstanceSort::InstanceNumber
    } else {
        InstanceSort::SopInstanceUid
    }
}

/// Order the instances of an imaging series for display in the tree, by the
/// parameter chosen by [`instance_sort_key`]. SOP Instance UID is used as a
/// stable tie-breaker within each ordering.
///
/// Only applied to image modalities (see [`is_image_modality`]); other series
/// (e.g. RTSTRUCT/RTPLAN) keep the order the backend returned them in.
pub fn sort_instances(instances: &mut [Instance], modality: &str) {
    if !is_image_modality(modality) {
        return;
    }
    match instance_sort_key(modality, instances) {
        InstanceSort::ImagePosition => instances.sort_by(|a, b| {
            image_position_z(a)
                .partial_cmp(&image_position_z(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.sop_instance_uid.cmp(&b.sop_instance_uid))
        }),
        InstanceSort::InstanceNumber => instances.sort_by(|a, b| {
            let na = a.instance_number.trim().parse::<i64>().unwrap_or(i64::MAX);
            let nb = b.instance_number.trim().parse::<i64>().unwrap_or(i64::MAX);
            na.cmp(&nb)
                .then_with(|| a.sop_instance_uid.cmp(&b.sop_instance_uid))
        }),
        InstanceSort::SopInstanceUid => {
            instances.sort_by(|a, b| a.sop_instance_uid.cmp(&b.sop_instance_uid))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_modalities_view_as_stack() {
        for m in ["CT", "MR", "pt", "US", "DX", "SC"] {
            assert_eq!(series_viewer(m), Some(SeriesViewer::ImageStack), "{m}");
        }
    }

    #[test]
    fn rt_images_are_an_image_set_not_a_stack() {
        for m in ["RTIMAGE", "rtimage", "RtImage"] {
            assert_eq!(series_viewer(m), Some(SeriesViewer::RtImageSet), "{m}");
        }
    }

    #[test]
    fn rt_and_derived_objects_map_to_their_viewers() {
        assert_eq!(series_viewer("SEG"), Some(SeriesViewer::Segmentation));
        assert_eq!(series_viewer("RTSTRUCT"), Some(SeriesViewer::StructureSet));
        assert_eq!(series_viewer("RTDOSE"), Some(SeriesViewer::Dose));
        assert_eq!(series_viewer("REG"), Some(SeriesViewer::Registration));
        assert_eq!(series_viewer("KO"), Some(SeriesViewer::KeyObject));
        assert_eq!(series_viewer("RTPLAN"), Some(SeriesViewer::RtPlan));
        // Case-insensitive, like every other predicate in this module.
        assert_eq!(series_viewer("rtplan"), Some(SeriesViewer::RtPlan));
    }

    #[test]
    fn non_viewable_modalities_have_no_viewer() {
        for m in ["SR", "sr", "PR", "AU", "DOC", "ECG", "RT", "RTRECORD"] {
            assert_eq!(series_viewer(m), None, "{m}");
        }
    }

    #[test]
    fn image_storage_classes() {
        for uid in [
            "1.2.840.10008.5.1.4.1.1.2",      // CT
            "1.2.840.10008.5.1.4.1.1.4",      // MR
            "1.2.840.10008.5.1.4.1.1.128",    // PET
            "1.2.840.10008.5.1.4.1.1.481.1",  // RT Image
            "1.2.840.10008.5.1.4.1.1.7",      // SC
            "1.2.840.10008.5.1.4.1.1.2.1",    // Enhanced CT
            " 1.2.840.10008.5.1.4.1.1.12.1 ", // XA, padded
        ] {
            assert!(is_image_storage(uid), "{uid}");
        }
        for uid in [
            "",
            "1.2.840.10008.5.1.4.1.1.481.2",  // RT Dose
            "1.2.840.10008.5.1.4.1.1.481.3",  // RT Struct
            "1.2.840.10008.5.1.4.1.1.481.5",  // RT Plan
            "1.2.840.10008.5.1.4.1.1.481.10", // RT Physician Intent
            "1.2.840.10008.5.1.4.1.1.66",     // Raw Data
            "1.2.840.10008.5.1.4.1.1.66.1",   // REG
            "1.2.840.10008.5.1.4.1.1.66.3",   // Deformable REG
            "1.2.840.10008.5.1.4.1.1.66.4",   // SEG
            "1.2.840.10008.5.1.4.1.1.88.59",  // KO
            "1.2.840.10008.5.1.4.1.1.88.22",  // Enhanced SR
            "1.2.840.10008.5.1.4.1.1.104.1",  // Encapsulated PDF
            "1.2.840.10008.5.1.4.1.1.104.2",  // Encapsulated CDA
            "1.2.840.10008.5.1.4.1.1.30",     // Parametric Map
            "1.2.840.10008.5.1.4.1.1.11.1",   // GSPS
            "1.2.840.10008.5.1.4.38.1",       // Hanging Protocol
        ] {
            assert!(!is_image_storage(uid), "{uid}");
        }
    }

    #[test]
    fn unknown_and_empty_modalities_fail_open() {
        assert_eq!(series_viewer(""), Some(SeriesViewer::ImageStack));
        assert_eq!(series_viewer("XYZZY"), Some(SeriesViewer::ImageStack));
    }
}
