//! Round-trip and scoping tests for the RT bundle cache.

use std::path::PathBuf;

use crate::backend::InstanceRef;
use std::sync::Arc;

use crate::model::{
    DoseEncoding, DoseGrid, KosInfo, KosRefInfo, RoiSummary, RtDoseInfo, RtImageRef,
    RtObjectDetail, RtPlanInfo, RtStructDetail, RtStructInfo,
};

use super::{DetailRow, PreviewBlob, QueryVerdict, RtBundleCache, RtKind};

struct TempCache {
    cache: RtBundleCache,
    dir: PathBuf,
}

impl Drop for TempCache {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn tmp_cache(tag: &str) -> TempCache {
    let dir = std::env::temp_dir().join(format!(
        "dicom_browser_rt_cache_test_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    TempCache {
        cache: RtBundleCache::at(dir.join("rt_bundle_cache.db")),
        dir,
    }
}

fn plan(sop: &str, ref_ss: Option<&str>) -> RtPlanInfo {
    RtPlanInfo {
        sop_uid: sop.to_owned(),
        study_uid: "ST1".to_owned(),
        series_uid: "SE1".to_owned(),
        sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.5".to_owned(),
        plan_label: "Plan A".to_owned(),
        plan_name: "prostate_vmat".to_owned(),
        plan_date: "20260115".to_owned(),
        plan_time: "143022.000".to_owned(),
        num_tx_beams: Some(4),
        referenced_rtstruct_uid: ref_ss.map(str::to_owned),
    }
}

fn structure(sop: &str) -> RtStructInfo {
    RtStructInfo {
        sop_uid: sop.to_owned(),
        study_uid: "ST1".to_owned(),
        series_uid: "SE2".to_owned(),
        sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.3".to_owned(),
        ss_label: "Organs at risk".to_owned(),
        ss_date: "20260114".to_owned(),
        ss_time: "091500".to_owned(),
        num_rois: 23,
        referenced_images: vec![image_ref("CT1"), image_ref("CT2")].into(),
    }
}

fn image_ref(sop: &str) -> RtImageRef {
    RtImageRef {
        study_uid: "ST1".to_owned(),
        series_uid: "SE_CT".to_owned(),
        sop_uid: sop.to_owned(),
        sop_class_uid: "1.2.840.10008.5.1.4.1.1.2".to_owned(),
    }
}

fn dose(sop: &str, extent: Option<([f32; 3], [f32; 3])>, beam: Option<i32>) -> RtDoseInfo {
    RtDoseInfo {
        sop_uid: sop.to_owned(),
        study_uid: "ST1".to_owned(),
        series_uid: "SE3".to_owned(),
        sop_class_uid: "1.2.840.10008.5.1.4.1.1.481.2".to_owned(),
        dose_comment: "Composite".to_owned(),
        dose_type: "PHYSICAL".to_owned(),
        dose_summation_type: "PLAN".to_owned(),
        referenced_plan_uid: Some("P1".to_owned()),
        referenced_rtstruct_uid: None,
        referenced_beam_number: beam,
        frame_of_reference_uid: "1.2.3.FOR".to_owned(),
        extent_mm: extent,
        grid: None,
        dose_units: String::new(),
        encoding: crate::model::DoseEncoding::RtDose,
        content_label: String::new(),
    }
}

const STUDIES: [&str; 1] = ["ST1"];

fn studies() -> Vec<String> {
    STUDIES.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn plan_round_trip() {
    let t = tmp_cache("plan");
    t.cache.put_plans("k", &[plan("P1", Some("SS1"))]);
    let scope = t.cache.scope_rows("k", &studies());
    let got = scope.plans.get("P1").expect("plan row");
    assert_eq!(got.plan_label, "Plan A");
    assert_eq!(got.plan_name, "prostate_vmat");
    assert_eq!(got.num_tx_beams, Some(4));
    assert_eq!(got.referenced_rtstruct_uid.as_deref(), Some("SS1"));
    assert_eq!(got.series_uid, "SE1");
}

/// An unknown beam count (a plan without fraction groups) reads back unknown,
/// not as 0.
#[test]
fn an_unknown_tx_beam_count_round_trips_as_none() {
    let t = tmp_cache("plan_no_count");
    let mut p = plan("P1", None);
    p.num_tx_beams = None;
    t.cache.put_plans("k", &[p]);
    assert_eq!(
        t.cache.scope_rows("k", &studies()).plans["P1"].num_tx_beams,
        None
    );
}

/// A cache written before plans counted their treatment beams gains the
/// column on open, and its older plan rows stay invisible, so every plan is
/// read again once rather than served with the old count.
#[test]
fn a_cache_from_before_tx_beam_counts_is_migrated() {
    let t = tmp_cache("migrate_plan_tx_beams");
    let path = t.dir.join("rt_bundle_cache.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE rt_plan (
                archive_key TEXT NOT NULL, sop_uid TEXT NOT NULL,
                study_uid TEXT NOT NULL DEFAULT '', series_uid TEXT NOT NULL DEFAULT '',
                sop_class_uid TEXT NOT NULL DEFAULT '', state TEXT NOT NULL DEFAULT 'ok',
                fetch_error TEXT NOT NULL DEFAULT '', scan_gen INTEGER NOT NULL,
                built_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL,
                last_seen_at INTEGER NOT NULL,
                plan_label TEXT NOT NULL DEFAULT '', plan_name TEXT NOT NULL DEFAULT '',
                plan_date TEXT NOT NULL DEFAULT '', plan_time TEXT NOT NULL DEFAULT '',
                num_beams INTEGER NOT NULL DEFAULT 0,
                ref_rtstruct_uid TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (archive_key, sop_uid)
            );
            INSERT INTO rt_plan (archive_key, sop_uid, study_uid, scan_gen, built_at,
                                 last_used_at, last_seen_at)
            VALUES ('k', 'OLD', 'ST1', 4, 0, 0, 0);",
        )
        .unwrap();
    }

