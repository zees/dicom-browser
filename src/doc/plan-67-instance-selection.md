# Plan 67 — Instance selection: pick, search, send

Status: **phases 1–3 and 5 implemented** (§3, §4, §5, §7, with the
deviations noted in §3.7, §4.7, §5.5 and §7.1); phase 4 proposed.

Users want to send part of a scope, not all of it: a few instances from one or
more series, or the hits of a search. Today Trans-Move acts on exactly one tree
node (patient, study, series or instance), and search only highlights rows in
the tree. This plan adds a **selection tab**: a checkbox tree over a scope. It
opens from the tree's context menu, or from the search panel with the hits
already checked. The checked set then goes to Trans-Move, Zip or Anonymize.

The plan has phases. Phase 1 fixes a transport bug that exists today and must
land first: without it, a selection would be widened again when it is sent.

| Phase | Delivers | Depends on |
|---|---|---|
| 1 | Push transports send exactly the instances in the spec | — |
| 2 | *Select instances…* tab (query only, no download) → Trans-Move / Zip / Anonymize | 1 |
| 3 | Search panel *Show results* → the same tab, seeded from the hits | 2 |
| 4 | User-chosen extra instance-level return keys for search and the tab | 2 (3 for search) |
| 5 | Optional: Ctrl/Shift-click multi-select in the main tree | 2 |

---

## 1. Current state

### 1.1 Trans-Move spec

`TransMoveSpec` (`backend/trans_move.rs`) is studies → series → instances. Two
conventions carry meaning:

- `TransMoveStudy.series` **empty = "query and send every series"**.
- `TransMoveSeries.instances` **empty = "query and send every instance"**.

`build_trans_move_spec` (`app/trans_move.rs`) fills the lists from whatever the
browser has already loaded. For a series node whose instances are loaded, the
spec lists all of them explicitly, so "the whole series" and "these 200
instances" look the same.

### 1.2 Transports

| Transport | Instance subset | Series subset | Where |
|---|---|---|---|
| Direct (retrieve + store) | honoured | honoured | `trans_move_worker.rs` ~L302–370 |
| C-MOVE Push | **ignored**: always one SERIES-level move per series (`sop_uid: None`) | honoured | `run_cmove_push` ~L567 |
| SEND-RS Push | **widened**: one instance → instance; ≥2 instances → whole series | **widened**: ≥2 series → whole study | `SendRsTarget::for_study` ~L831 |

**Existing bug (G1):** Trans-Move on a *single instance* with C-MOVE Push sends
the whole series. `TransMoveDialog` doesn't restrict push modes by scope.

`DimseBackend::do_cmove_push` (`dimse/cmove.rs` ~L647) already builds an
IMAGE-level identifier when `CMovePushScope.sop_uid` is set. The worker simply
never sets it. The retrieval path has `plan_move_units`, which decides SERIES
vs. IMAGE level from `NumberOfSeriesRelatedInstances`. It also falls back to a
SERIES move when the archive refused IMAGE level
(`image_level_move_unsupported`) and then **drops the extra instances on
arrival**. A push can't drop anything, because the external receiver gets
whatever is moved. So that fallback must never be used for push.

### 1.3 Scope tree

`ScopeTree` (`ui/scope_tree.rs`) is the tri-state checkbox tree shared by
*Create Zip file…* and *Anonymize…*. Its instance `checked` flags are the
source of truth, keyed by UIDs, and it covers one patient.
`prepare_scope_fetch` (`app/tree_actions/scope_open.rs`) seeds it and starts
`run_scope_fetch`. That worker **always** downloads every discovered instance
into a temp folder. `for_each_selected` only visits instances that are checked
*and* downloaded.

### 1.4 Search

`app/search.rs`: a substring match over tag, name and value of the attributes
the query returned, scoped to one patient (or a node below it). Results are
`SearchMarks`, which are positional `(pi, si, ri, ii)` sets with every ancestor
of a hit marked. `search_match_targets` reduces them to the most specific hit
per branch. The match reason (which attribute) isn't recorded.

### 1.5 Main tree selection

`TreeSelection` is a single positional path. There's no Ctrl/Shift handling, and
about 70 sites in `src/app` read `.selection`.

---

## 2. Decisions

**D1. One selection component.** "Pick instances" and "search, then pick" are
the same tab, seeded differently. It is built on `ScopeTree`, not a second
checkbox tree.

