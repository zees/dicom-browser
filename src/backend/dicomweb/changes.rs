//! Archive change feed (plan-41) and the connect-time delta probe (plan-46).

use crate::backend::dicomweb::http::SendTraced as _;
use std::sync::atomic::Ordering;

use log::{debug, info, warn};
use serde::Deserialize;

use super::http::reqwest_error_chain;
use super::{CapabilitiesBody, DicomwebBackend, ServiceCapabilities};
use crate::backend::BackendError;
use crate::backend::delta::{DeltaOutcome, DeltaProbe, ProbeState};
use crate::backend::watch::{ChangeBatch, ChangeFeed, ChangedScope, PollOutcome};

/// States of `DicomwebBackend::feed_state`.
///
/// An `AtomicU8` rather than a `OnceLock<bool>` because the disabled state is
/// also reached *after* a successful discovery, when the advertised endpoint
/// turns out not to work (plan-41 §4.2).
pub(super) mod feed_state {
    pub const UNKNOWN: u8 = 0;
    pub const ENABLED: u8 = 1;
    pub const DISABLED: u8 = 2;
}

/// The collapse level this client asks the feed for.
///
/// Only ever the coarsest thing the tree needs and the finest the server
/// offers — never `instance`, which would mean paging through one row per
/// stored instance to learn where to put a marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FeedLevel {
    /// Which patients changed. The fallback: a gateway that predates
    /// `level=series`, or one that does not advertise its accepted levels.
    Patient = 0,
    /// Which (patient, study, series) changed — enough to mark the tree where
    /// it actually moved.
    Series = 1,
}

impl FeedLevel {
    fn as_str(self) -> &'static str {
        match self {
            FeedLevel::Patient => "patient",
            FeedLevel::Series => "series",
        }
    }

    fn from_u8(v: u8) -> Self {
        if v == FeedLevel::Series as u8 {
            FeedLevel::Series
        } else {
            FeedLevel::Patient
        }
    }
}

/// The finest level this client can use against a server advertising `caps`.
///
/// Feature-tested, never version-tested. `levels` enumerates accepted values of
/// the `level` parameter; a server that omits it (it predates the field) still
/// gets `patient`, which has been accepted for as long as `level` has existed.
/// A server that does not advertise `level` at all has no usable feed: polling
/// the raw instance log is the cost the collapse exists to avoid.
fn feed_level(caps: &ServiceCapabilities) -> Option<FeedLevel> {
    if !caps.query_parameters.iter().any(|p| p == "level") {
        return None;
    }
    if caps.levels.iter().any(|l| l == "series") {
        return Some(FeedLevel::Series);
    }
    if caps.levels.is_empty() || caps.levels.iter().any(|l| l == "patient") {
        return Some(FeedLevel::Patient);
    }
    None
}

/// One `(patient, study, series)` the feed reported at `level=series`.
#[derive(Debug, Deserialize)]
struct ChangedSeriesEntry {
    #[serde(default)]
    patient_id: String,
    #[serde(default)]
    study_instance_uid: String,
    #[serde(default)]
    series_instance_uid: String,
}

/// `GET {base}/changes?level=patient|series` — dicom-gateway plan 16 §4.2 and
/// its `level=series` addendum. One struct for both: the level asked for
/// decides which of the two arrays the server fills in.
#[derive(Debug, Deserialize)]
struct ChangesResponse {
    #[serde(default)]
    patients: Vec<String>,
    #[serde(default)]
    series: Vec<ChangedSeriesEntry>,
    #[serde(default)]
    last: u64,
    /// Missing means complete. Defaulting to `false` would make a server that
    /// omits it look permanently backlogged and be polled in a tight loop.
    #[serde(default = "bool_true")]
    done: bool,
    #[serde(default)]
    truncated: bool,
}

fn bool_true() -> bool {
    true
}

