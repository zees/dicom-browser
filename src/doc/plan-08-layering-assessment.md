# Plan 08 — Layering / File-Separation Assessment

Status: **assessment only** — no code has been moved. This document records where the
`app` / `ui` / `model` boundaries have blurred and the recommended migration order, so the
moves can be scheduled deliberately.

See also `src/ui/doc/three-panel-architecture.md` for the narrower three-panel UI design;
this document is the crate-wide layering view.

---

## 1. Intended layering

| Layer | Responsibility | Must NOT contain |
|---|---|---|
| `model/` | Pure domain data + CPU compute (geometry, windowing math) | egui widget/panel rendering |
| `backend/` | IO / networking / DICOM transport (`dimse`, `dicomweb`, `fhir`, `filesystem`, `tls`, `send_rs`) | egui, app state |
| `app/` | Owns `DicomBrowserApp`, drives the `eframe::App` loop, routes `TaskResult`, spawns background workers, wires `ui` ↔ `backend` ↔ `model` | reusable widgets |
| `ui/` | egui widgets / panels / dialogs / viewers | threads, sockets, DB, DICOM file parsing |

The overall split is sound. The problems below are leaks across it, not a wrong structure.

---

## 2. `app/` — three UI files that belong in `ui/`

These are pure egui rendering with no orchestration and should live under `src/ui/`.

| File | Lines | Why it is UI |
|---|---|---|
| `src/app/tabs.rs` | 890 | Tab-strip geometry + custom egui painting (rects, labels, close buttons, elision). No orchestration. |
| `src/app/splash.rs` | 241 | Splash-screen custom painting (CT gantry ring, logo, progress). |
| `src/app/recent_dialog.rs` | 134 | The "Open Recent" egui `Window`. |

**Move note:** `tabs.rs` and `recent_dialog.rs` are written as `impl DicomBrowserApp`
methods / use `super::` items, so this is not a pure `git mv`. Either keep them as free
functions taking the state they need (as `tabs.rs` mostly already does via
`show_instance_tabs`) or expose the needed `DicomBrowserApp` fields. Update the `mod`
declarations in `src/app/mod.rs`, add `pub mod` entries in `src/ui/mod.rs`, and repoint the
`use` paths.

**Edge cases — leave in `app/`:**
- `src/app/app_ui.rs` (815) renders the top menu bar / panels, but it *is* the
  `eframe::App::ui` entry point and the `handle_tab_actions` dispatcher → belongs in `app/`.
- `src/app/recent_items.rs` (355) is a SQLite (`rusqlite`) persistence store → really a
  data/store concern. Candidate to move to `backend/` (or a new `store/` module). Lower
  priority; it is app-private today and works fine where it is.

Everything else in `app/` is correctly placed: `mod.rs`/`types.rs` (app state + the
`TaskResult`/`TabContent` message plumbing), the `*_worker.rs` background DICOM-decode
threads, and the wiring files (`tree_actions`, `task_handler`, `navigation`, `local_files`,
`diff`, `trans_move`, `search`, `tls_prompt`, `temp_dir`, `zip_extract`).

---

## 3. `ui/` — non-UI logic that leaked in (the larger issue)

Several dialogs/tabs bury workers, parsers, or compute inside `ui/`. In most cases a sibling
worker **already exists** in `app/`, so this is partly duplication.

| File | Lines | Misplaced content | Target layer | Existing sibling |
|---|---|---|---|---|
| `src/ui/trans_move_dialog.rs` | 1153 | C-MOVE / STOW / local-send workers + transport/spec models | app + backend | `app/trans_move.rs` |
| `src/ui/get_updates_dialog.rs` | 1159 | Embedded webhook HTTP server, blocking FHIR fetches, FHIR parsing | backend | `backend/fhir/` |
| `src/ui/create_zip_tab.rs` | 1059 | Threaded zip worker, file IO, de-identification, filename sanitize | app | `app/create_zip_worker.rs` |
| `src/ui/sr_viewer.rs` | 515 | Full SR DICOM parser + `SrDocument` / `SrNode` model | dicomhelper / model | — |
| `src/ui/extract_data_tab.rs` | 630 | Extraction-request model, presets, CSV export | app / model | `app/extract_data_worker.rs` |
| `src/ui/diff_viewer.rs` | 492 | Tree diff / merge algorithm | app / model | `app/diff.rs` |
| `src/ui/connection_settings_dialog.rs` | 1011 | Echo / capabilities network state machines | backend / app | — |