**D2. Selection is query-only.** The tab never downloads. Pushing data through
the browser's temp folder only to choose what to send defeats C-MOVE/SEND-RS
push. Zip and Anonymize still download, but only the checked instances, after
the user hands the selection over (§5.4).

**D3. Make "all" vs. "these" explicit in the spec.** Replace the empty-means-all
convention with types. With selections, a series where the user unticked
everything becomes possible. Under the old convention that series would mean
"send everything".

**D4. A push never widens.** If a transport can't deliver exactly the subset,
the transfer fails with a clear message *before anything is moved*, or the
dialog disables that transport and says why. It never quietly sends more.

**D5. UIDs across frames.** The tab, its seeds and the search snapshot hold
study/series/SOP UIDs. Positions are only used within the frame the tab is
opened in (`CLAUDE.md` *Viewer tabs are addressed … by `TabId`* applies in
spirit).

**D6. One patient per tab (v1).** It matches `ScopeTree` and search. Selecting
across patients is a follow-up (§9).

---

## 3. Phase 1 — Exact subsets in every transport

### 3.1 Spec types (`backend/trans_move.rs`)

```rust
pub enum SeriesInstances {
    /// The whole series. `known` is what the browser had loaded (may be
    /// empty); Direct uses it to skip a query, push ignores it.
    All { known: Vec<TransMoveInstance> },
    /// Exactly these. Never empty: a series with nothing chosen is left out.
    Only(Vec<TransMoveInstance>),
}

pub enum StudySeries {
    All,
    Only(Vec<TransMoveSeries>),   // never empty
}
```

`TransMoveSeries.instances: SeriesInstances`, `TransMoveStudy.series:
StudySeries`. Provide constructors that drop empty `Only` entries (and a study
whose `Only` list ends up empty), so the "never empty" rule lives in one place.

Update every producer:
- `build_trans_move_spec`: a node-level scope is `All` at its level and below,
  with `known` filled from loaded instances. The instance case is
  `Only(vec![inst])`.
- the download path (`open_for_download` callers);
- `series_to_spec` in the worker.

`LocalFiles` (local-file Trans-Move) keeps its own types and is unaffected.

### 3.2 Direct

Behaviour is unchanged: `All` with empty `known` queries; `All { known }` and
`Only` use the list.

### 3.3 C-MOVE Push

Plan per series:
- `All` → one SERIES-level move (as today).
- `Only(list)` → IMAGE-level moves with `CMovePushScope.sop_uid` set, one per
  instance. Optimisation: if `list.len()` equals the archive's
  `NumberOfSeriesRelatedInstances` for the series, promote it to a single SERIES
  move. Pull this decision out of `plan_move_units` into a pure function shared
  by both paths, **without** its IMAGE-unsupported → SERIES fallback for push.
- If the backend already knows IMAGE level is refused
  (`skips_image_level_move()`), fail the series up front with "the archive does
  not support instance-level C-MOVE; select whole series or use Direct". The
  same applies if the first IMAGE-level push comes back refused
  (0xA900/0xC000-class status): stop the series and log it; don't retry at
  SERIES level.

Expose `skips_image_level_move` (or a `supports_instance_push()` query) on
`CMovePushCapable` so the dialog can disable C-MOVE Push for a spec that
contains `Only` series (D4).

Progress: one move per instance makes `ServerPushProgress` per-instance noise.
Add the moves up under the series label (`k / n instances`).

*Open question O1:* C-MOVE allows a list of SOP Instance UIDs in one IMAGE-level
identifier (PS3.4 C.4.2.2.1). That means one move per series instead of one
per instance. Not every SCP handles it. If we use it, add a per-connection
toggle that defaults off, and keep one move per instance as the fallback.

### 3.4 SEND-RS Push

Replace `SendRsTarget::for_study` with `SendRsTarget::plan(&TransMoveStudy) ->
Vec<SendRsTarget>`:
- `StudySeries::All` → `Study`.
- `Only(series)` → per series: `All` → `Series`; `Only(insts)` → one `Instance`
  target each.

Each target is one transaction. Today's loop posts and then polls each one in
turn (sleeping 2–30 s per poll), so 200 instance targets would take minutes.
Change it to **post all targets of a study first, then poll the pending set**
round-robin with one shared sleep. Summing the `completed/failed/remaining`
counts gives the dialog one progress line per series.

