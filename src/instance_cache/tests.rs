//! Machine-independent tests of the instance store (plan-50 §10).

use std::path::PathBuf;

use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};

use super::*;
use crate::sqlite_cache::now_secs;
use dicom_dictionary_std::tags;

pub(crate) const CT_IMAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
/// The synthetic objects' "payload": present in a complete object, absent
/// from one read up to [`PAYLOAD_STOP`].
pub(crate) const PAYLOAD_TAG: Tag = tags::ROWS;
pub(crate) const PAYLOAD_STOP: Tag = Tag(0x0028, 0x0000);

/// A small, complete Part-10 object.
pub(crate) fn test_object(study: &str, series: &str, sop: &str) -> DefaultDicomObject {
    let mut obj = InMemDicomObject::new_empty();
    let mut put = |tag, vr, value: &str| {
        obj.put(DataElement::new(tag, vr, PrimitiveValue::from(value)));
    };
    put(tags::SOP_CLASS_UID, VR::UI, CT_IMAGE);
    put(tags::SOP_INSTANCE_UID, VR::UI, sop);
    put(tags::STUDY_INSTANCE_UID, VR::UI, study);
    put(tags::SERIES_INSTANCE_UID, VR::UI, series);
    obj.put(DataElement::new(
        PAYLOAD_TAG,
        VR::US,
        PrimitiveValue::from(512_u16),
    ));
    obj.with_meta(
        FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(CT_IMAGE)
            .media_storage_sop_instance_uid(sop)
            .transfer_syntax("1.2.840.10008.1.2.1"),
    )
    .expect("meta table should build")
}

/// A fresh store in its own temp directory.
pub(crate) fn tmp_cache(tag: &str) -> (InstanceCache, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "dicom_browser_instance_cache_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (InstanceCache::at(&dir, Limits::default()), dir)
}

fn store(cache: &InstanceCache, key: &str, study: &str, series: &str, sop: &str) {
    cache.store_object(
        key,
        EntryMeta::new(study, series, sop, CT_IMAGE),
        &test_object(study, series, sop),
    );
}

fn sql(cache: &InstanceCache, statement: &str) {
    let conn = rusqlite::Connection::open(cache.db_path()).unwrap();
    conn.execute_batch(statement).unwrap();
}

fn cached(cache: &InstanceCache, key: &str, sop: &str) -> bool {
    cache.lookup(key, sop).is_some()
}

