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
    tab.results.start(&tab.identifier.clone(), false, true);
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
    tab.results.start(&tab.identifier.clone(), false, true);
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
    res.start(&InMemDicomObject::new_empty(), false, true);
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

fn http_done(status: u16) -> FindEvent {
    FindEvent::HttpDone {
        status,
        request: "GET http://h/dicom-web/studies".to_owned(),
        warnings: Vec::new(),
        message: String::new(),
        elapsed: Duration::from_millis(5),
    }
}

#[test]
fn the_qido_request_follows_the_editor_until_typed_over() {
    let mut tab = QueryTab::new(Some(1), Some("doe"), None, 0);
    let translated = tab
        .qido
        .translate(tab.model, tab.level, &tab.identifier_to_send());
    let target = tab.qido.target(&translated).unwrap();
    assert!(target.starts_with("studies?PatientName=*doe*&"), "{target}");
    tab.qido.override_text = Some(" studies?Foo=1 ".to_owned());
    assert_eq!(tab.qido.target(&translated).unwrap(), "studies?Foo=1");
    tab.qido.override_text = Some("   ".to_owned());
    assert!(tab.qido.target(&translated).is_none(), "nothing to send");
    // A level QIDO-RS has no resource for leaves nothing to send either.
    tab.retarget(InfoModel::PatientRoot, QrLevel::Patient);
    tab.qido.override_text = None;
    let translated = tab
        .qido
        .translate(tab.model, tab.level, &tab.identifier_to_send());
    assert!(translated.is_err());
    assert!(tab.qido.target(&translated).is_none());
}

#[test]
fn a_dicomweb_run_reports_http_statuses() {
    let mut res = results::Results::default();
    res.start(&study("1", "Doe^J", "20240101"), true, true);
    res.push(FindEvent::Response {
        status: 200,
        identifier: Some(study("1", "Doe^J", "20240101")),
        decode_error: None,
        elapsed: Duration::ZERO,
    });
    res.push(http_done(200));
    let summary = res.summary().unwrap();
    assert!(summary.contains("1 response(s)"), "{summary}");
    assert!(summary.contains("HTTP 200 OK"), "{summary}");
}

#[test]
fn a_hand_typed_request_is_not_compared_with_the_identifier() {
    let mut res = results::Results::default();
    let mut asked = study("1", "Doe*", "20240101");
    asked.put(DataElement::new(tags::PATIENT_NAME, VR::PN, "Doe*"));
    res.start(&asked, true, false);
    res.push(response(study("2", "Smith^A", "20240101")));
    res.push(http_done(200));
    assert_eq!(res.mismatched_rows, 0);
    // Compared, the same answer differs.
    res.start(&asked, true, true);
    res.push(response(study("2", "Smith^A", "20240101")));
    assert_eq!(res.mismatched_rows, 1);
}

fn stored_series_query() -> StoredQuery {
    let id = qr_keys::template(
        InfoModel::PatientRoot,
        QrLevel::Series,
        TemplateKind::Required,
        None,
    )
    .unwrap();
    let mut q = StoredQuery::new(InfoModel::PatientRoot, QrLevel::Series, id);
    q.name = "Series check".to_owned();
    q.priority = PRIORITY_HIGH;
    q.presets.push((tags::STUDY_DATE, DatePreset::Yesterday));
    q.qido_override = Some("series?Foo=1".to_owned());
    q
}

#[test]
fn a_loaded_query_is_taken_over_exactly_and_is_clean() {
    let mut tab = QueryTab::new(Some(1), None, None, 0);
    tab.load(
        stored_series_query(),
        Some(QuerySource::Library("/q/series-check.json".into())),
        Vec::new(),
    );
    assert_eq!(tab.model, InfoModel::PatientRoot);
    assert_eq!(tab.level, QrLevel::Series);
    assert_eq!(tab.priority, PRIORITY_HIGH);
    assert_eq!(tab.presets, [(tags::STUDY_DATE, DatePreset::Yesterday)]);
    assert_eq!(tab.qido.override_text.as_deref(), Some("series?Foo=1"));
    assert!(tab.template_tags.contains(&tags::SERIES_INSTANCE_UID));
    tab.refresh_dirty();
    assert!(!tab.is_dirty());
    assert!(tab.title().starts_with("Series check"));

    // An edit makes it dirty, and closing then asks first.
    tab.identifier
        .put(DataElement::new(tags::MODALITY, VR::CS, "CT"));
    tab.refresh_dirty();
    assert!(tab.is_dirty());
    assert!(tab.title().starts_with("Series check •"));
    assert!(!tab.request_close());
    // A level change after loading asks too, instead of re-templating.
    tab.retarget(InfoModel::PatientRoot, QrLevel::Image);
    assert!(tab.pending_target.is_some());
}

