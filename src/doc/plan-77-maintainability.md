# Plan 77 — Maintainability: dispatchers, instance references, DICOM reading, viewer state

Status: **phases 0–7 implemented**; phase 7 step 3 manual check pending. Phase 6
is short of its field target (see §7).

## Goal

Reduce the cost of changing the code without changing what it does. Every phase
is a behaviour-preserving refactor; none adds a feature or alters a UI.

The architecture is sound and stays: immediate-mode UI, workers reporting
through `TaskResult`, `Arc<dyn DicomBackend>`, the `app` / `ui` / `model` /
`backend` layering, `TabId`. This plan addresses the places where the code has
outgrown its conventions.

Continues plan-08 (layering assessment). Its open items §4 (`mpr_viewer`
compute → `model`) and §5 (`model` tidy) are not repeated here; phase 5 below
covers the one part that overlaps (`RtBundleState` carrying a `pi`).

Out of scope: splitting the root package into workspace crates (§8), any change
to `crates/phantom` or `crates/dicom-trace`, performance work.

## 1. Findings

Measured on `bug-fixes` at `a346b86` (231k lines, ~7,700 functions).

| # | Finding | Evidence |
| --- | --- | --- |
| F1 | CI does not run tests or clippy | `.forgejo/workflows/` has a release build, `fmt --check` and the layering grep only. `cargo fmt --all -- --check` reports 26 diffs in 13 files, so the fmt job cannot be green. |
| F2 | Dispatchers with inline logic | `handle_tree_actions` (`app/tree_actions/mod.rs:60`) is ~1,250 lines; the `ViewRtDose` arm alone is ~210. `handle_tab_actions` (`app/shell/tab_actions.rs:79`) ~670, `ui` (`app/shell/mod.rs:14`) ~570. 98 functions exceed 150 lines, 19 exceed 300. |
| F3 | Instance identity is four loose strings | `study_uid, series_uid, sop_uid, sop_class_uid` travel separately. `TreeAction::ViewRtDose` has 16 fields, three of them `Option` quadruples checked with `matches!((Some, Some, Some, Some))` and then `.unwrap()`ed. 74 `#[allow(clippy::too_many_arguments)]`. `RetrieveRef` (`backend/retrieve.rs`) and `LoadedInstanceRef` (`ui/mpr_viewer/types.rs`) already model the quadruple but are used only locally. |
| F4 | Tree nodes addressed by position | `TreeAction` carries `(pi, si, ri, ii)`. 186 × `self.browser_tabs[self.active_browser]`, 107 × `.patients[pi]`, no accessor. Same hazard plan-54 removed for viewer tabs. |
| F5 | DICOM tag and helper duplication | 820 per-file `TAG_*` constants; PixelData declared 16 times; ≥ 30 tags have two or three names (`TAG_IPP` / `TAG_IMAGE_POSITION` / `TAG_IMAGE_POSITION_PATIENT`). `prim_str` defined 17 times, `sequence_items` 5 times. `dicom_dictionary_std::tags` is a dependency, used in 23 places. |
| F6 | Parsers live in worker files | `parse_rtplan`, `parse_rtstruct`, `parse_seg_instance`, `decode_dose_object` sit in `app/*_worker.rs` (`rtplan_worker.rs` 2,913 lines, `rtstruct_worker.rs` 2,113). `ui` reaches back into `app` for them: 13 references in 7 files. |
| F7 | `MprViewer` is a 112-field struct | ~20 `reg_*`, ~12 `structure_*`, DVH, 3D toggles, dose, base switching, deface in one namespace over 16 `impl` blocks. The structure side arrays are touched in ~10 files, which is why "structure index is identity" has to be a written invariant. |
| F8 | No shared way to start a worker | ~127 `thread::spawn` sites, 198 `let _ = tx.send(…)`. Nothing guarantees `request_repaint()` or reports a worker panic. |
| F9 | String errors | 184 signatures return `Result<_, String>`; `thiserror` is used in both crates, not in the app. |
| F10 | Documentation drift | CLAUDE.md says egui 0.36, `Cargo.toml` has 0.37. Design notes sit in five `doc/` directories under `src/`. |
| F11 | Painters take everything as arguments | Found after phase 1: ~37 of the remaining `too_many_arguments` allowances are egui painters and input handlers (`draw_*`, `handle_*_drag`, the tree and tab context menus, `extract_slice_image*`) that take `ui`, the viewer, a rect and drawing options one by one. No phase addresses this; it needs a design decision (a per-call drawing context struct, or methods on the viewer). Not planned yet. |

## 2. Principles

- **One phase, one PR, no behaviour change.** A phase that needs a behaviour
  change to land is split: the change goes first, on its own.
- **Mechanical before structural.** Phases 1–4 move and rename code. Phases 5–7
  change data shapes. Do not start a structural phase on top of an unmerged
  mechanical one.
- **Tests before the move.** A function gets a test in its *current* place
  before it moves, so the move is verified by an unchanged test.
- **Migrate, don't big-bang.** F5 and F9 are fixed file by file, each time a
  file is touched anyway plus a bounded sweep. Old and new coexist; a counter
  in §7 tracks the rest.
- **The invariants in CLAUDE.md stay true at every commit.** Phase 6 is the
  only one that touches an invariant, and it tightens it.

## 3. Phases

Ordered by risk, lowest first. Sizes are rough: S ≤ 1 day, M 2–4 days, L a week
or more.

### Phase 0 — Guardrails (S)

**Done.** Notes in §7.

1. Format the 13 dirty files. Per the repo rule, format only those files, not
   `main.rs` or any `mod.rs` by a bare `cargo fmt`; where a dirty file *is* a
   `mod.rs`, format it with `rustfmt --edition 2024 <file>` and review the diff.
   Add the commit to `.git-blame-ignore-revs`.
2. Add a `check` workflow, triggered like `fmt.yml`: `cargo clippy --workspace
   --all-targets -- -D warnings` and `cargo test --workspace`. The two DIMSE
   tests stay `#[ignore]`d; the env-var tests no-op.
3. Extend `tools/pre-commit` to run `cargo fmt --all -- --check` as well.
4. Fix CLAUDE.md (egui 0.37).

Done when: all four workflows are green on a PR.

### Phase 1 — `InstanceRef` (M) — F3

**Done**, except the `too_many_arguments` target, which moved to phase 7.
Notes in §7.