#[test]
fn a_stored_object_is_found_and_parses_complete() {
    let (cache, dir) = tmp_cache("roundtrip");
    store(&cache, "web:a", "ST", "SE", "1.1");
    cache.flush();

    let entry = cache.lookup("web:a", "1.1").expect("stored");
    assert_eq!(entry.series_uid, "SE");
    let obj = cache.open_object("web:a", "1.1", &entry, None).unwrap();
    assert!(obj.element(PAYLOAD_TAG).is_ok());
    // A header request is answered from the complete object.
    let header = cache
        .open_object("web:a", "1.1", &entry, Some(PAYLOAD_STOP))
        .unwrap();
    assert!(header.element(PAYLOAD_TAG).is_err());
    // No UID in any file name.
    let name = entry
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(!name.contains("1.1"), "{name}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_same_sop_uid_under_two_archives_stays_separate() {
    let (cache, dir) = tmp_cache("two_archives");
    store(&cache, "web:a", "ST", "SE", "1.1");
    cache.flush();
    assert!(cached(&cache, "web:a", "1.1"));
    assert!(!cached(&cache, "dimse:b", "1.1"));

    store(&cache, "dimse:b", "ST", "SE", "1.1");
    cache.flush();
    let a = cache.lookup("web:a", "1.1").unwrap();
    let b = cache.lookup("dimse:b", "1.1").unwrap();
    assert_ne!(a.path, b.path);
    cache.forget_archive("web:a");
    assert!(!cached(&cache, "web:a", "1.1"));
    assert!(cached(&cache, "dimse:b", "1.1"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_object_contradicting_its_requested_uid_is_not_stored() {
    let (cache, dir) = tmp_cache("mismatch");
    cache.store_object(
        "web:a",
        EntryMeta::new("ST", "SE", "1.1", CT_IMAGE),
        &test_object("ST", "SE", "9.9"),
    );
    cache.flush();
    assert!(!cached(&cache, "web:a", "1.1"));
    assert!(!cached(&cache, "web:a", "9.9"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn writes_for_a_switched_off_archive_are_dropped() {
    let (cache, dir) = tmp_cache("revoked");
    cache.set_archive_enabled("web:a", false);
    store(&cache, "web:a", "ST", "SE", "1.1");
    store(&cache, "web:b", "ST", "SE", "1.2");
    cache.flush();
    assert!(!cached(&cache, "web:a", "1.1"));
    assert!(cached(&cache, "web:b", "1.2"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_stored_file_is_copied_not_taken() {
    let (cache, dir) = tmp_cache("file");
    let src = dir.join("scratch.dcm");
    test_object("ST", "SE", "1.1").write_to_file(&src).unwrap();
    // A path-only retrieval may not know the SOP class; the file does.
    cache.store_file("web:a", EntryMeta::new("ST", "SE", "1.1", ""), &src);
    std::fs::remove_file(&src).unwrap();
    cache.flush();
    let entry = cache.lookup("web:a", "1.1").expect("stored");
    assert!(cache.open_object("web:a", "1.1", &entry, None).is_some());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_corrupt_blob_is_not_served_and_is_removed() {
    let (cache, dir) = tmp_cache("corrupt");
    store(&cache, "web:a", "ST", "SE", "1.1");
    cache.flush();
    let entry = cache.lookup("web:a", "1.1").unwrap();
    std::fs::write(&entry.path, b"not dicom at all").unwrap();

    assert!(cache.open_object("web:a", "1.1", &entry, None).is_none());
    assert!(!cached(&cache, "web:a", "1.1"));
    assert!(!entry.path.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_row_of_another_generation_is_not_a_hit() {
    let (cache, dir) = tmp_cache("gen");
    store(&cache, "web:a", "ST", "SE", "1.1");
    cache.flush();
    sql(
        &cache,
        &format!("UPDATE instance SET gen = {}", INSTANCE_CACHE_GEN + 1),
    );
    assert!(!cached(&cache, "web:a", "1.1"));
    assert_eq!(cache.stats().instances, 0, "and the row is gone");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn forget_studies_and_instances_are_scoped() {
    let (cache, dir) = tmp_cache("forget");
    store(&cache, "web:a", "ST1", "SE1", "1.1");
    store(&cache, "web:a", "ST1", "SE1", "1.2");
    store(&cache, "web:a", "ST2", "SE2", "2.1");
    store(&cache, "web:b", "ST1", "SE1", "1.1");
    cache.flush();

    cache.forget_studies("web:a", &["ST1".to_owned()]);
    assert!(!cached(&cache, "web:a", "1.1"));
    assert!(!cached(&cache, "web:a", "1.2"));
    assert!(cached(&cache, "web:a", "2.1"), "another study");
    assert!(cached(&cache, "web:b", "1.1"), "another archive");

    cache.forget_instances("web:a", &["2.1".to_owned()]);
    assert!(!cached(&cache, "web:a", "2.1"));
    assert!(cached(&cache, "web:b", "1.1"));

    let stats = cache.stats();
    assert_eq!((stats.instances, stats.series, stats.archives), (1, 1, 1));
    cache.clear();
    assert_eq!(cache.stats(), InstanceCacheStats::default());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn retention_goes_by_last_access_not_by_download() {
    let (cache, dir) = tmp_cache("retention");
    store(&cache, "web:a", "ST", "OLD", "1.1");
    store(&cache, "web:a", "ST", "USED", "2.1");
    cache.flush();
    let day = 86_400;
    let now = now_secs();
    // Both downloaded 60 days ago; only one of them used since.
    sql(
        &cache,
        &format!(
            "UPDATE instance SET stored_at = {old}, last_access = {old};
             UPDATE instance SET last_access = {recent} WHERE series_uid = 'USED';",
            old = now - 60 * day,
            recent = now - day
        ),
    );
    cache.set_limits(Limits::new(DEFAULT_GB, 30));
    cache.enforce_limits();
    assert!(!cached(&cache, "web:a", "1.1"));
    assert!(cached(&cache, "web:a", "2.1"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn size_eviction_drops_whole_series_lru_first_and_spares_the_grace_window() {
    let (cache, dir) = tmp_cache("evict");
    // Four series of three instances each, all the same size.
    for s in 0..4 {
        for i in 0..3 {
            store(
                &cache,
                "web:a",
                "ST",
                &format!("SE{s}"),
                &format!("{s}.{i}"),
            );
        }
    }
    cache.flush();
    let total = cache.stats().bytes;
    let per_series = total / 4;
    let now = now_secs();
    // SE0 is the oldest, SE3 was used just now (inside the grace window).
    sql(
        &cache,
        &format!(
            "UPDATE instance SET last_access = {} WHERE series_uid = 'SE0';
             UPDATE instance SET last_access = {} WHERE series_uid = 'SE1';
             UPDATE instance SET last_access = {} WHERE series_uid = 'SE2';
             UPDATE instance SET last_access = {} WHERE series_uid = 'SE3';
             UPDATE instance SET last_access = {} WHERE sop_uid = '0.2';",
            now - 4000,
            now - 3000,
            now - 2000,
            now - 10,
            now - 4000,
        ),
    );
    // Room for 2.5 series: the 90% target means two series must go.
    cache.set_limits(Limits {
        max_bytes: per_series * 5 / 2,
        retention_days: 30,
    });
    cache.enforce_limits();
    let left: Vec<bool> = (0..4)
        .map(|s| cached(&cache, "web:a", &format!("{s}.0")))
        .collect();
    assert_eq!(left, vec![false, false, true, true]);
    // Whole series: no instance of an evicted series survives.
    assert!(!cached(&cache, "web:a", "1.2"));
    assert!(cache.stats().bytes <= per_series * 5 / 2);

    // A limit below what the grace window holds evicts what it may, never
    // the series just used.
    cache.set_limits(Limits {
        max_bytes: 1,
        retention_days: 30,
    });
    cache.enforce_limits();
    assert!(!cached(&cache, "web:a", "2.0"));
    assert!(cached(&cache, "web:a", "3.0"), "inside the grace window");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reconcile_removes_orphan_files_and_rows_without_files() {
    let (cache, dir) = tmp_cache("reconcile");
    store(&cache, "web:a", "ST", "SE", "1.1");
    store(&cache, "web:a", "ST", "SE", "1.2");
    cache.flush();

    // A row whose blob vanished.
    let gone = cache.lookup("web:a", "1.2").unwrap();
    std::fs::remove_file(&gone.path).unwrap();
    // An old orphan blob and an abandoned temp file, plus a fresh orphan that
    // may be a write in progress.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let orphan = cache.blobs_dir().join("ff/ff/orphan.dcm");
    let fresh = cache.blobs_dir().join("ff/ff/fresh.dcm");
    let tmp = cache.tmp_dir().join("abandoned.dcm");
    for p in [&orphan, &fresh, &tmp] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }
    for p in [&orphan, &tmp] {
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    cache.reconcile();

    assert!(!orphan.exists());
    assert!(!tmp.exists());
    assert!(fresh.exists(), "too young to be called an orphan");
    assert!(cached(&cache, "web:a", "1.1"));
    assert_eq!(cache.stats().instances, 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bytes_are_stored_exactly_and_flagged() {
    let (cache, dir) = tmp_cache("bytes");
    let obj = test_object("ST", "SE", "1.1");
    let mut bytes = Vec::new();
    obj.write_all(&mut bytes).unwrap();
    bytes[..4].copy_from_slice(b"RAW!");
    cache.store_bytes(
        "web:a",
        EntryMeta::new("ST", "SE", "1.1", CT_IMAGE),
        &obj,
        bytes::Bytes::from(bytes.clone()),
    );
    store(&cache, "web:a", "ST", "SE", "1.2");
    cache.flush();
    let raw = cache.lookup("web:a", "1.1").unwrap();
    assert!(raw.as_received);
    assert_eq!(std::fs::read(&raw.path).unwrap(), bytes);
    assert!(!cache.lookup("web:a", "1.2").unwrap().as_received);
    // The identity check still applies.
    cache.store_bytes(
        "web:a",
        EntryMeta::new("ST", "SE", "9.9", CT_IMAGE),
        &obj,
        bytes::Bytes::from(bytes),
    );
    cache.flush();
    assert!(!cached(&cache, "web:a", "9.9"));
    let _ = std::fs::remove_dir_all(dir);
}

/// An index from before plan-74 has no `as_received` column: it is added,
/// and its rows read as re-encoded.
#[test]
fn an_old_index_gains_the_column() {
    let (cache, dir) = tmp_cache("migrate");
    store(&cache, "web:a", "ST", "SE", "1.1");
    cache.flush();
    sql(&cache, "ALTER TABLE instance DROP COLUMN as_received;");
    let entry = cache.lookup("web:a", "1.1").expect("still a hit");
    assert!(!entry.as_received);
    let _ = std::fs::remove_dir_all(dir);
}

/// A blob that cannot be deleted (on Windows: mapped by an open hex view)
/// keeps its row, so the next sweep retries instead of orphaning the file.
#[test]
fn an_undeletable_blob_keeps_its_row() {
    let (cache, dir) = tmp_cache("undeletable");
    store(&cache, "web:a", "ST", "SE", "1.1");
    cache.flush();
    let blob = cache.lookup("web:a", "1.1").unwrap().path;
    // A non-empty directory in its place: `remove_file` fails, and not
    // with NotFound.
    std::fs::remove_file(&blob).unwrap();
    std::fs::create_dir_all(blob.join("x")).unwrap();
    let rows = |cache: &InstanceCache| -> i64 {
        rusqlite::Connection::open(cache.db_path())
            .unwrap()
            .query_row("SELECT COUNT(*) FROM instance", [], |r| r.get(0))
            .unwrap()
    };
    cache.forget_instances("web:a", &["1.1".to_owned()]);
    assert_eq!(rows(&cache), 1);
    std::fs::remove_dir_all(&blob).unwrap();
    cache.forget_instances("web:a", &["1.1".to_owned()]);
    assert_eq!(rows(&cache), 0);
    let _ = std::fs::remove_dir_all(dir);
}
