# C-GET In-Memory Retrieval

## What Was Changed

Prior to this change, every DIMSE C-GET sub-operation wrote the received dataset to a
temporary Part-10 file on disk (`/tmp/<uuid>.dcm`) via `save_temp_dcm`. The file was
then read back and parsed to a `DefaultDicomObject` by the caller. These temp files were
**never deleted**, causing unbounded disk growth over time.

The change eliminates all temp-file I/O from the C-GET path by mirroring the approach
already used by C-MOVE: decode dataset bytes directly to `DefaultDicomObject` in memory
via the existing `parse_as_dcm_object` helper.

### Files Modified

| File | Change |
|---|---|
| `dimse.rs` | `do_cget`, `do_cget_series`, `do_cget_parallel_instances` now return/callback `DefaultDicomObject`; `get_instance_object` and `get_series_objects` call them directly; `get_series` (PathBuf path) inlines a temp write for the rare fallback case; `save_temp_dcm`, `build_file_meta`, `write_temp_dcm` deleted; `do_cstore_object` added for in-memory C-STORE |
| `mod.rs` | `get_instance` given a default implementation (calls `get_instance_object` + writes temp); `store_instance_object` added as a required trait method |
| `dicomweb.rs` | `get_instance` override removed (now uses trait default); `store_instance` refactored to delegate to new `stow_rs_bytes` helper; `store_instance_object` implemented via `obj.write_all` + `stow_rs_bytes` |
| `filesystem/mod.rs` | `store_instance_object` implemented via `obj.write_to_file`; keeps its `get_instance` override to return the real file path (no temp) |
| `app/diff.rs` | Both diff-open code paths switched from `get_instance` to `get_instance_object` |
| `app/types.rs` | `DiffViewerReady` changed from carrying two `PathBuf`s to `Result<(String, DefaultDicomObject, String, DefaultDicomObject), String>` |
| `app/task_handler.rs` | `DiffViewerReady` handler calls `DicomDiffViewer::from_objects` instead of `from_files` |
| `ui/diff_viewer.rs` | `DicomDiffViewer::from_objects` added |
| `ui/trans_move_dialog.rs` | Transfer loop switched from `get_instance` + `store_instance` to `get_instance_object` + `store_instance_object` |

### Data Flow After the Change

```
C-STORE-RQ received (raw dataset bytes)
  │
  └─ parse_as_dcm_object(bytes, ts, sop_class, sop_instance)
       │  (decode_dataset + FileMetaTableBuilder — zero disk I/O)
       │
       ▼
  DefaultDicomObject  ←── lives in RAM
       │
       ├─ series viewer / instance viewer
       │    get_series_objects → do_cget_series / do_cget_parallel_instances
       │    callback receives DefaultDicomObject → decode frames directly
       │
       ├─ diff viewer
       │    get_instance_object → DefaultDicomObject passed in DiffViewerReady
       │    DicomDiffViewer::from_objects builds tree without touching disk
       │
       └─ transfer dialog
            get_instance_object → store_instance_object
            DIMSE: do_cstore_object (re-encodes in memory, sends C-STORE)
            DICOMweb: write_all → Vec<u8> → STOW-RS multipart body
            Filesystem: write_to_file → destination path
```

`get_instance` (PathBuf) and `get_series` (PathBuf callback) still exist as fallbacks.
`get_instance` is now a trait default that calls `get_instance_object` + writes a temp
file; it is only called if some future code explicitly requests a file path. The
filesystem backend overrides it to return the real on-disk path without creating a temp.

## What Was Learned

### C-GET vs C-MOVE Retrieval Model

- **C-GET** is client-pull: the SCU opens a single association and the SCP sends
  C-STORE-RQ sub-operations back over the *same* association. The SCU must therefore
  negotiate storage SOP classes alongside the C-GET service class in the same
  association request.
- **C-MOVE** is server-push: the SCU sends a C-MOVE-RQ and then the SCP opens a
  *separate* association back to the SCU's listener port to deliver the instances. This
  requires the SCU to bind a local port and act as a storage SCP.

Both deliver raw dataset bytes. The difference is association topology, not data format.

### Series Retrieval Modes

C-GET supports two retrieval strategies, configurable via `RetrieveMode` in settings:

- **`SeriesGet`** — one association, SERIES-level C-GET-RQ. The SCP sends all instances
  as sub-operations within that single association. Efficient for servers that support
  series-level C-GET. Sub-operations arrive serially; the callback fires as each one
  completes, enabling pipelined decoding while the network transfer is still in progress.
- **`ParallelInstanceGet`** — one association per instance (limited by
  `max_associations`). Requires a C-FIND first to discover all instance UIDs. Useful for
  servers that only support IMAGE-level C-GET. Instances can arrive out of order.

### Trait Design: get_instance vs get_instance_object

The `DicomBackend` trait has two instance-retrieval methods:

- `get_instance_object` — the primary method; returns a `DefaultDicomObject` in memory.
  All viewer and transfer code calls this. Backends override it to avoid disk I/O.
- `get_instance` — returns a `PathBuf`. The trait provides a default implementation that
  calls `get_instance_object` and writes a temp file. The filesystem backend overrides it
  to return the real file path. No other backend needs to override it.

The same pattern applies to `store_instance` / `store_instance_object`.

### parse_as_dcm_object vs save_temp_dcm

`parse_as_dcm_object` decodes the raw dataset bytes directly:

```rust
let dataset = decode_dataset(bytes, ts_uid)?;          // InMemDicomObject
let meta = FileMetaTableBuilder::new()
    .media_storage_sop_class_uid(sop_class)
    .media_storage_sop_instance_uid(sop_instance)
    .transfer_syntax(ts_uid)
    .build()?;
Ok(dataset.with_exact_meta(meta))                       // DefaultDicomObject
```

The old `save_temp_dcm` built the same data but wrote it to disk and returned a path
that the caller then re-read with `OpenFileOptions::open_file`. This was a round-trip
with no benefit: the bytes were assembled in RAM anyway.
