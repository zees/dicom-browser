// ---------------------------------------------------------------------------
// Foreground retrieve activity per archive
// ---------------------------------------------------------------------------
//
// Background work that retrieves in bulk (the RT bundle dose previews) must
// not compete with what the user is waiting for: on a slow link one background
// dose takes the whole bandwidth for minutes. Every retrieve through a browser
// tab's backend is counted here, per archive, unless the calling thread marked
// itself as background — so "a viewer is loading from this server" is one
// counter, whichever tab, worker or connection record the load came through.
//
// Keyed by `sqlite_cache::archive_key`: two saved connections to the same
// server share one link, so they share one counter.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Foreground retrieves in flight against one archive.
#[derive(Debug)]
pub struct ArchiveActivity {
    active: AtomicUsize,
    /// When the last foreground retrieve ended. A viewer load is several
    /// retrieves in a row, so a moment of zero is not yet "idle".
    last_end: Mutex<Option<Instant>>,
}

impl ArchiveActivity {
    fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            last_end: Mutex::new(None),
        }
    }

    /// The shared counter for `archive_key`, created on first use.
    pub fn for_archive(archive_key: &str) -> Arc<Self> {
        static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<ArchiveActivity>>>> = OnceLock::new();
        let registry = REGISTRY.get_or_init(Default::default);
        let mut map = registry.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            map.entry(archive_key.to_owned())
                .or_insert_with(|| Arc::new(Self::new())),
        )
    }

    /// Count a foreground retrieve until the guard drops.
    pub fn begin(self: &Arc<Self>) -> ForegroundGuard {
        self.active.fetch_add(1, Ordering::SeqCst);
        ForegroundGuard {
            activity: Arc::clone(self),
        }
    }

    /// A foreground retrieve is running right now.
    pub fn is_busy(&self) -> bool {
        self.active.load(Ordering::SeqCst) > 0
    }

    /// No foreground retrieve is running, and none has for `quiet`.
    pub fn is_quiet_for(&self, quiet: Duration) -> bool {
        !self.is_busy()
            && self
                .last_end
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none_or(|t| t.elapsed() >= quiet)
    }
}

/// Keeps one foreground retrieve counted; see [`ArchiveActivity::begin`].
#[must_use]
pub struct ForegroundGuard {
    activity: Arc<ArchiveActivity>,
}

impl Drop for ForegroundGuard {
    fn drop(&mut self) {
        *self
            .activity
            .last_end
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.activity.active.fetch_sub(1, Ordering::SeqCst);
    }
}

thread_local! {
    static BACKGROUND: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` with this thread's retrieves marked as background: they are not
/// counted in [`ArchiveActivity`], so they neither pause themselves nor other
/// background work.
pub fn run_in_background<R>(f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            BACKGROUND.with(|b| b.set(self.0));
        }
    }
    let _reset = Reset(BACKGROUND.with(|b| b.replace(true)));
    f()
}

/// Whether the current thread is inside [`run_in_background`].
pub fn is_background_thread() -> bool {
    BACKGROUND.with(Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_foreground_and_remembers_when_it_ended() {
        let a = Arc::new(ArchiveActivity::new());
        assert!(!a.is_busy());
        assert!(a.is_quiet_for(Duration::from_secs(3600)), "never used");
        {
            let _g1 = a.begin();
            let _g2 = a.begin();
            assert!(a.is_busy());
            assert!(!a.is_quiet_for(Duration::ZERO));
        }
        assert!(!a.is_busy());
        assert!(a.is_quiet_for(Duration::ZERO));
        assert!(
            !a.is_quiet_for(Duration::from_secs(3600)),
            "just ended: not quiet for long yet"
        );
    }

    #[test]
    fn same_key_shares_one_counter() {
        let a = ArchiveActivity::for_archive("test:activity-shared");
        let b = ArchiveActivity::for_archive("test:activity-shared");
        let _g = a.begin();
        assert!(b.is_busy());
        assert!(!ArchiveActivity::for_archive("test:activity-other").is_busy());
    }

    #[test]
    fn background_marking_is_scoped_and_restored() {
        assert!(!is_background_thread());
        run_in_background(|| {
            assert!(is_background_thread());
            run_in_background(|| assert!(is_background_thread()));
            assert!(is_background_thread(), "inner scope restores, not clears");
        });
        assert!(!is_background_thread());
    }
}
