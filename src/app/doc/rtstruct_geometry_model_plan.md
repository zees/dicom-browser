## Plan: Unify RTSTRUCT Geometry Model

Refactor the RTSTRUCT domain model so BRTO and HDSS both materialize into one canonical geometric representation: patient-space contours plus canonical sampling geometry derived either from referenced CT images or from SPPC. This phase stops at the data/model boundary. It does not change rasterization, cache building, or viewer behavior yet.

### Steps

1. Define the new canonical geometry metadata types in `src/volume/structures.rs`. Replace the HDSS-specific `SourcePixelPlanesCharacteristics` sidecar on `RtStructure` with source-neutral sampling metadata that can represent both CT-derived and SPPC-derived plane geometry.
2. Introduce an explicit sampling-geometry model with enough information to cover both sources: plane orientation, origin, in-plane spacing, through-plane spacing, and contour-to-plane relationship. Include a source-neutral profile or tag only if it helps validation and debugging; the geometry fields themselves must not require viewer-specific branching.
3. Update the parser-side intermediate types in `src/app/rtstruct_worker.rs` so parsed contours can carry the sampling metadata they need before materialization. This includes preserving the per-contour referenced SOP UID for BRTO and collecting ROI-level or contour-level SPPC information for HDSS instead of collapsing everything into one optional ROI field.
4. Expand data collection during referenced-image retrieval in `src/app/rtstruct_worker.rs` so the BRTO path gathers the same class of geometric metadata that HDSS provides explicitly: image orientation, image position, in-plane spacing, slice spacing, and any per-image information needed to derive a canonical contour sampling grid.
5. Add a normalization and materialization step in `src/app/rtstruct_worker.rs` that converts both BRTO-derived and SPPC-derived metadata into the same post-origin-shift sampling geometry attached to each `RtStructure`. This step should also compute per-contour plane offsets or per-contour plane overrides where required, so downstream code only consumes canonical contour geometry.
6. Keep contour points as the primary geometric truth in patient-space millimetres and treat the canonical sampling geometry as metadata about how those contours were sampled, not as a second rendering format. This preserves the existing direct geometric intersection model while giving later resampling work a single data contract.
7. Add validation and logging at the parser and materialization boundary to catch inconsistent inputs early: missing BRTO referenced image geometry, incomplete SPPC metadata, mixed contour plane definitions within one ROI, or contour points that do not lie on the derived plane within tolerance. These checks should support the refactor without changing viewer behavior yet.
8. Maintain backward compatibility only as long as needed to migrate callers. Once the new canonical metadata is in place, remove or deprecate the old `source_planes`-style HDSS-specific field so the model no longer encodes source format in its public shape.

### Relevant Files

- `src/volume/structures.rs`: define the new canonical RTSTRUCT geometry and sampling metadata types; update `RtStructure` to use them.
- `src/app/rtstruct_worker.rs`: collect BRTO referenced-image geometry, parse SPPC at the right scope, and materialize both into one canonical representation.
- `src/app/series_worker.rs`: reuse existing decoded image geometry fields as the BRTO source for canonical sampling metadata; avoid adding viewer concerns here.

### Verification

1. Build after the type refactor and confirm all parser and model code compiles before touching viewer code.
2. Verify that both BRTO and HDSS structures still materialize into patient-space contour points with the same coordinates as before.
3. Add targeted debug output or tests at the materialization boundary to show that BRTO and HDSS now both produce the same class of canonical sampling metadata for comparable datasets.
4. Confirm that oblique HDSS contours retain distinct per-contour plane offsets in the new model rather than collapsing to a single ROI-level plane description.
5. Confirm that BRTO structures with valid referenced CT geometry produce canonical sampling metadata without relying on HDSS or SPPC fields.

### Decisions

- Included scope: domain-model refactor for RTSTRUCT geometry plus parser and data-collection changes required to populate it.
- Deliberately excluded: cache generation, resampling, mask building, volume estimation, and viewer drawing logic.
- Preferred architecture: source differences are resolved during parsing and materialization; downstream code consumes one canonical geometric contract.
- Model principle: contour points remain the ground truth; derived sampling geometry describes contour provenance and native lattice, not a separate display path.

### Further Considerations

1. Decide whether canonical sampling metadata should live per ROI with per-contour overrides, or be attached per contour from the start. Recommendation: use ROI-level base geometry with explicit per-contour overrides or offsets, because that matches both HDSS and image-referenced CT series without duplicating identical metadata.
2. Decide whether to preserve source provenance in the public model. Recommendation: keep minimal provenance for diagnostics and validation, but do not let downstream rendering depend on BRTO-versus-HDSS branching.
3. Decide how strict to be about irregular BRTO reference sets. Recommendation: collect enough metadata now to detect irregular spacing or mixed orientations, but defer hard failure policy until the resampling pipeline is redesigned.
