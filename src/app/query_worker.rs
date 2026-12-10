//! The query editor tab's side of the app (plan-83 phases 3 and 5): opening
//! the tab, keeping its connection list current, running its queries, and
//! the library, files and exports it asks for.
//!
//! A run streams [`FindEvent`]s into a channel the tab owns. Closing the tab
//! (or starting another run) drops the receiver; the next send then fails and
//! the worker stops the query — so no result outlives its tab.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use std::path::PathBuf;

use log::{info, warn};

use super::DicomBrowserApp;
use super::query_library;
use super::spawn::spawn_stream;
use super::types::{TabContent, TabGroup, ViewerTabInit};
use crate::backend::{DicomBackend, QueryCancel, RawFindRequest};
use crate::config::Connection;
use crate::dicomhelper::qr_keys::{FindscuTarget, InfoModel, StoredQuery, identifier_file};
use crate::ui::query_tab::{
    ConnectionChoice, QueryMsg, QuerySource, QueryTab, QueryTabRequest, SaveTarget,
};

/// Salts each query tab's widget ids.
static NEXT_QUERY_TAB: AtomicU64 = AtomicU64::new(0);

impl DicomBrowserApp {
    /// Open a query tab on browser tab `browser_idx` (the active one when
    /// `None`), seeded with the address bar's search text (plan-83 D1).
    pub(super) fn open_query_tab(&mut self, browser_idx: Option<usize>) {
        let bi = browser_idx.unwrap_or(self.active_browser);
        let browser = self.browser_tabs.get(bi).filter(|t| t.backend.is_some());
        let browser_id = browser.map(|t| t.id);
        let origin_address = browser.map(|t| t.address.clone()).unwrap_or_default();
        let search = if bi == self.active_browser {
            self.address_bar.search_value()
        } else {
            None
        };
        let charset = crate::config::AppSettings::load_or_default()
            .cfind_charset
            .dicom_code()
            .map(str::to_owned);
        let salt = NEXT_QUERY_TAB.fetch_add(1, Ordering::Relaxed);
        let mut viewer = QueryTab::new(browser_id, search.as_deref(), charset, salt);
        viewer.set_library(query_library::scan(&query_library::library_dir()));
        let (idx, _) = self.push_tab(ViewerTabInit {
            origin_address,
            group: TabGroup::Misc,
            label: "Query".to_owned(),
            detail: None,
            content: TabContent::Query {
                viewer: Box::new(viewer),
            },
        });
        self.active_tab = idx;
        self.show_viewer = true;
        self.refresh_query_tab_connections();
    }

    /// Hand the active query tab the open, connected browser tabs (D2).
    pub(super) fn refresh_query_tab_connections(&mut self) {
        let Some(TabContent::Query { viewer }) = self
            .instance_tabs
            .get_mut(self.active_tab)
            .map(|t| &mut t.content)
        else {
            return;
        };
        viewer.set_connections(
            self.browser_tabs
                .iter()
                .filter(|t| t.backend.is_some())
                .map(|t| ConnectionChoice {
                    browser_id: t.id,
                    label: t.label(),
                    web: matches!(t.connection, Some(Connection::DicomWeb(_))),
                    findscu: match &t.connection {
                        Some(Connection::Dimse(c)) => Some(FindscuTarget {
                            calling_ae: c.calling_ae_title.clone(),
                            address: c.address.clone(),
                            tls: c.use_tls,
                        }),
                        _ => None,
                    },
                })
                .collect(),
        );
    }

    fn query_tab(&mut self, tab_idx: usize) -> Option<&mut QueryTab> {
        match self.instance_tabs.get_mut(tab_idx).map(|t| &mut t.content) {
            Some(TabContent::Query { viewer }) => Some(viewer),
            _ => None,
        }
    }

