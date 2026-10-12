//! Meterset fluence from MLC leaf motion.
//!
//! For every point in the isocentre plane, how much meterset passed through the
//! collimator opening. This is *not* dose: there is no patient, no scatter, no
//! depth, no divergence past the isocentre plane, and the open-field profile is
//! assumed flat. For an arc the result is an integrated map — the sum over all
//! gantry angles projected onto one plane, which is a QA view rather than a
//! deliverable field.
//!
//! # Frames
//!
//! Everything here is in the beam limiting device (BLD) frame, in mm, at the
//! isocentre plane — which is where DICOM already defines leaf and jaw positions,
//! so no SAD scaling is involved. Two axes matter:
//!
//! - **travel** — the axis leaves move along (BLD *x* for `MLCX`, *y* for `MLCY`)
//! - **boundary** — the axis leaf widths are stacked along (the other one)
//!
//! [`FluenceMap`] stores its samples in BLD *x*/*y* so that consumers never have
//! to care which MLC orientation produced it; the accumulation below indexes
//! through a closure that absorbs the swap.
//!
//! # Integration
//!
//! Leaves are assumed to move linearly in meterset across a segment, which is
//! what dynamic delivery specifies and is trivially true for step-and-shoot.
//! Given that, a point is open for a contiguous interval of the segment's
//! meterset, and that interval has a closed form — see [`open_fraction`]. Summing
//! `ΔM · f` over segments is therefore exact for both delivery styles, with no
//! sub-stepping.
//!
//! Note that averaging the two endpoint apertures (the trapezoidal rule) is
//! *not* equivalent: it is correct for step-and-shoot but badly wrong for
//! sliding-window, where it turns a broad uniform fluence into two thin bands.
//!
//! # Stacked layers
//!
//! A dual-layer MLC mounts two leaf banks *in series along the beam*, staggered
//! by half a leaf width. A point is irradiated only while it is open in every
//! layer at once, so the aperture is the **intersection** of the layers'
//! openings — never their union and never their sum. Everything below follows:
//! [`open_fraction_n`] intersects across layers, the transmission of a partly
//! blocked point is the *product* of the layers it is blocked by, and the
//! boundary axis is cut by the union of the layers' leaf boundaries (see
//! [`MlcStrip`]) so a pixel straddling boundaries of both layers is split.

use std::ops::RangeInclusive;

use rayon::prelude::*;

use super::rt_plan::{MetersetSource, MetersetUnit, MlcStrip, RtPlanBeam};

/// Below this a leaf counts as stationary across a segment.
const MOVE_EPS: f32 = 1e-4;

/// Hard ceiling on integrated MLC layers. Two is the only stacked geometry any
/// machine ships; the cap keeps the per-strip tip arrays and the subset sum in
/// [`open_excess`] on the stack.
const MAX_LAYERS: usize = 4;

/// Hard ceiling on a grid axis, so a plan with absurd leaf positions cannot ask
/// for an unbounded allocation.
const MAX_AXIS: usize = 2048;

/// Margin added around the field extent, in mm.
const PAD_MM: f32 = 10.0;

/// A segment's jaw setting on the (travel, boundary) axes. `None` on an axis the
/// plan carries no jaw for — which means the field is unbounded there, not open.
type JawKey = (Option<[f32; 2]>, Option<[f32; 2]>);

// ── Grid ─────────────────────────────────────────────────────────────────────

/// The sampling lattice of a [`FluenceMap`], in BLD mm.
///
/// Carried explicitly so that two maps which are to be compared can be forced
/// onto a common lattice even when their own field extents differ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluenceGrid {
    /// BLD mm of the *centre* of pixel (0, 0).
    pub origin_mm: [f32; 2],
    pub spacing_mm: f32,
    /// Samples along BLD x.
    pub nx: usize,
    /// Samples along BLD y.
    pub ny: usize,
}

impl FluenceGrid {
    pub fn len(&self) -> usize {
        self.nx * self.ny
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// BLD mm of the centre of pixel `(ix, iy)`.
    pub fn center_mm(&self, ix: usize, iy: usize) -> [f32; 2] {
        [
            self.origin_mm[0] + ix as f32 * self.spacing_mm,
            self.origin_mm[1] + iy as f32 * self.spacing_mm,
        ]
    }

    /// The area a single pixel covers, mm².
    pub fn pixel_area_mm2(&self) -> f32 {
        self.spacing_mm * self.spacing_mm
    }

    /// Outer bounds of the lattice (pixel edges, not centres): `[x0, y0, x1, y1]`.
    pub fn bounds_mm(&self) -> [f32; 4] {
        let h = self.spacing_mm * 0.5;
        [
            self.origin_mm[0] - h,
            self.origin_mm[1] - h,
            self.origin_mm[0] + (self.nx as f32 - 0.5) * self.spacing_mm,
            self.origin_mm[1] + (self.ny as f32 - 0.5) * self.spacing_mm,
        ]
    }

    /// The smallest grid containing both inputs. Requires equal spacing and
    /// alignment, which holds for maps built with the same [`FluenceOptions`].
    pub fn union(&self, other: &FluenceGrid) -> Option<FluenceGrid> {
        if (self.spacing_mm - other.spacing_mm).abs() > 1e-4 {
            return None;
        }
        let s = self.spacing_mm;
        let aligned = |a: f32, b: f32| ((a - b) / s).fract().abs() < 1e-3;
        if !aligned(self.origin_mm[0], other.origin_mm[0])
            || !aligned(self.origin_mm[1], other.origin_mm[1])
        {
            return None;
        }
        let x0 = self.origin_mm[0].min(other.origin_mm[0]);
        let y0 = self.origin_mm[1].min(other.origin_mm[1]);
        let x1 = (self.origin_mm[0] + (self.nx as f32 - 1.0) * s)
            .max(other.origin_mm[0] + (other.nx as f32 - 1.0) * s);
        let y1 = (self.origin_mm[1] + (self.ny as f32 - 1.0) * s)
            .max(other.origin_mm[1] + (other.ny as f32 - 1.0) * s);
        Some(FluenceGrid {
            origin_mm: [x0, y0],
            spacing_mm: s,
            nx: (((x1 - x0) / s).round() as usize + 1).min(MAX_AXIS),
            ny: (((y1 - y0) / s).round() as usize + 1).min(MAX_AXIS),
        })
    }
}

// ── Options and results ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluenceOptions {
    pub spacing_mm: f32,
    /// Fraction of the beam passing through a closed leaf, e.g. 0.017. Zero
    /// models a perfect absorber.
    pub leaf_transmission: f32,
    /// Outward shift of every leaf tip, in mm — half the dosimetric leaf gap,
    /// standing in for the rounded leaf end.
    pub leaf_tip_offset_mm: f32,
    pub apply_jaws: bool,
    /// `None` derives the lattice from the beam; `Some` forces one.
    pub grid: Option<FluenceGrid>,
    /// Integrate one MLC layer alone rather than the stack. `None` — the
    /// default — gives the delivered aperture, which is the *intersection* of
    /// the layers; a single layer is a diagnostic view of what that layer
    /// contributes, and is not what the machine delivers.
    pub only_layer: Option<usize>,
}

impl Default for FluenceOptions {
    fn default() -> Self {
        Self {
            spacing_mm: 1.0,
            leaf_transmission: 0.0,
            leaf_tip_offset_mm: 0.0,
            apply_jaws: true,
            grid: None,
            only_layer: None,
        }
    }
}

/// A fluence distribution over [`FluenceGrid`], row-major with BLD *x* fastest.
#[derive(Debug, Clone)]
pub struct FluenceMap {
    pub grid: FluenceGrid,
    pub data: Vec<f32>,
    /// Collimator angle of the frame the map is expressed in. Consumers that
    /// draw it must rotate by this, since the map itself is unrotated BLD.
    pub collimator_deg: f32,
    pub unit: MetersetUnit,
    /// Where the per-segment weights came from — worth surfacing when it is not
    /// [`MetersetSource::MetersetWeight`].
    pub source: MetersetSource,
    /// True when the collimator angle varies across the integrated range, so the
    /// map is expressed in the first control point's frame and is approximate.
    pub collimator_varies: bool,
    /// True when the beam's MLC layers do not all travel along the same axis, so
    /// only the primary one could be integrated. The integrator separates into a
    /// travel and a boundary axis, which two layers at different angles do not
    /// share; the map is then not the delivered aperture and must say so.
    pub non_coaxial_layers: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluenceStats {
    pub max: f32,
    /// Mean over pixels above 5 % of the maximum — the field, excluding the
    /// transmission floor and the empty margin.
    pub mean_in_field: f32,
    /// Σ value × pixel area, in meterset·mm².
    pub integral: f32,
    /// `integral / max`: the area of a uniform field with the same integral and
    /// peak. A modulated field has a much smaller equivalent area than its
    /// geometric one.
    pub equivalent_area_mm2: f32,
}

impl FluenceMap {
    pub fn max(&self) -> f32 {
        self.data.iter().fold(0.0_f32, |a, &b| a.max(b))
    }

    pub fn stats(&self) -> FluenceStats {
        let max = self.max();
        let integral: f32 = self.data.iter().sum::<f32>() * self.grid.pixel_area_mm2();
        let thresh = max * 0.05;
        let (sum, count) = self
            .data
            .iter()
            .filter(|&&v| v > thresh)
            .fold((0.0_f32, 0_usize), |(s, c), &v| (s + v, c + 1));
        FluenceStats {
            max,
            mean_in_field: if count > 0 { sum / count as f32 } else { 0.0 },
            integral,
            equivalent_area_mm2: if max > 0.0 { integral / max } else { 0.0 },
        }
    }

