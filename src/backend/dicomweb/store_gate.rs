//! Admission control for STOW-RS uploads.
//!
//! The store pool runs `store_parallelism` workers, which is the right shape
//! for the hundreds of small instances in a transfer: those are dominated by
//! receiver processing time, and eight in flight complete in well under a
//! second each. It is the wrong shape for the handful of 30–110 MB objects.
//!
//! A sustained large upload holds its congestion window open and keeps the
//! bottleneck queue — a switch port, a NIC ring, or the receiver's socket
//! buffer — continuously near capacity. Anything arriving into that full queue
//! is liable to lose its whole burst at once, and a burst loss leaves no
//! following packets to trigger TCP fast retransmit, so the connection drops
//! onto the retransmission timer instead: 1, 2, 4, 8, 16, 32 s. Short requests
//! suffer worst, having no tail to recover with — a 20 KB POST was measured
//! taking 63.5 s next to two ~100 MB uploads.
//!
//! So large uploads run **alone**: no other store shares the wire with them,
//! and they do not overlap each other. Small uploads keep their concurrency.

use std::sync::{Condvar, Mutex, MutexGuard};

/// Payload size at or above which an upload takes the wire exclusively.
///
/// Measured against a real transfer: objects from 12 MB up were the ones
/// holding the bottleneck queue full, while 7.5 MB objects went through
/// alongside everything else without trouble. The threshold sits between.
pub(crate) const LARGE_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

/// Whether a payload takes the wire exclusively.
pub(crate) fn is_large(payload_len: usize) -> bool {
    payload_len >= LARGE_PAYLOAD_BYTES
}

#[derive(Default)]
struct GateState {
    small_in_flight: usize,
    large_active: bool,
    /// Large uploads blocked in `admit`. New small uploads defer to these, so
    /// a steady stream of small instances cannot starve a large one.
    large_waiting: usize,
}

/// Shared/exclusive admission gate over one target's STOW-RS uploads.
pub(crate) struct StoreGate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl StoreGate {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            changed: Condvar::new(),
        }
    }

    /// Block until an upload of `payload_len` may proceed. The returned pass
    /// releases the slot when dropped.
    ///
    /// A poisoned lock is recovered rather than propagated: the gate holds only
    /// counters, and a panicking uploader must not wedge every other worker.
    pub(crate) fn admit(&self, payload_len: usize) -> GatePass<'_> {
        let large = is_large(payload_len);
        let mut state = self.lock();
        if large {
            state.large_waiting += 1;
            while state.large_active || state.small_in_flight > 0 {
                state = self.wait(state);
            }
            state.large_waiting -= 1;
            state.large_active = true;
        } else {
            while state.large_active || state.large_waiting > 0 {
                state = self.wait(state);
            }
            state.small_in_flight += 1;
        }
        GatePass { gate: self, large }
    }

    fn lock(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, GateState>) -> MutexGuard<'a, GateState> {
        self.changed.wait(guard).unwrap_or_else(|e| e.into_inner())
    }
}

/// Proof that an upload has been admitted; releases the slot on drop.
pub(crate) struct GatePass<'a> {
    gate: &'a StoreGate,
    large: bool,
}

impl Drop for GatePass<'_> {
    fn drop(&mut self) {
        {
            let mut state = self.gate.lock();
            if self.large {
                state.large_active = false;
            } else {
                state.small_in_flight -= 1;
            }
        }
        self.gate.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::Duration;

    const SMALL: usize = 1024;
    const LARGE: usize = LARGE_PAYLOAD_BYTES;

    /// Spawn a thread that admits `len` and reports when it got through.
    fn admit_async(gate: &Arc<StoreGate>, len: usize) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        let gate = Arc::clone(gate);
        std::thread::spawn(move || {
            let pass = gate.admit(len);
            let _ = tx.send(());
            // Hold the slot until the receiver is dropped by the test.
            std::thread::sleep(Duration::from_millis(50));
            drop(pass);
        });
        rx
    }

    #[test]
    fn small_uploads_run_concurrently() {
        let gate = Arc::new(StoreGate::new());
        let _held = gate.admit(SMALL);
        let second = admit_async(&gate, SMALL);
        assert!(
            second.recv_timeout(Duration::from_secs(2)).is_ok(),
            "a small upload must not block another small upload"
        );
    }

    #[test]
    fn large_upload_excludes_everything_else() {
        let gate = Arc::new(StoreGate::new());
        let held = gate.admit(LARGE);

        let small = admit_async(&gate, SMALL);
        let other_large = admit_async(&gate, LARGE);
        assert!(
            small.recv_timeout(Duration::from_millis(150)).is_err(),
            "a small upload must not share the wire with a large one"
        );
        assert!(
            other_large.recv_timeout(Duration::from_millis(50)).is_err(),
            "two large uploads must not overlap"
        );

        drop(held);
        assert!(
            small.recv_timeout(Duration::from_secs(2)).is_ok(),
            "small uploads must resume once the large one finishes"
        );
    }

    #[test]
    fn large_upload_waits_for_in_flight_small_ones() {
        let gate = Arc::new(StoreGate::new());
        let held = gate.admit(SMALL);
        let large = admit_async(&gate, LARGE);
        assert!(
            large.recv_timeout(Duration::from_millis(150)).is_err(),
            "a large upload must wait for in-flight small ones to drain"
        );
        drop(held);
        assert!(
            large.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the large upload must proceed once the wire is clear"
        );
    }

    #[test]
    fn waiting_large_upload_blocks_new_small_ones() {
        let gate = Arc::new(StoreGate::new());
        // One small upload in flight keeps the queued large one waiting.
        let held = gate.admit(SMALL);
        let large = admit_async(&gate, LARGE);
        std::thread::sleep(Duration::from_millis(100));

        let latecomer = admit_async(&gate, SMALL);
        assert!(
            latecomer.recv_timeout(Duration::from_millis(150)).is_err(),
            "a queued large upload must not be starved by fresh small ones"
        );
        drop(held);
        assert!(large.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn threshold_classifies_measured_payloads() {
        // Sizes taken from the transfer that motivated the gate.
        assert!(is_large(97_052_802), "92 MB dose takes the wire alone");
        assert!(is_large(12_495_588), "12 MB object takes the wire alone");
        assert!(!is_large(7_470_888), "7.5 MB object stays concurrent");
        assert!(!is_large(526_708), "half-MB slice stays concurrent");
    }
}
