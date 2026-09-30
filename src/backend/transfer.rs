// ---------------------------------------------------------------------------
// Byte-level progress for a batched retrieve
// ---------------------------------------------------------------------------
//
// A batch reports completion per instance, which is useless when one instance
// is a 150 MB dose arriving over a slow link: the caller sits blocked inside
// the batch for minutes with nothing to show. A `TransferMeter` is handed to
// the backend alongside the batch; the download threads feed it bytes as they
// read them, and it pushes a throttled snapshot to the caller's callback from
// whichever thread is reading.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Message of the error a transfer stopped by [`TransferMeter::with_abort`]
/// fails with.
pub const TRANSFER_ABORTED: &str = "transfer aborted";

/// Minimum gap between two snapshots pushed to the callback.
const EMIT_INTERVAL: Duration = Duration::from_millis(250);

/// What a [`TransferMeter`] reports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransferSnapshot {
    /// How far the whole batch has got, 0..=1: finished instances plus the
    /// received share of those in flight. An instance whose size the server
    /// did not announce counts as 0 until it finishes.
    pub fraction: f32,
    /// Bytes received so far across the batch.
    pub bytes: u64,
    /// Announced size of the instances still in flight; 0 when none was
    /// announced.
    pub expected: u64,
    /// Average throughput since the meter was created, bytes per second.
    pub bytes_per_sec: f64,
    /// Data is arriving for an instance whose size the server did not
    /// announce (a chunked response), so `fraction` cannot show it moving.
    pub indeterminate: bool,
}

type OnSnapshot = Box<dyn Fn(TransferSnapshot) + Send + Sync>;
type AbortIf = Box<dyn Fn() -> bool + Send + Sync>;

/// Shared byte counter for one batch of `total` instances. See the module
/// comment.
pub struct TransferMeter {
    total: usize,
    started: Instant,
    on_snapshot: OnSnapshot,
    abort_if: Option<AbortIf>,
    state: Mutex<MeterState>,
}

#[derive(Default)]
struct MeterState {
    next_id: u64,
    /// Instance id → (announced bytes, received bytes).
    in_flight: HashMap<u64, (u64, u64)>,
    /// Instances whose retrieval has ended, successfully or not.
    finished: usize,
    bytes: u64,
    last_emit: Option<Instant>,
}

impl TransferMeter {
    pub fn new(
        total: usize,
        on_snapshot: impl Fn(TransferSnapshot) + Send + Sync + 'static,
    ) -> Self {
        Self {
            total,
            started: Instant::now(),
            on_snapshot: Box::new(on_snapshot),
            abort_if: None,
            state: Mutex::new(MeterState::default()),
        }
    }

    /// Abort transfers metered here as soon as `abort_if` holds: backends
    /// that feed the meter check it between chunks and fail the instance with
    /// a [`TRANSFER_ABORTED`] error. Backends that cannot stop mid-object
    /// (or do not meter) finish it.
    pub fn with_abort(mut self, abort_if: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.abort_if = Some(Box::new(abort_if));
        self
    }

    /// Start metering one instance. It counts as finished when the returned
    /// guard drops.
    pub fn start(&self) -> InstanceTransfer<'_> {
        let mut st = self.lock();
        let id = st.next_id;
        st.next_id += 1;
        st.in_flight.insert(id, (0, 0));
        InstanceTransfer { meter: self, id }
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> TransferSnapshot {
        self.snapshot_of(&self.lock())
    }