`RetrieveRef` already is the type. Promote it instead of inventing a second one.

1. Rename `backend::retrieve::RetrieveRef` to `backend::InstanceRef`, keep
   `pub type RetrieveRef = InstanceRef;` until the last user is renamed.
2. Replace the UID fields of `LoadedInstanceRef` with `pub instance:
   InstanceRef`.
3. `TreeAction`: every variant that carries a quadruple takes an `InstanceRef`
   or `Option<InstanceRef>`. `ViewRtDose` goes from 16 fields to 6 (`pi`, dose,
   `initial_dose_sop_uids`, `Option` plan, `Option` structure set, RT images).
4. Same for `TaskResult` variants and worker entry points
   (`load_rtstruct_into_mpr`, `load_rtplan_into_mpr`, `load_dose_*`,
   `load_kos_into_mpr`, `load_registration`, `open_baseline_viewer`,
   `open_mlc_viewer`).
5. `DicomBackend::get_instance_object` keeps its four `&str` parameters for now
   (four backends implement it); add a provided `get_instance(&InstanceRef)`
   that forwards. Callers move to it as they are touched.

Done when: no `matches!((Some(_), Some(_), Some(_), Some(_)))` on UID tuples is
left, no app code calls the four-`&str` form, and the `too_many_arguments`
count has dropped. (The original target, below 45, moved to phase 7: see §7.)

### Phase 2 — Dispatchers dispatch (M) — F2

**Done.** Notes in §7.

Model: `drain_task_results`, which is long but contains no logic.

1. `handle_tree_actions`: every arm longer than ~10 lines becomes a method in
   the matching existing file. Proposed homes:

   | Arms | File |
   | --- | --- |
   | `ViewSeries`, `ViewSegmentation`, `ViewDose`, `ViewRtStructureSet`, `ViewKeyObjectSelection`, `ViewMlcLeaves`, `ViewDoseReferences` | `tree_actions/viewer_open.rs` |
   | `ViewRtDose`, `ViewRtPlan`, `ViewRtStructureSetFromBundle`, `ViewBaselineBundle` | `tree_actions/rt_bundles.rs` |
   | `ViewInstanceAttributes`, `OpenInstanceAttributesByUid`, `NavigateToSop` | `tree_actions/remote_open.rs` |
   | `LoadSeries`, `LoadInstances`, `LoadReferences` | new `tree_actions/tree_load.rs` |
   | `ExtractDataStudy`, `ExtractDataSeries` | new `tree_actions/extract_actions.rs` |

   The `continue` statements inside arms become early `return`s in the methods.
   That is the one thing to check arm by arm: a `continue` skipped the rest of
   the arm only, and so does a `return` from its method.
2. `handle_tab_actions`: same treatment, into `shell/tab_actions.rs` methods
   grouped by tab kind.
3. `shell::ui`: split into `menu_bar`, `side_panels`, `central_area`,
   `dialogs`, called in the current order. Order matters in egui (panels are
   laid out in call order), so this is a cut along existing boundaries, not a
   reordering.

Done when: no function in `app/tree_actions/mod.rs`, `shell/tab_actions.rs`,
`shell/mod.rs` exceeds 150 lines except the `match` itself.

### Phase 3 — Tree accessors (S) — F4, part 1

**Done.** Notes in §7.

1. On `DicomBrowserApp`: `browser()` / `browser_mut()` for
   `self.browser_tabs[self.active_browser]`.
2. On `BrowserTab`: `patient(pi)`, `study(pi, si)`, `series(pi, si, ri)`,
   `instance(pi, si, ri, ii)` and `_mut` variants, all returning `Option`.
3. Replace the indexing chains. A `None` sets the status line and drops the
   action, exactly as a missing backend does today.

This removes the panic on a stale index. It does not remove the staleness;
that is phase 5.

Done when: `grep -c 'browser_tabs\[self.active_browser\]'` is under 10 (the
accessors themselves and genuine split-borrow sites) and `.patients[pi]` occurs
only inside the accessors.

### Phase 4 — DICOM reading in one place (M, then incremental) — F5, F6

**Done.** Landed as one commit per step and migration group, not one PR
each. Manual check (§5) passed. Notes in §7.

1. New `dicomhelper::read`: `prim_str`, `sequence_items`, `int_at`, `float_at`,
   `floats_at`, `str_at`. Before writing it, diff the 17 `prim_str` bodies. If
   they differ (trimming, null padding, multi-value handling), list the
   differences in this plan under §7 and pick one behaviour per helper
   explicitly; a caller that depends on the odd one keeps a named local
   variant. Unit-test the chosen behaviour.
2. Tags: use `dicom_dictionary_std::tags::*` for every standard tag. A local
   `const` remains only for a private tag or a parse-stop marker
   (`TAG_STOP_RTDOSE_HEADER`), and then it is defined from the dictionary
   constant, not from a literal.
3. Migrate in this order, one PR each: the RT workers (`rtplan`, `rtstruct`,
   `dose`, `seg`, `kos`, `reg`), then `backend`, then `ui`, then the rest.
4. Update CLAUDE.md § Conventions: it currently prescribes the per-file
   pattern. Do this in the first PR of the phase, not the last, or new code
   keeps following the old rule.
5. Move the pure parsers out of the worker files into `model` (they return
   model types) or `dicomhelper` (they return DICOM-level data):
   `parse_rtplan`, `plan_detail`, `plan_image_refs`, `parse_rtstruct`,
   `parse_referenced_images`, `struct_detail`,
   `structures_from_rtstruct_standalone`, `parse_seg_instance`,
   `decode_dose_object`. The `materialize_*` functions stay in the workers:
   they do the patient-mm → MPR-local shift and that must keep happening in
   exactly one place.
6. Remove the `ui → app` references this frees
   (`structures_from_rtstruct_standalone`). Extend `tools/check-layering.sh`
   with `crate::app::` in `src/ui`, allow-listing `TabId` and `TempDirGuard`
   until they move too.

Done when: one definition of each helper, zero duplicate-named tags, and the
layering script rejects new `ui → app` imports.

### Phase 5 — Tree identity by UID (M) — F4, part 2

**Done.** Manual check (§5) passed. Audit and notes in §7.

Apply plan-54's rule to the tree: anything that outlives a frame names a node
by UID, not by position.

