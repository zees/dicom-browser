# Plan 55 — Editing attributes of filesystem instances

## Goal

The attribute viewer becomes an editor for instances that live in a **folder
connection** (filesystem backend). The user can change, add and delete
attributes at any nesting depth, add sequences and sequence items, and handle
binary values. On save, the file is rewritten in place and everything else that
describes the instance is brought up to date: the index, every browser tree,
the open viewer tabs and the persistent caches.

## Premise

A normal user should never need to edit a DICOM file. This is a tool for
**testing and correcting**, used by someone who knows the standard. That
decides every trade-off below:

- **The editor writes what the user asked for, and nothing else.** It never
  touches another attribute as a side effect: no file-meta sync, no added
  Private Creator, no character-set switch, no MIME type update. It does not
  even *offer* to make those changes; the user makes them as separate edits.
- **Standards violations are warnings, not errors.** Building deliberately
  broken objects is a legitimate test case. The only hard errors are values
  that cannot be **encoded** at all (`"abc"` in a `US`, odd-length `OW`
  bytes).
- **Expert features stay out of the way.** Editing is off until the user
  switches it on, per tab.

## Decisions

1. **Only instances from a filesystem backend are editable.** A DIMSE, DICOMweb
   or FHIR instance has no file of ours to write, and a "save" that stored a
   new copy back to an archive is a different feature. A loose file opened by
   drag & drop is **not** from a backend either and stays read-only (a dropped
   *folder* becomes a folder connection, and its instances are editable).
2. **UIDs are never modified automatically.** No new SOP Instance UID on save,
   no regeneration on item copy, no rewriting of references. The user may edit
   a UID by hand like any other value; the editor warns (§5.4) but does not
   intervene.
3. **Saving updates everything that depends on the file** (§7).
4. **Sequences** (§6): add a new sequence; add items; add items to existing
   sequences by (a) copying an item with its values, (b) copying an item with
   its values stripped, (c) inserting an empty item.
5. **No file-meta changes.** Group 0002 is written exactly as it was read, even
   when the user has edited SOP Class/Instance UID (§7.4).
6. **Stripped copies keep one template item per nested sequence** (§6).
7. ***Save* and *Save As…*.** *Save* overwrites the file the instance came
   from. *Save As…* writes the edited object to a new file and leaves the
   original untouched, so the unedited instance is never lost (§7.5). Neither
   changes a UID: a copy saved without a hand-edited SOP Instance UID is a
   duplicate, and the user is told what that means.
8. **Files are never moved.** Not even when edited hierarchy attributes no
   longer match the folder names of a Patient/Study/Series layout (§7.1).

## History: what existed and why it is not just restored

`a09441c` ("chore: clean up dead code") removed the early editor:
`attribute_editor/edit_state.rs` (`EditState`, `validate_vr`, `parse_tag`,
`PendingOp::{Delete, Save, SaveAs}`) and a `show()` that rendered it in its own
viewport with *Add Attribute*, *Delete Selected*, *Save*, *Save As…* and an
unsaved-changes prompt. `DicomFileState::{save, save_as, set_attribute,
delete_attribute}` survive in [dicom_file.rs](../dicomhelper/dicom_file.rs).

It cannot be revived as-is:

- **Root level only.** `set_attribute`/`delete_attribute` call
  `obj.put`/`obj.remove_element` on the top-level dataset. Nothing inside a
  sequence could be edited, and `AttrNode` carries no path back into the object.
- **Every value was stored as a string.** `DataElement::new(tag, vr,
  value.to_owned())` writes `"512"` into a `US` element as text; dicom-rs then
  encodes the characters, not the number. Binary-VR values must be parsed to
  typed `PrimitiveValue`s.
- **It wrote whatever file the viewer had a path for**, including temp files
  from remote retrieves, and nothing else knew the file had changed.
- **The viewer has moved on.** It is now a tab (`TabContent::Attribute`), shows
  decoded XML/JSON/YAML children (plan 16), has adapted renderers, an RT panel,
  and opens backend instances through `view_object` (read-only, no path).

What can be reused: the `validate_vr` cases (extended in §5.3), `parse_tag`,
the *Add/Delete/Save* flow, and `DicomFileState` as the place that owns the
object and its dirty flag. `DicomFileState::save_as` stays, but the write moves
to the save worker (§7.5).

## 1. Where the editable path comes from