*Open question O2:* whether the servers in use accept a multi-value
`SOPInstanceUID` filter (UID-list matching as in QIDO-RS, comma-separated).
That would allow one transaction per series. Test it against a real server
before relying on it; per-instance targets stay the fallback.

### 3.5 Dialog

`TransMoveDialog` shows what the spec contains before sending: per series
"all" or "k of n instances". It also disables push transports that can't honour
the spec, with the reason on hover (D4).

### 3.6 Tests (automated)

- Spec constructors: an empty `Only` series is dropped; a study whose series
  are all dropped is dropped.
- `SendRsTarget::plan`: study all / series all / instance subsets / mixed;
  update the existing `for_study` tests (~L1084–1134).
- The shared move planner: subset < count → IMAGE units; subset == count →
  SERIES; unknown count → IMAGE; push mode never falls back to SERIES.
- `build_trans_move_spec`: an instance node gives `Only([..])`, a series node
  gives `All { known }`.

### 3.7 As implemented

- **No constructors that reject empty lists.** With "all" and "these" as
  separate variants, an empty `Only` already means *nothing*. Every transport
  treats it that way (tested), so there's nothing a constructor would protect.
  `TransMoveSpec::has_instance_subset` and `scope_summary` are the helpers the
  dialog uses.
- **No SERIES promotion for a complete `Only` list.** Producers mark a full
  series as `All` (`build_trans_move_spec` today, the phase 2 tab's
  `to_trans_move_spec` later), so promotion would only save moves for a
  spec nothing builds. It would also need a count query per series.
  `plan_move_units` is untouched.
- **Detecting an IMAGE-level push the archive ignores.** A move that ends
  without error but reported no sub-operations in any response marks the
  archive as not serving IMAGE level for the rest of the transfer. The
  remaining selected instances are reported as not sent (`run_cmove_push`).
  The connection's `image_level_move_unsupported` flag (set by retrievals,
  read through `CMovePushCapable::supports_instance_push`) is not set from a
  push: an archive that leaves out the counters would trip it wrongly.
- **Instance moves run one after another**, one association each. O1 (UID-list
  moves) or parallel moves can come later.
- **SEND-RS window:** at most `SEND_RS_MAX_IN_FLIGHT` = 8 open transactions.
  Polling waits for the shortest `Retry-After` among them, and cancel is
  checked every 200 ms while waiting. The dialog updates a label's progress
  line in place even when it isn't the last log line.

---

## 4. Phase 2 — The selection tab

### 4.1 Query-only scope fetch

`run_scope_fetch` gets a `FetchMode { QueryAndRetrieve, QueryOnly }`. In
`QueryOnly` it starts no retrieval pool and sends `RetrieveDone` right after
`QueryDone`. `ScopeTree` gets a matching flag so that, when nothing is
downloaded:
- instance rows aren't dimmed as "not yet retrieved";
- `for_each_checked` visits checked instances whether or not they were
  downloaded (`for_each_selected` stays as it is for Zip and Anonymize).

### 4.2 Tab

`TabContent::Selection { viewer: Box<SelectionTab> }`, beside `CreateZip`. It
needs a label, context label, close handling (cancel the query), and no
workspace restore (per the workspaces memory, v1 restores only image/RT kinds).

`SelectionTab` holds:
- the `ScopeTree` (salt `"select"`), its query receiver and cancel flag;
- the **source backend `Arc`** it was opened with, plus the browser tab's
  `browser_id` for labels. Actions use this backend even if the browser tab
  has since switched connection: the user selected from *that* source.

Header: patient, scope, "k instances in m series selected", and a spinner while
querying.

### 4.3 Selecting comfortably

`ScopeTree` today has only one checkbox per row. Large series need more:
- **Shift-click** on an instance checkbox sets every instance between it and the
  last clicked one in the same series to the clicked value. The anchor is kept
  per series, by SOP UID.
- Per-series context menu: *Check all*, *Check none*, *Invert*.
- Instance rows show InstanceNumber, a short SOP class name (CT / RTDOSE /
  RTSTRUCT / …, from `dicomhelper` SOP-class utilities) and the UID tail. Phase
  4 adds extra columns.
- Rows stay in archive answer order. Sorting by InstanceNumber is display-only
  and must not change the stored order: `seed_*` and `apply_msg` dedupe by UID,
  and render indices feed the egui ids.

These go into `ScopeTree`, so Zip and Anonymize get them as well.

### 4.4 Actions

