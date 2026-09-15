# Plan 44 — Registration graph in the Series Overview

## Goal

When Spatial Registration objects (REG) relate image series of the patient, the
Series Overview shows those relations. Several registrations can form chains,
stars or circles; the view draws a directed graph laid out as a tree per
connected group, rooted at the group's **newest** series.

## Decisions (agreed with the user)

| Question | Decision |
|---|---|
| Presentation | A third view mode, **🔗 Registrations**, next to ▦ Grid / ☰ List. Indented tree of list rows per group; unregistered series follow as a grid. |
| Arrow meaning | **moving → fixed** (the DICOM meaning), independent of the tree's orientation; an arrow may point back toward the root. |
| Fetching | All REG instances are retrieved in the background once the series list is complete, and the parsed result is cached in the preview cache. |
| Deformable REG | Included, drawn dashed, chip `DEF`. |
| Opening | Clicking a link's chip offers "Open …" per REG, which opens the existing Registration viewer (by UID). |
| Frame-of-reference-only items | Linked to every image series in that frame; frames are read (one header per image series) only when such a REG exists. |
| Multi-item REGs (≥ 3 sides) | **Not** linked — reported as a registration problem. |

## Design

### Model — `src/model/registration_graph.rs`

- `ParsedRegistration { kind, fixed: RegSide, moving: RegSide, label, date, … }`,
  `RegSide { for_uid, series_uids }` (empty `series_uids` = frame-only side).
- `resolve_links(regs, series_frames) -> Vec<RegLink>`: series-level
  `moving → fixed` edges; frame-only sides expand through `series_frames`;
  self-links dropped.
- `build_forest(links, order) -> Vec<RegTree>`: `order` is the rows' newest-first
  order. Per connected component: root = newest member, breadth-first spanning
  tree (a star stays one level deep), children newest first, emitted in DFS
  pre-order for drawing. Non-tree pairs become `cross` links on the later node.
- `RegistrationState` (on `SeriesOverviewState`): parsed REGs, unusable REGs,
  failures, `series_frames`, the scanned/requested sets, `scanning`, and the
  resolved `links`. Everything keyed by UID, never by row index.

### Parsing — `src/app/series_overview/registrations.rs`

- Rigid (…66.1): exactly two Registration Sequence items. Fixed = the item with
  the identity matrix; if both/neither, the item in the REG's own frame of
  reference; otherwise unusable. Images → series via the REG's top-level
  reference sequences (`reg_worker::build_reference_maps`).
- Deformable (…66.3): the fixed set is the REG's own (registered) frame. Items
  whose Source Frame of Reference is that frame describe it; exactly one other
  item is the moving set. Without a fixed item carrying images, referenced series
  outside the moving set stand in, else the side is frame-only.
- Unusable results are cached with the reason; retrieval failures are not
  cached (retried next open).

### Scan orchestration

- `pick_up_registrations(tab_idx)` (tree_actions/series_overview.rs) runs after
  `SeriesOverviewQueryDone`, after a plan-43 refresh, and after each scan result.
  One scan per tab at a time: first REG series not yet scanned (or whose
  instance count changed), then — only if some REG is frame-only — image series
  whose frame is unknown. Both sets only grow, so the loop terminates.
- The scan has its own cancel handle (`series_reg_cancel`), cancelled by a fresh
  run; results are also generation-filtered.

### Cache — `src/preview_cache/registrations.rs`

Two tables in `series_preview.db`: `registration_links` (JSON payload per REG
SOP, `parse_gen = REG_GEN`) and `series_frame`. Swept by generation in `prune`,
dropped by `forget_archive` and `clear`; not LRU-evicted (tiny).

### UI — `src/ui/series_overview/registrations.rs`

- Each node is the ☰ list row (same click / double-click / ⋮ menu), indented by
  depth; an elbow connector runs from the parent's stem, dashed if every REG on
  the edge is deformable.
- A chip on the connector: `REG ↑` / `DEF ↓` / `2× ↕`. ↑ = this (lower) series is
  the moving one. Tooltip lists each REG and its series pairs; the chip's menu
  opens a REG (`SeriesOverviewAction::OpenRegistration` →
  `open_registration_view_by_uid`).
- Cross links: a line `↺ also [REG →] <series>` under the row.
- Filter: a whole group is shown when any member matches. "Group by study" is
  disabled in this mode (trees span studies).
- Header: spinner while scanning; "⚠ N registration problem(s)" with reasons.

## Not in scope

- REGs with three or more sides (stars inside one REG).
- Linking series that merely share a frame of reference without a REG.
- Showing the transform itself (matrix values) in the overview.