Today a tree double-click calls `backend.get_instance_object(...)` on a worker
and the result lands in `on_instance_file_ready` → `viewer.view_object(obj)`
with an **empty path** and `read_only = true`. For a filesystem tab the
backend's `get_instance` already returns the real file
([backend_impl.rs](../backend/filesystem/backend_impl.rs) `get_instance`), but
on every other backend `get_instance` writes a *temp* copy. So "has a path" must
never be the test for "editable".

### 1.1 New capability: `EditableStore`

Same shape as `DeleteCapable` and `WatchableRoot`: a separate trait, handed out
by `build_backend` in `BuiltBackend`, stored on `BrowserTab` as
`edit_backend: Option<Arc<dyn EditableStore>>`. Only `FilesystemBackend`
implements it, which is what makes decision 1 hold.

```rust
// src/backend/edit.rs
pub trait EditableStore: Send + Sync {
    /// The file that holds this instance under the active root, or an error
    /// when the index has no row or the file is gone. Never a temp copy.
    fn instance_path(&self, sop_instance_uid: &str) -> Result<PathBuf, BackendError>;

    /// Re-read exactly these files into the index **regardless of mtime**,
    /// and report every series coordinate touched — before *and* after.
    fn reindex_files(&self, paths: &[PathBuf]) -> Result<IndexDelta, BackendError>;

    /// The archive key used by the RT bundle and preview caches for this root.
    fn archive_key(&self) -> String;

    /// The folder this store indexes; decides which connection a *Save As*
    /// target belongs to (§7.5).
    fn root(&self) -> PathBuf;
}
```

Why not just `WatchableRoot::sync_paths`? See §7.2: `sync_paths` skips a file
whose mtime matches the index, and mtime is whole seconds.

### 1.2 Carrying the target to the tab

`TabContent::Attribute` gains

```rust
edit: Option<EditTarget>,

pub(super) struct EditTarget {
    pub browser_id: u64,                  // origin browser tab; resolved by id
    pub store: Arc<dyn EditableStore>,
    pub path: PathBuf,
    pub opened: FileStamp,                // mtime (ns) + len when loaded, §7.1
}
```

The open worker, when the browser tab has an `edit_backend`, calls
`store.instance_path(sop)` next to `get_instance_object` and sends the path in
`TaskResult::InstanceFileReady` (new field `edit_path: Option<PathBuf>`).
`on_instance_file_ready` then calls a new `viewer.open_editable(path, obj)`
instead of `view_object`.

Call sites that create attribute tabs and must pass the capability through:
`tree_actions/mod.rs` (`OpenInstanceAttributes`, `OpenInstanceAttributesByUid`),
`navigation.rs` (deep link), `tree_actions/remote_open.rs`,
`app_ui/tab_actions.rs`. A workspace-restored tab (`workspace_restore.rs`)
becomes editable when its origin address resolves to an open folder
connection, and stays read-only otherwise.

A read-only tab says why: *"Read-only — this instance comes from a DICOMweb
archive. Only instances in a folder connection can be edited."*

## 2. Addressing nodes: `AttrPath`

Edits inside sequences need a way from a tree row back to the element. Add to
`AttrNode`:

```rust
/// Location in the dataset: `[(seq_tag, item_idx)…, leaf_tag]`. Converts 1:1 to
/// `dicom_core::ops::AttributeSelector`. Item nodes end in `Nested{tag,item}`.
pub path: AttrPath,
```

It is filled in by `build_tree`/`node_from_element`, which already recurse with
the item index in hand. `Embedded` (decoded XML/JSON/YAML) children carry their
attribute's path and are not edit targets themselves (§8.3).

### 2.1 Expansion must survive edits

`refresh_tree()` rebuilds `Vec<AttrNode>` from the object, and `expanded`
lives on the nodes, so every edit would collapse the tree. Move expansion
(and the selected row) out of the nodes into a `HashSet<AttrPath>` on the
dialog. An item insert/remove/move at `(seq, i)` **shifts** the stored paths of
later siblings: the same positional problem as `tree_update.rs`, kept in one
function (`shift_paths(seq_path, from, delta)`) with tests.

## 3. The model: `dicomhelper/dicom_edit.rs`

UI-independent, unit-tested, no egui.

```rust
pub enum EditOp {
    SetValue   { path: AttrPath, vr: VR, value: PrimitiveValue },   // insert or replace leaf
    Remove     { path: AttrPath },                                  // leaf or whole sequence
    AddSequence{ parent: ItemPath, tag: Tag, with_empty_item: bool },
    InsertItem { seq: AttrPath, index: usize, source: ItemSource },
    RemoveItem { seq: AttrPath, index: usize },
    MoveItem   { seq: AttrPath, from: usize, to: usize },
}

pub enum ItemSource { Empty, CopyOf(usize), TemplateOf(usize) }

/// Apply `op`; return its inverse for the undo stack.
pub fn apply(obj: &mut InMemDicomObject, op: EditOp) -> Result<EditOp, EditError>;
```

