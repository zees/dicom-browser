# Plan 28 — Dual-layer MLC

Status: **implemented** (2026-08-06), all four phases. Encoding details verified
against real files — see §0. Unit tests cover parsing (both encodings) and the
fluence properties of §9; the GUI checklist in §10 has been walked once, and the
effective-aperture drawing of §7.2 did not survive it — see below.

**Open, after the first GUI pass (2026-08-07).** §7.1's third requirement — show
the effective aperture, not just the two layers — is *not* met in either MLC view
right now:

- **Standalone viewer.** The near-white intersection outline was drawn and then
  removed: over the hard leaf outlines of the precision view it read as a second
  set of boxes rather than as an aperture. The layers and the fluence layer stay;
  the intersection is legible from the fluence map, which is the drawing that was
  already meant to carry it.
- **MPR MLC pane.** First tried as §7.4 specified — intersection alone by
  default, per-layer leaves on a toggle — and it changed that pane's look far too
  much versus a single-layer beam. Replaced (2026-08-07) by the opposite
  approach: **both layers, one colour, drawn straight on top of each other**, so
  a stacked MLC reads as a conventional one whose leaves happen to overlap. No
  second hue, no dashed stroke, no inset, no outline, and no toggle. This is
  `MlcDraw::uniform_layer_color`.

  What it gives up is telling the layers apart at a glance; the hover tooltip
  still names the layer of any leaf asked about, and the overlay line carries
  `X1+X2 · 2 stacked MLC layers` so the drawing is never read as a single-layer
  beam. Where the two layers' tips differ the overlap steps visibly, which is the
  aperture edge that matters.

`merged_openings` — the merged intersection rectangles both views used to draw —
is gone with them. The decomposition it was built from is not: `strips` and
`opening` on `RtMlcDefinition` are what the fluence integration and the BEV pane
use, so redrawing an outline in either MLC view is a small function away.

So §7.2's "effective aperture" bullet is the one part of this plan deliberately
not implemented. The physics underneath it is untouched: the aperture *is* the
intersection, the fluence map computes it that way, and the BEV pane draws it
that way.

Deviations from the plan as written, all deliberate:

- **§4 helpers.** `moving_leaves_per_layer` returns `Vec<Option<Vec<bool>>>` as
  specified; `RtControlPoint` gained `mlc_positions(l)` /
  `primary_mlc_positions()` / `has_mlc_positions()` so call sites read a layer
  without indexing the vector by hand. `RtMlcDefinition` gained `strips`,
  `opening`, `pair_counts` and `layer_summary` — the strip decomposition of §6.3
  lives on the model rather than in `fluence.rs`, so the fluence integration, the
  effective-aperture outline and the BEV pane all share one implementation.
- **§6.2 transmission.** Implemented as the general subset expansion
  `Σ_S τ^(n−|S|)(1−τ)^|S|·|∩_{l∈S} I_l|` (`open_excess`) rather than the
  hand-written two-layer table. It collapses to the table for n = 2 and to
  `f + τ(1−f)` for n = 1, both asserted in tests, and needs no special case when
  a strip is reached by only one layer.
- **§3 VRs.** The second-generation RT attributes are **binary**, not strings:
  `ParallelRTBeamDelimiterBoundaries (300A,0649)` and
  `ParallelRTBeamDelimiterPositions (300A,064A)` are `FD`, where the classic
  `LeafPositionBoundaries` / `LeafJawPositions` are `DS`. The shared
  `item_float_values` helper read string VRs only, so every enhanced device came
  back with no boundaries and no positions, the layer list came out empty, and
  the beam fell through to the classic route — which the reference file has no
  `BeamLimitingDeviceSequence` for. The result was "This beam has no MLC" on a
  file that plainly has one. Fixed 2026-08-07; the helper now falls back to
  `to_multi_float32` for binary VRs.

  The unit tests did not catch it because the fixtures encoded the enhanced
  attributes as `DS`, so they exercised a path the real file never takes. They
  now build them as `FD`, and all four enhanced tests fail without the fix.
  §9's opt-in `MLC_DUAL_TEST_FILE` test — which would have caught it from the
  start — is implemented as `a_real_dual_layer_plan_reads_as_layered`.
- **§6.3 `Strip`.** No `SmallVec` dependency: `MlcStrip::pair` is a `Vec` built
  once per beam, and the per-strip tip array in the inner loop is a fixed
  `[Tips; MAX_LAYERS]` on the stack.
- **§7.2 draw order.** Layers are drawn in layer order, which *is* proximal →
  distal for the enhanced encoding and arbitrary-but-stable for the vendor one —
  the only order that encoding gives us.
- **Q5 settled** the way the plan leaned: layers are always named by device type
  (`X1` / `X2`), never "proximal" / "distal". The distance appears in the legend
  and only when the encoding supplies one.

Model, draw and integrate a **stacked dual-layer MLC** — two leaf banks mounted in
series along the beam axis, staggered by half a leaf width — in both MLC views and
in the fluence calculation.

Two encodings must be supported:

