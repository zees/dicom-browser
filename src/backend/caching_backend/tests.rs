//! The decorator against a fake backend that counts what reaches it
//! (plan-50 §10).

use std::sync::Mutex;

use super::*;
use crate::instance_cache::tests::{CT_IMAGE, PAYLOAD_STOP, PAYLOAD_TAG, test_object, tmp_cache};

const STUDY: &str = "ST";
const SERIES: &str = "SE";

#[derive(Default)]
struct Calls {
    single: usize,
    /// SOP UIDs of every `get_instance_objects` batch, in call order.
    batches: Vec<Vec<String>>,
    series: usize,
    files: Vec<Vec<String>>,
}

/// A remote archive holding one series, `0..n`.
struct Fake {
    sops: Vec<String>,
    calls: Mutex<Calls>,
    prefers_series: bool,
    query_fails: bool,
}

impl Fake {
    fn new(n: usize) -> Self {
        Self {
            sops: (0..n).map(|i| format!("1.{i}")).collect(),
            calls: Mutex::new(Calls::default()),
            prefers_series: false,
            query_fails: false,
        }
    }

    /// The archive's object, honouring `stop_tag` the way DICOMweb does.
    fn object(sop: &str, stop_tag: Option<Tag>) -> DefaultDicomObject {
        let mut obj = test_object(STUDY, SERIES, sop);
        if stop_tag.is_some_and(|t| t <= PAYLOAD_TAG) {
            obj.remove_element(PAYLOAD_TAG);
        }
        obj
    }

    fn calls(&self) -> std::sync::MutexGuard<'_, Calls> {
        self.calls.lock().unwrap()
    }
}

impl DicomBackend for Fake {
    fn name(&self) -> &str {
        "fake"
    }
    fn query_studies(&self, _: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        Ok(Vec::new())
    }
    fn query_series(&self, _: &str) -> Result<Vec<Series>, BackendError> {
        Ok(Vec::new())
    }
    fn query_instances(&self, _: &str, _: &str, _: &str) -> Result<Vec<Instance>, BackendError> {
        if self.query_fails {
            return Err(BackendError("no IMAGE level".to_owned()));
        }
        Ok(self
            .sops
            .iter()
            .map(|sop| Instance {
                sop_instance_uid: sop.clone(),
                sop_class_uid: CT_IMAGE.to_owned(),
                instance_number: String::new(),
                attributes: Vec::new(),
            })
            .collect())
    }
    fn get_instance_object(
        &self,
        _: &str,
        _: &str,
        sop: &str,
        _: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.calls().single += 1;
        Ok(Self::object(sop, None))
    }
    fn get_instance_object_until(
        &self,
        _: &str,
        _: &str,
        sop: &str,
        _: &str,
        stop_tag: Tag,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.calls().single += 1;
        Ok(Self::object(sop, Some(stop_tag)))
    }
    fn get_instance_object_raw(
        &self,
        _: &str,
        _: &str,
        sop: &str,
        _: &str,
    ) -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError> {
        self.calls().single += 1;
        let bytes = bytes::Bytes::from(received_bytes(sop));
        let raw = RawInstance::received(
            bytes,
            crate::dicomhelper::raw_bytes::Transport::DicomwebPart10,
            "1.2.840.10008.1.2.1",
        );
        Ok((Self::object(sop, None), Some(raw)))
    }
    /// Delivers in reverse — completion order is not submission order.
    fn get_instance_objects(
        &self,
        items: &[InstanceRef],
        stop_tag: Option<Tag>,
        on_instance: &mut dyn FnMut(RetrieveOutcome),
    ) -> Result<(), BackendError> {
        self.calls()
            .batches
            .push(items.iter().map(|i| i.sop_uid.clone()).collect());
        for (index, item) in items.iter().enumerate().rev() {
            on_instance(RetrieveOutcome {
                item,
                index,
                object: Ok(Self::object(&item.sop_uid, stop_tag)),
            });
        }
        Ok(())
    }
    fn get_instance_files(&self, items: &[InstanceRef], on_file: &mut OnBatchResult<'_, PathBuf>) {
        self.calls()
            .files
            .push(items.iter().map(|i| i.sop_uid.clone()).collect());
        for (index, item) in items.iter().enumerate() {
            let path = super::super::write_scratch_file(&Self::object(&item.sop_uid, None));
            on_file(index, item, path);
        }
    }
    fn get_series_objects_with_total(
        &self,
        _: &str,
        _: &str,
        on_total: &mut dyn FnMut(usize),
        on_instance: &mut dyn FnMut(DefaultDicomObject),
    ) -> Result<(), BackendError> {
        self.calls().series += 1;
        on_total(self.sops.len());
        for sop in &self.sops {
            on_instance(Self::object(sop, None));
        }
        Ok(())
    }
    fn prefers_series_batches(&self) -> bool {
        self.prefers_series
    }
    fn store_instance(&self, _: &std::path::Path) -> Result<(), BackendError> {
        Ok(())
    }
    fn store_instance_object(&self, _: &DefaultDicomObject) -> Result<(), BackendError> {
        Ok(())
    }
}

