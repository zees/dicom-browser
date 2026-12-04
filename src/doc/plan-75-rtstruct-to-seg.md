# Plan 75 — RTSTRUCT → SEG conversion (in the app, GUI action + CLI mode)

## Goal

Convert an RT Structure Set into a binary Segmentation on the grid of the
image series it references: one segment per converted ROI, one frame per
segment and occupied image slice. The conversion is part of the DICOM Browser
itself and is reachable two ways:

1. a tree action, *Convert to SEG…*, on an RTSTRUCT;
2. a headless command-line mode of the same binary,
   `dicom_browser rt2seg …`. Other tools such as the DICOM Gateway can call it as
   an external program.

No new crate and no code moved out of the app. The conversion is a new app
module that calls the existing RTSTRUCT parser and shares the phantom's SEG
writer.

Out of scope: Label Map SEG output (§2.1), SEG → RTSTRUCT, fractional SEG,
writing onto a grid other than the referenced images (e.g. the dose grid), and
anything on the gateway side.

## 1. What exists, what is new

| Needed | State |
| --- | --- |
| RTSTRUCT parsing (patient mm, ROI name/type/colour, contour types) | `parse_rtstruct` in `app/rtstruct_worker.rs`. It's called as is; only its visibility changes (`pub(super)` → `pub(crate)`). |
| Even-odd inside test, XOR of one plane's polygons (plan-48) | `crossing_parity` in `structure_mesh/sdf_contour.rs:393`. Made `pub(crate)` and reused. |
| **Contours → pixels on the image grid** | **Does not exist.** `build_sdf` builds a distance field on its own grid (bounding box, half-z spacing, budget, blur) to make a mesh. It isn't a CT-grid fill. This is the main new code (§3.2). |
| SEG writer | `app/phantom_export/seg.rs`: bit packing, functional groups, dimension organisation, segment items. Its header is phantom-specific (`Header`, `CtSeries`, `RoiMask`, `StructureInfo`). §3.3 splits it in place so both callers share one writer. |
| Segment codes | `app/phantom_export/codes.rs` (TG-263 by name). Reused. |
| Image geometry from the referenced series | GUI: existing reference resolution and retrieval on every backend. CLI: files on disk, headers only. |
| Showing the result | `seg_worker.rs`: open the written SEG next to the CT. |

Test oracle: `crates/phantom/src/contour.rs` builds contours so that "a pixel
centre is inside the contours (even-odd) exactly when the pixel is set". A
phantom export writes CT + RTSTRUCT + SEG from the same masks, so converting
its RTSTRUCT must reproduce its SEG **bit for bit** (§5).

Things to keep in mind:

- **Don't convert from a loaded MPR tab.** Its structures are in MPR-local mm,
  its Z index isn't a frame index (blank and `Copied` slices), and it may be a
  radial series. Both entry points parse the RTSTRUCT again in patient mm and
  read the grid from the image headers.
- **The viewer's ROI volume won't equal SEG voxel count × voxel volume.** The
  viewer measures the mesh (which interpolates between planes and smooths); the
  SEG follows the per-slice fill. That's expected. Say so in the user doc.

## 2. Decisions

### 2.1 BINARY, not Label Map

RT ROIs overlap all the time (GTV ⊂ CTV ⊂ PTV ⊂ External). A Label Map SEG
(`1.2.840.10008.5.1.4.1.1.66.7`) holds one label per pixel, so it can't
represent them without dropping data. Output is **BINARY Segmentation Storage**
(`…66.4`), 1 bit, one frame per (segment, slice) with any pixel set.

### 2.2 What gets converted

- **Converted:** ROIs with at least one `CLOSED_PLANAR` or `CLOSEDPLANAR_XOR`
  contour. All closed contours of one ROI on one plane are combined
  **even-odd (XOR)**, whatever their declared type.
- **Skipped, with a reason in the report:** `POINT`, `OPEN_PLANAR`,
  `OPEN_NONPLANAR` contours; ROIs left with no closed contour (markers,
  isocenters); ROIs whose contours fill no pixel.
- **Selection:** GUI checklist (all convertible ROIs ticked); CLI
  `--roi <name|number>` (repeatable), and all convertible ROIs if none is given.

### 2.3 Fill rule

A pixel is set when its **centre** is inside the even-odd union of the closed
contours assigned to its slice, after projecting the contour into the slice's
pixel coordinates (IOP/IPP/PixelSpacing). No dilation, erosion or partial-volume
rule. A structure thinner than a pixel can vanish, and the report flags it.

### 2.4 Contour → slice assignment

1. By `ReferencedSOPInstanceUID` when it names an instance of the series **and**
   the contour lies within tolerance of that slice's plane;
2. otherwise the slice nearest to the contour's mean point along the slice
   normal, if within tolerance;
