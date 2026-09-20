# Plan 47 — Reload one patient

> **Status: implemented** (2026-09-20) — all five phases.
>
> Deviations from the design below, all deliberate:
>
> - `PatientReloaded` carries `study_uid: Option<String>` (the reconcile scope)
>   instead of `known_studies`: with a patient scope the whole patient is in
>   scope anyway, and phase 4's study reload needs the scope itself. The known
>   study set is computed on the worker side, where the filesystem path uses it.
>   Two extra fields, `filtered` and `index_only`, carry what §4.5 and §4.6 need
>   the status line to distinguish.
> - `UpdateOutcome` gains `added` / `updated` / `removed` as `(patient_id,
>   study_uid)` lists rather than counts, because §4.3.1 marks *at* the changed
>   coordinates, not just by how many there were.
> - `patient_paths` returns the first-level subdirectories under the root that
>   hold the patient's files, not the exact common ancestor of those files. The
>   common ancestor of a patient with a single series is its series directory,
>   which would miss the new *study* subfolder §4.6 exists to catch.
> - The deep half does not mark new series. Marking is driven by the merge's
>   `UpdateOutcome` (§4.3.1); the deep half is not the merge, and
>   `StudyReloaded` is shared with plan-45's post-scan re-read, where "news"
>   would be wrong.

> *Bring a single patient's subtree up to date with one scoped query, merged
> into the tree in place — for archives that cannot be asked what changed, and
> for the change-feed marks that today can only be looked at, not acted on.*

Builds on [plan 35](plan-35-folder-watch.md) (`tree_update.rs` — in-place tree
mutation with positional re-keying, `WatchableRoot::sync_paths` /
`refresh_studies`), [plan 41](plan-41-archive-change-feed.md) / [plan
43](plan-43-overview-change-refresh.md) (per-patient change marks and the
already-existing per-patient query in `discover_new_patients`) and
[plan 45](plan-45-streaming-patient-query.md) (`StudyKey`, `apply_study_reload`,
identity-addressed async results). It is **independent of**
[plan 46](plan-46-archive-tree-cache.md) and much smaller: no cache, no
persistence, no new schema — but it builds the merge primitive plan 46 §4.5
needs, so the two share one downstream.

---

## 1. Problem

The tree has exactly one refresh, and it is the biggest one available:
`refresh_tab_from_backend` (`navigation.rs:466`) empties `tab.patients`, resets
`TreeViewState`, `TreeSelection` and the search marks, and re-runs the whole
top-level query. To learn that one patient gained a series, the user pays a full
C-FIND over the archive and loses their expansion, their selection and every
series and instance list they had lazily loaded.

Everything needed to do better already exists — but only *event sources* can
reach it:

- the folder watcher (plan 35) turns an `IndexDelta` into `apply_study_refresh`;
- the change feed (plan 41/43) turns scopes into marks, and — for patients the
  tree does **not** have — into a per-patient `query_studies` in
  `discover_new_patients` (`task_handler/browser.rs:333`), which is already
  nine tenths of what this plan needs;
- plan 45 made every tree result identity-addressed, so a scoped result can land
  in a tree that moved underneath it.

Two gaps follow:

1. **An archive with no feed and no watchable root has no incremental path at
   all.** Every DIMSE archive, every DICOMweb server without the gateway
   extension, and FHIR are in this group — which is nearly all of them (plan 46
   §4.4 spells out why that is the expected case, not a gap to be closed by a
   probe). Their only refresh is ⟳.
2. **Even where a feed exists, a scope naming a patient the tree already has
   only paints a dot** (`apply_change_report`, `browser.rs:1177`). The mark is
   the honest signal that something moved, but the only way to act on it is ⟳ —
   a full sweep to apply a delta the app was *told* about.

Both are the same missing verb: **reload this patient**.

## 2. What already exists — do not rebuild it

| Piece | Where | What it gives us |
| --- | --- | --- |
| Per-patient query, filter and all | `discover_new_patients`, `browser.rs:333` | `StudyQuery { patient_id, patient_name: <tab filter> }` against any backend, on a worker thread, with the empty-`PatientID` guard already written. |
| `apply_study_refresh` | `tree_update.rs:456` | Merge fresh studies for a named set of study UIDs; removes touched studies the archive no longer has, and the patient when its last study goes. |
| `apply_study_reload` | `tree_update.rs:504` | Replace a *loaded* study's series list and the instance lists of series that had them, keeping expansion of survivors. |
| The deep re-read worker | `reread_studies_read_during_scan`, `browser.rs:696` | Exactly the "re-query what was loaded" loop this plan needs, currently driven by `read_during_scan` instead of by a scope. |
| `StudyKey` | `tree_update.rs:65` | Identity addressing for a result that outlives its node's position. |
| `ChangeMarks` | `tree_view.rs:69` | The `&HashSet<String>` plumbing a per-patient *reloading* set can join. |
| `LoadState::Loading` + row spinner | `tree_view.rs:1313` | The in-flight affordance, already drawn at study and series level. |

