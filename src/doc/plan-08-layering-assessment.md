# Plan 08 — Layering / File-Separation Assessment

Status: **steps 1–3 implemented** (see git history: `chore: initial refactoring`,
`refactor: extract non-UI logic …`, `refactor: move FHIR update networking …`).
Steps 4–5 remain as optional follow-ups. This document records where the
`app` / `ui` / `model` boundaries had blurred, what moved, and what is left.

See also `src/ui/doc/three-panel-architecture.md` for the narrower three-panel UI
design; this document is the crate-wide layering view.

---

## 1. Intended layering

| Layer | Responsibility | Must NOT contain |
|---|---|---|
| `model/` | Pure domain data + CPU compute (geometry, windowing math) | egui widget/panel rendering |
| `backend/` | IO / networking / DICOM transport (`dimse`, `dicomweb`, `fhir`, `filesystem`, `tls`, `send_rs`) | egui, app state |
| `app/` | Owns `DicomBrowserApp`, drives the `eframe::App` loop, routes `TaskResult`, spawns background workers, wires `ui` ↔ `backend` ↔ `model` | reusable widgets |
| `ui/` | egui widgets / panels / dialogs / viewers | threads, sockets, DB, DICOM file parsing |

The overall split is sound; the problems below were leaks across it.

**Dependency-direction note.** `ui` and `app` are sibling private modules under the
crate root, so `ui` *can* name `pub(crate)` items in `app` (it already does — e.g.
`crate::app::TempDirGuard`). What `ui` cannot see are `app`'s `pub(super)` types
(`TabContent`, `ViewerTab`, `RecentItem`). Regardless of visibility, the cleaner
direction is `ui → backend`/`model`/`dicomhelper`, so extracted logic was routed
there rather than into `app` (workers that are only ever spawned *from* `app` are the
exception — those went to `app`).

---

## 2. `app/` → `ui/` — three UI files (DONE)

Pure rendering that lived in `app` now lives in `ui`; only app-state orchestration
stayed behind.

| Was | Now |
|---|---|
| `app/splash.rs` (`impl DicomBrowserApp`) | **`ui/splash.rs`** — free `show_splash(ui, progress, logo_texture)`; deleted from `app` |
| `app/tabs.rs` (890 lines, mixed) | visual toolkit → **`ui/tab_strip.rs`** (geometry, palette, tab-shape, baseline, `area_title_tab`, `show_loading_spinner`); the `TabContent`/`TabAction` dispatch stays in `app/tabs.rs` |
| `app/recent_dialog.rs` (mixed) | window rendering → **`ui/recent_dialog.rs`** (over a borrowed view model, returns the activated index); store query + `open_recent_item` orchestration stays in `app/recent_dialog.rs` |

`tabs.rs` and `recent_dialog.rs` could not move wholesale because they render
app-owned state (`TabContent`, `RecentItem`, both `pub(super)`); the reusable UI was
extracted and a thin app-side dispatcher left behind.

**Left in `app/` deliberately:** `app/shell/` (it *is* the `eframe::App::ui` entry
point — every function there is `impl DicomBrowserApp`; it was `app_ui.rs`, renamed
so it no longer reads as a rival to `ui/`). `recent_items.rs` (SQLite store) is
still a data/store candidate for `backend` — not moved.

**Follow-up (done):** the folder-watch / change-feed pumps moved out of the shell
into `app/folder_watch.rs` and `app/change_poll.rs`, next to the state they drive.
The FHIR views (`ui/fhir_subscriptions_dialog.rs`, `ui/fhir_notifications_view.rs`)
no longer take `&mut FhirState`: they render over borrowed views
(`FhirSubscriptionsView`, `FhirInbox`) and return what the user asked for
(`FhirSubscriptionOp`s, a `PatientRequest`), which the app applies — the
`recent_dialog` pattern. The remaining `ui → app` names (`TabId`, `TempDirGuard`,
`deface_coverage` types, `structures_from_rtstruct_standalone`) are `pub(crate)`
handles/data, tolerated per the dependency-direction note above.

---

## 3. `ui/` → `backend` / `dicomhelper` / `model` (DONE)

Workers, parsers, and serialization that the dialogs called inline were moved to a
layer `ui` may depend on. Actual landings (the doc's earlier "→ app" targets were
revised per the dependency-direction note above):

