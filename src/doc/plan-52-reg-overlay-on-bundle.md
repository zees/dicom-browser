# Plan 52 — Registration overlay on an open RT Bundle (drag & drop)

## Goal

An RT Bundle open in the MPR viewer (planning CT + RTSTRUCT/RTPLAN/RTDOSE)
can get a second image set fused on top: the user drags a Spatial
Registration (REG) instance from the Tree View onto the viewer. The viewer
loads the registration's *other* image set as the amber overlay and brings up
the **Overlay** pane — the same overlay a REG tab shows today. Structures, dose
and the plan stay on the bundle's CT exactly as before.

Which REG belongs to a bundle cannot be known reliably (a patient often has
several: MR, PET, the CBCTs, re-planning CTs). So the user picks, and the app
**checks** the pick: a REG that doesn't involve the bundle's frame of
reference is refused with a clear message. It is never silently applied.

## Evaluation of the drag & drop idea

- **Fits the existing code well.** The bundle tab and the REG tab are the same
  `MprViewer` (`TabContent::Mpr`). The overlay rendering
  (`slice_extraction/registration.rs`), the Overlay pane, blending, the
  secondary window/level and rigid edit mode are all already there and are
  keyed only on `reg_secondary` / `reg_matrix_inv`. The new parts are a way in
  (the drop), a worker entry point that does *not* load a primary, and the
  matrix choice.
- **The FoR check removes most of the guesswork.** A REG's matrices are per
  frame of reference. The bundle's CT FoR has to appear in one of the REG's
  items, or the REG cannot be placed on this bundle at all. This filters out
  most wrong drops. It does not tell two valid registrations apart (an MR from
  last week and one from today), which is why the choice stays with the user.
- **The bundle CT is not always the REG's primary.** Today `reg_worker`
  assumes the identity item is the base and the other item is the overlay. On
  a bundle the CT may be the *secondary* (for example when the MR is the
  identity item), or neither item may be the identity. The transform must be
  composed from both item matrices (`for_graph.rs` already does this
  composition), never taken as "invert the non-identity one".
- **Drag & drop alone is not enough.** It doesn't work in MPR fullscreen or
  with the browser hidden, and users don't discover it on their own. A
  context-menu entry on the REG in the tree ("Overlay on active viewer") costs
  little, uses the same code path, and can be built and tested first.
- **Error handling has to differ from the REG tab.** `RegViewerError` sets
  `viewer.error` and labels the tab "!". That is right for a REG tab, but on a
  bundle it would replace the whole bundle view with an error. A failed overlay
  load must only report the problem; the bundle must stay usable.
- egui 0.35 has built-in drag-and-drop payloads (`dnd_set_drag_payload`,
  `dnd_hover_payload`, `dnd_release_payload`), so no custom drag state is
  needed. The Tree View (central panel) and the Viewer (right panel) are shown
  side by side in the normal layout.

## Decisions (proposed — confirm before implementing)

| Question | Proposal |
|---|---|
| Matching a REG to the bundle | Match on the **frame of reference** first: the REG item whose FoR UID equals the bundle CT's FoR is the *anchor*. If the FoR is unknown, fall back to the referenced **series UID** (item references → bundle CT series). No match → refuse. |
| Which series becomes the overlay | The anchor item's counterpart: the other item that references a loadable image series. If several qualify (REG with > 2 items), v1 refuses and names them. A picker can come later. |
| Transform | `base→overlay = inv(M_other) · M_anchor`, where each `M` maps its item's FoR into the REG coordinate system. This covers base = primary, base = secondary and "neither is identity". Both items in the same FoR → identity, allowed. |
| Deformable REG | Refused in v1 ("deformable registrations are not yet supported on bundles"). Can follow once plan-51 lands. |
| Second drop | Replaces the current overlay (resets rigid edits and the secondary W/L). One overlay at a time. |
| Eligible targets | MPR tabs that have a base volume and are **not** REG tabs (`reg_sop_uid == None`). Not supported: the radial viewer, dose-ref and MLC tabs. |
| Patient check | The REG's patient must be the tab's patient (`TabGroup`/patient key). A REG from another patient is refused. |
| Backend | The REG and its overlay series are fetched from the REG's own browser tab backend, carried in the payload. |
| Failure | Status line message plus an inline notice in the Overlay pane. Never `viewer.error`. |
| Removal | "Remove overlay" button in the Overlay pane clears `reg_*` state. The pane disappears again. |
| Workspace | Saved and restored as part of the bundle tab (phase 3). |

## Design

### Payload — `src/ui/tree_view.rs`

