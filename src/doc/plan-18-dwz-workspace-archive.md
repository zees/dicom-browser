# plan-18: Self-contained Workspace Archive (`.dwz`)

## Context

Workspaces today are a *recipe* (JSON) that re-fetches DICOM data from the original
archives on load. That's fine for local, short-lived use — but useless for **archiving or
exchanging** a workspace, because the remote archives may be gone, moved, or unreachable
later. This feature adds a **self-contained export**: a `.dwz` (DICOM Workspace Zipped)
file that bundles the workspace recipe **plus every DICOM file needed** to reconstruct all
open viewer tabs. Loading a `.dwz` needs no remote archives — everything is served from
the bundle, exactly like opening a plain DICOM zip today. Loading a plain `.json` keeps
working as before.

This extends the completed base workspace feature (save/load/recent + restore of Series,
RTSTRUCT, SEG, KOS, REG, RTDose, Attribute, SR, FHIR, Diff — see `src/workspace/`,
`src/app/workspace_ops.rs`, `src/app/workspace_restore.rs`).

## Decisions (confirmed)

- **Bundle scope:** per-connection, complete. Wrap each connection's backend once and
  bundle every instance fetched on it. Guaranteed complete/loadable; may include studies
  browsed then closed (larger archive). Per-tab scoping was rejected because follow-up
  workers re-grab the connection backend and would bypass a per-tab recorder, silently
  under-including files.
- **De-identification:** none — copy DICOM verbatim, matching the existing Create Zip
  export (`DeidMode::None`).
- **UI:** a distinct *Export Self-contained Workspace (.dwz)…* File-menu item, separate
  from the quick *Save Workspace…* (JSON). Load auto-detects `.json` vs `.dwz`.

## The hard problem: what to bundle

Viewer state alone is **not** a complete file manifest. `slice_sop_uids` (background
slices) lacks study/series/class; SEG/KOS tabs record neither their source series nor the
overlay objects; REG's secondary series and KOS alt-bases are not retained. Re-deriving
these per-modality (duplicating `parse_referenced_images` / `parse_source_series` /
`collect_references`) would be fragile.

**Chosen approach — a recording backend decorator.** Every instance a tab needs is fetched
through its `Arc<dyn DicomBackend>` (`get_instance` / `get_instance_object[_until]` /
`get_series_objects`). Wrap each browser tab's backend at connect time in a
`RecordingBackend` that delegates every call and records the full
`(study, series, sop, sop_class)` of each fetched instance into a shared set. This
captures **exactly** what the session loaded — SEG source images, KOS references, REG
secondary, alt-bases, and all follow-up workers included — with **no worker changes**.
De-risked: there are no `DicomBackend` downcasts or concrete-type matches in the app, so
wrapping is safe.

## `.dwz` layout

A zip:
```
workspace.json            # the existing Workspace recipe (schema unchanged)
data/<sop_uid>.dcm        # every bundled DICOM instance, flat, keyed by SOP UID
files/<n>.dcm             # originals of local-file diff/attribute sources (if any)
```
Layout inside `data/` is irrelevant to resolution: the filesystem backend indexes
recursively and resolves any instance by **SOP UID within the root**
(`file_path_for_sop_in_root`), so all tabs resolve against the one extracted archive.

## Export flow (new `src/app/workspace_export.rs`, background)

1. Build the recipe with the existing `gather_workspace(...)`.
2. Union the recorded instance sets from every browser tab's `RecordingBackend`.
3. Retrieve each instance via `backend.get_instance(study, series, sop, sop_class)` (real
   path for filesystem, temp file for remote) → `ZipEntry { archive_path:
   "data/<sop>.dcm", source: path }`. Copy any local diff/attribute files → `files/`.
4. Serialize `workspace.json` to a temp file → one more `ZipEntry`. (Rewrite local-file
   diff side paths to their `files/<n>.dcm` names.)
5. Reuse **`backend::zip_writer::run_zip(entries, dest, tx, notify)`** unchanged to write
   the archive; drive progress like `CreateZipTab` (dedicated mpsc + progress dialog).
   Retrieval + zipping run off the UI thread, buffered through a shared `TempDirGuard`.

Reuse: `run_zip`/`ZipEntry`/`ZipResult` (`src/backend/zip_writer.rs`), `TempDirGuard`
(`src/app/temp_dir.rs`), `DicomBackend::get_instance` (`src/backend/mod.rs`), the
retrieve/query pattern from `src/app/create_zip_worker.rs`.

## Load flow (extend `src/app/workspace_restore.rs`)

1. Detect `.dwz` by extension in the Load handler.
2. `crate::app::zip_extract::extract_zip_to_temp(path)` → `TempDirGuard` (reused as-is).
3. Parse `workspace.json` from the extract dir.
4. Synthesize `Connection::FileSystem(FileSystemConfig::new(extract_dir))` →
   `crate::backend::build_backend(conn)` → one `BrowserTab` with that backend; store
   `Arc<TempDirGuard>` in `BrowserTab::backend_zip_guard` (set **after** connect — see the
   `on_zip_extracted` ordering note in `task_handler/misc.rs`).
5. Restore every tab against this **single** extracted backend (new `RestoreSource::Bundle`
   variant alongside the existing Replace/Merge modes): `open_recipe` uses the extracted
   backend for all tabs and ignores per-recipe `connection_address` (the filesystem backend
   resolves by UID). Diff *local* sides are remapped to `files/`; FHIR-resource tabs are
   skipped (cannot be rebuilt from DICOM files). `study_uid` being unknown for SEG/KOS is
   fine — filesystem resolves by series/SOP UID.

Template to follow: `attach_connection` (`workspace_restore.rs`) already builds a
`BrowserTab` via `build_backend`; add the `backend_zip_guard` wiring.

## UI

- **Export**: a distinct File-menu item, *Export Self-contained Workspace (.dwz)…*, kept
  separate from the quick *Save Workspace…* (JSON). It prompts for name/description (reuse
  the Save dialog fields) + a destination path, then runs the async export with a progress
  dialog. Data is copied **verbatim** (no de-identification — `DeidMode::None`).
- **Load**: the existing *Load Workspace…* picker accepts both `.json` and `.dwz`; the
  handler branches on extension (`.dwz` → extract-and-bundle path above). The recent list
  already stores a path, so it works for both.

## Files touched (indicative)

- New: `src/backend/recording_backend.rs` (`RecordingBackend` decorator + shared record set).
- New: `src/app/workspace_export.rs` (manifest union + retrieve + zip, background + progress).
- `src/app/navigation.rs` (`connect_tab`): wrap the built backend in `RecordingBackend`.
- `src/app/workspace_restore.rs`: `.dwz` extract-and-restore against a single bundle backend.
- `src/app/workspace_ops.rs` + `src/app/app_ui/` (Export menu item, Load detect,
  export progress dialog).
- Reuse (unchanged): `src/backend/zip_writer.rs`, `src/app/zip_extract.rs`,
  `src/app/temp_dir.rs`, `src/backend/mod.rs::build_backend`.

## Verification

- `cargo build`, `cargo clippy --all-targets`, `cargo test` (add: recording-set union test;
  `.dwz` round-trip — export a small workspace to a temp `.dwz`, re-open, assert the recipe
  + a bundled instance resolve).
- Manual GUI (user): open tabs across a remote + a local archive (incl. an RTSTRUCT with a
  referenced CT and a SEG); **Export .dwz**; move/rename it; **disconnect all archives**;
  Load the `.dwz`; confirm every tab (background volume, structures, dose, diff) rebuilds
  purely from the bundle with no network access. Use `find-test-data` / `run` / `verify`.
