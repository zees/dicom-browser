# Plan 52 — Registered image sets on an RT Bundle ("Images" pane)

## Goal

An RT Bundle open in the MPR viewer (planning CT + RTSTRUCT/RTPLAN/RTDOSE) can
show any image set that is registered to its CT as the **background** of the
MPR views: an MR, a PET, a CBCT, a re-planning CT. Structures, dose and the plan
stay where they are, on the bundle's CT grid. Only the image underneath them
changes.

The user does **not** work out which registration belongs to which bundle. The
Patient Overview already does that work: its Series Overview scans the
patient's REG objects and draws them as registration trees (plan-44). When a
bundle opens, the app finds the tree that contains the bundle's CT and offers
every other image set in that tree. A new **Images** info pane holds a drop-down
with those image sets; the selected one becomes the background.

There is no amber fusion overlay on a bundle and no Overlay pane. The REG tab
("View Registration") keeps both, unchanged.

This replaces the earlier drag-and-drop draft of this plan, in which the user
dropped a REG on the viewer and the app checked whether it fit. That design left
the matching to the user although the app already knows the answer.

## Why this fits the existing code

- **The registration trees exist.** `SeriesOverviewState::registrations`
  (`RegistrationState`) holds the parsed REGs and resolved links of the
  patient. `model::build_forest` lays them out as trees, one per connected
  group of series. A bundle's CT appears in at most one tree. That tree's
  other nodes are the candidates.
- **Swapping the background exists.** The KOS viewer already does it:
  `MprViewer::alt_bases: Vec<BaseImageSet>`, `selected_base`, `select_base()`
  (which also swaps W/L), and `BaseOverrideParams` in slice extraction, which
  reslices the alternate volume onto the reference grid through `to_ref_inv`.
  Overlays and structures don't move. That is exactly the behaviour a bundle
  needs.
- **Finding the bundle's patient overview exists.**
  `overview_rt_bundles(tab, group, browser_id)` and `set_rt_bundle_display_info`
  already find the patient's `PatientOverview` tab from a bundle tab (same
  `TabGroup`, same browser tab). The registration state sits next to the
  `rt_bundles` state on the same tab.
- **What's missing:**
  1. The scan reads every REG item's matrix (`rigid_sides` calls
     `read_item_matrix` to find the identity side) but throws it away.
     `RegSide` needs to keep it, so the transform can be computed from the tree
     with no extra fetch.
  2. A pure function that turns "tree + anchor series" into a candidate list
     with a transform per candidate.
  3. Loading on demand: KOS loads every alternate eagerly. A tree can hold
     thirty CBCTs, so a bundle loads an image set only when it is selected.
  4. The Images pane itself.
  5. The wiring: on bundle open, and again when the overview's registration
     scan lands or refreshes.

## Decisions (proposed — confirm before implementing)

