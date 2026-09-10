# Plan 39 — Patient Overview Tab (Series + RT Bundles move to the Viewer)

## Goal

Move "Series Overview" and "RT Bundles" out of the Structure View panel and into the
Viewer, as one combined, pinned-first tab per patient — Series Overview on the left,
RT Bundles on the right of a resizable split.

## Why this is needed

Both views currently live in the Structure View panel as `StructureViewContent`
variants (`QueryAttributes`, `RtBundles`, `SeriesOverview`), each backed by a
**singleton** `Option` on `BrowserTab`: `rt_bundle_state` and `series_overview_state`.
One of each exists at a time, full stop — triggering either for a second patient
overwrites the state of the first (dropped textures, cancelled queries, blanked
panel). This is not a regression; it's inherent to the design and has been since
plan-31/plan-37. It became more visible after 8aed1bb ("harmonize Series Overview and
RT Bundles"), which unified the two into one shared-chrome panel.

The Viewer already solves this class of problem for every other tab type: `TabGroup`,
`derive_groups()` and the patient tab strip (plan-21) give it real per-patient,
multi-tab grouping with no singleton anywhere. That's the right home.

## Decisions (agreed up front)

| Question | Decision |
|---|---|
| Home | The Viewer, as a new `TabContent` variant — not the Structure View panel. |
| Combination | **One tab**, split pane: Series Overview left, RT Bundles right, resizable divider (first try, per your instruction). |
| Pinning | Always the first/leftmost tab within its patient's group. Implemented as a **display-order** rule (sorted when building `ViewerGroup.tabs`), never a storage reorder of `instance_tabs`. |
| Trigger | Unchanged: the tree's "Series Overview" / "View RT Data" context-menu entries, plus the two patient-row shortcut buttons just added (🖼 / 📦). Both open-or-focus the one combined tab and populate their own half. |
| Study scope | A Study-node request **re-scopes the patient's existing pinned tab** (no second tab) — same "same_scope reuses state" behavior as today, replayed through Rescan. |
| Structure View panel | Left as-is (`QueryAttributes` only). Not touched by this plan. |
| Addressing | State moves from `pi`/`si` (indices into one connection tab's tree snapshot) to `TabGroup` + `Arc<dyn DicomBackend>`, resolved once at open time — same pattern `Anonymize`/`Delete`/`MlcLeaves` tabs already use. |
| Sort | **One shared sort control** (mode + direction) governs both sides at once — no independently-sorted panes. Each side keeps its own *filters* (image-only, group-by-study, grid/list), since those are type-specific. |
| Relationship-aligned rows | Out of scope here — see "Future: linked layout" below. This plan ships plain, independently-filtered but jointly-sorted columns. |

## Current architecture (for context)

- **Structure View** (`src/app/app_ui/browser_body.rs`, `src/app/tabs/structure_tab_strip.rs`,
  `src/ui/structure_view.rs`) is a fixed middle panel. Its "tabs" aren't a `Vec` the
  user grows — each of the 3 `StructureViewContent` variants exists only while its
  backing `Option` field on `BrowserTab` is `Some`; closing one (✕) discards that
  state outright.
- **The Viewer** (`src/app/types.rs`, `src/app/tabs/patient_tab_strip.rs`,
  `src/app/app_ui/viewer_area.rs`) is the opposite: `instance_tabs: Vec<ViewerTab>` is
  flat and grows freely. `derive_groups()` partitions it into `ViewerGroup`s by
  `TabGroup::Patient` identity (PatientID + PatientName), in order of first
  appearance, with "Misc." last. A patient tab strip sits on top; the instance tab
  strip below is filtered to the active group.
- **Critical constraint:** `instance_tabs` is append-only *in practice*. Dozens of
  background workers (`dose_worker`, `kos_worker`, `reg_worker`, `rtstruct_worker`,
  `rtplan_worker`, …) carry a raw `tab_idx: usize` over their `mpsc::Sender<TaskResult>`
  and the task handler indexes `instance_tabs[tab_idx]` directly on reply. Inserting a
  new tab anywhere but the end would silently misroute an in-flight worker's result to
  the wrong tab. **"Leftmost" therefore has to be a display-order rule inside
  `derive_groups`/`ViewerGroup.tabs`, not an insert into `instance_tabs`.**
- Both views' triggers (`start_rt_bundles`, `start_series_overview` in
  `src/app/tree_actions/{rt_bundles,series_overview}.rs`) already resolve their scope
  to backend-agnostic terms before spawning a worker — `Arc<dyn DicomBackend>`,
  `Vec<StudyScope>` / study UIDs. The `pi`/`si` fields on `RtBundleState` /
  `SeriesOverviewState` are used only for "is this the same scope" comparisons and to
  rebuild a `TabGroup` when a bundle card opens a viewer tab
  (`self.patient_group(pi)`). That second use is the one that needs to change.

## Design

### 1. A new `TabContent::PatientOverview` variant

```rust
PatientOverview {
    series: SeriesOverviewState,   // as today, minus the `pi` field
    rt_bundles: RtBundleState,     // as today, minus the `pi`/`si` fields
    backend: Arc<dyn DicomBackend>,        // captured at open time, like Anonymize/Delete
    connection: ConnectionConfig,          // whatever Rescan needs to replay the query
    series_queue: Option<Arc<ThumbQueue>>,
    series_cancel: Option<QueryCancel>,
    series_pool_id: u64,
    series_textures: ThumbTextureCache,
    rt_bundle_textures: ThumbTextureCache,
    split: f32,                            // remembered divider position
}
```

`ViewerTab::group` (already a field, separate from `content`) is the tab's identity —
the variant doesn't need its own copy of `PatientTag`. Everything that today lives on
`BrowserTab` as one of the singleton fields (`rt_bundle_state`, `rt_bundle_generation`,
`rt_bundle_textures`, `series_overview_state`, `series_overview_queue`,
`series_overview_cancel`, `series_overview_generation`, `series_overview_pool_id`,
`series_overview_textures`) moves into this variant, one instance per patient tab —
exactly how `Mpr` already owns its own `Box<MprViewer>`, `loading`, frame counters, etc.
N patients can then run independent series/RT queries with zero cross-talk.

### 2. Open-or-focus, not "set the singleton"

`TreeAction::ViewSeriesOverview{pi,si}` and `ViewRtData{pi,si,ignore_cache}` currently
write straight into `browser_tabs[bi].series_overview_state`/`rt_bundle_state`. They
instead call one shared function that:

1. Resolves `TabGroup` for `pi` via the existing `self.patient_group(pi)`.
2. Scans `instance_tabs` for an existing `PatientOverview` tab whose
   `t.group.same_tab(&group)` — the same scan-and-focus shape already used for
   Attribute-tab dedup (`tree_actions/mod.rs:894-902`), keyed by group identity
   instead of `sop_uid`.
3. Found → focus it (`self.active_tab = idx`) and re-run *only the requested half's*
   query into it, reusing the current same-scope-keeps-old-rows logic. Triggering
   "Series Overview" must never blank a bundle result already sitting in the RT half,
   and vice versa.
4. Not found → push a new `ViewerTab { group, content: TabContent::PatientOverview{..} }`
   to the end of `instance_tabs` (append-only — preserves every in-flight `tab_idx`)
   and focus it.

Because dedup guarantees at most one `PatientOverview` tab per patient, "the pinned
tab" and "the only tab of that kind" are the same tab — no ambiguity about which one
to pin.

### 3. Pinning: sort, don't insert

In `derive_groups` (`src/app/tabs/patient_tab_strip.rs`), after partitioning a group's
`tabs`, stable-sort so any index whose `content` is `PatientOverview` comes first.
Everything else keeps today's insertion order. This is purely a presentation-time
reorder of `ViewerGroup.tabs` (a `Vec<usize>` of indices) — `instance_tabs` itself, and
every `tab_idx` a worker is holding, never moves.

### 4. The combined split-pane body

A new top-level renderer (e.g. `ui::patient_overview::show_patient_overview`) reuses
the shared chrome `overview_common.rs` already built in 8aed1bb (card/list geometry,
`show_view_controls`) for each half:

- **One shared header** above the split — patient name + ID — instead of the two
  panels each printing their own (today both `show_series_overview` and
  `show_rt_bundles` call `show_scope_header` independently; stacked side by side that
  would double the same patient banner). Each half keeps its own scope-label
  ("All studies" / a specific study) and its own filter/sort control row, since the
  two scopes can legitimately differ once study-level re-scoping is wired up.
- A resizable horizontal divider, same drag-width mechanic Structure View already uses
  for its own panel width (`browser_body.rs`), remembered per patient tab (or just
  globally — open question below).
- Left = `series_overview::show_series_overview(...)`, right =
  `rt_bundle_viewer::show_rt_bundles(...)`, otherwise unchanged.
- **One sort control, shared.** `OverviewViewOptions` is already the same type on
  both `RtBundleState.view` and `SeriesOverviewState.view` — today each panel owns an
  independent copy. The combined tab keeps a single `sort_mode`/`sort_dir` above the
  split that writes into both sides' `view`, so "Date" or "Alphabetical" always
  orders both columns consistently. Each side's other view options (image-only,
  group-by-study, grid/list) stay independent — they're type-specific and have no
  equivalent on the other side.