    /// Bilinear sample at a BLD-mm point; `None` outside the lattice.
    pub fn sample_mm(&self, x: f32, y: f32) -> Option<f32> {
        let g = &self.grid;
        if g.nx == 0 || g.ny == 0 {
            return None;
        }
        let fx = (x - g.origin_mm[0]) / g.spacing_mm;
        let fy = (y - g.origin_mm[1]) / g.spacing_mm;
        if fx < -0.5 || fy < -0.5 || fx > g.nx as f32 - 0.5 || fy > g.ny as f32 - 0.5 {
            return None;
        }
        let x0 = fx.floor().max(0.0) as usize;
        let y0 = fy.floor().max(0.0) as usize;
        let x1 = (x0 + 1).min(g.nx - 1);
        let y1 = (y0 + 1).min(g.ny - 1);
        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);
        let at = |ix: usize, iy: usize| self.data[iy * g.nx + ix];
        let top = at(x0, y0) * (1.0 - tx) + at(x1, y0) * tx;
        let bot = at(x0, y1) * (1.0 - tx) + at(x1, y1) * tx;
        Some(top * (1.0 - ty) + bot * ty)
    }

    /// Nearest-neighbour resample onto `grid`, for putting two maps of different
    /// extent onto a common lattice. Points outside the source read as zero.
    pub fn resample_to(&self, grid: FluenceGrid) -> FluenceMap {
        let mut data = vec![0.0_f32; grid.len()];
        for iy in 0..grid.ny {
            for ix in 0..grid.nx {
                let [x, y] = grid.center_mm(ix, iy);
                data[iy * grid.nx + ix] = self.sample_mm(x, y).unwrap_or(0.0);
            }
        }
        FluenceMap {
            grid,
            data,
            ..self.clone()
        }
    }
}

// ── Public entry points ──────────────────────────────────────────────────────

/// One integrated MLC layer.
struct LayerLayout {
    /// Index into [`super::rt_plan::RtControlPoint::mlc_leaf_positions_mm`] and
    /// into [`MlcStrip::pair`] — the layer index, which is identity. The pair
    /// count it was built with is already baked into the strips.
    index: usize,
}

/// Which MLC axis is which, and how the boundary axis is cut, for one beam.
struct MlcLayout {
    /// The layers being integrated, in layer order. One entry for a conventional
    /// MLC; one entry even for a stacked MLC whose layers are not co-axial.
    layers: Vec<LayerLayout>,
    /// True when leaves travel along BLD *y* (`MLCY`).
    travel_is_y: bool,
    /// Boundary-axis strips: the union of the integrated layers' leaf
    /// boundaries, cut so that within a strip the addressed leaf pair of every
    /// layer is constant. For a single-layer beam this is just its leaf rows.
    strips: Vec<MlcStrip>,
    /// See [`FluenceMap::non_coaxial_layers`].
    non_coaxial: bool,
}

/// Builds an all-zero map on the lattice the beam implies, ready for
/// [`FluenceMap::accumulate`].
///
/// Splitting this from the accumulation is what lets the UI extend a partial
/// integration one segment at a time instead of recomputing a prefix from
/// scratch on every step.
pub fn empty_map(
    beam: &RtPlanBeam,
    range: RangeInclusive<usize>,
    opts: &FluenceOptions,
) -> Option<FluenceMap> {
    let layout = layout(beam, opts)?;
    let (first, last) = clamp_range(beam, &range)?;
    let grid = match opts.grid {
        Some(g) => g,
        None => derive_grid(beam, &layout, first, last, opts)?,
    };
    if grid.is_empty() {
        return None;
    }

    let cps = &beam.control_points;
    let coll0 = cps[first].collimator_angle_deg;
    let collimator_varies = cps[first..=last]
        .iter()
        .any(|cp| (cp.collimator_angle_deg - coll0).abs() > 0.1);
    if collimator_varies {
        log::warn!(
            "[fluence] beam '{}': collimator angle varies across control points \
             {first}..={last}; the map is expressed in the frame of CP {first}",
            beam.name
        );
    }
    if layout.non_coaxial {
        log::warn!(
            "[fluence] beam '{}': the MLC layers travel along different axes; \
             only the primary layer is integrated",
            beam.name
        );
    }
    let ms = beam.segment_meterset();

    Some(FluenceMap {
        data: vec![0.0; grid.len()],
        grid,
        collimator_deg: coll0,
        unit: ms.unit,
        source: ms.source,
        collimator_varies,
        non_coaxial_layers: layout.non_coaxial,
    })
}

/// Integrates the fluence over the control points in `range`.
pub fn compute_fluence(
    beam: &RtPlanBeam,
    range: RangeInclusive<usize>,
    opts: &FluenceOptions,
) -> Option<FluenceMap> {
    let mut map = empty_map(beam, range.clone(), opts)?;
    let (first, last) = clamp_range(beam, &range)?;
    map.accumulate(beam, first..=last, opts);
    Some(map)
}

impl FluenceMap {
    /// Adds the contribution of the segments spanned by control points
    /// `range` — that is, segments `*range.start()` through `*range.end() - 1`.
    ///
    /// Accumulating in place is what makes stepping through a beam cheap: the
    /// caller keeps the map and extends it by one segment per step.
    pub fn accumulate(
        &mut self,
        beam: &RtPlanBeam,
        range: RangeInclusive<usize>,
        opts: &FluenceOptions,
    ) {
        let Some(layout) = layout(beam, opts) else {
            return;
        };
        let Some((first, last)) = clamp_range(beam, &range) else {
            return;
        };
        let ms = beam.segment_meterset();
        let cps = &beam.control_points;

        let g = self.grid;
        let (n_travel, n_bound) = if layout.travel_is_y {
            (g.ny, g.nx)
        } else {
            (g.nx, g.ny)
        };
        // Absorbs the MLCX/MLCY swap so the accumulation below has one shape.
        let idx = |travel: usize, bound: usize| -> usize {
            if layout.travel_is_y {
                travel * g.nx + bound
            } else {
                bound * g.nx + travel
            }
        };
        let travel_origin = if layout.travel_is_y {
            g.origin_mm[1]
        } else {
            g.origin_mm[0]
        };
        let bound_origin = if layout.travel_is_y {
            g.origin_mm[0]
        } else {
            g.origin_mm[1]
        };

        // Per-pixel travel coordinates, hoisted out of the leaf loop.
        let travel_mm: Vec<f32> = (0..n_travel)
            .map(|i| travel_origin + i as f32 * g.spacing_mm)
            .collect();

        // How much of each boundary-axis pixel each strip covers. Leaf
        // boundaries are fixed for the beam, so this is computed once — and it is
        // fractional rather than a centre test because leaf widths (2.5/5/10 mm)
        // do not divide the grid pitch, and centre-testing bands the result.
        //
        // Strips rather than leaf rows because with two staggered layers a single
        // pixel can straddle a boundary of one layer *and* a boundary of the
        // other; the layers multiply, so an additive per-layer accumulation over
        // leaf rows would be wrong. Boundary rows are the axis the accumulation
        // parallelises over, so the map is stored per row.
        let mut strips_by_row: Vec<Vec<(usize, f32)>> = vec![Vec::new(); n_bound];
        let mut covered = vec![0.0_f32; n_bound];
        for (si, strip) in layout.strips.iter().enumerate() {
            if strip.is_uncovered() {
                // No layer reaches this strip: it falls to the jaw-only remainder
                // below, exactly like a row outside the leaf stack.
                continue;
            }
            let (lo, hi) = (strip.b0.min(strip.b1), strip.b0.max(strip.b1));
            for (bi, cov) in covered.iter_mut().enumerate() {
                let c = pixel_overlap(
                    bound_origin + bi as f32 * g.spacing_mm,
                    g.spacing_mm,
                    lo,
                    hi,
                );
                if c > 1e-4 {
                    strips_by_row[bi].push((si, c));
                    *cov += c;
                }
            }
        }
        // Boundary rows the MLC does not fully span: there the jaws alone define
        // the field, so the uncovered remainder is open. Empty on the usual plan,
        // where the leaves cover every row inside the jaws.
        //
        // This is only meaningful where a jaw actually bounds the strip. Without
        // jaws on both axes its extent is undefined, and assuming "open" would
        // flood the whole margin of the grid with the full meterset.
        let jaw_only: Vec<f32> = covered
            .iter()
            .map(|&c| if c < 1.0 - 1e-3 { 1.0 - c } else { 0.0 })
            .collect();

        let tau = opts.leaf_transmission.clamp(0.0, 1.0);
        let tip = opts.leaf_tip_offset_mm;
        let half = g.spacing_mm * 0.5;

        // Per-segment inputs, gathered once. Jaws can move during a segment on
        // machines with dynamic jaws, so they are resolved per segment rather than
        // once for the beam — but they are usually static, so identical coverage
        // arrays are shared instead of recomputed.
        struct Seg<'a> {
            dm: f32,
            /// One entry per integrated layer, in `layout.layers` order:
            /// positions at both ends of the segment plus the bank-B offset
            /// (bank A then bank B, as DICOM writes them). `None` where a layer
            /// carries no positions at one of the two ends.
            layers: Vec<SegLayer<'a>>,
            cov: usize,
        }
        let mut cov_sets: Vec<(Vec<f32>, Vec<f32>, bool)> = Vec::new();
        let mut cov_keys: Vec<JawKey> = Vec::new();
        let mut segs: Vec<Seg> = Vec::new();
        for seg in first..last {
            let Some(&dm) = ms.per_segment.get(seg) else {
                continue;
            };
            if dm <= 0.0 {
                continue;
            }
            let (cp0, cp1) = (&cps[seg], &cps[seg + 1]);
            let layers: Vec<SegLayer<'_>> = layout
                .layers
                .iter()
                .map(|ll| {
                    let p0 = cp0.mlc_positions(ll.index)?;
                    let p1 = cp1.mlc_positions(ll.index)?;
                    // The bank-B offset is half the position vector, not the
                    // addressable pair count: a plan may carry more positions
                    // than its boundary list can index.
                    let half = (p0.len() / 2).min(p1.len() / 2);
                    (half > 0).then_some((p0, p1, half))
                })
                .collect();
            if layers.iter().all(|l| l.is_none()) {
                continue;
            }
            let key = self.jaw_key(beam, cp0, cp1, &layout, opts);
            let cov = match cov_keys.iter().position(|k| *k == key) {
                Some(i) => i,
                None => {
                    cov_keys.push(key);
                    cov_sets.push(self.jaw_coverage(key, opts, &travel_mm, n_bound, bound_origin));
                    cov_sets.len() - 1
                }
            };
            segs.push(Seg { dm, layers, cov });
        }
        if segs.is_empty() {
            return;
        }

