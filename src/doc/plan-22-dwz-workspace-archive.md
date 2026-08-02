# plan-22: Self-contained Workspace Archive (`.dwz`)

## Context

Workspaces today are a *recipe* (JSON) that re-fetches DICOM data from the original
archives on load. That's fine for local, short-lived use — but useless for **archiving or
exchanging** a workspace, because the remote archives may be gone, moved, or unreachable
later. This feature adds a **self-contained export**: a `.dwz` (DICOM Workspace Zipped)
file that bundles the workspace recipe **plus every DICOM file needed** to reconstruct the
exported viewer tabs. Loading a `.dwz` needs no remote archives — everything is served from
the bundle, exactly like opening a plain DICOM zip today. Loading a plain `.json` keeps
working as before.

This extends two completed features:

- the base workspace feature (save/load/recent + restore of Series, RTSTRUCT, SEG, KOS,
  REG, RTDose, Attribute, SR, FHIR, Diff — see `src/workspace/`,
  `src/app/workspace_ops.rs`, `src/app/workspace_restore.rs`);
- **patient-specific viewers** (plan-21): viewer tabs are grouped into per-patient tab
  strips (`TabGroup::Patient(Arc<PatientTag>)` / `Misc` / `Unresolved`,
  `src/app/tabs/patient_tab_strip.rs`), and each `TabRecipe` already persists
  `patient: Option<PatientRecipe>` so a restored tab lands under the right patient before
  its object has streamed in.

The patient grouping changes this plan in two ways: the natural unit a user wants to
archive is now **one patient**, not only "the whole session"; and restore no longer needs
the backend to reconstruct grouping — the recipe carries it.

## Decisions (confirmed)

