# Plan 32 — Harmonized instance retrieval (make `retrieve_mode` effective everywhere)

Status: **implemented** (✅, 2026-08-31). Backend + app-worker change. No public
trait break; adds `get_instance_objects` / `retrieve_parallelism` /
`get_series_objects_with_total` to `DicomBackend` (all with defaults) and
migrates every serial retrieval loop in `app/` onto them.

Deviations from the plan as written:

1. The batch type is named **`RetrieveRef`**, not `InstanceRef` — `backend::trans_move`
   already has an unrelated `InstanceRef` (plan-10's `Path`/`Remote` enum), and two
   types of that name inside `backend/` read as one concept.
2. The pool is **one shared engine**, `retrieve::run_batch` / `run_batch_with`, rather
   than a per-backend implementation. All three backends call it, so §2's "one
   concurrency policy" is enforced structurally instead of by convention.
   `run_batch_with` is generic over what a retrieval yields so `workspace_export` can
   batch `get_instance` (paths) without losing the filesystem backend's
   no-temp-copy override.
3. `parallelism == 1` short-circuits the threading entirely and keeps **submission
   order**, so a `SeriesGet`-configured connection sees no behavioural change at all.
4. **`create_zip_worker` uses a worker pool, not a batch call** (§4 said batch): its
   items are streamed in by the query running concurrently, so there is no complete
   list to hand to `get_instance_objects`. The pool is sized by `retrieve_parallelism()`,
   giving the same result.
5. **RTDOSE is retrieved in a batch but processed in the original order** — the bundle
   assembly appends doses to bundles, so completion order must not leak into the
   result. Same for `extract_data_worker` (user-visible row order) and `kos_worker`
   (reference order).
6. `get_series_objects` now **tolerates partial failure**: previously the first bad
   instance aborted the whole series with `Err`. It now logs each failure and returns
   `Err` only when *nothing* arrived, so a volume missing one slice still opens while
   a genuinely broken series still reports an error.
7. The nested-KOS traversal (`resolve_kos_refs`) stays serial: each fetched KOS can
   push new references, so it is a graph walk with no set known up front.
8. #11 (series_overview) was deferred as proposed in §7.4.

Today the `retrieve_mode` setting (`series_get` / `parallel_instance_get`) reaches
**exactly one** of the twelve retrieval call sites in the app. Everything else —
RTSTRUCT reference images, KOS references, the RT bundle scan, ZIP/workspace
export, attribute extraction — loops `get_instance_object` one instance at a time
and pays a fresh association (and on DIMSE, a fresh TCP slow start) per instance.

This is the receive-side mirror of `plan-10-batched-parallel-cstore.md`, which
solved the same problem for the send side with `store_shard` /
`store_parallelism` / `store_chunk_size`. Same shape, same naming, same
"one concurrency limit, not two" rule (plan-10 §8).

See also `plan-08-layering-assessment.md` (`backend/` owns IO/networking).

---

## 1. Problem

### 1.1 Three backends, three concurrency policies

| Backend | `get_series_objects` concurrency | Bounded by |
|---|---|---|
| DIMSE | `series_get`: 1 association · `parallel_instance_get`: N | `max_associations` semaphore |
| DICOMweb | **always** one thread per instance | **nothing** — a 500-slice series spawns 500 threads ([dicomweb/mod.rs:516](../backend/dicomweb/mod.rs#L516)) |
| Filesystem | fixed reader pool | `fs_series_read_workers()` = `clamp(2,8)` ([filesystem/scan.rs:305](../backend/filesystem/scan.rs#L305)) |
| FHIR | delegates to the inner backend | — |

Three answers to one question, none of them the user's setting.

### 1.2 The setting only reaches one caller

`retrieve_mode` is read in exactly one place — [dimse/mod.rs:391](../backend/dimse/mod.rs#L391),
inside `get_series_objects`. Callers:

| # | Call site | Method | Concurrency today | `retrieve_mode`? |
|---|---|---|---|---|
| 1 | [series_worker.rs:240](../app/series_worker.rs#L240) — series / MPR viewer | `get_series_objects` | backend-chosen | **yes** |
| 2 | [seg_worker.rs:81](../app/seg_worker.rs#L81), [:639](../app/seg_worker.rs#L639) — SEG + source series | `get_series_objects` | backend-chosen | **yes** |
| 3 | [reg_worker.rs:195](../app/reg_worker.rs#L195) — REG fixed/moving | `get_series_objects` | backend-chosen | **yes** |
| 4 | [rtstruct_worker.rs:405](../app/rtstruct_worker.rs#L405) — referenced images | `get_instance_object` in a `for` | **serial** | no |
| 5 | [rt_bundle_worker.rs:351](../app/rt_bundle_worker.rs#L351)/[:458](../app/rt_bundle_worker.rs#L458)/[:590](../app/rt_bundle_worker.rs#L590) — RT scan | `get_instance_object_until` in `for` | **serial** | no |
| 6 | [kos_worker.rs:632](../app/kos_worker.rs#L632) `fetch_object`, called from 4 loops | `get_instance_object` | **serial** | no |
| 7 | [extract_data_worker.rs:77](../app/extract_data_worker.rs#L77) | `get_instance_object`, nested loops | **serial** | no |
| 8 | [create_zip_worker.rs:215](../app/create_zip_worker.rs#L215) | `get_instance` on one worker thread | **serial** | no |
| 9 | [workspace_export.rs:367](../app/workspace_export.rs#L367) | `get_instance` in a `for` | **serial** | no |
| 10 | [trans_move_worker.rs:140](../app/trans_move_worker.rs#L140) — send | `get_instance_object` JIT | parallel via `store_parallelism` | no (store side) |
| 11 | [series_overview/worker.rs:440](../app/series_overview/worker.rs#L440) — thumbnails | `get_instance_object` in own pool | own pool | no |
| 12 | navigation / tree_actions / diff / dose / rtplan / workspace_restore | `get_instance_object` x1 | n/a | n/a |

Six serial loops (#4–#9), two ad-hoc pools (#10, #11), one honest path (#1–#3).

### 1.3 Measured cost (IHE-RO proxy over OpenVPN, 2026-08-31 logs)

58 single-instance C-GETs, path #4, 86.6 MB:

| phase | median |
|---|---|
| association establish | 273 ms (~2 x RTT) |
| C-GET-RQ to dataset complete | 843 ms |
| dataset to final C-GET-RSP | 137 ms (~1 x RTT) |
| **cycle total** | **1253 ms** |

- RTT ~136 ms. **21%** of in-cycle time is pure round trips.
- Throughput scales with object size — 1.66 Mbit/s (<200 KB), 4.73 (200–800 KB),
  **10.16 (>4 MB)**. Every C-GET opens a fresh TCP connection that slow-starts
  from zero; BDP at 136 ms is ~170 KB, so a 527 KB CT slice finishes before the
  window opens.
- The proxy accepts concurrency: 3 simultaneous establishes took 274/274/275 ms,
  no degradation. The capacity is there; nothing asks for it.

A 40-slice RTSTRUCT reference set costs ~50 s today. At 8-way concurrency against
the measured ~10 Mbit/s ceiling: ~17 s.

### 1.4 Why the UI is inconsistent (the spinner vs. the progress bar)

[tab_content_view.rs:44](../app/tabs/tab_content_view.rs#L44) gates the bar on
`retrieve_total > 0`:

- **#4 (RTSTRUCT)** knows its reference count up front, so it sends a real `total`
  ([rtstruct_worker.rs:386](../app/rtstruct_worker.rs#L386)) and gets the
  **progress bar**.
- **#1 (series viewer)** streams through `get_series_objects`, which never reports
  a count, so it sends `total: 0` ([series_worker.rs:274](../app/series_worker.rs#L274),
  *"total unknown until retrieval is complete"*) and falls through to the
  **"Building volume…" spinner**.

The two UI treatments are a direct symptom of the two retrieval architectures.
Harmonizing the retrieval API fixes the progress reporting as a side effect,
because a batch call always knows its count before it starts.

---

## 2. Goals

1. **One concurrency policy**, expressed once per backend, honoured by every
   caller that fetches more than one instance.
2. `retrieve_mode` / `max_associations` become **globally effective** for DIMSE.
3. Bound DICOMweb's currently unbounded thread-per-instance fan-out.
4. Every multi-instance caller can report `retrieved / total`, so the progress
   bar replaces the indeterminate spinner wherever a count exists.
5. No behaviour change for local/filesystem connections beyond what they do now.

**Non-goals.** Association *reuse* across instances (a C-GET association carries
one request by design; the series-level C-GET already covers the reuse case).
Changing `series_get` semantics — it selects a genuine protocol operation and
stays. Retry/backpressure policy, which already exists in
[assoc.rs](../backend/dimse/assoc.rs) (`EstablishClass`) and is reused as-is.

---

## 3. Design

### 3.1 The unit of work — an instance batch

```rust
/// One instance to retrieve. Mirrors the argument list of `get_instance_object`.
#[derive(Debug, Clone)]
pub struct InstanceRef {
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
}
```

### 3.2 New trait surface (`backend/mod.rs`)

```rust
/// Retrieve a set of instances, delivering each as it completes.
///
/// Results arrive in **completion order, not submission order** — callers that
/// need ordering sort afterwards (every current caller already does, by
/// InstanceNumber or IPP-normal).
///
/// `stop_tag` follows `get_instance_object_until` semantics; `None` reads the
/// full object. One instance failing does not abort the batch: the error is
/// delivered for that item and the rest continue.
///
/// The default implementation is serial and preserves today's behaviour for
/// backends that do not override it.
fn get_instance_objects(
    &self,
    items: &[InstanceRef],
    stop_tag: Option<dicom_core::Tag>,
    on_instance: &mut dyn FnMut(&InstanceRef, Result<DefaultDicomObject, BackendError>),
) -> Result<(), BackendError> {
    for item in items {
        let r = match stop_tag {
            Some(t) => self.get_instance_object_until(
                &item.study_uid, &item.series_uid, &item.sop_uid, &item.sop_class_uid, t),
            None => self.get_instance_object(
                &item.study_uid, &item.series_uid, &item.sop_uid, &item.sop_class_uid),
        };
        on_instance(item, r);
    }
    Ok(())
}

/// How many retrievals may usefully run in parallel against this backend.
/// The DIMSE backend returns its association budget so the retrieval pool and
/// the association semaphore share **one** limit (plan-10 §8).
fn retrieve_parallelism(&self) -> usize { 1 }
```

`on_instance` receives the `&InstanceRef` alongside the result so callers can
re-associate an out-of-order object with the reference that asked for it
(#4 and #6 both need this — they carry per-reference metadata).

### 3.3 `retrieve_parallelism()` per backend

| Backend | Returns | Rationale |
|---|---|---|
| **DIMSE** | `SeriesGet` to `1`; `ParallelInstanceGet` to `max_associations` | **This is the change the user asked for.** The flag now governs every batch, not just series retrieval. |
| **DICOMweb** | bounded, default 8 | Fixes today's unbounded spawn. |
| **Filesystem** | `fs_series_read_workers()` | Unchanged behaviour. |
| **FHIR** | inner backend's value | Delegation, as with every other method. |
| default | `1` | Serial, matching today's trait default. |

Reframing note: `RetrieveMode` keeps its two variants, but its *meaning* widens
from "how to fetch a series" to "how many associations retrieval may use".
`SeriesGet` to 1 is the honest reading of a user who opted into single-association
behaviour. Worth a one-line tooltip update in Expert settings.

### 3.4 DIMSE implementation

`do_cget_parallel_instances` ([cget.rs:468](../backend/dimse/cget.rs#L468)) is
already 90% of this — it C-FINDs the UIDs, then spawns a thread per instance and
lets the semaphore throttle. Refactor it into the generic batch runner:

```
do_cget_batch(items, stop_tag, on_instance)
  |- bounded pool of retrieve_parallelism() workers over a shared queue
       |- do_cget(...)   <- unchanged; still acquires the association permit
```

Then `do_cget_parallel_instances` becomes `query_instances` + `do_cget_batch`,
and `get_instance_objects` is `do_cget_batch` directly.

Two defects to fix while in there:

- **Replace the raw-pointer thread hack.** [cget.rs:494](../backend/dimse/cget.rs#L494)
  passes `self as *const DimseBackend as usize` into `thread::spawn` and
  reconstitutes it with `unsafe`. A `std::thread::scope` pool (the pattern already
  used in [series_overview/worker.rs:331](../app/series_overview/worker.rs#L331))
  makes the lifetime provable and drops the `unsafe`.
- **Bound the spawn.** Today it spawns one thread *per instance* — 500 slices =
  500 threads that then queue on the semaphore. A pool of
  `retrieve_parallelism()` workers draining a queue spawns 10.

### 3.5 What `get_series_objects` becomes

It stays, because DIMSE `series_get` is a distinct protocol operation. Its
default implementation ([backend/mod.rs:240](../backend/mod.rs#L240)) changes from
a serial `for` to `query_instances` + `get_instance_objects` — which alone makes
DICOMweb and filesystem series retrieval share the batch path, and lets both drop
their bespoke pools.

DIMSE keeps its two-way switch:

```rust
match self.config.retrieve_mode {
    SeriesGet           => self.do_cget_series(...),        // unchanged
    ParallelInstanceGet => self.get_instance_objects(...),  // shared runner
}
```

### 3.6 Reporting the count

Add an optional count callback so streaming paths can light up the progress bar:

```rust
fn get_series_objects_with_total(
    &self, study_uid: &str, series_uid: &str,
    on_total: &mut dyn FnMut(usize),
    on_instance: &mut dyn FnMut(DefaultDicomObject),
) -> Result<(), BackendError>;
```

- Batch paths call `on_total(items.len())` before the first fetch — free.
- DIMSE `series_get` seeds it from `NumberOfSeriesRelatedInstances`, which
  `query_series` already retrieves and stores on `Series` as
  `number_of_series_related_instances`. When absent, report nothing and keep
  today's spinner.

`series_worker` then emits the existing `TaskResult::SeriesViewerTotal`
([types.rs:115](../app/types.rs#L115)) instead of `total: 0`, and
[tab_content_view.rs:44](../app/tabs/tab_content_view.rs#L44) needs no change at
all — `retrieve_total > 0` starts being true.

---

## 4. Call-site migration

| # | Call site | Change |
|---|---|---|
| 4 | rtstruct_worker | Collect `image_refs` into one `get_instance_objects`. Move `decode_instance` off the fetch loop (today it decodes inline, stalling the next fetch). Progress bar already correct. |
| 5 | rt_bundle_worker | Three loops become three batch calls with the existing `TAG_STOP_*` as `stop_tag`. |
| 6 | kos_worker | `fetch_object` becomes a batch; the four `filter_map`/`for` sites collect refs first. |
| 7 | extract_data_worker | Flatten the nested loop into one batch per series (or one per study). |
| 8 | create_zip_worker | Replace the single retrieval thread with a batch call; the ZIP writer stays serial downstream. |
| 9 | workspace_export | Manifest is already a `Vec` — direct batch call. Gains a real progress count. |
| 11 | series_overview | Delete `run_thumb_pool`'s hand-rolled pool; keep `series_preview_parallel` as the cap passed to the backend. Low priority — it already works. |
| 10 | trans_move_worker | **Leave alone.** Retrieval there is JIT inside an open store association (plan-10 §2 decision 3); batching it would decouple fetch from store and change send semantics. |
| 1–3, 12 | series/seg/reg workers, single-instance opens | No change. |

**Ordering audit** (batch delivers in completion order). Verified order-independent:
`series_worker` sorts by InstanceNumber; `seg_worker` sorts by IPP-normal
([seg_worker.rs:657](../app/seg_worker.rs#L657)); `rtstruct_worker` keys decoded
frames by reference. `workspace_export` and `create_zip_worker` write by SOP UID
filename. No call site depends on arrival order — but re-check #7, whose row
output order is user-visible, and sort explicitly there.

---

## 5. Code changes

| File | Change |
|---|---|
| `backend/mod.rs` | `InstanceRef`; `get_instance_objects` + `retrieve_parallelism` defaults; `get_series_objects` default reimplemented over the batch; `get_series_objects_with_total` |
| `backend/dimse/cget.rs` | `do_cget_batch` (scoped pool, no `unsafe`); `do_cget_parallel_instances` reduced to a wrapper |
| `backend/dimse/mod.rs` | `get_instance_objects`, `retrieve_parallelism` (from `retrieve_mode` x `max_associations`) |
| `backend/dicomweb/mod.rs` | delete the unbounded spawn; inherit the batch default; `retrieve_parallelism` |
| `backend/filesystem/backend_impl.rs` | keep the reader pool behind `get_instance_objects`; `retrieve_parallelism` = `fs_series_read_workers()` |
| `backend/fhir/mod.rs` | delegate both new methods |
| `app/*_worker.rs` (6 files) | serial loops become batch calls per §4 |
| `app/series_worker.rs` | emit `SeriesViewerTotal` from `on_total` |
| `config/enums.rs` | doc comment on `RetrieveMode` reflecting the widened meaning |

---

## 6. Testing

- **Unit, machine-independent**: batch runner over a mock backend — completion-order
  delivery, per-item error isolation (one failure does not abort), `retrieve_parallelism`
  derivation from `retrieve_mode` x `max_associations`, `items.is_empty()` no-ops.
- **Filesystem backend**: existing series tests must pass unchanged; add one
  asserting `get_instance_objects` returns every requested instance.
- **Instrumentation first.** Land the timing split from the previous
  investigation before the migration — per-phase (`wait` / `transfer` / `parse`)
  logging plus the negotiated PDU length — so the before/after is measurable
  rather than asserted. `do_cget_series` already has the shape
  ([cget.rs:398](../backend/dimse/cget.rs#L398)); `do_cget` and `do_cget_batch` need it.
- **Manual (user, per `.claude/skills/verify`)**: on the IHE-RO proxy, open an
  RTSTRUCT with at least 40 referenced images and compare the `DONE` summary
  against the ~50 s baseline in §1.3; confirm the progress bar (not the spinner)
  appears when opening a plain CT series; confirm a local filesystem series shows
  no regression.

---

## 7. Open questions

1. **Should `SeriesGet` really mean parallelism 1 for arbitrary batches?**
   Proposed: yes (§3.3). The alternative is a third `RetrieveMode` variant, which
   trades a clearer setting for a more confusing one.
2. **Does the IHE-RO proxy tolerate 10 concurrent associations?** Measured up to 3
   with no degradation. `max_associations` is already the user-facing throttle and
   `EstablishClass::Transient` already handles rejection — but the first run at 10
   should be watched.
3. **DICOMweb parallelism source** — reuse `series_preview_parallel`, or add a
   dedicated setting? Reusing conflates two knobs; a new one adds surface.
   Leaning: new field, default 8.
4. **Is #11 (series_overview) worth migrating?** It works and is bounded. Propose
   deferring until the rest lands.