Implementation on dicom-object 0.10:

- **Leaf set/remove at any depth:** `ApplyOp::apply` with
  `AttributeOp { selector, action: Set | SetVr | Remove }`.
  `update_value_at(selector, f)` gives a `&mut Value` and resets lengths
  (`entry_at_mut` is private). Step 1 has to confirm with tests that
  `apply(Set)` creates a missing leaf inside an existing item and that `SetVr`
  works there. If either does not, walk the items by hand through
  `update_value_at(seq, |v| v.items_mut())`.
- **Item operations:** `update_value_at(seq_selector, |v| v.items_mut()…)` with
  `insert`/`remove`/`swap`. A root-level sequence uses `update_value(tag, …)`.
- **The inverse holds the moved-out element**, not a clone: undoing the removal
  of a 150 MB Pixel Data element costs nothing, and no edit clones bulk data on
  the UI thread.

`DicomFileState` gains `undo: Vec<EditOp>`, `redo: Vec<EditOp>`,
`apply(op)` (runs `apply`, pushes the inverse, sets `dirty`, rebuilds the tree),
and *Revert* (re-read from disk). `set_attribute`/`delete_attribute` become thin
wrappers or are removed.

## 4. Edit mode in the UI

- An **✏ Edit** toggle in the attribute tab header, shown only when the tab has
  an `EditTarget`. Off by default: double-click keeps its current meaning
  (detail dialog / RT preview) until the user asks to edit.
- In edit mode:
  - **double-click a value** opens the edit panel (right side, like the old
    `show_edit_panel`): tag (read-only for existing), keyword, VR, VM, value
    editor, validation message, *Apply* / *Cancel*. Enter applies.
  - **row context menu** gains an *Edit* group (below the existing Copy entries):
    *Edit value…*, *Insert attribute here…*, *Delete attribute*, and the
    sequence/item entries of §6.
  - **Ctrl+Z / Ctrl+Y** undo/redo; **Ctrl+S** save.
- Changed rows are marked in the tree with an added/modified tint via
  `text_colors` (plan 17). The header shows `● 3 changes — Save · Revert`.
- **Unsaved changes are not lost silently.** Closing the tab, closing the app,
  or loading a workspace over it asks *Save / Discard / Cancel*. The tab label
  gets a `●` while dirty.

### 4.1 Adding an attribute

*Insert attribute here…* targets the dataset the clicked row belongs to (root,
or the containing item). The tag field reuses the keyword search from
`AttributeLookupDialog` (`ui/attribute_lookup_dialog.rs`): type `PatientWei…`,
pick `(0010,1030) PatientWeight DS`. The VR is taken from the dictionary and can
only be changed for private and unknown tags. A private tag whose Private
Creator `(gggg,00xx)` is missing from the same dataset gets a warning. The
creator is not added: the user adds it as a separate edit, or leaves it out on
purpose.

Not addable/editable: group `0002` (file meta, §7.4), group lengths
`(gggg,0000)` (dropped on write), and item/delimiter tags.

## 5. Values

### 5.1 Text and numeric VRs