1. Audit first: list every place a `(pi, si, ri, ii)` or a bare `pi` is
   captured by a worker closure, stored in a `TaskResult`, or stored in state
   that survives a frame (`RtBundleState` carries a `pi`; plan-08 §5 flagged
   it). Put the list in §7. If it is empty, this phase reduces to step 3.
2. For each: replace with `(patient_id, issuer)` / study UID / series UID /
   `InstanceRef`, resolved to a position with a `BrowserTab::find_*` lookup at
   the point of use. `None` drops the result, as with a closed tab.
3. Document the rule in CLAUDE.md § Invariants next to the `TabId` entry:
   positions are valid within one frame only.

`TreeAction` itself may keep positions: actions are produced and consumed in
the same frame.

### Phase 6 — `MprViewer` sub-states (L) — F7

**Done.** Round-trip test and all five sub-states landed; manual check (§5)
passed. Consumer read-through, open point 3 and the field count in §7.

The highest-value and highest-risk phase. One sub-state per PR, in this order
(least entangled first):

| Sub-state | Fields | Notes |
| --- | --- | --- |
| `Display3dOptions` | `show_bone_surface`, `mr_bone_surface`, `show_skin_surface`, `show_treatment_beams`, `show_setup_beams`, `show_isodose_surfaces`, `isodose_alpha`, `iso_smoothing` | plain toggles |
| `RegistrationState` | all `reg_*`, `pending_reg_*` | ~20 fields, already a cohesive group |
| `BaseImageState` | `alt_bases`, `selected_base`, `pending_base_load`, `base_select_pending`, `pending_base_selection`, `bundle_image_sets` | |
| `DvhState` | `dvh_cache`, `conformity_cache`, `dvh_dirty`, `dvh_sort_alphabetical`, `dvh_dose_axis_gy` | indexed by structure; see below |
| `StructureSet` | `structures` and every `structure_*` field | see below |

`StructureSet` is the one that changes an invariant. Today `structures` and its
side arrays are separate `Vec`s that must stay the same length and order by
convention. Proposed shape:

```rust
pub struct StructureSet {
    items: Vec<Structure3D>,   // private
    state: Vec<StructureState>, // private, same length, same order
    // masks, build progress, generation …
}
pub struct StructureState {
    pub dvh_selected: bool,
    pub volume_mm3: Option<f64>,
    pub deferred_large: bool,
    pub visibility_touched: bool,
}
```

with `push`, `extend`, `clear` as the only ways to change the length, and
`items()` handing out `&[Structure3D]` so consumers that only read structures
are untouched. There is no `remove`, `retain` or `sort`: the type makes
"never reorder or filter" unrepresentable instead of documented. Keeping
`items` a separate `Vec` (rather than one `Vec<Entry>`) is deliberate: many
consumers take `&[Structure3D]`.

