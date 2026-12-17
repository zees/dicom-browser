# dicom-browser

Desktop DICOM query/retrieve browser and RT viewer. Rust 2024, egui/eframe 0.37
(immediate-mode GUI, wgpu), dicom-rs 0.10 for DICOM. A cargo workspace: the app
(root package, one binary) plus `crates/phantom` and `crates/dicom-trace`.

## Architecture

Immediate-mode UI on the main thread; anything slow runs on worker threads that send
`TaskResult` messages (`src/app/types.rs`) back over an `mpsc` channel and call
`ctx.request_repaint()`. The UI drains them in `src/app/task_handler.rs`. Never block
the UI thread on network/disk.

- `src/app/` — application logic and the workers (`*_worker.rs`: series, rtstruct,
  seg, kos, dose, reg, rtplan, trans_move, …). `tree_actions.rs` maps tree context-menu
  actions to workers; `tabs.rs` owns the tab system. `shell/` is the
  `eframe::App` frame loop (menus, panels, dialogs wiring): UI code that needs
  `&mut DicomBrowserApp` lives in `app`, pure views in `src/ui`.
- `src/backend/` — `DicomBackend` trait (`mod.rs`) with DIMSE, DICOMweb, filesystem,
  and FHIR implementations. Workers only talk to `Arc<dyn DicomBackend>`.
  `references.rs`: `ReferenceQueryable` resolves SOP→study/series from the local index.
  The filesystem backend keeps one SQLite index per root folder
  (`cache_dir()/fs_index/<hash>.db`, `filesystem/index_files.rs`; schema in
  `filesystem/db/schema.rs`, versioned by `PRAGMA user_version`; plan-84).
- `src/model/` — UI-independent data model: `ImageVolume`, `Structure3D`
  (`structures.rs`), overlays, RT plan/bundle, windowing.
- `src/ui/` — egui views. `mpr_viewer/` is the MPR viewer (viewports, slice
  extraction, structure cache/masks/mesh, DVH, 3D, BEV, `info_pane/` for the
  ROI/DVH/markers/… panes — most panes have a full and a compact sidebar renderer).
- `src/dicomhelper/` — DICOM file/diff/SOP-class utilities.
- `src/config.rs` — `config_dir()`: `%APPDATA%\dicom_browser` (Windows),
  `~/.config/dicom_browser` (Linux). Holds `connections.toml`, `logs/`.
  `cache_dir()` (`%LOCALAPPDATA%\dicom_browser\cache`) holds bulky caches, incl.
  the folder indexes.
- `src/doc/` — implementation plans (`plan-NN-*.md`); `doc/` — user documentation.
- `crates/phantom/` — procedural head phantom + CT renderer (plan-58). Pure
  library: **no egui, no dicom-rs** (keep it that way; DICOM export and viewer
  conversion live in the app: `model/phantom.rs`, `app/phantom_worker.rs`).
  Built with `opt-level = 3` even in dev, so its tests are fast.
- `crates/dicom-trace/` — passive DICOM connection debugger core (plan-65):
  pcap/pcapng source, TCP reassembly, DIMSE and HTTP/1.1 (DICOMweb, `http/`)
  dissection, `TraceStore`. **No
  egui** (dicom-rs is allowed: PDU and dataset decoding are its job). Tests run
  on synthetic captures (`tests/common/`); `examples/trace_dump.rs` prints a
  capture's decoded traffic. libpcap/Npcap is loaded at runtime (never linked):
  `source/live/ffi.rs` is the crate's only `unsafe` code (`#![deny(unsafe_code)]`
  elsewhere) — keep it that way.

## Invariants (bugs live here)

- **Structure index `i` is identity.** `MprViewer.structures` is a `StructureSet`
  (`ui/mpr_viewer/structure_set.rs`): structure `i`, its `StructureState`
  (DVH selection, volume, deferral, visibility-touched) and its mask-cache mesh
  share the index, as do the DVH/conformity caches (`DvhState`, grown lazily,
  cleared on every replace). The type keeps them in step: `replace` is the only way
  to change the list, and no `&mut` slice is handed out, so nothing can sort or
  filter it. Keep it that way — no `push`/`retain`/`sort` on `StructureSet`, and a
  new per-structure value goes into `StructureState`, not a side `Vec`. UI-level
  grouping/sorting must be display-only and keep addressing by the stored index.
- **MLC layer index `l` is identity.** `beam.mlc.layers[l]` is keyed by position
  to `cp.mlc_leaf_positions_mm[l]`, to `MlcStrip::pair[l]` and to every per-layer
  side-array (visibility toggles, `moving_leaves_per_layer`, the fluence layout).
  A conventional MLC has one layer; a stacked dual-layer one has two, and they
  sit **in series along the beam**, so the delivered aperture is their
  *intersection*, never their union or sum. Never reorder or filter `layers`
  without updating every consumer; UI ordering must stay display-only.
- **Not every series is a stack.** A *radial* series has no slice axis: its images are
  planes rotated about a shared axis (one IOP cosine identical on every instance, the
  other sweeping evenly). `SliceLocation` and `IPP · normal` are non-monotonic there,
  so stacking it produces garbage and no volume exists. `model::detect_radial` catches
  it in `finalize_completed_mpr_builds` — the first point where every instance's IOP is
  known, since the archive index has no IOP — and swaps the tab to
  `TabContent::Radial` / `ui::radial_viewer`. Keep detection strict: a false positive
  routes an ordinary series away from MPR, which is far worse than a missed radial set.
- **Two coordinate frames.** DICOM data is in patient mm; the MPR viewer works in
  MPR-local mm = patient mm − `origin_mm` (the volume origin). The `materialize_*`
  functions in the workers do the shift exactly once. Mixing frames or double-shifting
  is the classic geometry bug.
