# Plan 59 — Cortical folding for the procedural phantom

Status: **steps 1–5 and 7 implemented** (plan 58 P5/P6; §8 lists the departures). Steps 6 and 8 open. Extends `plan-58-procedural-phantom.md` (P5 Cerebrum,
P6 posterior fossa). It replaces the "cortex folding (last, timeboxed)" step of
P5 and the ridged-noise approach that risk R1 describes. Plan 58's P5/P6 rows,
R1 and "See also" refer here.

See also: `plan-58-procedural-phantom.md` §4.1 (SDF representation, Lipschitz
bookkeeping), §4.2 (subtree-closure ROIs), §5.2 (voxeliser and brick culling),
§11 R1 (cortex realism).

---

## 1. Goal and non-goals

### 1.1 Goal

Replace the uniform grey brain with a brain that reads as a brain on a normal
head window (40/80). Concretely:

1. **Sulcal CSF.** Thin dark lines (≈ 0–8 HU) that run from the surface to a
   fairly constant depth (≈ 10–20 mm, deeper at the major fissures).
2. **A GM/WM split.** A ≈ 2.5–3 mm grey-matter ribbon (≈ 35–40 HU) that follows
   the folds, with white-matter "fingers" (≈ 25–30 HU) into every gyrus.
3. **Landmark fissures.** Interhemispheric, Sylvian (with the insula), central,
   parieto-occipital and calcarine. The Sylvian fissure is what makes an axial
   slice recognisable.
4. **Cerebellar folia** (P6): fine, near-parallel lamellae, giving the
   arbor-vitae pattern in sagittal slices.

The purpose from plan 58 §1.1 still sets the ceiling: plausible test data for
software, not ML training data. It should look like a walnut at first glance,
and it does not need to fool a neuroradiologist.

### 1.2 Non-goals

- No anatomically correct gyral naming or atlas-faithful sulcal topology
  beyond the landmark sulci (§3.4).
- No cortical-thickness maps, no myelination gradients, no perivascular spaces.
- No MR-specific contrast. The geometry is reused unchanged by the later MR
  plan, because it only produces labels.

---

## 2. Why not ridged-noise displacement

Displacing the brain surface by ridged noise (the plan 58 default) produces
creases whose depth follows the noise amplitude. Sulcal depth is therefore
inconsistent, the walls slant, and no sulcus is recognisable. It also folds the
outer hull, so the RT "Brain" ROI becomes wrinkled, which real contours are not.

This plan **carves** sulci as thin sheets *into* a smooth hull instead. The
hull is unchanged, and the folds are a subtracted child structure.

---

## 3. Design

### 3.1 The sulcus sheet

The brain hull `d_hull` is the intracranial cavity offset inward by the CSF
layer, as in plan 58 §10 rule 2. A sulcus is the intersection of a thickened
pattern zero-set with a depth band:

```
q          = p − d_hull(p) · ∇d_hull(p)              // project onto the hull
sheet(p)   = |P(q)| / G  −  halfwidth(depth(p))      // thickened zero-set of P
sulcus(p)  = max( sheet(p),  −d_hull(p) − D(q) )     // only within depth D of the surface
```

(`d_hull < 0` inside, so `depth(p) = −d_hull(p)`.)

- **The pattern is evaluated at the projected point `q`.** It is then constant
  along the surface normal, so every sulcus is a wall that runs straight inward
  instead of a slanted crease. This is what makes the folds look like gyri.
- **Depth comes from the hull SDF.** `D(q)` is a parameter field: base depth
  plus low-frequency noise, and larger near the landmark sulci (§3.4). Every
  fold therefore has a controlled, consistent depth.
- **`halfwidth(depth)` tapers** from the surface to the fundus (a U/V profile),
  which rounds the gyral crowns. Widening it is the whole of the
  `elderly_atrophy` preset's "wide sulci".