Before starting: read every consumer of the side arrays (`structure_masks.rs`,
`viewer_structures.rs`, `roi_table.rs`, `overlay_draw.rs`, `workspace_state.rs`,
`dvh_pane.rs`, `cells.rs`, `dvh.rs`) and confirm none of them resizes one array
without the others on purpose (a lazily grown array would break the "same
length" guarantee and needs an explicit `Option` instead). Record the result in
§7.

The same treatment for `beam.mlc.layers[l]` is **not** part of this plan; it is
a `model` type with fewer consumers and no known bug.

Workspace save/restore (`workspace_state.rs`) reads and writes many of these
fields. The JSON format must not change; a round-trip test of a saved workspace
goes in before the first sub-state moves.

### Phase 7 — Worker spawning and errors (M, incremental) — F8, F9

**Implemented.** Steps 1, 2 and 4 done, manual checks passed; step 3 landed,
its manual check pending. Notes in §7.

1. `app::spawn_task(ctx, tx, name, f)` where `f: FnOnce() -> TaskResult`:
   names the thread, runs `f` under `catch_unwind`, sends the result, calls
   `ctx.request_repaint()`. On panic it logs and sends a new
   `TaskResult::WorkerPanicked { name, message }` that sets the status line. A
   streaming variant `spawn_stream(ctx, tx, name, f)` passes `f` a sender
   wrapper that repaints on every send.
2. Migrate one-shot workers first (the majority), streaming workers second.
   Workers that own a cancel flag or a long-lived loop (`change_poll`,
   `folder_watch`, `trace_worker`) stay as they are.
3. Errors: `backend` already has `BackendError`. Add one `thiserror` enum per
   worker family where the UI distinguishes cases (`DoseLoadError` is the
   existing example). Where the string only ever reaches the status line,
   `String` stays; converting those is churn without benefit. Target is the
   boundary functions, not all 184 signatures.
4. Workers stop taking `tx` / `ctx` / `tab_id` as separate arguments: they
   get them from the `spawn_task` / `spawn_stream` wrapper (or one small
   `WorkerCtx` struct). That retires the worker share of the
   `too_many_arguments` allowances — 12 after phase 1 (`kos_worker` 3,
   `reg_worker` 2, `dose_worker`, `rtplan_worker`, `rtstruct_worker`,
   `rt_bundle_worker`, `scope_fetch_worker`, `series_overview/worker`,
   `change_poll`; the last stays, see step 2). Target: ≤ 2 left in workers,
   which brings the total below 45.

## 4. Order and dependencies

```
0 ──► 1 ──► 2 ──► 3 ──► 5
            │
            └──► 4 ──► 6
                       7 (any time after 0)
```

- 1 before 2: extracting the arms is far easier once they take 6 arguments
  instead of 16.
- 4 before 6: the parsers leave `app` before the viewer state they fill is
  reshaped, so the two diffs do not overlap.
- Phases 0–3 are worth doing even if nothing after them happens.

## 5. Verification

Every phase: `cargo build`, `cargo clippy --workspace --all-targets`,
`cargo test --workspace`.

GUI checks are manual, by the user. Per phase:

| Phase | Manual check |
| --- | --- |
| 1, 2 | From the tree context menu, once each: open a series, an RTSTRUCT, a SEG, a KOS, an RT bundle's dose (with and without plan and structure set), a baseline bundle, an MLC view, instance attributes, a diff between two instances, extract data for a study, navigate to a referenced SOP. Each opens the same tab as before. |
| 2 (`shell::ui`) | Menus, both side panels, tab bar in each configured position, and every dialog open and close; layout unchanged. |
| 3, 5 | Open a viewer from a patient, then reload the tree / change the query while it loads; no panic, the result lands on the right patient or is dropped. Close a browser tab mid-load. |
| 4 | Open one object of each kind parsed by a migrated file and compare the attribute-derived values (plan beams and MLC, structure names and colours, dose units and scaling, SEG segments) with the previous build. |
| 6 | Structures: toggle visibility, DVH selection, load a second RTSTRUCT into the same viewer, large structure deferral, ROI table sorting and grouping. Registration: blend, edit, deformable field. Save a workspace, restart, restore it. |
| 7 | Start and cancel a retrieval; force a worker error (unreachable host) and check the status line. |

## 6. Open points

1. **`get_instance_object` signature (phase 1).** *Closed: keep it.* After
   phase 1 no code in `src/app` calls the four-`&str` form; callers use the
   provided `get_object(&InstanceRef)`. What is left on the old form is the
   backends implementing it and the caching / recording wrappers forwarding
   it (12 calls, all in `backend/`). Changing the trait would touch those for
   no caller's benefit.
2. **Where parsers go (phase 4).** *Closed: `dicomhelper::rt`* (see §7). `model` must not depend on `dicom-rs` types
   if it is ever to become its own crate (§8). Today 0 `model` files import
   `dicomhelper`, but whether they import `dicom_object` directly was not
   measured. If `model` is to stay DICOM-free, the parsers go to a new
   `dicomhelper::rt` instead.
3. **`StructureSet` and the caches (phase 6).** *Closed, after the
   read-through (§7):* the structure mask cache and its build bookkeeping
   (dirty flag, pending receiver, progress, generation) move inside
   `StructureSet` — sized at build start and keyed by a generation that a
   replace bumps, so they belong to the list. The DVH and conformity caches
   stay outside, in `DvhState`: they also go stale when the *dose* changes,
   are grown lazily only once the DVH pane is shown, and are cleared on every
   structure replace through `invalidate_structure_cache`.
4. **`-D warnings` in CI (phase 0).** If clippy is not currently clean on
   `--all-targets`, start without `-D warnings`, fix, then turn it on.

## 7. Tracking

Updated as phases land.

| Metric | Start | Target |
| --- | --- | --- |
| `fmt --check` diffs | 26 | 0 |
| Longest function (lines) | 1,245 | < 450 — dispatchers ≤ 185 after phase 2 |
| Functions > 300 lines | 19 | < 10 |
| `allow(clippy::too_many_arguments)` | 74 (72 at phase-0 commit) | < 45 after phase 7 — 54 after phase 1, 44 after phase 7 step 4 (reached) |
| `get_instance_object` callers in `src/app` | — | 0 — reached in phase 1 |
| `browser_tabs[self.active_browser]` | 186 | < 10 — 4 after phase 3 |
| `fn prim_str` definitions | 17 (18 by phase 4) | 1 — reached in phase 4 |
| Local `TAG_*` constants | 820 (904 by phase 4) | < 60 — 14 after phase 4 |
| `ui → app` references | 13 | 0 — 8 after phase 4, all allow-listed (`TabId`, `TempDirGuard`, `deface_coverage`) |
| `MprViewer` fields | 112 | < 50 — 105 after `Display3dOptions`, 86 after `RegistrationState`, 80 after `BaseImageState`, 76 after `DvhState`, 65 after `StructureSet` |
| Raw `thread::spawn` in `src/app` | ~110 | < 25 — 105 at phase 7 start, 75 after the one-shot sites, 48 after the MPR / RT workers, 16 after the rest (reached) |

### Phase notes

- **Phase 0.** Clippy was already clean on `--all-targets`, so the `check`
  workflow uses `-D warnings` from the start (open point 4 closed).
- **Phase 1.** `RetrieveRef` was renamed outright (no alias was needed: every
  user moved in the same commit). The name `InstanceRef` was taken by the
  plan-10 shard enum in `backend::trans_move`; that enum is now
  `ShardSource`. The provided trait method is `DicomBackend::get_object`.
  `From<&RtPlanInfo | RtStructInfo | RtDoseInfo | KosInfo | KosRefInfo>` for
  `InstanceRef` live in `src/instance_ref_from.rs`, outside both `model` and
  `backend`, so neither layer starts importing the other. `DiffSelection`
  also carries an `InstanceRef` now. Follow-up commit: the last nine
  app-layer `get_instance_object` callers moved to `get_object`, and
  `ShardSource::Remote` carries an `InstanceRef` instead of four fields
  (`BundleRtImage` joined the `From` impls). `too_many_arguments` stopped at
  54, not below 45: only one allowed function still takes a UID quadruple
  (`do_cget_with`, DIMSE protocol level). Of the rest, ~12 are workers taking
  `tx` / `ctx` / `tab_id` (moved to phase 7, step 4), 1 is in `backend`, 3 in
  app handlers, and ~37 are egui painters and handlers in `ui` / `tabs` —
  see F11.

- **Phase 2.** Arms moved as planned; `OpenSearch` / `OpenTransMove` became
  methods in `tree_actions/mod.rs`, `ViewImagingStudy` in `fhir_actions.rs`.
  `TreeAction::ViewRtDose` now carries a `RtDoseView` struct so its method
  stays under clippy's argument limit without another `allow`. The tab-action
  methods sit in a second `impl` block of `shell/tab_actions.rs`, grouped by
  tab kind. `shell::ui` became `frame_housekeeping`, `menu_bar`, `dialogs`,
  `side_panels` (status bar + viewer panel), `central_area`,
  `trans_move_window` in `shell/frame.rs`, called in the old order; the
  settings-apply block moved to `shell/settings_apply.rs`. No moved block
  held a `return` out of `ui`, and every `continue` was arm-level (the only
  inner loops, in `NavigateToSop`, use `break 'outer`). Dispatchers after:
  `handle_tree_actions` 185 lines, `handle_tab_actions` 127, `ui` 28 — the
  first two are the `match` alone.

- **Phase 3.** `browser()` / `browser_mut()` on the app; `patient`, `study`,
  `series`, `instance` (+ `_mut` for the first three — nothing needed
  `instance_mut`) and `has_node(pi, si?, ri?, ii?)` on `BrowserTab`.
  `browser_tabs[self.active_browser]` is left in the two accessor bodies and
  two split-borrow sites in `shell/tab_actions.rs` (a backend borrowed while
  `self` is mutated). A stale position sets the status line
  (`tree_node_gone`) and drops the action; for it the MPR openers return
  `Option<TabId>`, and `make_diff_source`, `seed_scope`,
  `build_scope_label`, `StudyKey::of` return `Option`. Scope actions
  (locator, delete, trans-move, seed, search) check the whole scope once with
  `has_node` and then index inside it. `.patients[pi]` remains only in
  `tree_update.rs` (15×): that is the tree's own merge code iterating its own
  positions within one call, like the accessors themselves.
  Found on the way, for phase 5: the Extract Data tab
  (`ExtractionScope { pi, si, ri }`) and the running search
  (`search.scope_pi/si/ri/ii`) hold positions across frames. Both are now
  guarded (`tree_node_gone` / `has_node`), not yet re-keyed by UID.

- **Phase 4, helpers.** `dicomhelper::read` holds one of each. The copies
  compared (18 `prim_str`, 5 `sequence_items`, 3 `int_at`, 2 each of
  `float_at`, `floats_at`, `str_at`):
  - `prim_str`: 14 copies read the same value through different calls
    (`element_opt` / `element` / `get`; `e.to_str()` vs. matching
    `Primitive(pv) => pv.to_str()`). Equivalent: dicom-core's
    `PrimitiveValue::to_str` already strips trailing spaces and NULs and joins
    multiple values with `\`, and `element.to_str()` is the same call with an
    error for a sequence. `rtstruct_to_seg/grid.rs` also stripped trailing
    NULs after `trim()`; `encapsulated_doc.rs` returned `Option` (empty →
    `None`). **Chosen:** `prim_str -> String`, trimming whitespace *and* NUL at
    both ends (a superset of every copy; differs from the plain copies only
    for a value with a leading NUL); `str_at -> Option<String>` for the
    non-empty case.
  - `sequence_items`: slice / `Option<slice>` / cloned `Vec`. **Chosen:**
    slice, empty when absent. The `Option` and `Vec` callers loop the same
    way over an empty slice.
  - `int_at`: `i64` and `u32` copies. **Chosen:** `i64`; a narrower caller
    uses `try_from`, which is `None` exactly where `to_int::<u32>` failed.
  - `float_at`: `f64`, and an `f32` copy that also dropped non-finite values.
    **Chosen:** `f64`; that caller converts and filters itself.
  - `floats_at`: `to_multi_float64` (all-or-nothing, reads binary FL/FD too)
    vs. `rt_bundle_worker/preview.rs`, which parsed each DS string and
    *skipped* bad ones. **Chosen:** all-or-nothing, as `Option<Vec<f64>>`: a
    skipped value shifts every value after it. `preview.rs` keeps its
    variant, renamed `ds_values_skipping_bad`, so its behaviour is unchanged;
    whether a malformed orientation should shift there is a separate fix.
  - Open point 2 is decided by measurement: no `model` file imports a dicom-rs
    crate today, so the parsers go to `dicomhelper::rt`, not `model`.

- **Phase 4, tags.** Migrated by script, one commit per group in the plan's
  order (RT workers, `backend`, `ui`, the rest): 904 local `TAG_*`
  constants and ~740 inline `Tag(0x…, 0x…)` literals for standard tags
  became `dicom_dictionary_std::tags::*`; constants other files imported
  (the shared table in `filesystem/parser/record.rs`, …) went together with
  their imports. Every replacement maps the same (group, element), so the
  values are unchanged by construction. Left (14 constants, ~80 literals):
  private tags; four retired tags whose only dictionary name is
  `#[deprecated]` (Treatment Sites, Ethnic Group, Attached Contours, Other
  Patient IDs — a deprecated name fails `-D warnings`); and per-read
  parse-stop markers. Sentinels more than one read uses live in
  `dicomhelper::stop_tags` (they had two names before); a per-read marker
  with the same value is defined from it. `crates/dicom-trace` keeps its own
  constants (plan 77 does not touch the crates).
