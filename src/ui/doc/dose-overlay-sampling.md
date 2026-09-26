# Dose Overlay Sampling

## Rendering

The dose wash is not baked into the slice image. Each MPR viewport renders it as
its own transparent layer at screen resolution (`dose_layer.rs`,
`render_dose_layer` in `slice_extraction/dose.rs`), sampling the dose grid once
per physical pixel inside the grid's footprint. The layer texture is filtered
`NEAREST`, so the GPU adds no blur of its own — what is on screen is exactly
what the sampler produced.

## Sampling mode (File → Settings → Dose)

`DoseInterpolation` (`config/enums.rs`, stored in `settings.toml` and the
workspace) selects how the grid is read between voxel centres:

| Mode | Behaviour | Use |
|---|---|---|
| `Linear` (default) | Trilinear, 8 taps — dose varies smoothly | Clinical viewing convention |
| `Nearest` | Stored value of the voxel whose box `[k − 0.5, k + 0.5)` holds the point | Exact evaluation: voxel blocks and stored values stay visible (e.g. a binary 0/1 Gy grid shows no gradient) |

The mode is carried in `DoseOverlayParams::interpolation` and is part of its
`signature()`, so the viewport layers and the beam-plane wash re-render when it
changes.

It also applies to the point-dose readouts: the cursor tooltip
(`probe_at_screen_pos`), plan markers (isocentres, dose reference points —
re-sampled on change) and newly placed user markers. Existing user markers keep
the value sampled when they were placed.

The DVH (`dvh.rs`) and the conformity metrics (`conformity.rs`) sample their
sub-voxel lattice with it too, and are recomputed when it changes. `Linear`
treats the grid as samples of a smooth dose; `Nearest` treats every voxel as a
box of constant dose, which is what a synthetic or voxelised dose means —
trilinear would erode each isodose of such a grid by half a voxel on every
side (a 3 mm sphere dosed at 1 Gy loses about half its 1 Gy volume).

Not affected: the 3D isodose surfaces, and the image interpolation setting
(which only filters the CT/MR slice texture).

## Key functions

- `dose_sample` — point sample with a `DoseInterpolation` (`slice_extraction/dose.rs`)
- `dose_sample_trilinear` — 8-tap trilinear interpolation (`slice_extraction/dose.rs`)
- `DoseGridMap::sample` — per-texel sampling on the contiguous buffer for the wash
- `render_dose_layer` / `composite_dose_wash_pixel` — wash rendering
