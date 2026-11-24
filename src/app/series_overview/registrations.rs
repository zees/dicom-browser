//! The registration scan behind the Series Overview's registration view
//! (plan-44).
//!
//! Two jobs, both cached in [`crate::preview_cache`]:
//!
//! * **REG objects.** Every instance of each REG series is retrieved once and
//!   reduced to its fixed and moving sides. REGs carry no pixel data, so this is
//!   cheap even where the backend has to transfer the whole object.
//! * **Frames of reference.** Only when some REG item names a frame of
//!   reference without images: then one instance header per image series is
//!   read for its (0020,0052), so that item can link to the series in that
//!   frame. The app asks for this in a second scan, once the first has shown it
//!   is needed.

use crate::app::types::TabId;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::mem::InMemDicomObject;
use log::{debug, info, warn};

use crate::backend::{DicomBackend, QueryCancel};
use crate::model::{ParsedRegistration, RegKind, RegSide, RegistrationBatch};
use crate::preview_cache::{CachedRegistration, PreviewCache};

use crate::app::deformable_reg::{series_outside, split_items};
use crate::app::for_graph::read_item_matrix;
use crate::app::reg_worker::build_reference_maps;
use crate::app::types::TaskResult;
use crate::model::matrix4::is_identity;

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_SERIES_DATE: Tag = Tag(0x0008, 0x0021);
const TAG_CONTENT_DATE: Tag = Tag(0x0008, 0x0023);
const TAG_SERIES_TIME: Tag = Tag(0x0008, 0x0031);
const TAG_CONTENT_TIME: Tag = Tag(0x0008, 0x0033);
const TAG_SERIES_DESCRIPTION: Tag = Tag(0x0008, 0x103E);
const TAG_REFERENCED_IMAGE_SEQ: Tag = Tag(0x0008, 0x1140);
const TAG_REFERENCED_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x1155);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
/// First tag past the frame of reference: a header read for it stops here.
const TAG_AFTER_FRAME_OF_REFERENCE: Tag = Tag(0x0020, 0x0053);
const TAG_DEFORMABLE_REGISTRATION_SEQ: Tag = Tag(0x0064, 0x0002);
const TAG_SOURCE_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0064, 0x0003);
const TAG_CONTENT_LABEL: Tag = Tag(0x0070, 0x0080);
const TAG_REGISTRATION_SEQ: Tag = Tag(0x0070, 0x0308);

const SOP_REG_RIGID: &str = "1.2.840.10008.5.1.4.1.1.66.1";
const SOP_REG_DEFORMABLE: &str = "1.2.840.10008.5.1.4.1.1.66.3";

/// One series to scan.
#[derive(Debug, Clone)]
pub(in crate::app) struct SeriesRef {
    pub study_uid: String,
    pub series_uid: String,
    pub modality: String,
}

pub(in crate::app) struct RegistrationScanRequest {
    pub backend: Arc<dyn DicomBackend>,
    pub tab_id: TabId,
    pub generation: u64,
    pub archive_key: String,
    pub patient_id: String,
    /// REG series whose instances to read.
    pub reg_series: Vec<SeriesRef>,
    /// Image series whose frame of reference to read.
    pub frame_series: Vec<SeriesRef>,
    pub cancel: QueryCancel,
    pub cache: PreviewCache,
    pub tx: mpsc::Sender<TaskResult>,
    pub ctx: egui::Context,
}