    assert!(
        t.cache.scope_rows("k", &studies()).plans.is_empty(),
        "a generation-4 plan row must not be served"
    );
    t.cache.put_plans("k", &[plan("P1", None)]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.plans["P1"].num_tx_beams, Some(4));
}

/// Verdicts are kept per archive and kind, and Rescan, a re-check and
/// forgetting the archive all clear them.
#[test]
fn query_verdicts_round_trip_and_are_forgotten() {
    let t = tmp_cache("verdicts");
    assert_eq!(t.cache.query_verdict("k", RtKind::Struct), None);
    t.cache
        .set_query_verdict("k", RtKind::Struct, QueryVerdict::Verified);
    t.cache
        .set_query_verdict("k", RtKind::Dose, QueryVerdict::Unsupported);
    t.cache
        .set_query_verdict("other", RtKind::Struct, QueryVerdict::Unsupported);
    assert_eq!(
        t.cache.query_verdict("k", RtKind::Struct),
        Some(QueryVerdict::Verified)
    );
    assert_eq!(
        t.cache.query_verdict("k", RtKind::Dose),
        Some(QueryVerdict::Unsupported)
    );
    assert_eq!(t.cache.query_verdict("k", RtKind::Plan), None);

    // Rescan of any scope in the archive re-checks the archive.
    t.cache.forget_studies("k", &studies());
    assert_eq!(t.cache.query_verdict("k", RtKind::Struct), None);
    assert_eq!(
        t.cache.query_verdict("other", RtKind::Struct),
        Some(QueryVerdict::Unsupported),
        "another archive keeps its verdict"
    );
    t.cache.forget_archive("other");
    assert_eq!(t.cache.query_verdict("other", RtKind::Struct), None);
}

/// An absent reference is stored as `''` and must read back as `None`, not as
/// an empty-string UID that would then match nothing during assembly.
#[test]
fn absent_reference_round_trips_as_none() {
    let t = tmp_cache("noref");
    t.cache.put_plans("k", &[plan("P1", None)]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.plans["P1"].referenced_rtstruct_uid, None);
}

#[test]
fn struct_round_trip() {
    let t = tmp_cache("struct");
    t.cache.put_structs("k", &[structure("SS1")]);
    let scope = t.cache.scope_rows("k", &studies());
    let got = scope.structs.get("SS1").expect("struct row");
    assert_eq!(got.ss_label, "Organs at risk");
    assert_eq!(got.num_rois, 23);
    assert_eq!(got.ss_date, "20260114");
    assert_eq!(
        &*got.referenced_images,
        &[image_ref("CT1"), image_ref("CT2")],
        "image references round-trip in order"
    );
}

#[test]
fn a_struct_without_image_references_reads_back_empty() {
    let t = tmp_cache("struct_no_refs");
    let mut s = structure("SS1");
    s.referenced_images = Default::default();
    t.cache.put_structs("k", &[s]);
    let scope = t.cache.scope_rows("k", &studies());
    assert!(scope.structs["SS1"].referenced_images.is_empty());
}

#[test]
fn unreadable_image_references_degrade_to_unknown() {
    assert!(super::read::decode_image_refs("not json").is_empty());
    assert!(super::read::decode_image_refs("").is_empty());
}

/// A cache written before `ref_images` existed gains the column on open, and
/// its old-generation rows stay invisible rather than reading as "no images".
#[test]
fn a_cache_from_before_image_references_is_migrated() {
    let t = tmp_cache("migrate_ref_images");
    let path = t.dir.join("rt_bundle_cache.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE rt_struct (
                archive_key TEXT NOT NULL, sop_uid TEXT NOT NULL,
                study_uid TEXT NOT NULL DEFAULT '', series_uid TEXT NOT NULL DEFAULT '',
                sop_class_uid TEXT NOT NULL DEFAULT '', state TEXT NOT NULL DEFAULT 'ok',
                fetch_error TEXT NOT NULL DEFAULT '', scan_gen INTEGER NOT NULL,
                built_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL,
                last_seen_at INTEGER NOT NULL,
                ss_label TEXT NOT NULL DEFAULT '', ss_date TEXT NOT NULL DEFAULT '',
                ss_time TEXT NOT NULL DEFAULT '', num_rois INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (archive_key, sop_uid)
            );
            INSERT INTO rt_struct (archive_key, sop_uid, study_uid, scan_gen, built_at,
                                   last_used_at, last_seen_at)
            VALUES ('k', 'OLD', 'ST1', 1, 0, 0, 0);",
        )
        .unwrap();
    }

    assert!(
        t.cache.scope_rows("k", &studies()).structs.is_empty(),
        "a generation-1 row must not be served"
    );
    t.cache.put_structs("k", &[structure("SS1")]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.structs["SS1"].referenced_images.len(), 2);
}