/// The feed reports a coordinate its entry did not name as the empty string
/// (a study-scoped deletion has no series UID). `None` says the same thing in
/// the shape the rest of the app expects.
fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

impl DicomwebBackend {
    /// Ask the capabilities document whether this server serves a usable change
    /// feed, and remember the answer for the life of the backend.
    ///
    /// Feature-tested, not version-tested: the poller needs `level=patient`
    /// (polling the raw instance log would mean paginating thousands of entries
    /// to learn which patients changed), so the advertised `queryParameters`
    /// must include `level`.
    fn discover_change_feed(&self) -> bool {
        let level = match self
            .client
            .request(reqwest::Method::OPTIONS, &self.base_url)
            .header("Accept", "application/dicom+json")
            .send_traced("change feed discovery")
        {
            Ok(resp) => resp
                .json::<CapabilitiesBody>()
                .ok()
                .and_then(|b| b.changes)
                .and_then(|c| c.changes_rs)
                .and_then(|s| feed_level(&s)),
            Err(e) => {
                // No speculative request to /changes as a fallback: a server
                // whose capabilities cannot be read is exactly the one most
                // likely to answer a guess confusingly.
                debug!(
                    "change feed: capabilities unreadable for {}: {}",
                    self.base_url,
                    reqwest_error_chain(&e)
                );
                None
            }
        };

        match level {
            Some(level) => {
                self.feed_level
                    .store(level as u8, std::sync::atomic::Ordering::Relaxed);
                self.feed_state
                    .store(feed_state::ENABLED, Ordering::Relaxed);
                info!(
                    "change feed: available at {}/changes at {} level",
                    self.base_url,
                    level.as_str()
                );
                true
            }
            None => {
                self.feed_state
                    .store(feed_state::DISABLED, Ordering::Relaxed);
                debug!("change feed: not advertised by {}", self.base_url);
                false
            }
        }
    }

    /// Give up on the feed permanently and say why once.
    fn disable_feed(&self, reason: &str) {
        if self
            .feed_state
            .swap(feed_state::DISABLED, Ordering::Relaxed)
            != feed_state::DISABLED
        {
            warn!("change feed: disabled for {} — {reason}", self.base_url);
        }
    }
}

impl ChangeFeed for DicomwebBackend {
    fn poll_changes(&self, since: Option<u64>) -> Result<PollOutcome, BackendError> {
        match self.feed_state.load(Ordering::Relaxed) {
            feed_state::DISABLED => return Ok(PollOutcome::Unsupported),
            feed_state::UNKNOWN if !self.discover_change_feed() => {
                return Ok(PollOutcome::Unsupported);
            }
            _ => {}
        }

        let level = FeedLevel::from_u8(self.feed_level.load(Ordering::Relaxed));
        let url = self.endpoint("changes");
        let mut request_url = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid change feed URL {url}: {e}")))?;
        {
            let mut q = request_url.query_pairs_mut();
            q.append_pair("level", level.as_str());
            if let Some(s) = since {
                q.append_pair("since", &s.to_string());
            }
        }

        let resp = self
            .client
            .get(request_url)
            .send_traced("change feed")
            .map_err(|e| {
                // Transient: keep the cursor and retry on the next interval.
                BackendError(format!(
                    "change feed request failed: {}",
                    reqwest_error_chain(&e)
                ))
            })?;

        let status = resp.status();
        if !status.is_success() {
            // The server advertised the feed. These two say it will not serve
            // it to us, so retrying forever is pointless.
            if matches!(status.as_u16(), 404 | 501) {
                self.disable_feed("advertised but not served (server bug)");
                return Ok(PollOutcome::Unsupported);
            }
            if matches!(status.as_u16(), 401 | 403) {
                self.disable_feed("endpoint is restricted although queries work");
                return Ok(PollOutcome::Unsupported);
            }
            return Err(BackendError(format!("change feed returned HTTP {status}")));
        }

        let body: ChangesResponse = resp
            .json()
            .map_err(|e| BackendError(format!("change feed response not JSON: {e}")))?;

        // At `patient` level the server fills `patients`; at `series` level it
        // fills `series`. Reading whichever is populated rather than branching
        // on the requested level means a server that answered at a coarser
        // level than asked is still understood.
        let mut scopes: Vec<ChangedScope> = body
            .series
            .into_iter()
            .map(|e| ChangedScope {
                patient_id: e.patient_id,
                study_instance_uid: non_empty(e.study_instance_uid),
                series_instance_uid: non_empty(e.series_instance_uid),
            })
            .collect();
        scopes.extend(body.patients.into_iter().map(ChangedScope::patient));

        Ok(PollOutcome::Batch(ChangeBatch {
            last: body.last,
            scopes,
            done: body.done,
            truncated: body.truncated,
        }))
    }
}