- **Lipschitz.** `G` is an upper bound on `|∇P|`, so `|P|/G` has a Lipschitz
  constant ≤ 1. It underestimates the distance to the zero-set, which is
  conservative and therefore safe for brick culling (plan 58 §5.2). The
  projection's Jacobian is bounded by `1 / (1 − D·κ)`, with `κ` the hull's
  maximum curvature. Clamp `D` where `D·κ` would exceed ≈ 0.5 (temporal and
  occipital poles) and record the bound in the node's `lipschitz`.
- **Gradient of the hull.** Use the analytic gradient where the hull is
  analytic. Otherwise use central differences with a fixed step (deterministic,
  no transcendentals).

### 3.2 The pattern `P(q)`

`P` is a trait, so the generators can be swapped without touching the sheet:

```rust
trait FoldPattern {
    fn value(&self, q: Vec3) -> f32;   // signed; sulci are the zero-set
    fn grad_bound(&self) -> f32;       // G
}
```

| Generator | Look | Cost | Use |
|---|---|---|---|
| **Domain-warped gradient noise** (fundamental ≈ 1/25 mm, one or two warp octaves) | Meandering labyrinth with closed loops; walnut-like at first glance. Gyral width varies more than in reality | Free: plan 58 step 0.4 noise | **Default (v1)** |
| Worley F2−F1 on Poisson-disk seeds, domain-warped | Blob-like gyri of fairly even width; looks like cracked mud without the warp | Cheap | Alternative if the noise looks too irregular |
| Reaction–diffusion (Gray-Scott, labyrinth regime) on a cube-sphere map per hemisphere, sampled bilinearly | Near-constant gyral width; the most convincing "walnut" | ≈ 1 s precompute per seed (6 × 128² × ~10k iterations) | Upgrade path (§5, step 6) |

Determinism (plan 58 §8): noise and Worley use integer hashing and polynomials
only. Reaction–diffusion uses only `+`/`×` on `f32` with a fixed iteration
count, so it is bit-identical per platform and toolchain. It is never fused
(Rust does not contract to FMA implicitly). The temporal-lobe overhang breaks a
plain radial projection onto the cube-sphere, so reaction–diffusion needs
per-lobe projection centres or a narrow-band 3D grid. This is the main extra
complexity of the upgrade.

### 3.3 Anisotropy (direction field)

Real gyri have preferred directions. A per-lobe direction field stretches the
pattern's domain before evaluation (a scale along the preferred axis, smoothly
blended between lobes):

| Region | Preferred gyral direction |
|---|---|
| Frontal (superior/middle/inferior) | anterior–posterior |
| Pre- and postcentral | roughly coronal, tilted forward toward the vertex |
| Temporal | along the long axis of the temporal lobe |
| Parietal, occipital | weak / isotropic |

The lobe regions are smooth weight fields (sums of ellipsoid falloffs), not hard
labels, so the stretch has a bounded Jacobian and enters `G`.

### 3.4 Landmark sulci (hybrid)

The major sulci are placed explicitly as swept sheets (plan 58's swept tube,
flattened), with their position, depth and tilt in `PhantomParams` so they vary
per seed:

| Sulcus | Depth | Notes |
|---|---|---|
| Interhemispheric fissure | full, down to the corpus callosum | already in P5; holds the falx |
| Sylvian (lateral) fissure | ≈ 25–30 mm | its floor is the insula; the branch is the most recognisable feature on axial CT |
| Central sulcus | ≈ 20 mm | continuous, no interruptions, reaches the midline |
| Parieto-occipital | ≈ 20 mm | mostly medial surface |
| Calcarine | ≈ 15–20 mm | medial occipital |

The procedural filler is suppressed in a band around each landmark sheet
(`P` is multiplied by a falloff that pushes it away from zero), so the
landmarks stay legible and do not get chopped by random folds.

### 3.5 GM/WM from the same geometry

```
WM = (hull offset inward by t_cortex)  −  (sulci dilated by t_cortex)
GM = hull − sulci − WM                     // the cortical ribbon (incl. insula)
```

`t_cortex` ≈ 2.5–3 mm, with small low-frequency variation and thinner in the
occipital lobe. This yields WM fingers into every gyrus and a ribbon that
follows every fold, with no new primitive. Deep grey matter (basal ganglia,
thalamus), ventricles, corpus callosum and hippocampi stay separate nodes as in
plan 58 P5, inserted under WM.