/// Run one scan on its own thread and report a single
/// `SeriesOverviewRegistrations`. A cancelled scan reports nothing: only a
/// fresh run cancels, and that run has replaced the state it would land in.
pub(in crate::app) fn run_registration_scan(req: RegistrationScanRequest) {
    std::thread::spawn(move || {
        let RegistrationScanRequest {
            backend,
            tab_id,
            generation,
            archive_key,
            patient_id,
            reg_series,
            frame_series,
            cancel,
            cache,
            tx,
            ctx,
        } = req;
        let mut batch = RegistrationBatch::default();

        if !reg_series.is_empty() {
            let cached = cache.patient_registrations(&archive_key, &patient_id);
            for s in &reg_series {
                if cancel.is_cancelled() {
                    return;
                }
                let instances =
                    match backend.query_instances(&s.study_uid, &s.series_uid, &s.modality) {
                        Ok(v) => v,
                        Err(e) => {
                            warn!(
                                "[series_overview] REG series {}: instance query failed: {e}",
                                s.series_uid
                            );
                            batch.failures.push(format!(
                                "REG series {}: instance query failed: {e}",
                                s.series_uid
                            ));
                            continue;
                        }
                    };
                for inst in &instances {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let sop = &inst.sop_instance_uid;
                    let entry = match cached.get(sop) {
                        Some(entry) => entry.clone(),
                        None => {
                            let target = crate::backend::InstanceRef::new(
                                &s.study_uid,
                                &s.series_uid,
                                sop,
                                &inst.sop_class_uid,
                            );
                            let obj = match backend.get_object(&target) {
                                Ok(o) => o,
                                Err(e) => {
                                    warn!("[series_overview] REG {sop}: retrieval failed: {e}");
                                    batch
                                        .failures
                                        .push(format!("REG {sop}: retrieval failed: {e}"));
                                    continue;
                                }
                            };
                            let entry = match parse_registration(
                                &obj,
                                &s.study_uid,
                                &s.series_uid,
                                sop,
                                &inst.sop_class_uid,
                            ) {
                                Ok(p) => CachedRegistration::Linked(Box::new(p)),
                                Err(why) => {
                                    debug!("[series_overview] REG {sop} not linked: {why}");
                                    CachedRegistration::Unusable(why)
                                }
                            };
                            cache.put_registration(&archive_key, &patient_id, sop, &entry);
                            entry
                        }
                    };
                    match entry {
                        CachedRegistration::Linked(p) => batch.parsed.push(*p),
                        CachedRegistration::Unusable(why) => {
                            batch.unusable.push((sop.clone(), why))
                        }
                    }
                }
            }
        }

        if !frame_series.is_empty() {
            let cached = cache.patient_frames(&archive_key, &patient_id);
            let mut fresh = Vec::new();
            for s in &frame_series {
                if cancel.is_cancelled() {
                    return;
                }
                if let Some(frame) = cached.get(&s.series_uid) {
                    batch.frames.push((s.series_uid.clone(), frame.clone()));
                    continue;
                }
                match read_series_frame(backend.as_ref(), s) {
                    Ok(frame) => {
                        fresh.push((s.series_uid.clone(), frame.clone()));
                        batch.frames.push((s.series_uid.clone(), frame));
                    }
                    Err(e) => {
                        warn!(
                            "[series_overview] frame of reference of series {}: {e}",
                            s.series_uid
                        );
                        batch.failures.push(format!("Series {}: {e}", s.series_uid));
                    }
                }
            }
            cache.put_frames(&archive_key, &patient_id, &fresh);
        }

        info!(
            "[series_overview] registration scan: {} linked, {} unusable, {} frame(s), {} failure(s)",
            batch.parsed.len(),
            batch.unusable.len(),
            batch.frames.len(),
            batch.failures.len()
        );
        if tx
            .send(TaskResult::SeriesOverviewRegistrations {
                tab_id,
                generation,
                batch,
            })
            .is_ok()
        {
            ctx.request_repaint();
        }
    });
}

/// The frame of reference of a series, read from one instance's header.
fn read_series_frame(backend: &dyn DicomBackend, s: &SeriesRef) -> Result<String, String> {
    let instances = backend
        .query_instances(&s.study_uid, &s.series_uid, &s.modality)
        .map_err(|e| format!("instance query failed: {e}"))?;
    let first = instances.first().ok_or("series reports no instances")?;
    let obj = backend
        .get_instance_object_until(
            &s.study_uid,
            &s.series_uid,
            &first.sop_instance_uid,
            &first.sop_class_uid,
            TAG_AFTER_FRAME_OF_REFERENCE,
        )
        .map_err(|e| format!("retrieval failed: {e}"))?;
    Ok(prim_str(&obj, TAG_FRAME_OF_REFERENCE_UID))
}