| Question | Proposal |
|---|---|
| Source of candidates | The `RegistrationState` of the patient's open Patient Overview (same `TabGroup` and `browser_id` as the bundle tab). The bundle tab never scans on its own. |
| No Patient Overview open | No special handling: there are no candidates, so the pane shows the same empty state as a CT without registrations. Bundles are opened *from* the overview. |
| Anchor (the bundle's image set) | The base volume's **series UID** as a tree node. If that series is not a node, fall back to its **frame of reference**: a node whose link side has that FoR UID. Dose-only bundles therefore anchor through the dose FoR. No match → "No registrations for this image set". |
| Candidates | Every other node of the anchor's tree, in tree order and indented the way the Series Overview draws it, so the user sees the same structure in both places. The native CT comes first. Non-image nodes are skipped (the tree only links image series anyway). |
| Transform | Walk the tree path anchor → candidate. Each edge contributes `inv(M_to) · M_from`, where `M` maps a side's FoR into the REG's registered FoR. This handles the anchor being the fixed or the moving side, and chains through intermediate series (CT ← CBCT ← MR). Same FoR on both sides → identity. The result is `BaseImageSet::to_ref_inv` (reference patient → set patient). |
| Several REGs on one edge | Use the newest one (content date/time). The candidate's hover text names the REG(s) used along the path. Choosing among them can come later. |
| Deformable edge on the path | Listed but disabled ("deformable registration — not yet supported", plan-51). The same applies to a singular matrix or a REG with no matrix. |
| Cross links (circles) | Ignored for the transform. The spanning-tree path is the one the user sees in the overview. |
| Loading | On selection only. The entry shows a spinner while loading; the view stays on the previous background until the volume is ready. At most **one** alternate volume is kept in memory per tab. Switching to a different set drops the old one, and switching back to native keeps it. |
| Load failure | The entry is marked failed, with the reason as hover text and in the status line. The view stays on the native CT. Never `viewer.error`. |
| Overview updates after open | The candidate list is rebuilt when the overview's registration state changes (scan landed, plan-43 refresh). The selection is kept by **series UID**. If the selected set has vanished, the view falls back to native. |
| Images pane vs. KOS "Base Image" selector | One pane for both. The Images pane renders whatever `alt_bases` holds. The KOS sidebar combo becomes its compact sidebar renderer, so KOS tabs get the full pane too. |
| REG tab | Unchanged: amber overlay, Overlay pane, rigid edit. No Images pane unless it has alternates. |
| Workspace | The selected image set's series UID is stored on the bundle tab and re-selected once the candidate list is built (phase 3). |

## Design

### Model — `src/model/registration_graph.rs`

- `RegSide` gets `matrix: Option<[[f32; 4]; 4]>`: the side's FoR → registered
  FoR matrix. It is `None` for deformable REGs, frame-only fallbacks and
  unreadable matrices. Serde default keeps old JSON readable. Bump `REG_GEN`
  (`preview_cache/registrations.rs`) so cached entries without matrices are
  re-scanned.
- `rigid_sides` stores the matrix it already reads. `deformable_sides` leaves it
  `None`.
- New pure function:

  ```rust
  pub struct ImageSetCandidate {
      pub series_uid: String,
      pub depth: usize,               // indentation, relative to the tree root
      pub path_regs: Vec<Arc<ParsedRegistration>>, // for the hover text
      pub to_ref_inv: Result<[[f32; 4]; 4], Unplaceable>,
  }
  pub enum Unplaceable { Deformable, NoMatrix, Singular }

  pub fn registered_image_sets(
      forest: &[RegTree],
      anchor_series: &str,
      anchor_for: Option<&str>,
  ) -> Option<Vec<ImageSetCandidate>>   // None = anchor not in any tree
  ```

  The path is found through `RegTreeNode::parent` (lowest common ancestor of
  anchor and candidate). Each edge picks its newest `RegLink`. The edge matrix
  is oriented by which side of that link is the step's "from" series.
- The 4×4 helpers it needs (`mat_mul`, `invert_4x4`, `identity4`) currently
  live in `app/for_graph.rs` / `app/reg_worker.rs`. Move them to `model/` and
  have both callers use them, so the conventions don't drift.

### Viewer — `src/ui/mpr_viewer/`

- `BaseImageSet` gets a load state. `volume`, `iop`, `wc`, `ww` move into
  `BaseSetState::{NotLoaded, Loading, Ready { … }, Failed(String)}`, plus
  `series_uid` and `depth` (for indentation). KOS builds its sets directly as
  `Ready`, so its behaviour doesn't change. `placeable` becomes the
  `Unplaceable` reason (shown as the disabled-item hover text).
- `MprViewer` gets `base_series_uid` and `base_for_uid`, the anchor inputs. The
  rtstruct worker already reads the FoR (`frame_of_reference_uid`). Carry it
  through the series/rtstruct/dose ready paths that build bundle tabs. A
  dose-only tab uses the dose FoR.
- `select_base(idx)` on a `NotLoaded` entry sets `Loading` and records
  `pending_base_load = Some(series_uid)`. The viewer cannot spawn workers, so
  the app drains this after `viewer.show(ui)` in `viewer_area.rs`, following
  the deferred-changes pattern. The background switches only when the volume
  is `Ready`. When another set is selected, the previously loaded alternate is
  reset to `NotLoaded` (one alternate in memory).
- `set_alt_base_sets` gets a sibling, `update_bundle_image_sets(candidates)`.
  It rebuilds the list, keeps `Ready`/`Loading` state and the selection by
  series UID, and falls back to `selected_base = 0` when the selected set is
  gone. Only the selection is addressed by index into `alt_bases`. Workspace
  state already keys it by label, and changes to series UID for bundle sets.
- New `InfoPaneKind::Images`, in `info_pane/images.rs`:
  - full pane: drop-down (indented tree order, spinner/failed/disabled
    markers), then details for the selected set (modality, description, date
    from the overview row, the REG chain, and whether it is native or
    registered). If there are no candidates, it says "No registrations for
    this image set".
  - compact sidebar renderer: the existing `show_base_image_selector`, moved
    here and extended with the load-state markers.
  - The pane is visible when `!alt_bases.is_empty()` or the tab is a bundle
    tab.
- `reg_secondary` (fusion) and the base override are already mutually
  exclusive in `extract_slice_image`. On a bundle there is no fusion, so
  nothing changes there.

### Worker — `src/app/reg_worker.rs` (or a small `base_set_worker.rs`)

`load_base_image_set(backend, study_uid, series_uid, tab, tx, ctx)` calls the
existing `build_series_volume` and sends
`TaskResult::BaseImageSetLoaded { tab, series_uid, result: Result<(volume, iop, wc, ww), String> }`.
The handler applies it only if the tab is still an MPR tab and its `alt_bases`
entry for `series_uid` is still `Loading`. Otherwise the result is dropped
(the tab was closed, or the user moved on). Address the tab by the stable tab
id from plan-54 if that has landed, otherwise by `tab_idx` plus this
series-UID guard.

The backend is the Patient Overview's `backend`. The candidates come from that
overview's archive.

### App wiring — `src/app/tree_actions/` + `task_handler`

- `refresh_bundle_image_sets(group, browser_id)`: find the patient's overview,
  build the forest from its `registrations.links` (same `order` as the Series
  Overview: rows newest first), and call `update_bundle_image_sets` on every
  MPR bundle tab of that group and browser tab with
  `registered_image_sets(forest, viewer.base_series_uid, viewer.base_for_uid)`.
  Labels come from the overview's `SeriesPreviewRow`s (modality · description ·
  date).