/// Pages of `CHANGES-RS` a single probe will replay before giving up.
///
/// A probe runs on the connect path with the user waiting, so a backlog that
/// needs more than this is not worth replaying page by page — the full sweep
/// that `Unknown` triggers is the cheaper answer at that point.
const MAX_PROBE_PAGES: usize = 20;

impl DeltaProbe for DicomwebBackend {
    /// Replay the change feed from the stored cursor (plan-46 §4.4.1).
    ///
    /// **Ask the capabilities document; never probe speculatively.** Where
    /// `CHANGES-RS` is not advertised — Orthanc, the cloud services, every
    /// archive we do not recognise, which is the common case — this returns
    /// `Unknown` *without issuing a request* and the connect is a full QIDO
    /// sweep under a painted tree. Nothing in the standard answers this
    /// question: QIDO-RS defines no resource above Studies and PS3.18 reports
    /// no modification times, so there is nothing else to fall back to.
    fn probe(&self, since: &ProbeState) -> DeltaOutcome {
        // `poll_changes` discovers the feed on its first call; asking here
        // first keeps a server with no feed from being sent anything at all.
        match self.feed_state.load(Ordering::Relaxed) {
            feed_state::DISABLED => return DeltaOutcome::Unknown("no delta capability"),
            feed_state::UNKNOWN if !self.discover_change_feed() => {
                return DeltaOutcome::Unknown("no delta capability");
            }
            _ => {}
        }
        // Without a cursor there is no "since" to replay from, and
        // `poll_changes(None)` deliberately reports nothing while establishing
        // one. Treating that as "nothing changed" would be exactly the silent
        // wrong answer of plan-46 §9.2.
        let Some(mut cursor) = since.feed_cursor else {
            return DeltaOutcome::Unknown("no stored feed cursor");
        };

        let mut scopes: Vec<ChangedScope> = Vec::new();
        for _ in 0..MAX_PROBE_PAGES {
            match self.poll_changes(Some(cursor)) {
                Ok(PollOutcome::Unsupported) => {
                    return DeltaOutcome::Unknown("no delta capability");
                }
                // Truncation means "no per-patient claim can be trusted"; it
                // must never be mistaken for an empty delta.
                Ok(PollOutcome::Batch(b)) if b.truncated => {
                    return DeltaOutcome::Unknown("change feed truncated");
                }
                Ok(PollOutcome::Batch(b)) => {
                    cursor = b.last;
                    scopes.extend(b.scopes);
                    if b.done {
                        let probe = ProbeState {
                            feed_cursor: Some(cursor),
                            ..since.clone()
                        };
                        scopes.dedup();
                        return if scopes.is_empty() {
                            DeltaOutcome::UpToDate { probe }
                        } else {
                            DeltaOutcome::Scoped { scopes, probe }
                        };
                    }
                }
                Err(e) => {
                    debug!("delta probe: {} feed unreachable: {e}", self.base_url);
                    return DeltaOutcome::Unknown("change feed unreachable");
                }
            }
        }
        DeltaOutcome::Unknown("change feed backlog too long")
    }
}

