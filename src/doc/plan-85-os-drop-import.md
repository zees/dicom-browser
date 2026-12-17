# Plan 85 — Dropping OS files on a connected tree: open or import

Today a drop from Explorer / Finder always *opens* (`process_local_paths`,
`app/local_files.rs:292`): one file → its viewer, two files → diff, a folder or
zip → a new tree tab, three or more → ignored. There is no way to get dropped
files *into* the archive or folder a tree tab is browsing, short of opening
them in a tree tab and dragging from there into the other pane (plan-81).

This plan adds that: when the browsed tab can receive DICOM, a drop asks
**Open** (today's behaviour) or **Import into ‹tab›**. It is the follow-up
plan-81 left out of scope ("dropping OS files into a pane (import)").

**Status:** implemented (phases 1–3), pending manual test. Deviations:
- §2 / §4: the candidate targets are the pane tabs only (focused, then the
  other pane's in a split), not every connected tab in the strip.
- §4: `import_verdict` gets only the paths read in place (folders, files); a
  zip is read from its temporary extract, so it is never "already in" a folder.
- §6: no `ZipPurpose`. The scan worker extracts the zips itself and reports
  the extracts (`TaskResult::DropImportExtracted`), which *Open* reuses;
  `start_zip_extraction` / `ZipExtracted` are unchanged.
- §5.2: `CopySource::Files` also carries the in-place paths (for the
  re-check at start) and the extracts' guards (`keep`, held by the relay).
- Phase 3 is two entries, *Import Files…* / *Import Folder… into This Tab*
  (a native picker can't pick files and folders at once).

## 0. Principles

- **Opening stays the default.** Enter = Open. Importing into a PACS is never
  one stray keypress away; it needs the Import button (or Alt+I).
- **Import is a copy.** The dropped files are read, never moved or changed.
- **Same engine as every other copy.** The Trans-Move worker, Direct
  transport, with the existing `TransMoveSource::LocalFiles` source and the
  plan-81 relay + target refresh. No new store path.
- **Nothing heavy on the UI thread.** The drop handler only classifies paths
  (exists / file / dir / extension). Walking and header parsing run on a
  worker.
- **No dialog where there is no choice.** If the tab cannot receive, or the
  dropped item cannot be imported (a capture, a MetaImage), the drop opens
  exactly as today.

## 1. What exists

| Piece | Where | Use here |
|---|---|---|
| OS drop entry point | `app/local_files.rs` `handle_os_drop` → `process_local_paths`, called from `shell/frame.rs:17` | Branch to the choice before opening |
| Local-file copy source | `backend/trans_move.rs` `TransMoveSource::LocalFiles(Vec<LocalTransMoveSeries>)`, sharded by `build_shards` (`trans_move_worker.rs:378`) | The import's source: no temporary backend, no index written to `cache_dir()` |
| Refusal table | `app/tree_drop.rs` `drop_verdict(&DropEnd, &DropEnd, …)` | Split into a target half (reused as is) and a pair half (§4) |
| Copy start, relay, refresh | `tree_drop.rs` `start_drop_copy`, `TaskResult::DropCopied`, `on_drop_copied` → `drop_refresh` | Reused; `start_drop_copy` generalised over the source (§5) |
| Dialog progress mode | `TransMoveDialog::open_for_copy` + `mark_running` | Progress view of an import |
| Zip extraction | `start_zip_extraction` → `TaskResult::ZipExtracted` → `on_zip_extracted` (`task_handler/misc.rs:62`) | Gains a purpose: browse or import (§6) |
| Nested-root test | `backend::watch::is_within_root`, `tree_drop::fs_root` | "Already in this folder" refusals |
| Header-only open | `dicomhelper::open::open_lenient_until(path, tags::PIXEL_DATA)` | The scan reads no pixel data |

## 2. Where the drop lands: the focused tab, not the pointer

winit 0.30 (what egui-winit 0.37 uses) reports `HoveredFile` / `DroppedFile`
**without a position**, and on Windows no cursor events arrive during an OLE
drag. So the pointer position at drop time is stale and the pane under it can't
be determined reliably. Hence:

- The **import target is the focused browser tab** (`self.browser()`), the
  same tab the address bar and *Actions* menu act on. In a split view the
  dialog's target combo lists every connected tab that accepts the drop
  (§4), focused one first, so the other pane is one click away.
- While files hover over the window (`hovered_files` non-empty), a full-window
  overlay says what a drop will do: *"Drop to open"*, or *"Drop to open or
  import into ‹tab›"* when the focused tab accepts. No per-pane highlight; that
  would claim a precision we don't have.
- When winit gains positioned drag events (0.31 `DragEnter`/`DragMoved`/
  `DragDropped`), the target can follow the pane under the pointer. That's a
  later change to §2 only.

## 3. The choice

`handle_os_drop` collects the paths as today, then:

1. **Classify** (cheap, UI thread): each path → `Folder`, `Zip`, `Capture`,
   `MetaImage`, `File`, or `Missing`. `Capture` uses the 4-byte magic read
   (`is_capture_file`), the rest extension or `is_dir`.
2. **Importable set** = folders, zips and plain files. Captures, MetaImage
   files and missing paths are never imported (MetaImage → DICOM conversion is
   plan-79's own import, out of scope).
3. **Can the focused tab receive?** The target half of the refusal table (§4)
   over the focused tab.
4. If the importable set is empty **or** no connected tab accepts →
   `process_local_paths` as today. **No dialog.**
5. Otherwise open the **drop dialog** and start the background scan (§5.1)
   at once, so the counts are known by the time the user decides.

The drop dialog (an `egui::Window`, centered, not resizable; Esc closes it):

> **Dropped:** folder *D:\export\case17* (or: *3 items*)
> Scanning… 1 204 files  ⟶  *412 DICOM instances · 2 patients · 3 studies · 9 series · 17 other files skipped*
>
> Import into: [ **PACS_X** ▾ ]   *(combo: the accepting tabs, focused first)*
>
> [ **Open in new tree tab** ]  [ Import ]  [ Cancel ]
> *Enter = Open, Alt+I = Import, Esc = Cancel*

- **Open** carries today's meaning for the drop, and its label says which:
  *Open in new tree tab* (folder / zip), *Open in viewer* (one file),
  *Compare* (two files). For a drop today's rules reject (three or more
  items, a folder plus a file), Open is disabled with the reason as hover
  text ("Open takes one file or folder, or two files to compare").
  Open cancels the scan.
- **Import** is enabled once the scan has finished with at least one
  instance. While scanning it shows a spinner. A finished scan with no DICOM
  instances says so and leaves only Open / Cancel.
- If the scan finds instances of **more than one patient**, the summary says so
  in warning colour ("2 patients"). That isn't refused, but it's the line a user
  must not miss before sending to a PACS.
- Changing the target re-checks the pair half of the refusal table (§4); a
  refused target stays in the combo, greyed, with its reason. (It's simpler
  than hiding it, and it explains why.)
- Cancel or Esc stop the scan; nothing is opened.
- One drop dialog at a time: a second drop while it's open replaces it,
  cancelling the first scan by its id (§5.1).

**Second-instance forwarding** (files dropped on the exe or a shortcut) and the
menu's *Open folder* keep opening directly: they carry no "into this tab"
intent.

### 3.1 Single files (Q1)

A one- or two-file drop on a connected tab also gets the dialog. Today that
drop is the quick way to look at a file, so Enter = Open keeps it one keypress.
The alternative was a modifier (Ctrl-drop = import, plain drop = open). It was
rejected because an OS drag's modifiers are read by the drag source (Explorer
turns Ctrl into a copy/move cursor) and egui only sees the modifier state at
the drop, so the gesture would be unreliable and invisible.

## 4. Refusals

`drop_verdict` is split, without changing its tested outcomes for plan-81:

```rust
/// Can `target` receive a copy at all? (connected, not FHIR, not a zip /
/// .dwz extract, no transfer running)
pub(super) fn target_verdict(target: &DropEnd<'_>, transfer_running: bool) -> DropVerdict;

/// Tab → tab, as today: target_verdict + same archive, nested roots, Shift.
pub(super) fn drop_verdict(source, target, refs, transfer_running) -> DropVerdict;

/// OS paths → tab: target_verdict + the path checks below.
pub(super) fn import_verdict(paths: &[PathBuf], target: &DropEnd<'_>, transfer_running: bool) -> DropVerdict;
```

Added for OS imports, folder targets only (`fs_root` of the target):

| Refused when | Reason shown |
|---|---|
| A dropped path lies inside the target folder | "Already in this folder" |
| The target folder lies inside a dropped folder | "This folder is inside what was dropped" (the copy would write into the tree being read, and the target's watcher would index half-written files) |

`transfer_running` refuses, as in plan-81 Phase 2 ("A transfer is running"),
until the plan-81 Phase 3 Transfers strip allows concurrent jobs.

## 5. Import

### 5.1 The scan (worker)

`app/drop_import.rs` (new; the drop dialog's state and the scan live here, and
`tree_drop.rs` keeps the tab → tab drag):

```rust
pub(super) struct ImportScan {
    pub series: Vec<LocalTransMoveSeries>,   // the copy's source
    pub scopes: Vec<ChangedScope>,           // patient + study, for §6 of plan-81
    pub patients: usize, pub studies: usize, pub instances: usize,
    pub skipped: usize,                      // non-DICOM, unreadable, DICOMDIR
}
```

- `spawn_stream("drop-import-scan", …)` walks every importable path
  (`walkdir`, symlinks not followed, as `filesystem/scan.rs` does), opens each
  file with `open_lenient_until(path, tags::PIXEL_DATA)`, and groups by
  (StudyInstanceUID, SeriesInstanceUID). Series label and modality are built as
  `build_local_send_context` builds them, which then becomes a call into the same
  helper so the two can't drift.
- **Skipped**: files that don't parse, files without a SOP Instance UID, and
  `DICOMDIR` (Media Storage Directory SOP class). Each is counted, logged at
  `debug!`, and never fatal.
- Progress: `TaskResult::DropImportProgress { id, files }` every ~200 files;
  the end is `TaskResult::DropImportScanned { id, result: Result<ImportScan,
  String> }`. `id` is a counter (as `NEXT_REFS_ID`); a result for any id other
  than the open dialog's is dropped. Cancellation is an `AtomicBool` checked
  per file.
- Duplicate SOP Instance UIDs (the same file twice in the drop) are kept once.

`build_shards` reads each file's meta again (`read_local_meta`) to group by
transfer syntax. That's a second, meta-only read, accepted rather than adding a
pre-grouped variant to `LocalTransMoveSeries`.

### 5.2 Starting the copy

`start_drop_copy` is generalised from "source tab" to a source enum:

```rust
pub(super) enum CopySource {
    Tab(u64),                          // plan-81: resolved by id at start
    Files(Vec<LocalTransMoveSeries>),  // this plan
}
```

Everything after the source is shared: verdict re-checked at start (the
tab may have changed while the dialog was up), `open_for_copy` with label
*"Dropped files — 412 instances"*, the relay, `TaskResult::DropCopied`,
`on_drop_copied` → `drop_refresh` (watcher / change feed / requery of the
scanned scopes). The target tab is resolved by `BrowserTab::id` throughout. A
tab closed meanwhile aborts with a status.

## 6. Zips

A dropped zip is extracted first, then scanned like a folder:

- `start_zip_extraction` takes a purpose: `ZipPurpose::Browse` (today) or
  `ZipPurpose::Import(id)`, carried on `TaskResult::ZipExtracted`.
- For `Import`, the extraction runs as the first step of the dialog's scan
  ("Extracting… / Scanning…"), and the `Arc<TempDirGuard>` moves into the
  import: held by the scan result, then by the relay closure, and dropped when
  the copy ends, so the temporary files outlive the transfer and no longer.
- Open on a zip drop uses the already-extracted folder when extraction has
  finished (no second extraction), else `Browse` as today.

## 7. Phases

1. **Choice + import of folders and files.** Classify, dialog, overlay,
   `target_verdict` / `import_verdict`, scan worker, `CopySource`, refresh.
2. **Zips** (§6).
3. **A non-drag route:** *File → Import into this tab…* (file / folder
   picker → the same dialog with the picked paths). A drag shouldn't be the
   only way to reach a command, and it also covers the second-instance case.

Unit tests (machine-independent, synthetic files written with dicom-rs into a
temp dir, as the phantom export tests do):
- classification of mixed drops (folder + capture + `.mha` + missing);
- `target_verdict` / `import_verdict`: dropped path inside the target root,
  target root inside a dropped folder, FHIR / zip / disconnected targets, a
  running transfer. Also: plan-81's existing `drop_verdict` tests pass unchanged;
- the scan: grouping into series, two patients counted, non-DICOM and
  DICOMDIR skipped, duplicate SOP UIDs once, cancel stops early;
- stale scan ids are dropped.

## 8. Manual test checklist

Phase 1
- Connected folder tab focused; drop a folder from Explorer: overlay while
  hovering names the tab; dialog shows live scan counts; **Enter** opens a new
  tree tab as before; the scan stops.
- Same drop, **Import**: progress in the Trans-Move dialog; afterwards the
  target tree shows the new patient/study without ⟳ (watched folder), or after
  the automatic requery (PACS).
- Drop on a PACS tab: two-patient folder shows the warning line; Import
  copies both.
- One file / two files on a connected tab: dialog with *Open in viewer* /
  *Compare*; Enter behaves exactly as before. On a blank tab (connection
  picker): no dialog, opens as before.
- Drop three files: Open disabled with its reason; Import works.
- Drop a pcap or `.mha`: no dialog, opens as before. Drop a pcap together with
  a folder: dialog; the pcap is not imported (counted nowhere).
- Folder tab whose root contains the dropped folder: Import refused, "Already
  in this folder". Drop the folder's parent: "This folder is inside what was
  dropped".
- FHIR tab or zip-extract tab focused: no dialog (unless the other pane
  accepts — then the combo defaults to it, focused tab greyed with reason).
- Split view: combo lists both panes' tabs; picking the other pane's tab
  imports there.
- A transfer running: Import disabled, "A transfer is running".
- Drop, then close the target tab before pressing Import: status says the
  import was cancelled.
- Drop a huge folder, Cancel at once: scan stops (no lingering CPU/disk).
- Drop a second folder while the dialog is up: dialog shows the second; the
  first scan's results never appear.

Phase 2
- Drop a zip, Import: "Extracting… / Scanning…", then the copy; the temp
  directory is gone after the copy finishes (and after cancelling).
- Drop a zip, Open after extraction finished: tree tab opens without a second
  extraction.

Phase 3
- *File → Import into this tab…* with a folder: same dialog, same result.

## 9. Open questions (recommended answers in bold)

- **Q1** Ask for single-file and two-file drops too? **Yes, with Enter = Open**
  (§3.1). Alternative: ask only for folders / zips / 3+ items and keep 1–2
  files opening straight away.
- **Q2** Remember the choice ("Always import into folder tabs without
  asking")? **No for now.** The dialog is a choice, not just a confirmation.
  Revisit after use.
- **Q3** Import into a folder target: keep the target's store layout (plan-34)
  as the plan-81 copy does? **Yes**: the files are re-filed by the target's
  layout, not mirrored from the dropped tree.