| Source (ui) | Extracted | Landed in |
|---|---|---|
| `diff_viewer.rs` | diff/merge algorithm + row model | **`dicomhelper/diff.rs`** |
| `extract_data_tab.rs` | tag/scope/row model, presets, CSV serialization | **`model/extract_data.rs`** |
| `create_zip_tab.rs` | zip-writing worker (`ZipEntry`/`ZipResult`/`run_zip`) | **`backend/zip_writer.rs`** (egui-free via a `notify` callback) |
| `trans_move_dialog.rs` | transfer specs + `TransMoveUpdate` | **`backend/trans_move.rs`** |
| `trans_move_dialog.rs` | the transfer worker (`run_*`, spawn) | **`app/trans_move_worker.rs`** (only ever spawned from `app`) |
| `get_updates_dialog.rs` | webhook listener, Patient fetch, subscription CRUD, FHIR-JSON parsing | **`backend/fhir/updates.rs`** |
| `connection_settings_dialog.rs` | echo-by-connection dispatch | **`backend::echo_connection`** |

Line reductions: `trans_move_dialog.rs` 1153→499, `get_updates_dialog.rs` 1159→823,
`diff_viewer.rs` 492→279.

**Left in `ui/` deliberately (legitimate rendering / dialog-owned infra):**
- `get_updates_dialog.rs` — the local socket *bind* + `WebhookServer` handle
  (the dialog owns its listener's lifecycle); rendering of update details.
- `connection_settings_dialog.rs` — thread-spawn + result → display-state
  (`EchoState`/`CapabilitiesState`) mapping is normal async UI orchestration; the
  actual echo/capabilities network calls were already in `backend`.
- `create_zip_tab.rs` — `collect_entries`, `sanitize`, and the native save dialog
  (archive layout is built from the tab's tree; the pure zip writing moved out).
- `extract_data_tab.rs` — clipboard/table-selection and the native save dialog.

---

## 4. `mpr_viewer/` compute (NOT DONE — follow-up)

Keep `viewport_render.rs` and the `info_pane/*` panes; extract the compute to a
`model/geometry`/`model/mesh` home:

| File | Lines | Compute to extract |
|---|---|---|
| `ui/mpr_viewer/three_d.rs` | 1504 | iso-surface extraction + Otsu thresholding (compute half; the wgpu paint half stays) |
| `ui/mpr_viewer/structure_mesh.rs` | 1163 | SDF, marching tetrahedra, BVH, ray-triangle |
| `ui/mpr_viewer/slice_extraction.rs` | 523 | slice sampling + dose-wash compositing |
| `ui/mpr_viewer/bev.rs` | 399 | beam's-eye-view DRR projection |
| `ui/mpr_viewer/dvh.rs` | 131 | dose-volume-histogram computation |
| `ui/mpr_viewer/geometry.rs` | 84 | vector math (`dot3`/`cross3`/`voxel_to_patient`…) |

Also still open: `sr_viewer.rs` carries a full SR DICOM parser + `SrDocument` model
that belongs in `dicomhelper`/`model`.

## 5. `model/` — minor couplings (NOT DONE — optional polish)

- `model/windowing.rs` — `frame_to_color_image`/`hu_slice_to_color_image` emit
  `egui::ColorImage`; optional split into a presenter.
- `model/rt_bundle.rs` — `RtBundleState`/`RtBundlePhase` carry app state + a `pi`
  index into `DicomBrowserApp::patients`.
- `model/overlay.rs`, `model/structures.rs` — depend on `egui::Color32` for display
  fields; acceptable.

---

## 6. Migration order — status

1. **`app` → `ui`** (`splash`, `tabs`, `recent_dialog`) — ✅ done
2. **`ui` → workers/model** (`create_zip`, `trans_move`, `extract_data`, `diff`) — ✅ done
3. **`ui` → `backend`** (`get_updates` FHIR/webhook, `connection` echo) — ✅ done
4. **`ui` → `model`** (`sr_viewer` parser, `mpr_viewer` compute) — ⬜ largest; do last
5. **`model` tidy** (`windowing` split, `RtBundleState` relocation) — ⬜ optional polish

---

## 7. Guardrail (convention, not yet enforced)

- `ui/` files should not import `std::net`, `rusqlite`, or `dicom_object::open_file`,
  and should not implement blocking HTTP or spawn transfer/zip/webhook workers —
  hand off to a `backend`/`app` function. (Local UI concerns like a native file
  dialog, clipboard, or a self-owned listener socket are fine.)
- `model/` files should not import egui widget APIs (`Color32`/`ColorImage` value
  types tolerated).

Start as a documented checklist here; promote to a CI grep/lint later if it drifts.