    /// Do what the query tab at `tab_idx` asked for.
    pub(super) fn handle_query_request(
        &mut self,
        tab_idx: usize,
        request: QueryTabRequest,
        ctx: &egui::Context,
    ) {
        match request {
            QueryTabRequest::Run {
                browser_id,
                request,
            } => self.start_query(tab_idx, browser_id, *request, ctx),
            QueryTabRequest::RefreshLibrary => {
                let entries = query_library::scan(&query_library::library_dir());
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.set_library(entries);
                }
            }
            QueryTabRequest::Load {
                path,
                from_library,
                new_tab,
            } => {
                let source = if from_library {
                    QuerySource::Library(path.clone())
                } else {
                    QuerySource::File(path.clone())
                };
                self.load_query_from(tab_idx, &path, Some(source), new_tab);
            }
            QueryTabRequest::OpenFile => {
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Open query")
                    .add_filter("Query or identifier", &["json", "dcm"])
                    .add_filter("All files", &["*"])
                    .pick_file()
                else {
                    return;
                };
                // A `.dcm` identifier is not a query document: saving goes
                // elsewhere, never over it.
                let is_json = path
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("json"));
                let source = is_json.then(|| QuerySource::File(path.clone()));
                self.load_query_from(tab_idx, &path, source, false);
            }
            QueryTabRequest::Save { query, to } => self.save_query(tab_idx, *query, to),
            QueryTabRequest::DeleteFromLibrary(path) => {
                let notice = std::fs::remove_file(&path)
                    .map(|()| "Deleted from the library".to_owned())
                    .map_err(|e| format!("{}: {e}", path.display()));
                let entries = query_library::scan(&query_library::library_dir());
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.notice(notice);
                    tab.set_library(entries);
                }
            }
            QueryTabRequest::ExportIdentifier { model, identifier } => {
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Export identifier")
                    .add_filter("DICOM", &["dcm"])
                    .set_file_name("query.dcm")
                    .save_file()
                else {
                    return;
                };
                let notice = identifier_file(model, &identifier)
                    .and_then(|f| f.write_to_file(&path).map_err(|e| e.to_string()))
                    .map(|()| format!("Identifier written to {}", path.display()));
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.notice(notice);
                }
            }
            QueryTabRequest::ExportResultsCsv(csv) => {
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Export results")
                    .add_filter("CSV", &["csv"])
                    .set_file_name("query-results.csv")
                    .save_file()
                else {
                    return;
                };
                let notice = std::fs::write(&path, csv)
                    .map(|()| format!("Results written to {}", path.display()))
                    .map_err(|e| format!("{}: {e}", path.display()));
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.notice(notice);
                }
            }
            QueryTabRequest::ExportResultsDcm { model, identifiers } => {
                let Some(dir) = rfd::FileDialog::new()
                    .set_title("Export response identifiers to folder")
                    .pick_folder()
                else {
                    return;
                };
                let notice = export_identifiers(&dir, model, &identifiers);
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.notice(notice);
                }
            }
            QueryTabRequest::LoadIntoBrowser {
                browser_id,
                rows,
                replace,
            } => {
                let notice = self.load_query_results_into_browser(browser_id, &rows, replace);
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.notice(notice);
                }
            }
            QueryTabRequest::Reveal {
                browser_id,
                study_uid,
                series_uid,
                sop_uid,
            } => {
                let notice = self.reveal_query_row(browser_id, study_uid, series_uid, sop_uid);
                if let Some(tab) = self.query_tab(tab_idx) {
                    tab.notice(notice);
                }
            }
            QueryTabRequest::CloseTab => {
                self.remove_tab(tab_idx);
                if self.active_tab > tab_idx {
                    self.active_tab -= 1;
                }
                self.active_tab = self
                    .active_tab
                    .min(self.instance_tabs.len().saturating_sub(1));
            }
        }
    }

    /// Read `path` into the tab, or into a new query tab on the same
    /// connection.
    fn load_query_from(
        &mut self,
        tab_idx: usize,
        path: &std::path::Path,
        source: Option<QuerySource>,
        new_tab: bool,
    ) {
        let read = query_library::read(path);
        let target = if new_tab && read.is_ok() {
            let browser_idx = self
                .query_tab(tab_idx)
                .and_then(|t| t.browser_id())
                .and_then(|id| self.browser_idx_by_id(id));
            self.open_query_tab(browser_idx);
            self.active_tab
        } else {
            tab_idx
        };
        let Some(tab) = self.query_tab(target) else {
            return;
        };
        match read {
            Ok((query, warnings)) => {
                info!("query loaded from {}", path.display());
                tab.load(query, source, warnings);
            }
            Err(e) => {
                warn!("query load failed: {e}");
                tab.notice(Err(e));
            }
        }
    }

    fn save_query(&mut self, tab_idx: usize, query: StoredQuery, to: SaveTarget) {
        let (path, source) = match to {
            SaveTarget::Library(existing) => {
                let dir = query_library::library_dir();
                let path = existing.unwrap_or_else(|| query_library::new_path(&dir, &query.name));
                (path.clone(), QuerySource::Library(path))
            }
            SaveTarget::File(Some(path)) => (path.clone(), QuerySource::File(path)),
            SaveTarget::File(None) => {
                let name = if query.name.is_empty() {
                    "query".to_owned()
                } else {
                    query_library::slug(&query.name)
                };
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Save query to file")
                    .add_filter("Query", &["json"])
                    .set_file_name(format!("{name}.json"))
                    .save_file()
                else {
                    return;
                };
                (path.clone(), QuerySource::File(path))
            }
        };
        let result = query_library::write(&path, &query);
        let in_library = matches!(source, QuerySource::Library(_));
        let entries = in_library.then(|| query_library::scan(&query_library::library_dir()));
        let Some(tab) = self.query_tab(tab_idx) else {
            return;
        };
        match result {
            Ok(()) => {
                tab.saved(source, &query);
                tab.notice(Ok(format!("Saved to {}", path.display())));
            }
            Err(e) => tab.notice(Err(e)),
        }
        if let Some(entries) = entries {
            tab.set_library(entries);
        }
    }

    /// Start a run of `request` on browser tab `browser_id`'s backend as it
    /// is now.
    fn start_query(
        &mut self,
        tab_idx: usize,
        browser_id: u64,
        request: RawFindRequest,
        ctx: &egui::Context,
    ) {
        let backend = self
            .browser_idx_by_id(browser_id)
            .and_then(|bi| self.browser_tabs[bi].backend.clone());
        let Some(TabContent::Query { viewer }) =
            self.instance_tabs.get_mut(tab_idx).map(|t| &mut t.content)
        else {
            return;
        };
        let Some(backend) = backend else {
            viewer.run_failed("The connection's browser tab was closed.".to_owned());
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = QueryCancel::new();
        viewer.attach_run(rx, cancel.clone());
        let ctx = ctx.clone();
        spawn_stream("raw-query", self.worker(), move |_| {
            run_raw_query(backend, &request, &cancel, &tx, &|| ctx.request_repaint());
        });
    }
}

