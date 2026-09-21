//! Round-trip, scoping and degradation tests for the archive tree cache.
//!
//! The one that carries the most weight is
//! [`a_seeded_tree_reconciles_to_what_a_rebuild_would_produce`]: it is the same
//! shape as `delta_matches_requery` in `tree_update`, and it is what keeps the
//! painted view from being a tree a fresh query would never have produced.

use std::path::PathBuf;

use crate::app::tree_update::{TreeCursor, reconcile_patients};
use crate::backend::delta::ProbeState;
use crate::backend::{DicomAttribute, LoadState, Patient, Series, Study};
use crate::ui::tree_view::{TreeSelection, TreeViewState};

use super::{ArchiveTreeCache, SNAPSHOT_GEN, SnapshotOrigin};

struct TempCache {
    cache: ArchiveTreeCache,
    dir: PathBuf,
}

impl Drop for TempCache {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn tmp_cache(tag: &str) -> TempCache {
    let dir = std::env::temp_dir().join(format!(
        "dicom_browser_archive_tree_test_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    TempCache {
        cache: ArchiveTreeCache::at(dir.join("archive_tree.db")),
        dir,
    }
}

fn study(uid: &str) -> Study {
    Study {
        study_instance_uid: uid.to_owned(),
        study_date: "20260115".to_owned(),
        study_description: format!("Study {uid}"),
        accession_number: format!("ACC-{uid}"),
        series: Vec::new(),
        attributes: vec![DicomAttribute::new("(0020,000D)", "StudyInstanceUID", uid)],
        load_state: LoadState::NotLoaded,
    }
}

fn patient(id: &str, studies: &[&str]) -> Patient {
    Patient {
        patient_id: id.to_owned(),
        patient_name: format!("Doe^{id}"),
        birth_date: "19700101".to_owned(),
        sex: "O".to_owned(),
        studies: studies.iter().map(|u| study(u)).collect(),
        attributes: vec![DicomAttribute::new("(0010,0020)", "PatientID", id)],
    }
}

/// A tab-shaped tree whose positional side-arrays match it, as a live one's do.
fn cursor_over<'a>(
    patients: &'a mut Vec<Patient>,
    state: &'a mut TreeViewState,
    selection: &'a mut TreeSelection,
) -> TreeCursor<'a> {
    TreeCursor {
        patients,
        state,
        selection,
    }
}

fn shape(patients: &[Patient]) -> Vec<(String, Vec<String>)> {
    patients
        .iter()
        .map(|p| {
            (
                p.patient_id.clone(),
                p.studies
                    .iter()
                    .map(|s| s.study_instance_uid.clone())
                    .collect(),
            )
        })
        .collect()
}

// -- Round trip -------------------------------------------------------------