- It is called:
  1. When a bundle tab's base volume is ready, which is the first point where
     `base_for_uid` is known.
  2. After `SeriesOverviewRegistrations` is applied, and after a plan-43
     refresh changes the registration state.

### Workspace (phase 3) — `workspace_export.rs`, `workspace_restore.rs`

Store `selected_base_series_uid` on the MPR tab recipe, next to the existing
`selected_base_label`, which stays for KOS. On restore, hold it as
`pending_base_selection`. Once `update_bundle_image_sets` delivers a list that
contains it, select it, which triggers the load. The Patient Overview tab is
itself restored by the workspace, so its scan supplies the list.

## Phases

1. **Model.** Matrices on `RegSide` + `REG_GEN` bump, moving the matrix helpers,
   and `registered_image_sets` with unit tests. No UI change.
2. **Viewer + wiring.** The `BaseImageSet` load state, the Images pane (full and
   compact, KOS included), `base_for_uid`/`base_series_uid`, the on-demand
   worker with the stale guard, and `refresh_bundle_image_sets` on both
   triggers. Manually testable end to end.
3. **Workspace persistence.**
4. *(Later)* Choosing among several REGs on one edge. Deformable edges once
   plan-51 lands. Same-FoR series that no REG links (identity transform), taken
   from `series_frames`.

## Implementation notes (phases 1–3 done)

Where the code departs from the design above:

- **Anchor source.** The anchor is not carried through the series/rtstruct/dose
  ready paths. `app/bundle_image_sets.rs` derives it from the overview's
  `RtBundle` for the tab's key (`RTSTRUCT:{sop}` / `RTDOSE:{sop}`): the series
  the structure set references most, and the doses' frame of reference. It is
  therefore known as soon as the bundle opens, and a restored tab picks it up
  when the RT bundle scan lands (`apply_rt_bundle_update` triggers a refresh).
- **Matrix helpers** live in `model/matrix4.rs` (`identity4`, `mat_mul`,
  `invert_4x4`, `is_identity`, `transform_point`).