#[test]
fn dose_round_trip_with_extent() {
    let t = tmp_cache("dose");
    let extent = ([-100.5, -50.0, 12.25], [100.5, 50.0, 212.25]);
    t.cache.put_doses("k", &[dose("D1", Some(extent), Some(3))]);
    let scope = t.cache.scope_rows("k", &studies());
    let got = scope.doses.get("D1").expect("dose row");
    assert_eq!(got.extent_mm, Some(extent));
    assert_eq!(got.referenced_beam_number, Some(3));
    assert_eq!(got.referenced_plan_uid.as_deref(), Some("P1"));
    assert_eq!(got.referenced_rtstruct_uid, None);
    assert_eq!(got.frame_of_reference_uid, "1.2.3.FOR");
}

#[test]
fn dose_grid_and_units_round_trip() {
    let t = tmp_cache("dosegrid");
    let mut d = dose("D1", None, None);
    d.grid = Some(DoseGrid {
        cols: 120,
        rows: 98,
        frames: 75,
        pixel_spacing_mm: Some([2.5, 2.5]),
        slice_step_mm: Some(3.0),
    });
    d.dose_units = "GY".to_owned();
    t.cache.put_doses("k", &[d.clone(), dose("D2", None, None)]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.doses["D1"].grid, d.grid);
    assert_eq!(scope.doses["D1"].dose_units, "GY");
    assert_eq!(scope.doses["D2"].grid, None, "unknown grid stays unknown");
}

