//! Aggregating DICOM Instances Transferred (plan-70 decision 5).
//!
//! One message per patient, peer and direction, not one per instance: a
//! 2 000-slice CT is one message listing its study with a count per SOP
//! class. A group is sent once it has been idle for [`IDLE`], once it holds
//! [`MAX_INSTANCES`], and at shutdown.
//!
//! One aggregator serves every backend, with one flushing thread started on
//! the first transfer. That replaces the per-backend aggregator flushed on
//! `Drop` that the plan sketched: a backend is shared by many workers and its
//! last owner is hard to pin down, whereas exit flushes the whole set.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Trace;
use super::event::{AuditEvent, Direction, Outcome, PatientRef, Peer, StudyRef};

/// A group's message, with the trace of the work that started the group.
type Traced = (AuditEvent, Option<Trace>);

/// A group with no new instance for this long is sent.
const IDLE: Duration = Duration::from_secs(5);
/// A group is sent at once when it reaches this many instances, keeping a
/// message well below the size an ARR accepts.
const MAX_INSTANCES: usize = 1000;

/// What a message is about: one patient's transfer with a peer (A.5.3.7
/// allows one patient per message), or everything written to one local
/// destination (an Export lists all its patients).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Peer {
        direction: Direction,
        peer: Peer,
        patient: PatientRef,
    },
    Media {
        destination: String,
        anonymized: bool,
    },
}

/// Instances per study and SOP class, as (transferred, failed).
#[derive(Debug, Default)]
struct Group {
    patients: BTreeSet<PatientRef>,
    studies: BTreeMap<String, BTreeMap<String, (usize, usize)>>,
    total: usize,
    last: Option<Instant>,
    /// The trace of the group's first instance (plan-70 decision 11): the
    /// message is sent later, from another thread, outside that span.
    trace: Option<Trace>,
}

impl Group {
    fn add(
        &mut self,
        patient: &PatientRef,
        study_uid: &str,
        sop_class: &str,
        ok: bool,
        now: Instant,
    ) {
        if !self.patients.contains(patient) {
            self.patients.insert(patient.clone());
        }
        let counts = self
            .studies
            .entry(study_uid.to_owned())
            .or_default()
            .entry(sop_class.to_owned())
            .or_default();
        if ok {
            counts.0 += 1;
        } else {
            counts.1 += 1;
        }
        self.total += 1;
        self.last = Some(now);
    }

    fn into_event(self, key: Key) -> Traced {
        let trace = self.trace;
        let (mut done, mut failed) = (0, 0);
        let studies = self
            .studies
            .into_iter()
            .map(|(uid, classes)| StudyRef {
                uid,
                sop_classes: classes
                    .into_iter()
                    .filter_map(|(class, (ok, bad))| {
                        done += ok;
                        failed += bad;
                        // A SOP class counts the instances that did move.
                        (ok > 0).then_some((class, ok))
                    })
                    .collect(),
            })
            .collect();
        let outcome = match (done, failed) {
            (_, 0) => Outcome::Success,
            (0, _) => Outcome::SeriousFailure,
            _ => Outcome::MinorFailure,
        };
        let event = match key {
            Key::Peer {
                direction,
                peer,
                patient,
            } => AuditEvent::InstancesTransferred {
                direction,
                peer,
                patient,
                studies,
                outcome,
            },
            Key::Media {
                destination,
                anonymized,
            } => AuditEvent::Export {
                destination,
                patients: self.patients.into_iter().collect(),
                studies,
                anonymized,
                outcome,
            },
        };
        (event, trace)
    }
}

#[derive(Default)]
struct Pending {
    groups: HashMap<Key, Group>,
}

impl Pending {
    /// Add one instance; returns the group's message when it is full.
    fn add(
        &mut self,
        key: Key,
        one: &Instance<'_>,
        now: Instant,
        trace: Option<Trace>,
    ) -> Option<Traced> {
        let group = self.groups.entry(key.clone()).or_default();
        if group.total == 0 {
            group.trace = trace;
        }
        group.add(one.patient, one.study_uid, one.sop_class, one.ok, now);
        if group.total < MAX_INSTANCES {
            return None;
        }
        let group = self.groups.remove(&key)?;
        Some(group.into_event(key))
    }

