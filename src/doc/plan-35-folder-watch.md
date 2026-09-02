# Plan 35 — Watch open folder connections for changes

Status: **implemented** (2026-09-02) — phase 1 (watch + incremental index sync)
and phase 2 (the in-place tree update, §4.3). Closes
[#149](https://git.christofschadt.de/IHE-RO-Tooling/dicom-browser/issues/149)
(milestone 0.9.7).

> *When a file system backend is open in the tree view, observe its contents and
> update the DB and the tree in case of changes.*

New dependency (`notify` + `notify-debouncer-mini`), one new app-owned state
object, one new backend capability trait, and — the part that carries the risk —
a **state-preserving** tree reload, because the existing refresh path destroys
expansion and selection.

**Sequencing: land [plan 34](plan-34-filesystem-store-layout.md) (#150) first.**
The two touch adjacent lines in three files, and more importantly #150 is what
makes the app write into *subdirectories* of a watched root — the case this plan
has to handle correctly and cannot properly test until it exists. §8 works
through the dependency in full.

---

## 1. Problem

### 1.1 A folder connection only sees the folder when you ask it to

The index refreshes at exactly two moments: a query
(`query_studies_cancellable` → `scan_and_sync`,
[`backend_impl.rs:78`](../backend/filesystem/backend_impl.rs#L78)), and a manual
press of the ⟳ button ([`browser_body.rs:471`](../app/app_ui/browser_body.rs#L471)).
Between those, a folder that gains or loses files on disk — another application
writing into it, a colleague dropping a study on a share, a second instance of
this app sending into it — shows a stale tree, and the DB keeps rows for files
that are gone.

### 1.2 A full rescan is the wrong reaction to a small change

`scan_and_sync` ([`scan.rs:109`](../backend/filesystem/scan.rs#L109)) walks the
**entire** root with `WalkDir` and stats every file to build `disk_files`, then
diffs that against the DB. The mtime fast path
([`doc/sync-strategy.md`](../backend/filesystem/doc/sync-strategy.md)) exists
precisely because that enumeration is the expensive phase — the progress
callback even reports `total = 0` while it runs, because the total is unknown
until the walk finishes, and the comment at
[`scan.rs:136`](../backend/filesystem/scan.rs#L136) names the network share as
the case that hurts.

So the naive implementation of this issue — "on any event, re-run the query" —
would re-enumerate a whole share every time one file lands. During a send of a
few hundred instances (which, after plan 34, writes into this very folder) that
is continuous. **The watcher must drive an incremental sync keyed on the paths
that actually changed.**

### 1.3 The tree cannot simply be re-queried — its state is positional

This is the real constraint on the issue, and it is worth stating precisely.

`refresh_tab_from_backend` ([`navigation.rs:372`](../app/navigation.rs#L372))
clears the tree before querying:

```rust
tab.patients = Vec::new();
tab.tree_state = TreeViewState::from_patients(&tab.patients);
tab.selection = TreeSelection::default();
```

and `on_patients_loaded` ([`task_handler/browser.rs:98`](../app/task_handler/browser.rs#L98))
resets both again once results arrive. That is fine for a user-initiated
refresh — the user asked, and they expect a reset. It is *not* fine for a
refresh that fires by itself.

Both pieces of state are **keyed by position**:

| State | Type | Keyed by |
|---|---|---|
| `TreeViewState.patients_open` | `Vec<bool>` | patient index |
| `TreeViewState.studies_open` | `Vec<Vec<bool>>` | (patient, study) index |
| `TreeViewState.series_open` | `Vec<Vec<Vec<bool>>>` | (patient, study, series) index |
| `TreeViewState.refs_open` | `HashMap<(usize,usize,usize,usize), bool>` | four indices |
| `TreeSelection` | four `Option<usize>` | four indices |

and `on_patients_loaded` **sorts** the patient list by name then ID
([`browser.rs:90`](../app/task_handler/browser.rs#L90)). So a new patient
appearing in a watched folder does not append — it inserts, and every index at or
after it shifts by one. Reusing the old positional state against a shifted list
silently expands and selects the *wrong* patient.

This is the same "index `i` is identity" hazard `CLAUDE.md` calls out for
`MprViewer.structures`, one layer up in the browser. Any automatic reload must
re-key by **identity** — patient ID, study UID, series UID, SOP UID — never by
position.

### 1.4 A reload also throws away everything loaded lazily

`query_studies*` deliberately strips series and marks each study `NotLoaded`
([`backend_impl.rs:60`](../backend/filesystem/backend_impl.rs#L60)); series are
fetched when a study is expanded, instances when a series is. So re-querying
does not just reset the *view* state of §1.3 — it discards the data behind every
node the user opened, collapsing an explored tree back to its top level.

Sections 1.3 and 1.4 together are the argument against reloading at all. Both
are consequences of rebuilding, and both disappear if the tree is **updated**
instead — see §4.3.

---

## 2. Goals

1. While a filesystem tab is open, changes under its root reach the DB without
   the user asking.
2. The reaction is proportional: a change to N files costs O(N), not O(root).
3. The tree reflects the change **without being rebuilt**: expansion,
   selection and already-loaded series survive because nothing is discarded.
4. A busy folder (a send in progress) produces a bounded number of updates, not
   one per file.
5. Watching is per connection and can be turned off; a network share that the
   OS cannot watch has a working fallback.
6. No change to the scan's existing semantics — the incremental path and the
   full path share one implementation.

Non-goals: watching folders that are not open in a tab; watching non-filesystem
backends; detecting changes to files the app itself has open in a viewer.

---

## 3. Design — backend side

### 3.1 Factor the sync, then add an incremental entry point

`scan_and_sync`'s body after the walk — compute `to_process` / `to_remove`,
delete rows, parse on the worker pool, insert in chunked transactions
([`scan.rs:250`](../backend/filesystem/scan.rs#L250)) — is already exactly the
work an incremental sync needs. It differs only in how `disk_files` is built.

Split it:

```rust
// scan.rs — unchanged behaviour, new shape
fn apply_sync(
    &self, conn: &Connection,
    disk_files: &HashMap<String, i64>,   // path → mtime, for the scope being synced
    db_files:   &HashMap<String, i64>,
    cancel: &QueryCancel,
    on_progress: &mut dyn FnMut(FsScanProgress),
) -> Result<usize, BackendError>;        // → number of rows changed
```

`scan_and_sync` keeps its full `WalkDir` and calls `apply_sync` over the whole
root. The new incremental path calls it over a scoped set:

```rust
pub(super) fn sync_paths(&self, conn: &Connection, changed: &[String])
    -> Result<bool, BackendError>;       // → true if anything in the index changed
```

`sync_paths`:

1. Normalizes each path (`normalize_path_sep`) and drops anything outside
   `root_path` — a watcher must never write rows for a path it does not own.
2. For each entry: a file that exists → `(path, mtime)` into `disk_files`; a file
   that is gone → into the removal set; **a directory → `WalkDir` that subtree
   only**, and if the directory itself is gone, remove every DB row under that
   path prefix (the `root_scope_params` prefix trick,
   [`db/common.rs:84`](../backend/filesystem/db/common.rs#L84), applied one level
   down).
3. Loads `db_files` scoped the same way, and calls `apply_sync`.

Directory handling is not optional: it is how a plan-34 send of a new patient
arrives (one `create` for the folder, then files inside it), and how plan-34's
empty-directory pruning ([plan-34 §3.5](plan-34-filesystem-store-layout.md))
arrives. It also covers a known `inotify` race where files created immediately
inside a brand-new directory produce no individual events — walking the subtree
on a directory event closes that hole rather than depending on the platform.

DB concurrency needs nothing new: `open_db` already sets WAL with
`busy_timeout=5000` and the comment at
[`schema.rs:72`](../backend/filesystem/db/schema.rs#L72) says why — concurrent
connections wait for the single writer instead of failing.

### 3.2 Expose it as a capability, not as `DicomBackend` surface

Watching is filesystem-only, and `BuiltBackend` already has the pattern for
"some backends can also do X" — `reference: Option<Arc<dyn ReferenceQueryable>>`
and `delete: Option<Arc<dyn DeleteCapable>>`
([`backend/mod.rs:55`](../backend/mod.rs#L55)):

```rust
// backend/watch.rs
pub trait WatchableRoot: Send + Sync {
    fn root_path(&self) -> PathBuf;
    /// Reconcile the index for exactly these paths. `true` if anything changed.
    fn sync_paths(&self, paths: &[PathBuf]) -> Result<bool, BackendError>;
}
```

`FilesystemBackend` implements it; `build_backend` fills
`BuiltBackend.watch: Option<Arc<dyn WatchableRoot>>`; `BrowserTab` gains
`watch_backend: Option<Arc<dyn WatchableRoot>>` beside the two it already holds
([`browser_tab.rs:96`](../app/browser_tab.rs#L96)). No downcasting, no new
dependency direction, and `DicomBackend` is untouched.

---

## 4. Design — app side

### 4.1 `FolderWatchState`, pumped once per frame

A new `src/app/folder_watch.rs`, modelled directly on `FhirState` — the existing
external-event-source-to-UI pattern in this codebase:

| `FhirState` | `FolderWatchState` |
|---|---|
| `ensure_listener` binds the webhook port | `sync_watches` starts/stops watchers |
| `Drop` → `stop_listener` ([`fhir_state.rs:109`](../app/fhir_state.rs#L109)) | `Drop` → drop all watchers |
| `pump(ctx)` drains channels each frame ([`fhir_state.rs:154`](../app/fhir_state.rs#L154)) | `pump(ctx)` drains debounced events |
| called at [`app_ui/mod.rs:55`](../app/app_ui/mod.rs#L55) | called on the next line |

```rust
pub struct FolderWatchState {
    /// One watcher per distinct root, shared by every tab open on it.
    watches: HashMap<String /* normalized root */, WatchEntry>,
}

struct WatchEntry {
    _debouncer: Debouncer<RecommendedWatcher>,  // dropped = unwatched
    rx: mpsc::Receiver<Vec<PathBuf>>,
    browser_ids: Vec<u64>,                       // tabs sharing this root
}
```

`sync_watches(&self, tabs: &[BrowserTab])` is called whenever the tab set
changes (connect, close, address change): start a watcher for every open tab
whose `watch_backend` is `Some` and whose connection has watching enabled, drop
any whose root no longer has an open tab. Two tabs on the same folder share one
watcher.

`pump` collects the changed paths per root and returns
`Vec<(root, Vec<PathBuf>, Vec<u64> /* browser ids */)>`; the app hands each to a
worker thread that calls `sync_paths` and replies with a new
`TaskResult::FolderChanged { browser_ids, changed: bool }`.

### 4.2 Debouncing — `notify-debouncer-mini`

`notify` 8.2 with `notify-debouncer-mini` 0.7, ~750 ms.

**Why *mini*, not *full*:** `notify-debouncer-full` maintains its own in-memory
mirror of the watched tree to correlate renames. We already have that mirror —
the `instances` table, keyed `file_path` → `file_mtime`. A rename is
remove-plus-add to the index, which the existing diff handles correctly with no
correlation needed. `mini` gives us the coalesced *set of touched paths*, which
is exactly the input `sync_paths` takes, without duplicating the file tree in
memory on a large root.

Debouncing is what keeps goal 4: a plan-34 send of 500 instances collapses into
a handful of batches rather than 500 syncs.

### 4.3 Updating the tree in place, not reloading it

A reload is the wrong instrument. `sync_paths` already knows exactly what
changed; discarding that to re-derive it from a fresh query is slower *and* more
dangerous, because rebuilding is precisely what forces the positional state
(§1.3) to be re-keyed by identity and what throws away every lazily-loaded
series (§1.4). Both problems are self-inflicted by the reload.

So the watcher returns a **delta**, and the app mutates `tab.patients` in place.

#### The delta carries coordinates, not content

```rust
// backend/watch.rs
pub struct TouchedSeries {
    pub patient_id: String,
    pub study_instance_uid: String,
    pub series_instance_uid: String,
}
pub struct IndexDelta {
    pub touched: Vec<TouchedSeries>,
}
```

Deliberately **no display fields**. If the delta carried patient names, study
dates and instance attributes, the update path would become a second
implementation of `group_into_patients` and `instance_attributes_from_record`,
free to drift from the one every query uses. Carrying only *where* something
changed keeps node construction in exactly one place.

#### Node content comes from scan-free queries that already exist

| Need | Call |
|---|---|
| Patient/Study nodes for touched studies | **new** `refresh_studies(&[study_uid])` |
| Series of a loaded study | `query_series(study_uid)` |
| Instances of a loaded series | `query_instances(study, series, modality)` |

`refresh_studies` is the only addition, and it is `group_into_patients` over
`records_for_scope` ([`db/read.rs:219`](../backend/filesystem/db/read.rs#L219),
already indexed and root-scoped) — the same grouping a full query performs, just
narrowed to a few study UIDs instead of the whole root, and with no `WalkDir`.

#### Only what is loaded is touched

| The delta lands in | Action |
|---|---|
| An unknown patient | insert Patient + Study (`NotLoaded`) |
| A known patient, unknown study | insert Study (`NotLoaded`) |
| A study that is `NotLoaded` | **nothing** — its series load on expand |
| A loaded study whose series set changed | replace its series list, keeping loaded ones |
| A series that is `NotLoaded` | **nothing** |
| A loaded series | re-read its instances |
| A study with no instances left | remove it; remove the patient if it was the last |

The deeper the change, the more likely the answer is "do nothing", so the work
is proportional to what is actually on screen rather than to the archive.

#### The positional fix-ups

This is the real invariant surface, and unlike the reload it is explicit and
testable. Inserting or removing a patient at index `k` means, in one place:

- `tree_state.patients_open.insert(k, false)` / `.remove(k)`
- `tree_state.studies_open` and `series_open` likewise
- every `refs_open` key with `pi >= k` shifts
- `selection.patient_idx` (and its children) shift, or clear if the node is gone

and the same one level down for studies and series. All of it lives in one
module, `app/tree_update.rs`, so there is a single place to get right.

Two deliberate simplifications:

- **A loaded study's series list is replaced wholesale**, with load state and
  instances carried over by UID, rather than surgically spliced. The re-keying
  is then scoped to one study's handful of series instead of the whole tree.
- **`refs_open` entries for an affected series are dropped.** They are keyed by
  four indices with no identity to anchor to, and re-opening a reference node is
  a click. Stated here so it reads as a decision, not an oversight.

`search_marks` is positional too ([`search.rs:307`](../app/search.rs#L307)) and
is **cleared** on any structural change — it is a transient search result, and
recomputing it is the search's job, not the watcher's.

#### The invariant that holds it together

> Applying a delta must leave `tab.patients` equal to what a fresh query would
> have produced.

That is a checkable property, and the test for it is what stops the update path
from drifting away from the query path (§6). Anything the update cannot apply
confidently falls back to the §4.4 badge, so phase 1 remains the floor.

### 4.4 When the update is not applied: the changed badge

When the index changed but the tree was not updated — phase 1, or an update the
app declines to apply — the tab shows a subtle indicator next to the ⟳ button
("folder changed"), cleared by the next refresh. This is the whole of **phase 1**
(§6) and is worth shipping on its own, because the DB is already correct at that
point and the user is told.

---

## 5. Settings

`FileSystemConfig` gains:

```rust
#[serde(default)]
pub watch: WatchMode,        // Native (default) | Off | Poll { secs: u32 }
```

- **Native** — `notify::RecommendedWatcher`, a compile-time alias for the
  platform's kernel mechanism (§5.1).
- **Off** — for a root that is huge, or on a filesystem where watching misbehaves.
- **Poll** — `notify::PollWatcher` at a user-set interval.

### 5.1 What `RecommendedWatcher` actually selects

`notify` is the abstraction over the OS-specific mechanisms — there is nothing in
`std` — and `RecommendedWatcher` is a type alias resolved at compile time
(`notify-8.2.0/src/lib.rs:404`):

| Platform | Watcher | Kernel API | Recursion |
|---|---|---|---|
| Windows | `ReadDirectoryChangesWatcher` | `ReadDirectoryChangesW` | **native** — one handle, `monitor_subdir` |
| Linux / Android | `INotifyWatcher` | `inotify` | **emulated** — one watch per directory |
| macOS | `FsEventWatcher` | FSEvents | **native** |
| BSD / iOS | `KqueueWatcher` | kqueue | emulated |
| anything else | `PollWatcher` | — | n/a |

The abstraction covers the *API*, not the *semantics*, and the two places it
leaks are both load-bearing for this plan.

**Linux emulates recursion, and the emulation has a budget.** inotify has no
recursive mode, so `notify` walks the tree with `WalkDir` and adds one watch
descriptor per directory (`inotify.rs:400`), capped by
`fs.inotify.max_user_watches` (distro-dependent, commonly 8k–64k). On hitting it,
`notify` raises `ErrorKind::MaxFilesWatch` and stops adding watches, with its own
source commenting that the caller "might expect that a recursive watch is
continuing to work correctly, but it's not". Since plan 34 creates **one
directory per series**, a large archive is thousands of directories and a big
root can silently end up half-watched. So: surface that error rather than
swallowing it — on `MaxFilesWatch`, drop to `Off`, flag the tab (§4.4), and say
why in the status. Windows and macOS have no equivalent limit; this is a
Linux-only failure mode.

**Neither native mechanism sees remote writes.** §5.2.

### 5.2 Remote filesystems

**The network-share caveat is the reason `Poll` exists.** Folder connections here
are frequently shares, and `inotify` does not see writes made by *another host*
to an NFS/SMB mount — the kernel only reports local activity. Windows'
`ReadDirectoryChangesW` does receive change notifications over SMB, but not
dependably across every NAS implementation. So: native by default, and a
documented fallback rather than a silent failure to notice anything.

`PollWatcher` re-stats the whole tree every interval — the §1.2 cost, on a timer.
The setting's hover text must say so, and the interval should default high
(30 s) if the user turns it on.

A cheap heuristic worth considering (§9.2): default a root whose path starts
`\\` (UNC) to `Poll` rather than `Native`.

---

## 6. Phasing

The two halves have very different risk profiles, and phase 1 is independently
useful.

**Phase 1 — watch and sync the DB.** §3 in full, §4.1, §4.2, §5, plus the §4.4
badge. The index is correct at all times and the user sees that something
changed; pressing ⟳ (which already exists) shows it. No change to how the tree is
built, so no possibility of the §1.3 bug class.

**Phase 2 — update the tree in place.** §4.3: the delta, `refresh_studies`,
`app/tree_update.rs` with its positional fix-ups, and the apply-delta ≡ re-query
test. Phase 1's `bool` becomes an `IndexDelta`; nothing else about phase 1
changes.

Phase 1 alone is a defensible answer to the issue's "update the DB"; phase 2 is
"and the tree". Splitting them keeps the mutation logic reviewable on its own,
with the badge as the fallback if an update cannot be applied.

---

## 7. Code changes

| File | Phase | Change |
|---|---|---|
| `Cargo.toml` | 1 | `notify = "8"`, `notify-debouncer-mini = "0.7"` |
| `src/backend/watch.rs` | 1 | **new** — `WatchableRoot` trait |
| `src/backend/mod.rs` | 1 | `BuiltBackend.watch`; wire in `build_backend` |
| `src/backend/filesystem/scan.rs` | 1 | factor `apply_sync`; add `sync_paths`; impl `WatchableRoot` |
| `src/app/folder_watch.rs` | 1 | **new** — `FolderWatchState`, `sync_watches`, `pump` |
| `src/app/mod.rs` | 1 | own `FolderWatchState` |
| `src/app/app_ui/mod.rs` | 1 | `pump` next to `fhir_state.pump` |
| `src/app/browser_tab.rs` | 1 | `watch_backend`, `folder_changed: bool` |
| `src/app/types.rs` | 1 | `TaskResult::FolderChanged` |
| `src/app/task_handler/browser.rs` | 1→2 | handler; then the merge branch in `on_patients_loaded` |
| `src/app/app_ui/browser_body.rs` | 1 | changed badge by the ⟳ button |
| `src/config/connections.rs`, `enums.rs` | 1 | `WatchMode`, `FileSystemConfig.watch` |
| `src/ui/connection_settings_dialog.rs` | 1 | watch combo (FS only) |
| `src/app/navigation.rs` | 2 | `reload_tab_preserving_state`, anchor capture |
| `src/ui/tree_view.rs` | 2 | anchor helpers on `TreeViewState` / `TreeSelection` |
| `doc/main_window.md` | 1 | document the setting and the caveat |

Rough size: phase 1 ~450 lines, phase 2 ~300.

---

## 8. Cross-dependencies with plan 34 (#150)

The question that prompted this plan. There are three textual overlaps and four
semantic ones.

### 8.1 Textual — small, and one-directional

| File | Plan 34 | Plan 35 |
|---|---|---|
| `config/connections.rs` | `store_layout` on `FileSystemConfig` | `watch` on `FileSystemConfig` |
| `config/enums.rs` | `StoreLayout` | `WatchMode` |
| `ui/connection_settings_dialog.rs` | layout combo in the FS-only block | watch combo in the same block |
| `backend/filesystem/scan.rs` | `store_layout` field on the struct | `apply_sync` / `sync_paths` |

Adjacent-line conflicts only — no semantic collision. `scan.rs` is the same file
but different regions (struct definition vs. the scan body).

### 8.2 Semantic — plan 34 creates the cases plan 35 must handle

1. **Subdirectories.** Plan 34 is what makes the app write into
   `patient/study/series/` inside a watched root. A watcher must therefore be
   recursive *and* handle a directory-create event by walking that subtree
   (§3.1 step 2) rather than trusting per-file events — the inotify race on
   files created inside a brand-new directory is real, and before plan 34 there
   were no new directories to hit it with.
2. **Directory removal.** Plan 34 §3.5 prunes empty ancestor directories after a
   delete. Those arrive as directory-remove events, which `sync_paths` must
   translate into a prefix-scoped row removal, not a single-file removal.
3. **Self-inflicted event storms.** A plan-34 send writes hundreds of files into
   the watched root. Debouncing (§4.2) bounds the syncs; the §4.3 suppression
   rules bound the reloads. Worth noting this is a *feature*: today a send into
   the folder you are looking at needs a manual ⟳.
4. **Linux watch-descriptor budget.** Plan 34 creates one directory per series,
   and on Linux `notify` spends one inotify watch descriptor per directory
   (§5.1). A root with thousands of series can exhaust
   `fs.inotify.max_user_watches` and end up watching only part of itself — a
   failure mode that does not exist today, because today the root has no
   subdirectories the app made. Handling `ErrorKind::MaxFilesWatch` explicitly
   (§5.1) is therefore a plan-34-induced requirement, not a nicety. Windows and
   macOS watch the subtree with a single handle and are unaffected.
5. **A shared, better refresh.** `on_delete_done` currently calls
   `refresh_tab_from_backend` ([`task_handler/misc.rs:118`](../app/task_handler/misc.rs#L118)),
   which collapses the tree — the §1.3 problem, today, on every delete. Once
   phase 2 lands, that call site and plan 34's post-send refresh should both move
   to `reload_tab_preserving_state`. **That is the one genuinely shared piece of
   work between the two issues**, and it fixes an existing annoyance neither
   issue mentions.

### 8.3 Recommended order: 34, then 35

Plan 34 has no dependency on plan 35 and is self-contained. Plan 35 gains
concretely from going second:

- the directory-create and directory-remove paths (§8.2.1, §8.2.2) can be tested
  against a code path that actually produces them, instead of a hand-built
  fixture;
- the send-into-a-watched-folder storm (§8.2.3) becomes a real manual test;
- the two config fields and the two dialog combos land as clean sequential
  edits rather than a conflict.

Doing 35 first would mean writing subtree handling for directories nothing
creates yet — speculative code with no honest test.

---

## 9. Open questions

### 9.1 Reload or update? — resolved: update

Originally posed as "is an automatic reload wanted, or is the badge enough?",
which took the reload for granted. It should not have been: **update the tree,
do not reload it** (§4.3). Re-querying to discover what the watcher already told
us is slower, discards lazily-loaded data, and manufactures the positional
re-keying problem that made an automatic refresh look risky in the first place.
Mutating in place has none of those properties, and its cost is proportional to
what is on screen.

### 9.2 Should a UNC path default to `Poll`?

Recommendation: **no auto-detection in phase 1** — default `Native` everywhere,
document the caveat, let the user switch. Detecting "this is a network path"
portably is unreliable (`\\` catches Windows UNC but not a mapped drive letter,
and nothing catches an NFS mount on Linux without parsing mount tables), and
guessing wrong in the *quiet* direction — silently polling a large local root
every 30 s — is worse than the user setting it once.

### 9.3 Should the watcher run for background tabs, or only the active one?

Recommendation: **all open filesystem tabs.** The issue says "open in the tree
view", tab counts are small, and a native watcher is nearly free. Restricting to
the active tab would mean a background tab is stale exactly when you switch to
it, which is when you look at it.

### 9.4 What about a folder that disappears entirely?

An unmounted share or a deleted root produces a remove event for the root
itself. `sync_paths` must **not** interpret that as "delete every row for this
root": a share that blinks would wipe an index that is expensive to rebuild.
Recommendation: on a root-level removal, stop the watcher, flag the tab, and
leave the DB alone — the rows are still an accurate description of what was
there, and the next successful query reconciles them.