#[test]
fn saving_marks_the_tab_clean_and_resolves_presets_only_in_the_file() {
    let mut tab = QueryTab::new(None, None, None, 0);
    tab.identifier
        .put(DataElement::new(tags::STUDY_DATE, VR::DA, ""));
    tab.presets.push((tags::STUDY_DATE, DatePreset::Today));
    let written = tab.stored_for_save("Today's".to_owned(), String::new());
    assert!(!text(&written.identifier, tags::STUDY_DATE).is_empty());
    assert_eq!(written.presets, [(tags::STUDY_DATE, DatePreset::Today)]);
    assert!(written.created.is_some() && written.modified.is_some());
    tab.saved(QuerySource::File("/tmp/t.json".into()), &written);
    tab.refresh_dirty();
    assert!(!tab.is_dirty());
    assert_eq!(tab.doc.name, "Today's");

    // Reading the file back gives the same, clean, state.
    let (back, _) = qr_keys::parse_query(&written.to_json()).unwrap();
    let mut other = QueryTab::new(None, None, None, 1);
    other.load(back, None, Vec::new());
    assert_eq!(other.presets, tab.presets);
    other.refresh_dirty();
    assert!(!other.is_dirty());
}

#[test]
fn an_unsaved_query_never_asks_and_runs_are_kept_in_history() {
    let mut tab = QueryTab::new(Some(1), Some("doe"), None, 0);
    tab.edited = true;
    tab.refresh_dirty();
    assert!(!tab.is_dirty(), "a scratch query is never dirty");
    assert!(tab.request_close());

    tab.record_run();
    tab.results.start(&tab.identifier.clone(), false, true);
    let (tx, rx) = std::sync::mpsc::channel();
    tab.attach_run(rx, QueryCancel::new());
    tx.send(QueryMsg::Events(vec![done(0)])).unwrap();
    tab.drain_events(&egui::Context::default());
    let outcome = tab.store.history[0].outcome.clone().unwrap();
    assert!(outcome.contains("0000 success"), "{outcome}");
}

#[test]
fn results_export_as_csv() {
    let mut res = results::Results::default();
    let mut asked = InMemDicomObject::new_empty();
    asked.put(DataElement::new(tags::PATIENT_NAME, VR::PN, ""));
    res.start(&asked, false, true);
    res.push(response(study("1.2", "Doe, \"J\"", "20240101")));
    let csv = res.to_csv();
    let mut lines = csv.lines();
    assert_eq!(
        lines.next().unwrap(),
        "#,Status,PatientName,StudyDate,InstitutionName,StudyInstanceUID"
    );
    assert_eq!(
        lines.next().unwrap(),
        "1,FF00 pending,\"Doe, \"\"J\"\"\",20240101,Clinic,1.2"
    );
    assert_eq!(res.identifiers().len(), 1);
}

fn series_row(study: Option<&str>, series: &str) -> InMemDicomObject {
    let mut obj = InMemDicomObject::new_empty();
    if let Some(s) = study {
        obj.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, s));
    }
    obj.put(DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series));
    obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, "9.9"));
    obj
}

#[test]
fn a_row_names_its_node_down_to_the_level_asked() {
    let mut res = results::Results::default();
    let mut asked = InMemDicomObject::new_empty();
    asked.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, "1.2"));
    res.start(&asked, false, true);
    res.set_origin(Some(7), Some(QrLevel::Series));
    // The study from the row, or from the query's single study UID.
    res.push(response(series_row(Some("1.3"), "1.3.1")));
    res.push(response(series_row(None, "1.2.1")));
    let t = res.reveal_target(0).unwrap();
    assert_eq!(t.study_uid, "1.3");
    assert_eq!(t.series_uid.as_deref(), Some("1.3.1"));
    assert_eq!(t.sop_uid, None, "SERIES level stops at the series");
    assert_eq!(res.reveal_target(1).unwrap().study_uid, "1.2");

    // A wildcard or list names no single study.
    let mut asked = InMemDicomObject::new_empty();
    asked.put(DataElement::new(
        tags::STUDY_INSTANCE_UID,
        VR::UI,
        "1.2\\1.3",
    ));
    res.start(&asked, false, true);
    res.push(response(series_row(None, "1.2.1")));
    assert!(res.reveal_target(0).is_none());
}

#[test]
fn result_actions_go_to_the_browser_tab_the_run_went_to() {
    let mut tab = QueryTab::new(Some(1), None, None, 0);
    tab.results.start(&tab.identifier.clone(), false, true);
    tab.results
        .push(response(study("1.1", "Doe^J", "20240101")));
    assert!(
        tab.result_request(results::ResultAction::LoadStudies { replace: true })
            .is_none(),
        "no origin: nothing to send to"
    );
    tab.results.set_origin(Some(3), Some(QrLevel::Study));
    // Retargeting the picker afterwards does not move the results.
    tab.browser_id = Some(5);
    match tab.result_request(results::ResultAction::LoadStudies { replace: false }) {
        Some(QueryTabRequest::LoadIntoBrowser {
            browser_id,
            rows,
            replace,
        }) => {
            assert_eq!(browser_id, 3);
            assert_eq!(rows.len(), 1);
            assert!(!replace);
        }
        _ => panic!("expected a load"),
    }
    match tab.result_request(results::ResultAction::Reveal(0)) {
        Some(QueryTabRequest::Reveal {
            browser_id,
            study_uid,
            series_uid,
            ..
        }) => {
            assert_eq!((browser_id, study_uid.as_str()), (3, "1.1"));
            assert_eq!(series_uid, None);
        }
        _ => panic!("expected a reveal"),
    }
}