This is why folding and the WM/GM split are designed together: without the
carve, the WM/GM boundary is a smooth onion shell and would have to be redone
once folds exist.

### 3.6 Containment tree, labels, ROIs

```
Brain (roi, TG-263 "Brain")             smooth hull
├── Cortex_GM          (roi: false)
├── WhiteMatter        (roi: false)
│   └── deep GM, ventricles, CC, hippocampi …   (as in plan 58)
└── CSF_Sulcal         (roi: false)     the carved sulci + landmark fissures
```

- Brain's subtree closure stays the smooth hull, which is what an RT "Brain"
  contour looks like. The label volume still shows CSF in the sulci.
- The ventricles are already children of Brain, so this is the same pattern.
- Sibling order (plan 58 §4.1): `CSF_Sulcal` before `Cortex_GM`, so the sulcus
  wins where they overlap.

### 3.7 Cerebellar folia (P6)

Folia are a different shape: fine (≈ 2–3 mm period), concentric lamellae.

```
r(p)     = | warp(p) − c_folia |        // c_folia near the 4th ventricle
P_cb(p)  = fract(r / period) − 0.5      // zero-set every `period` mm
```

The same sheet + depth-band machinery (§3.1) applies with a shallow depth
(≈ 5–8 mm) plus a few deeper primary fissures (primary, horizontal) as
landmarks. A WM core with branches follows from §3.5, which gives the arbor
vitae in the midline sagittal plane.

### 3.8 Expected CT appearance

Tissue values come from the plan 58 tissue table: GM ≈ 38 HU, WM ≈ 28 HU,
CSF ≈ 5 HU. At 1 mm and 4 HU correlated noise, sulci of 1–2 mm width appear as
partial-volume-darkened lines. That is realistic: a young adult's sulci are
barely visible on CT, the elderly preset's are clearly open. The thick-slice
preset (5 mm) will mostly blur the folds, which is also realistic.

---

## 4. Parameters (`PhantomParams::cortex`)

```rust
struct CortexParams {
    pattern: FoldPatternKind,      // Noise (default) | Worley | ReactionDiffusion
    gyral_period_mm: f32,          // ≈ 20–30
    warp_strength: f32,
    anisotropy: f32,               // 0 = isotropic, 1 = full per-lobe stretch
    sulcal_depth_mm: f32,          // ≈ 10–15 (secondary)
    sulcal_halfwidth_mm: (f32, f32), // at surface, at fundus; widened by atrophy
    cortex_thickness_mm: f32,      // ≈ 2.5–3
    landmarks: LandmarkParams,     // per-sulcus position/tilt/depth jitter
    folia_period_mm: f32,          // ≈ 2.5
}
```

All fields follow plan 58 §4.4 (from seed, overridable, serde). Introducing
this struct bumps `PhantomParams::version`.

---

## 5. Implementation order

These steps live inside plan 58's P5/P6 and follow its rules (each step green,
its own commit, 👁 steps checked by the user).

| Step | Content | Done when |
|---|---|---|
| 1 | Hull projection `q`, depth band, `FoldPattern` trait, sheet SDF with Lipschitz bound; noise generator | Unit tests: sampled `|∇f| ≤ L`, sheet depth equals `D` within a voxel on a sphere hull |
| 2 | `CSF_Sulcal` node under Brain, voxelised; culling == brute force on 4 mm | 👁 Folds visible in all three planes; Brain ROI stays smooth |
| 3 | GM/WM split (§3.5), tissue values | 👁 WM fingers visible on 40/80 window |
| 4 | Landmark sulci + filler suppression; insula | 👁 Sylvian and central sulcus recognisable |
| 5 | Direction field (anisotropy) | 👁 Oriented frontal/temporal gyri |
| 6 | *(optional)* Reaction–diffusion generator behind the trait | 👁 Side-by-side with noise on the same seed; keep the better default |
| 7 | (P6) Cerebellar folia | 👁 Arbor vitae on midline sagittal |
| 8 | Presets: `young_adult` (tight sulci), `elderly_atrophy` (wide sulci, thinner cortex); 4 mm sanity checks (brain volume, GM/WM ratio ≈ 1.1–1.5) | Tests green |