/// One numbered `.dcm` per identifier.
fn export_identifiers(
    dir: &std::path::Path,
    model: InfoModel,
    identifiers: &[dicom_object::InMemDicomObject],
) -> Result<String, String> {
    for (i, id) in identifiers.iter().enumerate() {
        let path: PathBuf = dir.join(format!("response-{:05}.dcm", i + 1));
        identifier_file(model, id)
            .and_then(|f| f.write_to_file(&path).map_err(|e| e.to_string()))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(format!(
        "{} identifier(s) written to {}",
        identifiers.len(),
        dir.display()
    ))
}

/// Run `request`, sending every event as it arrives. A send that fails means
/// the tab is gone or ran again: the query is stopped.
pub(super) fn run_raw_query(
    backend: Arc<dyn DicomBackend>,
    request: &RawFindRequest,
    cancel: &QueryCancel,
    tx: &Sender<QueryMsg>,
    repaint: &dyn Fn(),
) {
    let mut gone = false;
    let result = backend.raw_find(request, cancel, &mut |event| {
        if gone {
            return;
        }
        if tx.send(QueryMsg::Events(vec![event])).is_err() {
            gone = true;
            cancel.cancel();
        }
        repaint();
    });
    if let Err(e) = result
        && !gone
    {
        let _ = tx.send(QueryMsg::Failed(e.0));
    }
    repaint();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendError, FindEvent, Patient, Series, StudyQuery};
    use crate::dicomhelper::qr_keys::InfoModel;
    use dicom_object::InMemDicomObject;
    use std::time::Duration;

    /// Answers `n` pending responses, then success — or stops early when
    /// cancelled, as a backend does.
    struct Fake {
        n: usize,
        fail: bool,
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
        fn query_instances(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<Vec<crate::backend::Instance>, BackendError> {
            Ok(Vec::new())
        }
        fn get_instance_object(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<dicom_object::DefaultDicomObject, BackendError> {
            Err(BackendError("no".to_owned()))
        }
        fn store_instance(&self, _: &std::path::Path) -> Result<(), BackendError> {
            Ok(())
        }
        fn store_instance_object(
            &self,
            _: &dicom_object::DefaultDicomObject,
        ) -> Result<(), BackendError> {
            Ok(())
        }
        fn raw_find(
            &self,
            _: &RawFindRequest,
            cancel: &QueryCancel,
            on_event: &mut dyn FnMut(FindEvent),
        ) -> Result<(), BackendError> {
            if self.fail {
                return Err(BackendError("connection refused".to_owned()));
            }
            for _ in 0..self.n {
                if cancel.is_cancelled() {
                    on_event(FindEvent::Done {
                        status: 0xFE00,
                        error_comment: String::new(),
                        offending: Vec::new(),
                        after_cancel: true,
                        elapsed: Duration::ZERO,
                    });
                    return Ok(());
                }
                on_event(FindEvent::Response {
                    status: 0xFF00,
                    identifier: Some(InMemDicomObject::new_empty()),
                    decode_error: None,
                    elapsed: Duration::ZERO,
                });
            }
            on_event(FindEvent::Done {
                status: 0,
                error_comment: String::new(),
                offending: Vec::new(),
                after_cancel: false,
                elapsed: Duration::ZERO,
            });
            Ok(())
        }
    }

    fn request() -> RawFindRequest {
        RawFindRequest::new(InfoModel::StudyRoot, InMemDicomObject::new_empty())
    }

    #[test]
    fn every_event_reaches_the_tab() {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = QueryCancel::new();
        run_raw_query(
            Arc::new(Fake { n: 3, fail: false }),
            &request(),
            &cancel,
            &tx,
            &|| {},
        );
        let events: Vec<FindEvent> = rx
            .try_iter()
            .flat_map(|m| match m {
                QueryMsg::Events(e) => e,
                QueryMsg::Failed(e) => panic!("{e}"),
            })
            .collect();
        assert_eq!(events.len(), 4);
        assert!(events[3].is_terminal());
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn a_closed_tab_stops_the_query() {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        let cancel = QueryCancel::new();
        run_raw_query(
            Arc::new(Fake {
                n: 100,
                fail: false,
            }),
            &request(),
            &cancel,
            &tx,
            &|| {},
        );
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn a_transport_failure_is_reported() {
        let (tx, rx) = std::sync::mpsc::channel();
        run_raw_query(
            Arc::new(Fake { n: 0, fail: true }),
            &request(),
            &QueryCancel::new(),
            &tx,
            &|| {},
        );
        assert!(matches!(rx.try_recv(), Ok(QueryMsg::Failed(e)) if e.contains("refused")));
    }
}
