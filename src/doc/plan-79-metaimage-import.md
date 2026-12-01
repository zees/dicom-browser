# Plan 79 — MetaImage (.mha / .mhd) import

## Goal

Open MetaImage volumes (ITK `.mha` with inline data, `.mhd` + `.raw`/`.zraw`) in
the MPR viewer, a single file or a folder of them, and convert them to DICOM
when they are needed as DICOM later on (RTSTRUCT on top, registration, transfer
to an archive).

MetaImage carries no patient, study or series identity. The source files are
known to contain no patient-related information, so the importer never has to
carry identity over; it **makes it up**, and says so in the data.

Two modes, deliberately separate:

1. **View** (Phases 0–2): the file becomes an in-memory `ImageVolume` in an MPR
   tab, the same way the phantom does (plan-58). No DICOM is created, and none
   of the filesystem backend is touched.
2. **Convert** (Phase 3): the file becomes a real CT or MR series with a
   placeholder patient and UIDs derived from the file content, written to a
   folder or zip, or stored to the active connection. After that it is ordinary
   DICOM and every part of the app applies.

Out of scope: writing MetaImage, 4-D volumes (`NDims = 4`), vector images
(`ElementNumberOfChannels > 1`, see §7 O4), `ElementDataFile = LIST`,
NIfTI (§7 O6).

## 1. Why not index MetaImage files as DICOM instances

The obvious alternative is to have the filesystem backend index an `.mha` as N
made-up instances and build each DICOM object on the fly in
`get_instance_object`. That is rejected because the app treats
`instances.file_path` as a DICOM file throughout:

- `local_series_paths` / `get_instance_files` hand paths straight to the
  anonymizer (`anonymize_worker.rs:877`), trans-move (`trans_move_worker.rs:341`),
  workspace export (`workspace_export.rs:404`) and scope fetch.
- The attribute editor, hex view (plan-74), diff and delete read or write the
  file at that path.
- The index has one row per file (`file_path TEXT PRIMARY KEY`), while an MHA is
  one file with many slices, and the MPR loader cannot stack multi-frame
  images.

Each of those would need a special case. Converting explicitly (Phase 3) gets
the same result, with DICOM on disk that every consumer already handles.

## 2. What exists

| Piece | Where | Reuse |
|---|---|---|
| In-memory volume into an MPR tab | `app/phantom_worker.rs` `open_phantom_preview`, `render_into_tab` | Pattern, almost line for line: `push_tab` → `SeriesViewerWl` → `MprVolumeReady`, never `SeriesViewerDone` |
| Volume constructor | `ImageVolume::uniform(data, (dz,dy,dx), origin, iop, modality)` (used by `model::phantom::to_image_volume`) | Yes. MetaImage spacing is always uniform, so none of the plan-76 lattice work applies |
| Voxel-mask structures | `model::phantom::to_structures` → `StructureGeometry::VoxelMask(SegMask)`, `TaskResult::Structures3DReady` | Pattern, for label maps (Phase 2). Axis-aligned grids only |
| Dispatch by file type | `app/local_files.rs` `process_local_paths` (Open File, drag & drop, CLI, second-instance forward) | Add an `.mha`/`.mhd` branch beside `zip` and `is_capture_file` |
| Memory-only tab skipped on workspace save | `app/workspace_ops.rs:241` (`PHANTOM_TAB_PREFIX`) | Same for the MetaImage prefix (§7 O5) |
| DICOM CT writer, deterministic UIDs, DS formatting, folder / zip / store | `app/phantom_export/mod.rs`: `CtSeries`, `ExportUids`, `derive_uid`, `ds`, `write_files`, `write_zip`, `store_set` | Phase 3. `CtSeries::new` and `Header::new` take a `PhantomRecipe`, so the generic part has to be split out first (§6.1) |
| zlib | `flate2` (already in `Cargo.lock` through another crate) | Add as a direct dependency |

## 3. The format: what is read and how it maps

The header is text lines `Key = Value`, ending at `ElementDataFile`. With
`ElementDataFile = LOCAL` the binary data starts right after that line's
newline. Otherwise it names a file relative to the header, where
`HeaderSize = -1` means "the data is the last N bytes" and a positive value is
a byte offset to skip.