/// A dose Parametric Map keeps its encoding and Content Label (plan-73).
#[test]
fn dose_map_encoding_and_label_round_trip() {
    let t = tmp_cache("dosemap");
    let mut d = dose("PM1", None, None);
    d.encoding = DoseEncoding::ParametricMap;
    d.content_label = "RTPLAN_DOSE".to_owned();
    t.cache.put_doses("k", &[d, dose("D2", None, None)]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.doses["PM1"].encoding, DoseEncoding::ParametricMap);
    assert_eq!(scope.doses["PM1"].content_label, "RTPLAN_DOSE");
    assert_eq!(scope.doses["D2"].encoding, DoseEncoding::RtDose);
}

/// A current-generation `rt_dose` row written before the plan-73 columns
/// existed gains them on open and reads back as the RT Dose it is — no rescan.
#[test]
fn an_rt_dose_row_from_before_dose_maps_reads_back_as_rt_dose() {
    let t = tmp_cache("migrate_dose_maps");
    let path = t.dir.join("rt_bundle_cache.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE rt_dose (
                archive_key TEXT NOT NULL, sop_uid TEXT NOT NULL,
                study_uid TEXT NOT NULL DEFAULT '', series_uid TEXT NOT NULL DEFAULT '',
                sop_class_uid TEXT NOT NULL DEFAULT '', state TEXT NOT NULL DEFAULT 'ok',
                fetch_error TEXT NOT NULL DEFAULT '', scan_gen INTEGER NOT NULL,
                built_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL,
                last_seen_at INTEGER NOT NULL,
                dose_comment TEXT NOT NULL DEFAULT '', dose_type TEXT NOT NULL DEFAULT '',
                dose_summation_type TEXT NOT NULL DEFAULT '',
                ref_plan_uid TEXT NOT NULL DEFAULT '', ref_rtstruct_uid TEXT NOT NULL DEFAULT '',
                ref_beam_number INTEGER, frame_of_reference_uid TEXT NOT NULL DEFAULT '',
                ext_min_x REAL, ext_min_y REAL, ext_min_z REAL,
                ext_max_x REAL, ext_max_y REAL, ext_max_z REAL,
                grid TEXT NOT NULL DEFAULT '', dose_units TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (archive_key, sop_uid)
            );
            INSERT INTO rt_dose (archive_key, sop_uid, study_uid, scan_gen, built_at,
                                 last_used_at, last_seen_at, dose_summation_type)
            VALUES ('k', 'OLD', 'ST1', {}, 0, 0, 0, 'PLAN');",
            super::RT_SCAN_GEN
        ))
        .unwrap();
    }
    let scope = t.cache.scope_rows("k", &studies());
    let old = scope.doses.get("OLD").expect("the row is still served");
    assert_eq!(old.encoding, DoseEncoding::RtDose);
    assert_eq!(old.content_label, "");
    assert_eq!(old.dose_summation_type, "PLAN");
}

fn kos(sop: &str) -> KosInfo {
    KosInfo {
        sop_uid: sop.to_owned(),
        study_uid: "ST1".to_owned(),
        series_uid: "SE_KO".to_owned(),
        sop_class_uid: "1.2.840.10008.5.1.4.1.1.88.59".to_owned(),
        title: "Clinical Baseline".to_owned(),
        series_description: "ClinicalBaselines".to_owned(),
        content_date: "20260512".to_owned(),
        content_time: "104812".to_owned(),
        instance_number: Some(2),
        refs: vec![
            KosRefInfo {
                sop_uid: "PM1".to_owned(),
                sop_class_uid: "1.2.840.10008.5.1.4.1.1.30".to_owned(),
                study_uid: "ST1".to_owned(),
                series_uid: "SE_RT".to_owned(),
            },
            KosRefInfo {
                sop_uid: "NESTED".to_owned(),
                sop_class_uid: "1.2.840.10008.5.1.4.1.1.88.59".to_owned(),
                study_uid: String::new(),
                series_uid: String::new(),
            },
        ],
    }
}

