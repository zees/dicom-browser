# Plan 74 — Instance Hex View (whole object, original bytes)

## Goal

The Attribute Detail dialog has a *Hex* tab that shows one element's bytes as
stored in the file. This plan adds a **hex pane for the whole instance**,
docked below the attribute tree of an instance view and linked to it:

- selecting tree rows scrolls the hex pane to the first selected element's
  first byte and selects from the first selected element to the end of the
  last;
- clicking a byte selects the tree row of the element it belongs to,
  expanding the sequences above it as needed;
- dragging over hex or ASCII selects in both columns, like the detail view;
- header parts are coloured like the detail view, plus colours of their own
  for the parts only a whole file has (preamble, `DICM`, item and delimiter
  headers, fragment items).

It works for every backend: file system, DIMSE and DICOMweb. Remote
instances show **the bytes as received**, not a re-encoding: DIMSE and
DICOMweb keep the retrieved bytes, and the instance cache stores them as
received from now on.

Out of scope: editing bytes; hex for the trace view, diff, or other read-only
views; DICOM JSON connections (they get no bytes, see §2).

## Evaluation

### What exists

- `dicomhelper::raw_layout::scan(&[u8], ts)` walks a whole file's headers and
  records a `RawSpan` per element and item, keyed by the `AttrPath` the tree
  rows carry (`AttrNode.path`). Tree row → bytes is a lookup. It records
  neither delimiters nor fragment items, and has no offset → element lookup.
- `ui/attribute_editor/hex_view.rs` draws rows, hit-tests, selects (drag,
  shift+click, edge scrolling), colours and copies, but is tied to a single
  span (`HexData.bytes` = one element, `byte_color` relative to its start).
  It reads the whole file on each open and requires a file on disk
  (`detail_dialog::hex_source`): remote instances get no hex at all today.

### Where bytes come from

| Source | Today | Original bytes available? |
|---|---|---|
| File system | `get_instance_object` parses the file; the attribute tab knows the path only when editable (`locate_for_edit`) | yes, the file |
| DICOMweb, Part-10 | `fetch_instance_bytes` → body buffer → `from_reader` parse; buffer dropped | yes, the body (or its multipart part) |
| DICOMweb, JSON | metadata + bulk data, rebuilt | **no**: there were never DICOM bytes |
| DIMSE C-GET | `PdvReader` streams P-DATA into `parse_dataset_until` | yes, the data set as received (no file meta: DIMSE has none) |
| DIMSE C-MOVE | `parse_as_dcm_object(dataset_bytes, …)` | yes, `dataset_bytes` |
| Instance cache hit | blob parsed | blob was written by `obj.write_to_file`: **re-encoded** |
| Instance cache miss | `store_object(&obj)` → re-encoded on the writer thread | — |

So for B the cache's write path changes: it stores the received bytes
instead of re-encoding the parsed object. That is also cheaper: no encode
on the writer thread.

### Memory

- **Files** (folder connection, local files, cache blobs) are
  **memory-mapped** (`memmap2`): the OS loads pages as rows are drawn and the
  scan touches headers; pixel data is never read unless scrolled to. A
  1 GB multi-frame costs a few MB of resident memory.
- **Freshly received remote bytes** have no file the viewer may keep (a cache
  blob is written asynchronously, may be refused, the cache may be off). They
  are kept **sparse**: every element value larger than 1 MiB keeps only its
  first 64 KiB; the rest of the instance is kept whole. In practice that cuts
  Pixel Data (and Float/Double Float Pixel Data, large private blobs) while
  every header, including all fragment item headers before the cut, stays
  exact. The scan runs on the full bytes before cutting, so the layout is
  complete and offsets after a cut stay correct. The pane draws a cut as one
  placeholder row: `… 48.2 MB of (7FE0,0010) not kept`.
- During a cache miss the received bytes and the parsed object coexist
  briefly (until the cache writer has the bytes and the sparse copy is made),
  as the DICOMweb path already does today.