Steps 1–5 are the target. Step 6 is only done if step 5 still looks too
irregular. The plan 58 timebox for P5 applies to the whole set.

---

## 6. Risks

- **F1: projection near high curvature.** Where the hull's curvature radius is
  below the sulcal depth (poles, inferior temporal surface), `q` folds over and
  sulci smear. Mitigation: depth clamping by `D·κ` (§3.1), and the poles are
  small.
- **F2: Lipschitz too pessimistic.** A large `G` (strong warp, strong
  anisotropy) shrinks the safe distance, and fewer bricks are culled near the
  cortex. Measure against plan 58 §5.2's timing targets after step 2; reduce
  the warp before touching the culling.
- **F3: thin sheets vs. sampling.** Sulci narrower than a voxel are found only
  through supersampling. The safe-distance test (plan 58 §5.2) must use the
  sheet's bound, not the hull's, or sulci get skipped. This is covered by the
  culled == brute-force test in step 2.
- **F4: reaction–diffusion projection** (step 6 only): per-lobe projection
  centres can produce seams. Blend lobes in the overlap, or drop the step.

---

## 7. Alternative considered: embedded atlas

Ship a quantised SDF of a real cortex (e.g. ICBM152 at 2 mm, i8, ≈ 100–300 kB
compressed) and vary it per seed with smooth warps. It gives the most realism
for the least effort, but costs a binary asset and a licence notice (MNI allows
use with attribution), gives little topological variation between seeds, and
breaks plan 58's "everything procedural" principle. **Not chosen.** Revisit only
if the procedural route stalls in step 5.

---

## 8. Implementation notes (steps 1–5)

Code: `crates/phantom/src/anatomy/brain.rs`, `tree.rs` (`Field`). Where it
departs from the text above:

- **Projection** along the ray from a fixed centre (`FOLD_CENTER`), not
  along the hull gradient (§3.1). The hull's gradient would cost six more
  evaluations of the cavity per point, and the radial direction is close to
  the normal on the convexity. Walls slant where it is not (basal and
  medial surfaces).
- **Anisotropy** (step 5) is one global stretch along anterior–posterior,
  not per-lobe direction fields (§3.3). It orients frontal and temporal
  gyri; the central region's orientation comes from the central-sulcus
  landmark.
- **Width normalisation.** The sheet is `|P| · scale − halfwidth` with
  `scale` from the *typical* gradient, so sulci have about the intended
  width. The Lipschitz constant carries the ratio to the bound.
- **Lipschitz** (§3.1, F2): the analytic bound is 3–4× too loose. The
  culling uses 0.45 of it (`FILLER_TIGHTNESS`), backed by sampling tests.
- **Tree** (§3.6): no separate `Cortex_GM` node. Grey matter is the brain's
  own label (hull minus sulci minus white matter). White matter is a field:
  `max(hull + t, t − sulci)`.
- **Landmarks** (§3.4): the interhemispheric fissure is a slab outside a
  corpus-callosum ellipsoid; the falx is a separate node under the
  intracranial cavity. The insula is the grey matter at the Sylvian
  fissure's floor, with no sulci of its own.
- **Masks:** no folding in the posterior fossa (step 7 / P6) or among the
  deep nuclei, which lie within sulcal depth of the base of the brain.
- **Folia** (step 7, plan 58 P6): as §3.7, with a warp, a depth that varies
  ±50 % (deeper folia make the arbor vitae's branches) and two landmark
  fissures (horizontal, primary). The cerebellar cortex is 0.9 mm. The
  Lipschitz bound is analytic (no measured tightness needed).
- **Midline** (P6): the interhemispheric fissure and the falx meander up to
  8 mm, so an exact midsagittal slice cuts medial cortex, not only falx.
