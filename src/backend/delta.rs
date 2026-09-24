//! Asking an archive the cheapest question it can answer about what changed
//! (plan-46 §4.4).
//!
//! A top-level query is the *expensive* question: "list everything you have".
//! Most archives can answer something smaller — a change feed cursor, a
//! `_lastUpdated` search, a patient-level census, a directory timestamp — and
//! the answer to the smaller question says *where* to look, which a targeted
//! re-query then resolves.
//!
//! The abstraction is deliberately thin. A probe returns coordinates in the
//! [`ChangedScope`] vocabulary plan-41 already defined, or admits it cannot
//! tell; what happens next — `reconcile_scopes` for a scoped answer, today's
//! full sweep for an `Unknown` — is identical for every backend. That is why
//! this is a capability handed out by
//! [`build_backend`](super::build_backend) beside `watch` and `changes`, and
//! not a method on [`DicomBackend`](super::DicomBackend): absent means "always
//! sweep", which is a state every caller already handles.
//!
//! **`Unknown` is a first-class, expected answer.** A change feed is a gateway
//! extension and no other DICOMweb server — and no DIMSE one — has anything of
//! the kind, so the common path is: paint the stored snapshot, sweep behind
//! it. A probe decides how much *better* than that a given archive can do, and
//! never whether the tree can become correct at all.
//!
//! **Every probe fails closed.** A truncated feed, a cursor that was never
//! stored, a transport error, a missing capability and a snapshot that was
//! never complete all produce [`DeltaOutcome::Unknown`], never
//! [`DeltaOutcome::UpToDate`]. A wrong "nothing changed" is the single most
//! damaging failure this machinery can have, because it is silent (plan-46
//! §9.2).

use serde::{Deserialize, Serialize};

use super::watch::ChangedScope;

/// What a probe needs to remember about an archive between sessions.
///
/// Stored as one small JSON object per archive in the snapshot's `probe_state`
/// column. Its *shape is the probe's business and not the cache's*: the cache
/// reads and writes it opaquely, so adding a probe never migrates the schema.
/// Every field is optional and `#[serde(default)]`, so a state written by an
/// older build — or by a different probe — round-trips rather than failing to
/// parse.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeState {
    /// DICOMweb: the last `CHANGES-RS` cursor this client consumed.
    ///
    /// Persisting it is the whole of `ProbeStateOnly` (plan-46 §6.1): the next
    /// session's first poll resumes from here instead of re-establishing from
    /// `None`, so plan-41's per-patient markers survive a restart rather than
    /// silently resetting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed_cursor: Option<u64>,
    /// FHIR: the server-assigned instant the last probe saw, as the server
    /// spelled it. Never the client's clock — skew between workstation and
    /// server would silently skip changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    /// DIMSE: whether this archive answered a patient-level C-FIND carrying
    /// `NumberOfPatientRelatedStudies`. `Some(false)` is remembered so a
    /// rejected presentation context is not retried on every connect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patient_counts: Option<bool>,
}

impl ProbeState {
    /// Parse a stored `probe_state` column. Anything unreadable degrades to an
    /// empty state, which every probe treats as "cannot tell".
    pub fn from_json(text: &str) -> Self {
        if text.trim().is_empty() {
            return Self::default();
        }
        serde_json::from_str(text).unwrap_or_default()
    }

    /// The column value. `{}` when nothing is remembered.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned())
    }
}

/// What the cheapest available question told us about an archive since the
/// snapshot was taken.
#[derive(Debug, Clone)]
pub enum DeltaOutcome {
    /// Nothing changed. The snapshot is current and no top-level query runs.
    UpToDate { probe: ProbeState },
    /// These scopes changed; everything else in the snapshot is still valid.
    Scoped {
        scopes: Vec<ChangedScope>,
        probe: ProbeState,
    },
    /// Cannot tell — no capability, truncated history, a cursor too old, a
    /// transport error, or a snapshot that was never complete. Sweep.
    Unknown(&'static str),
}

impl DeltaOutcome {
    /// One phrase for the log and the header, saying what was actually checked
    /// rather than what we would like to claim.
    pub fn summary(&self) -> String {
        match self {
            // Deliberately not "up to date": a probe checks one thing, and the
            // header must not promise more than that thing (plan-46 §5).
            DeltaOutcome::UpToDate { .. } => "no changes reported".to_owned(),
            DeltaOutcome::Scoped { scopes, .. } => {
                let n = distinct_patients(scopes);
                format!("updating {n} patient(s)…")
            }
            DeltaOutcome::Unknown(reason) => (*reason).to_owned(),
        }
    }
}

/// How many distinct patients a scope list names.
pub fn distinct_patients(scopes: &[ChangedScope]) -> usize {
    let mut ids: Vec<&str> = scopes.iter().map(|s| s.patient_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.len()
}

/// A backend that can be asked what changed since a [`ProbeState`], more
/// cheaply than by listing its whole contents.
///
/// Handed out by `build_backend` beside `watch` and `changes`; absent means
/// "always sweep".
pub trait DeltaProbe: Send + Sync {
    fn probe(&self, since: &ProbeState) -> DeltaOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_state_round_trips_through_its_column() {
        let state = ProbeState {
            feed_cursor: Some(4711),
            ..ProbeState::default()
        };
        assert_eq!(ProbeState::from_json(&state.to_json()), state);
    }

    #[test]
    fn an_empty_state_is_the_empty_object_and_back() {
        assert_eq!(ProbeState::default().to_json(), "{}");
        assert_eq!(ProbeState::from_json("{}"), ProbeState::default());
        assert_eq!(ProbeState::from_json(""), ProbeState::default());
    }

    /// A state written by a build that knows a probe this one does not must not
    /// take the whole snapshot down with it — the column is opaque on purpose.
    #[test]
    fn an_unknown_field_is_ignored_rather_than_fatal() {
        let state = ProbeState::from_json(r#"{"feed_cursor": 12, "future_probe": "x"}"#);
        assert_eq!(state.feed_cursor, Some(12));
    }

    #[test]
    fn unreadable_state_degrades_to_cannot_tell() {
        assert_eq!(ProbeState::from_json("not json"), ProbeState::default());
    }

    #[test]
    fn distinct_patients_counts_a_patient_once_however_many_studies_moved() {
        let scopes = vec![
            ChangedScope {
                patient_id: "P1".to_owned(),
                study_instance_uid: Some("S1".to_owned()),
                series_instance_uid: None,
            },
            ChangedScope {
                patient_id: "P1".to_owned(),
                study_instance_uid: Some("S2".to_owned()),
                series_instance_uid: None,
            },
            ChangedScope::patient("P2"),
        ];
        assert_eq!(distinct_patients(&scopes), 2);
    }
}