### 5. Card click-through actions need the tab's own identity, not `pi`

Bundle-card and thumbnail actions currently emit `TreeAction`s that carry `pi` to
rebuild a `TabGroup` via `self.patient_group(pi)` — e.g. `ViewRtStructureSetFromBundle`,
`ViewRtPlan`, `ViewRtDose`, `ViewSegmentation`, `ViewDose`. Once this state lives in a
Viewer tab, `pi` may not resolve to anything (the user can switch connections, or the
patient may not even be expanded in the active tree). This is exactly the situation
plan-21 already solved once: *"`MlcLeaves`, `DoseReference` and FHIR `ImagingStudy`
tabs take an explicit `group` parameter — they are opened both from the tree (patient
known via `pi`) and from another tab's menu (patient known via that tab's group)."*
Same treatment here: these actions grow a `TabGroup`(+backend)-carrying path, used when
raised from the `PatientOverview` tab, while the tree's own context menu keeps using
`pi` as before.

This is the one piece of real audit work — every RT-bundle card action and every
series thumbnail's open action needs checking for a bare `pi`-as-tree-index assumption.

### 6. Workers

`run_series_overview_worker` / `run_rt_bundle_worker` already take a resolved
`Arc<dyn DicomBackend>`, UID-based scope, and a `browser_id` + `generation` for routing
replies. Routing changes from "land on the active browser tab's singleton" to "land on
`instance_tabs[tab_idx]`'s `PatientOverview`" — the same rehoming `task_handler.rs`
already does for `Mpr`/`Attribute` results via `tab_idx`. Additive plumbing, not new
architecture.