- **Phase 4, parsers.** In `dicomhelper::rt::{plan, structure_set, seg,
  dose}`. Each move took the dependency closure of the listed functions,
  computed from the code (not guessed), so more moved than the list named:
  `parse_dose_reference_overview` with the plan parser, the frame lattice
  with the dose decoder. No `materialize_*` was in any closure; the
  patient-mm → MPR-local shift stays in the workers. `rtplan_worker.rs`
  went from 2,913 to 140 lines, `seg_worker.rs` to 370. The plan and SEG
  test modules moved with their parsers unchanged; the structure-set and
  dose test modules mix parser and loader tests and stay in the workers,
  calling the parsers at their new location. `parse_referenced_images` had
  no test and got one first. `ui/attribute_editor/rt_panel.rs` calls
  `dicomhelper` directly now. The parsers use `egui::Color32` for ROI and
  segment colours, the value type `model` already tolerates.
- **Phase 4, layering.** `tools/check-layering.sh` rejects `crate::app::` in
  `src/ui` (doc links excepted). Allow-listed: `TabId`, `TempDirGuard`
  (as planned) and `deface_coverage`, which is pure coverage logic but reads
  registrations through `app::for_graph`; both move together later (with
  phase 5 or 7, or on their own).

- **Phase 5, audit.** Every `spawn` closure in the crate was scanned for a
  captured tree position (none), and every struct field, `TaskResult` and
  `TabContent` variant for a stored one. Already by identity, no change:
  - every `TaskResult` — `StudyKey` (plan-45), `patient_id`, `browser_id`;
  - `MultiSelection` (UIDs), `PendingNavigation` (UIDs), `DiffSelection`
    (`InstanceRef`, phase 1);
  - `RtBundleState`: the `pi` plan-08 §5 flagged is gone; the Patient
    Overview re-resolves its patient's `pi` by identity every frame
    (`PatientOverviewCtx::pi`);
  - browser tabs: `BrowserTab::id` everywhere a tab is named across frames.

  Positional but kept in step by the tree's own merge code (`TreeCursor`):
  `selection`, `tree_state` (open flags, `refs_open`). Positional and cleared
  on every reshape: `SearchMarks`.

  Two holders were left, both fixed:
  1. **The running search's scope** (`SearchUiState::scope_pi/si/ri/ii`). A
     scoped patient reload or the folder watcher could reshape the tree while
     the search's C-FINDs were out; marks were cleared, but the scope kept the
     old positions, and `finalize_search` then marked whatever sat there.
     Now `scope: Option<NodeKey>`, resolved by `BrowserTab::search_scope()` in
     `finalize_search` and *Show results*. `on_search_series_loaded` matches
     the arriving `StudyKey` by identity instead of comparing positions.
  2. **The Extract Data tab** (`ExtractionScope { pi, si, ri }`). Resolved on
     *Extract* against whichever browser tab was active *then*, with that
     tab's backend. `ExtractionScope` now carries the study / series UIDs and
     replaces the worker's identical `ScopeRequest`; `TabContent::ExtractData`
     holds the backend captured at open time, like `Delete` / `Anonymize`.
     One edge differs: with no backend the tab is not opened (status line)
     rather than opened and failing on *Extract*.