    /// The messages of every group idle since `now - IDLE` (all of them
    /// with `all`), and how long until the next one is due.
    fn take_due(&mut self, now: Instant, all: bool) -> (Vec<Traced>, Option<Duration>) {
        let due: Vec<Key> = self
            .groups
            .iter()
            .filter(|(_, g)| {
                all || g
                    .last
                    .is_none_or(|t| now.saturating_duration_since(t) >= IDLE)
            })
            .map(|(k, _)| k.clone())
            .collect();
        let events = due
            .into_iter()
            .filter_map(|k| self.groups.remove(&k).map(|g| g.into_event(k)))
            .collect();
        let next = self
            .groups
            .values()
            .filter_map(|g| g.last)
            .map(|t| IDLE.saturating_sub(now.saturating_duration_since(t)))
            .min();
        (events, next)
    }
}

struct Aggregator {
    pending: Mutex<Pending>,
    wake: Condvar,
}

/// Started on the first transfer.
static AGGREGATOR: OnceLock<&'static Aggregator> = OnceLock::new();

fn aggregator() -> &'static Aggregator {
    AGGREGATOR.get_or_init(|| {
        let a: &'static Aggregator = Box::leak(Box::new(Aggregator {
            pending: Mutex::new(Pending::default()),
            wake: Condvar::new(),
        }));
        if let Err(e) = std::thread::Builder::new()
            .name("audit-transfers".to_owned())
            .spawn(move || flush_loop(a))
        {
            // Without the thread, groups are still sent when full and at exit.
            log::error!("[AUDIT] cannot start the transfer aggregator: {e}");
        }
        a
    })
}

fn flush_loop(a: &'static Aggregator) {
    let mut pending = a.pending.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        let (events, next) = pending.take_due(Instant::now(), false);
        if !events.is_empty() {
            // Not while holding the lock: emitting writes the queue.
            drop(pending);
            events.into_iter().for_each(emit);
            pending = a.pending.lock().unwrap_or_else(|p| p.into_inner());
            continue;
        }
        pending = match next {
            Some(wait) => {
                a.wake
                    .wait_timeout(pending, wait)
                    .unwrap_or_else(|p| p.into_inner())
                    .0
            }
            None => a.wake.wait(pending).unwrap_or_else(|p| p.into_inner()),
        };
    }
}

/// One instance, as a transfer or an export reports it. `ok` is false for
/// an instance that was refused or could not be written.
pub struct Instance<'a> {
    pub patient: &'a PatientRef,
    pub study_uid: &'a str,
    pub sop_class: &'a str,
    pub ok: bool,
}

/// Record one instance moved to or from `peer` (plan-70 §4). A no-op while
/// ATNA mode is off.
pub fn transferred(direction: Direction, peer: &Peer, one: &Instance<'_>) {
    record(
        Key::Peer {
            direction,
            peer: peer.clone(),
            patient: one.patient.clone(),
        },
        one,
    );
}

/// Record one instance written outside any archive, to the local file or
/// folder `destination` (a `file:` URI): an Export. `anonymized` when the
/// written copy was de-identified; `one` still names the source patient
/// (plan-70 decision 8).
pub fn exported(destination: &str, anonymized: bool, one: &Instance<'_>) {
    record(
        Key::Media {
            destination: destination.to_owned(),
            anonymized,
        },
        one,
    );
}

fn record(key: Key, one: &Instance<'_>) {
    if !super::is_enabled() {
        return;
    }
    let trace = crate::logging::otlp::current_trace_ids();
    let a = aggregator();
    let full = {
        let mut pending = a.pending.lock().unwrap_or_else(|p| p.into_inner());
        pending.add(key, one, Instant::now(), trace)
    };
    match full {
        Some(traced) => emit(traced),
        // The flushing thread may be waiting with no deadline.
        None => a.wake.notify_one(),
    }
}

/// Queue every pending group now: at exit, before Application Stop.
pub fn flush_transfers() {
    // Never start the aggregator just to flush it.
    let events = {
        let Some(a) = AGGREGATOR.get() else {
            return;
        };
        let mut pending = a.pending.lock().unwrap_or_else(|p| p.into_inner());
        pending.take_due(Instant::now(), true).0
    };
    events.into_iter().for_each(emit);
}

