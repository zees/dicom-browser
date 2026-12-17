//! The decorator against a fake archive, reporting into a recorder instead
//! of the global audit trail.

use std::sync::Mutex;

use dicom_core::{DataElement, PrimitiveValue, VR};

use super::*;
use crate::backend::caching_backend::CachingBackend;
use crate::backend::{StoreItem, StoreOutcome};
use crate::instance_cache::tests::{CT_IMAGE, test_object, tmp_cache};

const STUDY: &str = "1.2.3";
const SERIES: &str = "1.2.3.4";

/// `(direction, patient id, study, sop class, ok)` of every report.
type Report = (Direction, String, String, String, bool);

#[derive(Default)]
struct Recorder {
    on: bool,
    seen: Mutex<Vec<Report>>,
}

impl TransferSink for Recorder {
    fn enabled(&self) -> bool {
        self.on
    }

    fn transferred(&self, _role: &Role, direction: Direction, moved: Moved, ok: bool) {
        self.seen.lock().unwrap().push((
            direction,
            moved.patient.id,
            moved.study_uid,
            moved.sop_class,
            ok,
        ));
    }
}

/// An archive that serves any instance and refuses to store `"bad"`.
struct Archive;

fn object(sop: &str) -> DefaultDicomObject {
    let mut obj = test_object(STUDY, SERIES, sop);
    obj.put(DataElement::new(
        tags::PATIENT_ID,
        VR::LO,
        PrimitiveValue::from("PAT-1"),
    ));
    obj
}

impl DicomBackend for Archive {
    fn name(&self) -> &str {
        "archive"
    }
    fn query_studies(&self, _: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        Ok(Vec::new())
    }
    fn query_series(&self, _: &str) -> Result<Vec<Series>, BackendError> {
        Ok(Vec::new())
    }
    fn query_instances(&self, _: &str, _: &str, _: &str) -> Result<Vec<Instance>, BackendError> {
        Ok(Vec::new())
    }
    fn get_instance_object(
        &self,
        _: &str,
        _: &str,
        sop: &str,
        _: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        if sop == "missing" {
            return Err(BackendError("not found".to_owned()));
        }
        Ok(object(sop))
    }
    fn store_instance(&self, _: &Path) -> Result<(), BackendError> {
        Ok(())
    }
    fn store_instance_object(&self, obj: &DefaultDicomObject) -> Result<(), BackendError> {
        if prim_str(obj, tags::SOP_INSTANCE_UID) == "bad" {
            return Err(BackendError("refused".to_owned()));
        }
        Ok(())
    }
}

fn audited(on: bool) -> (AuditingBackend, Arc<Recorder>) {
    with_role(on, Role::Peer(Peer::dimse("PACS@pacs.example:104")))
}

fn with_role(on: bool, role: Role) -> (AuditingBackend, Arc<Recorder>) {
    let recorder = Arc::new(Recorder {
        on,
        ..Default::default()
    });
    let backend = AuditingBackend {
        inner: Arc::new(Archive),
        role,
        sink: Arc::clone(&recorder) as Arc<dyn TransferSink>,
    };
    (backend, recorder)
}

/// A folder target: what is stored into it is exported; reading from it is
/// no transfer.
#[test]
fn a_folder_reports_stores_only() {
    let (b, r) = with_role(true, Role::Media("file:///D:/out".to_owned()));
    b.get_instance_object(STUDY, SERIES, "1", CT_IMAGE).unwrap();
    b.store_instance_object(&object("2")).unwrap();
    let directions: Vec<_> = seen(&r).into_iter().map(|s| s.0).collect();
    assert_eq!(directions, [Direction::Sent]);
}

fn seen(r: &Recorder) -> Vec<Report> {
    r.seen.lock().unwrap().clone()
}

fn received(sop_class: &str) -> Report {
    (
        Direction::Received,
        "PAT-1".to_owned(),
        STUDY.to_owned(),
        sop_class.to_owned(),
        true,
    )
}

#[test]
fn retrieves_report_the_patient_study_and_class() {
    let (b, r) = audited(true);
    b.get_instance_object(STUDY, SERIES, "1", CT_IMAGE).unwrap();
    let items = [
        InstanceRef::new(STUDY, SERIES, "2", CT_IMAGE),
        InstanceRef::new(STUDY, SERIES, "missing", CT_IMAGE),
    ];
    b.get_instance_objects(&items, None, &mut |_| {}).unwrap();
    assert_eq!(
        seen(&r),
        [received(CT_IMAGE), received(CT_IMAGE)],
        "a failed retrieve moved nothing"
    );
}

#[test]
fn stores_report_each_outcome_matched_by_instance_number() {
    let (b, r) = audited(true);
    // Two instances share an InstanceNumber; outcomes are matched in order.
    let mut items = ["ok-1", "bad", "ok-2"].into_iter().map(|sop| StoreItem {
        number: "7".to_owned(),
        object: Ok(object(sop)),
    });
    let mut outcomes: Vec<StoreOutcome> = Vec::new();
    let fetch_failed = StoreItem {
        number: "8".to_owned(),
        object: Err("fetch failed".to_owned()),
    };
    let mut items = items.by_ref().chain(std::iter::once(fetch_failed));
    let _ = b.store_shard(CT_IMAGE, &[], &mut items, &mut |o| outcomes.push(o));
    assert_eq!(outcomes.len(), 4);
    let oks: Vec<_> = seen(&r).into_iter().map(|s| (s.0, s.4)).collect();
    assert_eq!(
        oks,
        [
            (Direction::Sent, true),
            (Direction::Sent, false),
            (Direction::Sent, true)
        ],
        "the instance that never left is not reported"
    );
}

#[test]
fn nothing_is_read_or_reported_while_atna_mode_is_off() {
    let (b, r) = audited(false);
    b.get_instance_object(STUDY, SERIES, "1", CT_IMAGE).unwrap();
    b.store_instance_object(&object("1")).unwrap();
    assert!(seen(&r).is_empty());
}

/// Decision 6: the decorator sits under the instance cache, so a cache hit
/// is no transfer.
#[test]
fn a_cache_hit_is_not_a_transfer() {
    let (b, r) = audited(true);
    let (cache, dir) = tmp_cache("audit_cache_hit");
    let cached = CachingBackend::new(Arc::new(b), cache.clone(), "dimse:audit".to_owned());
    cached
        .get_instance_object(STUDY, SERIES, "1", CT_IMAGE)
        .unwrap();
    // The cache stores in the background.
    cache.flush();
    cached
        .get_instance_object(STUDY, SERIES, "1", CT_IMAGE)
        .unwrap();
    assert_eq!(
        seen(&r).len(),
        1,
        "only the first retrieve crossed the wire"
    );
    let _ = std::fs::remove_dir_all(dir);
}