### Mapping risks

- **Windows** refuses to replace or delete a file with a live mapping. The
  attribute save writes via `write_atomic` (rename over the original), and
  cache eviction deletes blobs. The viewer therefore holds the only strong
  reference to its mapping and **drops it before sending a save request**,
  re-mapping after `AttributeSaved`. A blob mapped during eviction is skipped
  (soft-fail, retried next sweep; `GRACE_SECS` already protects recently
  accessed entries).
- **Linux**: truncation of a mapped file by another process raises SIGBUS.
  Rename-replace (our save, most tools) is safe: the mapping keeps the old
  inode. Accepted, documented risk; `Mmap::map` is the one new `unsafe` call,
  in `dicomhelper/raw_bytes.rs` with a SAFETY comment.

## Decisions (agreed with the user)

1. The pane is **off by default** and opened by a toggle button in the
   attribute editor toolbar.
2. Tree selection scrolls to the **first byte** of the first selected
   element; the byte selection spans **first to last** selected element.
3. Hex → tree linking is included.
4. Preamble, `DICM`, item/delimiter headers and fragment items get **their own
   colours**. The selected element's value gets no extra highlight beyond the
   selection.
5. Only **instance views**, for **every backend** (file system, DIMSE,
   DICOMweb).
6. Remote instances show the **original received bytes** (option B); the
   instance cache stores them as received.
7. Files are **memory-mapped** (`memmap2`); received bytes are kept with
   large values cut.
8. Unsaved edits: the pane shows the bytes on disk (or as received) with the
   same warning as the detail view, and rescans after a save.

Proposed (confirm or change during review):

- **Toggle state** is per viewer tab and not persisted.
- **DIMSE file meta**: a received DIMSE data set has no file meta. The bytes
  shown (and cached) are a file meta group built locally (as
  `parse_dataset_until` already does) followed by the data set **exactly as
  received**. Fresh and cached views then show the same offsets; the banner
  says the meta group is local.
- **Old cache entries** (re-encoded before this plan) are not invalidated (no
  `INSTANCE_CACHE_GEN` bump, which would force re-downloading everything): a
  new column marks entries as stored-as-received. Old entries show their bytes
  with a "re-encoded by dicom-browser before caching" banner and age out
  normally.
- **Pane order**: the hex pane is the bottom-most panel; the RT summary panel
  (when present) sits between the tree and the hex pane.
- The **Attribute Detail Hex tab** reuses the viewer's raw bytes when it has
  them, so it also works for remote instances (it falls back to reading the
  file as now).

## Design

### 1. Raw bytes model — `src/dicomhelper/raw_bytes.rs` (new)

UI-independent; the backend produces it, the viewer consumes it.

```rust
pub struct RawInstance {
    pub bytes: RawBytes,
    pub origin: RawOrigin,
    /// Set for `Sparse` (scanned before cutting); computed lazily on a
    /// worker for `Mapped`.
    pub layout: Option<Arc<RawLayout>>,
    pub transfer_syntax: String,
}

pub enum RawBytes {
    /// A file on disk, mapped read-only.
    Mapped { path: PathBuf, map: memmap2::Mmap },
    /// Received bytes, whole: only between backend and the tab's worker (§2).
    Full(Arc<[u8]>),
    /// Received bytes with large values cut; segments sorted, disjoint.
    Sparse { len: usize, segments: Vec<(usize, Arc<[u8]>)> },
}

pub enum RawOrigin {
    File,                         // folder connection / local file
    Received { via: Transport },  // DIMSE C-GET/C-MOVE, DICOMweb Part-10
    Cached { as_received: bool }, // instance cache blob
}
```

- `RawBytes::len()`, `byte(off) -> Option<u8>`, `slice(range) -> Option<&[u8]>`
  (`None` inside a cut), `gaps() -> impl Iterator<Item = Range<usize>>`.