        // Accumulate boundary-major (row = boundary index, column = travel index)
        // so that rows are contiguous and can be handed to separate threads. For
        // an X MLC that is already the storage layout; for a Y MLC it is the
        // transpose, folded back in below. One physics path either way.
        let mut buf = vec![0.0_f32; n_bound * n_travel];
        buf.par_chunks_mut(n_travel)
            .enumerate()
            .for_each(|(bi, row)| {
                let contributors = &strips_by_row[bi];
                let jaw_open = jaw_only[bi];
                if contributors.is_empty() && jaw_open <= 1e-3 {
                    return;
                }
                let mut tips = [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); MAX_LAYERS];
                for s in &segs {
                    let (cov_travel, cov_bound, jaw_bounded) = &cov_sets[s.cov];
                    let cb = cov_bound[bi];
                    if cb <= 1e-5 {
                        continue;
                    }
                    for &(si, strip_cov) in contributors {
                        let row_w = strip_cov * cb;
                        if row_w <= 1e-5 {
                            continue;
                        }

                        // The leaf pair each layer addresses over this strip. A
                        // layer that does not reach it is left out rather than
                        // treated as blocked: a row outside layer 2's stack is
                        // still bounded by layer 1 and the jaws.
                        let pair = &layout.strips[si].pair;
                        let mut n = 0;
                        let (mut u_lo, mut u_hi) = (f32::MAX, f32::MIN);
                        for (li, ll) in layout.layers.iter().enumerate() {
                            let (Some(k), Some((p0, p1, hb))) = (pair[ll.index], s.layers[li])
                            else {
                                continue;
                            };
                            if k + hb >= p0.len() || k + hb >= p1.len() {
                                continue;
                            }
                            let t = (p0[k] - tip, p1[k] - tip, p0[k + hb] + tip, p1[k + hb] + tip);
                            u_lo = u_lo.min(t.0.min(t.1));
                            u_hi = u_hi.max(t.2.max(t.3));
                            tips[n] = t;
                            n += 1;
                        }
                        if n == 0 {
                            continue;
                        }
                        let tips = &tips[..n];

                        // Split the transmission into a flat τⁿ floor — a point
                        // blocked by every layer sees each of them — plus the
                        // subset sum of `open_excess`. The floor is the only
                        // reason a closed pixel matters, so with transmission off
                        // (the default) everything outside the span the leaves
                        // sweep can be skipped entirely.
                        if tau > 0.0 {
                            let flat = s.dm * tau.powi(n as i32) * row_w;
                            for (ti, cell) in row.iter_mut().enumerate() {
                                *cell += flat * cov_travel[ti];
                            }
                        }

                        // The *union* of the layers' tip spans: outside it every
                        // layer blocks, so only the flat floor applies — but a
                        // point inside one layer's span and outside the other's
                        // still carries that layer's single-blocked term.
                        let (t0, t1) = span_indices(
                            u_lo - half,
                            u_hi + half,
                            travel_origin,
                            g.spacing_mm,
                            n_travel,
                        );
                        let w = s.dm * row_w;
                        for ti in t0..t1 {
                            let ct = cov_travel[ti];
                            if ct <= 1e-5 {
                                continue;
                            }
                            let u = travel_mm[ti];
                            let f = open_average(tips, tau, u - half, u + half);
                            if f > 1e-6 {
                                row[ti] += w * f * ct;
                            }
                        }
                    }

                    if *jaw_bounded && jaw_open > 1e-3 {
                        let flat = s.dm * jaw_open * cb;
                        for (ti, cell) in row.iter_mut().enumerate() {
                            *cell += flat * cov_travel[ti];
                        }
                    }
                }
            });

        for bi in 0..n_bound {
            let row = &buf[bi * n_travel..(bi + 1) * n_travel];
            for (ti, &v) in row.iter().enumerate() {
                if v != 0.0 {
                    self.data[idx(ti, bi)] += v;
                }
            }
        }
    }

    /// The jaw setting of one segment, used to share coverage arrays between the
    /// (usually many) segments that do not move the jaws.
    fn jaw_key(
        &self,
        beam: &RtPlanBeam,
        cp0: &super::rt_plan::RtControlPoint,
        cp1: &super::rt_plan::RtControlPoint,
        layout: &MlcLayout,
        opts: &FluenceOptions,
    ) -> JawKey {
        if !opts.apply_jaws {
            return (None, None);
        }
        // Intersected across the segment: a point is irradiated only while
        // unblocked at both ends, which is the conservative reading of a jaw that
        // moves mid-segment.
        let pick = |get: fn(&super::rt_plan::RtControlPoint) -> Option<[f32; 2]>| {
            let a = get(cp0).or_else(|| beam.control_points.iter().find_map(get));
            let b = get(cp1).or(a);
            match (a, b) {
                (Some(a), Some(b)) => Some([a[0].max(b[0]), a[1].min(b[1])]),
                _ => None,
            }
        };
        let (jx, jy) = (pick(|c| c.jaws_x_mm), pick(|c| c.jaws_y_mm));
        if layout.travel_is_y {
            (jy, jx)
        } else {
            (jx, jy)
        }
    }

    /// Per-axis jaw coverage fractions, and whether the jaws bound the field on
    /// both axes.
    ///
    /// Jaw edges are axis aligned in BLD, so coverage separates into an
    /// independent factor per axis and partially covered pixels come out
    /// analytically.
    fn jaw_coverage(
        &self,
        (j_travel, j_bound): JawKey,
        opts: &FluenceOptions,
        travel_mm: &[f32],
        n_bound: usize,
        bound_origin: f32,
    ) -> (Vec<f32>, Vec<f32>, bool) {
        let n_travel = travel_mm.len();
        if !opts.apply_jaws {
            return (vec![1.0; n_travel], vec![1.0; n_bound], false);
        }
        let s = self.grid.spacing_mm;
        (
            match j_travel {
                Some(j) => travel_mm
                    .iter()
                    .map(|&c| pixel_overlap(c, s, j[0], j[1]))
                    .collect(),
                None => vec![1.0; n_travel],
            },
            match j_bound {
                Some(j) => (0..n_bound)
                    .map(|i| pixel_overlap(bound_origin + i as f32 * s, s, j[0], j[1]))
                    .collect(),
                None => vec![1.0; n_bound],
            },
            j_travel.is_some() && j_bound.is_some(),
        )
    }
}

// ── Geometry helpers ─────────────────────────────────────────────────────────

/// The tip trajectory of one leaf pair across a segment: bank A start/end, then
/// bank B start/end, on the travel axis in BLD mm.
type Tips = (f32, f32, f32, f32);

/// One layer's leaf positions across a segment: the vectors at both ends plus
/// the bank-B offset (bank A then bank B, as DICOM writes them).
type SegLayer<'a> = Option<(&'a [f32], &'a [f32], usize)>;

/// Fraction of the meterset of a segment during which the point `u` on the
/// travel axis lies between the two leaf tips.
///
/// With both tips moving linearly in `t ∈ [0, 1]`, `a(t) < u` and `b(t) > u` are
/// each linear inequalities, so each cuts `[0, 1]` down to a half-interval. The
/// answer is the length of what survives both cuts — exact, and covering
/// step-and-shoot (stationary tips) and dynamic delivery in one expression.
pub fn open_fraction(a0: f32, a1: f32, b0: f32, b1: f32, u: f32) -> f32 {
    open_fraction_n(&[(a0, a1, b0, b1)], u)
}

/// Fraction of a segment's meterset during which `u` is open in *every* layer at
/// once — one [`Tips`] entry per layer.
///
/// The layers sit in series along the beam, so the open set is the intersection
/// of theirs. Each layer contributes two more linear inequalities, and an
/// intersection of intervals is still an interval: the closed form of
/// [`open_fraction`] generalises with no sub-stepping, and the body below is
/// literally its loop over one entry.
pub fn open_fraction_n(tips: &[Tips], u: f32) -> f32 {
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);

    for &(a0, a1, b0, b1) in tips {
        let da = a1 - a0;
        if da.abs() < MOVE_EPS {
            if a0 >= u {
                return 0.0;
            }
        } else {
            let t = (u - a0) / da;
            // Dividing by a negative flips the inequality, hence the branch.
            if da > 0.0 {
                hi = hi.min(t)
            } else {
                lo = lo.max(t)
            }
        }

        let db = b1 - b0;
        if db.abs() < MOVE_EPS {
            if b0 <= u {
                return 0.0;
            }
        } else {
            let t = (u - b0) / db;
            if db > 0.0 {
                lo = lo.max(t)
            } else {
                hi = hi.min(t)
            }
        }

        if hi <= lo {
            return 0.0;
        }
    }

    (hi - lo).max(0.0)
}