- **Phase 5, rule.** `NodeKey` (patient ID + optional study / series / SOP
  UID) and `BrowserTab::node_key` / `find_node` sit next to the phase-3
  accessors in `app/browser_tab.rs`; a patient ID shown twice resolves to the
  first row holding the whole key, as `StudyKey::resolve` does. The rule is in
  CLAUDE.md § Invariants after the `TabId` entry. `(patient_id, issuer)` was
  not used: no tree node carries an issuer, and `StudyKey` already identifies
  patients by ID alone.

  `browser_tabs[self.active_browser]` stays at 4: the extraction start lost
  one, and plan-78's *Select with references* had added one. The
  `loading_patients` guard on starting a search was kept; its reason is now that the scope's subtree may still be incomplete,
  not that the scope is positional.

- **Phase 6, round trip.** `workspace_state.rs` tests capture → JSON →
  restore for every `MprState` field except the alternate-base selection and
  the dose subset (they need loaded base sets / a multi-dose bundle), in both
  orders: restore after the REG has loaded, and before it lands (the
  `pending_reg_*` path). A third test checks that the edited viewer differs
  from a fresh one in every covered field, so the round trip is not vacuous;
  the fresh viewers are seeded from `AppSettings::default()`, not the
  machine's settings file. Checked by deleting one restore line: both round
  trips fail and name the field.
- **Phase 6, `Display3dOptions`.** In `three_d/mod.rs`, held as the private
  `MprViewer::display_3d`; `from_settings` seeds it (one settings read in
  place of three). The eight fields were `pub` but nothing outside
  `mpr_viewer` read them: the app goes through the `set_*` methods, which
  stay. Consumers: `three_d_pane.rs`, `viewer_volume.rs` (setters),
  `workspace_state.rs`.
- **Phase 6, `RegistrationState`.** In the new `mpr_viewer/registration.rs`
  (with `RegMatrixPair`), held as the private `MprViewer::reg`. The 20 fields
  drop their prefix there (`reg_blend` → `reg.blend`, `pending_reg_adjustment`
  → `reg.pending_adjustment`); the defaults moved to its `Default`. As with
  the 3D options, the ten `pub` ones had no reader outside `mpr_viewer`. The
  `reg_*` methods (`apply_reg_overlay`, `refresh_reg_matrices`,
  `adjust_registration`, …) stay on `MprViewer`: several also touch the
  viewports or the info pane, and their call sites are unchanged. `image_grid`,
  which sat between the registration fields, is not part of it.
- **Phase 6, `BaseImageState`.** In `image_sets.rs`, the module that already
  held its logic, as the private `MprViewer::bases`: `sets`, `selected`,
  `pending_load`, `select_pending`, `pending_selection`, `bundle`, and
  `native_wl` — not in the table above, but it is the native W/L saved on a
  base swap and nothing else uses it. The app read `bundle_image_sets` and
  `alt_bases` directly (`app/bundle_image_sets.rs`); it now goes through
  `attach_bundle_image_sets`, `bundle_image_sets()`,
  `set_bundle_image_sets_status` and `has_alt_base_sets`, and the
  `BundleImageSets` re-export is gone. The seven `image_sets` tests (load,
  switch, rebuild by series UID, saved selection) pass unchanged.
- **Phase 6, `StructureSet` read-through.** Every use of `structures`, the
  five side arrays (`structure_visibility_touched`, `_deferred_large`,
  `_volume_mm3`, `_auto_activate_pending`, `_dvh_selected`), the DVH /
  conformity caches and the mask cache was read, crate-wide.
  - *Length.* Only `set_structures` changes it, by replacing the whole list
    (`task_handler/rt.rs::on_structures3d_ready`, the one app caller; a KOS
    combines its sources in the worker first). Nothing pushes, retains,
    sorts or removes. Element mutation: `visible` (ROI table, auto-deferral,
    auto-activation, workspace restore) and `color` (workspace restore).
  - *Side arrays.* `set_structures` builds all five in lockstep. Three other
    resizes exist, all defensive, none growing one array on purpose:
    `ensure_structure_masks` resets each whose length is off,
    `roi_table.rs` (twice) resizes `_dvh_selected`, and
    `poll_structure_cache_build` grows `_volume_mm3` to a `RoiReady` index —
    unreachable, since a replace bumps the build generation and a stale
    message is dropped. `_volume_mm3` is also reset (not resized) when the
    mask grid changes. Reads are `.get(i)` with a default everywhere except
    `ensure_structure_masks`, which indexes after its resets.
  - *Lazily grown.* `dvh_cache` / `conformity_cache`: empty until the DVH
    pane runs `ensure_dvh_cache`, then sized to the count; cleared on every
    replace and on a dose change. This is the "lazily grown" case the plan
    warned about — it stays outside `StructureSet` (open point 3).
  - *Other index-keyed holders,* all already guarded by the generation or
    the count and untouched by this phase: `hovered_structure`,
    `three_d_state.structure_surfaces`, `reference_check` (key holds
    generation and count), the MLC pane's ROI shadows (`mask_generation`).
  - Outside `mpr_viewer` nothing reads the fields; `structures` is `pub` only
    by history.
- **Phase 6, `DvhState`.** In `dvh.rs`, as the private `MprViewer::dvh`:
  `cache`, `conformity`, `dirty`, `sort_alphabetical`, `dose_axis_gy`.
  Consumers: `viewer_structures.rs`, `structure_masks.rs`, `dvh_pane.rs`,
  `info_pane/mod.rs`, `workspace_state.rs`.