| Key (aliases) | Use | If missing or bad |
|---|---|---|
| `ObjectType` | must be `Image` | warn, carry on |
| `NDims` | 3 (or 2, §7 O3) | reject |
| `DimSize` | `nx ny nz` | reject |
| `ElementSpacing` (`ElementSize`) | `dx dy dz` mm | reject: spacing is what MPR exists for |
| `Offset` (`Position`, `Origin`) | IPP of voxel (0,0,0), LPS mm | `0 0 0`, warn |
| `TransformMatrix` (`Rotation`, `Orientation`) | direction cosines → `iop` + slice normal (§3.1) | identity, warn |
| `ElementType` | `MET_UCHAR/CHAR/USHORT/SHORT/UINT/INT/FLOAT/DOUBLE`, `MET_LONG/ULONG` (4 bytes, per MetaIO's `MET_ValueTypeSize`), `MET_LONG_LONG/ULONG_LONG` (8 bytes) | reject anything else |
| `ElementNumberOfChannels` | must be 1 | reject (§7 O4) |
| `BinaryDataByteOrderMSB` (`ElementByteOrderMSB`) | byte order | little-endian |
| `CompressedData` / `CompressedDataSize` | zlib stream (`flate2::read::ZlibDecoder`) | uncompressed |
| `AnatomicalOrientation` | **ignored**: often wrong in real files; the matrix is the authority | — |
| `ElementMin/Max`, `CenterOfRotation`, `Modality` | `Modality = MET_MOD_CT/MR` is a hint for §3.2 | — |

Parse leniently in the repo's way: unknown keys are skipped with a `debug!`,
recoverable problems degrade with a `warn!` and are listed as `notices` in
`MetaImageHeader` (shown in the tab like `ImageVolume::spacing_notice`), and
nothing panics. A data size that doesn't match `nx·ny·nz·bytes` is an error.

### 3.1 Geometry

MetaImage physical space is LPS, the same as DICOM patient space, so no axis
flip is needed. Voxel `(i,j,k)` (i fastest) maps to
`Offset + D · (i·dx, j·dy, k·dz)`, where the columns of `D` are the
directions of the i, j and k axes.

- `iop[0..3]` = direction of i (increasing column index), `iop[3..6]` =
  direction of j (increasing row index), as documented on `ImageVolume::iop`.
- The k axis must be `±(i × j)` (it can be `-` for a left-handed stack).
  `ImageVolume` has no separate slice direction, so for a left-handed matrix
  the importer **reverses the z order of the data** and moves the origin to the
  last slice, which makes `k = +(i × j)`. That keeps `voxel_to_patient` exact.
- A `D` that isn't orthonormal within 1e-4 is rejected; shear can't be
  represented.

**Risk: `TransformMatrix` element order.** MetaIO's storage order relative to
ITK's direction matrix is a well-known source of transposition errors, and
axis-aligned data hides the mistake completely. The parser takes the nine values
as the i direction, then j, then k (`values[0..3]` is the i-axis direction),
which is how ITK's `MetaImageIO` reads them (`SetDirection(i, values[3i..])`).
This still has to be **confirmed against an oblique file written by
ITK/SimpleITK** with a known `GetDirection()`: the opt-in test
`itk_written_file_orientation` takes `MHA_TEST_FILE` and `MHA_TEST_IOP` (six
comma-separated values, `GetDirection()` columns 0 and 1) and is a no-op when
unset. If the assumption turns out wrong, transposing in one place in
`parse_fields` fixes it.

### 3.2 Values, modality, window

MetaImage has no rescale and no modality. `ImageVolume.data` is `f32` "HU".

- Values are copied unscaled into `f32`.
- Modality guess: `Modality = MET_MOD_CT` → CT; `MET_MOD_MR` → MR; otherwise
  CT if the signed minimum is ≤ −900 and the 99th percentile is ≤ 4000, else
  MR. It sets `ImageVolume::modality`, which the 3-D pane and the info pane
  read. **As built:** the override is an *Open as Auto / CT / MR* choice per
  row of the list tab (§5.2), not a toggle on the MPR tab, which would need a
  volume replacement path in `MprViewer`. A file already open is focused; the
  status line says to close its tab to reopen it as another modality.
- Initial window: CT → the soft-tissue preset (40 / 400); MR → 1st–99th
  percentile of the non-zero voxels.

## 4. Phase 0 — parser (`src/model/metaimage.rs`) — done

Built as planned. Differences: `read_voxels` takes the header path too (the
inline data is in it), errors are a `MetaImageError(String)`, and
`ModalityChoice` lives here too (`resolve` = guess or the user's pick). The header
read is capped at 1 MiB, so a large binary file without newlines is never read
whole.

Pure: no egui, no dicom-rs (it belongs in `model`).

```rust
pub struct MetaImageHeader {
    pub dims: [usize; 3],          // nx, ny, nz
    pub spacing: [f64; 3],         // dx, dy, dz
    pub offset: [f64; 3],
    pub direction: [[f64; 3]; 3],  // columns: i, j, k axis directions
    pub element: ElementType,
    pub msb: bool,
    pub compressed: bool,
    pub data: DataLocation,        // Inline { offset } | External { path, header_size }
    pub modality_hint: Option<String>,
    pub notices: Vec<String>,
}

pub fn read_header(path: &Path) -> Result<MetaImageHeader, MetaImageError>;
pub fn read_voxels(h: &MetaImageHeader, cancel: &AtomicBool) -> Result<Vec<f32>, MetaImageError>;
pub fn to_image_volume(h: &MetaImageHeader, voxels: Vec<f32>, modality: &str) -> ImageVolume;
```

`read_header` reads only the header (it stops at `ElementDataFile`), which keeps
listing a folder fast (§5.2). `read_voxels` decompresses in a streaming way
and converts to `f32` in one pass (`rayon` over z slabs once the bytes are
in memory).

Tests (synthetic, written to a `tempfile` dir by the test itself; no fixtures):

- Every `ElementType` × byte order round-trips a known ramp.
- Inline, `.mhd` + `.raw`, `HeaderSize = -1` and positive, compressed
  inline and external.
- Aliases (`Position`, `Rotation`, `ElementSize`) are accepted.
- Oblique direction → `iop` and `voxel_to_patient` of the corners.
- Left-handed `k` → z reversed, origin moved, corners unchanged in patient mm.
- Truncated data, `NDims = 4`, 3 channels, non-orthonormal matrix → errors,
  not panics.
- Opt-in `MHA_TEST_FILE` (the §3.1 orientation check).

## 5. Phase 1 — view — done

As built (`app/metaimage_worker.rs`, `ui/metaimage_list.rs`,
`TabContent::MetaImageList`, `TabAction::MetaImageList`):

- The header of a single file is read on the UI thread before the tab
  opens (a few hundred bytes), so an unreadable file reports in the status
  line instead of opening an empty tab. Header notices go to the MPR viewer's
  warning banner, and the summary to the tab's hover detail.
- Recent items: single files only. A MetaImage folder is not recorded, since
  reopening a recent folder would go to the DICOM folder scan.
- §5.3's review found nothing to disable (see there).

### 5.1 One file

`process_local_paths`: a file with extension `mha` or `mhd` (case-insensitive)
→ `open_metaimage(path)` in a new `src/app/metaimage_worker.rs`, following
`open_phantom_preview`:

- Dedup key `series_uid = "metaimage:<canonical path>"`
  (`METAIMAGE_TAB_PREFIX`). The same file again focuses its tab.
- Placeholder patient: `PatientTag { id: "MHA-<8 hex of path hash>",
  name: "MHA^<parent folder name>" }`. Files from one folder share one patient,
  so they group together in the tab bar (`TabGroup::of`).
- Label: the file stem. Detail: `"MetaImage, nx×ny×nz, dx×dy×dz mm, <type>,
  <modality guess>"` plus any header notices.
- Worker thread: `read_header` → `read_voxels` (cancelled through
  `CancelOnDrop` when the tab closes) → `SeriesViewerWl` → `MprVolumeReady`.
  Never `SeriesViewerDone`. Errors → `SeriesViewerError`.
- Recent items: recorded like other local files (`record_recent_local_file`).

### 5.2 A folder

*File → Open MetaImage Folder…* (beside *Open Folder…*), so a folder of
`.mha` never goes into the DICOM scan. It opens a **MetaImage list tab**
(`TabContent::MetaImageList`, `TabGroup::Misc`): a non-recursive (§7 O2) list
of every `.mha` / `.mhd` with dims, spacing, type, size and modality guess,
from `read_header` only, on a worker. It has per-row and multi-select
*Open*, and *Convert to DICOM…* in Phase 3. Opening 100 cases at once as 100
MPR tabs isn't useful; the list is how a folder is browsed. A row whose header
fails to parse shows the error in place.

The view is pure UI and lives in `src/ui/metaimage_list.rs`. It returns
actions that `app` applies after the closure (the deferred-changes rule).

### 5.3 Not available in view mode (by design)

No Frame of Reference, no SOP UIDs, so: no RTSTRUCT/SEG/dose overlay from the
archive, no registration, no DICOM tag panes, no transfer or export of the tab.
Each of these needs Phase 3. Where a menu item would otherwise show up for an
MPR tab, it is disabled with the hover text *"MetaImage (in memory): convert
to DICOM first"*. Find those items by checking every match on
`TabContent::Mpr` that reaches the backend through `series_uid`. The phantom
tabs already make that code tolerate an unknown UID, so this is a review, not
new plumbing.

**Review result:** no item needed disabling, so the hover text above was not
added. The MPR tab's context menu has no instance items
(`tab_has_instance_menu` excludes `Mpr`). The viewer's backend-bound actions
(`tab_content_view.rs`: RT dose selection, base image set, RT images, open
instance by UID) only appear once archive references are found, which a
MetaImage tab never gets. Defacing is disabled while the frame of reference
is unknown (`deface_pane.rs`). `bundle_image_sets` and `attr_saved` match
UIDs that a `metaimage:` key never equals. The one change: the tab hover shows
the file path instead of the `metaimage:` key.

## 6. Phase 2 — label maps as structures — implemented, manual check pending

Segmentation outputs (nnU-Net, TotalSegmentator, Grand Challenge) are usually
integer MHAs beside the image.

As built (`metaimage::check_same_grid`, `metaimage::label_structures`,
`app/metaimage_worker.rs` `pick_metaimage_label_map`):

- Entry point: *Add label map…* in the MetaImage MPR tab's context menu
  (right-click or ⋮), enabled once the image has loaded. A file dialog
  starts in the image's folder. The list-tab pairing below is not built:
  a label map in `labelsTr/` beside `imagesTr/` is reached through the
  dialog anyway.
- The grid check runs on the UI thread from the two headers, so a mismatch
  reports in the status line at once. Voxels are read and split on a worker
  (cancelled when the tab closes, or by a newer label map). A file that turns
  out not to be a label map (non-integer or negative values, more than 255
  labels, no non-zero voxel) leaves the tab as it is, with a banner warning.
- Float files are accepted when every value is a non-negative integer.
- Flipped and permuted axis-aligned grids (e.g. direction `diag(-1,-1,1)`)
  are re-indexed so the mask runs along increasing patient coordinates.
  Only truly oblique grids are refused.
- More than 32 labels start hidden, so ~100 meshes aren't built at once.
- A new label map replaces the previous one (`set_structures`).
- Names are `Label <n>`. No sidecar is read (§9 O8 still open). Colours come
  from `model::structures::fallback_color`, moved there from `seg_worker`.

- **Detection:** `ElementType` is an integer type, and the volume has ≤ 255
  distinct values, including 0. Only checked when the file is opened as an
  overlay, never used to route files.
- **Pairing:** *Add label map…* in the MPR tab of a MetaImage image (and in the
  list tab: a row checked as "label map of" another row). The label map has to
  be on the same grid as the image (dims, spacing, offset and direction equal
  within 1e-3 mm). Otherwise it is rejected with the reason. Resampling is out
  of scope (§7 O7).
- **Structures:** one `Structure3D` per non-zero label, `VoxelMask(SegMask)`
  over its bounding box with `origin_mm` in **MPR-local mm** (the bounding box
  min × spacing, as `to_structures` does). Names: `Label <n>`, or from a
  sidecar `<stem>.json` / `.txt` label table if present (§7 O8). Colours from
  the existing structure palette. Sent as `Structures3DReady`.
- **Oblique grids are not shown** (the `SegMask` contract is patient-axis
  aligned, see CLAUDE.md), with a warning, as `to_structures` already does.
  Supporting them means resampling, which is §9 O7.

## 7. Phase 3 — convert to DICOM — implemented, manual check pending

As built:

- **3a split** (`app/dicom_export.rs`): the element helpers (`put`, `text`,
  `ds`, `finish`, …), `derive_uid`, and delivery through an `ObjectSet`
  trait (`len`, `sop_class(n)`, `item(n)` built on demand) with
  `write_files` / `stage_dir` + `zip_staged` / `store_set` / `deliver`.
  Store shards are runs of one SOP class cut to the backend's chunk size,
  which is what `store_set` did by hand before. `phantom_export` re-exports
  the helpers, so its RT writers and `rtstruct_to_seg` kept their paths.
  `ExportDestination` / `ExportEvent` moved to `ui/export_job.rs` (with
  `DestinationKind` and its file dialogs), and `ExportEvent` gained
  `Notice`. `CtSeries` / `Header` stay phantom-specific: the MetaImage
  writer does not share them (they carry scanner parameters a conversion
  must not claim).
- **3b writer** (`app/metaimage_export.rs`): `ImageSeries` (an `ObjectSet`
  per file) and `run_conversion` (files one after another, one volume in
  memory; a zip stages every file and zips once). Pixels from
  `metaimage::PixelEncoding`: integers within `i16` / `u16` as they are,
  anything else quantised to `i16` over the data range, with
  `LossyImageCompression = 01`, a note in `ImageComments`, and a notice in
  the form. A file that can't be read is skipped with a notice; the others
  go on.
- **UI:** *Convert to DICOM…* in the list tab toggles a form (patient
  ID/name defaulting to the folder's placeholder, *One study per file*,
  destination). The per-row *Modality* column (formerly *Open as*) picks CT
  or MR for each file. The MetaImage tab's context menu has *Convert to
  DICOM…*, which opens its folder's list with that file selected and the
  form shown. Progress and notices show in the form, not per row.
- **Not built:** *Include label maps as SEG* (Phase 2 has no list-tab
  pairing to take the label map from). `seg::build` is phantom-specific;
  the plan-75 `write_binary_seg` is the generic SEG writer to use when it
  is added.
- Dates: study, series and content date are the conversion's; no
  acquisition date. `PatientPosition` is empty (type 2C, nothing known).
- Verified by `converted_series_loads_back` (MHA → DICOM → filesystem index
  → `load_series_volume`: geometry of an oblique file, values exact for
  `MET_SHORT` CT and `MET_USHORT` MR, within half a step for `MET_FLOAT`)
  and `conversion_is_deterministic` (same UIDs twice, one study per folder
  or per file).

### 7.1 Split out the generic writer from `phantom_export`

`CtSeries` and `Header` take a `PhantomRecipe` for the kernel, window presets,
body part, name and title. Extract the part that doesn't depend on the recipe
into `app/volume_export.rs` (name to be decided):

- `SeriesHeader`: patient, study, series, FoR UIDs, descriptions, dates.
- `ImageSeriesWriter`: from a `Volume`-like source (dims, spacing, origin,
  direction, `i16`/`u16` pixels, rescale), writes per-slice CT **or MR** Image
  Storage objects.
- `write_files` / `write_zip` / `store_set` keep their signatures and move
  along with it.

`phantom_export` then becomes a client of that module. This is a pure refactor
with `exported_series_loads_back_identically` as the safety net. It ships on its
own, before any MetaImage code uses it.

### 7.2 What a converted series carries

- **Identity:** patient ID/name from the folder (as in §5.1), editable in the
  convert dialog. Birth date and sex empty (type 2). `PatientIdentityRemoved =
  YES`, `DeidentificationMethod = "Synthetic identity: converted from
  MetaImage, no source identity"`.
- **UIDs:** `derive_uid` keyed by SHA-256 of the voxel bytes plus the geometry,
  so converting the same file again gives the same UIDs (and an archive
  recognises the same SOPs). Every file of one folder conversion shares Study
  UID and Frame of Reference UID (one folder = one acquisition session,
  §7 O1), with a per-file Series UID.
- **Series:** `ImageType = DERIVED\SECONDARY`, `SeriesDescription = <file
  stem>`, `DerivationDescription = "Converted from MetaImage <file name>"`,
  instance numbers 1…nz, IPP per slice, the IOP from §3.1, `SliceThickness =
  dz`, `SpacingBetweenSlices = dz`.
- **Pixels:** integer types that fit `i16`/`u16` are written as is
  (`RescaleSlope 1`, `RescaleIntercept 0`). Wider integers and float data are
  quantised to `i16` with a slope and intercept chosen from the data range, and
  the convert dialog reports the step size. CT gets `RescaleType HU`. For MR,
  rescale attributes aren't part of the MR Image IOD: the converter writes
  them anyway (the app reads them, as many viewers do) **and** says in the
  dialog that the output is lossy and not strictly IOD-conformant (§7 O9).
- **Label maps** (Phase 2 pairs) can be written as a SEG on the converted
  series, through `phantom_export::seg::build` after the same split (with RLE
  per plan-75).

### 7.3 UI

*Convert to DICOM…* in the list tab (selected rows) and the MPR tab context
menu, with a small dialog: patient ID/name, modality, destination (folder /
zip / active connection, same as phantom export), *Include label maps as SEG*.
Progress and errors in the list tab row. Conversion runs on a worker. The
destination connection is captured when the user starts it (as
`start_phantom_export` does).

### 7.4 Phase 3c — the import manifest — implemented, manual check pending

Datasets keep identity and demographics in their own tables (the first real
one: a per-subject TSV with age in days, sex, race and ethnicity, keyed by a
number that is the file name's). Reading each such table would mean a reader
per dataset. Instead the app defines one format, the **manifest**, and the
dataset's tables are converted into it outside the app, by a script or an AI
working from the user doc.

- **Format** (`doc/metaimage_manifest.md`, `doc/metaimage_manifest.schema.json`):
  `dicom-browser-manifest.json` in the folder, JSON, `format` +
  `version: 1`, patients → studies → series (one file each), attributes by
  DICOM keyword at their level, optional `modality` and `label_maps`.
- **Parser** (`dicomhelper/metaimage_manifest.rs`): serde with
  `deny_unknown_fields`, then a validator that collects every error with its
  JSON path. The allowlist `SPECS` (keyword, tag, VR, level, multi-valued,
  enumerated values, patient characteristic) is the only source of what a
  manifest may set; values are checked by `dicom_edit::value_warnings` plus
  empty / `\` / control-character checks. A keyword at the wrong level, a
  known keyword not in the allowlist, and an unknown keyword each get their
  own message (they are what generated manifests get wrong).
  `PatientBirthDate` is not allowed (`PatientIdentityRemoved` stays `YES`).
  `schema_matches_the_allowlist` keeps the published schema and `SPECS` in
  step.
- **Strict:** a manifest with any error is not used; the list tab shows the
  errors (*Copy errors*) and the conversion is off until it is fixed or
  removed. Files the manifest doesn't list are fine (they use the form's
  patient, with a notice). Listed files that are not in the folder, and
  label maps that don't exist, are **warnings** (`Manifest::missing`,
  `warnings`), shown as a count with details on hover: a cohort's manifest
  is made once for all its subjects, and the files often arrive in parts.
- **Cache:** viewer tabs look the patient up through `load_cached` (per
  folder, re-read when the file's size or modification time changes), so an
  open after the first costs one `stat`. The list tab reads afresh, so
  *Refresh* checks the files again.
- **List tab:** the listing worker reads the manifest with the headers
  (`MetaImageListing`). A *Patient* column (hover: every attribute) when it
  is valid; a modality it sets fixes the row's *Modality*. The form's
  patient fields and *One study per file* are off when every selected file
  is in the manifest.
- **Viewer tabs** take the manifest's patient (`file_patient`), so a
  patient's files group together; read on the UI thread like the header
  (small file).
- **Writer:** `SeriesMeta` (identity, `StudyScope`, series number,
  attributes) replaces the identity/scope arguments. A manifest study is
  `StudyScope::Manifest { folder, study_index }` in the UID key (reordering
  a patient's studies changes their UIDs). Attributes are written last, over
  the defaults; `StudyDescription` / `SeriesDescription` / `SeriesNumber`
  also feed the output folder names. A patient characteristic adds DCM
  113108 to `DeidentificationMethodCodeSequence`; `DeidentificationMethod`
  says the identity came from a manifest.
- **Label maps** are parsed and validated, not used (Phase 3d).
- Tests: `metaimage_manifest` (valid manifest, one test per error kind,
  files and IDs, schema ↔ allowlist; opt-in `METAIMAGE_MANIFEST_DIR`
  validates a real folder's manifest) and
  `manifest_sets_patients_studies_and_attributes` (three files, two in the
  manifest: patients, attributes, 113108, three studies, the notice).

### 7.5 Phase 3d — label maps from the manifest (planned)

- Opening a file pairs its manifest label maps automatically (Phase 2's
  `load_labels_into_tab`), with segment labels as structure names and the
  codes kept.
- Conversion writes a SEG per label map on the converted series (plan-75's
  `write_binary_seg`), segment labels and codes from the manifest.

## 8. Phasing and verification

| Phase | Delivers | Automated | Manual (user) |
|---|---|---|---|
| 0 | `model/metaimage.rs` + tests | §4 tests, `cargo test --workspace`, clippy | — |
| 1 | single file + folder list → MPR | worker unit test: synthetic file → `MprVolumeReady` volume geometry | open CT and MR `.mha`, compressed and `.mhd`/`.raw`, an oblique one; compare a landmark's patient coordinates with 3D Slicer/ITK-SNAP; close the tab while it loads; workspace save skips the tab |
| 2 | label maps as structures | label extraction test (bounding boxes, MPR-local origin) | overlay a segmentation, DVH/volume of a known label, grid mismatch rejected |
| 3a | `volume_export` split | existing phantom export tests unchanged | export one phantom, same output as before |
| 3b | MetaImage → DICOM | loads-back-identically test (MHA → DICOM → `ImageVolume::build` equal geometry, values within the quantisation step); same UIDs on re-conversion | convert a folder to the filesystem backend, open the series, contour on it, send to a DIMSE archive |
| 3c | import manifest | parser/validator tests, schema ↔ allowlist, conversion with a manifest | a generated manifest for a real dataset: errors shown, then valid; convert; patients and attributes in the output |
| 3d | manifest label maps | — | — |

## 9. Open questions

- **O1** One study per folder (§7.2), or per file? A folder can be a cohort,
  one case per file, where one study per file would be correct. Proposed:
  per folder by default, a checkbox for "one study per file".
- **O2** Recurse into subfolders in the list tab? The common layouts
  (`imagesTr/`, `labelsTr/`) argue for one level, or for full recursion with
  a relative-path column.
- **O3** `NDims = 2`: a one-slice volume in MPR, or reject? Depends on whether
  MPR copes with `nz = 1` (dose PMs suggest it does; to verify).
- **O4** Vector images with 3 channels are usually deformation fields
  (`model::deformation_field`). They could later become a DVF overlay or a
  Deformable Registration object. Not in this plan.
- **O5** Workspace restore: skip like the phantom (proposed for Phase 1), or
  restore from the file path, which, unlike a phantom recipe, is cheap?
- **O6** NIfTI (`.nii`, `.nii.gz`) is the other common research format, with
  RAS orientation and qform/sform ambiguity. The list-tab/worker structure
  should admit a second reader without rework. Not in this plan.
- **O7** Resampling label maps on a different grid, and oblique masks.
- **O8** Label name sidecars: there is no standard (nnU-Net `dataset.json`,
  TotalSegmentator's fixed table, Slicer `.ctbl`). Which, if any, to support
  first?
- **O9** MR with float data: Phase 3 could instead write Enhanced MR with
  Float Pixel Data (exact and conformant), but MPR doesn't stack multi-frame
  images, so it couldn't load its own output. Proposed: classic MR with
  quantisation now; Enhanced once the MPR loader reads multi-frame.