/// Meterset-weighted transmission at `u`, *excluding* the flat `τⁿ` floor.
///
/// A point is attenuated by each layer that blocks it, so the transmission at
/// meterset parameter `t` is `Π_l (τ + (1−τ)·[u open in layer l])`. Expanding
/// that product and integrating over `t` gives a sum over subsets `S` of the
/// layers,
///
/// ```text
/// Σ_S  τ^(n−|S|) · (1−τ)^|S| · |∩_{l ∈ S} I_l|
/// ```
///
/// and each intersection measure is exactly [`open_fraction_n`] over the layers
/// of `S`. The `S = ∅` term is the constant `τⁿ`; the caller hoists it out and
/// applies it flat across the row, which is what makes the common `τ = 0` case
/// cost nothing extra — there only the all-layers term survives.
///
/// For one layer this collapses to `(1−τ)·f`, i.e. today's `f + τ(1−f)` once the
/// floor is added back.
fn open_excess(tips: &[Tips], tau: f32, u: f32) -> f32 {
    let n = tips.len();
    if tau <= 0.0 || n == 0 {
        // Every subset but the full one carries a factor of τ.
        return open_fraction_n(tips, u);
    }

    let mut acc = 0.0_f32;
    let mut sub = [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); MAX_LAYERS];
    for mask in 1_u32..(1 << n) {
        let mut m = 0;
        for (l, t) in tips.iter().enumerate() {
            if mask & (1 << l) != 0 {
                sub[m] = *t;
                m += 1;
            }
        }
        let f = open_fraction_n(&sub[..m], u);
        if f > 0.0 {
            acc += tau.powi((n - m) as i32) * (1.0 - tau).powi(m as i32) * f;
        }
    }
    acc
}

/// Mean of [`open_excess`] over the travel extent of one pixel — the pixel's
/// true share of the segment, rather than the value at its centre.
///
/// Sampling the centre only would cost half a pixel at every aperture edge,
/// because a stationary leaf tip puts a step discontinuity in the middle of the
/// edge pixel. That is about 1 % on a wide field but 20 % on a 5 mm gap, which is
/// precisely where the small-aperture behaviour of a plan is being judged.
///
/// The integrand is piecewise linear in `u`, and its breakpoints are exactly the
/// leaf tip positions — four per layer, each being where one tip's trajectory
/// endpoint passes `u`. So splitting the pixel at whichever of them falls inside
/// and applying the midpoint rule to each piece is exact — midpoints rather than
/// endpoints so that a step landing on a split point is not straddled.
fn open_average(tips: &[Tips], tau: f32, u_lo: f32, u_hi: f32) -> f32 {
    let width = u_hi - u_lo;
    if width <= 0.0 {
        return open_excess(tips, tau, u_lo);
    }

    // Breakpoints strictly inside the pixel, insertion-sorted in place.
    let mut cuts = [0.0_f32; 4 * MAX_LAYERS];
    let mut n = 0;
    for &(a0, a1, b0, b1) in tips {
        for c in [a0, a1, b0, b1] {
            if c <= u_lo || c >= u_hi {
                continue;
            }
            let mut i = n;
            while i > 0 && cuts[i - 1] > c {
                cuts[i] = cuts[i - 1];
                i -= 1;
            }
            cuts[i] = c;
            n += 1;
        }
    }

    let mut acc = 0.0;
    let mut prev = u_lo;
    for &c in &cuts[..n] {
        acc += open_excess(tips, tau, (prev + c) * 0.5) * (c - prev);
        prev = c;
    }
    acc += open_excess(tips, tau, (prev + u_hi) * 0.5) * (u_hi - prev);
    acc / width
}

/// Half-open travel-index range whose pixels can overlap `[lo, hi]`.
///
/// Outside the span the leaves sweep, the open fraction is identically zero, so
/// narrowing to it skips most of a wide grid — the reason a full arc is tens of
/// milliseconds rather than hundreds.
fn span_indices(lo: f32, hi: f32, origin: f32, spacing: f32, n: usize) -> (usize, usize) {
    if !(lo.is_finite() && hi.is_finite()) || hi < lo {
        return (0, 0);
    }
    let first = ((lo - origin) / spacing).floor();
    let last = ((hi - origin) / spacing).ceil();
    let t0 = first.max(0.0).min(n as f32) as usize;
    let t1 = (last.max(0.0).min(n as f32) as usize + 1).min(n);
    (t0, t1.max(t0))
}

/// Fraction of the pixel centred at `center` with width `width` that falls
/// inside `[lo, hi]`.
fn pixel_overlap(center: f32, width: f32, lo: f32, hi: f32) -> f32 {
    let h = width * 0.5;
    let a = (center - h).max(lo);
    let b = (center + h).min(hi);
    ((b - a) / width).clamp(0.0, 1.0)
}

/// Resolves the MLC device geometry, or `None` when the beam has no usable MLC.
///
/// Layers whose leaves do not travel along the axis of the primary one are left
/// out: the integration separates into a travel and a boundary axis, which such
/// a layer does not share. That is flagged rather than quietly approximated —
/// see [`FluenceMap::non_coaxial_layers`].
fn layout(beam: &RtPlanBeam, opts: &FluenceOptions) -> Option<MlcLayout> {
    let mlc = beam.mlc.as_ref()?;
    if mlc.layers.is_empty() {
        return None;
    }
    let coaxial = mlc.is_coaxial();
    let mut n = if coaxial { mlc.layers.len() } else { 1 };
    if n > MAX_LAYERS {
        log::warn!(
            "[fluence] beam '{}': {n} stacked MLC layers; integrating the first {MAX_LAYERS}",
            beam.name
        );
        n = MAX_LAYERS;
    }

    // Zero pairs for a layer left out, so `strips` neither cuts on its
    // boundaries nor addresses it.
    let mut pairs = vec![0_usize; mlc.layers.len()];
    for (l, slot) in pairs.iter_mut().enumerate().take(n) {
        if opts.only_layer.is_some_and(|k| k != l) {
            continue;
        }
        let max_pairs = beam
            .control_points
            .iter()
            .filter_map(|cp| cp.mlc_positions(l))
            .map(|p| p.len() / 2)
            .max()
            .unwrap_or(0);
        *slot = max_pairs.min(mlc.layers[l].leaf_boundaries_mm.len().saturating_sub(1));
    }

    let strips = mlc.strips(&pairs);
    if strips.is_empty() {
        return None;
    }
    let layers: Vec<LayerLayout> = pairs
        .iter()
        .enumerate()
        .filter(|&(_, &p)| p > 0)
        .map(|(index, _)| LayerLayout { index })
        .collect();
    if layers.is_empty() {
        return None;
    }

    Some(MlcLayout {
        travel_is_y: mlc.layers[layers[0].index].travel_is_y(),
        layers,
        strips,
        non_coaxial: !coaxial,
    })
}

/// Clamps a control-point range to the beam, returning `None` when it spans no
/// segment at all.
fn clamp_range(beam: &RtPlanBeam, range: &RangeInclusive<usize>) -> Option<(usize, usize)> {
    let n = beam.control_points.len();
    if n < 2 {
        return None;
    }
    let first = (*range.start()).min(n - 1);
    let last = (*range.end()).min(n - 1);
    (first < last).then_some((first, last))
}