/// A Key Object Selection round-trips with its references, counts as known,
/// and goes with its study on Rescan (plan-73).
#[test]
fn kos_round_trip_and_rescan() {
    let t = tmp_cache("kos");
    let mut bare = kos("K2");
    bare.instance_number = None;
    bare.refs.clear();
    t.cache.put_kos("k", &[kos("K1"), bare.clone()]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.kos["K1"], kos("K1"));
    assert_eq!(scope.kos["K2"], bare);
    assert!(scope.knows("K1"));
    assert_eq!(scope.series_of("K1"), Some("SE_KO"));
    t.cache.forget_studies("k", &studies());
    assert!(t.cache.scope_rows("k", &studies()).kos.is_empty());
}

/// Unknown geometry is six NULLs, and must not read back as a zero box.
#[test]
fn dose_without_extent_round_trips_as_none() {
    let t = tmp_cache("noextent");
    t.cache.put_doses("k", &[dose("D1", None, None)]);
    let scope = t.cache.scope_rows("k", &studies());
    assert_eq!(scope.doses["D1"].extent_mm, None);
    assert_eq!(scope.doses["D1"].referenced_beam_number, None);
}

/// A failed retrieval is remembered as a failure, counts as "known", and does
/// not appear among the usable infos.
#[test]
fn failure_round_trips_and_counts_as_known() {
    let t = tmp_cache("failure");
    let item = InstanceRef::new("ST1", "SE3", "D1", "1.2.840.10008.5.1.4.1.1.481.2");
    t.cache
        .put_failure("k", RtKind::Dose, &item, "association rejected");
    let scope = t.cache.scope_rows("k", &studies());
    assert!(scope.doses.is_empty());
    assert_eq!(scope.failed["D1"].message, "association rejected");
    assert_eq!(scope.failed["D1"].series_uid, "SE3");
    assert!(scope.knows("D1"));
}

/// The same SOP UID under two archives is two independent rows: the whole point
/// of keying on the archive. Neither read can see the other.
#[test]
fn archives_are_isolated() {
    let t = tmp_cache("archives");
    let mut a = plan("P1", Some("SS_A"));
    a.plan_label = "Archive A plan".to_owned();
    let mut b = plan("P1", Some("SS_B"));
    b.plan_label = "Archive B plan".to_owned();
    t.cache.put_plans("dimse:pacs", &[a]);
    t.cache.put_plans("fs:/export", &[b]);

    assert_eq!(
        t.cache.scope_rows("dimse:pacs", &studies()).plans["P1"].plan_label,
        "Archive A plan"
    );
    assert_eq!(
        t.cache.scope_rows("fs:/export", &studies()).plans["P1"].plan_label,
        "Archive B plan"
    );
}

/// Opening a scope on a second archive that holds less must leave the first
/// archive's rows untouched — no cross-archive cache wiping.
#[test]
fn partial_archive_does_not_disturb_complete_one() {
    let t = tmp_cache("partial");
    t.cache.put_plans("dimse:pacs", &[plan("P1", Some("SS1"))]);
    t.cache.put_structs("dimse:pacs", &[structure("SS1")]);
    t.cache.put_doses("dimse:pacs", &[dose("D1", None, None)]);

    // The export holds only the structure set, and gets scanned.
    t.cache.put_structs("fs:/export", &[structure("SS1")]);
    t.cache.mark_seen("fs:/export", &["SS1".to_owned()]);

    let pacs = t.cache.scope_rows("dimse:pacs", &studies());
    assert_eq!(pacs.plans.len(), 1);
    assert_eq!(pacs.structs.len(), 1);
    assert_eq!(pacs.doses.len(), 1);

    let export = t.cache.scope_rows("fs:/export", &studies());
    assert!(export.plans.is_empty() && export.doses.is_empty());
    assert_eq!(export.structs.len(), 1);
}