The new work is: **one merge primitive**, **one scoped worker**, **one menu
entry**, and a per-patient in-flight set. Nothing positional is added — which is
the main reason this plan is small.

## 3. Scope

**In**

- `TreeAction::ReloadPatient`, offered in the patient menu, the ⋮ menu and the
  Actions menu (all three come from `patient_menu`, `tree_view.rs:618`).
- A patient-scoped worker: the study list always, plus — only for studies that
  are currently `Loaded` — their series and the instances of series that were
  loaded.
- `reconcile_scopes` (the primitive plan 46 §4.5 specifies), with the patient
  reload as its first caller.
- A per-patient in-flight set, a row spinner, and a status line that says what
  the reload actually changed.
- A filesystem path that does **not** mean "rescan the whole root" (§4.6).
- `Reload study` as the same machinery narrowed (phase 4).

**Out (deliberately)**

- **Discovering new patients.** A patient-scoped query can only answer about the
  patient it names. New patients arrive from the feed (`discover_new_patients`)
  or from a full query, and that does not change here.
- **Any polling or scheduling.** This action runs when the user asks, or when
  the feed names a visible patient (§4.8). Deciding *when* an archive should be
  re-asked on its own is plan 46's business.
- **Any persistence.** No cache, no cursor, nothing on disk.
- Replacing ⟳. It keeps meaning "re-ask the archive for everything".

## 4. Design

### 4.1 The contract

> **Reloading patient P leaves P's subtree equal to what a fresh full query
> would have produced for P, and leaves every other patient — and every
> positional side-array outside P — untouched.**

This is plan 35's invariant narrowed to one patient, and it is testable the same
way (`delta_matches_requery`, §6).

Two depths, and the boundary between them is a rule, not a heuristic:

- **Shallow, always:** the patient's study list — studies added, studies gone,
  study fields updated. One query.
- **Deep, only for what was already loaded:** for each study whose `load_state`
  is `Loaded`, its series list; and for each series in it whose `load_state` is
  `Loaded`, its instance list.

> **Never load what was not loaded.** A collapsed study stays `NotLoaded` and is
> fetched on expand, as always. The cost of a reload is therefore bounded by
> what the user has already paid for once — and it is the same boundary plan 46
> §4.1 draws for its cache.

### 4.2 Identity, not position

`TreeAction::ReloadPatient { pi }` is positional at the click, like every
`TreeAction`, and is converted to `patient_id` in `tree_actions` **before the
worker starts**. A reload can run for seconds while the tree gains or loses
patients above the row, so a `pi` captured at the click names a different
patient — or none — by the time the result lands. This is plan 45 §3.1's
argument verbatim; the study variant uses `StudyKey` itself.

A patient with an empty `PatientID` cannot be reloaded — the query key would be
meaningless, and `discover_new_patients` already skips exactly this case. The
menu entry is disabled there, with the reason in the hover text.

### 4.3 The worker and its result

The spawn lives beside `discover_new_patients` in `task_handler/browser.rs`,
and the deep half is the existing `reread_studies_read_during_scan` body
factored into a function taking a study set — the same "one shared body, two
drivers" shape plan 43 used for the overview refresh
(`series_overview/worker.rs:207`).

```rust
/// A patient-scoped re-query finished (plan-47). Addressed by `patient_id`,
/// never by position.
PatientReloaded {
    browser_id: u64,
    query_gen: u64,
    patient_id: String,
    /// The study UIDs the tree held for this patient when the reload started.
    /// Union'ed with the result's UIDs to form the reconcile scope, so a study
    /// that has since vanished from the archive is removed rather than left
    /// behind.
    known_studies: Vec<String>,
    /// `Ok(vec![])` is a real answer — the patient is gone, or no longer
    /// matches the filter (§4.5). `Err` is not (§5.1).
    result: Result<Vec<Patient>, BackendError>,
}
```