3. otherwise **dropped and reported** (count per ROI, worst distance).

Tolerance: **half the slice spacing** by default (`--tolerance-mm`, GUI field).
The contour must also be parallel to the slices (Newell normal within ~2.6°,
the mesh code's `NEAR_AXIAL_DOT`). Tilted contours (HDSS on another grid) are
reported and skipped.

### 2.5 Image series requirements

Refuse with a clear message when the series has differing
Rows/Columns/PixelSpacing/IOP, is radial (`model::detect_radial`), or has a
Frame of Reference other than the RTSTRUCT's
`ReferencedFrameOfReferenceSequence` (override `--ignore-for`, reported and
noted in Content Description). Missing instances are fine: no frame there, and
contours on them count as dropped. Gantry tilt is fine: frames use the image's
own geometry.

### 2.6 Segment codes

1. User mapping file (TOML, ROI name case-insensitive → category + type
   [+ modifier]), `--codes <file>` / GUI file picker;
2. the phantom's TG-263 table (`phantom_export/codes.rs`), by ROI name;
3. by `RTROIInterpretedType` (`EXTERNAL` → Body; `PTV`/`CTV`/`GTV` → SCT
   target-volume concepts; others → generic);
4. fallback: *Spatial and Relational Concept* / *Region of interest*. The report
   lists every ROI that fell back.

Segment Label = ROI Name, Algorithm Type `MANUAL`, Recommended Display CIELab
from ROI Display Color.

## 3. Implementation (all inside the app)

### 3.1 Module layout

```text
src/app/rtstruct_to_seg/
  mod.rs        — convert(rtstruct, image headers, options) -> (SEG object, Report)
  grid.rs       — ImageGrid from headers: sort, validate, slice planes
  raster.rs     — contour → slice assignment, even-odd fill → per-ROI masks
  codes.rs      — mapping file + interpreted-type rules (TG-263 via phantom_export::codes)
  report.rs     — ConversionReport (per ROI: frames, pixels, dropped, code source)
src/app/rtseg_worker.rs  — GUI worker (§4.2)
src/cli.rs               — headless mode (§4.1)
```

`convert` is pure: no backend, no egui, no config. Both entry points call it,
so the CLI and the GUI can't produce different results.

### 3.2 Raster

Per ROI and per slice: collect the assigned contours, convert to pixel
coordinates `(col, row)` with the slice's IPP and the series' row/column
cosines, and scanline-fill by even-odd parity at pixel centres (one ray per row,
sorted crossings; same parity rule as `crossing_parity`, just faster than a
per-pixel test). ROIs are filled in parallel with `rayon`. Output per ROI:
bounding box + bit mask per occupied slice (the shape the writer consumes).

### 3.3 SEG writer: shared, split in place

Split `phantom_export/seg.rs` into:

- **core** (`write_binary_seg`): takes the masks, an `ImageGrid`-like
  geometry (rows, cols, spacing, IOP, per-slice IPP + SOP UID), segment
  descriptions (label, colour, codes) and a prepared header object. It does
  the frames, bit packing (across frame boundaries, LSB first, as the standard
  requires for BINARY), shared/per-frame functional groups and the segment
  sequence;
- **phantom adapter**: the current `build`, now mapping `RoiMask`,
  `StructureInfo`, `Header` and `CtSeries` onto the core. A golden test
  makes sure the phantom SEG stays byte-identical (fixed seed → fixed UIDs).

This is a refactor inside one file and module, not a move. It's worth doing
rather than copying ~250 lines into a second writer that would drift.

Header for a converted SEG:

- Patient, General Study, Patient Study copied from the image series (fallback
  RTSTRUCT), so the SEG joins the same study.
- New Series and SOP Instance UID; Series Number `--series-number`, default
  `max(series numbers known) + 1` in the GUI, 900 in the CLI; Series Description
  `SEG from <StructureSetLabel>`.
- Frame of Reference of the image series; Referenced Series Sequence → the
  image series; per frame Source Image Sequence → source image SOP; Plane
  Position from its IPP; Dimension Index Values `[segment, slice]`.
- Content Label `RTSTRUCT_SEG`; Content Description names the source RTSTRUCT
  SOP UID and the tolerance; Manufacturer `IHERO` (plan-58 rule), Software
  Versions = app version. Explicit VR Little Endian.

## 4. Entry points

### 4.1 CLI mode `dicom_browser rt2seg`

```text
dicom_browser rt2seg --rtstruct RS.dcm --images <dir|file>… -o SEG.dcm
                     [--roi NAME]… [--tolerance-mm 1.5] [--codes map.toml]
                     [--series-number N] [--ignore-for] [--report report.json]
dicom_browser rt2seg --help
```

Constraints from `main.rs` that the design must respect:

- **Dispatch before anything else.** `main()` must check for `rt2seg` as the
  very first thing, **before `single_instance::initialize`**. Otherwise, on
  Windows, a running GUI instance receives the arguments as paths and the CLI
  call exits silently. It must also come before logging setup that writes to
  `config_dir()/logs` and before any eframe/wgpu setup. The CLI doesn't touch
  `connections.toml` or `filesystem_cache.db`, and it logs to stderr.
- **No collision with the existing forms.** Today one or two existing files
  open a viewer/differ, and anything else is startup input (e.g. `dicom://`).
  The literal first argument `rt2seg` is taken by the CLI. A file named exactly
  `rt2seg` in the working directory can still be opened as `./rt2seg`.
- **Windows console.** Release builds are `windows_subsystem = "windows"`, so
  a CLI run from a terminal has no console: stdout/stderr go nowhere and `cmd`
  doesn't wait. In CLI mode, call `AttachConsole(ATTACH_PARENT_PROCESS)` (via
  `windows-sys`, `#[cfg(windows)]`, the only `unsafe` here). When stdio is
  already redirected by a parent process (how the gateway would call it), the
  inherited handles work without that. Exit code and `--report` work in both
  cases, so callers shouldn't parse stdout.