/// Reduce a REG instance to its fixed and moving sides.
///
/// Only two-sided registrations are linked. A REG relating three or more image
/// sets, or one whose fixed side cannot be told from its moving side, is an
/// `Err` with the reason, which the scan caches as unusable.
pub(in crate::app) fn parse_registration(
    obj: &InMemDicomObject,
    study_uid: &str,
    series_uid: &str,
    sop_uid: &str,
    sop_class_uid: &str,
) -> Result<ParsedRegistration, String> {
    let class = match prim_str(obj, TAG_SOP_CLASS_UID) {
        c if c.is_empty() => sop_class_uid.to_owned(),
        c => c,
    };
    let (sop_to_series, _) = build_reference_maps(obj, study_uid);
    let own_frame = prim_str(obj, TAG_FRAME_OF_REFERENCE_UID);

    // Trust the SOP class; an unknown one is judged by which sequence it has.
    let deformable = class == SOP_REG_DEFORMABLE
        || (class != SOP_REG_RIGID
            && !sequence_items(obj, TAG_DEFORMABLE_REGISTRATION_SEQ).is_empty());
    let (kind, (fixed, moving)) = if deformable {
        (
            RegKind::Deformable,
            deformable_sides(obj, &own_frame, &sop_to_series)?,
        )
    } else {
        (
            RegKind::Rigid,
            rigid_sides(obj, &own_frame, &sop_to_series)?,
        )
    };

    // User-facing side names follow IHE-RO: MMRO-III (rigid) says primary /
    // secondary image set, DRRO (deformable) registered / source image.
    let (fixed_name, moving_name) = match kind {
        RegKind::Rigid => ("primary", "secondary"),
        RegKind::Deformable => ("registered", "source"),
    };
    for (name, s) in [(fixed_name, &fixed), (moving_name, &moving)] {
        if s.series_uids.is_empty() && s.for_uid.is_empty() {
            return Err(format!(
                "the {name} side names neither images nor a frame of reference"
            ));
        }
    }
    if fixed.for_uid == moving.for_uid && fixed.series_uids == moving.series_uids {
        return Err("both sides name the same image set".to_owned());
    }

    let label = match prim_str(obj, TAG_CONTENT_LABEL) {
        l if l.is_empty() => prim_str(obj, TAG_SERIES_DESCRIPTION),
        l => l,
    };
    let (date, time) = match prim_str(obj, TAG_CONTENT_DATE) {
        d if d.is_empty() => (
            prim_str(obj, TAG_SERIES_DATE),
            prim_str(obj, TAG_SERIES_TIME),
        ),
        d => (d, prim_str(obj, TAG_CONTENT_TIME)),
    };

    Ok(ParsedRegistration {
        study_uid: study_uid.to_owned(),
        series_uid: series_uid.to_owned(),
        sop_uid: sop_uid.to_owned(),
        sop_class_uid: class,
        kind,
        label,
        date,
        time,
        fixed,
        moving,
    })
}