- `RawBytes::sparse_from(full: &[u8], layout: &RawLayout)`: cut rule above
  (`CUT_ABOVE = 1 MiB`, `KEEP = 64 KiB`); `RawInstance::into_kept()` scans a
  `Full` source, cuts it, and keeps the layout.
- `RawInstance::map_file(path)`: the single `unsafe` (`Mmap::map`).

### 2. Backend API — `DicomBackend`

```rust
/// The object plus its encoded bytes as the backend got them, when it has
/// them. Default: `(get_instance_object(..)?, None)`.
fn get_instance_object_raw(&self, study, series, sop, class)
    -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError>;
```

| Implementor | Raw |
|---|---|
| `FilesystemBackend` | `get_instance` path → `Mapped`, origin `File` |
| `DicomwebBackend` | Part-10: the body slice as `Full`, then parse it as now. JSON: `None` |
| `DimseBackend` C-GET | `PdvReader` gets an optional capture buffer (full reads only: never with a stop tag); bytes = local meta + captured data set |
| `DimseBackend` C-MOVE | the same from `dataset_bytes` |
| `CachingBackend` | hit → parse blob + `Mapped` blob (`Cached { as_received }`); miss → delegate, hand the `Full` bytes to the cache, return them unchanged |
| `RecordingBackend` | **must forward** (a wrapper missing it silently loses the bytes) |
| `FhirBackend`, test fakes | default |

Received bytes travel whole: `RawBytes` has a third variant
`Full(Arc<[u8]>)`, which the inner backends return (the DICOMweb body
buffer is shared, not copied). `CachingBackend` hands that `Arc` to the
cache writer, and the tab's worker calls `RawInstance::into_kept()` before
sending the result: `Full` becomes `Sparse`, so `Full` never reaches the UI
and the full buffer is freed once the cache writer is done with it. Without a
cache wrapper the same call simply cuts.

Only `remote_open::open_remote_instance_view` (and the local-file open path)
call the new method; every other worker keeps `get_instance_object`.

### 3. Instance cache — store as received

- `InstanceCache::store_bytes(archive_key, meta, bytes: Arc<[u8]>)` → new
  `WriteJob::Bytes`, written as-is into `tmp/` then committed like `Staged`.
  `CachingBackend::get_instance_object(_raw)` uses it whenever raw bytes came
  back; `store_object` stays for paths without them (JSON, batch paths not
  touched by this plan).
- Schema: `ALTER TABLE instance ADD COLUMN as_received INTEGER NOT NULL
  DEFAULT 0` (idempotent add in `open_db`); `CachedEntry` gains it.
- Eviction: a delete that fails (mapped on Windows) is soft-failed and
  retried by the next sweep.

### 4. Layout additions — `raw_layout.rs`

- Record **marks** besides spans: preamble `0..128`, `DICM`, item delimiter,
  sequence delimiter, Basic Offset Table item, fragment items (header only):
  `Mark { offset, len, kind: MarkKind }`.
- `HeaderIndex` built once after the scan: every element/item header and mark
  as `(offset, len, part)` sorted by offset (headers never overlap). Gives
  `part_at(off) -> Option<Part>` by binary search for colouring
  (`Part::{Preamble, Magic, Tag, Vr, Reserved, Length, ItemHeader, Delimiter,
  FragmentHeader}`; value bytes → `None`).
- `innermost_at(off) -> Option<&AttrPath>`: the smallest span containing
  `off` (linear over spans; only run on a click). Delimiters belong to the
  item/sequence they close; preamble and `DICM` to nothing.
- `scan` gains a variant over `RawBytes`? **No**: `Mapped` is a `&[u8]`, and
  `Sparse` is scanned before cutting, so `scan` keeps its signature.

### 5. Shared hex grid — `src/ui/hex_grid.rs` (extracted from `hex_view.rs`)

The row drawing, hit-testing, drag/shift selection, edge scrolling and copy
move here; `hex_view.rs` keeps only the detail tab's summary and load logic.