Enabled once `query_done()` is true, which avoids sending a series that is
still filling as if it were complete:

- **Trans-Move…** builds a `TransMoveSpec` from the tree and opens
  `TransMoveDialog::open_for` with `TransMoveSource::Backend(tab.backend)`.
  For each series: all instances checked → `All { known }`; some checked →
  `Only`; none checked → left out. For each study: all series fully checked
  → `StudySeries::All`, otherwise `Only`. Pure function on `ScopeTree`
  (`to_trans_move_spec`), unit-tested.
- **Create Zip…** / **Anonymize…** open the existing tabs with a new
  `ScopeSpec::Instances(checked)`. The checked set is passed as UIDs and
  `prepare_scope_fetch` gets a variant that takes UIDs instead of tree indices.
  Only the chosen instances are downloaded.

### 4.5 Entry point

Add *Select instances…* to the tree context menu on patient, study and series
(`tree_view.rs`, next to *Trans-Move…* / *Create Zip file…*), as a new
`TreeAction::OpenSelection { pi, si, ri }` → `tree_actions/`. Seeding reuses
`prepare_scope_fetch` with `FetchMode::QueryOnly`. Everything starts checked,
as in the Zip tab.

### 4.6 Tests (automated)

- `ScopeTree::to_trans_move_spec`: full / partial / empty series, full / partial
  study, the study level when every series is fully checked.
- Shift-range logic as a pure function over a series' instance flags.
- `run_scope_fetch` in `QueryOnly` against a stub backend: no
  `get_instance_files` calls; `QueryDone` then `RetrieveDone`.

### 4.7 As implemented

- **`FetchMode` carries the temp folder.** `FetchMode::QueryAndRetrieve(guard)`
  / `QueryOnly` live in `app/scope_fetch_worker.rs`; a query-only fetch gets
  no temp folder at all. `scope_open.rs` is split into `seed_scope` (tree +
  labels + `ScopeSpec` from tree indices), `start_scope_fetch` (temp folder +
  retrieving worker) and `spawn_scope_fetch` (the thread).
- **Backend and browser id sit on `TabContent::Selection`**, not inside
  `SelectionTab`, the same way `Anonymize` holds them.
- **No `for_each_checked`.** The two hand-overs read the tree directly:
  `ScopeTree::to_trans_move_spec` and `ScopeTree::checked_subset` (a new
  tree of only the checked instances plus `ScopeSpec::Instances` for them —
  the existing UID scope, so no new `ScopeSpec` variant was needed).
- **"All" needs a complete list, not just full checkboxes.** A series is
  `All` only when its IMAGE-level query answered (`SeriesNode.listed`); a
  study is `All` only when its SERIES-level query answered
  (`StudyNode.whole`). So a selection opened on one series is never sent as
  the whole study, and a series whose instance query failed is left out
  rather than sent whole.
- **Anonymize from a selection** opens with a new `ScopeLevel::Selection`
  (between Series and Study): its warnings say "only in this selection", and
  widening to the study or patient is offered.
- **Instance rows** show the class via `backend::modality_from_sop_class_uid`
  (CT / RTDOSE / …); the full SOP and class UIDs are on hover. They are shown
  by InstanceNumber (unparsable last); Shift-click ranges follow that shown
  order, and the anchor is kept per series by SOP UID.
- The spec's series label is `[modality] description`; the scope tree has no
  series number.

---

## 5. Phase 3 — Search results open the selection tab

### 5.1 Record why a node matched

`finalize_search` already walks every node. Record the **first matching
attribute** per marked node (`tag`, `name`, a shortened `value`) in
`SearchMarks` (a map next to the sets, keyed the same way). This adds no extra
query cost.

### 5.2 *Show results* button

The search panel (`QueryAttributesSearch`, `structure_view.rs`) gets *Show
results (n)* when `search_marks.active` and there is at least one target.
Pressing it **snapshots the hits to UIDs in the same frame** (D5) and opens a
`SelectionTab` seeded without a worker. Search has already loaded every series
in its scope, so the browser model has everything: `query_done = true` from
the start.

### 5.3 What is in the tree, and what is checked

Seed from `search_match_targets` (the most specific hit per branch):
- **Instance hit:** its series appears with **all** instances. The hits are
  checked and the rest unchecked, so the user sees "3 of 200" and can add
  neighbours.