- **`ImageVolume`/`SegMask` layout** is `[nz, ny, nx]` with `spacing = (dz, dy, dx)`;
  SEG masks are resampled onto patient-axis-aligned grids (increasing index =
  increasing patient coordinate, regardless of source IOP).
- **A volume's Z index is not a frame index.** When a series is missing instances,
  `ImageVolume::build` lays the frames out on the lattice their `ImagePositionPatient`
  values actually lie on (`model::slice_lattice`) and leaves the unclaimed slots
  blank, so nothing gets pulled down into a missing slice's place. `slice_source`
  then maps Z → `SliceOrigin`, and every per-slice side array (`slice_sop_uids`, …)
  must be re-indexed through it. It is `None` — identity — for a complete stack.
  Only `SliceOrigin::Instance` names a real instance: with the *Image → Missing
  slices* setting on, a one-slice gap holds a neighbour's pixels
  (`ImageVolume::fill_single_slice_gaps`) but is still `Copied`, never `Instance` —
  nothing may attribute a copied slice to the instance it was copied from.
  And Z positions come from `ImageVolume::geometry` (`VolumeGeometry`), never
  `z · dz`: the slice axis may be non-uniform (plan-76 — a stack acquired in 5 / 3 /
  5 mm zones keeps one slot per image at its own IPP). Convert with `slot_to_mm` /
  `mm_to_slot` / `voxel_to_patient` / `patient_to_voxel`; `uniform_step_mm()` is
  `None` on such an axis and must be handled. `finest_step_mm()` /
  `resolution_hint_mm()` are resolution hints for grids built in patient mm, never
  positions. Consumers that need a uniform lattice (marching cubes, DVH) use
  `ImageVolume::uniform_resampled()` — a derived volume, never displayed as acquired.
  Reformats are drawn on `VolumeGeometry::reformat_raster()`.
- **`Structure3D.geometry`** is either `Contours` (RTSTRUCT) or `VoxelMask` (SEG);
  downstream code must handle both — they reconstruct into the same mesh type.
- **Viewer tabs are addressed across frames by `TabId`, never by position.**
  `instance_tabs` positions shift when a tab closes. Anything that outlives a
  frame (a `TaskResult`, a worker's arguments, `tab_pending`) holds the tab's
  `TabId` and resolves it with `tab_mut`/`tab_by_id`/`tab_idx_by_id` when used;
  `None` means the tab was closed and the result is dropped. Positions
  (`active_tab`, `TabAction`, patient groups) are fine within one frame. New
  tabs go through `push_tab`, removals through `remove_tab` (`app/tab_ids.rs`).
- **Browser-tree nodes, likewise, by identity across frames.** A tree position
  `(pi, si, ri, ii)` is valid within one frame only: reloads, partial merges and
  the folder watcher insert, remove and re-sort rows. Anything that outlives the
  frame names the node by UID — `StudyKey` in a `TaskResult`, `NodeKey` in
  state (resolved with `BrowserTab::find_node`), `InstanceRef`, or plain UIDs —
  and treats a failed lookup as "gone", dropping the result. Browser tabs
  themselves go by `BrowserTab::id`. `TreeAction` may carry positions (produced
  and consumed in one frame); selection and expansion are kept in step by
  `TreeCursor`; `SearchMarks` is positional and cleared on every reshape.
- Workers signal completion carefully: streamed-frame paths need
  `SeriesViewerTotal`/`SeriesViewerDone`; in-memory volumes use `MprVolumeReady` and
  must NOT send `SeriesViewerDone` (it would rebuild from an empty frame inbox).

## Conventions

- DICOM tags come from `dicom_dictionary_std::tags` (`tags::IMAGE_POSITION_PATIENT`).
  A local `const TAG_*` only for a private tag or a parse-stop marker, and then
  defined from the dictionary constant where one exists, never a fresh literal.
  Read attributes with `dicomhelper::read` (`prim_str`, `str_at`,
  `sequence_items`, `int_at`, `float_at`, `floats_at`) — don't add a local
  copy. Parse leniently: missing/bad attributes degrade with a `warn!`/`debug!`
  log, they don't panic. DICOM parsers that return DICOM-level data live in
  `dicomhelper` (RT ones in `dicomhelper::rt`), not in the worker files; `model`
  stays free of dicom-rs.
- egui: mutate state only after closures return (snapshot + deferred-changes pattern)
  to avoid borrow conflicts; stable widget ids via `id_salt`/`make_persistent_id`.
- Logging (plan-86): `tracing` is the bus (`src/logging/`); new code uses `tracing::`
  macros, existing `log::` calls reach it through the bridge. Span fields may carry
  connection names, hosts, AE titles, counts, SOP classes and status codes — never
  patient demographics or study/series/instance UIDs (logs and the optional OTLP
  export get shared). Spawn worker threads through `app/spawn.rs`, and carry the
  context into a thread pool with `logging::TraceContext`, so spans propagate.

## Workflow

- Verify with `cargo build`, `cargo clippy --workspace --all-targets`,
  `cargo test --workspace` (plain `cargo test` skips the `crates/*` members). The suite is
  machine-independent; tests that need real clinical files are opt-in via env var
  (`KO_TEST_FILE`, `SEG_TEST_FILE`, `TRACE_TEST_PCAP`, `METAIMAGE_MANIFEST_DIR`) and no-op when unset. Keep it that way — never
  hardcode a fixture path. Two DIMSE tests are `#[ignore]`d without dcmtk `storescp`.
- GUI changes are verified **manually by the user** — give a test checklist, don't
  automate the GUI. See `.claude/skills/`: `verify` (protocol), `run` (launching),
  `find-test-data` (locating datasets in the filesystem index).