The handler:

1. resolves the tab by `browser_id`; drops the result if `query_gen` moved or
   `loading_patients` is set — a full query supersedes a scoped one;
2. filters `result` to rows whose `patient_id` matches, so a backend that
   over-answers a wildcard cannot widen the scope;
3. `reconcile_scopes(&mut cursor, &[ChangedScope::patient(id)], fresh)`;
4. re-marks the patient from the reconcile's own result (§4.3.1);
5. kicks the deep half for the studies that survived and were `Loaded`, which
   comes back through the existing `StudyReloaded` path (`browser.rs:797`).

Step 5 runs **after** step 3, not concurrently: re-querying the series of a
study the reconcile just removed is wasted work, and the surviving set is only
known once the merge has run.

#### 4.3.1 What the mark means after a reload

> **A mark means "this node differs from what you last saw" — not "the server
> told us something".**

Today only the feed can set a mark, so the two readings coincide and nothing
forces the distinction. A user-triggered reload breaks the tie, and the mark has
to follow the first reading or the feature becomes invisible: a reload that
brings two new series into a collapsed patient would otherwise reflow the tree
silently and leave nothing to point at but a status line that is gone on the
next click.

So step 4 is **clear, then re-mark from the reconcile's own result** — not just
clear:

| Before the reload | The reconcile found | After the reload |
| --- | --- | --- |
| unmarked | a difference | **marked**, at the deepest node that actually changed, ancestors included |
| unmarked | nothing | unmarked — the patient is confirmed current |
| marked (feed) | a difference | marked, but now at the real coordinates rather than the feed's coarser scope |
| marked (feed) | nothing | **unmarked** — the notification has been answered; either it was collapsed to patient granularity and the detail was already visible, or it no longer applies |

The stale marks are dropped first because they are a claim about a tree state
that no longer exists; the new ones are the reload's own finding. `UpdateOutcome`
(§4.4) is what carries it, so the marking is driven by the merge's result and
not by a second comparison of its own.

Two consequences worth stating rather than discovering:

- **A removal cannot be marked.** The row is gone, and marking its patient would
  say "look inside" at a subtree where there is nothing to see. Removals are
  reported in the status line only (§4.7), which is the one case where the
  transient report is the whole signal.
- **Marks now need a dismiss gesture.** They are currently only cleared
  wholesale — on reconnect, on ⟳, and when a feed reports truncation
  (`navigation.rs:202`, `browser.rs:1186`) — because nothing selective ever
  cleared them before. A reload that sets marks makes "I have seen this"
  something the user needs to be able to say: clear a node's mark when it is
  expanded, and the whole patient's when its last marked descendant has been.
  Phase 1, alongside the marking — a mark that cannot be dismissed stops being a
  signal within an hour of use.

**`folder_changed` is not touched** by any of this: it is a statement about the
whole view ("something exists that this tree cannot show"), and one patient
being current does not retract it.

### 4.4 One new merge primitive

Removals must be limited to the scope that was re-asked — `reconcile_patients`
would delete the entire rest of the tree. This is plan 46 §4.5's
`reconcile_scopes`, and building it here means plan 46 inherits it rather than
the two growing near-duplicates:

```rust
/// Reconcile the tree with `fresh`, but only inside `scopes` — the coordinates
/// something named and a targeted query then re-read. A scope with
/// `study_instance_uid: None` covers the whole patient; with it set, only that
/// study. Nodes outside every scope are untouched.
pub fn reconcile_scopes(
    cursor: &mut TreeCursor<'_>,
    scopes: &[ChangedScope],
    fresh: Vec<Patient>,
) -> UpdateOutcome
```

It is `merge_patients` followed by `reconcile_patients`' removal body with the
`keep` set intersected against the scopes — the three share that body rather
than being copy-paste siblings, exactly as `merge_patients` and
`apply_study_refresh` already do. `apply_study_refresh` stays as it is: the
watcher's delta is study-granular and names studies whose patient it does not
know, which is a different question from "reconcile this patient".

`UpdateOutcome` gains counts (`added`, `removed`) so the status line can report
what happened instead of the user diffing the tree by eye. `structural` stays,
as the flag `search_marks.clear()` keys off.

### 4.5 The filter, and what an empty answer means

Same rule as `discover_new_patients`: the address bar's search applies to the
**active** tab's reload and background tabs query unfiltered. Testing the filter
locally instead would be a second implementation of the archive's own matching,
free to disagree with it.

