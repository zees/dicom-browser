# Plan 11 — Group ROIs by source of origin in the MPR viewer

## Context

When a user selects **View** on a Key Object Selection (KOS), `load_kos_into_mpr`
([src/app/kos_worker.rs](../app/kos_worker.rs)) traverses the KOS references,
evaluates every referenced instance for viewability, and composites all resulting
structures — from DICOM **Segmentation (SEG)** series and one or more **RT
Structure Sets (RTSTRUCT)** — into a *single flat list* of `Structure3D` sent via
one `Structures3DReady` message. The ROIs pane then shows that flat list.

The problem: when contours originate from **more than one source** (e.g. a SEG
series plus an RTSTRUCT, or several RT Structure Sets), the flat list gives the
user no indication of *where each contour came from*. This is confusing.

**Goal:** In the ROIs view, when there is more than one source of origin, present
the ROIs grouped under collapsible top-level entries, each headed by the
originating modality. When there is only one source, keep the current flat list.

**User-chosen behaviour (confirmed):**
- Group header text = **modality code only** (`RTSTRUCT`, `SEG`). Two RT Structure
  Sets both show `RTSTRUCT`, distinguished by their contents.
- Groups start **collapsed**.
- (Added nicety) the source's own name is shown as a **hover tooltip** on the
  header so the exact origin is still recoverable despite the terse label.

Grouping is **display-only**: the backing `viewer.structures` Vec and all
index-parallel side-arrays (`structure_dvh_selected`, `structure_volume_mm3`,
`dvh_cache`, `StructureMaskCache.per_structure`, …) are left untouched and every
row keeps addressing its data by its original stored index `i`. This is required
because every consumer (structure_masks, structure_cache, viewport_render,
dvh_pane, three_d_pane, mlc_pane) assumes index `i` identifies the same ROI across
all arrays.

## Changes

### 1. Model — add source provenance ([src/model/structures.rs](../model/structures.rs))

Add a `StructureSource` descriptor and attach it to every structure:

```rust
#[derive(Clone, Default)]
pub struct StructureSource {
    /// Originating DICOM modality, e.g. "RTSTRUCT" or "SEG". Empty when unknown.
    pub modality: String,
    /// Human-readable name of the source object (RT Structure Set Label / SEG
    /// series description); shown as a tooltip to disambiguate sources sharing a
    /// modality. May be empty.
    pub label: String,
    /// Stable grouping key — structures sharing this key came from the same
    /// source object/series. RTSTRUCT → SOP Instance UID; SEG → Series Instance UID.
    pub key: String,
}
```

- Add `pub source: StructureSource` to `Structure3D` (line ~174).
- Re-export `StructureSource` from [src/model/mod.rs](../model/mod.rs) (the
  `pub use structures::{…}` block).

### 2. Stamp the source in the two materializers

There are exactly **two** `Structure3D { … }` construction sites; both must set
the new field. Rather than a `Default`, thread the descriptor through (there is no
`Default` impl for `Structure3D`).

**[src/app/rtstruct_worker.rs](../app/rtstruct_worker.rs)**
- Add `sop_uid: String` to `ParsedRtStruct`; populate it in `parse_rtstruct`
  (line ~342) by reading SOP Instance UID `(0008,0018)` — add a
  `TAG_SOP_INSTANCE_UID` const and read via the existing `prim_str`/`element_opt`
  pattern already used for `ss_label`.
- Change `materialize_structures(..)` (line ~775) to take an extra
  `source: &StructureSource` and set `source: source.clone()` on the struct built
  at line ~858.
- In `load_rtstruct_into_mpr` (single-source path, line ~120) build
  `StructureSource { modality: "RTSTRUCT", label: parsed.ss_label.clone(),
  key: rtstruct_sop_uid.clone() }` (the SOP UID is already a fn parameter) and
  pass it.

**[src/app/seg_worker.rs](../app/seg_worker.rs)**
- Add `series_uid: String` and `series_description: String` to
  `ParsedSegInstance`; populate them in `parse_seg_instance` (line ~215) using
  `prim_str(obj, TAG_SERIES_INSTANCE_UID)` (const already exists, line 60) and
  `prim_str(obj, TAG_SERIES_DESCRIPTION)` (const already exists, line 29).
- Change `materialize_segments(..)` (line ~637) to take
  `source: &StructureSource` and set it on the struct built at line ~649.
- In `load_seg_into_mpr` (line ~68) build `StructureSource { modality: "SEG",
  label: series_description.clone(), key: series_uid.clone() }` (series UID is a
  fn parameter) and pass it.