- **Phase 6, `StructureSet`.** In the new `mpr_viewer/structure_set.rs`, as
  the private `MprViewer::structures` (it was `pub`; nothing outside read
  it). Holds the structures, a parallel `Vec<StructureState>` (the five side
  arrays as fields), `dvh_selection_initialized`, and the mask cache with its
  build bookkeeping (`masks`, `masks_dirty`, `masks_pending`,
  `build_progress`, `build_generation`), per open point 3.
  - API: `replace` is the only length change — no `push` / `extend` /
    `clear` as the plan sketched, because nothing needs them (every load
    replaces). Reads: `items()` (`&[Structure3D]`, for the painters and
    `check_structures`), `states()`, `len`, `iter`, `get`, `state`, `Index`.
    Writes: `get_mut`, `state_mut`, `IndexMut`, `entries_mut` (structure and
    state zipped). No `&mut` slice, so `sort` / `swap` are unreachable.
  - The defensive resizes are gone (the type makes them unreachable):
    the five length resets in `ensure_structure_masks`, the two
    `_dvh_selected` resizes in `roi_table.rs`, and the `RoiReady` grow of
    `_volume_mm3`. Every other read keeps its default (`state(i)` →
    `is_some_and`), so an out-of-range index still reads as before.
  - `poll_structure_cache_build` takes the receiver out of the set while
    draining (the handlers need the set mutably) and puts it back unless the
    build completed — where it used to be dropped anyway. The `RoiReady`
    handling moved into `on_structure_mesh_ready`, otherwise unchanged.
  - `overlay_draw.rs` takes `&[StructureState]` instead of the
    `&[Option<f32>]` volume slice.
  - CLAUDE.md § Invariants now names `StructureSet` and says what keeps the
    invariant: no `push` / `retain` / `sort`, new per-structure values go
    into `StructureState`.
- **Phase 6, field count.** 112 → 65, short of the < 50 target. What is left
  is mostly cohesive already-small groups that no phase listed: volume build
  (`frames`, `frame_order`, `frame_sop_uids`, `pending`, `build_progress`,
  `building`, `has_gray_frames`, `placeholder_tex`), contour display
  settings (`contour_display`, `show_contour_vertices`, `contour_capture`,
  `contour_capture_mm`), geometry tools (`geometry_items`,
  `active_geometry_tool`, `geometry_drag`), loaded-instance references,
  the RT dose selection and caches, hover state. Grouping those reaches the
  target, but none of them has an invariant or a known bug; whether it is
  worth the churn is a decision, not part of this phase as planned.

- **Phase 7, spawning.** `app/spawn.rs`: `WorkerCtx` (the app channel plus
  the context to wake; `send` always repaints and returns whether the app
  is still there), `spawn_task(name, wctx, || -> TaskResult)`,
  `spawn_stream(name, wctx, |w| …)` for zero or more sends, and
  `DicomBrowserApp::worker()`, built from `task_tx` and `egui_ctx`. Both
  name the thread (the panic hook logs it) and run under `catch_unwind`; a
  panic logs a short line and sends the new `TaskResult::WorkerPanicked
  { name, message }`, which sets the status line. Six unit tests: result
  delivered, thread named, stream order, panic message, partial results
  kept before a panic, `send` on a closed app. The panic report is the one
  intended behaviour change; it could not land on its own because unused
  wrappers fail `-D warnings`, so it came with the first migrations.
- **Phase 7, one-shot sites.** The 105 sites were classified by script
  (`thread::spawn` bodies by send count and use of `tx`): 37 looked
  one-shot, of which 26 send one app `TaskResult` from a `DicomBrowserApp`
  method — migrated (22 `spawn_task`, 4 `spawn_stream` for an early return
  without a result or a send per loop step). The other 11 stay: own
  channels (FHIR discovery and patient fetch, the MetaImage listing), the
  IPC loop, the decode pools inside `series_worker` / `reg_worker` (helper
  threads of a worker, not reporting to the app), a test, and three free
  worker functions taking `tx` / `ctx` (`reference_selection_worker`,
  `rtimage_worker`), which are step 4.
  - Side effects, all in the intended direction: every send now repaints.
    Three sites never did (`archive-echo`, `tree-cache-load`,
    `workspace-bundle`; they relied on another repaint), and `study-reload`
    repainted once after its loop rather than per study.
  - 35 `ctx: &egui::Context` parameters went with them: the methods only
    took `ctx` to clone it for the worker, and their callers only to pass it
    on (removed with rustc's own E0061 suggestions until no unused `ctx`
    was left), plus one `ui: &mut egui::Ui` chain in `delete_actions.rs`
    that existed for `ui.ctx()`.

- **Phase 7, `WorkerCtx` in the workers (step 4).** The worker functions
  that took `tx: Sender<TaskResult>, ctx: egui::Context` (or the `&`
  pair) take `wctx: &WorkerCtx`: series, RTSTRUCT, SEG, KOS (all three
  entry points), REG, RT plan (five), dose (three), phantom, MetaImage.
  Their callers wrap the call in `spawn_stream("<worker fn>", self.worker(),
  move |w| …)`. Three workers that start their own thread
  (`load_base_image_set`, `load_rt_images`, `spawn_reference_closure`)
  take an owned `WorkerCtx` and use `spawn_task` / `spawn_stream` inside.
  `DownloadReport` and the `tx`-only helpers (`send_dose_as_primary`,
  `bump_retrieve_progress`) carry a `WorkerCtx` too; the latter two never
  repainted and now do. `push_mpr_shell` returns just the `TabId`.
  - `tab_id` stays a parameter, against the letter of step 4: not every
    worker has a tab, and moving it into `WorkerCtx` would have every
    `TaskResult` constructor read it from there for nothing. Two arguments
    fewer was enough for the clippy limit.
  - Done by script plus compiler, then audited, because a textual
    `tx.send` → `wctx.send` is wrong wherever a local channel is also
    called `tx`. Two such slips were caught and reverted (the MetaImage
    folder listing, the REG decode pool), and `anonymize_worker` /
    `delete_worker` were reverted whole: they send on their own channels,
    and the pass had removed their repaints. Afterwards every removed
    `request_repaint()` (44) was checked to sit in a function that now
    sends through a `WorkerCtx`, and every original local `tx` binding was
    checked by hand.
  - Not converted, deliberately: `rt_bundle_worker` (its `PreviewPass`
    carries the pair through a struct of borrowed fields — a pass of its
    own), `series_overview`, `trans_move`, `anonymize`, `delete`,
    `trace_worker`, `change_poll`, `folder_watch`.
  - `ctx` / `ui` parameters that existed only to feed the workers went the
    same way as in the previous step (rustc's E0061 suggestions until
    nothing unused was left).
  - `too_many_arguments`: all 53 allowances were removed and the 44 clippy
    still asks for were put back. Of the 9 dropped, 5 were already stale
    before this phase (`change_poll`, `instance_tab_strip`, `mlc_dynamics`
    ×2, `linac_room`); 4 were freed by `WorkerCtx` (`kos_worker` ×2,
    `reg_worker`, `rtstruct_worker`). The < 45 target is reached.

