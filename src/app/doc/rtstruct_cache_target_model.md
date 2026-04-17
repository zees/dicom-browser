## RTSTRUCT Cache Target Model

This document defines the target internal cache and resampling data model for the remaining RTSTRUCT viewer work. It is the concrete follow-up to `rtstruct_cache_resampling_viewer_plan.md`.

The purpose of this model is to make BRTO and HDSS go through the same cache-building contract after parsing and materialization. The input to the cache layer is always:

- patient-space contour points
- effective sampling geometry per contour
- contour-level plane offset or geometry override when needed
- target viewer cache lattice derived from the loaded CT volume

The cache layer must not branch on BRTO versus HDSS as a format decision.

### Design Goals

1. One cache-building pipeline for both BRTO and HDSS.
2. One filled occupancy representation that drives both displayed boundaries and volume.
3. Explicit separation between:
   - contour sampling geometry
   - structure-native occupancy
   - viewer-target cache projection
4. Preserve per-contour geometry differences within one ROI.
5. Keep direct geometric intersection only as a temporary uncached fallback.

### Target Data Flow

```text
RtStructure
  -> ResolvedContourSampling
  -> StructureNativeLattice
  -> StructureOccupancy
  -> StructureSliceCache
  -> draw_cached_boundary()
```

### Proposed Types

These types are intended as internal viewer/cache types in `src/ui/mpr_viewer.rs` unless later promoted elsewhere.

```rust
struct ResolvedContourSampling {
    contour_index: usize,
    points_mm: Vec<[f32; 3]>,
    geometry: SamplingGeometry,
    plane_offset_mm: f32,
}

struct StructureNativeLattice {
    image_orientation: [f32; 6],
    image_position: [f32; 3],
    pixel_spacing: (f32, f32),
    slice_spacing: f32,
}

struct TargetCacheLattice {
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
}

struct StructureOccupancy {
    lattice: OccupancyLattice,
    filled_cells: Vec<u8>,
    voxel_mm3: f32,
}

enum OccupancyLattice {
    Native(StructureNativeLattice, NativeOccupancyShape),
    Target(TargetCacheLattice),
}

struct NativeOccupancyShape {
    slices: usize,
    rows: usize,
    cols: usize,
}

#[derive(Clone)]
struct StructureSliceCache {
    axial_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    coronal_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    sagittal_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    voxel_mm3: Option<f32>,
}
```

### Type Semantics

#### `ResolvedContourSampling`

This is the normalized per-contour input to the cache pipeline.

It must contain:
- the contour index
- contour points in patient-space millimetres
- fully resolved sampling geometry from `RtStructure::effective_sampling_geometry(contour_index)`
- a resolved `plane_offset_mm`

Rules:
- no optional geometry fields here unless the contour is rejected before cache build
- no BRTO-versus-HDSS branching logic after this stage
- if a contour cannot produce a resolved sampling description, cache build should log and skip it

#### `StructureNativeLattice`

This describes the contour-native sampling lattice.

For HDSS:
- directly derived from canonical `SamplingGeometry`

For BRTO:
- derived from referenced-image geometry, but once built it must look identical in shape to the HDSS case

Rules:
- orientation, origin, pixel spacing, and slice spacing must be concrete values
- this is the lattice in which contour rasterization is conceptually defined

#### `TargetCacheLattice`

This is the viewer cache lattice tied to the loaded CT volume.

It corresponds to the current `StructureMaskCache` dimensions and spacing.

Rules:
- this is not the source of contour truth
- it is the projection target for the viewer cache used by slice display

#### `StructureOccupancy`

This is the key unifying representation.

It is the filled structure representation produced by rasterization and used for:
- boundary extraction
- volume calculation
- later cache reuse

Rules:
- displayed boundary and reported volume must be derived from the same `filled_cells`
- there must not be a separate geometric-only display cache with an unrelated volume estimate

### Required Pipeline Stages

### 1. Resolve Contour Sampling

Add a stage that converts one `RtStructure` into:

```rust
Vec<ResolvedContourSampling>
```

Responsibilities:
- resolve `effective_sampling_geometry(contour_index)`
- resolve `plane_offset_mm`
- validate the contour lies on its plane within tolerance
- reject or warn on malformed geometry before rasterization

Suggested helper:

```rust
fn resolve_contour_sampling(structure: &RtStructure) -> Vec<ResolvedContourSampling>
```

### 2. Derive Structure Native Lattice

Add a stage that derives the structure-native lattice from the resolved contour sampling set.

Suggested helper:

```rust
fn derive_structure_native_lattice(
    contours: &[ResolvedContourSampling],
) -> Option<StructureNativeLattice>
```