    fn snapshot_of(&self, st: &MeterState) -> TransferSnapshot {
        let partial: f64 = st
            .in_flight
            .values()
            .filter(|(expected, _)| *expected > 0)
            .map(|&(expected, received)| (received as f64 / expected as f64).min(1.0))
            .sum();
        let secs = self.started.elapsed().as_secs_f64();
        TransferSnapshot {
            fraction: ((st.finished as f64 + partial) / self.total.max(1) as f64).min(1.0) as f32,
            bytes: st.bytes,
            expected: st.in_flight.values().map(|&(expected, _)| expected).sum(),
            bytes_per_sec: if secs > 0.0 {
                st.bytes as f64 / secs
            } else {
                0.0
            },
            indeterminate: st
                .in_flight
                .values()
                .any(|&(expected, received)| expected == 0 && received > 0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MeterState> {
        // A panic while holding the lock leaves plain counters behind, which
        // are still fine to read.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Apply `f` to instance `id`'s entry, then push a snapshot if the last
    /// one is old enough. The callback runs outside the lock.
    fn update(&self, id: u64, f: impl FnOnce(&mut MeterState, u64)) {
        let snapshot = {
            let mut st = self.lock();
            f(&mut st, id);
            let due = st.last_emit.is_none_or(|t| t.elapsed() >= EMIT_INTERVAL);
            if !due {
                return;
            }
            st.last_emit = Some(Instant::now());
            self.snapshot_of(&st)
        };
        (self.on_snapshot)(snapshot);
    }
}

/// One instance's share of a [`TransferMeter`]. Several HTTP bodies may feed
/// one instance (DICOM JSON metadata plus bulk data); their sizes add up.
pub struct InstanceTransfer<'a> {
    meter: &'a TransferMeter,
    id: u64,
}

impl InstanceTransfer<'_> {
    /// The meter's owner wants this transfer stopped; see
    /// [`TransferMeter::with_abort`].
    pub fn should_abort(&self) -> bool {
        self.meter.abort_if.as_ref().is_some_and(|f| f())
    }

    /// A body of `n` bytes is about to arrive for this instance.
    pub fn expect(&self, n: u64) {
        self.meter.update(self.id, |st, id| {
            if let Some(entry) = st.in_flight.get_mut(&id) {
                entry.0 += n;
            }
        });
    }

    /// `n` more bytes arrived for this instance.
    pub fn received(&self, n: u64) {
        self.meter.update(self.id, |st, id| {
            st.bytes += n;
            if let Some(entry) = st.in_flight.get_mut(&id) {
                entry.1 += n;
            }
        });
    }
}

impl Drop for InstanceTransfer<'_> {
    fn drop(&mut self) {
        let mut st = self.meter.lock();
        st.in_flight.remove(&self.id);
        st.finished += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn fraction_counts_finished_and_partial_instances() {
        let meter = TransferMeter::new(4, |_| {});
        let a = meter.start();
        let b = meter.start();
        a.expect(1000);
        a.received(500);
        // `b` has no announced size: it contributes bytes but no fraction.
        b.received(300);
        let s = meter.snapshot();
        assert!((s.fraction - 0.5 / 4.0).abs() < 1e-6, "{s:?}");
        assert_eq!(s.bytes, 800);
        assert!(s.indeterminate, "b's size is unknown but data is flowing");

        drop(a);
        drop(b);
        let s = meter.snapshot();
        assert!((s.fraction - 2.0 / 4.0).abs() < 1e-6, "{s:?}");
        assert_eq!(s.bytes, 800);
        assert!(!s.indeterminate);
    }

    /// Metadata plus bulk data for one instance: sizes add up, and the
    /// instance never counts as more than one.
    #[test]
    fn several_bodies_of_one_instance_add_up() {
        let meter = TransferMeter::new(1, |_| {});
        let t = meter.start();
        t.expect(100);
        t.received(100);
        t.expect(900);
        t.received(400);
        assert!((meter.snapshot().fraction - 0.5).abs() < 1e-6);
        t.received(10_000); // more than announced
        assert!((meter.snapshot().fraction - 1.0).abs() < 1e-6);
    }

    #[test]
    fn abort_predicate_reaches_every_instance() {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let meter = TransferMeter::new(1, |_| {})
            .with_abort(move || flag.load(std::sync::atomic::Ordering::Relaxed));
        let t = meter.start();
        assert!(!t.should_abort());
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(t.should_abort());
        assert!(!TransferMeter::new(1, |_| {}).start().should_abort());
    }

    #[test]
    fn snapshots_are_throttled() {
        let calls = Arc::new(Mutex::new(0usize));
        let seen = calls.clone();
        let meter = TransferMeter::new(1, move |_| *seen.lock().unwrap() += 1);
        let t = meter.start();
        t.expect(1_000_000);
        for _ in 0..1000 {
            t.received(1000);
        }
        // The first update emits at once; the rest fall inside the interval.
        assert_eq!(*calls.lock().unwrap(), 1);
    }
}
