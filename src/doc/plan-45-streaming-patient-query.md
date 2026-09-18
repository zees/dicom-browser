# Plan 45 — Show the patient tree while the top-level query is still running

> **Status: implemented** (phases 1–5; phase 6 partly, see "Implementation
> notes" at the end).

> *Patients and studies appear in the tree as the backend produces them: C-FIND
> pending responses, filesystem index rows, FHIR pages. The user can browse
> and expand them before the query finishes. The final result is still
> authoritative and is merged in rather than rebuilding the tree.*

Builds on [plan 35](plan-35-folder-watch.md) (`tree_update.rs`, the in-place tree
mutation with positional re-keying) and [plan 41](plan-41-archive-change-feed.md)
(change-feed discovery, which uses the same insertion path).

---

## 1. Problem

The top-level query is all-or-nothing. `refresh_tab_from_backend`
(`app/navigation.rs:426`) clears `tab.patients`, spawns one thread that calls
`query_studies_cancellable`, and fills the tree only when
`TaskResult::PatientsLoaded` arrives (`task_handler/browser.rs:620`). Until then
the tree area shows a spinner or progress bar and nothing else, even though
the backend usually has plenty of data long before it finishes.

- **DIMSE**: every C-FIND Pending response is already a complete study.
  `do_cfind_stream_cancellable` delivers them one by one. `query_studies_impl`
  (`backend/dimse/mod.rs:168`) collects them into a `Vec` through
  `do_cfind_cancellable` and groups them only at the end.
- **Filesystem, warm index**: when a folder is reopened, the SQLite index
  already holds the previous scan's rows for the root before `WalkDir` starts.
  Enumeration is the phase the code itself calls "the slow phase on a network
  share" (`filesystem/scan.rs:143`), and it can take minutes. We could show the
  last known tree immediately, but the user sees nothing.
- **Filesystem, cold scan**: rows are committed every `SCAN_TXN_CHUNK = 512`
  files (`scan.rs:360`). The parsed records are in hand at each commit but are
  only returned after the last one.
- **DICOMweb**: one QIDO GET per search term. The body is parsed at the end with
  `resp.json::<Vec<Value>>()` (`dicomweb/mod.rs:222`). There is no paging, so
  there is no natural early point.
- **FHIR**: one `ImagingStudy` search per term. `Bundle.link[relation=next]` is
  **never followed**, so results are silently limited to the server's default
  page size (HAPI's default is 20). That is a correctness bug on its own, see §7.

The series level already streams (`query_series_stream` →
`SeriesStreamItem`/`SeriesStreamDone`), and the tree already renders below the
spinner (`app_ui/browser_body.rs:449-537`). **Any patient added to
`tab.patients` while loading would show up without UI changes.** The work is in
getting partial data out of the backends and merging it safely.

## 2. Evaluation: what makes this hard

### 2.1 The tree is addressed by position

`TreeViewState`, `TreeSelection`, `search_marks` and the in-tree search scope
(`SearchUiState.scope_pi/si/ri`) are all indices into `tab.patients`. So are
the async results that come back later:

| Message | Addressing | Sent from |
| --- | --- | --- |
| `SeriesStreamItem` / `SeriesStreamDone` | `(pi, si)` | `navigation.rs:607`, `search.rs:166`, `tree_actions/mod.rs:251` |
| `InstancesLoaded` | `(pi, si, ri)` | `navigation.rs:677`, `search.rs:213`, `tree_actions/mod.rs:307` |
| `ReferencesLoaded` | `sop_uid` ✓ | `tree_actions/mod.rs:393` |

They are validated only by `query_gen`. If patients are inserted in sorted order
while the query streams (and they must be, see §2.2), a user who expands a study
during loading starts a series stream with `(pi, si)`. By the time its items
arrive, that patient may have moved to `pi + 3`. The items then land in the
wrong study, or `patients[pi].studies[si]` goes out of bounds and **panics**.

**This already happens today.** `on_folder_synced` (plan 35) and
`discover_new_patients` (plan 41) insert patients through
`TreeCursor::insert_patient` without bumping `query_gen`. A series stream still
in flight when a watched folder changes can land in the wrong study. It is rare
now because only a watcher or poll event triggers it. Streaming would make it
routine.

### 2.2 Final ordering

`on_patients_loaded` sorts by `(name, id)` with lowercase trimmed keys. There are
two ways to apply partial results:

- **Append in arrival order, sort once at the end.** The whole list jumps once
  at completion, and every positional side-array must be permuted at that moment.
- **Insert at the sorted position per batch** (`TreeCursor::insert_patient`
  already does this and shifts `patients_open`/`studies_open`/`series_open`/
  `refs_open`/`selection`). At every step the tree is a prefix-consistent
  version of the final one, and no big reorder happens at the end.

**Recommended: sorted insert.** It reuses the tested plan-35 code and keeps the
invariant "the tree equals what a fresh query of the data seen so far would
produce". The cost is that rows above the viewport push content down while
loading. That is mitigated by batching (§3.3).

### 2.3 Partial data under an expanded filesystem node (cold scan only)

For the filesystem backend, `query_series`/`query_instances` read the same index
that the scan is still filling. A study expanded mid-scan shows the series
indexed so far, and a series expanded mid-scan shows a partial instance list.
Remote backends do not have this problem because their series and instance
queries go to the server, which is complete.

### 2.4 Things that wait for "loaded"

- `try_progress_pending_navigation`, `try_finish_bundle_restore` and
  `try_finish_overview_reload` run on `PatientsLoaded`. They stay there.
  (Pending navigation could advance as soon as its study appears, but that is
  optional; see §8.)
- Folder-watch deltas and change-feed polls are skipped while
  `loading_patients` (`browser.rs:95, 304, 342, 466`). They stay skipped. The
  final merge (§3.4) supersedes them, as it does today.
- The in-tree search captures positional scope for the length of its queries.
  It is disabled while `loading_patients` (§4, phase 1).

## 3. Design

### 3.1 Identity-addressed async tree results (prerequisite)

Change `SeriesStreamItem`, `SeriesStreamDone` and `InstancesLoaded` to carry
`patient_id`, `study_uid` (and `series_uid`) **instead of** `pi/si/ri`. The
handler resolves the position when the message arrives, with the lookup
helpers `TreeCursor` already has (`patient_idx`, `study_idx`, plus a new
`series_idx`). If the node is gone, the message is dropped with a `debug!`.
`query_gen` stays as the "tree was rebuilt" guard.

This is independent of streaming and fixes the latent watcher race in §2.1, so
it lands first.

Search is the one consumer that also *holds* positions (`scope_pi…`,
`on_search_series_loaded(bi, pi, si, …)`). It resolves positions from the UIDs
carried in the message, which is the same change. Its `scope_*` fields stay
positional because search is blocked while the tree can move (§2.4). The same
holds today with the watcher, where structural updates already clear
`search_marks`.

### 3.2 Backend API

Replace the progress closure of `query_studies_cancellable` with an observer:

```rust
pub trait StudyQueryObserver {
    /// `(processed, total, parsed)` — unchanged semantics.
    fn progress(&mut self, _processed: usize, _total: usize, _parsed: usize) {}
    /// Patients/studies known so far. May repeat a patient already delivered
    /// (with new studies) and may repeat a study; the receiver merges by
    /// identity. Studies carry `load_state = NotLoaded` and no series.
    fn partial(&mut self, _patients: Vec<Patient>) {}
}

fn query_studies_cancellable(
    &self,
    query: &StudyQuery,
    cancel: &QueryCancel,
    observer: &mut dyn StudyQueryObserver,
) -> Result<Vec<Patient>, BackendError>;
```

- It has one caller (`navigation.rs:485`) and one forwarding wrapper
  (`recording_backend.rs:241`). The default implementation calls
  `query_studies_with_progress` and never calls `partial`, so a backend that
  doesn't stream behaves exactly as today.
- The **return value stays authoritative**: it is the complete result that
  `PatientsLoaded` has always carried. `partial` is only a preview of it. That
  makes the final merge (§3.4) simple and means a backend bug in `partial` can
  only cause a transient display glitch.
- The contract is "additive, may repeat". The receiver merges by
  `(patient_id, study_uid)`, so backends don't need to track what they already
  sent.

### 3.3 Transport and throttling

New `TaskResult::PatientsPartial { browser_id, query_gen, patients }`. The
worker-side observer buffers and flushes **at most every ~250 ms** or at a
backend-natural boundary (FS chunk commit, FHIR page), plus a final flush
before `PatientsLoaded`. This bounds how often the list reflows under the
user, and it keeps the number of messages small: a C-FIND can return 10 000
studies, and one message each would be wasteful.

It is dropped unless `query_gen` matches and `loading_patients` is set, the same
guard `on_patients_load_progress` uses.

### 3.4 Merging on the UI thread

`tree_update.rs` gets one new entry point:

```rust
/// Merge patients/studies into the tree by identity: insert unknown patients at
/// their sorted position, append unknown studies, leave known ones untouched.
pub fn merge_patients(cursor: &mut TreeCursor<'_>, incoming: Vec<Patient>) -> UpdateOutcome
```

This is `apply_study_refresh` with every incoming study treated as touched and
no removals. The two should share the per-study insert body, not be copy-paste
siblings.

- `on_patients_partial` → `merge_patients`. The tab stays `loading_patients`,
  and the spinner/progress row stays visible above the (now growing) tree.
- `on_patients_loaded` changes behaviour **only if partials were applied** (a
  `tab.partial_applied` flag set by the first `PatientsPartial`):
  - Not applied: current code path, unchanged (sort, rebuild `tree_state`,
    reset selection).
  - Applied: reconcile instead of rebuild. `apply_study_refresh(touched =
    every study UID in tree ∪ final, fresh = final)`. That inserts anything
    the partials missed and **removes** studies and patients the final result
    lacks, while keeping expansion, selection and loaded series of everything
    that survived. Removal matters for the FS warm snapshot, where a file
    deleted since the last session is only known to be gone after enumeration.
- On error or stop, the partial tree **stays** (stale but useful) and the
  status line says the list is incomplete. This is what the user asked for:
  anything already seen remains browsable. `BrowseHint::Stopped` is only drawn
  for an empty tree today (`browser_body.rs:475`). It has to be drawn above a
  non-empty one too, with wording like "showing N patients found before you
  stopped".

### 3.5 Filesystem specifics

- **Warm snapshot**: in `scan_and_sync`, before the `WalkDir`, call
  `load_all_for_root` (already used at the end), filter it with
  `record_matches_query`, group it and send it as `partial`. On reopen the tree
  appears at once. Skip it when the root has no rows (first scan).
- **Cold scan**: `apply_sync` collects the `InstanceRecord`s it inserts and,
  right after each chunk `COMMIT` (and on the ~250 ms timer), hands them to a
  callback. The backend filters, groups and emits them. `apply_sync` is shared
  with `sync_paths_in`, which passes a no-op callback.
- **Partial nodes (§2.3)**: while a filesystem tab is `loading_patients`,
  remember the study UIDs whose series (or series whose instances) the user
  loads in `tab.loaded_during_scan`. In the reconcile step, re-query those off
  the UI thread and apply them with `apply_series_refresh`. Series that had
  instances loaded get their instances re-queried too, because
  `replace_series` deliberately *keeps* old instance lists. Reuse the
  `FolderUpdate` gathering path from plan 35 rather than writing a third one.
  This is a cheap DB query per study.

### 3.6 DIMSE specifics

`query_studies_impl` switches from `do_cfind_cancellable` to
`do_cfind_stream_cancellable`. The per-dataset `Study`/`Patient` construction
moves into the callback. Datasets for the same patient may arrive
non-contiguously, which is fine because merge is by identity. The existing
final grouping stays for the authoritative return value. The observer
throttles as in §3.3.

### 3.7 DICOMweb and FHIR

- **FHIR**: follow `Bundle.link[relation=next]` until it is absent (bounded,
  checking `cancel` before each page), and emit `partial` after each page. The
  paging fixes the truncation bug. Emitting per page is almost free on top of
  it. Patient resolution (`_include` or per-reference fetch) has to be done per
  page so that each partial has names.
- **DICOMweb, easy part**: with name+ID search there are two requests. Emit
  after the first.
- **DICOMweb, real streaming** (optional, measure first): parse the response
  body as a streamed JSON array (a small `serde::de::Visitor`/`SeqAccess` over
  `serde_json::Deserializer::from_reader(resp)` that hands each element to a
  callback). This only helps against servers that send chunked output while
  the query runs. Many build the whole response first, and then the wait is
  server-side and nothing can be shown earlier.
- **DICOMweb paging** with `limit`/`offset` (PS3.18) would give early data from
  any server, but offset support and stability vary. It is left out of this
  plan (§8).

## 4. Phases

1. **Identity-addressed tree results** (§3.1). Swap `pi/si/ri` for UIDs in the
   three messages and their six send sites. Resolve in the handlers. Block the
   in-tree search (context-menu entry and Ctrl+F) while `loading_patients`.
   *No behaviour change, and it fixes the watcher race.*
2. **Plumbing**: `StudyQueryObserver`, `PatientsPartial`, the throttling
   observer in `refresh_tab_from_backend`, `tree_update::merge_patients`,
   reconcile-on-complete, and keeping the partial tree on stop/error. No
   backend emits yet, so this is testable only through unit tests.
3. **DIMSE streaming** (§3.6). Smallest backend change, big visible win.
4. **Filesystem**: warm snapshot first (largest win, smallest change), then
   cold-scan chunks with the `loaded_during_scan` refresh (§3.5).
5. **FHIR paging + per-page partials** (§3.7). Also fixes truncation.
6. **DICOMweb**: emit between name/ID requests. Streamed JSON parsing only if
   measurement against the servers in use shows chunked delivery.

Phases 1–3 are a coherent first delivery. 4 is the one users of network shares
will notice most.

## 5. Tests (machine-independent)

- `tree_update`: `merge_patients` inserts sorted, is idempotent (same batch
  twice = no change), adds a new study to an existing patient, and keeps
  expansion and selection across inserts (mirroring the plan-35 tests).
  Reconcile removes a study that a partial showed but the final result lacks.
  Property test: any split of a result into partial batches, merged and then
  reconciled, equals `requery(final)`.
- Handler resolution: a `SeriesStreamItem` for a study whose patient moved from
  index 1 to 2 lands under the right study. One for a removed study is dropped
  without panic.
- Filesystem: a temp dir scanned twice. The second `query_studies_cancellable`
  emits the warm snapshot before any progress with `total > 0`. A cold scan of
  more than `SCAN_TXN_CHUNK` synthetic files emits more than one partial.
- DIMSE: throttle/grouping unit-tested on the observer. The C-FIND path itself
  only through the existing `#[ignore]`d storescp-style tests.
- FHIR: `next`-link following against canned bundles.

## 6. Manual GUI checklist

- Large filesystem folder, reopened: tree appears immediately, progress bar
  still runs, and a file deleted since the last session disappears when the
  scan finishes.
- Same folder, first scan: patients trickle in about 4×/s. Expand a study
  mid-scan, and after completion its series list is complete.
- DIMSE archive with many studies: tree fills while querying. Expand a patient
  and study, and its series load and stay under the right study as more
  patients are inserted above it.
- Stop a query midway: partial tree stays, the hint says it is partial, and
  Connect re-queries.
- Selection and expansion survive completion. No jump to the top.

## 7. Side findings (independent of this plan)

- **Watcher/change-feed race** (§2.1): positional series/instance results can
  land in the wrong study or panic after a structural tree update. Fixed by
  phase 1.
- **FHIR truncation**: `ImagingStudy` search ignores `next` links, so only the
  first page is ever shown. Fixed by phase 5.
- **DICOMweb truncation is invisible**: a QIDO response capped by the server
  (e.g. dcm4chee `QIDO_MAX_NUMBER_OF_RESULTS`, Orthanc `LimitFindResults`)
  typically comes with `Warning: 299 … additional results` (PS3.18). The header
  is not read, so a capped list looks complete. Cheap to surface in the status
  line.
- DICOMweb groups patients by name when `PatientID` is empty. `TreeCursor`
  matches by `patient_id` only, so two nameless-ID patients would merge in the
  tree. Pre-existing, but merge-by-identity makes it matter more. Use the same
  key everywhere.

## 8. Decisions

- **Sorted insert** during loading (§2.2).
- **Pending navigation jumps as soon as its study appears**: it no longer
  reports "Study not found" while the query is still streaming.
- Still open: DICOMweb `limit`/`offset` paging, as a follow-up plan gated on the
  server honouring `offset`.

## 9. Implementation notes

- **Identity-addressed results** (§3.1): `tree_update::StudyKey
  { patient_id, study_uid }` replaces `pi/si/ri` in `SeriesStreamItem`,
  `SeriesStreamDone` and `InstancesLoaded`. `StudyKey::resolve` scans every
  patient with a matching ID, so duplicate or empty IDs are disambiguated by the
  study UID. When a node has gone, a search waiting on it is dropped through
  `abandon_search` rather than left pending. `finalize_search` also refuses a
  scope that no longer resolves.
- **Merging** (§3.4): `merge_patients` inserts new patients in **one sorted
  merge pass** and re-keys every side-array through an old→new index map. One
  insert per patient would make a 10 000-study C-FIND quadratic.
  `apply_study_refresh` (plan 35) is now `merge_patients` plus its removals, so
  the two paths share one insertion routine. `TreeCursor::insert_patient` is
  gone.
- **Throttling is UI-side** (§3.3): backends send partials at their natural
  granularity (DIMSE: one per C-FIND response). The tab queues them in
  `partial_inbox`, and `apply_partial_patients` merges at most every
  `PARTIAL_APPLY_INTERVAL` (250 ms), with the first batch merged immediately.
  Worker-side batching was rejected because a batch waiting for its interval
  would sit unshown if the backend then stalled.
- **Stop keeps the generation** (§3.4): `stop_patient_query` no longer bumps
  `query_generation`, which also guards the series and instance loads started in
  the partial tree. Late top-level results are discarded because
  `on_patients_loaded` and `on_patients_partial` also require
  `loading_patients`.
- **Observer**: `StudyQueryObserver { progress, partial, wants_partials }`.
  `wants_partials` lets the filesystem backend skip the warm-snapshot read for
  callers that ignore partials (`query_studies`, the watcher).
- **Filesystem** (§3.5): `ScanSink` (progress + committed records) replaces the
  progress closure in `scan_and_sync`/`apply_sync`. Records are handed over only
  **after their chunk commits**, so a study shown in the tree is already visible
  to the `query_series` its expansion runs on another connection. While
  streaming, a chunk also commits every 500 ms (`PARTIAL_FLUSH_INTERVAL`), not
  only every 512 files.
- **Filesystem partial nodes** (§3.5): `BrowserTab::read_during_scan` records
  studies whose series or instances were read during the scan. On completion
  they are re-read off the UI thread (`TaskResult::StudyReloaded` →
  `tree_update::apply_study_reload`), keeping the user's expansion. A study
  still loading at that moment is re-read when its own load completes.
- **FHIR** (§3.7): `next` links are followed with loop detection and a
  1000-page cap. Subjects are fetched per page, and only those not already
  known.
- **DICOMweb**: a partial is emitted after each request of a name+ID search.
  Streamed JSON parsing was not done; §3.7 says to measure first.