```rust
pub struct HexGridState { selection: Option<Selection>, scroll_to: Option<usize> }
pub struct HexGrid<'a> {
    id_salt: &'a str,
    bytes: &'a RawBytes,
    range: Range<usize>,                 // whole file, or one span
    part_at: &'a dyn Fn(usize) -> Option<Part>,
}
pub struct HexGridResponse { pub clicked: Option<usize> }  // press on a byte, no drag yet
```

- Selections are in **file offsets** (today: span-relative) so both users
  share one coordinate.
- Rows are virtual: a small row table maps row index → file offset, with one
  placeholder row per gap. `show_rows` stays uniform-height.
- `scroll_to` places the offset's row at the top (`vertical_scroll_offset`).
- Copy limit unchanged; a selection touching a gap copies only kept bytes
  and says so in the selection line.
- Part colours: the four existing ones plus five new, defined once next to
  `Part` and used by both legends.
- Tests move along (`hit_column`, dump alignment, selection text).

### 6. The pane — `src/ui/attribute_editor/hex_pane.rs` (new)

State on `AttributeEditorDialog`:

```rust
hex_pane: HexPaneState {
    open: bool,
    raw: Option<RawInstance>,           // set by the tab opener
    layout: LayoutState,                // Idle | Scanning(rx) | Ready(Arc<RawLayout>, HeaderIndex) | Failed
    grid: HexGridState,
    synced: Option<(usize, usize)>,     // tree selection last pushed to the grid
    from_hex: bool,                     // the tree selection was set by a hex click
}
```

- **Toggle**: a `Hex` button in the editor toolbar, shown when `raw` is set
  (instance views only, since only they set it); disabled with a tooltip for
  DICOM JSON connections ("this connection retrieves DICOM JSON; no encoded
  bytes"). First open of a `Mapped` source starts the scan on a worker.
- **Layout**: `egui::Panel::bottom("attr_hex_pane")`, resizable, default
  40 % of the height, added before the RT panel so it is outermost.
- **Header line**: source and origin (`File` path / `Received via DIMSE
  C-GET` / `Cached, as received` / `Cached, re-encoded` banner), encoding,
  size, scan error with its offset (bytes after it uncoloured), unsaved-edit
  warning, local-meta note for DIMSE.
- **Tree → hex**: each frame compare `(sel_anchor, sel_cursor)` row range to
  `synced`; on change (and not `from_hex`) look up the first and last row's
  `AttrPath` spans, select `first.offset ..= last.end - 1`, `scroll_to =
  first.offset`. Rows not in the bytes (added by an unsaved edit) → message
  in the header line, grid unchanged.
- **Hex → tree**: `HexGridResponse::clicked` → `innermost_at` → expand every
  ancestor `AttrNode` on the path, find its visible row index, set
  `sel_anchor = sel_cursor = (row, 0)`, scroll the tree to it (existing
  `search_scroll_to`), set `from_hex` so the tree → hex step does not replace
  the user's byte selection with the whole element.
- **Saves**: before emitting `EditRequest::Save*` the viewer drops `raw`
  (unmaps); `AttributeSaved` re-maps the new file and rescans.

### 7. Wiring the instance views

- `TaskResult::InstanceFileReady` gains `raw: Option<RawInstance>`;
  `remote_open` calls `get_instance_object_raw`; `on_instance_file_ready`
  passes it to the viewer (`viewer.set_raw(raw)`) after
  `apply_edit_capability`.
- Local files (`local_files::open_local_file`): `RawInstance::map_file(path)`.
- Trace view, diff, and other `view_*` callers never set `raw`, so they get
  no button.
- `detail_dialog::hex_source` prefers the viewer's `raw` (shares the mapping
  or sparse segments; no file read) and falls back to the file path.

## Steps

1. `raw_layout`: marks, `HeaderIndex`, `innermost_at` + unit tests.
2. `raw_bytes`: `RawBytes`/`RawInstance`, `sparse_from`, `map_file`; add
   `memmap2` + tests.