#[cfg(test)]
mod tests {
    use super::{ChangesResponse, FeedLevel, feed_level, feed_state, non_empty};
    use crate::backend::delta::{DeltaOutcome, DeltaProbe, ProbeState};
    use crate::backend::dicomweb::CapabilitiesBody;
    use crate::backend::dicomweb::tests::unreachable_backend;
    use std::sync::atomic::Ordering;

    // ── Change feed discovery (plan-41 §4) ────────────────────────────────

    /// Does this capabilities document describe a feed this client can use?
    ///
    /// Mirrors the predicate in `discover_change_feed` so the decision can be
    /// tested against fixtures without HTTP.
    fn chosen_level(json: &str) -> Option<FeedLevel> {
        serde_json::from_str::<CapabilitiesBody>(json)
            .ok()
            .and_then(|b| b.changes)
            .and_then(|c| c.changes_rs)
            .and_then(|s| feed_level(&s))
    }

    fn feed_usable(json: &str) -> bool {
        chosen_level(json).is_some()
    }

    const WITH_LEVEL: &str = r#"{
        "studies": {"QIDO-RS": {"description": "q", "mimeTypes": []}},
        "changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit", "patient", "level"]
        }}
    }"#;

    #[test]
    fn a_feed_advertising_level_but_no_values_falls_back_to_patient() {
        // A gateway from before `levels` existed. `patient` has been accepted
        // for as long as `level` has, so this is safe to assume — and assuming
        // `series` instead would earn a 400 on every poll.
        assert_eq!(chosen_level(WITH_LEVEL), Some(FeedLevel::Patient));
    }

    #[test]
    fn the_finest_advertised_level_is_chosen() {
        let with_series = r#"{"changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit", "patient", "level"],
            "levels": ["instance", "patient", "series"]
        }}}"#;
        assert_eq!(chosen_level(with_series), Some(FeedLevel::Series));
    }

    #[test]
    fn a_server_advertising_only_instance_level_has_no_usable_feed() {
        // Polling the raw log would mean paging through one row per stored
        // instance to learn where to put a marker — the cost the collapse
        // levels exist to avoid.
        let instance_only = r#"{"changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit", "level"],
            "levels": ["instance"]
        }}}"#;
        assert_eq!(chosen_level(instance_only), None);
    }

    #[test]
    fn no_changes_key_means_no_feed() {
        // Exactly today's gateway document, before plan 16 landed. This is the
        // backward-compatibility case: it must parse, and it must not enable
        // polling.
        let legacy = r#"{"studies": {
            "QIDO-RS":  {"description": "q", "mimeTypes": ["application/dicom+json"]},
            "WADO-RS":  {"description": "r", "mimeTypes": []},
            "STOW-RS":  {"description": "s", "mimeTypes": []},
            "SEND-RS":  {"description": "p", "mimeTypes": []}
        }}"#;
        assert!(
            serde_json::from_str::<CapabilitiesBody>(legacy).is_ok(),
            "a pre-plan-16 capabilities document must still deserialize"
        );
        assert!(!feed_usable(legacy));
    }

    #[test]
    fn a_feed_without_level_is_not_usable() {
        // Feature-tested, not version-tested: without server-side collapsing
        // the client would have to paginate the raw instance log, which is the
        // cost the feed exists to avoid.
        let no_level = r#"{"changes": {"CHANGES-RS": {
            "description": "Change log",
            "mimeTypes": ["application/json"],
            "queryParameters": ["since", "limit"]
        }}}"#;
        assert!(!feed_usable(no_level));
    }

    fn reason(outcome: &DeltaOutcome) -> &'static str {
        match outcome {
            DeltaOutcome::Unknown(r) => r,
            DeltaOutcome::UpToDate { .. } => "up-to-date",
            DeltaOutcome::Scoped { .. } => "scoped",
        }
    }

    /// The path essentially every DICOMweb connection takes: Orthanc, the cloud
    /// services, every archive we do not recognise. The capabilities document
    /// has no `changes` key, so the probe answers `Unknown` **without issuing a
    /// request** and the connect is a full sweep under a painted tree.
    #[test]
    fn a_server_with_no_advertised_feed_yields_unknown_and_issues_no_request() {
        let backend = unreachable_backend();
        // What `discover_change_feed` settles on for such a document.
        backend
            .feed_state
            .store(feed_state::DISABLED, Ordering::Relaxed);

        let started = std::time::Instant::now();
        let outcome = backend.probe(&ProbeState {
            feed_cursor: Some(10),
            ..ProbeState::default()
        });

        assert_eq!(reason(&outcome), "no delta capability");
        // A request to an unroutable address cannot return this fast.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "the probe must not have gone to the network"
        );
    }

    /// An advertised feed with nothing to replay from is not "nothing changed":
    /// `poll_changes(None)` deliberately reports nothing while it establishes a
    /// cursor, and reading that as up-to-date is exactly the silent wrong answer
    /// of plan-46 §9.2.
    #[test]
    fn an_advertised_feed_with_no_stored_cursor_yields_unknown_without_polling() {
        let backend = unreachable_backend();
        backend
            .feed_state
            .store(feed_state::ENABLED, Ordering::Relaxed);

        let started = std::time::Instant::now();
        let outcome = backend.probe(&ProbeState::default());

        assert_eq!(reason(&outcome), "no stored feed cursor");
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
    }

    #[test]
    fn a_changed_series_entry_parses_and_empty_coordinates_become_none() {
        // The feed reports a coordinate its entry did not name as the empty
        // string — a study-scoped deletion has no series UID.
        let r: ChangesResponse = serde_json::from_str(
            r#"{"series": [
                 {"patient_id": "P1", "study_instance_uid": "1.2", "series_instance_uid": "1.2.3"},
                 {"patient_id": "P1", "study_instance_uid": "1.9", "series_instance_uid": ""}
               ], "last": 12}"#,
        )
        .unwrap();
        assert_eq!(r.series.len(), 2);
        assert_eq!(
            non_empty(r.series[0].series_instance_uid.clone()),
            Some("1.2.3".to_owned())
        );
        assert_eq!(non_empty(r.series[1].series_instance_uid.clone()), None);
        assert!(
            r.patients.is_empty(),
            "a series-level answer fills only `series`"
        );
    }

    #[test]
    fn unknown_services_and_resources_are_ignored() {
        // A future gateway advertising more must not break this client.
        let extended = r#"{
            "studies": {"QIDO-RS": {"description": "q", "mimeTypes": []},
                        "FUTURE-RS": {"description": "?", "mimeTypes": []}},
            "changes": {"CHANGES-RS": {
                "description": "Change log",
                "mimeTypes": ["application/json"],
                "queryParameters": ["since", "limit", "patient", "level", "wait"],
                "levels": ["instance", "patient", "series", "study"]
            }},
            "workitems": {"UPS-RS": {"description": "?", "mimeTypes": []}}
        }"#;
        assert!(feed_usable(extended));
    }

    #[test]
    fn a_changes_response_parses_with_fields_missing() {
        // `done` defaults to true: a server that omits it must not be polled in
        // a tight loop as though it were permanently backlogged.
        let r: ChangesResponse = serde_json::from_str(r#"{"last": 7}"#).unwrap();
        assert_eq!(r.last, 7);
        assert!(r.patients.is_empty());
        assert!(r.done);
        assert!(!r.truncated);

        let full: ChangesResponse = serde_json::from_str(
            r#"{"patients": ["P1", "P2"], "last": 9, "done": false, "truncated": true}"#,
        )
        .unwrap();
        assert_eq!(full.patients, vec!["P1", "P2"]);
        assert!(!full.done);
        assert!(full.truncated);
    }
}