That makes `Ok(vec![])` ambiguous in one direction only, and the two cases must
read differently:

- no filter → the patient is gone from the archive; the row is removed and the
  status line says so;
- filter active → the patient no longer *matches*; the row is removed, and the
  status line says "no longer matches the search", not "deleted".

`Err` removes nothing (§5.1).

### 4.6 Per backend

| Backend | Reload = | Cost | Notes |
| --- | --- | --- | --- |
| DIMSE | STUDY-level C-FIND with `PatientID` | one query, rows ∝ this patient's studies | The best case in the plan; it is the query the model is built for. |
| DICOMweb | QIDO `/studies?PatientID=…` | one request | Unaffected by the missing paging of plan 45 §1 at this size. |
| FHIR | `ImagingStudy?patient.identifier=…` | one search | Inherits the `Bundle.link[next]` paging bug plan 45 §7 owes; a patient rarely pages, but do not add a second site that ignores it. |
| Filesystem | **not** `query_studies` — see below | index read, or one subtree rescan | `query_studies` runs `scan_and_sync` over the whole root (`backend_impl.rs:104`), so the obvious call is the one thing this action must not do. |

**Filesystem.** A menu entry called *Reload patient* may not quietly cost a
root-wide walk, and it may not quietly return stale index rows either. So the
reload goes through the watcher's downstream (plan 35) instead of through a
query, with one new method on the trait that already owns that downstream:

```rust
/// Paths to reconcile in order to bring one patient up to date, or `None` when
/// the index cannot narrow it.
///
/// `None` means "no narrowing was possible" — never "nothing changed".
fn patient_paths(&self, patient_id: &str) -> Result<Option<Vec<PathBuf>>, BackendError>;
```

Implemented from the index: the distinct parent directories of that patient's
`instances.file_path` rows, collapsed to their shallowest common ancestors, and
`None` when that set degenerates to the root (narrowing achieved nothing). Under
`StoreLayout::PatientStudySeries` — the default since plan 34 — this is exactly
the patient directory, so a *new study subfolder* is found too, because
`sync_paths` on a directory reconciles its whole subtree. Under a flat or
foreign layout it degrades honestly.

Then: `sync_paths(paths)` → `IndexDelta` → `refresh_studies(touched ∪ the
patient's known studies)` → `reconcile_scopes`. No scan, and no new downstream —
this is the watcher's path with a different trigger.

When `patient_paths` returns `None`, do the index-only `refresh_studies` and
**say so**: "Reloaded from the index — press ⟳ to rescan the folder." Silently
promoting a scoped action to a full scan, or silently reporting stale rows as
current, are both worse than one honest sentence.

This composes with plan 46 §4.4.4: once the walk is pruned by directory
timestamps, `patient_paths` becomes a pruned walk of one subtree — the same
mechanism, narrowed twice.

### 4.7 UI

- **Menu:** `Reload patient` as the first entry of `patient_menu`
  (`tree_view.rs:618`), so it reaches the row menu, the ⋮ button and the
  Actions menu at once. Disabled while `loading_patients` (the top-level query
  owns the tree then), while this patient is already reloading, and for an empty
  `PatientID` — each with its reason in the disabled hover text.
- **In flight:** `BrowserTab.reloading_patients: HashSet<String>`, keyed by
  patient ID so it needs no re-keying, joined to `ChangeMarks` and drawn as the
  spinner the tree already uses at study level. Cleared on the result and
  wherever `changed_*` is cleared (`navigation.rs:502`).
- **Afterwards:** the tree marks what the reload brought and drops the marks it
  answered (§4.3.1); the status line reports the counts — `Patient DOE^JANE:
  1 study added, 1 removed` or `Patient DOE^JANE is up to date`. A removal has
  no row left to mark, so for that half the status line is the only signal.
- **From the mark:** a change-marked patient's hover text gains "Reload to bring
  it up to date", which is the whole point of gap 2 in §1.
- **Keyboard (phase 4):** F5 reloads the smallest scope enclosing the selection,
  Ctrl+F5 is ⟳. Only if it does not collide with existing bindings.

### 4.8 Letting the feed drive it

Once the verb exists, plan 43's handler can *use* it for patients the tree
already has, instead of only marking them. Two bounds keep that from turning a
busy archive into a query storm:

- only patients whose node is **expanded** — i.e. what the user is looking at;
- at most **N** (start at 8) per report; beyond that, mark only, exactly as
  today.

