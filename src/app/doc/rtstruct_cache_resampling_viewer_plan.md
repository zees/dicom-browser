## Plan: Unify RTSTRUCT Cache Pipeline

Refactor the remaining RTSTRUCT cache, resampling, and viewer pipeline so it consumes the canonical sampling geometry model uniformly for both BRTO and HDSS. The goal is one cache-building contract: patient-space contours plus effective sampling geometry per contour, with a single resampling path used for boundary display and volume estimation. This removes the current split between geometric-only HDSS cache building and CT-grid fallback rasterization.

### Steps

1. Replace the current dual-path cache strategy in `src/ui/mpr_viewer.rs` with one contour-sampling pipeline that always starts from `RtStructure::effective_sampling_geometry(contour_index)`. Every contour should enter cache building with explicit plane basis, origin, spacing, and optional per-contour plane offset.
2. Introduce a dedicated contour resampling stage in `src/ui/mpr_viewer.rs` that transforms each contour from patient space into its native sampling lattice and, when needed, into the target CT-aligned cache lattice. Make this transformation explicit rather than embedding it inside `rasterize_contour_into_ct_mask`.
3. Redesign `rasterize_contour_into_ct_mask` in `src/ui/mpr_viewer.rs` so it no longer infers BRTO-versus-HDSS behavior from optional metadata. Instead, pass fully resolved contour sampling geometry, including contour-specific origin and plane offset, and let the rasterizer operate on a normalized input contract.
4. Collapse `build_structure_slice_cache_from_sampling_geometry` and the current CT-mask fallback logic in `src/ui/mpr_viewer.rs` into a single cache builder that always produces one internal occupancy representation before boundary extraction. Do not keep one branch that only caches line intersections and another that caches filled occupancy, because that is what caused the current contour-only behavior divergence.
5. Make volume estimation use the same resampled occupancy representation as the displayed cache in `src/ui/mpr_viewer.rs`. Remove the current split where geometric HDSS cache generation can compute a volume number independently of the displayed slice cache while BRTO volume comes from CT-voxel occupancy.
6. Add per-contour validation in cache building: verify each contour lies on its effective sampling plane within tolerance, log contours with large normal-span residuals, and fall back gracefully when contour metadata is incomplete or inconsistent. This validation belongs in the cache/resampling stage because it directly protects the sampling assumptions.
7. Keep the direct intersection rendering in `src/volume/structures.rs` only as a temporary uncached fallback while cache generation is in progress. Do not let it define a separate long-term rendering model; after cache unification, it should be a transient preview path only.
8. After the unified cache path is working, remove the temporary oblique debug logging and any legacy viewer branching that still keys off old HDSS assumptions rather than canonical sampling geometry.

### Relevant Files

- `src/ui/mpr_viewer.rs`: primary implementation site. `draw_structure_overlays`, `ensure_structure_masks`, `build_structure_slice_cache_with_progress`, `build_structure_slice_cache_from_sampling_geometry`, `rasterize_contour_into_ct_mask`, `rasterize_structure_volume_from_sampling_geometry`, and `estimate_structure_voxel_volume` are the main functions to refactor.
- `src/volume/structures.rs`: keep `RtStructure::effective_sampling_geometry` as the viewer-facing contract and preserve direct geometric intersection only as fallback behavior.
- `src/app/rtstruct_worker.rs`: no architectural change expected in this phase beyond any small validation hooks needed if cache-building reveals missing canonical geometry fields.

### Verification

1. Build the workspace after each major cache refactor step and confirm the viewer still compiles cleanly.
2. Verify BRTO-II uses the unified cache path and displays filled slice cross-sections rather than only raw contour lines.
3. Verify HDSS axial uses the same cache path and preserves its native detail without collapsing to CT-grid resolution unnecessarily.
4. Verify HDSS tilted preserves contour placement and also produces filled slice cross-sections, not contour-only overlays, after cache generation completes.
5. Compare uncached fallback display and cached display for all three datasets and confirm there is no visible position jump when the cache becomes available.
6. Confirm the reported ROI volume is derived from the same occupancy representation that drives the displayed cache and remains stable between runs.

### Decisions

- Included scope: cache building, contour resampling, occupancy generation, boundary extraction, volume estimation, and viewer consumption of the canonical geometry model.
- Deliberately excluded: further parser or model redesign unless the cache work exposes a missing canonical field.
- Preferred architecture: one sampling-based cache path for both BRTO and HDSS, with source handled entirely through canonical sampling geometry.
- Rendering principle: cached display and volume must come from the same filled representation, not from separate geometric and raster approximations.

### Further Considerations

1. Decide whether the unified occupancy representation should live in CT-grid coordinates or in a structure-native lattice before projection to CT slices. Recommendation: keep a structure-native sampling stage, then project into cache coordinates explicitly so HDSS detail is preserved and BRTO still maps cleanly to CT.
2. Decide how much temporary fallback behavior to keep during migration. Recommendation: preserve direct contour intersection only while cache generation is pending, then remove special-case cache branches as soon as parity is verified.
3. Decide whether to gate extra geometry diagnostics behind a debug flag. Recommendation: keep plane-residual and contour-offset validation available behind a flag so future geometry regressions can be diagnosed without reintroducing noisy always-on logs.