/// The lattice implied by a beam: the union of the jaw extent, the leaf-travel
/// extent and the leaf-boundary span, padded and rounded outward.
fn derive_grid(
    beam: &RtPlanBeam,
    layout: &MlcLayout,
    first: usize,
    last: usize,
    opts: &FluenceOptions,
) -> Option<FluenceGrid> {
    let s = opts.spacing_mm;
    if !(s.is_finite() && s > 0.0) {
        return None;
    }
    let cps = &beam.control_points[first..=last];

    // Travel axis: as far as any leaf tip reaches, plus the jaw span — the jaws
    // matter because rows the MLC does not span are jaw-only field.
    let mut t_lo = f32::MAX;
    let mut t_hi = f32::MIN;
    for cp in cps {
        for ll in &layout.layers {
            let Some(p) = cp.mlc_positions(ll.index) else {
                continue;
            };
            for &v in p {
                if v.is_finite() {
                    t_lo = t_lo.min(v);
                    t_hi = t_hi.max(v);
                }
            }
        }
    }
    // The boundary extent is the union of the layers' boundary spans, which the
    // strips already carry: strip 0 starts at the lowest boundary of any layer
    // and the last one ends at the highest.
    let (first_strip, last_strip) = (layout.strips.first()?, layout.strips.last()?);
    let mut b_lo = first_strip.b0.min(first_strip.b1);
    let mut b_hi = last_strip.b0.max(last_strip.b1);

    for cp in cps {
        let (jt, jb) = if layout.travel_is_y {
            (cp.jaws_y_mm, cp.jaws_x_mm)
        } else {
            (cp.jaws_x_mm, cp.jaws_y_mm)
        };
        if let Some(j) = jt {
            t_lo = t_lo.min(j[0]);
            t_hi = t_hi.max(j[1]);
        }
        if let Some(j) = jb {
            b_lo = b_lo.min(j[0]);
            b_hi = b_hi.max(j[1]);
        }
    }
    // A fully closed beam has every leaf at the same position, so the travel
    // extent collapses to a point. That is a valid (empty) field, not a failure —
    // the padding below gives it a grid to be zero on.
    if !(t_lo.is_finite() && t_hi.is_finite() && t_hi >= t_lo) {
        return None;
    }

    let axis = |lo: f32, hi: f32| -> (f32, usize) {
        let lo = ((lo - PAD_MM) / s).floor() * s;
        let hi = ((hi + PAD_MM) / s).ceil() * s;
        let n = (((hi - lo) / s).round() as usize + 1).clamp(1, MAX_AXIS);
        (lo, n)
    };
    let (t0, n_t) = axis(t_lo, t_hi);
    let (b0, n_b) = axis(b_lo, b_hi);

    Some(if layout.travel_is_y {
        FluenceGrid {
            origin_mm: [b0, t0],
            spacing_mm: s,
            nx: n_b,
            ny: n_t,
        }
    } else {
        FluenceGrid {
            origin_mm: [t0, b0],
            spacing_mm: s,
            nx: n_t,
            ny: n_b,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::rt_plan::{MlcEncoding, RtControlPoint, RtMlcDefinition, RtMlcLayer};

    /// Leaf boundaries for `pairs` leaves of `width` mm, centred on zero.
    fn boundaries(pairs: usize, width: f32) -> Vec<f32> {
        let half = pairs as f32 * width * 0.5;
        (0..=pairs).map(|i| -half + i as f32 * width).collect()
    }

    /// A control point with one layer's leaf positions.
    fn cp(positions: Vec<f32>, weight: f32) -> RtControlPoint {
        cp_layers(vec![Some(positions)], weight)
    }

    /// A control point with one position vector per MLC layer.
    fn cp_layers(positions: Vec<Option<Vec<f32>>>, weight: f32) -> RtControlPoint {
        RtControlPoint {
            index: 0,
            gantry_angle_deg: 0.0,
            gantry_rotation_direction: "NONE".to_owned(),
            collimator_angle_deg: 0.0,
            patient_support_angle_deg: 0.0,
            isocenter_mm: Some([0.0; 3]),
            jaws_x_mm: None,
            jaws_y_mm: None,
            mlc_leaf_positions_mm: positions,
            cumulative_meterset_weight: Some(weight),
            cumulative_dose_ref_coeff: None,
        }
    }

    /// One leaf bank of `pairs` leaves `width` mm wide, its stack shifted by
    /// `offset` mm along the boundary axis — the half-leaf stagger of a stacked
    /// MLC is `width / 2`.
    fn layer(device: &str, pairs: usize, width: f32, offset: f32) -> RtMlcLayer {
        RtMlcLayer {
            label: device.trim_start_matches("MLC").to_owned(),
            device_type: device.to_owned(),
            leaf_boundaries_mm: boundaries(pairs, width)
                .into_iter()
                .map(|b| b + offset)
                .collect(),
            travel_angle_deg: if device.to_ascii_uppercase().starts_with("MLCY") {
                90.0
            } else {
                0.0
            },
            proximal_distance_mm: None,
        }
    }

    /// A beam with `pairs` leaves of `width` mm and the given control points.
    fn beam(device: &str, pairs: usize, width: f32, cps: Vec<RtControlPoint>) -> RtPlanBeam {
        beam_with(
            RtMlcDefinition {
                layers: vec![layer(device, pairs, width, 0.0)],
                encoding: MlcEncoding::Enumerated,
            },
            cps,
        )
    }

    fn beam_with(mlc: RtMlcDefinition, cps: Vec<RtControlPoint>) -> RtPlanBeam {
        let final_w = cps.last().and_then(|c| c.cumulative_meterset_weight);
        RtPlanBeam {
            number: 1,
            name: "t".to_owned(),
            description: String::new(),
            treatment_machine_name: String::new(),
            source_axis_distance_mm: Some(1000.0),
            beam_type: String::new(),
            treatment_delivery_type: "TREATMENT".to_owned(),
            mlc: Some(mlc),
            control_points: cps,
            final_cumulative_meterset_weight: final_w,
            beam_meterset: Some(100.0),
            primary_dosimeter_unit: Some(crate::model::DosimeterUnit::Mu),
            beam_dose_gy: Some(2.0),
            fractions: Some(25),
            patient_position: None,
        }
    }

    /// A stacked dual-layer MLC: two banks of `pairs` leaves `width` mm wide,
    /// the second offset by `stagger` mm along the boundary axis.
    fn dual(pairs: usize, width: f32, stagger: f32) -> RtMlcDefinition {
        RtMlcDefinition {
            layers: vec![
                layer("MLCX1", pairs, width, 0.0),
                layer("MLCX2", pairs, width, stagger),
            ],
            encoding: MlcEncoding::VendorLayered,
        }
    }

    /// A bank pair: `pairs` A positions then `pairs` B positions.
    fn aperture(pairs: usize, a: f32, b: f32) -> Vec<f32> {
        let mut v = vec![a; pairs];
        v.extend(std::iter::repeat_n(b, pairs));
        v
    }

    fn full(beam: &RtPlanBeam, opts: &FluenceOptions) -> FluenceMap {
        compute_fluence(beam, 0..=beam.control_points.len() - 1, opts).expect("map")
    }

    // ── Static fields ────────────────────────────────────────────────────────

    #[test]
    fn a_static_open_field_delivers_the_beam_meterset() {
        // 10 leaves of 5 mm → a 50 mm boundary span; leaves open to ±40 mm.
        let b = beam(
            "MLCX",
            10,
            5.0,
            vec![
                cp(aperture(10, -40.0, 40.0), 0.0),
                cp(aperture(10, -40.0, 40.0), 1.0),
            ],
        );
        let m = full(&b, &FluenceOptions::default());

        assert_eq!(m.unit, MetersetUnit::MU);
        // Inside the aperture every point sees the whole beam.
        assert!((m.sample_mm(0.0, 0.0).unwrap() - 100.0).abs() < 0.01);
        assert!((m.sample_mm(-30.0, -20.0).unwrap() - 100.0).abs() < 0.01);
        // Outside the leaf tips, nothing.
        assert!(m.sample_mm(45.0, 0.0).unwrap() < 0.01);
        // Beyond the 50 mm leaf stack, nothing: no jaw bounds that strip, so it
        // must not be treated as open field.
        assert!(m.sample_mm(0.0, 30.0).unwrap() < 0.01);

        // The integral must equal MU × area, which is the real check that the
        // fractional leaf-boundary coverage does not lose or invent meterset.
        let s = m.stats();
        assert!(
            (s.integral - 100.0 * 80.0 * 50.0).abs() / (100.0 * 80.0 * 50.0) < 1e-3,
            "{s:?}"
        );
        assert!((s.equivalent_area_mm2 - 80.0 * 50.0).abs() / (80.0 * 50.0) < 1e-3);
    }

    #[test]
    fn a_leaf_width_that_does_not_divide_the_pitch_still_integrates_exactly() {
        // 2.5 mm leaves on a 1 mm grid: every leaf boundary falls mid-pixel.
        let b = beam(
            "MLCX",
            8,
            2.5,
            vec![
                cp(aperture(8, -30.0, 30.0), 0.0),
                cp(aperture(8, -30.0, 30.0), 1.0),
            ],
        );
        let m = full(&b, &FluenceOptions::default());
        let expect = 100.0 * 60.0 * 20.0; // MU × 60 mm travel × 8 × 2.5 mm
        let got = m.stats().integral;
        assert!((got - expect).abs() / expect < 1e-3, "{got} vs {expect}");
    }

    #[test]
    fn a_narrow_gap_keeps_its_width_on_a_coarser_grid() {
        // A 5 mm gap sampled on a 1 mm grid. Reading pixel centres would drop
        // half a pixel at each edge and report 4 mm — a 20 % error on exactly the
        // small apertures that make a plan hard to deliver.
        let pairs = 10;
        for (gap, offset) in [(5.0, 0.0), (5.0, 0.5), (2.0, 0.3), (11.0, -0.25)] {
            let (a, b) = (offset - gap / 2.0, offset + gap / 2.0);
            let bm = beam(
                "MLCX",
                pairs,
                5.0,
                vec![
                    cp(aperture(pairs, a, b), 0.0),
                    cp(aperture(pairs, a, b), 1.0),
                ],
            );
            let m = full(&bm, &FluenceOptions::default());
            // Integral / (MU × leaf-stack height) recovers the gap width.
            let width = m.stats().integral / (100.0 * pairs as f32 * 5.0);
            assert!(
                (width - gap).abs() < 0.02,
                "gap {gap} at offset {offset}: measured {width}"
            );
        }
    }

    #[test]
    fn closed_leaves_pass_nothing_and_transmit_when_asked() {
        let b = beam(
            "MLCX",
            10,
            5.0,
            vec![
                cp(aperture(10, 0.0, 0.0), 0.0),
                cp(aperture(10, 0.0, 0.0), 1.0),
            ],
        );
        let m = full(&b, &FluenceOptions::default());
        assert!(m.max() < 1e-4, "{}", m.max());

        let opts = FluenceOptions {
            leaf_transmission: 0.02,
            ..Default::default()
        };
        let m = full(&b, &opts);
        assert!(
            (m.sample_mm(0.0, 0.0).unwrap() - 2.0).abs() < 0.01,
            "{:?}",
            m.max()
        );
    }

    // ── Dynamic delivery ─────────────────────────────────────────────────────

    #[test]
    fn a_sliding_window_gives_a_flat_interior() {
        // Both banks sweep -50 → +50 with bank B leading by 10 mm. Analytically
        // every interior point is open for exactly 10 % of the meterset, so the
        // fluence is flat — the case the trapezoidal rule gets badly wrong.
        let pairs = 10;
        let b = beam(
            "MLCX",
            pairs,
            5.0,
            vec![
                cp(aperture(pairs, -50.0, -40.0), 0.0),
                cp(aperture(pairs, 50.0, 60.0), 1.0),
            ],
        );
        let m = full(&b, &FluenceOptions::default());
        for u in [-20.0, -5.0, 0.0, 15.0, 30.0] {
            let v = m.sample_mm(u, 0.0).unwrap();
            assert!((v - 10.0).abs() < 0.2, "at u={u}: {v} (want 10)");
        }
        // The trapezoid answer would put ~50 MU at each end and ~0 in between;
        // assert we are nowhere near that.
        assert!(m.max() < 15.0, "max {} suggests endpoint banding", m.max());
    }

    #[test]
    fn analytic_integration_matches_brute_force_substepping() {
        // A dynamic segment with every bank/leaf moving differently, compared
        // against naive sub-stepping of the same motion.
        let pairs = 6;
        let mut p0 = Vec::new();
        let mut p1 = Vec::new();
        for k in 0..pairs {
            p0.push(-40.0 + k as f32 * 3.0);
            p1.push(-10.0 + k as f32 * 1.5);
        }
        for k in 0..pairs {
            p0.push(-20.0 + k as f32 * 2.0);
            p1.push(35.0 - k as f32 * 2.5);
        }
        let b = beam(
            "MLCX",
            pairs,
            5.0,
            vec![cp(p0.clone(), 0.0), cp(p1.clone(), 1.0)],
        );
        let opts = FluenceOptions::default();
        let m = full(&b, &opts);

        // Brute force: 400 static sub-apertures, each carrying 1/400 of the MU.
        const N: usize = 400;
        let sub: Vec<RtControlPoint> = (0..=N)
            .map(|i| {
                let t = i as f32 / N as f32;
                let pos: Vec<f32> = p0
                    .iter()
                    .zip(&p1)
                    .flat_map(|(&a, &c)| {
                        let v = a + (c - a) * t;
                        [v]
                    })
                    .collect();
                cp(pos, t)
            })
            .collect();
        let mut bf = beam("MLCX", pairs, 5.0, sub);
        bf.beam_meterset = Some(100.0);
        // Each sub-segment holds the aperture of its start point, so the two
        // agree only if the analytic form really is the meterset-average.
        let bf_map = {
            let mut acc = empty_map(
                &bf,
                0..=bf.control_points.len() - 1,
                &FluenceOptions {
                    grid: Some(m.grid),
                    ..opts
                },
            )
            .unwrap();
            acc.accumulate(
                &bf,
                0..=bf.control_points.len() - 1,
                &FluenceOptions {
                    grid: Some(m.grid),
                    ..opts
                },
            );
            acc
        };

        let peak = m.max().max(bf_map.max());
        let mut worst = 0.0_f32;
        for (a, c) in m.data.iter().zip(&bf_map.data) {
            worst = worst.max((a - c).abs());
        }
        assert!(
            worst / peak < 0.01,
            "worst deviation {worst} of peak {peak}"
        );
    }

    #[test]
    fn step_and_shoot_sums_its_segments() {
        // Two weighted segments with disjoint apertures: 30 MU through the left
        // half, 70 MU through the right. Each region must carry exactly its own.
        let pairs = 10;
        let b = beam(
            "MLCX",
            pairs,
            5.0,
            vec![
                cp(aperture(pairs, -40.0, -10.0), 0.0),
                cp(aperture(pairs, -40.0, -10.0), 0.3),
                cp(aperture(pairs, 10.0, 40.0), 0.3),
                cp(aperture(pairs, 10.0, 40.0), 1.0),
            ],
        );
        let m = full(&b, &FluenceOptions::default());
        assert!(
            (m.sample_mm(-25.0, 0.0).unwrap() - 30.0).abs() < 0.1,
            "{m:?}"
        );
        assert!((m.sample_mm(25.0, 0.0).unwrap() - 70.0).abs() < 0.1);
        // The gap between the two apertures gets nothing.
        assert!(m.sample_mm(0.0, 0.0).unwrap() < 0.1);
    }

    // ── Jaws ─────────────────────────────────────────────────────────────────

    #[test]
    fn jaws_clip_the_field_with_fractional_edge_pixels() {
        let pairs = 10;
        let mut cps = vec![
            cp(aperture(pairs, -40.0, 40.0), 0.0),
            cp(aperture(pairs, -40.0, 40.0), 1.0),
        ];
        // A jaw edge deliberately placed mid-pixel on a 1 mm grid.
        for c in &mut cps {
            c.jaws_x_mm = Some([-20.5, 20.5]);
            c.jaws_y_mm = Some([-12.5, 12.5]);
        }
        let b = beam("MLCX", pairs, 5.0, cps);
        let m = full(&b, &FluenceOptions::default());

        assert!((m.sample_mm(0.0, 0.0).unwrap() - 100.0).abs() < 0.01);
        assert!(m.sample_mm(30.0, 0.0).unwrap() < 0.01, "outside the X jaws");
        assert!(m.sample_mm(0.0, 20.0).unwrap() < 0.01, "outside the Y jaws");

        let s = m.stats();
        let expect = 100.0 * 41.0 * 25.0;
        assert!((s.integral - expect).abs() / expect < 2e-3, "{s:?}");

        // Turning the jaws off must widen the field back to the leaf extent.
        let open = full(
            &b,
            &FluenceOptions {
                apply_jaws: false,
                ..Default::default()
            },
        );
        assert!(open.stats().integral > s.integral * 3.0);
    }

    #[test]
    fn rows_the_mlc_does_not_span_are_jaw_only_field() {
        // Y jaws open wider than the 50 mm leaf stack: the strip beyond the
        // leaves is bounded by the jaws alone and must still receive meterset.
        let pairs = 10;
        let mut cps = vec![
            cp(aperture(pairs, -40.0, 40.0), 0.0),
            cp(aperture(pairs, -40.0, 40.0), 1.0),
        ];
        for c in &mut cps {
            c.jaws_x_mm = Some([-40.0, 40.0]);
            c.jaws_y_mm = Some([-40.0, 40.0]);
        }
        let b = beam("MLCX", pairs, 5.0, cps);
        let m = full(&b, &FluenceOptions::default());
        assert!(
            (m.sample_mm(0.0, 32.0).unwrap() - 100.0).abs() < 0.5,
            "jaw-only strip: {:?}",
            m.sample_mm(0.0, 32.0)
        );
    }

    // ── Orientation ──────────────────────────────────────────────────────────

    #[test]
    fn mlcy_is_the_transpose_of_mlcx() {
        let pairs = 10;
        let cps = || {
            vec![
                cp(aperture(pairs, -40.0, 20.0), 0.0),
                cp(aperture(pairs, -20.0, 40.0), 1.0),
            ]
        };
        let x = full(&beam("MLCX", pairs, 5.0, cps()), &FluenceOptions::default());
        let y = full(&beam("MLCY", pairs, 5.0, cps()), &FluenceOptions::default());

        assert_eq!(x.grid.nx, y.grid.ny);
        assert_eq!(x.grid.ny, y.grid.nx);
        for (u, v) in [(0.0, 0.0), (-15.0, 10.0), (25.0, -20.0), (10.0, 20.0)] {
            let a = x.sample_mm(u, v).unwrap();
            let b = y.sample_mm(v, u).unwrap();
            assert!((a - b).abs() < 0.01, "at ({u},{v}): {a} vs {b}");
        }
    }

    // ── Ranges and accumulation ──────────────────────────────────────────────

    #[test]
    fn a_prefix_accumulated_stepwise_equals_one_shot() {
        // The UI extends a map segment by segment while the user scrolls; that
        // must land on exactly the same numbers as computing the range at once.
        let pairs = 8;
        let cps: Vec<RtControlPoint> = (0..=10)
            .map(|i| {
                let t = i as f32 / 10.0;
                cp(aperture(pairs, -40.0 + t * 30.0, -10.0 + t * 45.0), t)
            })
            .collect();
        let b = beam("MLCX", pairs, 5.0, cps);
        let opts = FluenceOptions::default();

        let one_shot = compute_fluence(&b, 0..=6, &opts).unwrap();
        // Force the same lattice, as the UI does when it extends a cached prefix.
        let forced = FluenceOptions {
            grid: Some(one_shot.grid),
            ..opts
        };
        let mut step = empty_map(&b, 0..=10, &forced).unwrap();
        for s in 0..6 {
            step.accumulate(&b, s..=s + 1, &forced);
        }

        assert_eq!(one_shot.grid, step.grid);
        for (a, c) in one_shot.data.iter().zip(&step.data) {
            assert!((a - c).abs() < 1e-3, "{a} vs {c}");
        }
    }

    #[test]
    fn a_single_control_point_has_no_segment() {
        let b = beam("MLCX", 10, 5.0, vec![cp(aperture(10, -10.0, 10.0), 1.0)]);
        assert!(compute_fluence(&b, 0..=0, &FluenceOptions::default()).is_none());
    }

    #[test]
    fn a_beam_without_an_mlc_yields_nothing() {
        let mut b = beam(
            "MLCX",
            10,
            5.0,
            vec![
                cp(aperture(10, -10.0, 10.0), 0.0),
                cp(aperture(10, -10.0, 10.0), 1.0),
            ],
        );
        b.mlc = None;
        assert!(compute_fluence(&b, 0..=1, &FluenceOptions::default()).is_none());
    }

    #[test]
    fn without_beam_meterset_the_map_is_relative_and_sums_to_one() {
        let pairs = 10;
        let mut b = beam(
            "MLCX",
            pairs,
            5.0,
            vec![
                cp(aperture(pairs, -40.0, 40.0), 0.0),
                cp(aperture(pairs, -40.0, 40.0), 1.0),
            ],
        );
        b.beam_meterset = None;
        let m = full(&b, &FluenceOptions::default());
        assert_eq!(m.unit, MetersetUnit::FractionOfBeam);
        assert!((m.max() - 1.0).abs() < 0.01, "{}", m.max());
    }

    #[test]
    fn uniform_weighting_is_reported_through_to_the_map() {
        let pairs = 10;
        let mut b = beam(
            "MLCX",
            pairs,
            5.0,
            vec![
                cp(aperture(pairs, -40.0, 40.0), 0.0),
                cp(aperture(pairs, -40.0, 40.0), 1.0),
            ],
        );
        for c in &mut b.control_points {
            c.cumulative_meterset_weight = None;
        }
        b.final_cumulative_meterset_weight = None;
        let m = full(&b, &FluenceOptions::default());
        assert_eq!(m.source, MetersetSource::Uniform);
        // A uniform share still delivers the whole beam.
        assert!((m.max() - 100.0).abs() < 0.01);
    }

    #[test]
    fn a_varying_collimator_is_flagged() {
        let pairs = 10;
        let mut b = beam(
            "MLCX",
            pairs,
            5.0,
            vec![
                cp(aperture(pairs, -40.0, 40.0), 0.0),
                cp(aperture(pairs, -40.0, 40.0), 1.0),
            ],
        );
        b.control_points[1].collimator_angle_deg = 30.0;
        assert!(full(&b, &FluenceOptions::default()).collimator_varies);

        b.control_points[1].collimator_angle_deg = 0.0;
        assert!(!full(&b, &FluenceOptions::default()).collimator_varies);
    }

    // ── Stacked dual-layer MLC ───────────────────────────────────────────────

    /// The two layers of a stacked MLC sit in series along the beam, so a point
    /// is irradiated only while open in both. Every test below is a consequence
    /// of that one sentence.

    #[test]
    fn two_identical_layers_are_one_layer() {
        // Stacking a layer on an exact copy of itself must change nothing: the
        // intersection of a set with itself is the set.
        let pairs = 10;
        let single = beam(
            "MLCX",
            pairs,
            10.0,
            vec![
                cp(aperture(pairs, -40.0, 20.0), 0.0),
                cp(aperture(pairs, -20.0, 40.0), 1.0),
            ],
        );
        let dual_beam = beam_with(
            dual(pairs, 10.0, 0.0),
            vec![
                cp_layers(
                    vec![
                        Some(aperture(pairs, -40.0, 20.0)),
                        Some(aperture(pairs, -40.0, 20.0)),
                    ],
                    0.0,
                ),
                cp_layers(
                    vec![
                        Some(aperture(pairs, -20.0, 40.0)),
                        Some(aperture(pairs, -20.0, 40.0)),
                    ],
                    1.0,
                ),
            ],
        );

        let a = full(&single, &FluenceOptions::default());
        let b = full(&dual_beam, &FluenceOptions::default());
        assert_eq!(a.grid, b.grid);
        let peak = a.max().max(1e-6);
        for (x, y) in a.data.iter().zip(&b.data) {
            assert!((x - y).abs() / peak < 1e-4, "{x} vs {y}");
        }
    }

    #[test]
    fn a_second_layer_parked_wide_open_is_a_no_op() {
        let pairs = 10;
        let single = beam(
            "MLCX",
            pairs,
            10.0,
            vec![
                cp(aperture(pairs, -30.0, 10.0), 0.0),
                cp(aperture(pairs, -10.0, 30.0), 1.0),
            ],
        );
        let a = full(&single, &FluenceOptions::default());

        let dual_beam = beam_with(
            dual(pairs, 10.0, 0.0),
            vec![
                cp_layers(
                    vec![
                        Some(aperture(pairs, -30.0, 10.0)),
                        Some(aperture(pairs, -60.0, 60.0)),
                    ],
                    0.0,
                ),
                cp_layers(
                    vec![
                        Some(aperture(pairs, -10.0, 30.0)),
                        Some(aperture(pairs, -60.0, 60.0)),
                    ],
                    1.0,
                ),
            ],
        );
        // The open layer widens the derived travel extent, so force the single
        // layer's lattice to compare pixel for pixel.
        let b = compute_fluence(
            &dual_beam,
            0..=1,
            &FluenceOptions {
                grid: Some(a.grid),
                ..Default::default()
            },
        )
        .expect("map");

        let peak = a.max().max(1e-6);
        for (x, y) in a.data.iter().zip(&b.data) {
            assert!((x - y).abs() / peak < 1e-4, "{x} vs {y}");
        }
    }

    #[test]
    fn the_stacked_map_never_exceeds_either_layer_alone() {
        // The aperture is an intersection, so it can only ever be smaller than
        // each layer's own. Checked over pseudo-random apertures rather than one
        // hand-picked case, since the property must hold for all of them.
        let pairs = 8;
        let mut seed = 0x1234_5678_u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };

        for _ in 0..8 {
            let mut p1 = Vec::new();
            let mut p2 = Vec::new();
            for _ in 0..pairs {
                p1.push(-40.0 + next() * 30.0);
                p2.push(-40.0 + next() * 30.0);
            }
            for _ in 0..pairs {
                p1.push(10.0 + next() * 30.0);
                p2.push(10.0 + next() * 30.0);
            }

            let one = beam(
                "MLCX",
                pairs,
                10.0,
                vec![cp(p1.clone(), 0.0), cp(p1.clone(), 1.0)],
            );
            let map1 = full(&one, &FluenceOptions::default());
            let forced = FluenceOptions {
                grid: Some(map1.grid),
                ..Default::default()
            };
            let two = beam_with(
                dual(pairs, 10.0, 0.0),
                vec![
                    cp_layers(vec![Some(p2.clone()), Some(p2.clone())], 0.0),
                    cp_layers(vec![Some(p2.clone()), Some(p2.clone())], 1.0),
                ],
            );
            let map2 = compute_fluence(&two, 0..=1, &forced).expect("map");
            let both = beam_with(
                dual(pairs, 10.0, 0.0),
                vec![
                    cp_layers(vec![Some(p1.clone()), Some(p2.clone())], 0.0),
                    cp_layers(vec![Some(p1.clone()), Some(p2.clone())], 1.0),
                ],
            );
            let map_dual = compute_fluence(&both, 0..=1, &forced).expect("map");

            for ((d, a), b) in map_dual.data.iter().zip(&map1.data).zip(&map2.data) {
                assert!(*d <= a.min(*b) + 0.05, "dual {d} exceeds min({a}, {b})");
            }
        }
    }

    #[test]
    fn the_half_leaf_stagger_addresses_the_offset_grid() {
        // 10 mm leaves, layer 2 offset by half a leaf: closing one leaf of layer
        // 2 must block *its* 10 mm band, not the band of the layer-1 leaf that
        // overlaps it. Reading the second layer against the first one's
        // boundaries — the pre-plan-28 bug — shifts the closed band by 5 mm.
        let pairs = 10;
        // Layer 1 rows are [-50,-40) … [40,50); layer 2's are shifted by +5.
        let mut layer2 = aperture(pairs, -40.0, 40.0);
        // Layer 2 leaf 6 spans y ∈ [5, 15]; park it closed.
        layer2[5] = 0.0;
        layer2[5 + pairs] = 0.0;

        let b = beam_with(
            dual(pairs, 10.0, 5.0),
            vec![
                cp_layers(
                    vec![Some(aperture(pairs, -40.0, 40.0)), Some(layer2.clone())],
                    0.0,
                ),
                cp_layers(vec![Some(aperture(pairs, -40.0, 40.0)), Some(layer2)], 1.0),
            ],
        );
        let m = full(&b, &FluenceOptions::default());

        for y in [6.0_f32, 10.0, 14.0] {
            let v = m.sample_mm(0.0, y).unwrap();
            assert!(
                v < 0.5,
                "y={y} is inside layer 2's closed leaf but reads {v}"
            );
        }
        for y in [2.0_f32, 18.0] {
            let v = m.sample_mm(0.0, y).unwrap();
            assert!(
                (v - 100.0).abs() < 0.5,
                "y={y} is outside layer 2's closed leaf but reads {v}"
            );
        }
    }

    #[test]
    fn transmission_composes_across_layers() {
        // Open in both → 1, blocked by exactly one → τ, blocked by both → τ².
        let pairs = 10;
        let tau = 0.1;
        let cps = || {
            vec![
                cp_layers(
                    vec![
                        Some(aperture(pairs, -40.0, 0.0)),
                        Some(aperture(pairs, -40.0, 40.0)),
                    ],
                    0.0,
                ),
                cp_layers(
                    vec![
                        Some(aperture(pairs, -40.0, 0.0)),
                        Some(aperture(pairs, -40.0, 40.0)),
                    ],
                    1.0,
                ),
            ]
        };
        let b = beam_with(dual(pairs, 10.0, 0.0), cps());
        let m = full(
            &b,
            &FluenceOptions {
                leaf_transmission: tau,
                ..Default::default()
            },
        );

        let open = m.sample_mm(-20.0, 0.0).unwrap();
        let one = m.sample_mm(20.0, 0.0).unwrap();
        let both = m.sample_mm(45.0, 0.0).unwrap();
        assert!((open - 100.0).abs() < 0.1, "open: {open}");
        assert!((one - 100.0 * tau).abs() < 0.1, "one layer: {one}");
        assert!(
            (both - 100.0 * tau * tau).abs() < 0.1,
            "both layers: {both}"
        );
    }

    #[test]
    fn dual_layer_dynamic_delivery_is_still_analytic() {
        // Both layers sliding, independently, with every leaf moving
        // differently: the closed form must match brute-force sub-stepping of
        // the same motion.
        let pairs = 6;
        let (mut p0, mut p1, mut q0, mut q1) = (vec![], vec![], vec![], vec![]);
        for k in 0..pairs {
            p0.push(-40.0 + k as f32 * 3.0);
            p1.push(-10.0 + k as f32 * 1.5);
            q0.push(-35.0 + k as f32 * 2.0);
            q1.push(-15.0 + k as f32 * 1.0);
        }
        for k in 0..pairs {
            p0.push(-20.0 + k as f32 * 2.0);
            p1.push(35.0 - k as f32 * 2.5);
            q0.push(-15.0 + k as f32 * 1.5);
            q1.push(30.0 - k as f32 * 2.0);
        }

        let b = beam_with(
            dual(pairs, 10.0, 5.0),
            vec![
                cp_layers(vec![Some(p0.clone()), Some(q0.clone())], 0.0),
                cp_layers(vec![Some(p1.clone()), Some(q1.clone())], 1.0),
            ],
        );
        let opts = FluenceOptions::default();
        let m = full(&b, &opts);

        const N: usize = 400;
        let lerp = |a: &[f32], c: &[f32], t: f32| -> Vec<f32> {
            a.iter().zip(c).map(|(&x, &y)| x + (y - x) * t).collect()
        };
        let sub: Vec<RtControlPoint> = (0..=N)
            .map(|i| {
                let t = i as f32 / N as f32;
                cp_layers(vec![Some(lerp(&p0, &p1, t)), Some(lerp(&q0, &q1, t))], t)
            })
            .collect();
        let bf = beam_with(dual(pairs, 10.0, 5.0), sub);
        let forced = FluenceOptions {
            grid: Some(m.grid),
            ..opts
        };
        let bf_map = compute_fluence(&bf, 0..=N, &forced).expect("map");

        let peak = m.max().max(bf_map.max());
        let worst = m
            .data
            .iter()
            .zip(&bf_map.data)
            .fold(0.0_f32, |w, (a, c)| w.max((a - c).abs()));
        assert!(
            worst / peak < 0.01,
            "worst deviation {worst} of peak {peak}"
        );
    }

    #[test]
    fn non_coaxial_layers_degrade_to_the_primary_one() {
        // An X layer stacked with a Y one: the integration separates into a
        // travel and a boundary axis, which the two do not share. Rather than
        // computing a number that is quietly wrong, only the primary layer is
        // integrated and the map says so.
        let pairs = 10;
        let mut def = dual(pairs, 10.0, 0.0);
        def.layers[1] = layer("MLCY2", pairs, 10.0, 0.0);
        let b = beam_with(
            def,
            vec![
                cp_layers(
                    vec![
                        Some(aperture(pairs, -40.0, 40.0)),
                        Some(aperture(pairs, -5.0, 5.0)),
                    ],
                    0.0,
                ),
                cp_layers(
                    vec![
                        Some(aperture(pairs, -40.0, 40.0)),
                        Some(aperture(pairs, -5.0, 5.0)),
                    ],
                    1.0,
                ),
            ],
        );
        let m = full(&b, &FluenceOptions::default());
        assert!(m.non_coaxial_layers);
        // The Y layer's narrow slit is *not* applied — only layer 1's aperture.
        assert!((m.sample_mm(30.0, 0.0).unwrap() - 100.0).abs() < 0.5);

        // A conventional beam, and a co-axial stack, both stay unflagged.
        let single = beam(
            "MLCX",
            pairs,
            10.0,
            vec![
                cp(aperture(pairs, -40.0, 40.0), 0.0),
                cp(aperture(pairs, -40.0, 40.0), 1.0),
            ],
        );
        assert!(!full(&single, &FluenceOptions::default()).non_coaxial_layers);
    }

    // ── open_fraction directly ───────────────────────────────────────────────

    #[test]
    fn open_fraction_edge_cases() {
        // Stationary and open.
        assert!((open_fraction(-10.0, -10.0, 10.0, 10.0, 0.0) - 1.0).abs() < 1e-6);
        // Stationary and closed.
        assert!(open_fraction(0.0, 0.0, 0.0, 0.0, 0.0) < 1e-6);
        // Point behind bank A the whole time.
        assert!(open_fraction(-10.0, -10.0, 10.0, 10.0, -20.0) < 1e-6);
        // The sliding-window identity, at several points.
        for u in [-30.0, 0.0, 20.0] {
            let f = open_fraction(-50.0, 50.0, -40.0, 60.0, u);
            assert!((f - 0.1).abs() < 1e-5, "at {u}: {f}");
        }
        // A leaf that sweeps past the point exactly halfway.
        assert!((open_fraction(-10.0, 10.0, 100.0, 100.0, 0.0) - 0.5).abs() < 1e-5);
        // Reversed motion is handled by the sign branches.
        assert!((open_fraction(10.0, -10.0, 100.0, 100.0, 0.0) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn open_fraction_over_layers_is_an_intersection() {
        // Two sliding windows a third of the meterset apart: each is open at u
        // for 10 % of the segment, and they overlap for 5 %.
        let a = (-50.0, 50.0, -40.0, 60.0);
        let b = (-55.0, 45.0, -45.0, 55.0);
        for u in [-20.0_f32, 0.0, 20.0] {
            assert!((open_fraction_n(&[a], u) - 0.1).abs() < 1e-5);
            assert!((open_fraction_n(&[b], u) - 0.1).abs() < 1e-5);
            let both = open_fraction_n(&[a, b], u);
            assert!((both - 0.05).abs() < 1e-5, "at {u}: {both}");
            // The intersection can never exceed either layer.
            assert!(both <= open_fraction_n(&[a], u) + 1e-6);
        }
        // Disjoint open intervals leave nothing.
        assert!(
            open_fraction_n(&[(-10.0, -10.0, 10.0, 10.0), (20.0, 20.0, 40.0, 40.0)], 0.0) < 1e-6
        );
        // No layers at all is "unbounded", which is what a strip outside every
        // leaf stack means before the jaws are applied.
        assert!((open_fraction_n(&[], 0.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn the_transmission_expansion_collapses_correctly() {
        // One layer: the classic `f + τ(1−f)`, once the τⁿ floor is added back.
        let a = (-10.0, -10.0, 10.0, 10.0);
        for (u, f) in [(0.0_f32, 1.0_f32), (20.0, 0.0)] {
            let tau = 0.017;
            let got = open_excess(&[a], tau, u) + tau;
            assert!((got - (f + tau * (1.0 - f))).abs() < 1e-6, "at {u}: {got}");
        }
        // Two layers, τ = 0: only the all-layers term survives, so the answer is
        // the plain intersection — the default path costs nothing extra.
        let b = (0.0, 0.0, 30.0, 30.0);
        assert!((open_excess(&[a, b], 0.0, 5.0) - 1.0).abs() < 1e-6);
        assert!(open_excess(&[a, b], 0.0, -5.0) < 1e-6);
        // Two layers, τ > 0: blocked by exactly one reads τ, by both reads τ².
        let tau = 0.1;
        let n2 = tau * tau;
        assert!((open_excess(&[a, b], tau, 5.0) + n2 - 1.0).abs() < 1e-5);
        assert!((open_excess(&[a, b], tau, -5.0) + n2 - tau).abs() < 1e-5);
        assert!((open_excess(&[a, b], tau, 50.0) + n2 - n2).abs() < 1e-5);
    }

    /// A modulated leaf trajectory, phase-shifted by `phase` so the two layers
    /// of the dual-layer probe move independently.
    fn vmat_positions(pairs: usize, t: f32, phase: f32) -> Vec<f32> {
        let mut pos = Vec::with_capacity(pairs * 2);
        for k in 0..pairs {
            pos.push(-60.0 + 40.0 * (t * 6.0 + k as f32 * 0.3 + phase).sin());
        }
        for k in 0..pairs {
            pos.push(20.0 + 40.0 * (t * 5.0 + k as f32 * 0.25 + phase).cos());
        }
        pos
    }

    #[test]
    #[ignore = "timing probe, run with --ignored --release"]
    fn timing_probe_realistic_vmat() {
        // 60 leaf pairs of 5 mm, 178 control points, ~400 mm travel: a typical
        // full-arc VMAT beam.
        let pairs = 60;
        let n_cp = 178;
        let cps: Vec<RtControlPoint> = (0..n_cp)
            .map(|i| {
                let t = i as f32 / (n_cp - 1) as f32;
                cp(vmat_positions(pairs, t, 0.0), t)
            })
            .collect();
        let b = beam("MLCX", pairs, 5.0, cps);

        for spacing in [1.0_f32, 0.5] {
            let opts = FluenceOptions {
                spacing_mm: spacing,
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let m = compute_fluence(&b, 0..=n_cp - 1, &opts).unwrap();
            let dt = t0.elapsed();
            println!(
                "spacing {spacing} mm: grid {}x{}, whole beam in {:?}",
                m.grid.nx, m.grid.ny, dt
            );
        }
    }

    #[test]
    #[ignore = "timing probe, run with --ignored --release"]
    fn timing_probe_realistic_dual_layer_vmat() {
        // The same beam on a stacked MLC: the inner loop gains one interval clip
        // per extra layer and the strip list roughly doubles, so this must land
        // within a small factor of the single-layer probe — measured, not
        // asserted, which is why the two print side by side.
        let pairs = 60;
        let n_cp = 178;
        let cps: Vec<RtControlPoint> = (0..n_cp)
            .map(|i| {
                let t = i as f32 / (n_cp - 1) as f32;
                cp_layers(
                    vec![
                        Some(vmat_positions(pairs, t, 0.0)),
                        Some(vmat_positions(pairs, t, 0.7)),
                    ],
                    t,
                )
            })
            .collect();
        let b = beam_with(dual(pairs, 5.0, 2.5), cps);

        for spacing in [1.0_f32, 0.5] {
            let opts = FluenceOptions {
                spacing_mm: spacing,
                ..Default::default()
            };
            let t0 = std::time::Instant::now();
            let m = compute_fluence(&b, 0..=n_cp - 1, &opts).unwrap();
            let dt = t0.elapsed();
            println!(
                "dual layer, spacing {spacing} mm: grid {}x{}, whole beam in {:?}",
                m.grid.nx, m.grid.ny, dt
            );
        }
    }

    #[test]
    fn pixel_overlap_covers_partial_edges() {
        assert!((pixel_overlap(0.0, 1.0, -10.0, 10.0) - 1.0).abs() < 1e-6);
        assert!(pixel_overlap(20.0, 1.0, -10.0, 10.0) < 1e-6);
        // Pixel spans -0.5..0.5, jaw edge at 0.0 → exactly half.
        assert!((pixel_overlap(0.0, 1.0, 0.0, 10.0) - 0.5).abs() < 1e-6);
        assert!((pixel_overlap(0.0, 1.0, -10.0, 0.25) - 0.75).abs() < 1e-6);
    }
}