### 7. Trigger points to repoint

- `TreeAction::ViewSeriesOverview` / `ViewRtData` handlers in `tree_actions/mod.rs` —
  call the new open-or-focus function instead of touching
  `browser_tabs[bi].series_overview_state` / `rt_bundle_state` +
  `show_structure_view`.
- The two patient-row shortcut buttons added to `tree_view.rs` (🖼 Series Overview,
  📦 RT Bundles View) — no change needed; they already emit these `TreeAction`s.
- Study-node context menu — same actions, `si: Some(si)`; re-scopes the existing tab
  per the decision above.

### 8. What's explicitly *not* changing

- Structure View keeps `QueryAttributes` exactly as it is today, including its tab
  strip chrome (now guarding a single permanent tab) — cosmetic leftover, not fixed
  here.
- `RtBundleState`/`SeriesOverviewState`'s query logic, cache use
  (`rt_bundle_cache`/`preview_cache`), Rescan semantics, and filter/sort/view options
  are unchanged — only their *addressing* (`pi`/`si` → `TabGroup`+backend) and their
  *home* (`BrowserTab` singleton → one `PatientOverview` `TabContent` per patient) move.

## Future: linked layout (plan-40, not this plan)

You raised a further idea worth recording for its own plan once this one has shipped:
instead of two independently date-sorted columns, align each RT Bundle's row with the
image series it was actually contoured on — so a plan created days after its planning
CT still lands in that CT's row, with gaps where a series has no bundle (or a bundle's
source series isn't in scope) rather than being folded into an approximate
nearest-date guess.

That needs a real, precise link, not proximity — DICOM already carries one:
RTSTRUCT's `ReferencedFrameOfReferenceSequence → RTReferencedStudySequence →
RTReferencedSeriesSequence → SeriesInstanceUID`. Nothing parses it today —
`RtStructInfo` (`src/model/rt_bundle.rs:33`) carries the RTSTRUCT's *own* `series_uid`,
not the image series it references — and the RT bundle SQLite cache's `rt_struct`
table (`src/rt_bundle_cache/schema.rs`) has no column for it, so adding it is a schema
migration, not just a struct field.

Layout questions to settle when that plan is written: a series with more than one
bundle (replans on the same CT) stacks multiple cards in its row; a bundle whose
source series isn't in the currently-loaded scope needs a defined home (a trailing
"Unlinked" group, still date-sorted, is the natural fallback); and "linked" would be a
distinct third mode alongside Date/Alphabetical — rows can't be independently
date-sorted and relationship-aligned simultaneously.

## Open questions for you

1. **Divider position** — remembered per patient tab, or one app-wide default that
   every new `PatientOverview` tab starts from? (Leaning per-tab, matching how each
   `Mpr` viewer keeps its own window/level rather than sharing one.)
2. **Tab label** — "Overview"? Patient name is already on the patient tab strip above
   it, so the instance-level label just needs to distinguish it from "MPR", "SR", etc.
3. Anything else you want different about the split once you see it — e.g. a
   full-width toggle per side, or starting collapsed to one side until the other has
   results — is easy to fold in once the tab exists; call it out during review rather
   than blocking the plan on it now.

## Manual test checklist (after implementation)

- Open Series Overview for Patient A, then RT Bundles for Patient B (different
  patients): both tabs exist, pinned first under their own patient tab, each keeps its
  own thumbnails/bundles independently — switching the patient tab strip doesn't blank
  either.
- Trigger "Series Overview" again for Patient A while its RT Bundles half already has
  results: the tab is *focused*, not duplicated, and the RT half is untouched.
- Trigger "RT Bundles" from a Study node under Patient A: the existing pinned tab
  re-scopes (title/scope-label updates), no second tab appears.
- Open an MPR/Attribute tab for Patient A from elsewhere first, *then* trigger Series
  Overview: the overview tab still lands leftmost within Patient A's group.
- Click through a bundle card's "View" action (RTSTRUCT/RTPLAN/RTDOSE) from the
  combined tab: the resulting viewer tab files under the correct patient group.
- Close the combined tab (✕), then re-trigger from the tree: it reopens fresh,
  pinned first again.