- **Series hit** (the series' own attributes matched): the series appears,
  fully checked.
- **Study hit** with no deeper hit: the study and all its series, fully checked.
- **Patient hit** with no deeper hit: the whole scope, fully checked. Rare and
  coarse, but consistent.
- Series and studies with no hit are **not** shown. The tab is a result list,
  not the whole scope again.

Matched rows show the reason from §5.1 as a dimmed suffix
(`ContentDate = 20260312`), with the full value on hover. `ScopeTree` gets an
optional `note: Option<String>` on study, series and instance nodes.

The tab label is `Results: "<needle>"`.

### 5.4 Tests (automated)

- Seeding from a hand-built `SearchMarks` + patient model: instance hit →
  series present, only that instance checked; series hit → all checked;
  untouched series absent.
- Snapshot by UID: open, then remove a study from the model; the tab is
  unaffected.

### 5.5 As implemented

- **Reasons** live in `SearchMarks::reasons`, one map keyed by `MarkKey =
  (pi, Option<si>, Option<ri>, Option<ii>)`, only for nodes whose *own*
  attributes matched. `SearchMarks::needle` keeps the searched text, since
  the field may be edited after the search.
- **`search_match_targets` is a free function** (`app/search.rs`) over
  `(&[Patient], &SearchMarks)`, shared by F3 stepping, the button's count and
  the results tree.
- **The tree is built by `results_tree`** (`app/search_results.rs`), a pure
  function, and opened with `SelectionTab::search_results` (no worker; the
  tree is marked finished). The opener is `open_search_results` in
  `tree_actions/selection_actions.rs`.
- **Hits stay inside the search scope.** A study or patient hit covers only
  the series (or, in an instance scope, the instance) the search was scoped
  to — the coarse hits are expanded over the scope, not the whole study.
- **"All" needs the model to be complete**, as in §4.7: a shown series is
  `listed` only when its `load_state` is `Loaded`; a study is `whole` only
  for a study/patient hit with no series scope and a loaded series list. A
  results tree with some of a study's series is therefore never sent as the
  whole study.
- Notes are on patient, study, series and instance rows (`ScopeTree::set_*_note`,
  `RowNote`); text `Name = value` (value cut at 40 chars), hover tag, name and
  full value. Series with hits among their instances start expanded.
- The button reads *Show results (n)*, `n` = number of navigation targets; it
  is hidden while a search runs.

---

## 6. Phase 4 — Extra instance-level return keys

Outline only; it gets its own detailed section or plan once phases 1–3 have
landed.

- **Settings, per connection:** a list of extra instance-level tags, chosen with
  `AttributeLookupDialog` in picker mode (`picker_id`). Per connection because
  archives differ in which optional keys they support.
- **Query:** when the list isn't empty, the search and the selection tab's query
  use `query_instances_with_keys` (plan-57). It is currently gated on the RT
  metadata-query setting, which needs to become *"the RT setting or a
  non-empty extra-key list"*. The answers' extra attributes are merged into
  `Instance.attributes` (shown in Query Attributes and searchable). For the
  tab, `InstanceSeed` gains `extra: Vec<DicomAttribute>` and each key becomes a
  column.
- **Already loaded series:** search skips them today, so with extra keys it has
  to query them again or they can never match. That costs one query per series
  in scope; show it in the progress count.
- **Caching:** answers with extra keys must not replace the cached default
  answers in the caching backend or archive-tree cache, or be mistaken for
  them. Either add the key set to the cache key or don't cache these answers.
- **Missing values:** distinguish "the archive did not return this key" (the
  element is absent or empty in **every** answer of the series) from a real
  empty value, and show "not returned by archive" for the key.
- **Filesystem backend:** `query_instances_with_keys` returns `Ok(None)` and the
  index has fixed columns (`filesystem/db/schema.rs`). Follow-up: read headers
  on demand, stopping before PixelData.
- **Out of scope here:** *matching* keys (server-side filtering). If added
  later, results must be re-checked on the client, because archives may ignore
  unsupported filters.

---

## 7. Phase 5 (optional) — Multi-select in the main tree

Only if users still want it once the tab exists:
- A separate `multi: Vec<(study_uid, series_uid, sop_uid)>` next to
  `TreeSelection`. `TreeSelection` remains the focused node for every existing
  consumer.
- Ctrl-click toggles an instance. Shift-click selects a range **within one
  series only**. Selection is dropped on tree reload and query-generation
  change.
- With a non-empty set, the context menu offers *Select instances (n)…*. It
  opens the phase 2 tab with exactly those checked, so confirming and sending
  always go through the same path.

### 7.1 As implemented

- **`MultiSelection`** (`ui/tree_view.rs`, field `BrowserTab::multi_selection`)
  holds the picks as SOP UID → (study UID, series UID) plus a Shift
  **anchor** (the last instance clicked without Shift). The click logic is
  the pure `MultiSelection::click`; `resolve` maps the picks back to
  positions in the frame the tab is opened.
- **Clicks:** a plain click on an instance empties the set and moves the
  anchor; Ctrl (Cmd) toggles one instance, and the first Ctrl-click also
  keeps the instance clicked before it (click A, Ctrl-click B → both).
  Shift replaces the set with the range anchor → clicked; Ctrl+Shift adds
  the range. With the anchor in another series, Shift picks only the
  clicked instance. A plain click on a patient, study or series row, and
  Escape over the tree, empty the set.
- **One patient:** a pick in another patient starts a new set (D6).
- **Dropped** wherever the tree is rebuilt (`TreeViewState::from_patients`
  sites: new query, connect-without-query, patient list result, patient
  reload rebuild). In-place merges keep it: picks are UIDs, and a pick whose
  instance is gone is left out when the tab opens.
- **Menu:** *Select instances (n)…* heads the **instance** menu (row,
  ⋮ button and the *Actions* menu) while the set is non-empty. Patient,
  study and series menus don't offer it.
- **The tree** is `picked_tree` (`app/search_results.rs`), sharing
  `seed_rows` with `results_tree`: each pick's series is shown whole with
  only the picks checked; a study is never `whole`. Opened by
  `handle_open_multi_selection` as `SelectionTab::picked` (no worker).

---

## 8. Manual test checklist (GUI, user)

Phase 1
1. DIMSE source with C-MOVE Push: Trans-Move on one instance of a large CT
   series → the receiver gets **one** instance. Before this change it got the
   whole series.
2. Same on an archive that refuses IMAGE-level C-MOVE → clear error and nothing
   sent; C-MOVE Push disabled with a reason once the refusal is known.
3. DICOMweb source with SEND-RS: one study with 2 of 4 series (via phase 2) →
   only those 2 arrive. One series with 3 instances → only 3 arrive, and the
   progress line counts 3.
4. Direct: unchanged for patient, study, series and instance scopes.

Phase 2
5. *Select instances…* on a series → tree fills, nothing is downloaded (no temp
   folder growth, no C-GET/C-MOVE in the log).
6. Shift-click a range of 20 instances, untick them, Trans-Move → the dialog
   shows "n−20 of n"; the receiver gets exactly those.
7. Untick an entire series in a study scope → it's absent from the dialog and
   not sent.
8. Create Zip from the selection → the zip contains only the checked instances,
   and only those were downloaded.
9. Close the tab mid-query → the query stops, no errors.

Phase 3
10. Search a value that occurs in a few instances (e.g. an RT plan label) →
    *Show results* → only the matching series appear, the hits are checked, the
    reason is shown next to each.
11. Collapse or reload the main tree after opening results → the results tab is
    unaffected.
12. Trans-Move from results → exactly the checked instances arrive.

Phase 5
13. Click an instance, Ctrl-click two more (one in another series) → all
    three highlighted; right-click one → *Select instances (3)…* opens a tab
    with exactly those checked, their series shown whole.
14. Click instance 5, Shift-click instance 15 of the same series → 11
    highlighted; Ctrl+Shift-click a range further down → added. Shift-click
    in another series → only that instance.
15. Ctrl-click an instance of another patient → the set restarts there.
16. Plain click on a series row, or Escape over the tree → highlights gone.
    Re-run the query → highlights gone.

---

## 9. Follow-ups and open questions

- **O1** C-MOVE IMAGE level with a UID list (§3.3).
- **O2** SEND-RS multi-value SOP filter (§3.4).
- **O3** Selecting across patients: `ScopeTree` and search are single-patient.
  Needs a patient level in the tree and multi-patient search, which is
  expensive client-side; phase 4 matching keys would make it practical.
- **O4** Saving a selection as a Key Object Selection document (DICOM-native,
  can be sent along). Needs KOS *writing*; only viewing exists
  (`kos_worker.rs`).
- **O5** Selection from local files (`TransMoveSource::LocalFiles`): not
  covered; the local-files view has its own scope model.