Edited as text, where `\` separates values, exactly as they are displayed. The
text is parsed into the **typed** `PrimitiveValue` for the VR (`US` → `U16`,
`FD` → `F64`, `AT` → `Tags`, `DS`/`IS` → strings that are checked as numbers,
…). This is the bug the old code had. LT/ST/UT/UC/UR get a multi-line editor.

### 5.2 Character set

A non-ASCII value in a dataset whose `SpecificCharacterSet` cannot encode it
(absent, or `ISO_IR 100` with CJK text) cannot be written, so it is a hard
error. The message names the attribute to change, `(0008,0005)`, and does
nothing else; the user edits that attribute separately.

### 5.3 Validation

`validate_value(vr, text) -> Result<PrimitiveValue, String>` extends the old
`validate_vr`:

| VR | Hard error (cannot be encoded) | Warning (encodable, but not conformant) |
|---|---|---|
| US/SS/UL/SL/UV/SV | not an integer, or out of the type's range | — |
| FL/FD | not a number | — |
| AT | not `(gggg,eeee)` | — |
| DA / TM / DT | — | format; ranges (`-`) are query-only |
| AS | — | not `nnnD/W/M/Y` |
| DS / IS | — | not numeric; longer than 16 / 12 chars per value |
| UI | — | outside `[0-9.]`, longer than 64 chars, a component with a leading zero |
| CS | — | longer than 16 chars, outside `[A-Z0-9 _]` |
| PN | — | more than 3 `=` groups, more than 5 `^` components |
| AE / SH / LO / ST / LT | — | over the VR's length limit |
| any text VR | not encodable in the dataset's character set (§5.2) | — |
| any | — | VM differs from the dictionary's VM |

Hard errors block *Apply*. Warnings show next to the value and in the save
review, but block nothing (Premise).

### 5.4 Warnings for identity-bearing attributes

Editing any of `SOPInstanceUID`, `SOPClassUID`, `StudyInstanceUID`,
`SeriesInstanceUID`, `FrameOfReferenceUID`, `PatientID` shows an inline note:
*"Not regenerated or propagated. References in other objects keep pointing at
the old value. This instance will move in the tree after saving."* The note is
information only and adds no extra confirmation step.

## 6. Sequences

All entries in the row context menu, edit mode only.

| Row clicked | Entries |
|---|---|
| any attribute / item | **Add sequence here…** (into this dataset level) |
| sequence | **Add empty item**; **Delete sequence** |
| item *n* | **Insert copy of item (with values)**; **Insert copy of item (values stripped)**; **Insert empty item**; then *before / after* as a sub-choice (default: after); **Move up / Move down**; **Delete item** |

- **Add sequence:** the same tag picker as §4.1, restricted to `SQ` (or a
  private tag with VR forced to `SQ`). Option *Start with one empty item*
  (default on), so there is immediately somewhere to add attributes.
- **Copy with values:** a deep clone of the item, nested sequences included.
  UIDs inside are copied unchanged (decision 2).
- **Copy, values stripped** produces a *template* of the item. Every primitive
  becomes zero-length with the same tag and VR. Every nested sequence keeps
  **one** stripped item, so the shape survives without inheriting e.g. 200
  contours from a `ContourSequence` (decision 6).
- **Empty item:** an item with no elements.
- Item labels (`Item n`) renumber on the next tree build. Expansion follows the
  items through `shift_paths` (§2.1).
- An item copy duplicates data, so copying an item that holds bulk data (a
  `ContourData` with 100 k values) is allowed but happens on the UI thread once.
  That is acceptable; noted in case it turns out not to be.

## 7. Save: "update everything"

Saving runs on a worker (`app/attr_save_worker.rs`), because rewriting a
multi-hundred-MB RT Dose must not block the UI. The object is **moved** into the
worker and returned with the result, so it is never cloned. While a save is in
flight the tab shows the tree (it is a separate `Vec<AttrNode>`) with editing
disabled.

### 7.1 The file

1. **External-change check:** compare the file's current mtime/len with
   `EditTarget.opened`. If it changed, stop: *"The file changed on disk since it
   was opened. Reload (discard edits) · Overwrite anyway · Cancel."*
2. **Atomic write:** `<file>.dcm.part`, then rename over the original. This is
   `write_atomic` from `anonymize_worker.rs`, moved to `dicomhelper` so both use
   one copy.
3. **In place, same path** (decision 8). *Save* never renames or moves the
   file, even when the SOP Instance UID or the patient/study/series values
   that a `PatientStudySeries` layout (plan 34) derives folder names from have
   changed. The index does not care where a file sits.
4. **Transfer syntax is kept.** Encapsulated Pixel Data fragments pass through
   untouched. A file that was read leniently (no preamble, headerless dataset)
   is written as proper Part 10; the save result says so once.
5. **Review before writing:** *Save* first shows the change list, built by
   running `diff::merge_nodes` (`dicomhelper/diff.rs`) on the tree as loaded
   against the edited tree, i.e. the existing diff viewer's rows. One click
   confirms. A setting can skip the review.

### 7.2 The index: three gaps in today's incremental sync

`sync_paths` was built for files that appear or disappear. An in-place rewrite
exposes three gaps in `apply_sync` ([scan.rs](../backend/filesystem/scan.rs)).
These are bugs for the folder watcher as well, whenever another tool rewrites a
file:

| Gap | Effect | Fix |
|---|---|---|
| **G1** A modified file reports only its *new* coordinates. `touched_series_for_path` runs only for removals. | An edited PatientID / StudyInstanceUID / SeriesInstanceUID leaves the old study/series node in the tree with one instance too many. | For every `to_process` path that already has a row, read its coordinates before `insert_instance` and push them too. |
| **G2** References of a modified file are only replaced per `(from_uid, seq_tag)` for sequences that *still* exist; rows under the old SOP UID are never removed. | A deleted `ReferencedSOPSequence`, or an edited SOP Instance UID, leaves stale reference rows: wrong RT bundles, wrong registration graph. | Before re-inserting a modified file, run the same `DELETE FROM instance_references WHERE from_sop_instance_uid = (old uid)` the removal path runs. |
| **G3** mtime is whole seconds (`file_mtime`). | Two saves within one second: the second is not re-indexed. | `reindex_files` forces a re-parse; nothing changes for the watcher path. (The index could also store ns mtimes, but that is a schema change and not needed here.) |
| **G4** Two files with one SOP Instance UID under a root are resolved inconsistently. `query_instances` and `paths_for_series_in_root` take `MIN(file_path)`; `file_path_for_sop_in_root` (used by `get_instance`) takes whatever row SQLite returns first. | After a *Save As* that kept the SOP UID (§7.5), the tree can describe one file while double-click opens the other. And "smallest path" is arbitrary: it may well be the original, not the copy just written. | **The newest file wins:** one row per SOP UID, chosen by `file_mtime DESC, file_path ASC` (path breaks ties, since mtime is whole seconds). All three queries use it, through one shared SQL fragment (`ROW_NUMBER() OVER (PARTITION BY sop_instance_uid ORDER BY …) = 1`), so they cannot drift apart again. |

`reindex_files` = `sync_paths_in` with the mtime filter bypassed for the given
files, sharing `apply_sync` with G1/G2 applied. The folder watcher will also see
our write; its `sync_paths` then finds an unchanged mtime and does nothing.
Either order is safe: both go through the single SQLite writer, and applying the
same delta twice is idempotent (`tree_update` invariant).

### 7.3 Everything else

The worker returns
`TaskResult::AttributeSaved { tab_id, obj, delta, fresh, reloads, … }`, gathered
like `gather_folder_update` (`app_ui/mod.rs`). The handler then:

1. **The edited tab:** `open_editable` with the returned object (reloaded from
   disk, so the tab shows what was actually written). `dirty` and the undo
   stack are cleared, expansion is kept. Recompute `instance_title` (label,
   detail), `TabGroup` (patient may have changed), the `sop_uid` dedup key and
   the `diff_source`.
2. **Every browser tree on this root:** every browser tab whose root contains
   the path (the tab grouping `folder_watch` already computes), not only the
   origin tab. Study/series nodes via `apply_study_refresh` /
   `apply_series_refresh`. **Instance rows** of loaded series via
   `apply_study_reload` (plan 47), because `apply_series_refresh` deliberately
   keeps the old instance list (`tree_update.rs` ~l.215). Without that, an
   edited InstanceNumber or a moved instance would stay stale.
3. **Persistent caches**, for the old *and* new study UIDs:
   `RtBundleCache::forget_studies(archive_key, …)` (plan 37 named this exact
   hole in its Risks: "in-place modification under an unchanged SOP Instance
   UID"), and `PreviewCache::forget_studies(archive_key, patient, …)` for old
   and new patient. The instance cache (plan 50) only wraps remote archives,
   and the archive tree cache (plan 46) does not snapshot folder connections.
   Step 4 must confirm both, and add a `forget` call if either assumption is
   wrong.
4. **Other open viewer tabs:** these are marked stale, not reloaded. A silent
   reload would throw away viewer state (MPR position, selected structures,
   DVH selection).
   - MPR / Radial tab of the touched series (`series_uid`), SR / MLC /
     DoseReference tabs of the SOP (`sop_uid`): label gets the stale marker
     and the tab shows a *"Source changed on disk — Reload"* bar.
   - Patient overview tabs of the old and new patient: `flag_overview_stale`
     (plan 43).
   - RT bundle and registration tabs of that patient: same bar.

   Tabs are addressed by `TabId`/key (plan 54), never by position.
5. **Status line:** `Saved 1 instance · moved to study 1.2.3… · 2 tabs marked
   stale`.

### 7.4 File meta (group 0002)

Group 0002 is not shown, not edited, and written back exactly as read
(decision 5). That includes `ImplementationClassUID` /
`ImplementationVersionName`, which dicom-rs must not replace with its own; step
4 checks this with a test. An edited `SOPInstanceUID` therefore leaves
`MediaStorageSOPInstanceUID` with the old value. That mismatch is the user's to
know about, and possibly what they are testing. The save review lists it as a
warning.

The index follows the dataset: the parser reads `(0008,0018)`
(`parser/mod.rs`), so the tree shows the edited UID. Only `store_instance` /
`store_instance_object` take the meta value, and only to name a *new* file
during import, which does not apply here. A step 2 test pins this down.

### 7.5 *Save As…*

This is how the user keeps the original: edit, then write the result to a
**new** file. The original file is not touched.

- **Target:** a file dialog that starts in the original's folder. The name is
  suggested as `<original stem>-edited.dcm`; it is only a suggestion. Choosing
  the original's own path is refused with "use Save". Overwriting some *other*
  existing file goes through the dialog's own overwrite confirmation and is
  then handled as a rewrite of that file (G1 reports its old coordinates).
- **The write** runs on the same worker, uses the same atomic write, and keeps
  the transfer syntax and group 0002 as read (decision 5). No external-change
  check is needed, since the original is not written.
- **Afterwards the tab edits the copy.** `EditTarget.path` and `opened` switch
  to the new file, `dirty` and the undo stack are cleared, and the tab tooltip
  shows the new path. A later *Save* overwrites the copy, never the original.
  To edit the original again, open it from the tree.
- **Indexing:** if the new file lies under the root of any open folder
  connection (the origin tab's, or another one's), that connection's
  `EditableStore::reindex_files` runs on it, and its browser trees and caches
  are updated as in §7.3. A target outside every open root changes no index;
  the status line says so: *"Saved to D:\…\x.dcm (not in an open folder)"*.
- **Same SOP Instance UID:** if the user did not change `SOPInstanceUID` and the
  copy lands under a root that already indexes that UID, the save review shows
  this warning before writing:

  > *"The copy keeps SOP Instance UID 1.2.3…. This folder will then contain two
  > instances with the same UID. The tree shows one entry for both: the most
  > recently written file, i.e. this copy. The original stays on disk but can
  > no longer be opened from the tree. Change SOPInstanceUID before saving if
  > both must be reachable."*

  Nothing is changed for the user (Premise). G4 (§7.2) makes "the most recently
  written file" true for displaying, opening and series loading alike.

  "Newest" is the file's mtime, not a record of who wrote it. If another tool
  later touches the original, the original wins again. That is the honest
  meaning of "newest", and the user can tell which file they are looking at
  from the tab tooltip, which shows its path.
- **The original's tab state:** the original was never written, so its tree
  nodes, caches and other tabs need no update.

*Save As* is available only in edit mode, i.e. only for instances from a folder
connection. Exporting a remote instance to a file is a different feature and
is not part of this plan.

## 8. Binary data (proposal)

Four kinds of binary value, each handled differently:

### 8.1 Small binary (OB/OW/OF/OD/OL/OV/UN ≤ 64 KiB, the `BULK_TEXT_MAX_BYTES` limit)

These are already displayed as `\`-separated numbers. Edit them in the same
text editor with a **Dec / Hex** toggle (`0A 1F 00 …` for OB/UN, `0x1234\…` for
OW). The parse checks element width, even total length (padding added on write
as the standard requires) and the count. This covers most private blobs and
LUT-like values.

### 8.2 Large binary (> 64 KiB, Pixel Data, encapsulated, Encapsulated Document)

No in-place editing; a text rendering of 150 MB helps no one. Instead:

- **Export value…** writes the raw bytes to a file. Native: as stored.
  Encapsulated: one file per fragment, or frames for multi-frame data.
  Encapsulated Document `(0042,0011)`: the document itself, with the
  extension from `MIMETypeOfEncapsulatedDocument` (`.pdf`, `.xml`, `.stl`, …).
  This works in **read-only** tabs too: it is a read, and useful on its own.
- **Replace value from file…** imports bytes into the element:
  - Native Pixel Data: if the byte length differs from
    `Rows × Columns × SamplesPerPixel × NumberOfFrames × BitsAllocated/8`, show
    a **warning** and still accept it: a truncated frame is a valid test case.
    No re-encoding, and no change to transfer syntax or photometric attributes.
  - Encapsulated Pixel Data: **refused** in this plan. Swapping compressed
    frames needs the transfer syntax and the fragment/offset table done right.
    That would be its own plan.
  - Encapsulated Document: replace the bytes only. A file type that no longer
    matches `MIMETypeOfEncapsulatedDocument` gets a warning; the attribute is
    left alone. Even-length padding on write.
  - Other OB/OW/UN: any length, padded to even.
- **Empty value** (zero-length, keeps the element) and **Delete**: always
  available.

### 8.3 Embedded documents (plan 16: XML/JSON/YAML inside a text or OB value)

Edit the **document as text** in a multi-line editor, not node by node. *Apply*
re-parses it with the same decoder (`embedded_decode`) and refuses invalid
XML/JSON/YAML. It then re-encodes into the original VR: string for text VRs,
UTF-8 bytes for OB/UN, even-length padded. The decoded child tree is rebuilt
from the result. Editing individual decoded nodes would need a document
round-trip that preserves formatting; that is out of scope.

### 8.4 Undo and memory

Replacing or deleting a large value moves the old element onto the undo stack
(§3), so one original stays in memory until save. After a successful save the
undo stack is cleared, which frees it.

## 9. Files touched

| File | Change |
|---|---|
| `src/backend/edit.rs` (new) | `EditableStore` trait |
| `src/backend/filesystem/edit_impl.rs` (new) | impl: `instance_path`, `reindex_files`, `archive_key` |
| `src/backend/filesystem/scan.rs` | G1, G2; forced variant of `sync_paths_in` |
| `src/backend/mod.rs` | `BuiltBackend.edit` |
| `src/dicomhelper/dicom_edit.rs` (new) | `AttrPath`, `EditOp`, `apply`, `strip_item`, `validate_value`, text↔`PrimitiveValue` |
| `src/dicomhelper/dicom_file.rs` | `AttrNode.path`; `DicomFileState` undo/redo/apply/revert |
| `src/dicomhelper/write.rs` (new) | `write_atomic`, moved from `anonymize_worker.rs` |
| `src/ui/attribute_editor/edit/` (new) | `mod.rs` edit-mode state, `panel.rs`, `menu.rs` (context entries), `binary.rs` (export/import, hex editor) |
| `src/ui/attribute_editor/{mod,tree_view,helpers}.rs` | edit toggle, path-keyed expansion/selection, change tint, header bar |
| `src/app/attr_save_worker.rs` (new) | atomic write, reindex, refresh gathering |
| `src/app/types.rs` | `EditTarget`, `TabContent::Attribute.edit`, `TaskResult::AttributeSaved`, `InstanceFileReady.edit_path` |
| `src/app/browser_tab.rs` | `edit_backend` |
| `src/app/task_handler/…` | `on_attribute_saved`: trees, caches, stale tabs |
| `src/app/tree_actions/mod.rs`, `navigation.rs`, `remote_open.rs`, `app_ui/tab_actions.rs`, `workspace_restore.rs` | pass the capability through |
| `src/app/tabs.rs` (close) and app exit | unsaved-changes prompt |
| `doc/` | user documentation: editing, binary export/import |

## 10. Phases

| # | Content | Done when |
|---|---|---|
| 1 | `dicom_edit.rs`: ops, inverses, typed parsing, validation, `strip_item`; `AttrNode.path` | unit tests: set/remove/insert at depth 3, item copy/template/empty, undo round-trips to an identical object, `US "512"` encodes as a 2-byte number |
| 2 | Index: G1–G4, `EditableStore`, `reindex_files` | tests: in-place rewrite with changed StudyUID reports old + new coordinates; removed reference sequence leaves no rows; two rewrites in the same second both re-index; two files with one SOP UID resolve to the **newer** one in `query_instances`, `paths_for_series_in_root` and `get_instance`, with the path as tie-break when the mtimes are equal |
| 3 | Edit mode UI for primitives at any depth: panel, add/delete, undo/redo, dirty marker, close prompt, read-only reasons | manual checklist A |
| 4 | Save and Save As pipeline §7 | manual checklists B and B′ |
| 5 | Sequences §6 | manual checklist C |
| 6 | Binary §8 | manual checklist D |

Phases 1–2 do not depend on the UI and can merge separately. G1/G2 also fix the
folder watcher.

## 11. Testing

Automated: phases 1 and 2 above, all machine-independent, using synthetic
objects in a temp root (the existing `backend_impl.rs` test helpers `temp_env`,
`backend`, `object_with`).

Manual (user), with a folder connection containing an RT set (use
`find-test-data`):

- **A:** Open an instance from a DICOMweb tab: no Edit toggle, reason shown.
  From a folder tab: toggle present. Edit PatientName, an item-level
  `ROIName`, a `US` value. Undo/redo. Expansion stays put. Close the dirty tab:
  prompted.
- **B:** Save. The review lists exactly the changes. The tree shows the new
  name. Edit StudyInstanceUID, save: the instance leaves the old study and
  appears under the new one in *both* browser tabs open on that folder. An RT
  bundle tab of the patient shows the stale bar, and Reload shows the change.
  Edit the file externally, then save: conflict dialog. Save twice quickly:
  second save is reflected.
- **B′ (Save As):** edit, then *Save As* into the same folder **with a changed**
  SOPInstanceUID. The original is byte-identical (compare the hash before and
  after), the copy appears as a second instance in the tree, and the tab now
  shows the copy's path. A further *Save* changes only the copy. Repeat
  **without** changing the UID: the review shows the duplicate warning, the
  tree shows one instance with the copy's values, and double-click opens the
  copy (check the tooltip path). *Save As* to a folder outside every connection: the status says it is
  not in an open folder, and no tree changes. Choosing the original's own path
  is refused.
- **C:** Add `OtherPatientIDsSequence` with one empty item and add attributes
  into it. In `StructureSetROISequence`: copy an item with values, copy one
  stripped, insert an empty one, move one up, delete one. Expansion follows.
  Saved file opens in dcmtk `dcmdump` without warnings.
- **D:** Edit a small private OB in hex. Export an RT Dose Pixel Data and
  re-import it: accepted. Import a file of the wrong size: refused. Export an
  Encapsulated PDF. Edit an embedded XML value, then try invalid XML: refused.
  Import a file of the wrong size: a warning, but the value is accepted and
  saved.
- **Premise:** edit `SOPInstanceUID`, then save. The review warns that the file
  meta disagrees, and `dcmdump` shows the old `MediaStorageSOPInstanceUID`.
  Add a private tag without its creator: warning, and no creator is added.
  Enter `20261399` in a DA: warning, and it is saved as typed.

## 12. Resolved questions (2026-10-09)

1. **File meta mirroring:** no. Group 0002 is never changed (decision 5).
2. **Stripped copies of nested sequences:** one template item per nested
   sequence (decision 6).
3. **Save As:** first dropped, then reinstated, because without it the
   original instance is lost (decision 7, §7.5). It never changes UIDs; it
   warns about duplicates instead.
4. **Moving files to match the folder layout:** no (decision 8).

The answers come from one principle, recorded as the Premise: this is an
expert tool for testing and correcting, and the user knows what they are doing.

## Implementation notes

Where the code departs from the text above.

- **G4 is "newest wins"**, not "path sorts first": one `ORDER BY` fragment,
  `NEWEST_COPY_FIRST` (`file_mtime DESC, file_path ASC`) in
  `filesystem/db/common.rs`, used by `query_instances`,
  `paths_for_series_in_root` and `file_path_for_sop_in_root`. The last one
  also prefers a copy in the study/series the caller came from, so a copy
  whose SeriesInstanceUID was edited does not hijack the old series node.
- **G1/G2 apply to full scans too.** A rewritten file's old row retires its
  references in every scan, not only in `reindex_files`; a rewrite that no
  longer parses drops its row instead of leaving it stale.
- **Expansion stays on `AttrNode::expanded`.** `DicomFileState` collects it by
  `AttrPath` before every rebuild, shifts it through item inserts/removals
  (`AttrPath::shifted`) and restores it, which gives §2.1's behaviour without
  moving the state out of the tree.
- **The save worker gets a clone**, not the moved object (§7). The UI keeps
  the object for the RT panel and the detail dialog while the save runs;
  editing is blocked until it returns.
- **No VM warning** (§5.3): the dicom-rs dictionary carries no value
  multiplicity.
- **Character set** (§5.2): non-ASCII text in a data set with no Specific
  Character Set is a *warning* — dicom-rs writes it. A declared character set
  that cannot encode the text is the hard error.
- **Other tabs** (§7.3 item 4) get one generic bar, *"changed on disk… close and
  reopen"*, with *Dismiss*, instead of per-type Reload buttons. Patient
  overviews use their existing stale marker.
- **The review setting** is *Settings → General → Review changes before the
  attribute editor writes a file*.
- **Read-only tabs:** workspace-restored attribute tabs, and loose files opened
  from disk. Remote-archive tabs say so in the header.
- **Window close** with unsaved edits asks *Quit without saving / Cancel*; the
  per-tab prompt offers *Save and close / Discard and close / Cancel*.
- **Files:** `backend/edit.rs` + `filesystem/edit_impl.rs` (capability and
  index tests), `dicomhelper/dicom_edit.rs` (model and tests),
  `dicomhelper/write.rs` (`write_atomic`, shared with the anonymizer),
  `ui/attribute_editor/edit/{mod,panel,binary}.rs`, `app/attr_edit.rs` (open
  and save), `app/task_handler/attr_saved.rs` (applying a save).
