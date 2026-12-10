use super::*;
use std::time::Duration;

fn study(uid: &str, name: &str, date: &str) -> InMemDicomObject {
    InMemDicomObject::from_element_iter([
        DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, uid),
        DataElement::new(tags::PATIENT_NAME, VR::PN, name),
        DataElement::new(tags::STUDY_DATE, VR::DA, date),
        DataElement::new(tags::INSTITUTION_NAME, VR::LO, "Clinic"),
    ])
}

fn response(id: InMemDicomObject) -> FindEvent {
    FindEvent::Response {
        status: 0xFF00,
        identifier: Some(id),
        decode_error: None,
        elapsed: Duration::ZERO,
    }
}

fn done(status: u16) -> FindEvent {
    FindEvent::Done {
        status,
        error_comment: String::new(),
        offending: Vec::new(),
        after_cancel: false,
        elapsed: Duration::from_millis(10),
    }
}

fn text(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.get(tag).and_then(element_text).unwrap_or_default()
}

#[test]
fn a_new_tab_reproduces_the_browsers_search() {
    let tab = QueryTab::new(Some(1), Some("doe"), Some("ISO_IR 192".to_owned()), 0);
    assert_eq!(text(&tab.identifier, tags::PATIENT_NAME), "*doe*");
    assert_eq!(text(&tab.identifier, tags::QUERY_RETRIEVE_LEVEL), "STUDY");
    assert_eq!(
        text(&tab.identifier, tags::SPECIFIC_CHARACTER_SET),
        "ISO_IR 192"
    );
    assert!(tab.template_tags.contains(&tags::PATIENT_NAME));
    let tab = QueryTab::new(Some(1), Some("*x*"), None, 0);
    assert_eq!(text(&tab.identifier, tags::PATIENT_NAME), "*x*");
}

#[test]
fn reapplying_a_template_keeps_the_keys_the_user_added() {
    let mut tab = QueryTab::new(None, None, None, 0);
    tab.identifier
        .put(DataElement::new(tags::MANUFACTURER, VR::LO, "ACME"));
    tab.identifier
        .put(DataElement::new(tags::STUDY_DESCRIPTION, VR::LO, "edited"));
    tab.edited = true;
    tab.retarget(InfoModel::StudyRoot, QrLevel::Series);
    assert!(tab.pending_target.is_some(), "edited: asks first");
    assert_eq!(tab.level, QrLevel::Study);

    // What "Re-apply" does.
    tab.model = InfoModel::StudyRoot;
    tab.level = QrLevel::Series;
    tab.apply_template(true);
    assert_eq!(text(&tab.identifier, tags::QUERY_RETRIEVE_LEVEL), "SERIES");
    assert_eq!(text(&tab.identifier, tags::MANUFACTURER), "ACME");
    assert!(!tab.template_tags.contains(&tags::MANUFACTURER));
    // A template key of the old level is not "added by the user".
    assert!(tab.identifier.get(tags::STUDY_DESCRIPTION).is_none());
}

#[test]
fn an_unedited_tab_switches_level_at_once_and_falls_back_from_app_default() {
    let mut tab = QueryTab::new(None, None, None, 0);
    tab.retarget(InfoModel::PatientRoot, QrLevel::Patient);
    assert!(tab.pending_target.is_none());
    assert_eq!(tab.level, QrLevel::Patient);
    assert_eq!(tab.template_kind, TemplateKind::Required);
    assert_eq!(text(&tab.identifier, tags::QUERY_RETRIEVE_LEVEL), "PATIENT");
}

#[test]
fn presets_are_resolved_only_in_what_is_sent() {
    let mut tab = QueryTab::new(None, None, None, 0);
    tab.identifier
        .put(DataElement::new(tags::STUDY_DATE, VR::DA, ""));
    tab.presets.push((tags::STUDY_DATE, DatePreset::Today));
    let sent = tab.identifier_to_send();
    let today = chrono::Local::now()
        .date_naive()
        .format("%Y%m%d")
        .to_string();
    assert_eq!(text(&sent, tags::STUDY_DATE), today);
    assert_eq!(
        text(&tab.identifier, tags::STUDY_DATE),
        "",
        "the editor keeps the preset"
    );
}

#[test]
fn a_run_streams_into_the_results_and_ends_on_the_terminal_event() {
    let mut tab = QueryTab::new(None, None, None, 0);
    tab.identifier
        .put(DataElement::new(tags::PATIENT_NAME, VR::PN, "Doe*"));
    tab.results.start(&tab.identifier.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    tab.attach_run(rx, QueryCancel::new());
    tx.send(QueryMsg::Events(vec![
        response(study("1.1", "Doe^J", "20240101")),
        response(study("1.2", "Smith^A", "20240102")),
    ]))
    .unwrap();
    tx.send(QueryMsg::Events(vec![done(0)])).unwrap();
    tab.drain_events(&egui::Context::default());
    assert!(!tab.busy());
    assert_eq!(tab.results.total, 2);
    // The SCP ignored the name filter on the second row.
    assert_eq!(tab.results.mismatched_rows, 1);
    let summary = tab.results.summary().unwrap();
    assert!(summary.contains("2 response(s)"), "{summary}");
    assert!(summary.contains("0000 success"), "{summary}");
    assert!(summary.contains("1 differ"), "{summary}");
    // InstitutionName was not requested; StudyDate (App default) was.
    assert!(tab.results.extra.contains(&tags::INSTITUTION_NAME));
    assert!(!tab.results.extra.contains(&tags::STUDY_DATE));
}

#[test]
fn a_worker_that_vanishes_is_reported() {
    let mut tab = QueryTab::new(None, None, None, 0);
    tab.results.start(&tab.identifier.clone());
    let (tx, rx) = std::sync::mpsc::channel::<QueryMsg>();
    tab.attach_run(rx, QueryCancel::new());
    drop(tx);
    tab.drain_events(&egui::Context::default());
    assert!(!tab.busy());
    assert!(tab.results.error.is_some());
}

#[test]
fn rows_past_the_cap_are_counted_not_kept() {
    let mut res = results::Results::default();
    res.start(&InMemDicomObject::new_empty());
    for _ in 0..results::MAX_ROWS + 3 {
        res.push(response(study("1", "A", "20240101")));
    }
    let summary = res.summary().unwrap();
    assert!(
        summary.contains(&format!(
            "{} response(s) ({} shown)",
            results::MAX_ROWS + 3,
            results::MAX_ROWS
        )),
        "{summary}"
    );
}

#[test]
fn stop_cancels_the_run() {
    let mut tab = QueryTab::new(None, None, None, 0);
    let cancel = QueryCancel::new();
    let (_tx, rx) = std::sync::mpsc::channel();
    tab.attach_run(rx, cancel.clone());
    tab.stop();
    assert!(cancel.is_cancelled());
}