```rust
#[derive(Clone, Debug)]
pub struct RegDragPayload {
    pub browser_id: BrowserId,      // which browser tab / backend
    pub patient_key: String,        // for the patient check
    pub study_uid: String,
    pub series_uid: String,
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub label: String,              // e.g. "REG 2026-09-12 MR→CT", for the hover hint
}
```

- **Drag sources:** instance rows whose SOP class is Spatial Registration
  (the same condition as the "View Registration" entry, `instance_menu`).
  Series rows of modality REG also qualify when exactly one instance is known
  (reuse the `series_instance_entry` rule).
- The rows are `selectable_label`s that only sense clicks. Use
  `resp.interact(Sense::click_and_drag())` plus `dnd_set_drag_payload` only on
  REG rows. egui keeps clicks working below the drag threshold. Check that
  selection, multi-select and the context menu are unchanged.
- While the drag is active, paint a small floating label next to the pointer
  (`label`).
- **Context-menu fallback:** add "Overlay on active viewer" to `instance_menu`
  for REG instances. Enable it only when the active instance tab is eligible,
  and show the reason in the tooltip otherwise. Emits
  `TreeAction::OverlayRegistration(pi, si, ri, ii)`, which builds the same
  payload.

### Drop target — `src/ui/mpr_viewer/`

- In `MprViewer::show`, over the whole viewer rect: if
  `dnd_hover_payload::<RegDragPayload>()` is set, draw a highlight frame and a
  centred hint ("Drop to overlay *label*", or the refusal reason in red when
  the tab is not eligible).
- On `dnd_release_payload`, store it as `pending_reg_drop: Option<RegDragPayload>`.
  The viewer cannot spawn workers. The app drains it after `viewer.show(ui)` in
  `viewer_area.rs`, following the deferred-changes pattern.
- Make sure the release doesn't also act as a viewport click or pan end. The
  drag started in the tree, so no viewport drag gesture should be active.
  Verify this, especially `reg_edit_drag` and `geometry_drag`.

### Viewer state — `src/ui/mpr_viewer/mod.rs`, `viewer_volume.rs`

- `base_for_uid: Option<String>`: FoR of the base volume. The rtstruct worker
  already reads it (`rtstruct_worker.rs`, `frame_of_reference_uid`). Carry it
  through to the viewer in the series/rtstruct/dose ready paths that build
  bundle tabs. A dose-only tab uses the dose FoR.
- `reg_overlay_source: Option<RegOverlaySource { sop_uid, label, state: Loading | Ready | Failed(String) }>`.
  It holds the identity of the dropped REG, the token that guards stale
  results, and what the Overlay pane header shows.
- The Overlay pane's `is_visible` becomes
  `reg_secondary.is_some() || reg_overlay_source.is_some()`, so the pane shows
  a spinner while loading and the error if the load fails.
- `apply_reg_overlay`: for a dropped overlay, always switch to the Overlay
  pane. The user asked for it, unlike the REG-tab default that only replaces
  3D/MLC.
- New `clear_reg_overlay()`: resets `reg_secondary`, `reg_secondary_iop`,
  `reg_matrix_*`, `reg_adjustment`, `reg_edit_mode`, `reg_overlay_source`,
  and invalidates the viewports.
- Alternate base sets (KOS) and the fusion overlay are already mutually
  exclusive in `extract_slice_image`. Keep that, and show a note in the
  Overlay pane while an alternate base is selected.

### Worker — `src/app/reg_worker.rs`

New entry point next to `load_registration`:

```rust
pub(super) fn load_registration_overlay(
    backend, reg: RegRef /* study/series/sop/sop_class */,
    base_for_uid: Option<String>, base_series_uid: String,
    patients: Vec<Patient>, tab_idx: usize, tx, ctx,
)
```

1. Fetch the REG and parse **all** Registration Sequence items into
   `{ for_uid, series_uids, matrix, kind: Rigid | Deformable }`. Extend
   `parse_reg_seq_item` and share the matrix reader with `for_graph.rs` so
   the two don't drift.
2. Choose the anchor and the overlay item as described under *Decisions*. Pure
   function `select_overlay(items, base_for, base_series) -> Result<(anchor, other), RefuseReason>`,
   which gets unit tests.
3. Compose `inv = inv(M_other) · M_anchor` (base patient → overlay patient,
   the convention of `RegOverlayParams::matrix_inv`), and
   `fwd = invert_4x4(inv)`. A singular matrix → refuse.
4. Load the overlay series with the existing `decode_reg_series` +
   `build_reg_volume_spatial`. Do **not** send `RegParsed`, because that would
   start loading a primary series into the bundle tab.