fn emit((event, trace): Traced) {
    super::emit_traced(event, trace);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patient(id: &str) -> PatientRef {
        PatientRef {
            id: id.to_owned(),
            name: "DOE^J".to_owned(),
        }
    }

    fn key(id: &str) -> Key {
        Key::Peer {
            direction: Direction::Received,
            peer: Peer::dimse("PACS@pacs.example:104"),
            patient: patient(id),
        }
    }

    /// Add one instance of `patient_id` to `study` under `key`.
    fn add(
        p: &mut Pending,
        key: Key,
        patient_id: &str,
        study: &str,
        class: &str,
        ok: bool,
        at: Instant,
    ) -> Option<AuditEvent> {
        let patient = patient(patient_id);
        let one = Instance {
            patient: &patient,
            study_uid: study,
            sop_class: class,
            ok,
        };
        p.add(key, &one, at, None).map(|(e, _)| e)
    }

    /// `Pending::take_due` without the traces.
    fn take_due(p: &mut Pending, now: Instant, all: bool) -> (Vec<AuditEvent>, Option<Duration>) {
        let (events, next) = p.take_due(now, all);
        (events.into_iter().map(|(e, _)| e).collect(), next)
    }

    fn studies(e: &AuditEvent) -> Vec<StudyRef> {
        match e {
            AuditEvent::InstancesTransferred { studies, .. }
            | AuditEvent::Export { studies, .. } => studies.clone(),
            _ => panic!("not a transfer"),
        }
    }

    #[test]
    fn a_big_series_is_one_message_per_thousand_instances() {
        let mut p = Pending::default();
        let t0 = Instant::now();
        let mut full = Vec::new();
        for i in 0..1200 {
            let at = t0 + Duration::from_millis(i);
            full.extend(add(&mut p, key("P1"), "P1", "1.2.3", "CT", true, at));
        }
        assert_eq!(full.len(), 1, "the 1000th instance sends the group");
        assert_eq!(studies(&full[0])[0].sop_classes, [("CT".to_owned(), 1000)]);
        let (rest, _) = take_due(&mut p, t0 + Duration::from_secs(60), false);
        assert_eq!(rest.len(), 1);
        assert_eq!(studies(&rest[0])[0].sop_classes, [("CT".to_owned(), 200)]);
    }

    #[test]
    fn groups_wait_until_idle_and_split_by_patient() {
        let mut p = Pending::default();
        let t0 = Instant::now();
        add(&mut p, key("P1"), "P1", "1.2.3", "CT", true, t0);
        add(&mut p, key("P1"), "P1", "1.2.4", "RTSTRUCT", true, t0);
        let t3 = t0 + Duration::from_secs(3);
        add(&mut p, key("P2"), "P2", "9.9", "MR", true, t3);
        let (none, next) = take_due(&mut p, t0 + Duration::from_secs(4), false);
        assert!(none.is_empty());
        assert_eq!(next, Some(Duration::from_secs(1)));
        let (due, next) = take_due(&mut p, t0 + Duration::from_secs(5), false);
        assert_eq!(due.len(), 1, "P1 is idle, P2 is not");
        let uids: Vec<_> = studies(&due[0]).into_iter().map(|s| s.uid).collect();
        assert_eq!(uids, ["1.2.3", "1.2.4"], "two studies of one patient");
        assert_eq!(next, Some(Duration::from_secs(3)));
        let (all, next) = take_due(&mut p, t0 + Duration::from_secs(5), true);
        assert_eq!(all.len(), 1);
        assert_eq!(next, None);
    }

    #[test]
    fn an_export_lists_every_patient_written_to_its_destination() {
        let mut p = Pending::default();
        let t0 = Instant::now();
        let media = || Key::Media {
            destination: "file:///D:/out".to_owned(),
            anonymized: true,
        };
        add(&mut p, media(), "P1", "1.2.3", "CT", true, t0);
        add(&mut p, media(), "P2", "9.9", "MR", true, t0);
        let (events, _) = take_due(&mut p, t0, true);
        let [
            AuditEvent::Export {
                destination,
                patients,
                studies,
                anonymized,
                outcome,
            },
        ] = &events[..]
        else {
            panic!("one export: {events:?}")
        };
        assert_eq!(destination, "file:///D:/out");
        assert_eq!(patients, &[patient("P1"), patient("P2")]);
        assert_eq!(studies.len(), 2);
        assert!(*anonymized);
        assert_eq!(*outcome, Outcome::Success);
    }

    #[test]
    fn failures_grade_the_outcome() {
        let outcome = |oks: &[bool]| {
            let mut p = Pending::default();
            let t0 = Instant::now();
            for &ok in oks {
                add(&mut p, key("P1"), "P1", "1.2.3", "CT", ok, t0);
            }
            match take_due(&mut p, t0, true).0.remove(0) {
                AuditEvent::InstancesTransferred {
                    outcome, studies, ..
                } => (outcome, studies[0].sop_classes.clone()),
                _ => unreachable!(),
            }
        };
        assert_eq!(outcome(&[true, true]).0, Outcome::Success);
        let (o, classes) = outcome(&[true, false]);
        assert_eq!(o, Outcome::MinorFailure);
        assert_eq!(
            classes,
            [("CT".to_owned(), 1)],
            "only what moved is counted"
        );
        assert_eq!(outcome(&[false]).0, Outcome::SeriousFailure);
    }
}