- **Vendor extension** — `RTBeamLimitingDeviceType (300A,00B8)` values `MLCX1` /
  `MLCX2` (and by symmetry `MLCY1` / `MLCY2`) in the classic
  BeamLimitingDeviceSequence. Formally illegal: (300A,00B8) is an Enumerated
  Value, which only the standard may extend. Harmless in practice, because a
  reader that does not know the value simply fails to match it — and widely
  deployed, so we must read it.
- **Standard** — the Enhanced RT Beam Limiting Device module: a beam-level
  `EnhancedRTBeamLimitingDeviceDefinitionFlag (3008,00A3)` of `YES` switches the
  reader onto `EnhancedRTBeamLimitingDeviceSequence (3008,00A1)` for the geometry
  and `EnhancedRTBeamLimitingOpeningSequence (3008,00A2)` per control point for
  the positions.

## 0. Reference files and what they settled

Two real files, one per encoding. Everything in §3 and §5 below is read off these
rather than inferred from attribute names.

**Vendor encoding** — Varian ARIA, machine `HAL1_2239`, three plans under the
`Halcyon, Schulung (HAL1_Schulung)` filesystem connection (`RP_Prostata_1.dcm`,
`RP_Mamma links_2.dcm`, `RP_Test_Test_2I.dcm`). Not in the index at the time of
writing — the index held 27 RT Plans, none dual-layer.

**Standard encoding** — `HalcyonConverted.dcm`, machine `NUNIT_StackedMLC`, one
beam, 98 control points. **Untracked in the project root; add to `.gitignore` or
move it out before committing — patient-derived DICOM must not land in the repo.**

Both describe the same machine geometry:

| layer | pairs | leaf width | boundaries | proximal distance |
| --- | --- | --- | --- | --- |
| `MLCX1` | 28 | 10 mm | −140 … 140 | 399 mm |
| `MLCX2` | 29 | 10 mm | −145 … 145 | 309 mm |

The 5 mm offset between the boundary sets is the half-leaf stagger; together the
layers give 5 mm effective resolution. Both layers park unused leaves closed with
a ~0.5 mm residual gap, on opposite sides of the field, so each layer's parked
leaves sit behind the other's leaf bodies.

**Ordering caution.** `RTBeamLimitingDeviceProximalDistance` says `MLCX2` (309 mm)
is *nearer the source* than `MLCX1` (399 mm) — the numeric suffix runs **opposite**
to the proximal→distal order. An earlier draft of this plan assumed the suffix
ordered the layers; it does not. The vendor encoding carries no distances at all,
so for `MLCX1`/`MLCX2` we must order by suffix for stable indexing but **must not
label the layers "proximal"/"distal"** — label them by device type and show a
distance only when the enhanced encoding provides one. Physically the ordering
does not affect the aperture (intersection is commutative) or the first-order
fluence; it affects labelling, draw order, and any future device-plane geometry.

## 1. What is broken today

`RtPlanBeam` carries exactly one MLC:

```rust
pub struct RtMlcDefinition {
    pub device_type: String,
    pub leaf_boundaries_mm: Vec<f32>,
}
```

and `RtControlPoint` exactly one position vector. On a dual-layer plan the two
halves of `parse_beam` (`src/app/rtplan_worker.rs`) disagree about which layer
they picked:

- the **definition** loop `break`s on the *first* `MLC*` item that carries
  boundaries → `MLCX1` ([rtplan_worker.rs:601-611](../app/rtplan_worker.rs#L601-L611));
- the **control-point** loop has no `break` and overwrites on every `MLC*` item,
  so the *last* one wins → `MLCX2`
  ([rtplan_worker.rs:653-655](../app/rtplan_worker.rs#L653-L655)).

So a Halcyon-class plan today renders **`MLCX2`'s leaf positions against `MLCX1`'s
leaf boundaries**, silently. It is worse than a half-pitch offset, because the pair
count is taken from the *definition*: `pairs` computes as 28 from `MLCX1`'s 29
boundaries, but `MLCX2`'s bank B starts at index 29, so `positions[i + 28]` reads
bank A's last leaf for `i = 0` and is **off by one leaf for every pair after
that**. Measured on `RP_Prostata_1.dcm`, beam 1, control point 45:

```text
                y-extent            bank A   bank B    opening
 as drawn now   [-10.0,   0.0]       -34.3     33.0      67.4    <- MLCX1 grid
 MLCX2 leaf 13  [-15.0,  -5.0]       -34.3      3.8      38.2    <- truth
```

— a ~29 mm error in the aperture edge, on a grid shifted by 5 mm, with the other
layer not drawn at all. `layout()` in `fluence.rs` truncates the same way, so the
fluence map inherits it.

That same control point also shows why the intersection matters: `MLCX1` leaf 17
is closed mid-field (0.1 → 0.7 mm) while `MLCX2` leaf 17 is wide open
(−32.5 → 32.5). Neither layer alone describes the aperture.

This is the bug to lead with, and it is also the regression test: a two-layer
fixture must not be readable as a single layer.

Two smaller inconsistencies to fold in while we are here: the MLCY test is
`device_type == "MLCY"` in [bev_pane.rs:297](../ui/mpr_viewer/info_pane/bev_pane.rs#L297)
and [mlc_view.rs:1134](../ui/mlc_view.rs#L1134) but
`eq_ignore_ascii_case("MLCY")` in [fluence.rs:759](../model/fluence.rs#L759); and
neither form matches `MLCY1`/`MLCY2`.

## 2. The physics that drives every decision

The two layers are **in series along the beam**, not side by side. A point in the
isocentre plane is irradiated only when it is open in layer 1 **and** in layer 2
at the same instant. The aperture is the **intersection** of the two layers'
openings, never their union and never their sum.

This is the whole point of the design: the half-leaf stagger means the interleaf
leakage of one layer sits behind the solid leaf body of the other, and two coarse
layers give a fine effective leaf pitch.

Everything below follows from that one sentence:

- **Fluence** must multiply layer transmissions, not add layer contributions.
- **Rendering** must show three things, not two: layer 1, layer 2, and the
  effective aperture they jointly define — the last being what a physicist
  actually reads off the picture.
- **Framing and grids** must span the *union* of the layers' extents while the
  open field is the *intersection* of their apertures.

## 3. Tags

Tag numbers and VRs from `dicom-dictionary-std 0.10`; the nesting and the value
conventions are read off `HalcyonConverted.dcm` (§0).

**Beam level.** `EnhancedRTBeamLimitingDeviceDefinitionFlag (3008,00A3)` sits on
the **beam item**, not on the plan — value `YES` — alongside
`EnhancedRTBeamLimitingDeviceSequence (3008,00A1)`. In the reference file the
classic `BeamLimitingDeviceSequence (300A,00B6)` is **absent entirely**, so the
enhanced encoding is a full replacement rather than an overlay, and the parser
must be able to build a beam from it alone.

**Per device-definition item** (4 items in the reference file: X jaws, Y jaws,
`MLCX1`, `MLCX2`):

| Tag | Name | Observed | Use |
| --- | --- | --- | --- |
| (3010,0039) | DeviceIndex | 1 … 4 | **join key** for the openings |
| (3010,002D) | DeviceLabel | `X Jaws`, `MLCX1` | display label |
| (3010,002E) | DeviceTypeCodeSequence | DCM `130330` *Jaw Pair*, `130331` *Leaf Pairs* | **jaw vs MLC discriminator** |
| (300A,0642) | RTBeamLimitingDeviceProximalDistance | 399 / 309 mm (MLC only) | orders the layers |
| (300A,0643) | RTBeamLimitingDeviceDistalDistance | absent | — |
| (300A,0645) | BeamModifierOrientationAngle | 0 (X), 90 (Y) | replaces the MLCX/MLCY enum |
| (300A,0647) | ParallelRTBeamDelimiterDeviceSequence | MLC items only | the leaf bank |

Inside `ParallelRTBeamDelimiterDeviceSequence`:

| Tag | Name | Observed |
| --- | --- | --- |
| (300A,0648) | NumberOfParallelRTBeamDelimiters | 28 / 29 |
| (300A,0649) | ParallelRTBeamDelimiterBoundaries | 29 / 30 values, −140…140 and −145…145 |
| (300A,064E) | ParallelRTBeamDelimiterOpeningMode | `VARIABLE` |
| (300A,0644) | ParallelRTBeamDelimiterDeviceOrientationLabelCodeSequence | DCM `130334` *X Orientation* |
| (300A,064F) | ParallelRTBeamDelimiterLeafMountingSide | **absent** |

**Per control point** — `EnhancedRTBeamLimitingOpeningSequence (3008,00A2)`:

| Tag | Name | Observed |
| --- | --- | --- |
| (300A,0607) | **ReferencedDeviceIndex** | 1 … 4, joins to (3010,0039) |
| (300A,064A) | **ParallelRTBeamDelimiterPositions** | 2 values (jaws), 56 / 58 (MLC) |
| (300A,064B) | RTBeamLimitingDeviceOffset | `[0, 0]`, on the **opening** item, CP 0 only |

> Two attributes an earlier draft named are **not** the ones in use:
> `ReferencedDefinedDeviceIndex (300A,0602)` and
> `ParallelRTBeamDelimiterOpeningExtents (3008,00A4)`. The join key is
> (300A,0607) and the positions are (300A,064A).

Four value conventions, all confirmed empirically — these were the open risks:

1. **Bank-major, exactly like `LeafJawPositions`.** All of bank A, then all of
   bank B. The interleaved reading produces physically impossible fields (bank A
   past bank B, discontinuous profiles) while bank-major gives smooth, ordered
   apertures. **No reordering is needed at parse time** — the enhanced positions
   drop straight into the existing representation.
2. **Already projected to the isocentre plane.** Boundaries are identical to the
   classic file's (±140 / ±145) and positions reach ±139. Were they in the device
   plane, 140 mm at 399 mm from a 1000 mm source axis would read ≈ 55.9.
   **No magnification, and no per-layer scaling factor.**
3. **Carry-forward per device index.** Control point 0 declares all four devices;
   the remaining 97 declare only the two MLC layers. The jaws are set once and
   inherited — the same state-machine the classic parser already implements, but
   keyed per device index rather than per device type.
4. **Jaws travel the same path.** They are devices with a *Jaw Pair* type code and
   two position values, so the enhanced route must map them onto `jaws_x_mm` /
   `jaws_y_mm` by orientation angle (0 → X, 90 → Y), not skip them.

What the enhanced model adds over the vendor extension:
`RTBeamLimitingDeviceProximalDistance` (which layer is nearer the source — see the
ordering caution in §0), and `BeamModifierOrientationAngle`, which generalises
`MLCX`/`MLCY` from a two-valued enumeration to an angle. The model should
therefore store an angle and derive the 0°/90° case from the enumerated types,
rather than the other way round.

## 4. Model

`src/model/rt_plan.rs`. Replace the single definition with a layer list; keep
`RtMlcDefinition` as the container so `RtPlanBeam.mlc: Option<RtMlcDefinition>`
does not change shape.

```rust
/// Where a beam's MLC geometry was read from — surfaced in the UI, because
/// which encoding a vendor writes is exactly the kind of thing this browser
/// exists to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MlcEncoding {
    /// One MLCX / MLCY device in BeamLimitingDeviceSequence. The classic case.
    Enumerated,
    /// MLCX1 / MLCX2 (or MLCY1 / MLCY2): a vendor extension of an Enumerated
    /// Value, read but flagged.
    VendorLayered,
    /// EnhancedRTBeamLimitingDeviceSequence, per (3008,00A3) = YES.
    Enhanced,
}

#[derive(Debug, Clone)]
pub struct RtMlcLayer {
    /// RTBeamLimitingDeviceType as written, or a synthesised name for an
    /// enhanced device that carries only a code.
    pub device_type: String,
    /// Short display label: "X1", "X2", "X" — DeviceLabel (3010,002D) when the
    /// enhanced encoding supplies one. Drawn in the legend and the tooltip, so
    /// it must stay short.
    pub label: String,
    pub leaf_boundaries_mm: Vec<f32>,
    /// Leaf travel direction in the BLD plane, degrees from BLD +x. `MLCX*`
    /// gives 0, `MLCY*` gives 90, the enhanced model gives
    /// BeamModifierOrientationAngle.
    pub travel_angle_deg: f32,
    /// RTBeamLimitingDeviceProximalDistance (300A,0642), mm from the source.
    /// The *only* thing that says which layer is nearer the source — the device
    /// type suffix does not, and in the reference file runs opposite to it
    /// (MLCX2 at 309 mm is proximal to MLCX1 at 399 mm). `None` for the vendor
    /// encoding, which carries no distances; the UI must then not claim an
    /// order.
    pub proximal_distance_mm: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct RtMlcDefinition {
    /// Ordered proximal → distal. Exactly one entry for a single-layer MLC.
    pub layers: Vec<RtMlcLayer>,
    pub encoding: MlcEncoding,
}
```

Control point:

```rust
    /// Leaf positions per layer, **parallel to `RtMlcDefinition::layers`** —
    /// entry `l` belongs to layer `l`, and a layer the control point carries no
    /// positions for is `None`. Bank A then bank B within each entry, as DICOM
    /// writes them.
    pub mlc_leaf_positions_mm: Vec<Option<Vec<f32>>>,
```

> **New invariant, to be added to `CLAUDE.md`:** *MLC layer index is identity.*
> `beam.mlc.layers[l]` is keyed by position to `cp.mlc_leaf_positions_mm[l]` and
> to every per-layer side-array (visibility flags, `moving_leaves`, per-layer
> fluence caches). Never reorder or filter `layers` without updating all of them;
> UI ordering must stay display-only. This mirrors the existing structure-index
> invariant and for the same reason.

Helpers, so the single-layer call sites stay one-liners:

```rust
impl RtMlcDefinition {
    pub fn primary(&self) -> Option<&RtMlcLayer>;
    pub fn is_layered(&self) -> bool;          // layers.len() > 1
    /// True when every layer travels along the same axis — the case the
    /// fluence integrator supports (§6).
    pub fn is_coaxial(&self) -> bool;
}

impl RtPlanBeam {
    /// One flag vector per layer; see the existing `moving_leaves`.
    pub fn moving_leaves_per_layer(&self) -> Vec<Option<Vec<bool>>>;
}
```

`moving_leaves()` keeps its current signature but delegates to the primary layer,
so the MPR pane keeps compiling until §7 updates it.

## 5. Parsing

`src/app/rtplan_worker.rs::parse_beam`, per the file's existing lenient style —
missing or malformed attributes degrade with a `warn!`/`debug!`, never a panic.

**Route selection.** `EnhancedRTBeamLimitingDeviceDefinitionFlag (3008,00A3)`
equal to `YES` (case-insensitive, trimmed) → enhanced route. Otherwise classic.
When the flag says `YES` but the enhanced sequence is absent or unusable, fall
back to the classic route with a `warn!` — the flag is a claim, the data is the
evidence.

**Classic route.** Collect *all* `MLC*` items instead of breaking on the first:

- `MLCX` / `MLCY` alone → `Enumerated`, one layer, `travel_angle_deg` 0 or 90.
- `MLCX1`+`MLCX2` (or `MLCY1`+`MLCY2`) → `VendorLayered`, indexed by the numeric
  suffix ascending for stability, `proximal_distance_mm: None`. The suffix is an
  *index*, not a physical order — see the ordering caution in §0. Log once per
  beam at `debug!` what was seen, and once per plan at `info!` that a
  non-standard device type was accepted.
- A stray suffix without its partner, or a mix of X and Y suffixes → keep every
  layer, order by suffix, and `warn!`. Do not guess further.

Then match control-point `BeamLimitingDevicePositionSequence` items to layers **by
device type**, instead of overwriting a single slot. An item whose type matches no
declared layer is dropped with a `debug!` — today it would silently displace a
good layer.

**Enhanced route.** Simpler than the first draft assumed, because the value
conventions match what we already store (§3).

1. Walk `EnhancedRTBeamLimitingDeviceSequence`, building a map
   `DeviceIndex (3010,0039) → device`. Classify each by
   `DeviceTypeCodeSequence`: DCM `130331` *Leaf Pairs* → an MLC layer, DCM
   `130330` *Jaw Pair* → a jaw. Classify by the presence of
   `ParallelRTBeamDelimiterDeviceSequence` when the code is missing or unknown,
   and `debug!` that we fell back.
2. MLC layers take `ParallelRTBeamDelimiterBoundaries (300A,0649)` as
   `leaf_boundaries_mm` **unchanged** — they are already isocentre-projected —
   and `BeamModifierOrientationAngle (300A,0645)` as `travel_angle_deg`. Order
   the layers by `RTBeamLimitingDeviceProximalDistance (300A,0642)` ascending,
   falling back to sequence order when it is absent or equal.
3. Jaws take their orientation angle: 0 → X, 90 → Y. Anything else is a jaw we
   cannot place on an axis — `warn!` and drop it rather than guessing.
4. Per control point, walk `EnhancedRTBeamLimitingOpeningSequence (3008,00A2)`,
   resolve `ReferencedDeviceIndex (300A,0607)` to the device, and read
   `ParallelRTBeamDelimiterPositions (300A,064A)` — **bank-major, straight into
   the existing layout, no reordering**. MLC devices fill their layer slot; jaw
   devices fill `jaws_x_mm` / `jaws_y_mm`.
5. **Carry forward per device index.** The reference file states all four devices
   at control point 0 and only the two moving MLC layers thereafter, so a device
   absent from a control point keeps its previous value. This is the same
   `ControlPointState` carry-forward the classic parser already does; the change
   is that the MLC slot becomes a per-layer vector rather than one field.

An unresolved `ReferencedDeviceIndex` is dropped with a `debug!` — a dangling
reference must not silently displace a good layer, which is the shape of the bug
in §1.

**Cross-check.** When a plan carries both encodings, parse the authoritative one
and compare the other; a disagreement beyond `LEAF_MOVE_EPS_MM` is a `warn!` with
the beam name and the worst offset. For a QA browser that mismatch is a finding,
not noise. Neither reference file carries both, so this path ships untested
against real data — keep it to a warning that cannot affect what is displayed.

## 6. Fluence

`src/model/fluence.rs`. The good news first: the existing analytic integration
generalises exactly, with no sub-stepping and no loss of the property that makes
it worth having.

### 6.1 Open fraction over N layers

`open_fraction` clips `t ∈ [0, 1]` by two linear inequalities (one per bank) and
returns the length of what survives. Both tips move linearly in the segment's
meterset, so each inequality is a half-interval cut.

With two layers there are four inequalities and the answer is still the length of
a single surviving interval — because an intersection of intervals is an interval.
Generalise to:

```rust
/// Fraction of a segment's meterset during which point `u` is open in *every*
/// layer at once. `tips` carries one `(a0, a1, b0, b1)` per layer.
pub fn open_fraction_n(tips: &[(f32, f32, f32, f32)], u: f32) -> f32
```

The existing body is the loop over one entry; nothing about it changes.

### 6.2 Transmission

Today: `f + τ(1 − f)`. With two layers a point can be blocked by one layer only,
which sees a single leaf's transmission, not two. Exact and closed-form from three
measures — `f₁ = |I₁|`, `f₂ = |I₂|`, `f₁₂ = |I₁ ∩ I₂|`, all from
`open_fraction_n`:

| state | measure | factor |
| --- | --- | --- |
| open in both | `f₁₂` | 1 |
| open in 1 only | `f₁ − f₁₂` | `τ₂` |
| open in 2 only | `f₂ − f₁₂` | `τ₁` |
| blocked by both | `1 − f₁ − f₂ + f₁₂` | `τ₁ τ₂` |

The four measures sum to 1, the expression collapses to `f₁₂` when `τ = 0` (the
default, so the common path costs nothing extra), and it collapses to today's
`f + τ(1 − f)` for a single layer. All three are assertable in tests.

### 6.3 Boundary-axis strips

This is the one structurally new piece. Today the boundary axis carries a per-leaf
coverage list, and each leaf pair contributes **additively** to a pixel it partly
covers ([fluence.rs:380-421](../model/fluence.rs#L380-L421)). Additive accumulation
across layers is wrong — the layers multiply.

Because the two layers are staggered, a single boundary-axis pixel can straddle a
boundary of layer 1 *and* a boundary of layer 2, so the pixel must be cut by the
**union** of both boundary sets:

```rust
/// One sub-interval of a boundary-axis pixel over which the same leaf pair of
/// every layer applies. `pair[l]` is `None` where layer `l` does not reach.
struct Strip {
    pair: SmallVec<[Option<u32>; 2]>,
    /// Share of the pixel this strip covers, summing to ≤ 1 over the pixel.
    weight: f32,
}
```

Built once per beam (leaf boundaries are fixed), 1-D interval intersection, two
or three strips per pixel in practice. The accumulation then reads, per strip:

- **every layer present** → `open_fraction_n` over all layers, §6.2 weighting;
- **some layers present** → those layers only; a row outside layer 2's stack is
  still bounded by layer 1 and the jaws, and must not be treated as blocked;
- **no layer present** → today's jaw-only remainder, unchanged.

For a single-layer beam every strip has exactly one `Some`, and the result is
bit-comparable with today's — which is the migration test.

### 6.4 Grid, spans and axes

- `derive_grid`: travel extent over the positions of *all* layers; boundary extent
  over the union of the layers' boundary spans.
- `span_indices`: widen to the union of the layers' tip spans.
- `MlcLayout` becomes a `Vec` of per-layer layouts plus the shared travel axis.
- **Co-axial layers only.** The integrator is separable into a travel axis and a
  boundary axis; two layers at different angles are not. If `is_coaxial()` is
  false, integrate the primary layer alone and raise a warning through the
  existing `mlc_fluence::notes` channel, which already exists for exactly this
  class of "the number means something narrower than you think" caveat. No
  shipping dual-layer device is non-co-axial; the enhanced model permits it, so
  we must not compute a wrong number quietly.

### 6.5 Cost

The inner loop gains one interval clip per extra layer and the strip list roughly
doubles. Order-of-magnitude the same; `timing_probe_realistic_vmat` gets a
dual-layer twin (`timing_probe_realistic_dual_layer_vmat`) so the claim is
measured, not asserted.

Measured (release, 60 pairs, 178 control points, full arc):

```text
                  1.0 mm grid   0.5 mm grid
 single layer        108 ms        328 ms
 dual layer          104 ms        333 ms
```

Indistinguishable, not merely the same order: the extra strips are each narrower,
and the intersection is empty over more of the travel span, so the `f > 1e-6`
test skips work that the single-layer pass does.

## 7. Rendering

### 7.1 What must be distinguishable

Three things, and the current drawing shows one:

1. which layer a leaf belongs to,
2. the half-leaf stagger between the layers,
3. the **effective aperture** — the intersection, which is what is actually
   irradiated.

### 7.2 `paint_mlc_aperture`

[mlc_view.rs:1078](../ui/mlc_view.rs#L1078) is the shared primitive for both views.
It grows a layer loop and a per-layer style:

- **Colour per layer.** Layer 1 keeps today's green; layer 2 gets a distinct hue
  at matched luminance and saturation — cyan/teal — so neither reads as the more
  important one. Two colours only; a third layer is not a thing.
- **Stroke per layer.** Layer 2's outline is dashed (`epaint::Shape::dashed_line`).
  This is what carries the distinction on the fluence background, where the
  `Wireframe` style already removes the fill, and for anyone who cannot separate
  the hues.
- **Draw order.** Proximal first, distal on top, with the distal outline inset by
  half a stroke width so coincident edges stay two visible lines rather than one.
- **Effective aperture.** A bright neutral outline (near-white) around the
  intersection of the layers' openings, drawn last. Per boundary strip the
  intersection is `[max(a₁, a₂), min(b₁, b₂)]` — the same strip decomposition
  §6.3 builds, so the drawing and the fluence agree by construction rather than
  by coincidence. This is the single highest-value addition and is worth showing
  even when the layers themselves are hidden.
- **Hover.** The tooltip names the layer and the leaf's boundary extent:
  `"X2 leaf 14 bank B: 23.4 mm  (y −5.0 … 5.0)"`. The extent is what makes the
  stagger legible on hover.

  **One line per hovered layer** (fixed 2026-08-07). The layers overlap: a point
  behind layer 1's bank A is usually behind layer 2's as well, and *both* leaves
  light up. Reporting only the first match meant the tooltip kept naming layer 1
  while a layer 2 leaf sat highlighted beside it. Within a layer the old
  precedence stands (first leaf found, bank A before bank B); across layers every
  highlighted leaf now reports, which also puts the two banks' positions at one
  point side by side — the comparison of §1's worked example.

`visible_leaves` becomes per-layer, matching `moving_leaves_per_layer`.

### 7.3 Standalone viewer (`src/ui/mlc_view.rs`)

- **Layer controls** in the detail header, beside the existing collimator
  checkbox: `Layers: [x] X1  [x] X2  [x] Effective`. Three independent toggles
  rather than a mode enum — comparing one layer against the effective aperture is
  the common inspection, and a mode list makes that two clicks.
- **Encoding indicator** in header row 1: `MLC  X1+X2 (vendor)` /
  `MLC  X1+X2 (enhanced)` / `MLC  X`, with a tooltip spelling out which
  attributes it was read from, and — for the vendor form — that `MLCX1`/`MLCX2`
  extend an Enumerated Value. This is the kind of thing the app's users open the
  app for.
- **Leaf table.** *(Revised 2026-08-07 — the tab strip and the boundary-extent
  column were built, then replaced.)* What a physicist reads this table for is
  the leaf positions themselves, of both layers, at once: a tab strip hid half
  of them behind a click, and a boundary-extent column answered a question
  nobody was asking.

  The objection the tab strip existed to avoid is real, though — leaf *n* of one
  layer is not leaf *n* of the other, and the pair counts differ (28 against 29).
  So: **one column pair per layer, with the rows ordered by where each leaf
  actually sits on the boundary axis** rather than by leaf number. The two
  layers then interleave, each advancing every second row, and only its own
  layer's cells are filled on any row. That is two tables sharing one axis, half
  a row apart — which is precisely the half-leaf stagger, made visible by the
  layout instead of asserted by a column of numbers. Leaf numbers stay per
  layer, coloured to match the column headers. Single-layer plans are unchanged:
  nothing to interleave, so the plain three-column table remains.
- **Legend** in the canvas corner: colour swatch, label, and distal distance when
  known — otherwise "layer 1/2" is an unexplained number.
- `max_leaf_travel` and the view framing take the max over all layers.

### 7.4 MPR MLC pane (`info_pane/mlc_pane.rs`)

> **Superseded 2026-08-07** — see the note at the top of this plan. What follows
> was the proposal; it was built, looked wrong, and was replaced by drawing both
> layers in one colour on top of each other with no toggle. The last paragraph's
> reasoning survives: the overlay line does gain a sibling naming the layers.

Clutter is the constraint here — the pane's job is the aperture against the
anatomy, and it already hides static leaves for that reason. Default to
**effective aperture only** for a layered beam, with the per-layer overlay
available from the pane's controls. The existing "N static leaves hidden" overlay
line gains a sibling: `X1+X2 · effective aperture`, so a simplified drawing is
never read as the whole truth.

### 7.5 BEV pane (`info_pane/bev_pane.rs`)

[bev_pane.rs:284-320](../ui/mpr_viewer/info_pane/bev_pane.rs#L284-L320) draws one
open rectangle per leaf pair. For a layered beam it must draw the **intersection**
rectangles from the §6.3 strips. Smallest change of the four views, and wrong in
the most misleading way if skipped, since this pane draws only the opening.

## 8. Phasing, and what each phase is verified by

Each phase builds, clippy-clean, and tests green on its own.

| # | Scope | Verification |
| --- | --- | --- |
| 1 | Model + parsing + encoding indicator. Rendering and fluence use the primary layer only, so behaviour is unchanged for single-layer plans and the dual-layer bug becomes *visible* rather than silent. | Unit tests on synthesised `InMemDicomObject` fixtures — the pattern already in `rtplan_worker.rs` tests. One fixture per encoding, plus the mixed and malformed cases. |
| 2 | Rendering: `paint_mlc_aperture` layers, effective aperture, legend, toggles, leaf-table tabs, tooltip. | Manual GUI checklist (§10). |
| 3 | Fluence: `open_fraction_n`, transmission product, boundary strips, grid union, co-axial guard. | Unit tests (§9) + the dual-layer timing probe. |
| 4 | MPR MLC pane and BEV pane. | Manual GUI checklist. |

Phase 1 alone is worth shipping: it turns a silent wrong picture into a correct
single-layer picture plus an explicit "this beam has two layers" statement.

## 9. Tests

Beyond the parsing fixtures, in `fluence.rs`'s existing style:

1. **Single layer unchanged** — every existing fluence test passes untouched.
2. **Two identical layers = one layer.** Stacking a layer on a copy of itself must
   reproduce the single-layer map to within float noise.
3. **A fully open second layer is a no-op.** Layer 2 parked wide open must leave
   layer 1's map exactly as it was.
4. **The intersection never exceeds either layer.** Property test over random
   apertures: `map_dual ≤ min(map_1, map_2)` pixelwise.
5. **The stagger closes the interleaf gap.** Two layers offset by half a leaf, both
   opened to the same field: the map is flat across the boundary of either layer,
   which is the design intent and fails loudly if the stagger is dropped.
6. **Transmission composes.** With `τ` on, a point blocked by exactly one layer
   reads `τ`, blocked by both reads `τ²`, open reads 1 — the §6.2 table asserted
   directly.
7. **Dynamic delivery still analytic.** Extend
   `analytic_integration_matches_brute_force_substepping` to two layers moving
   independently; the closed form must match 400-step brute force to the same 1 %.
8. **Non-co-axial layers warn and degrade** rather than producing a number.
9. **The two encodings agree.** Both reference files describe the same machine, so
   a fixture pair built from their geometry must parse to the same
   `leaf_boundaries_mm` and the same layer count. Built as synthetic fixtures, not
   from the files themselves — the suite stays machine-independent, and any test
   that wants the real objects is opt-in behind an env var
   (`MLC_DUAL_TEST_FILE`), no-op when unset, per the repo rule.

   **Build the fixtures in the VRs the standard assigns**, not whichever is
   convenient: writing the enhanced attributes as `DS` when they are `FD` made
   every enhanced test green against a reader that could not open the real file
   at all. A synthetic fixture only tests what it faithfully imitates.

## 10. Manual GUI checklist

Per the repo protocol, GUI changes are verified by the user.

**On a dual-layer plan** (`Halcyon, Schulung` for the vendor encoding, or
`HalcyonConverted.dcm` opened directly for the enhanced one) — MLC Viewer:

1. Header row 1 reads `MLC  X1+X2 (vendor)` or `… (enhanced)`; hovering it names
   the attributes the geometry came from, and for the vendor form says that
   `MLCX1`/`MLCX2` extend an Enumerated Value.
2. Both layers are distinguishable at a glance at default zoom: layer 1 green
   and solid, layer 2 teal and dashed.
3. The half-leaf stagger is visible without hovering — the two layers' leaf
   edges interleave at 5 mm rather than lining up.
4. *(withdrawn — the effective-aperture outline is not drawn in this view, see
   the note at the top.)*
5. `Layers: [x] X1 [x] X2` toggles each layer independently, and the legend in
   the canvas corner dims the hidden entries.
6. The legend shows a distance next to each layer for the **enhanced** plan
   (309 / 399 mm) and no distance for the **vendor** one.
7. Hovering where both layers cover the point gives **two** tooltip lines, one
   per layer, each naming the layer that owns the highlighted leaf:
   `X1 leaf 13 bank B: 33.0 mm  (y −10.0 … 0.0)` above
   `X2 leaf 14 bank B: 3.8 mm  (y −15.0 … −5.0)`. Hovering where only one layer
   reaches gives one line, and it is that layer's.
8. The leaf table shows a column pair per layer (`X1 A / X1 B / X2 A / X2 B`),
   with the two pairs filling alternate rows — half a row apart, which is the
   half-leaf stagger. Leaf numbers restart per layer and are coloured to match.
9. Fluence on: the map's open region is the intersection — narrower than either
   layer's own opening wherever the two disagree. Fluence Options… gains an
   *MLC layers* group — `Combined (as delivered)` by default,
   and picking `X1 only` puts a ⚠ note under the header saying the map is not
   the delivered aperture.
10. Stepping control points with the scroll wheel keeps both layers and the leaf
    table in step.

**MPR viewer**, MLC pane, same plan:

11. The pane looks like the single-layer pane it always was: one green, gradient
    leaf bodies, no second hue and no outline. The two layers' leaves sit on top
    of each other, stepping where their tips differ.
12. The overlay line reads `… | X1+X2 · 2 stacked MLC layers`, and hovering a
    leaf names which layer it belongs to.
13. The BEV pane's open rectangles are the intersection — narrower than either
    layer alone wherever the two disagree.

**On any single-layer plan** (regression):

14. The viewer looks exactly as it did before: no legend, no second colour, no
    layer toggles, and the leaf table is the same three columns — only the new
    `MLC  X (enumerated)` indicator is added.
15. The fluence map, its peak and its equivalent area are unchanged.

## 11. Decisions and remaining questions

Settled 2026-08-06:

- **Q1 — test data.** Both encodings available; see §0. The vendor files are not
  in the filesystem index, so phase 1's manual test needs the `Halcyon, Schulung`
  connection added or the files opened directly.
- **Q2 — enhanced-encoding semantics.** Settled empirically, and both risks came
  out benign: positions are **bank-major** and **already isocentre-projected**, so
  no reordering and no per-layer magnification. Two attribute identities were
  wrong in the first draft and are corrected in §3.
- **Q3 — fluence presentation.** Combined (intersected) map by default, with a
  per-layer map as an extra option beside `This CP` / `Up to CP` / `Whole beam`.
- **Q4 — MPR pane default.** Effective aperture only, per §7.4, with the
  per-layer overlay on demand.

- **Q5 — layer labelling.** Settled the way this section leaned: layers are
  always named by device type (`X1` / `X2`), never "proximal" / "distal", so the
  two encodings of the same machine label them alike. The distance is shown in
  the canvas legend and only where the encoding supplies one — with the vendor
  encoding the legend is bare labels, which is the honest reading, since the
  suffix says nothing about the physical order.
- **Q6 — `ParallelRTBeamDelimiterOpeningMode`.** Implemented as planned: absent
  or `VARIABLE` is read; any other value drops *that layer* with a `warn!`,
  leaving the rest of the beam intact rather than misreading its positions.