5. Send `RegSecondaryVolumeReady { …, reg_sop_uid }`, or the new
   `RegOverlayFailed { tab_idx, reg_sop_uid, error }`.

### Task handling — `src/app/task_handler/rt.rs`

- `on_reg_secondary_volume_ready` / `on_reg_overlay_failed`: apply only if
  the tab at `tab_idx` is still an MPR tab whose `reg_overlay_source.sop_uid`
  matches. Otherwise drop the result: the tab was closed or reordered, or a
  newer drop replaced it. REG tabs keep their current behaviour (their token
  is `TabContent::Mpr::reg_sop_uid`).
- `on_reg_overlay_failed`: set the source state to `Failed`, update the status
  line, and leave `viewer.error` alone.

### App wiring — new `src/app/tree_actions/reg_overlay.rs`

`overlay_registration_on_tab(tab_idx, payload, ctx)`:
check eligibility and the patient, resolve the backend from
`payload.browser_id`, set `reg_overlay_source = Loading`, spawn the worker.
It is called from the drained `pending_reg_drop` and from
`TreeAction::OverlayRegistration`.

### Workspace (phase 3) — `workspace_export.rs`, `workspace_restore.rs`

Add an optional `reg_overlay { study, series, sop, sop_class }` to the MPR tab
recipe. Store the rigid adjustment and the secondary W/L the same way the REG
tab already does (`pending_reg_adjustment`, `pending_reg_secondary_wl`). On
restore, re-run `load_registration_overlay` once the base volume is ready.

## Phases

1. **Core, no drag yet.** Item parsing and `select_overlay` with tests, the
   worker entry point, task handling with the stale guard, viewer state, the
   Overlay pane loading/error/remove UI, and the "Overlay on active viewer"
   context-menu entry. Usable and manually testable on its own.
2. **Drag & drop.** Payload, drag sources on REG rows, the drop zone with
   hover hint and refusal message, and draining `pending_reg_drop`.
3. **Workspace persistence.**
4. *(Optional, later)* **Candidate list in the Overlay pane:** "Registrations
   for this frame of reference", built from the patient's REG index (plan-44
   registration graph). The user still picks, but no longer has to find the
   REG in the tree. The FoR filter from phase 1 makes this cheap to add.

## Tests (automated, machine-independent)

`select_overlay` and the matrix composition, using in-memory REG objects:

- base = identity item → overlay = other, `inv = inv(M_sec)` (same as today's
  REG tab)
- base = non-identity item → overlay = identity item, `inv = M_base`
- neither item is identity → `inv(M_other)·M_anchor`, checked on a known point
  round trip
- both items in the same FoR → identity transform
- no item matches the base FoR or series → `RefuseReason::NotThisFrame`
- FoR unknown, series match → accepted through the fallback
- > 2 eligible counterparts → `RefuseReason::Ambiguous`
- deformable item → `RefuseReason::Deformable`

## Manual test checklist

1. Open an RT Bundle (CT + RTSTRUCT + dose). Drag a REG whose primary is that
   CT onto the viewer. Hover shows the hint. On drop, the Overlay pane appears
   with a spinner, then the amber overlay matches the anatomy in all three
   planes. Contours and dose stay correct.
2. Same with a REG where the bundle CT is the *secondary*. The overlay is
   still aligned (this checks the matrix direction).
3. Drag a REG from another plan or CT (other FoR). Hover shows the refusal,
   the drop does nothing, and the bundle is untouched.
4. Drag a REG from another patient. Refused.
5. Drop a second valid REG. The overlay is replaced and rigid edits are reset.
6. "Remove overlay": the pane goes away and the image is back to the plain CT.
7. Close the tab while the overlay is loading. No panic, and no overlay
   appears in another tab.
8. Clicking, multi-selecting and opening the context menu on REG rows in the
   tree all work as before.
9. Context-menu "Overlay on active viewer" in MPR fullscreen or with the browser
   hidden gives the same result as dropping.
10. Opening a REG tab ("View Registration") works as before.
11. (Phase 3) Save the workspace with the bundle and overlay, reload it. The
    overlay, its W/L and its rigid edit come back.

## Risks

- **Tree row drag sensing** could change click or selection behaviour. It is
  limited to REG rows, and checklist item 8 covers it.
- **FoR not known** on some bundle tabs (for example data missing (0020,0052)).
  The series-UID fallback covers the common case. Otherwise the drop is
  refused, never guessed.
- **Memory:** a second full volume per bundle tab. Same cost as a REG tab, and
  freed on "Remove overlay".
- **`tab_idx` drift:** existing workers address tabs by index. The SOP-UID
  token makes this feature safe against it but does not fix the general
  pattern.