- **Images pane** is a Meta (sidebar) pane. Its body is the drop-down plus the
  details grid. The compact "Base Image" selector above the panes is the same
  widget (`info_pane/images.rs`).
- **Viewer state** is in `ui/mpr_viewer/image_sets.rs`: `BaseImageSet` carries
  `unplaceable: Option<String>`, `on_demand` and `BaseSetState`. A selection
  records `pending_base_load`. `tab_content_view` turns that into
  `TabAction::LoadBaseImageSet`, and the worker answers with
  `TaskResult::BaseImageSetLoaded`.
- **MLC view.** In *Image* mode the beam-plane background samples the
  displayed set too (`bev::render_beam_plane_slice` takes the same
  `BaseOverrideParams`). The beam geometry stays on the native volume. The MLC
  view's own window/level is swapped and restored together with the MPR views'.
- **Workspace.** The Patient Overview is *not* restored by a workspace. A
  restored bundle tab holds `selected_base_series_uid` until the user opens the
  overview and its scan lists that set.
- **Readouts.** The cursor value tooltip still samples the native volume. While
  another set is displayed it is labelled "(native)". Point markers' HU stays
  native too.

## Tests (automated, machine-independent)

`registered_image_sets` on hand-built forests (no DICOM files):

- anchor is the fixed side, candidate is the moving side →
  `to_ref_inv = inv(M_moving) · M_fixed`, checked by a known-point round trip
- anchor is the moving side → the inverse direction, same round trip
- chain CT ← CBCT ← MR: anchor CT, candidate MR → composed through CBCT
- siblings: anchor is a leaf, candidate another leaf → path through the root
- anchor not in any tree → `None`; anchor matched only by FoR → found
- deformable edge on the path → `Err(Deformable)`; nodes beyond a rigid edge
  are still placeable
- two REGs on one edge → the newer one is used
- same FoR on both sides → identity

Plus a parse test that `rigid_sides` keeps both matrices (the identity one and
the other one) and that a deformable REG leaves them `None`.

## Manual test checklist

1. Open a patient's Patient Overview. Wait for the registration tree that
   includes the planning CT (MR and CBCTs, for example). Open the bundle from
   the RT Bundles panel. The Images pane lists the CT (native) and the tree's
   other image sets, indented as in the overview.
2. Select the MR. A spinner appears, then the MR is the background in all three
   planes. Contours and dose stay in place and line up with the anatomy. W/L
   switches to the MR's.
3. Select a CBCT. The MR is replaced. Back to native: the CT's own W/L returns.
4. A set reached through a chain (CT ← CBCT ← MR, if available) is aligned too.
   This checks the composition direction.
5. A tree with a deformable REG: that set is greyed out with the reason as
   hover text.
6. Open the bundle **before** the overview's scan finishes. The pane fills in
   when the scan lands, without the user doing anything.
7. A bundle whose CT has no registrations: the pane says so.
8. Close the bundle tab while a set is loading. No panic, and nothing appears
   in another tab.
9. KOS tab with alternate bases: the Images pane and the sidebar selector work
   as the old "Base Image" combo did.
10. "View Registration" (REG tab): overlay and Overlay pane as before.
11. (Phase 3) Save the workspace with an MR selected on a bundle and reload it.
    The MR comes back as the background.

## Risks

- **Matrix direction.** The transform is now composed from stored per-side
  matrices instead of the REG tab's "invert the non-identity one". Checklist
  items 2 and 4 and the round-trip tests cover it.
- **Wrong tree through a FoR fallback.** Frame-only links can attach the CT to a
  tree through a shared FoR. The overview shows the same link, so the user
  sees what the app sees, and the hover text names the REGs used.
- **Readouts.** The HU readout and the Geometry pane must not report the
  native CT's value while another set is shown. Check what they read when
  `selected_base > 0`, and label them with the displayed set or keep them
  native.
- **Memory.** One extra volume per bundle tab, at most. Freed on switching to
  another set or when the tab closes.
- **Overview and bundle from different browser tabs** (the same patient in two
  archives) do not see each other. That is intended, because the overview's
  series live in its own backend.