/// `(fixed, moving)` of a Spatial Registration: the fixed side is left in
/// place, so its matrix is the identity. Where both or neither are (a
/// non-`RIGID` matrix reads as neither), the side in the REG's own frame of
/// reference is the fixed one.
fn rigid_sides(
    obj: &InMemDicomObject,
    own_frame: &str,
    sop_to_series: &HashMap<String, String>,
) -> Result<(RegSide, RegSide), String> {
    let items = sequence_items(obj, TAG_REGISTRATION_SEQ);
    let [a, b] = items else {
        return Err(format!(
            "{} Registration Sequence item(s); only a two-sided registration is linked",
            items.len()
        ));
    };
    let mut side_a = side_of(a, TAG_FRAME_OF_REFERENCE_UID, sop_to_series);
    let mut side_b = side_of(b, TAG_FRAME_OF_REFERENCE_UID, sop_to_series);
    side_a.matrix = read_item_matrix(a);
    side_b.matrix = read_item_matrix(b);
    let identity = |s: &RegSide| s.matrix.is_some_and(|m| is_identity(&m));
    let a_is_fixed = match (identity(&side_a), identity(&side_b)) {
        (true, false) => true,
        (false, true) => false,
        _ if !own_frame.is_empty() && side_a.for_uid == own_frame => true,
        _ if !own_frame.is_empty() && side_b.for_uid == own_frame => false,
        _ => {
            return Err(
                "cannot tell the primary image set from the secondary one: no single identity \
                 matrix, and neither item is in the registration's own frame of reference"
                    .to_owned(),
            );
        }
    };
    Ok(if a_is_fixed {
        (side_a, side_b)
    } else {
        (side_b, side_a)
    })
}

/// `(fixed, moving)` of a Deformable Spatial Registration: the Registered and
/// Source items as `deformable_reg::split_items` tells them apart (the grid
/// first, frames second). When no item carries the fixed set's images, the
/// images the REG references outside the moving set are taken as the fixed
/// set's.
fn deformable_sides(
    obj: &InMemDicomObject,
    own_frame: &str,
    sop_to_series: &HashMap<String, String>,
) -> Result<(RegSide, RegSide), String> {
    let items = split_items(obj, own_frame)?;
    let moving = side_of(
        items.source,
        TAG_SOURCE_FRAME_OF_REFERENCE_UID,
        sop_to_series,
    );
    let fixed = items
        .registered
        .map(|it| side_of(it, TAG_SOURCE_FRAME_OF_REFERENCE_UID, sop_to_series));
    let fixed = match fixed {
        Some(f) if !f.series_uids.is_empty() => f,
        f => {
            let series_uids =
                series_outside(sop_to_series, &moving.series_uids).unwrap_or_default();
            RegSide {
                for_uid: f
                    .map(|f| f.for_uid)
                    .filter(|f| !f.is_empty())
                    .unwrap_or_else(|| own_frame.to_owned()),
                series_uids,
                matrix: None,
            }
        }
    };
    Ok((fixed, moving))
}

/// One registration item's side: its frame of reference (read from
/// `frame_tag`) and the series its referenced images belong to.
fn side_of(
    item: &InMemDicomObject,
    frame_tag: Tag,
    sop_to_series: &HashMap<String, String>,
) -> RegSide {
    let mut series_uids: Vec<String> = Vec::new();
    for r in sequence_items(item, TAG_REFERENCED_IMAGE_SEQ) {
        let sop = prim_str(r, TAG_REFERENCED_SOP_INSTANCE_UID);
        match sop_to_series.get(&sop) {
            Some(series) if !series_uids.contains(series) => series_uids.push(series.clone()),
            Some(_) => {}
            None if !sop.is_empty() => {
                debug!("[series_overview] REG image reference {sop} is in no referenced series");
            }
            None => {}
        }
    }
    RegSide {
        for_uid: prim_str(item, frame_tag),
        series_uids,
        matrix: None,
    }
}