/// Rows are scoped by study: a scope that does not include a study never sees
/// its rows, and an empty scope reads nothing at all.
#[test]
fn rows_are_scoped_by_study() {
    let t = tmp_cache("studyscope");
    let mut other = plan("P2", None);
    other.study_uid = "ST2".to_owned();
    t.cache.put_plans("k", &[plan("P1", None), other]);

    let only_st1 = t.cache.scope_rows("k", &studies());
    assert_eq!(only_st1.plans.len(), 1);
    assert!(only_st1.plans.contains_key("P1"));

    let both = t
        .cache
        .scope_rows("k", &["ST1".to_owned(), "ST2".to_owned()]);
    assert_eq!(both.plans.len(), 2);

    assert!(t.cache.scope_rows("k", &[]).is_empty());
}

/// Rescan drops the scope's rows outright — the one place a user action deletes.
#[test]
fn forget_studies_clears_the_scope() {
    let t = tmp_cache("forget");
    t.cache.put_plans("k", &[plan("P1", Some("SS1"))]);
    t.cache.put_structs("k", &[structure("SS1")]);
    t.cache.forget_studies("k", &studies());
    assert!(t.cache.scope_rows("k", &studies()).is_empty());
}

/// `mark_seen` must never delete the rows it was not given: a UID missing from
/// one live query may simply be invisible to that session.
#[test]
fn mark_seen_leaves_unlisted_rows_alone() {
    let t = tmp_cache("markseen");
    t.cache.put_plans("k", &[plan("P1", None)]);
    t.cache.put_structs("k", &[structure("SS1")]);
    t.cache.mark_seen("k", &["P1".to_owned()]);
    let scope = t.cache.scope_rows("k", &studies());
    assert!(scope.plans.contains_key("P1"));
    assert!(
        scope.structs.contains_key("SS1"),
        "an unlisted row must survive"
    );
}

/// Rows written under a different scan generation are invisible on read and
/// swept by prune.
#[test]
fn stale_generation_is_hidden_and_pruned() {
    let t = tmp_cache("gen");
    t.cache.put_plans("k", &[plan("P1", None)]);
    // Simulate a generation bump by rewriting the stored generation.
    {
        let conn = super::schema::open_db(t.cache.path()).unwrap();
        conn.execute("UPDATE rt_plan SET scan_gen = 999", [])
            .unwrap();
    }
    assert!(t.cache.scope_rows("k", &studies()).plans.is_empty());

    t.cache
        .prune(super::DEFAULT_MAX_ROWS, super::DEFAULT_MAX_UNSEEN_DAYS);
    assert_eq!(t.cache.stats().rows, 0);
}

/// Rows no live query has confirmed for long enough are dropped by prune —
/// the only path that removes a genuinely deleted object.
#[test]
fn long_unseen_rows_are_pruned() {
    let t = tmp_cache("unseen");
    t.cache.put_plans("k", &[plan("P1", None)]);
    t.cache.put_structs("k", &[structure("SS1")]);
    {
        // Age the plan past the window; leave the structure set fresh.
        let conn = super::schema::open_db(t.cache.path()).unwrap();
        conn.execute("UPDATE rt_plan SET last_seen_at = 0", [])
            .unwrap();
    }
    t.cache.prune(super::DEFAULT_MAX_ROWS, 30);
    let scope = t.cache.scope_rows("k", &studies());
    assert!(scope.plans.is_empty());
    assert!(scope.structs.contains_key("SS1"));
}

#[test]
fn clear_empties_every_table() {
    let t = tmp_cache("clear");
    t.cache.put_plans("k", &[plan("P1", None)]);
    t.cache.put_structs("k", &[structure("SS1")]);
    t.cache.put_doses("k", &[dose("D1", None, None)]);
    assert_eq!(t.cache.stats().rows, 3);
    t.cache.clear();
    assert_eq!(t.cache.stats().rows, 0);
}