Everything else stays marked and waits for the user. This is the last phase on
purpose: the manual action is the feature, the automatic one is a convenience
built on it, and the same call is what plan 46's probes will drive when a probe
returns `Scoped`. One verb, three callers.

## 5. What could go wrong

1. **A failed query read as a deletion.** The single most damaging failure here:
   a timeout would delete a patient's studies from the view. `Err` changes
   nothing, keeps the marks, and reports the error. Only `Ok` is evidence of
   absence. Needs an explicit test.
2. **A filtered answer read as a deletion.** §4.5 — the row does go, because
   that is what the view is, but the wording distinguishes the two and the next
   unfiltered query brings it back.
3. **Position captured before the worker ran.** Addressed by `patient_id` /
   `StudyKey` only (§4.2). No `pi` crosses a thread boundary.
4. **Racing the top-level query.** Guarded twice: the action is disabled while
   `loading_patients`, and a result landing under a bumped `query_gen` or during
   a rebuild is dropped.
5. **Duplicate patient IDs.** The tree can hold two rows with the same
   `patient_id` (`StudyKey::resolve` documents why), and `merge_patients`
   resolves to the *first*. A reload must follow the same rule so the merge and
   the removal agree — reloading the first row with that ID — and the test suite
   must pin it rather than leaving it to whichever loop is read first.
6. **A filesystem reload that pretends.** §4.6: either the subtree is really
   rescanned, or the status line says the index was only re-read.
7. **Deep half cost.** Bounded by what was already loaded (§4.1). The worst case
   is a patient with several fully expanded large studies — the same work the
   user already waited for once, and it is cancellable by closing the tab in the
   same way every other worker is.

## 6. Testing

Unit, machine-independent, in `tree_update.rs`'s existing style:

- `reconcile_scopes`, patient scope: studies added, removed and field-updated
  inside the patient; a sibling patient's rows, expansion, selection and loaded
  series untouched.
- `reconcile_scopes`, study scope: behaves as `apply_study_refresh` does today
  (the shared-body regression guard).
- **Equal to a requery**: reload a patient with the data a full query would
  return, and assert the tree equals the one a rebuild produces — the
  `delta_matches_requery` sibling that keeps plan 35 honest.
- Expansion, selection and loaded series *inside* the reloaded patient survive
  when its study set is unchanged.
- A patient whose studies all vanished is removed, and the selection falls back
  rather than jumping to a neighbour.
- `Err` leaves the tree and the change marks exactly as they were.
- A result under a stale `query_gen` is discarded.
- Two rows with the same `patient_id`: the reload targets the first and the
  removal loop agrees with it.
- Empty `PatientID`: no action offered, no query issued.
- Marking (§4.3.1), one test per row of the table: an unmarked patient that
  reloads with a new study comes back marked at that study; an unmarked patient
  that reloads to nothing stays unmarked; a feed-marked patient that reloads to
  nothing comes back unmarked; a removal marks nothing and is reported only in
  the outcome counts.
- Filesystem `patient_paths`: `PatientStudySeries` layout yields the patient
  directory; a flat root yields `None`; a patient with no indexed file yields
  `None`. (The layout case is a fixture tree, not a clinical dataset.)

GUI checklist for the manual pass (per `.claude/skills/verify`): reload a
patient with a study added behind the app's back on a DIMSE connection; reload
while a study under it is expanded and confirm the expansion and the instance
list survive; reload a patient deleted from the archive; pull the network and
reload (nothing must disappear); reload on a filesystem connection with a new
series copied into the patient folder.

## 7. Phases

1. **`reconcile_scopes` + shallow reload.** The primitive, the action, the
   worker, the in-flight set, the status report, and the mark semantics of
   §4.3.1 including the dismiss gesture. Remote backends via `query_studies`;
   the filesystem via the index-only `refresh_studies` path, with the honest
   status line. *This alone closes gap 1 for every backend.*
2. **Deep half.** Factor `reread_studies_read_during_scan` into a scope-driven
   body and reuse the `StudyReloaded` path.
3. **Filesystem `patient_paths` + `sync_paths`.** What makes a filesystem reload
   see new files without a root-wide walk.
4. **`Reload study`** and the F5 binding — the same machinery narrowed.
5. **Feed-driven reload** for visible marked patients, bounded (§4.8). Closes
   gap 2.

Phase 1 is the feature: one menu entry, one query, one merge, no new persistent
state, and nothing positional added to the tree.