- **Headless.** The CLI path never creates a window, so it runs without a
  display (Linux server without X/Wayland). Check that the release binary
  starts on such a host: libraries the GUI links dynamically must still load.

Behaviour:

- `--images`: a directory (recursive) or files. Only instances of the series
  the RTSTRUCT references are used (by Series UID, else by referenced SOP
  UIDs); others are counted and ignored. Headers only: read until Pixel Data.
- Exit codes: 0 converted, 1 error (nothing written), 2 converted with warnings
  (dropped contours, skipped ROIs, fallback codes). Output is written atomically
  (`dicomhelper::write::write_atomic`).
- The report goes to stdout in text (errors and the log to stderr) and, with
  `--report`, to a file as JSON (stable keys so a caller can read it). It
  first went to stderr with the log; split up after user feedback.

### 4.2 Tree action *Convert to SEG…*

- On an RTSTRUCT instance in the tree (`tree_actions.rs`), all backends.
- Dialog: ROI checklist (name, type, contour count; unconvertible ROIs greyed
  out with the reason), tolerance, optional mapping file, destination **Save as
  file…** or **Store to this connection** (the store path the phantom export
  uses), and *Open after conversion*.
- `rtseg_worker.rs`: retrieve the RTSTRUCT, resolve its referenced images
  through the existing reference path, build `ImageGrid`, `convert`, then write
  or store. The worker sends `TaskResult::RtSegDone { report, … }`. Opening the
  result goes through `push_tab` and the normal SEG path.
- Result: a toast with a summary and a *Details* window with the report.

## 5. Tests (machine-independent)

1. **Phantom bit-exact round trip:** export a small phantom (CT + RTSTRUCT +
   SEG) to a temp dir, convert its RTSTRUCT against its CT headers, compare
   frames and pixel data with its SEG. Axial and tilted grid.
2. Phantom SEG golden test across the writer split (§3.3).
3. Raster: square, donut (XOR hole), two islands, island in a hole, edge-exact
   point, sub-pixel sliver (vanishes, reported).
4. Slice assignment: by reference, by distance, out of tolerance, missing
   instance, tilted contour.
5. Grid validation: mixed IOP/spacing, radial series, FoR mismatch.
6. Codes precedence and fallback reporting.
7. Read-back: the written SEG through `seg_worker`'s parser gives the expected
   voxel counts per segment.
8. CLI: argument parsing unit tests, plus a test that runs the CLI entry
   function (not the binary) on the temp dir of test 1 and checks the exit code
   and the report JSON.

Opt-in, no-op when unset: `RTSTRUCT_TEST_FILE` + `RTSTRUCT_TEST_IMAGES` for a
clinical file (checks only success and a sane report).

## 6. Phases

1. **Writer split** (§3.3) with the golden test. Pure refactor, mergeable alone.
2. **`rtstruct_to_seg` module**: grid, raster, codes, report, `convert`; tests
   1, 3–7.
3. **CLI mode**: `cli.rs`, early dispatch in `main.rs`, Windows console attach,
   test 8; a section in `doc/` and an update of the `run` skill's argument list.
4. **GUI action**: dialog, worker, report window; manual checklist below.

### Manual test checklist

- CLI from PowerShell on a release build: help text and report appear in the
  terminal, `$LASTEXITCODE` is 0/1/2 as expected, and a running GUI instance is
  **not** affected.
- CLI on a phantom export: the SEG opens in the browser and matches the ROIs in
  all three planes.