/// Deleting a connection evicts that archive's rows and only that archive's:
/// the same patient cached from another archive is untouched.
#[test]
fn forget_archive_is_scoped_to_one_archive() {
    let t = tmp_cache("forgetarchive");
    t.cache.put_plans("dimse:pacs", &[plan("P1", Some("SS1"))]);
    t.cache.put_structs("dimse:pacs", &[structure("SS1")]);
    t.cache.put_doses("dimse:pacs", &[dose("D1", None, None)]);
    t.cache.put_plans("fs:/export", &[plan("P1", Some("SS1"))]);

    t.cache.forget_archive("dimse:pacs");

    assert!(t.cache.scope_rows("dimse:pacs", &studies()).is_empty());
    assert_eq!(t.cache.scope_rows("fs:/export", &studies()).plans.len(), 1);
}

/// Failure rows go with the rest — an archive that is gone leaves nothing.
#[test]
fn forget_archive_drops_failures_too() {
    let t = tmp_cache("forgetfail");
    let item = InstanceRef::new("ST1", "SE3", "D1", "1.2.840.10008.5.1.4.1.1.481.2");
    t.cache.put_failure("k", RtKind::Dose, &item, "boom");
    t.cache.forget_archive("k");
    assert_eq!(t.cache.stats().rows, 0);
}

// ---------------------------------------------------------------------------
// Card previews
// ---------------------------------------------------------------------------

fn blob(sop: &str, study: &str, byte: u8) -> PreviewBlob {
    PreviewBlob {
        sop_uid: sop.to_owned(),
        study_uid: study.to_owned(),
        png: vec![byte; 16],
        w: 128,
        h: 96,
    }
}

#[test]
fn preview_round_trips() {
    let t = tmp_cache("preview_round_trip");
    t.cache.put_previews("arch", &[blob("D1", "ST1", 7)]);
    let got = t.cache.previews("arch", &["D1".to_owned()]);
    assert_eq!(got.get("D1"), Some(&blob("D1", "ST1", 7)));
}

#[test]
fn an_unknown_uid_is_simply_absent() {
    let t = tmp_cache("preview_missing");
    t.cache.put_previews("arch", &[blob("D1", "ST1", 7)]);
    let got = t
        .cache
        .previews("arch", &["D1".to_owned(), "D2".to_owned()]);
    assert_eq!(
        got.len(),
        1,
        "a bundle with no preview falls back, not fails"
    );
    assert!(!got.contains_key("D2"));
}

#[test]
fn previews_are_scoped_to_their_archive() {
    let t = tmp_cache("preview_archives");
    t.cache.put_previews("arch_a", &[blob("D1", "ST1", 1)]);
    t.cache.put_previews("arch_b", &[blob("D1", "ST1", 2)]);
    assert_eq!(
        t.cache.previews("arch_a", &["D1".to_owned()])["D1"].png,
        vec![1u8; 16]
    );
    assert_eq!(
        t.cache.previews("arch_b", &["D1".to_owned()])["D1"].png,
        vec![2u8; 16]
    );
}

#[test]
fn re_rendering_replaces_rather_than_duplicating() {
    let t = tmp_cache("preview_replace");
    t.cache.put_previews("arch", &[blob("D1", "ST1", 1)]);
    t.cache.put_previews("arch", &[blob("D1", "ST1", 9)]);
    let got = t.cache.previews("arch", &["D1".to_owned()]);
    assert_eq!(got.len(), 1);
    assert_eq!(got["D1"].png, vec![9u8; 16]);
}