3. Extract `ui/hex_grid.rs` from `hex_view.rs` (file offsets, gaps, new
   colours); the detail Hex tab on top of it. No behaviour change besides
   colours: manual check of the detail tab.
4. `DicomBackend::get_instance_object_raw`: default, filesystem, DICOMweb
   Part-10, DIMSE C-GET capture and C-MOVE, `RecordingBackend` forwarding.
5. Instance cache: `store_bytes`, `as_received` column, `CachingBackend`
   hit/miss paths, eviction soft-fail.
6. `hex_pane.rs` + toolbar toggle + panel order; `InstanceFileReady` /
   local-file wiring; save unmap/remap.
7. Tree ↔ hex linking.
8. `doc/` user documentation: the pane, colours, origins, cuts.

## Tests

- `raw_layout`: marks for preamble/`DICM`/delimiters/fragments on synthetic
  files (explicit/implicit LE, big endian, undefined-length SQ, encapsulated
  pixel data with BOT); `part_at` on every header byte; `innermost_at` for a
  nested item element, a delimiter, the preamble.
- `raw_bytes`: `sparse_from` keeps headers and small values whole, cuts only
  values over the limit, offsets after a cut unchanged; `byte`/`slice` across
  segment edges and in gaps.
- `hex_grid`: row table with gaps (row ↔ offset round trip); existing
  hit-column/dump/selection tests in file offsets.
- Backends: C-GET capture equals the bytes the fake archive sent (existing
  `fake_archive`); a stop-tag read captures nothing; DICOMweb Part-10 raw
  equals the served body, multipart part unwrapped; JSON returns `None`.
- Cache: a miss stores the received bytes byte-identical (`as_received = 1`);
  a hit returns `Mapped` with the flag; an old row (column default) reads as
  re-encoded; a failed blob delete leaves the row for the next sweep.
- Wrapper forwarding: `RecordingBackend` and `CachingBackend` return raw
  bytes from a fake inner backend.

## Manual test checklist (user)

1. Folder connection, open a CT instance: no hex pane; click *Hex*: pane opens
   below the tree, preamble/`DICM`/meta coloured, legend shows every part.
2. Click a tree row (e.g. Patient Name): pane scrolls, row with its tag at
   top, element selected in hex and ASCII.
3. Shift-select several rows: selection spans first element start to last
   element end.
4. Expand nothing, click a byte inside a nested sequence item in hex: the tree
   expands to it and selects the row; the byte selection stays as clicked.
5. Drag in hex and in ASCII: both columns highlight; Ctrl+C copies hex or
   text depending on the column.
6. A large multi-frame or dose: opening the pane is quick, memory stays low;
   scrolling into pixel data works.
7. Encapsulated (JPEG) instance: Basic Offset Table and fragment item headers
   coloured.
8. DIMSE connection (C-GET and C-MOVE), cache **off**: open an instance, *Hex*
   shows "Received via DIMSE", local-meta note, pixel data cut row; headers
   after the pixel data (if any) at correct offsets.
9. Same with cache **on**: second open shows "Cached, as received", no cut
   row, same offsets as the first open.
10. DICOMweb Part-10 connection: same as 8/9. DICOMweb JSON connection: *Hex*
    disabled with the JSON tooltip.
11. An instance cached before this change: banner "re-encoded".
12. Edit mode: change a value, pane shows the unsaved warning; save: pane
    reloads with the new bytes (on Windows: the save succeeds with the pane
    open).
13. Attribute Detail → Hex tab on a remote instance: now works.
14. Trace view and diff: no *Hex* button.

## Follow-ups (not in scope)

- Hex for the trace view's captured data sets (the trace store holds the
  PDU bytes; a natural next consumer of `HexGrid`).
- Lazy fetch of a cut remote value (WADO-RS bulk data for one element).
- Search for byte patterns / go-to-offset in the pane.