- Tree action on a phantom RTSTRUCT (axial and tilted): same result as the CLI.
- Clinical RTSTRUCT with a ring-shaped ROI: the hole is empty.
- RTSTRUCT with marker/POI ROIs: listed as skipped, the rest converts.
- CT with a missing slice: dropped contours reported, no frame there.
- Store to DIMSE / DICOMweb / filesystem: the SEG appears as a new series in
  the same study.

## 6a. Implementation notes (phases 1–3)

Done: writer split (`phantom_export/seg.rs`: `write_binary_seg` + phantom
adapter, golden SHA-256 test), `app/rtstruct_to_seg/` and `src/cli.rs`. Phase 4
(GUI action) is not started. Where the code departs from the text above:

- **Fallback codes (§2.6 step 4):** CID 7165 has no "Region of interest"
  concept, so the fallback is *Tissue* / *Tissue* (SCT 85756007), the generic
  pair the phantom and common SEG tools use. Targets (§2.6 step 3, open point
  resolved): category DCM 130041 *RT Target*, type SCT 228791009 / 228792002 /
  228793007 (GTV / CTV / PTV, CID 9534).
- **TG-263 lookup:** by name against the anatomy ROIs of a built head phantom
  (`OnceLock`), not by key; targets are left to the interpreted type.
- **Unreferenced contours:** `parse_rtstruct` drops contours without a Contour
  Image Sequence. The conversion uses `parse_rtstruct_keeping_unreferenced` so
  §2.4 rule 2 can place them. The parser also drops one-point contours; the
  conversion counts them from the raw ROI Contour Sequence as `point`.
- **Series selection:** the RT Referenced Series Sequence counts even when it
  lists no images. An RTSTRUCT that references nothing works when exactly one
  series is given.
- **`crossing_parity`** is not reused. The scanline in `raster.rs` uses the
  same half-open parity rule and is tested pixel for pixel against
  `phantom::contour::inside`.
- **Windows console:** `AttachConsole` is declared via `extern "system"` like
  `single_instance.rs` (no `windows-sys` dependency), and it is called only when
  stdout or stderr has no handle; a stream that was redirected gets its handle
  back with `SetStdHandle` after attaching.
- **Content Description** (LO, 64 chars) names the RTSTRUCT UID and tolerance
  when they fit. The full note (UID, label, tolerance, any FoR override) is in
  Image Comments.
- **Missing instances:** the SEG grid lists only the instances that are present,
  so Dimension Index Values count present slices.
  `SpacingBetweenSlices` is written only for a uniform stack.
- **Beyond §4.1 (PoC additions):** `--split` (one instance per ROI, one
  series) and network destinations `--c-store AET@host:port` /
  `--stow-rs URL` / `--calling-aet`, combinable with `-o`. They are separate flags,
  not a URL in `-o`, so a path is never mistaken for an address. Sending goes
  through `build_backend` + `store_instance_object` with ad-hoc configs (no
  saved connection, no TLS client certificate, no JWT). Files are written first;
  a destination stops at its first failed instance, and exit 3 means not every
  instance was sent.
- **Definition Source Sequence (0008,1156)** in every segment item (Segment
  Description Macro, Table C.8.20-4): one item with the RTSTRUCT's Referenced
  SOP Class/Instance UID and Referenced ROI Number (3006,0084), which is required
  for an RTSTRUCT source. That is why an ROI without an ROI Number gets no item.
  `SegmentDescription::definition_source` is `None` for the phantom, so its
  golden SEG is unchanged.
- **`--rle` (opt-in):** `rtstruct_to_seg/rle.rs` re-encodes the native SEG.
  It writes one single-segment RLE fragment per frame, PackBits per row
  (Annex G), and a Basic Offset Table. dicom-rs has no RLE encoder and decodes
  only 8/16-bit. Columns must be a multiple of 8, because a bit-packed row is
  whole bytes only then and the standard doesn't say how to split rows
  otherwise. The conversion itself stays native. A C-STORE that fails an RLE
  instance resends it uncompressed, since the association offers only the
  object's own transfer syntax. Measured on a 894-frame CT set: Pixel Data at
  5.1 %, files 30.7 MB → 2.9 MB. The result is checked through the app's own
  SEG decoder only; no independent reader has checked it yet.

## 7. Open points

- Gateway side: its pipelines deliberately can't start programs, so calling
  `rt2seg` needs a gateway-side step outside Rhai (or a deliberate exception).
  The gateway host also needs the browser binary installed. Neither is part of
  this plan.
- Exact SCT codes for §2.6 step 3: pick them from CID 7151/7157 while implementing.
- Later: let `--images` be optional and find the series through the local
  filesystem index. That would make the CLI depend on `config_dir()`, so it
  isn't in the first cut.