- **Phase 7, the remaining sites (step 2).** Manual check of the MPR / RT
  workers passed. Then:
  - The series stream (`query_series_stream` → `SeriesStreamItem` /
    `SeriesStreamDone`) was copied verbatim in `tree_load.rs`, `search.rs`
    and `navigation.rs`; it is one `spawn_series_stream` method now.
  - The archive query (`navigation.rs`): `run_cached_connect` and
    `QueryForwarder` carry a `WorkerCtx` instead of a bare `Sender`. They
    never repainted — the tree spinner's per-frame repaint drained them —
    and now do.
  - The MPR volume build (`task_handler/mpr.rs`) wrapped its `Sender` in a
    `Mutex` for the parallel progress callback, "because Sender is not
    Sync" — true before Rust 1.72, not now; the callback holds a
    `WorkerCtx` clone.
  - The series overview: `SeriesOverviewRequest`, `ThumbPool` and
    `RegistrationScanRequest` hold a `WorkerCtx`; its private `send(&tx,
    &ctx, …)` helper is gone; the three coordinators and the registration
    scan run on `spawn_stream`. The thumbnail pool uses scoped threads, so
    a panic there reaches its coordinator and is reported.
  - Jobs the user waits on that report on a channel of their own
    (extraction, delete, anonymize and its preview / reference check /
    header scan, phantom export, workspace export, the scope fetch behind
    *Open in viewer* and *Select*) run on `spawn_stream` with the
    `WorkerCtx` unused (`|_|`): it is there for the thread name and so that
    a panic reaches the status line. `WorkerCtx::egui_ctx` hands the
    context to the scope fetch, which repaints for its own channel.
  - The RT bundle scan (`rt_bundle_worker`) the same way, built from the
    request's `tx` / `ctx`; moving `RtBundleRequest` and `PreviewPass` to a
    `WorkerCtx` is left — nothing would change but the field type.
  - New `spawn_detached(name, f)` for housekeeping nobody waits on (cache
    pruning and forgetting, settings applied off the UI thread, freeing a
    large RTSTRUCT object): named, a panic logged, nothing sent. 12 sites.
  - The 16 raw spawns left, all intended: `change_poll` (long-lived), the
    IPC loop in `app/mod.rs`, `FhirState`'s three (not the app channel;
    the webhook server is long-lived), `trans_move` (own channel and its
    own `catch_unwind`, plus its shard pool), the decode / retrieval pools
    inside `series_worker` / `reg_worker` / `scope_fetch_worker` and the
    workspace export's zip writer (helper threads joined or drained by a
    guarded parent), the MetaImage folder listing (its own one-shot
    channel), and a dose-worker test.
  - One test more (`spawn_detached` names its thread and survives a
    panic).

- **Phase 7, errors (step 3).** Manual check of the remaining workers
  passed. A search for code that branches on the *text* of an error found
  two kinds:
  - Our own wording, matched by our own code: the anonymize failures. The
    engine refused with a sentence; the worker prefixed it (`not written: `,
    `defacing: `, or an I/O message starting `open `); `RunReport`
    classified it by prefix (`failure_reason`) and by substring
    (`failures_mentioning`, the regulatory counts); the worker tested the
    prefix again to count defacing refusals; and the tab picked its fix hint
    by substrings once more (`fix_hint`). Rewording one sentence would have
    silently moved a count or a hint. Converted (below).
  - Foreign wording: the TLS diagnostics, the DIMSE association checks
    (`"rejected"`, `"too large"`) and `is_retryable_transfer_error` classify
    messages from dicom-rs, rustls and the OS. Those strings are not ours to
    type; that would need typed errors upstream. Left as they are.

  The conversion, test first: commit `6178f9b` pinned the full Strict report
  of a run with one failure of every kind (snapshot
  `deident/testdata/failures_report.md`, written by the test under
  `UPDATE_REPORT_SNAPSHOT=1`) and the tab's hint for each. Then
  `report::NotWritten { Refused(Refusal), Defacing(DefaceFailure),
  Unreadable, Unwritable }`, with `Refusal { kind: RefusalKind, text }`
  (burned-in, pseudonym conflict, encapsulated document, no defacing job,
  face not defaced, face unconfirmed, too deep) and `DefaceFailure { kind:
  NotCovered | Other, text }`. `DeidReport::refuse` takes the kind,
  `DefaceOutcome::Failed` and `RunReport::failures` carry the types, the
  worker returns `NotWritten` from `anonymize_one` (its write half split
  into `write_out`, whose every error is `Unwritable`), and
  `AnonMsg::InstanceError` carries it to the tab. `Display` gives the old
  text exactly (tested for every fixture entry), so logs, the tab's
  instance list and the report appendix read as before; the report
  snapshot and the hint table passed unchanged. The engine tests now assert
  the kind of each refusal as well as its words. The prefixes are private
  formatting constants; nothing parses them back.
  - Exactness: the old prefix test treated any error not starting with
    `open ` as a write failure; every write-side message was checked not to
    start with it. The unconfirmed-face refusal also contains "not
    defaced", so the old regulatory count included it — kept, by counting
    both face kinds. One hint is narrower by design: a defacing failure of
    kind `Other` whose detail happened to contain "could not be" used to get
    the see-the-log hint; none of today's texts does.
  - Not done: `thiserror`. A hand-written `Display` was enough for one
    enum; the dependency can come with a second.

## 8. Not planned: workspace crates

Splitting `model`, `dicomhelper` and `backend` into crates would give
compiler-enforced layering and faster incremental builds (the root package is
one ~208k-line compilation unit). It needs `egui::Color32` / `ColorImage` out
of `model` first (4 files; plan-08 §5). Open point 2 is decided (parsers in
`dicomhelper::rt`, `model` free of dicom-rs), and phase 4 has landed, so this
can be revisited now; it is cheaper than before phase 4 but still a plan of its
own.
