// ---------------------------------------------------------------------------
// Batched retrieve (plan-32) — batch-level retrieval types
// ---------------------------------------------------------------------------

use dicom_object::DefaultDicomObject;

use crate::backend::BackendError;

/// The address of one DICOM instance: the four UIDs every retrieval needs
/// (plan-77 phase 1). Mirrors the argument list of
/// [`DicomBackend::get_instance_object`]; a batch
/// ([`DicomBackend::get_instance_objects`]) is a slice of these.
///
/// Pass this instead of four loose strings: an optional instance is one
/// `Option<InstanceRef>`, never four `Option<String>`s that must agree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstanceRef {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
}

impl InstanceRef {
    pub fn new(
        study_uid: impl Into<String>,
        series_uid: impl Into<String>,
        sop_uid: impl Into<String>,
        sop_class_uid: impl Into<String>,
    ) -> Self {
        Self {
            study_uid: study_uid.into(),
            series_uid: series_uid.into(),
            sop_uid: sop_uid.into(),
            sop_class_uid: sop_class_uid.into(),
        }
    }
}

/// Per-instance result reported by [`DicomBackend::get_instance_objects`].
/// Delivered in **completion order**, not submission order — `item` identifies
/// which request this answers.
pub struct RetrieveOutcome<'a> {
    /// The request this result answers.
    pub item: &'a InstanceRef,
    /// Position of `item` in the batch slice, for callers that keep parallel
    /// side-arrays rather than matching on SOP Instance UID.
    pub index: usize,
    /// The retrieved object, or why this one instance failed. One failure does
    /// not abort the batch.
    pub object: Result<DefaultDicomObject, BackendError>,
}

/// Run `fetch` over `items` across a bounded pool of `workers` threads,
/// delivering each result to `on_instance` **in completion order**.
///
/// This is the one batch engine shared by every backend that can retrieve in
/// parallel (plan-32 §3.3) — DIMSE over associations, DICOMweb over HTTP,
/// filesystem over file reads — so concurrency policy lives in exactly one
/// place. Workers drain a shared index queue, so a 500-instance batch spawns
/// `workers` threads rather than 500.
///
/// `fetch` is called on worker threads and must be `Sync`; whatever limit the
/// backend enforces internally (the DIMSE association semaphore) still applies
/// and remains the single authority on real concurrency.
pub fn run_batch<F>(
    items: &[InstanceRef],
    workers: usize,
    fetch: F,
    on_instance: &mut dyn FnMut(RetrieveOutcome),
) where
    F: Fn(&InstanceRef) -> Result<DefaultDicomObject, BackendError> + Sync,
{
    run_batch_with(items, workers, fetch, &mut |index, item, object| {
        on_instance(RetrieveOutcome {
            item,
            index,
            object,
        })
    });
}

/// Write a retrieved object to a throwaway Part-10 file, `<temp>/<uuid>.dcm`.
/// This is how remote backends answer `get_instance` / `get_instance_files`;
/// [`is_scratch_retrieval`] recognises the result so the caller can delete it.
pub fn write_scratch_file(obj: &DefaultDicomObject) -> Result<std::path::PathBuf, BackendError> {
    let path = std::env::temp_dir().join(format!("{}.dcm", uuid::Uuid::new_v4()));
    obj.write_to_file(&path)
        .map_err(|e| BackendError(format!("Write temp DICOM file: {e}")))?;
    Ok(path)
}

/// Whether `path` is a throwaway copy made by [`write_scratch_file`] — owned by
/// the caller, safe to move or delete — rather than a backend's own file (the
/// filesystem backend hands back the real file, which must be left alone).
pub fn is_scratch_retrieval(path: &std::path::Path) -> bool {
    path.parent() == Some(std::env::temp_dir().as_path())
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("dcm"))
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
}

/// Sink for [`run_batch_with`] results: `(index in the batch, the request, its
/// outcome)`.
pub type OnBatchResult<'f, T> = dyn FnMut(usize, &InstanceRef, Result<T, BackendError>) + 'f;