#[test]
fn store_then_load_reproduces_the_tree() {
    let t = tmp_cache("roundtrip");
    let patients = vec![patient("P1", &["S1", "S2"]), patient("P2", &["T1"])];

    t.cache.store(
        "web:pacs",
        &patients,
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    let cached = t.cache.load("web:pacs").expect("snapshot");

    assert!(cached.complete);
    assert_eq!(shape(&cached.patients), shape(&patients));
    let restored = &cached.patients[0];
    assert_eq!(restored.patient_name, "Doe^P1");
    assert_eq!(restored.birth_date, "19700101");
    assert_eq!(restored.sex, "O");
    assert_eq!(restored.attributes, patients[0].attributes);
    assert_eq!(restored.studies[0].study_date, "20260115");
    assert_eq!(restored.studies[0].accession_number, "ACC-S1");
    assert_eq!(
        restored.studies[0].attributes,
        patients[0].studies[0].attributes
    );
}

/// The structural half of the navigational-only invariant (plan-46 §4.1):
/// expanding a study in a cached tree must issue the same live `query_series`
/// it issues today, and there must be nothing there to act on before it does.
#[test]
fn every_restored_study_comes_back_not_loaded_with_no_series() {
    let t = tmp_cache("notloaded");
    let mut patients = vec![patient("P1", &["S1"])];
    patients[0].studies[0].load_state = LoadState::Loaded;
    patients[0].studies[0].series = vec![Series {
        series_instance_uid: "R1".to_owned(),
        series_number: "1".to_owned(),
        modality: "CT".to_owned(),
        series_description: String::new(),
        series_date: String::new(),
        series_time: String::new(),
        instances: Vec::new(),
        attributes: Vec::new(),
        number_of_series_related_instances: Some(120),
        load_state: LoadState::Loaded,
    }];

    t.cache.store(
        "web:pacs",
        &patients,
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    let cached = t.cache.load("web:pacs").unwrap();

    assert_eq!(
        cached.patients[0].studies[0].load_state,
        LoadState::NotLoaded
    );
    assert!(cached.patients[0].studies[0].series.is_empty());
}

#[test]
fn an_incomplete_snapshot_is_stored_and_read_back_as_incomplete() {
    let t = tmp_cache("partial");
    t.cache.store(
        "web:pacs",
        &[patient("P1", &["S1"])],
        false,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    assert!(!t.cache.load("web:pacs").unwrap().complete);
}

#[test]
fn storing_replaces_the_previous_snapshot_whole() {
    let t = tmp_cache("replace");
    t.cache.store(
        "web:pacs",
        &[patient("P1", &["S1", "S2"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    t.cache.store(
        "web:pacs",
        &[patient("P2", &["T1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );

    let cached = t.cache.load("web:pacs").unwrap();
    assert_eq!(shape(&cached.patients), shape(&[patient("P2", &["T1"])]));
}

// -- The one that matters ---------------------------------------------------

/// Seed a tree from a snapshot, reconcile the "fresh query" result into it, and
/// assert it equals the tree a rebuild would have produced — the same shape as
/// `delta_matches_requery` keeps plan-35 honest with.
#[test]
fn a_seeded_tree_reconciles_to_what_a_rebuild_would_produce() {
    let t = tmp_cache("equals_requery");
    // What the last session saw.
    let snapshot = vec![patient("P1", &["S1", "S2"]), patient("P2", &["T1"])];
    t.cache.store(
        "web:pacs",
        &snapshot,
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );

    // What the archive says now: P1 lost a study, P2 gained one, P3 is new.
    let fresh = vec![
        patient("P1", &["S1"]),
        patient("P2", &["T1", "T2"]),
        patient("P3", &["U1"]),
    ];

    let mut patients = t.cache.load("web:pacs").unwrap().patients;
    let mut state = TreeViewState::from_patients(&patients);
    let mut selection = TreeSelection::default();
    let mut cursor = cursor_over(&mut patients, &mut state, &mut selection);
    reconcile_patients(&mut cursor, fresh.clone());

    assert_eq!(shape(&patients), shape(&fresh));
}

#[test]
fn expansion_and_loaded_series_survive_a_reconcile_of_a_seeded_tree() {
    let t = tmp_cache("expansion");
    t.cache.store(
        "web:pacs",
        &[patient("P1", &["S1"]), patient("P2", &["T1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );

    let mut patients = t.cache.load("web:pacs").unwrap().patients;
    let mut state = TreeViewState::from_patients(&patients);
    let mut selection = TreeSelection::default();
    // The user expanded P1/S1 and its series list loaded live, as it must.
    state.patients_open[0] = true;
    state.studies_open[0][0] = true;
    patients[0].studies[0].load_state = LoadState::Loaded;
    patients[0].studies[0].series = vec![Series {
        series_instance_uid: "R1".to_owned(),
        series_number: "1".to_owned(),
        modality: "CT".to_owned(),
        series_description: String::new(),
        series_date: String::new(),
        series_time: String::new(),
        instances: Vec::new(),
        attributes: Vec::new(),
        number_of_series_related_instances: None,
        load_state: LoadState::Loaded,
    }];
    state.series_open[0][0] = vec![false];

    let mut cursor = cursor_over(&mut patients, &mut state, &mut selection);
    // A new patient sorts in front of P1, which is exactly the case that would
    // shift a positional side-array under the loaded series.
    reconcile_patients(
        &mut cursor,
        vec![
            patient("A0", &["Z1"]),
            patient("P1", &["S1"]),
            patient("P2", &["T1"]),
        ],
    );

    let pi = patients
        .iter()
        .position(|p| p.patient_id == "P1")
        .expect("P1 survived");
    assert!(state.patients_open[pi], "expansion moved with the patient");
    assert!(state.studies_open[pi][0]);
    assert_eq!(patients[pi].studies[0].load_state, LoadState::Loaded);
    assert_eq!(patients[pi].studies[0].series.len(), 1);
    assert_eq!(state.series_open[pi][0].len(), 1);
}

// -- Scoping ----------------------------------------------------------------

#[test]
fn snapshots_of_two_archives_do_not_see_each_other() {
    let t = tmp_cache("scoping");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    t.cache.store(
        "dimse:b",
        &[patient("P9", &["Z9"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );

    assert_eq!(t.cache.load("web:a").unwrap().patients[0].patient_id, "P1");
    assert_eq!(
        t.cache.load("dimse:b").unwrap().patients[0].patient_id,
        "P9"
    );
}

#[test]
fn forgetting_one_archive_leaves_every_other_intact() {
    let t = tmp_cache("forget");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    t.cache.store(
        "dimse:b",
        &[patient("P9", &["Z9"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );

    t.cache.forget_archive("web:a");

    assert!(t.cache.load("web:a").is_none());
    assert!(t.cache.load("dimse:b").is_some());
    let stats = t.cache.stats();
    assert_eq!(stats.archives, 1);
    assert_eq!(stats.patients, 1);
    assert_eq!(stats.studies, 1);
}

#[test]
fn clearing_drops_every_archive() {
    let t = tmp_cache("clear");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    t.cache.clear();
    assert!(t.cache.load("web:a").is_none());
    assert_eq!(t.cache.stats().archives, 0);
}

/// `fetched_at` is the *last full sweep* clock, and it is what the scheduled
/// re-grounding of plan-46 §4.6 is measured against. A scoped update refreshes
/// the rows and leaves it alone — otherwise an archive whose probe keeps
/// answering could postpone its next full sweep for ever.
#[test]
fn a_delta_update_refreshes_the_rows_without_moving_the_sweep_clock() {
    let t = tmp_cache("sweep_clock");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    // Age the sweep by a day, as a real one would be by the time a probe runs.
    let conn = super::schema::open_db(t.cache.path()).unwrap();
    let a_day_ago = crate::sqlite_cache::now_secs() - 86_400;
    conn.execute("UPDATE archive_snapshot SET fetched_at = ?1", [a_day_ago])
        .unwrap();

    t.cache.store(
        "web:a",
        &[patient("P1", &["S1", "S2"])],
        true,
        None,
        SnapshotOrigin::Delta,
    );

    let stamp: i64 = conn
        .query_row("SELECT fetched_at FROM archive_snapshot", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stamp, a_day_ago, "a delta must not move the sweep clock");
    assert_eq!(t.cache.load("web:a").unwrap().patients[0].studies.len(), 2);
}

#[test]
fn a_sweep_moves_the_sweep_clock() {
    let t = tmp_cache("sweep_clock_moves");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    let conn = super::schema::open_db(t.cache.path()).unwrap();
    let a_day_ago = crate::sqlite_cache::now_secs() - 86_400;
    conn.execute("UPDATE archive_snapshot SET fetched_at = ?1", [a_day_ago])
        .unwrap();

    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        None,
        SnapshotOrigin::Sweep,
    );

    let stamp: i64 = conn
        .query_row("SELECT fetched_at FROM archive_snapshot", [], |r| r.get(0))
        .unwrap();
    assert!(stamp > a_day_ago);
}

// -- Probe state ------------------------------------------------------------

#[test]
fn a_probe_state_survives_with_the_snapshot() {
    let t = tmp_cache("probe");
    let probe = ProbeState {
        feed_cursor: Some(4711),
        ..ProbeState::default()
    };
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&probe),
        SnapshotOrigin::Sweep,
    );

    assert_eq!(t.cache.load("web:a").unwrap().probe, probe);
    assert_eq!(t.cache.probe_state("web:a"), probe);
}

/// `ProbeStateOnly`: nothing on disk but an integer, and it is enough for the
/// next session's poller to resume where this one stopped.
#[test]
fn a_probe_state_can_be_stored_with_no_snapshot_at_all() {
    let t = tmp_cache("probe_only");
    let probe = ProbeState {
        feed_cursor: Some(99),
        ..ProbeState::default()
    };
    t.cache.set_probe_state("web:a", &probe);

    assert_eq!(t.cache.probe_state("web:a"), probe);
    // Nothing to paint: the row exists, but it describes no tree.
    let cached = t.cache.load("web:a").unwrap();
    assert!(cached.patients.is_empty());
    assert!(!cached.complete);
}

#[test]
fn advancing_the_cursor_leaves_the_stored_tree_alone() {
    let t = tmp_cache("advance");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    t.cache.set_probe_state(
        "web:a",
        &ProbeState {
            feed_cursor: Some(7),
            ..ProbeState::default()
        },
    );

    let cached = t.cache.load("web:a").unwrap();
    assert_eq!(cached.probe.feed_cursor, Some(7));
    assert_eq!(shape(&cached.patients), shape(&[patient("P1", &["S1"])]));
    assert!(cached.complete, "a cursor advance is not a new sweep");
}

/// A full sweep finishes on the UI thread, which never held the probe state.
/// Re-storing the tree must not reset the cursor — the next session would
/// otherwise replay or skip.
#[test]
fn a_sweep_that_says_nothing_about_the_probe_keeps_the_stored_cursor() {
    let t = tmp_cache("keep_probe");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState {
            feed_cursor: Some(31),
            ..ProbeState::default()
        }),
        SnapshotOrigin::Sweep,
    );

    t.cache.store(
        "web:a",
        &[patient("P1", &["S1", "S2"])],
        true,
        None,
        SnapshotOrigin::Sweep,
    );

    let cached = t.cache.load("web:a").unwrap();
    assert_eq!(cached.probe.feed_cursor, Some(31));
    assert_eq!(cached.patients[0].studies.len(), 2);
}

#[test]
fn dropping_the_patients_keeps_the_cursor_and_makes_the_snapshot_unusable() {
    let t = tmp_cache("forget_patients");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState {
            feed_cursor: Some(12),
            ..ProbeState::default()
        }),
        SnapshotOrigin::Sweep,
    );

    t.cache.forget_patients("web:a");

    assert_eq!(t.cache.probe_state("web:a").feed_cursor, Some(12));
    let cached = t.cache.load("web:a").unwrap();
    assert!(cached.patients.is_empty());
    // `complete = false` is what makes a probe answer `Unknown` rather than
    // `UpToDate` against a tree that is no longer there.
    assert!(!cached.complete);
}

// -- Degradation ------------------------------------------------------------

#[test]
fn a_snapshot_of_another_generation_is_ignored() {
    let t = tmp_cache("generation");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    let conn = super::schema::open_db(t.cache.path()).unwrap();
    conn.execute(
        "UPDATE archive_snapshot SET snapshot_gen = ?1",
        [SNAPSHOT_GEN + 1],
    )
    .unwrap();

    assert!(t.cache.load("web:a").is_none());
}

#[test]
fn a_snapshot_past_the_age_cut_is_neither_painted_nor_kept() {
    let t = tmp_cache("agecut");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    let conn = super::schema::open_db(t.cache.path()).unwrap();
    let ancient = crate::sqlite_cache::now_secs() - 400 * 86_400;
    conn.execute("UPDATE archive_snapshot SET fetched_at = ?1", [ancient])
        .unwrap();

    assert!(t.cache.load("web:a").is_none(), "not painted");
    t.cache
        .prune(super::DEFAULT_MAX_BYTES, super::DEFAULT_MAX_AGE_DAYS);
    assert_eq!(t.cache.stats().archives, 0, "and swept");
}

#[test]
fn a_corrupt_database_degrades_to_no_cache() {
    let t = tmp_cache("corrupt");
    std::fs::write(t.cache.path(), b"this is not a database").unwrap();

    assert!(t.cache.load("web:a").is_none());
    assert_eq!(t.cache.probe_state("web:a"), ProbeState::default());
    // And every write is a no-op rather than a panic.
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    t.cache.forget_archive("web:a");
    t.cache.clear();
}

#[test]
fn an_unreadable_attributes_column_degrades_to_no_attributes() {
    let t = tmp_cache("attrs");
    t.cache.store(
        "web:a",
        &[patient("P1", &["S1"])],
        true,
        Some(&ProbeState::default()),
        SnapshotOrigin::Sweep,
    );
    let conn = super::schema::open_db(t.cache.path()).unwrap();
    conn.execute("UPDATE archive_patient SET attributes = 'garbage'", [])
        .unwrap();

    let cached = t.cache.load("web:a").unwrap();
    assert!(cached.patients[0].attributes.is_empty());
    assert_eq!(
        cached.patients[0].patient_name, "Doe^P1",
        "the row is still usable"
    );
}

#[test]
fn loading_an_archive_that_was_never_stored_is_none() {
    let t = tmp_cache("absent");
    assert!(t.cache.load("web:never-seen").is_none());
}