**[src/app/kos_worker.rs](../app/kos_worker.rs)** — the primary scenario
- In the materialize loops (lines ~227–236) construct a per-parsed-object source:
  - SEG: `{ modality: "SEG", label: parsed.series_description.clone(),
    key: parsed.series_uid.clone() }` — keying on the SEG *series* UID means
    multiple SEG instances of the same series collapse into one group ("a Series
    of Segmentation instances").
  - RTSTRUCT: `{ modality: "RTSTRUCT", label: parsed.ss_label.clone(),
    key: parsed.sop_uid.clone() }` — each structure set is its own group.
- Pass the descriptor into the respective `materialize_*` calls.
- Fallback if a source key is empty (unresolved UID): use a synthetic per-loop
  key (e.g. `format!("seg-{i}")` / `format!("rtstruct-{i}")`) so distinct sources
  never accidentally merge.

### 3. UI — group the ROI table ([src/ui/mpr_viewer/info_pane/roi_table.rs](../ui/mpr_viewer/info_pane/roi_table.rs))

Add a shared grouping helper (module-private):

```rust
struct SourceGroup { modality: String, label: String, indices: Vec<usize> }

fn group_by_source(structures: &[Structure3D]) -> Vec<SourceGroup> {
    // first-seen order over structures; bucket by source.key
}
```

Apply to **both** renderers. Note: the sidebar ROIs pane routes to
`render_roi_table_compact` (see [info_pane/mod.rs:374](../ui/mpr_viewer/info_pane/mod.rs#L374));
`render_roi_table` (grid) is the registered `plugin.render`. Update both so they
stay consistent.

- If `group_by_source(..).len() <= 1` → render exactly as today (flat list).
- Otherwise, for each group render a top-level collapsible header:
  - `render_roi_table_compact`: wrap each group in an outer
    `egui::collapsing_header::CollapsingState::load_with_default_open(.., false)`
    (**default closed**) whose header label is `group.modality`, with
    `.on_hover_text(&group.label)` when the label is non-empty; the body iterates
    `group.indices` and renders each existing per-ROI row. Extract the current
    per-row rendering (the inner `CollapsingState` at lines ~72–101) into a helper
    that takes the global index `i` so it can be called from both the flat and
    grouped paths. Give the per-ROI `make_persistent_id` a group-independent salt
    (keep `("roi_compact", i)`) so collapse state is stable.
  - `render_roi_table` (grid): render one `egui::CollapsingHeader` per group
    (default closed) containing a `Grid` (unique `id`/salt per group) with only
    that group's rows. To index arbitrary subsets safely without borrow
    conflicts, convert this fn to the snapshot + deferred-changes pattern already
    used by the compact renderer (build row snapshots up front, collect
    `vis_changes`/`dvh_changes` keyed by global `i`, apply after the closures).
- **Critical:** in every read/write keep the *stored* index `i` as the key
  (`viewer.structures[i]`, `structure_dvh_selected[i]`, etc.). Never renumber by
  group position.

## Files touched
- [src/model/structures.rs](../model/structures.rs), [src/model/mod.rs](../model/mod.rs)
- [src/app/rtstruct_worker.rs](../app/rtstruct_worker.rs)
- [src/app/seg_worker.rs](../app/seg_worker.rs)
- [src/app/kos_worker.rs](../app/kos_worker.rs)
- [src/ui/mpr_viewer/info_pane/roi_table.rs](../ui/mpr_viewer/info_pane/roi_table.rs)

No changes needed to `set_structures`, the parallel side-arrays, or any downstream
consumer — the new field is additive and grouping is display-only.

## Verification
- `cargo build` and `cargo clippy` clean.
- `cargo test` — note two Windows filesystem tests fail pre-existing (see memory
  `windows-test-failures`); not a regression.
- Manual (use the `run` / `verify` skill to launch the app):
  1. Open a KOS that references **multiple sources** (e.g. two RT Structure Sets,
     or a SEG series + an RTSTRUCT), select **View**, open the **ROIs** pane →
     expect collapsible top-level entries headed `RTSTRUCT` / `SEG`, collapsed by
     default, each unfolding to its ROIs; hovering a header shows the source name.
  2. Open a **single** RTSTRUCT or SEG series → expect the flat ROI list,
     unchanged from current behaviour (no top-level grouping header).
  3. Confirm ROI visibility checkboxes, DVH selection, volumes, and 3D/DVH panes
     still act on the correct ROI after grouping (index integrity).