#[test]
fn a_rescan_drops_the_previews_of_the_studies_it_forgets() {
    // Rescan re-reads the objects and re-renders from them; a preview left
    // behind would outlive the metadata row it belongs to.
    let t = tmp_cache("preview_forget_studies");
    t.cache
        .put_previews("arch", &[blob("D1", "ST1", 1), blob("D2", "ST2", 2)]);
    t.cache.forget_studies("arch", &["ST1".to_owned()]);
    let got = t
        .cache
        .previews("arch", &["D1".to_owned(), "D2".to_owned()]);
    assert!(!got.contains_key("D1"), "forgotten study's preview is gone");
    assert!(got.contains_key("D2"), "the other study is untouched");
}

#[test]
fn forget_archive_and_clear_take_the_previews_too() {
    let t = tmp_cache("preview_forget_archive");
    t.cache.put_previews("arch_a", &[blob("D1", "ST1", 1)]);
    t.cache.put_previews("arch_b", &[blob("D2", "ST1", 2)]);
    t.cache.forget_archive("arch_a");
    assert!(t.cache.previews("arch_a", &["D1".to_owned()]).is_empty());
    assert!(!t.cache.previews("arch_b", &["D2".to_owned()]).is_empty());
    t.cache.clear();
    assert!(t.cache.previews("arch_b", &["D2".to_owned()]).is_empty());
}

#[test]
fn stats_count_previews_apart_from_metadata_rows() {
    let t = tmp_cache("preview_stats");
    t.cache.put_plans("arch", &[plan("P1", None)]);
    t.cache.put_previews("arch", &[blob("D1", "ST1", 1)]);
    let stats = t.cache.stats();
    assert_eq!(stats.rows, 1, "the blob table is not a metadata row");
    assert_eq!(stats.previews, 1);
}

// ---------------------------------------------------------------------------
// Details (plan-72)
// ---------------------------------------------------------------------------

fn detail(sop: &str, study: &str, roi: &str) -> DetailRow {
    DetailRow {
        sop_uid: sop.to_owned(),
        study_uid: study.to_owned(),
        detail: Arc::new(RtObjectDetail::Struct(RtStructDetail {
            rois: vec![RoiSummary {
                number: 1,
                name: roi.to_owned(),
                interpreted_type: "ORGAN".to_owned(),
                color: Some([255, 0, 0]),
                generation_algorithm: String::new(),
            }],
        })),
    }
}

#[test]
fn details_round_trip_and_unknown_uids_are_absent() {
    let t = tmp_cache("detail");
    let row = detail("SS1", "ST1", "Rectum");
    t.cache.put_details("k", std::slice::from_ref(&row));
    let got = t.cache.details("k", &["SS1".to_owned(), "NOPE".to_owned()]);
    assert_eq!(got.len(), 1);
    assert_eq!(*got["SS1"], *row.detail);
    assert!(t.cache.details("other", &["SS1".to_owned()]).is_empty());
}

#[test]
fn details_of_another_generation_are_hidden_and_pruned() {
    let t = tmp_cache("detail_gen");
    t.cache.put_details("k", &[detail("SS1", "ST1", "Rectum")]);
    {
        let conn = super::schema::open_db(t.cache.path()).unwrap();
        conn.execute("UPDATE rt_detail SET detail_gen = 999", [])
            .unwrap();
    }
    assert!(t.cache.details("k", &["SS1".to_owned()]).is_empty());
    t.cache
        .prune(super::DEFAULT_MAX_ROWS, super::DEFAULT_MAX_UNSEEN_DAYS);
    let conn = super::schema::open_db(t.cache.path()).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM rt_detail", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn a_rescan_forgets_the_details_of_its_studies() {
    let t = tmp_cache("detail_forget");
    t.cache
        .put_details("k", &[detail("SS1", "ST1", "A"), detail("SS2", "ST2", "B")]);
    t.cache.forget_studies("k", &["ST1".to_owned()]);
    let got = t.cache.details("k", &["SS1".to_owned(), "SS2".to_owned()]);
    assert!(!got.contains_key("SS1"));
    assert!(got.contains_key("SS2"));
    t.cache.forget_archive("k");
    assert!(t.cache.details("k", &["SS2".to_owned()]).is_empty());
}