Responsibilities:
- verify the ROI can be represented on one native lattice family
- allow per-contour plane offsets on a shared base lattice
- detect incompatible mixed geometries early

### 3. Rasterize into Occupancy

Add a stage that produces filled occupancy from resolved contours.

Suggested helpers:

```rust
fn rasterize_structure_to_native_occupancy(
    contours: &[ResolvedContourSampling],
    native_lattice: &StructureNativeLattice,
) -> Option<StructureOccupancy>

fn project_native_occupancy_to_target_lattice(
    occupancy: &StructureOccupancy,
    target: &TargetCacheLattice,
) -> Option<StructureOccupancy>
```

Responsibilities:
- rasterize in native sampling space first
- project to target lattice only as a separate explicit step
- preserve HDSS detail before projection
- treat BRTO and HDSS identically after contour resolution

### 4. Extract Boundary Segments

Boundary extraction must consume the final occupancy representation only.

Suggested helper:

```rust
fn extract_structure_slice_cache(
    occupancy: &StructureOccupancy,
    target: &TargetCacheLattice,
) -> StructureSliceCache
```

Responsibilities:
- build axial/coronal/sagittal boundary segments from filled occupancy
- set `voxel_mm3` from the occupancy used for extraction

### Recommended Refactor of Current Structures

### Current

```rust
struct StructureMaskCache {
    dims: (usize, usize, usize),
    spacing: (f32, f32, f32),
    per_structure: Vec<Option<StructureSliceCache>>,
}

struct StructureSliceCache {
    axial_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    coronal_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    sagittal_segments: Vec<Vec<([f32; 2], [f32; 2])>>,
    voxel_mm3: Option<f32>,
}
```

### Target Direction

Keep `StructureMaskCache` and `StructureSliceCache` as the externally consumed viewer cache, but make them the final product of an internal occupancy pipeline rather than the primary build artifact.

Suggested evolution:

```rust
struct StructureMaskCache {
    target_lattice: TargetCacheLattice,
    per_structure: Vec<Option<StructureSliceCache>>,
}
```

This clarifies that the viewer cache is target-lattice specific.

### Concrete Function Refactor Targets

#### Replace

```rust
fn build_structure_slice_cache_from_sampling_geometry(...)
```

with something conceptually like:

```rust
fn build_structure_slice_cache_from_structure(
    structure: &RtStructure,
    target_lattice: &TargetCacheLattice,
) -> Option<StructureSliceCache>
```

#### Split current rasterizer responsibilities

Current `rasterize_contour_into_ct_mask` mixes:
- geometry resolution
- contour projection into plane coordinates
- occupancy fill
- back-projection to CT

Target split:

```rust
fn project_contour_to_native_uv(
    contour: &ResolvedContourSampling,
    lattice: &StructureNativeLattice,
) -> Vec<(f32, f32)>

fn fill_native_polygon(
    poly_uv: &[(f32, f32)],
    slice_index: i32,
    shape: &NativeOccupancyShape,
    filled: &mut [u8],
)

fn project_native_cell_to_patient_mm(...)
fn project_patient_mm_to_target_cell(...)
```

### Validation Rules

The cache pipeline should enforce these rules before occupancy is built.

1. Every contour used for cache building must have resolved geometry.
2. Every contour must produce a finite plane offset.
3. A contour's span along the plane normal must be below tolerance.
4. A structure-native lattice must be derivable for all accepted contours in one ROI.
5. If projection to target lattice clips significant occupancy, log it explicitly.

### Migration Strategy

1. Add the internal target types first without changing public viewer behavior.
2. Implement `ResolvedContourSampling` generation and validation.
3. Replace the geometric-only HDSS cache path with native occupancy generation.
4. Route BRTO through the same occupancy path.
5. Make `StructureSliceCache` extraction consume occupancy only.
6. Remove the old split once BRTO-II, HDSS axial, and HDSS tilted all match expected behavior.

### Non-Goals for This Stage

- No parser/model redesign beyond what is already done.
- No new public domain types unless the viewer layer proves they belong outside `mpr_viewer.rs`.
- No permanent dual rendering model.

### Acceptance Criteria

The target cache model is correctly implemented when:

1. BRTO and HDSS both reach cache building through `ResolvedContourSampling`.
2. Cached display always comes from a filled occupancy representation.
3. Reported volume always comes from the same occupancy representation used for cached display.
4. HDSS tilted contours retain correct placement and show filled slice cross-sections after cache completion.
5. There is no separate contour-only cache path left for complete sampling-geometry inputs.