The two biggest offenders are `trans_move_dialog.rs` and `get_updates_dialog.rs`: each is
> 1100 lines and mixes a full rendering surface with networking/threading that belongs
outside `ui/`.

### `mpr_viewer/` — keep the rendering, extract the math

The MPR viewer is the heaviest feature and mixes GPU/egui rendering with pure compute.
Keep `viewport_render.rs` and the `info_pane/*` panes (rendering); extract the compute:

| File | Lines | Compute to extract |
|---|---|---|
| `ui/mpr_viewer/three_d.rs` | 1504 | Iso-surface extraction + Otsu thresholding (compute half; the wgpu paint half stays) |
| `ui/mpr_viewer/structure_mesh.rs` | 1163 | SDF construction, marching tetrahedra, BVH build/traversal, ray-triangle (Möller–Trumbore) |
| `ui/mpr_viewer/slice_extraction.rs` | 523 | Slice sampling + dose-wash compositing |
| `ui/mpr_viewer/bev.rs` | 399 | Beam's-eye-view DRR projection |
| `ui/mpr_viewer/dvh.rs` | 131 | Dose-volume-histogram computation |
| `ui/mpr_viewer/geometry.rs` | 84 | Vector math (`dot3`/`cross3`/`voxel_to_patient`…) |
| `ui/mpr_viewer/types.rs` | 319 | Mostly view-state structs — borderline; largely fine to leave |

Target: a compute/geometry home under `model/` (e.g. `model/geometry`, `model/mesh`),
leaving `mpr_viewer/*` as thin rendering over it.

---

## 4. `model/` — minor couplings (mostly fine, low priority)

- `model/windowing.rs` (175) — `frame_to_color_image` / `hu_slice_to_color_image` emit
  `egui::ColorImage` (presentation); `compute_auto_window` is legitimate model. Optional:
  split the egui-emitting half into a presenter.
- `model/rt_bundle.rs` (112) — `RtBundleState` / `RtBundlePhase` carry
  app-orchestration/worker-progress state plus a `pi: usize` index into
  `DicomBrowserApp::patients` → really app state, not domain data.
- `model/overlay.rs` (96), `model/structures.rs` (137) — depend on `egui::Color32` for
  display fields (`color`, `visible`). Acceptable; a strict model layer would avoid even
  this, but it is only a value type.

No `model/` file contains egui widget/panel rendering; the coupling is limited to color /
image value types.

---

## 5. Recommended migration order

1. **`app` → `ui` moves** (`tabs`, `splash`, `recent_dialog`) — safe, mechanical, and
   directly answers the original concern. Do first.
2. **`ui` → existing sibling workers** (`create_zip`, `trans_move`, `extract_data`, `diff`)
   — deduplicate against the `app/*_worker.rs` files that already exist. Medium risk.
3. **`ui` → `backend`** (`get_updates` webhook/FHIR, `connection_settings` echo/capabilities)
   — networking out of dialogs. Medium risk.
4. **`ui` → `model`** (`sr_viewer` parser, `mpr_viewer` compute) — largest effort; requires
   splitting files. Do last.
5. **`model` tidy** (`windowing` split, `RtBundleState` relocation) — optional polish.

Each step should end with `cargo check` + `cargo clippy` clean and the app launching.

---

## 6. Guardrail (convention, not yet enforced)

After the moves, hold the boundary with a simple import checklist:

- `ui/` files must not import `std::thread`, `std::net`, `rusqlite`, or
  `dicom_object::open_file` (rendering only; hand off to a worker via a channel).
- `model/` files must not import egui widget APIs (`Color32` / `ColorImage` value types
  tolerated).

Start as a documented checklist here; promote to a CI grep/lint later if it drifts.