/// The bytes the fake archive "sends": a Part-10 file whose preamble no
/// re-encoding would write, so a blob holding it was stored as received.
fn received_bytes(sop: &str) -> Vec<u8> {
    let mut out = Vec::new();
    Fake::object(sop, None).write_all(&mut out).unwrap();
    out[..8].copy_from_slice(b"RECEIVED");
    out
}

/// The fake behind a decorator on a fresh store.
fn setup(tag: &str, fake: Fake) -> (Arc<Fake>, CachingBackend, InstanceCache, PathBuf) {
    let (cache, dir) = tmp_cache(&format!("deco_{tag}"));
    let fake = Arc::new(fake);
    let deco = CachingBackend::new(
        Arc::clone(&fake) as Arc<dyn DicomBackend>,
        cache.clone(),
        "web:fake".to_owned(),
    );
    (fake, deco, cache, dir)
}

fn get(deco: &CachingBackend, sop: &str) -> DefaultDicomObject {
    deco.get_instance_object(STUDY, SERIES, sop, CT_IMAGE)
        .unwrap()
}

fn refs(sops: &[&str]) -> Vec<InstanceRef> {
    sops.iter()
        .map(|s| InstanceRef::new(STUDY, SERIES, *s, CT_IMAGE))
        .collect()
}

fn warm(deco: &CachingBackend, cache: &InstanceCache, sops: &[&str]) {
    for sop in sops {
        get(deco, sop);
    }
    cache.flush();
}

/// Run the series path, returning `(on_total values, delivered SOP UIDs)`.
fn load_series(deco: &CachingBackend) -> (Vec<usize>, Vec<String>) {
    let mut totals = Vec::new();
    let mut got = Vec::new();
    deco.get_series_objects_with_total(STUDY, SERIES, &mut |n| totals.push(n), &mut |obj| {
        got.push(sop_uid_of(&obj))
    })
    .unwrap();
    got.sort();
    (totals, got)
}