/// [`run_batch`] generalised over what each retrieval yields, for callers that
/// want something other than a parsed object — notably a Part-10 **file path**
/// via `get_instance`, where the filesystem backend hands back the real file
/// instead of copying it to a temp location.
pub fn run_batch_with<T, F>(
    items: &[InstanceRef],
    workers: usize,
    fetch: F,
    on_result: &mut OnBatchResult<'_, T>,
) where
    T: Send,
    F: Fn(&InstanceRef) -> Result<T, BackendError> + Sync,
{
    use std::sync::atomic::{AtomicUsize, Ordering};

    if items.is_empty() {
        return;
    }
    let workers = workers.clamp(1, items.len());

    // Serial batches skip the threading entirely — no pool, no channel, and
    // results stay in submission order, which is what a `SeriesGet`-configured
    // connection (parallelism 1) asked for.
    if workers == 1 {
        for (index, item) in items.iter().enumerate() {
            let result = fetch(item);
            on_result(index, item, result);
        }
        return;
    }

    let next = AtomicUsize::new(0);
    let (result_tx, result_rx) = std::sync::mpsc::channel::<(usize, Result<T, BackendError>)>();
    let fetch = &fetch;
    // The pool's events belong to the caller's span (plan-86 §3.4).
    let trace = &crate::logging::TraceContext::current();

    // Scoped threads borrow `items` and `fetch` directly — no raw pointers, no
    // `unsafe`; the scope guarantees every worker joins before this returns.
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let result_tx = result_tx.clone();
            let next = &next;
            scope.spawn(move || {
                trace.in_scope(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            return;
                        };
                        // A closed receiver means the consumer gave up; stop.
                        if result_tx.send((index, fetch(item))).is_err() {
                            return;
                        }
                    }
                })
            });
        }
        // Close the last sender so the loop below ends once all workers finish.
        drop(result_tx);

        for (index, result) in result_rx {
            on_result(index, &items[index], result);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn refs(n: usize) -> Vec<InstanceRef> {
        (0..n)
            .map(|i| InstanceRef::new("study", "series", format!("sop{i}"), "class"))
            .collect()
    }

    /// Every item is delivered exactly once, with `index` pointing back at the
    /// request — the contract callers rely on to key their side-arrays.
    #[test]
    fn delivers_every_item_once_with_its_index() {
        for workers in [1, 2, 8, 64] {
            let items = refs(20);
            let mut seen: Vec<Option<usize>> = vec![None; items.len()];
            run_batch_with(
                &items,
                workers,
                |item| Ok(item.sop_uid.clone()),
                &mut |index, item, result| {
                    assert_eq!(item.sop_uid, format!("sop{index}"));
                    assert_eq!(result.unwrap(), format!("sop{index}"));
                    assert!(seen[index].is_none(), "index {index} delivered twice");
                    seen[index] = Some(index);
                },
            );
            assert!(
                seen.iter().all(Option::is_some),
                "workers={workers}: not every item was delivered"
            );
        }
    }

    /// One instance failing must not abort the batch — the whole point of
    /// per-item results rather than a single `Result` for the lot.
    #[test]
    fn one_failure_does_not_abort_the_batch() {
        let items = refs(10);
        let mut ok = 0usize;
        let mut failed = 0usize;
        run_batch_with(
            &items,
            4,
            |item| {
                if item.sop_uid == "sop3" {
                    Err(BackendError("boom".to_owned()))
                } else {
                    Ok(())
                }
            },
            &mut |_, _, result| match result {
                Ok(()) => ok += 1,
                Err(_) => failed += 1,
            },
        );
        assert_eq!((ok, failed), (9, 1));
    }

    /// The pool must never exceed the requested width — that width is the
    /// backend's association budget, and overshooting it is what gets an
    /// archive to start rejecting associations.
    #[test]
    fn never_exceeds_the_worker_count() {
        let items = refs(50);
        let live = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        run_batch_with(
            &items,
            4,
            |_| {
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(1));
                live.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            },
            &mut |_, _, _: Result<(), BackendError>| {},
        );
        assert!(
            peak.load(Ordering::SeqCst) <= 4,
            "peak concurrency {} exceeded 4",
            peak.load(Ordering::SeqCst)
        );
    }

    /// Serial mode (parallelism 1, i.e. a `SeriesGet` connection) keeps
    /// submission order, so nothing observable changes for those users.
    #[test]
    fn serial_mode_preserves_submission_order() {
        let items = refs(8);
        let mut order = Vec::new();
        run_batch_with(
            &items,
            1,
            |_| Ok(()),
            &mut |index, _, _: Result<(), BackendError>| order.push(index),
        );
        assert_eq!(order, (0..8).collect::<Vec<_>>());
    }

    /// A file-backed backend returns a real archive path, which must never be
    /// deleted — hence checking both the parent directory and the UUID stem.
    #[test]
    fn only_uuid_named_temp_files_count_as_scratch() {
        let temp = std::env::temp_dir();
        assert!(is_scratch_retrieval(
            &temp.join(format!("{}.dcm", uuid::Uuid::new_v4()))
        ));
        // A filesystem archive that happens to live under /tmp must survive.
        assert!(!is_scratch_retrieval(&temp.join("CT001.dcm")));
        assert!(!is_scratch_retrieval(
            &temp
                .join("archive")
                .join(format!("{}.dcm", uuid::Uuid::new_v4()))
        ));
    }

    #[test]
    fn empty_batch_is_a_no_op() {
        let mut called = false;
        run_batch_with(
            &[],
            8,
            |_| Ok(()),
            &mut |_, _, _: Result<(), BackendError>| called = true,
        );
        assert!(!called);
    }
}