- **Export scope: whole session *or* a single patient.** Two entry points (File menu, and
  the patient tab strip's context menu). Both produce the same `.dwz` format; a
  patient-scoped export just writes fewer tab recipes and fewer files.
- **Bundle scope within an export: per-connection, complete, then filtered by patient.**
  Wrap each connection's backend once and record every instance fetched on it (see below).
  A whole-session export bundles that union verbatim — guaranteed complete/loadable, may
  include studies browsed then closed. A patient-scoped export keeps only the recorded
  instances whose patient matches the exported group. Per-*tab* scoping stays rejected:
  follow-up workers re-grab the connection backend and would bypass a per-tab recorder,
  silently under-including files. Patient is safe to filter on where a tab is not, because
  it is recorded at fetch time from the instance itself, not inferred from call sites.
- **De-identification: none** — DICOM is copied verbatim, matching the existing Create Zip
  export (`DeidMode::None`). Note that `workspace.json` *itself* now carries demographics
  (`PatientRecipe`: id, name, birth date, sex), so a `.dwz` is fully identifiable in both
  its data and its recipe. Deliberate; the export dialog says so.
- **UI:** a distinct *Export Self-contained Workspace (.dwz)…* File-menu item, separate
  from the quick *Save Workspace…* (JSON), plus *Export this Patient (.dwz)…* on the
  patient tab. Load auto-detects `.json` vs `.dwz`.

## The hard problem: what to bundle

Viewer state alone is **not** a complete file manifest. `slice_sop_uids` (background
slices) lacks study/series/class; SEG/KOS tabs record neither their source series nor the
overlay objects; REG's secondary series and KOS alt-bases are not retained. Re-deriving
these per-modality (duplicating `parse_referenced_images` / `parse_source_series` /
`collect_references`) would be fragile.

**Chosen approach — a recording backend decorator.** Every instance a tab needs is fetched
through its `Arc<dyn DicomBackend>` (`get_instance` / `get_instance_object[_until]` /
`get_series_objects`). Wrap each browser tab's backend at connect time in a
`RecordingBackend` that delegates every call and records
`(study, series, sop, sop_class, patient_key)` for each fetched instance into a shared set.
This captures **exactly** what the session loaded — SEG source images, KOS references, REG
secondary, alt-bases, and all follow-up workers included — with **no worker changes**.
De-risked: there are no `DicomBackend` downcasts or concrete-type matches in the app, so
wrapping is safe.

**Recording the patient key** (new, for patient-scoped export) is free on the
object-returning paths (`get_instance_object[_until]`, `get_series_objects`): read the four
patient attributes off the object already in hand and build the same key
`PatientTag::key()` the tab groups use (`src/app/types.rs`), so export scope and tab
grouping can never disagree. `get_instance` returns a path instead; there, re-open the file
header-only (read until just past the patient module) — the file is local (real path or
temp) at that point, so this is a cheap header parse, and failure degrades to "unknown
patient" with a `warn!`: such an entry is included in a whole-session export and excluded
from a patient-scoped one.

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

1. Build the recipe with the existing `gather_workspace(...)`, which gains an optional
   group filter (`gather_workspace_for(name, desc, Option<&TabGroup>)`): it keeps only tabs
   with `tab.group.same_tab(group)` and re-maps `active_tab` accordingly; the existing
   whole-session call passes `None`. Tab recipes already carry `patient`, so the exported
   recipe reconstructs the patient tabs on its own.
2. Union the recorded instance sets from every browser tab's `RecordingBackend`; for a
   patient-scoped export, retain only entries whose recorded patient key matches.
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

Edge cases introduced by patient scoping: a **cross-patient diff** tab (`TabGroup::Misc`)
belongs to no patient's export — it is dropped from a patient-scoped recipe, and its files
with it. A tab still `Unresolved` at export time (its object has not arrived yet) likewise
matches no patient group. Both are listed in the export's completion summary rather than
silently omitted.

## Load flow (extend `src/app/workspace_restore.rs`)

1. Detect `.dwz` by extension in the Load handler.
2. `crate::app::zip_extract::extract_zip_to_temp(path)` → `TempDirGuard` (reused as-is).
3. Parse `workspace.json` from the extract dir.
4. Synthesize `Connection::FileSystem(FileSystemConfig::new(extract_dir))` →
   `crate::backend::build_backend(conn)` → one `BrowserTab` with that backend; store
   `Arc<TempDirGuard>` in `BrowserTab::backend_zip_guard` (set **after** connect — see the
   `on_zip_extracted` ordering note in `task_handler/misc.rs`).
5. Restore every tab against this **single** extracted backend. `restore_workspace` gains a
   `RestoreSource` parameter (`Recipe` | `Bundle { backend, guard }`), orthogonal to the
   existing `RestoreMode::{Replace, Merge}`: under `Bundle`, `open_recipe` uses the
   extracted backend for all tabs and ignores per-recipe `connection_address` (the
   filesystem backend resolves by UID). Diff *local* sides are remapped to `files/`;
   FHIR-resource tabs are skipped (cannot be rebuilt from DICOM files). `study_uid` being
   unknown for SEG/KOS is fine — filesystem resolves by series/SOP UID.
6. **Patient tabs come from the recipe, not from the bundle.** `open_recipe` already sets
   `tab.group = TabGroup::of(tag)` from `recipe.patient` and seeds the MPR patient pane, so
   a bundle restored through one synthetic filesystem connection still lands in the same
   per-patient tab strip it was exported from — including a multi-patient bundle, where a
   single connection now feeds several patient tabs. Tabs whose recipe has no `patient`
   (older files) start `Unresolved` and are re-homed by the task handler when their object
   arrives from the bundle, exactly as on a normal restore.

Template to follow: `attach_connection` (`workspace_restore.rs`) already builds a
`BrowserTab` via `build_backend`; add the `backend_zip_guard` wiring.

## UI

- **Export (session)**: a distinct File-menu item, *Export Self-contained Workspace
  (.dwz)…*, kept separate from the quick *Save Workspace…* (JSON). It prompts for
  name/description (reuse the Save dialog fields) + a destination path, then runs the async
  export with a progress dialog. Data is copied **verbatim** (no de-identification —
  `DeidMode::None`), and the dialog states that both the DICOM and the recipe's
  demographics are identifiable.
- **Export (patient)**: *Export this Patient (.dwz)…* in the patient tab context menu
  (`src/app/tabs/patient_tab_strip.rs`, next to "Close all tabs of this patient"). Opens
  the same dialog with the name pre-filled from the patient, and passes that tab's
  `TabGroup` as the scope. Not offered on the "Misc." tab, which is not one patient.
- **Load**: the existing *Load Workspace…* picker accepts both `.json` and `.dwz`; the
  handler branches on extension (`.dwz` → extract-and-bundle path above). The recent list
  already stores a path, so it works for both.

## Files touched (indicative)

- New: `src/backend/recording_backend.rs` (`RecordingBackend` decorator + shared record set
  incl. patient key).
- New: `src/app/workspace_export.rs` (manifest union + patient filter + retrieve + zip,
  background + progress).
- `src/app/navigation.rs` (`connect_tab`): wrap the built backend in `RecordingBackend`.
- `src/app/workspace_ops.rs`: group-filtered `gather_workspace`.
- `src/app/workspace_restore.rs`: `RestoreSource`, `.dwz` extract-and-restore against a
  single bundle backend.
- `src/app/tabs/patient_tab_strip.rs`: per-patient export menu entry.
- `src/app/app_ui/` (Export menu item, Load detect, export progress dialog).
- Reuse (unchanged): `src/backend/zip_writer.rs`, `src/app/zip_extract.rs`,
  `src/app/temp_dir.rs`, `src/backend/mod.rs::build_backend`.

## Verification

- `cargo build`, `cargo clippy --all-targets`, `cargo test` (add: recording-set union test;
  patient-filtered union test — two patient keys in one set, filtering yields only one;
  group-filtered `gather_workspace` keeps the right tabs and re-maps `active_tab`; `.dwz`
  round-trip — export a small workspace to a temp `.dwz`, re-open, assert the recipe + a
  bundled instance resolve).
- Manual GUI (user): open tabs for **two patients** across a remote + a local archive
  (incl. an RTSTRUCT with a referenced CT and a SEG), plus one cross-patient diff.
  1. **Export .dwz** (whole session); move/rename it; **disconnect all archives**; Load it
     and confirm both patient tabs return, each with its tabs (background volume,
     structures, dose, diff) rebuilt purely from the bundle, no network access.
  2. **Export this Patient (.dwz)** from one patient tab; load it and confirm only that
     patient's tabs return, under the correct patient tab, that the archive contains no
     files of the other patient, and that the cross-patient diff was reported as skipped.

  Use `find-test-data` / `run` / `verify`.