#[test]
fn a_second_retrieval_does_not_reach_the_archive() {
    let (fake, deco, cache, dir) = setup("second", Fake::new(1));
    get(&deco, "1.0");
    cache.flush();
    let obj = get(&deco, "1.0");
    assert_eq!(fake.calls().single, 1);
    assert!(obj.element(PAYLOAD_TAG).is_ok(), "served complete");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_stop_tag_retrieval_is_never_stored() {
    let (fake, deco, cache, dir) = setup("stop", Fake::new(1));
    let header = deco
        .get_instance_object_until(STUDY, SERIES, "1.0", CT_IMAGE, PAYLOAD_STOP)
        .unwrap();
    assert!(header.element(PAYLOAD_TAG).is_err());
    let mut n = 0;
    deco.get_instance_objects(&refs(&["1.0"]), Some(PAYLOAD_STOP), &mut |_| n += 1)
        .unwrap();
    assert_eq!(n, 1);
    cache.flush();
    assert!(cache.lookup("web:fake", "1.0").is_none());

    // The full retrieval afterwards still goes to the archive, and is whole.
    let full = get(&deco, "1.0");
    assert!(full.element(PAYLOAD_TAG).is_ok());
    assert_eq!(fake.calls().single, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_header_request_is_served_from_a_complete_cached_object() {
    let (fake, deco, cache, dir) = setup("header", Fake::new(1));
    warm(&deco, &cache, &["1.0"]);
    let header = deco
        .get_instance_object_until(STUDY, SERIES, "1.0", CT_IMAGE, PAYLOAD_STOP)
        .unwrap();
    assert!(
        header.element(PAYLOAD_TAG).is_err(),
        "parsed up to the stop tag"
    );
    assert_eq!(fake.calls().single, 1, "no second trip to the archive");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_mixed_batch_reports_the_callers_indices_and_sends_misses_as_one_batch() {
    let (fake, deco, cache, dir) = setup("mixed", Fake::new(6));
    warm(&deco, &cache, &["1.1", "1.4"]);
    let items = refs(&["1.0", "1.1", "1.2", "1.3", "1.4", "1.5"]);

    let mut seen = vec![0usize; items.len()];
    deco.get_instance_objects(&items, None, &mut |out| {
        assert_eq!(out.item.sop_uid, items[out.index].sop_uid);
        assert_eq!(sop_uid_of(out.object.as_ref().unwrap()), out.item.sop_uid);
        seen[out.index] += 1;
    })
    .unwrap();

    assert_eq!(seen, vec![1; 6], "every item exactly once");
    assert_eq!(
        fake.calls().batches,
        vec![vec!["1.0", "1.2", "1.3", "1.5"]],
        "only the misses, in one batch"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn batch_misses_are_written_through_and_hit_next_time() {
    let (fake, deco, cache, dir) = setup("batch_write", Fake::new(3));
    let items = refs(&["1.0", "1.1", "1.2"]);
    deco.get_instance_objects(&items, None, &mut |_| {})
        .unwrap();
    cache.flush();
    deco.get_instance_objects(&items, None, &mut |_| {})
        .unwrap();
    assert_eq!(fake.calls().batches.len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn files_hand_out_cache_paths_and_cache_scratch_copies() {
    let (fake, deco, cache, dir) = setup("files", Fake::new(2));
    let items = refs(&["1.0", "1.1"]);
    let mut first = Vec::new();
    deco.get_instance_files(&items, &mut |i, _, r| first.push((i, r.unwrap())));
    cache.flush();
    for (_, path) in &first {
        assert!(super::super::is_scratch_retrieval(path));
        let _ = std::fs::remove_file(path); // as a caller would
    }

    let mut second = Vec::new();
    deco.get_instance_files(&items, &mut |i, _, r| second.push((i, r.unwrap())));
    assert_eq!(fake.calls().files.len(), 1, "second call served from cache");
    for (_, path) in &second {
        assert!(path.starts_with(cache.dir()));
        assert!(
            !super::super::is_scratch_retrieval(path),
            "callers must leave it alone"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn series_with_no_hits_uses_the_archives_series_retrieval() {
    let (fake, deco, cache, dir) = setup("series_cold", Fake::new(4));
    let (totals, got) = load_series(&deco);
    assert_eq!(totals, vec![4]);
    assert_eq!(got.len(), 4);
    assert_eq!(fake.calls().series, 1);
    assert!(fake.calls().batches.is_empty(), "not broken into instances");
    cache.flush();

    // …and the second open is served entirely from disk.
    let (totals, got) = load_series(&deco);
    assert_eq!(totals, vec![4]);
    assert_eq!(got, vec!["1.0", "1.1", "1.2", "1.3"]);
    assert_eq!(fake.calls().series, 1);
    assert!(fake.calls().batches.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_partial_series_fetches_only_the_misses() {
    let (fake, deco, cache, dir) = setup("series_partial", Fake::new(4));
    warm(&deco, &cache, &["1.0", "1.1", "1.2"]);
    let (totals, got) = load_series(&deco);
    assert_eq!(totals, vec![4]);
    assert_eq!(got, vec!["1.0", "1.1", "1.2", "1.3"]);
    assert_eq!(fake.calls().series, 0);
    assert_eq!(fake.calls().batches, vec![vec!["1.3"]]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_mostly_missing_series_on_a_series_mode_archive_moves_the_whole_series_once() {
    let mut fake = Fake::new(4);
    fake.prefers_series = true;
    let (fake, deco, cache, dir) = setup("series_move", fake);
    warm(&deco, &cache, &["1.0"]);

    let (totals, got) = load_series(&deco);
    assert_eq!(totals, vec![4], "on_total exactly once");
    assert_eq!(
        got,
        vec!["1.0", "1.1", "1.2", "1.3"],
        "the cached slice is not delivered twice"
    );
    assert_eq!(fake.calls().series, 1);
    assert!(fake.calls().batches.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_mostly_cached_series_on_a_series_mode_archive_fetches_only_the_misses() {
    let mut fake = Fake::new(4);
    fake.prefers_series = true;
    let (fake, deco, cache, dir) = setup("series_move_few", fake);
    warm(&deco, &cache, &["1.0", "1.1", "1.2"]);
    let (_, got) = load_series(&deco);
    assert_eq!(got.len(), 4);
    assert_eq!(fake.calls().series, 0);
    assert_eq!(fake.calls().batches, vec![vec!["1.3"]]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_series_whose_instance_query_fails_is_delegated_as_is() {
    let mut fake = Fake::new(3);
    fake.query_fails = true;
    let (fake, deco, cache, dir) = setup("series_noquery", fake);
    warm(&deco, &cache, &["1.0"]);
    let (totals, got) = load_series(&deco);
    assert_eq!(totals, vec![3]);
    assert_eq!(got.len(), 3);
    assert_eq!(fake.calls().series, 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_corrupt_cached_file_falls_through_to_the_archive() {
    let (fake, deco, cache, dir) = setup("corrupt", Fake::new(1));
    warm(&deco, &cache, &["1.0"]);
    let entry = cache.lookup("web:fake", "1.0").unwrap();
    std::fs::write(&entry.path, b"garbage").unwrap();

    let obj = get(&deco, "1.0");
    assert!(obj.element(PAYLOAD_TAG).is_ok());
    assert_eq!(fake.calls().single, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn received_bytes_are_cached_as_they_arrived() {
    let (fake, deco, cache, dir) = setup("raw_miss", Fake::new(1));
    let (obj, raw) = deco
        .get_instance_object_raw(STUDY, SERIES, "1.0", CT_IMAGE)
        .unwrap();
    assert_eq!(sop_uid_of(&obj), "1.0");
    // Returned unchanged: whole, for the caller to cut.
    let raw = raw.expect("bytes");
    assert_eq!(raw.full_bytes().unwrap()[..], received_bytes("1.0")[..]);
    cache.flush();

    let entry = cache.lookup("web:fake", "1.0").expect("stored");
    assert!(entry.as_received);
    assert_eq!(std::fs::read(&entry.path).unwrap(), received_bytes("1.0"));

    // A hit is the blob, flagged, and never reaches the archive.
    let (_, raw) = deco
        .get_instance_object_raw(STUDY, SERIES, "1.0", CT_IMAGE)
        .unwrap();
    let raw = raw.expect("bytes");
    assert_eq!(fake.calls().single, 1);
    assert_eq!(raw.origin, RawOrigin::Cached { as_received: true });
    assert_eq!(raw.bytes.path(), Some(entry.path.as_path()));
    let raw = raw.prepare().unwrap();
    assert_eq!(raw.bytes.slice(0..8), Some(&b"RECEIVED"[..]));
    drop(raw);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_object_cached_without_bytes_reads_as_re_encoded() {
    let (_fake, deco, cache, dir) = setup("raw_old", Fake::new(1));
    // The plain path re-encodes, as every entry before plan-74 was written.
    get(&deco, "1.0");
    cache.flush();
    let (_, raw) = deco
        .get_instance_object_raw(STUDY, SERIES, "1.0", CT_IMAGE)
        .unwrap();
    assert_eq!(
        raw.expect("bytes").origin,
        RawOrigin::Cached { as_received: false }
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Both decorators pass the bytes through: a wrapper relying on the trait
/// default would silently return none.
#[test]
fn the_recorder_and_the_cache_forward_raw_bytes() {
    use crate::backend::recording_backend::{InstanceRecord, RecordingBackend};
    let (_fake, deco, _cache, dir) = setup("raw_forward", Fake::new(1));
    let record = Arc::new(InstanceRecord::default());
    let recorder = RecordingBackend::new(Arc::new(deco), Arc::clone(&record));
    let (_, raw) = recorder
        .get_instance_object_raw(STUDY, SERIES, "1.0", CT_IMAGE)
        .unwrap();
    assert!(raw.and_then(|r| r.full_bytes().cloned()).is_some());
    assert_eq!(record.snapshot().len(), 1, "recorded like the object call");
    let _ = std::fs::remove_dir_all(dir);
}