fn sequence_items(item: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match item.element(tag).map(|e| e.value()) {
        Ok(DicomValue::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

fn prim_str(item: &InMemDicomObject, tag: Tag) -> String {
    item.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, PrimitiveValue, VR};

    const IDENTITY: &str = "1\\0\\0\\0\\0\\1\\0\\0\\0\\0\\1\\0\\0\\0\\0\\1";
    const SHIFTED: &str = "1\\0\\0\\5\\0\\1\\0\\0\\0\\0\\1\\0\\0\\0\\0\\1";

    fn put_str(obj: &mut InMemDicomObject, tag: Tag, vr: VR, v: &str) {
        obj.put(DataElement::new(tag, vr, PrimitiveValue::from(v)));
    }

    fn put_seq(obj: &mut InMemDicomObject, tag: Tag, items: Vec<InMemDicomObject>) {
        obj.put(DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        ));
    }

    fn image_ref(sop: &str) -> InMemDicomObject {
        let mut r = InMemDicomObject::new_empty();
        put_str(&mut r, TAG_REFERENCED_SOP_INSTANCE_UID, VR::UI, sop);
        r
    }

    /// A Referenced Series Sequence item naming `series` with `sops`.
    fn ref_series(series: &str, sops: &[&str]) -> InMemDicomObject {
        let mut s = InMemDicomObject::new_empty();
        put_str(&mut s, Tag(0x0020, 0x000E), VR::UI, series);
        put_seq(
            &mut s,
            Tag(0x0008, 0x114A),
            sops.iter().map(|sop| image_ref(sop)).collect(),
        );
        s
    }

    fn rigid_item(frame: &str, sops: &[&str], matrix: Option<&str>) -> InMemDicomObject {
        let mut it = InMemDicomObject::new_empty();
        put_str(&mut it, TAG_FRAME_OF_REFERENCE_UID, VR::UI, frame);
        if !sops.is_empty() {
            put_seq(
                &mut it,
                TAG_REFERENCED_IMAGE_SEQ,
                sops.iter().map(|sop| image_ref(sop)).collect(),
            );
        }
        if let Some(m) = matrix {
            let mut mat = InMemDicomObject::new_empty();
            put_str(&mut mat, Tag(0x3006, 0x00C6), VR::DS, m);
            let mut mat_reg = InMemDicomObject::new_empty();
            put_str(&mut mat_reg, Tag(0x0070, 0x030C), VR::CS, "RIGID");
            put_seq(&mut mat_reg, Tag(0x0070, 0x030A), vec![mat]);
            put_seq(&mut it, Tag(0x0070, 0x0309), vec![mat_reg]);
        }
        it
    }

    fn reg_object(class: &str, own_frame: &str) -> InMemDicomObject {
        let mut obj = InMemDicomObject::new_empty();
        put_str(&mut obj, TAG_SOP_CLASS_UID, VR::UI, class);
        put_str(&mut obj, TAG_FRAME_OF_REFERENCE_UID, VR::UI, own_frame);
        put_str(&mut obj, TAG_CONTENT_LABEL, VR::CS, "CT_MR");
        put_str(&mut obj, TAG_CONTENT_DATE, VR::DA, "20260312");
        put_seq(
            &mut obj,
            Tag(0x0008, 0x1115),
            vec![ref_series("CT", &["ct1"]), ref_series("MR", &["mr1"])],
        );
        obj
    }

    fn parse(obj: &InMemDicomObject) -> Result<ParsedRegistration, String> {
        parse_registration(obj, "ST", "REGS", "REG1", "")
    }

    #[test]
    fn rigid_fixed_side_is_the_identity_item_whatever_its_position() {
        let mut obj = reg_object(SOP_REG_RIGID, "FOR-CT");
        put_seq(
            &mut obj,
            TAG_REGISTRATION_SEQ,
            vec![
                rigid_item("FOR-MR", &["mr1"], Some(SHIFTED)),
                rigid_item("FOR-CT", &["ct1"], Some(IDENTITY)),
            ],
        );
        let p = parse(&obj).unwrap();
        assert_eq!(p.kind, RegKind::Rigid);
        assert_eq!(p.fixed.series_uids, vec!["CT"]);
        assert_eq!(p.moving.series_uids, vec!["MR"]);
        assert_eq!(p.label, "CT_MR");
        assert_eq!(p.date, "20260312");
        // Both matrices are kept, each on its own side.
        assert!(is_identity(&p.fixed.matrix.unwrap()));
        assert_eq!(p.moving.matrix.unwrap()[0][3], 5.0);
    }

    #[test]
    fn rigid_item_without_images_is_a_frame_only_side() {
        let mut obj = reg_object(SOP_REG_RIGID, "FOR-CT");
        put_seq(
            &mut obj,
            TAG_REGISTRATION_SEQ,
            vec![
                rigid_item("FOR-CT", &[], Some(IDENTITY)),
                rigid_item("FOR-MR", &["mr1"], Some(SHIFTED)),
            ],
        );
        let p = parse(&obj).unwrap();
        assert!(p.fixed.frame_only());
        assert_eq!(p.fixed.for_uid, "FOR-CT");
        assert_eq!(p.moving.series_uids, vec!["MR"]);
    }

    #[test]
    fn rigid_without_a_single_identity_falls_back_to_the_own_frame() {
        let mut obj = reg_object(SOP_REG_RIGID, "FOR-MR");
        put_seq(
            &mut obj,
            TAG_REGISTRATION_SEQ,
            vec![
                rigid_item("FOR-CT", &["ct1"], None),
                rigid_item("FOR-MR", &["mr1"], None),
            ],
        );
        let p = parse(&obj).unwrap();
        assert_eq!(p.fixed.series_uids, vec!["MR"]);
        assert_eq!(p.moving.series_uids, vec!["CT"]);
    }

    #[test]
    fn three_sided_rigid_registration_is_unusable() {
        let mut obj = reg_object(SOP_REG_RIGID, "FOR-CT");
        put_seq(
            &mut obj,
            TAG_REGISTRATION_SEQ,
            vec![
                rigid_item("FOR-CT", &["ct1"], Some(IDENTITY)),
                rigid_item("FOR-MR", &["mr1"], Some(SHIFTED)),
                rigid_item("FOR-PT", &[], Some(SHIFTED)),
            ],
        );
        let err = parse(&obj).unwrap_err();
        assert!(err.contains("3 Registration Sequence"), "{err}");
    }

    #[test]
    fn deformable_fixed_side_is_the_registered_frame() {
        let mut obj = reg_object(SOP_REG_DEFORMABLE, "FOR-CT");
        let mut moving = InMemDicomObject::new_empty();
        put_str(
            &mut moving,
            TAG_SOURCE_FRAME_OF_REFERENCE_UID,
            VR::UI,
            "FOR-MR",
        );
        put_seq(
            &mut moving,
            TAG_REFERENCED_IMAGE_SEQ,
            vec![image_ref("mr1")],
        );
        put_seq(&mut obj, TAG_DEFORMABLE_REGISTRATION_SEQ, vec![moving]);

        let p = parse(&obj).unwrap();
        assert_eq!(p.kind, RegKind::Deformable);
        assert_eq!(p.moving.series_uids, vec!["MR"]);
        // No item for the fixed set: the other referenced series stands in.
        assert_eq!(p.fixed.series_uids, vec!["CT"]);
        assert_eq!(p.fixed.for_uid, "FOR-CT");
        assert!(p.fixed.matrix.is_none() && p.moving.matrix.is_none());
    }

    #[test]
    fn deformable_sides_by_grid_when_both_items_share_the_frame() {
        use crate::app::deformable_reg::tests::{registered_item, source_item};
        // Distortion correction style: both items in the REG's own frame, the
        // Source listed first. Frames alone cannot tell them apart.
        let mut obj = reg_object(SOP_REG_DEFORMABLE, "FOR-CT");
        put_seq(
            &mut obj,
            TAG_DEFORMABLE_REGISTRATION_SEQ,
            vec![
                source_item("FOR-CT", &["mr1"], 0.0),
                registered_item("FOR-CT", &["ct1"]),
            ],
        );
        let p = parse(&obj).unwrap();
        assert_eq!(p.moving.series_uids, vec!["MR"]);
        assert_eq!(p.fixed.series_uids, vec!["CT"]);
    }

    #[test]
    fn a_registration_without_sides_is_unusable_not_a_panic() {
        let obj = reg_object(SOP_REG_RIGID, "FOR-CT");
        assert!(parse(&obj).is_err());
    }
}
