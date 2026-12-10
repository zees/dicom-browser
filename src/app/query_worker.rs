//! The query editor tab's side of the app (plan-83 phase 3): opening the
//! tab, keeping its connection list current, and running its queries.
//!
//! A run streams [`FindEvent`]s into a channel the tab owns. Closing the tab
//! (or starting another run) drops the receiver; the next send then fails and
//! the worker stops the query — so no result outlives its tab.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use super::DicomBrowserApp;
use super::spawn::spawn_stream;
use super::types::{TabContent, TabGroup, ViewerTabInit};
use crate::backend::{DicomBackend, QueryCancel, RawFindRequest};
use crate::ui::query_tab::{ConnectionChoice, QueryMsg, QueryTab, QueryTabRequest};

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
        let viewer = QueryTab::new(browser_id, search.as_deref(), charset, salt);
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
                    web: matches!(t.connection, Some(crate::config::Connection::DicomWeb(_))),
                })
                .collect(),
        );
    }

    /// Start the run the query tab at `tab_idx` asked for, on its browser
    /// tab's backend as it is now.
    pub(super) fn start_query(
        &mut self,
        tab_idx: usize,
        request: QueryTabRequest,
        ctx: &egui::Context,
    ) {
        let QueryTabRequest::Run {
            browser_id,
            request,
        } = request;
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
