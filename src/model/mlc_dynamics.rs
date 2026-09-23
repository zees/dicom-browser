//! What a beam *does* between its control points.
//!
//! Everything here is a **segment** quantity: `n` control points give `n − 1`
//! segments, and a value belongs to the interval between control point `i` and
//! `i + 1`, never to a control point. A view must draw them as steps spanning
//! the segment, not as a line through the control points — a line would claim
//! the value varies continuously inside a segment, which it does not. The one
//! modelled exception is [`BeamDynamics::gantry_speed_profile`].
//!
//! The quantities split in two, and the distinction matters more than any of
//! the arithmetic below:
//!
//! - **What the plan fixes** — the meterset of a segment, MU per degree, leaf
//!   travel in mm and mm/°, and the rotation per segment. Read straight out of
//!   the object.
//! - **What only a machine model gives** — anything per *second*. A plan
//!   carries no time. Gantry speed in °/s, leaf speed in mm/s and the beam's
//!   duration all follow from an assumed dose rate, and are bounds rather than
//!   predictions: see [`BeamDynamics::seconds_at`].
//!
//! The angle a segment spans comes from [`RtPlanBeam::gantry_trajectory`], i.e.
//! the *unwrapped* gantry angle. The raw `GantryAngle` is confined to 0–360, so
//! an arc crossing it would fold back over itself and segments past 360° would
//! land on top of earlier ones.

use super::rt_plan::{LEAF_MOVE_EPS_MM, MetersetSource, MetersetUnit, RtPlanBeam, SegmentMeterset};

/// Below this the gantry counts as stationary across a segment, and every
/// per-degree quantity is undefined rather than divided by ~0. Matches the
/// threshold `gantry_trajectory` splits its runs on.
const MOVE_EPS_DEG: f32 = 1e-3;

/// The fastest-moving leaf of one layer across one segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeafSpeed {
    /// Index into `RtMlcDefinition::layers`; identity, as everywhere else.
    pub layer: usize,
    /// Index into that layer's position vector (bank A then bank B).
    pub index: usize,
    /// 1-based leaf number within its bank, as the leaf table numbers it.
    pub number: usize,
    pub bank_b: bool,
    /// How far the leaf travelled across the segment, mm.
    pub delta_mm: f32,
    /// `delta_mm` per degree of gantry rotation — or per segment, when the beam
    /// does not rotate at all (see [`BeamDynamics::rotates`]).
    pub speed: f32,
}

/// One segment, control point `cp` → `cp + 1`.
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentDynamics {
    pub cp: usize,
    /// Unwrapped gantry angle at each end, and the signed rotation between them.
    pub deg_from: f32,
    pub deg_to: f32,
    pub sweep_deg: f32,
    /// `SegmentMeterset::per_segment[cp]`, in that struct's unit.
    pub meterset: f32,
    /// `meterset / |sweep_deg|`. `None` where the gantry did not move — the one
    /// case where the division would blow up.
    pub mu_per_deg: Option<f32>,
    /// Per layer, parallel to `mlc.layers`. `None` where the segment carries no
    /// comparable leaf positions for the layer (either control point missing
    /// them, or the two vectors differing in length), or the gantry did not
    /// move so no per-degree speed exists.
    pub fastest: Vec<Option<LeafSpeed>>,
    /// Per layer, parallel to `fastest`: the leaves were comparable and a
    /// per-degree (or per-segment) speed is defined, but no leaf moved. The
    /// layer's speed is then a real 0, not a gap — a step-and-shoot arc holds
    /// its leaves on every other segment.
    pub leaves_still: Vec<bool>,
}

/// Every segment of one beam, plus what a view needs to scale and caption it.
#[derive(Debug, Clone)]
pub struct BeamDynamics {
    pub segments: Vec<SegmentDynamics>,
    /// Number of MLC layers, so a caller can size its per-layer arrays without
    /// reaching back into the beam.
    pub layers: usize,
    pub unit: MetersetUnit,
    pub source: MetersetSource,
    /// False when the gantry never turns across the whole beam: leaf speeds are
    /// then mm per segment, and a view's x axis is the control-point index.
    pub rotates: bool,
    /// Axis scaling and the summary line.
    pub max_meterset: f32,
    pub max_mu_per_deg: f32,
    pub max_sweep_deg: f32,
    /// One entry per layer; 0 for a layer no segment could measure.
    pub max_speed_per_layer: Vec<f32>,
    /// Σ meterset — with a dose rate it gives the beam's minimum on-time.
    pub total_meterset: f32,
    /// Segments inside a rotating beam whose gantry did not move, so every
    /// per-degree quantity is undefined there. Reported, not hidden.
    pub stationary_segments: usize,
    /// Segments where at least one layer's leaf positions could not be compared.
    pub incomparable_segments: usize,
}

/// The time model. A pure function of the segment and the assumed dose rate, so
/// nothing here is cached and changing the rate invalidates nothing.
impl BeamDynamics {
    /// Duration of segment `i` at `mu_per_min`, in seconds.
    ///
    /// A **lower bound**: it assumes the machine runs at the given dose rate for
    /// the whole segment, which is the fastest it can deliver it. A real
    /// delivery throttles the dose rate back wherever an axis limit binds, and
    /// then takes longer.
    ///
    /// `None` unless the meterset is in MU — a fraction of the beam converts to
    /// no time at all — and both it and the rate are positive.
    pub fn seconds_at(&self, i: usize, mu_per_min: f32) -> Option<f32> {
        if self.unit != MetersetUnit::MU || !mu_per_min.is_finite() || mu_per_min <= 0.0 {
            return None;
        }
        let mu = self.segments.get(i)?.meterset;
        (mu > 0.0).then(|| mu / (mu_per_min / 60.0))
    }

    /// Gantry speed across segment `i` at `mu_per_min`, °/s — correspondingly an
    /// **upper bound**: the fastest the gantry would have to turn if the segment
    /// were delivered at that dose rate. Leaf speed in mm/s is the same
    /// division: [`LeafSpeed::delta_mm`] over [`Self::seconds_at`].
    pub fn gantry_deg_per_s(&self, i: usize, mu_per_min: f32) -> Option<f32> {
        let s = self.seconds_at(i, mu_per_min)?;
        Some(self.segments.get(i)?.sweep_deg.abs() / s)
    }

    /// Σ of [`Self::seconds_at`] — the beam's minimum on-time. `None` on the
    /// same terms.
    pub fn min_beam_seconds(&self, mu_per_min: f32) -> Option<f32> {
        if self.unit != MetersetUnit::MU || !mu_per_min.is_finite() || mu_per_min <= 0.0 {
            return None;
        }
        Some(self.total_meterset / (mu_per_min / 60.0))
    }

    /// True when the beam has no segment to plot.
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// A continuous gantry speed curve through the segment means of
    /// [`Self::gantry_deg_per_s`], as `(unwrapped deg, °/s)` polylines.
    ///
    /// The one exception to "segment quantities are steps": a gantry has mass
    /// and cannot jump between speeds. Each segment runs at its own mean, and
    /// every change of speed is a linear ramp at `accel_deg_s2` (a real gantry
    /// gets up to speed quickly, so the ramps are steep) centred on the control
    /// point: half of it at the end of one segment, half at the start of the
    /// next. The curve therefore never leaves the range its neighbouring means
    /// span — no overshoot. What one segment loses to a ramp the other largely
    /// gains back, so the beam's timing stays close to, but is not exactly, the
    /// sum of the segment times: keeping each segment exact would force a
    /// plateau above its mean to repay the ramp, which reads as a spike.
    ///
    /// At a boundary the gantry runs at the mean of the two segment speeds,
    /// except where it has to stop — a stationary segment, or a reversal — and
    /// there it passes through 0. A half ramp never takes more than half its
    /// segment's sweep; a short segment ramps harder instead.
    ///
    /// A segment that turns with no MU (beam off, as in a step-and-shoot arc)
    /// has no speed under the dose-rate model; the curve bridges it with a
    /// straight line between its neighbours, which carries the whole change of
    /// speed. Only where a neighbour is missing too does the curve break, so
    /// the result can hold several polylines.
    ///
    /// Empty when there is no time model (see [`Self::seconds_at`]) or the beam
    /// does not rotate.
    pub fn gantry_speed_profile(&self, mu_per_min: f32, accel_deg_s2: f32) -> Vec<Vec<(f32, f32)>> {
        let n = self.segments.len();
        if !self.rotates || !accel_deg_s2.is_finite() || accel_deg_s2 <= 0.0 {
            return Vec::new();
        }
        let v: Vec<Option<f32>> = (0..n)
            .map(|i| self.gantry_deg_per_s(i, mu_per_min))
            .collect();
        let dir = |i: usize| self.segments[i].sweep_deg.signum();
        let still = |i: usize| self.segments[i].sweep_deg.abs() <= MOVE_EPS_DEG;

        // Speed at boundary b (between segment b−1 and b). Next to a beam-off
        // segment it is the known side's own speed, so the bridge carries the
        // whole change; `None` when neither side has one.
        let boundary = |b: usize| -> Option<f32> {
            if still(b - 1) || still(b) || dir(b - 1) != dir(b) {
                return Some(0.0);
            }
            match (v[b - 1], v[b]) {
                (Some(l), Some(r)) => Some((l + r) * 0.5),
                (l, r) => l.or(r),
            }
        };

        let mut out: Vec<Vec<(f32, f32)>> = Vec::new();
        let mut cur: Vec<(f32, f32)> = Vec::new();
        for (i, g) in self.segments.iter().enumerate() {
            let bridge = (i > 0 && i + 1 < n && !still(i))
                .then(|| boundary(i).zip(boundary(i + 1)))
                .flatten();
            if let (None, Some((u_l, u_r))) = (v[i], bridge) {
                cur.push((g.deg_from, u_l));
                cur.push((g.deg_to, u_r));
                continue;
            }
            let Some(vi) = v[i] else {
                if cur.len() > 1 {
                    out.push(std::mem::take(&mut cur));
                }
                cur.clear();
                continue;
            };
            if still(i) {
                // No width on an angle axis: the neighbours' ramps already meet
                // at 0 here.
                cur.push((g.deg_from, 0.0));
                continue;
            }
            let u_l = if i == 0 {
                vi
            } else {
                boundary(i).unwrap_or(vi)
            };
            let u_r = if i + 1 == n {
                vi
            } else {
                boundary(i + 1).unwrap_or(vi)
            };
            let s = g.sweep_deg.signum();
            let half_sweep = g.sweep_deg.abs() * 0.5;
            // Duration of the half ramp between `u` and the mean, shortened so
            // it covers at most half the segment.
            let half = |u: f32| (vi - u).abs() / accel_deg_s2;
            let fit = |u: f32, h: f32| h.min(half_sweep / ((u + vi) * 0.5));
            let (h_l, h_r) = (fit(u_l, half(u_l)), fit(u_r, half(u_r)));
            // A linear ramp in time from `u` to `w` over `r` s, sampled so the
            // √-shaped speed-over-angle curve reads smoothly. The plateau is the
            // straight line between the two ramps.
            let mut ramp = |from_deg: f32, u: f32, w: f32, r: f32| {
                const STEPS: usize = 8;
                if r <= 0.0 {
                    cur.push((from_deg, u));
                    return;
                }
                for k in 0..=STEPS {
                    let tt = r * k as f32 / STEPS as f32;
                    let vel = u + (w - u) * (tt / r);
                    cur.push((from_deg + s * (u + vel) * 0.5 * tt, vel));
                }
            };
            ramp(g.deg_from, u_l, vi, h_l);
            ramp(g.deg_to - s * (u_r + vi) * 0.5 * h_r, vi, u_r, h_r);
        }
        if cur.len() > 1 {
            out.push(cur);
        }
        out
    }
}

/// Derives every segment quantity of `beam`.
///
/// `ms` is passed in rather than resolved here so that the meterset fallback
/// ladder — and the `warn!` it logs for a plan without usable weights — stays a
/// once-per-beam event owned by the caller's cache. It must be the beam's own
/// [`RtPlanBeam::segment_meterset`].
///
/// `None` for a beam with fewer than two control points: there is no segment.
pub fn beam_dynamics(beam: &RtPlanBeam, ms: &SegmentMeterset) -> Option<BeamDynamics> {
    let n_seg = beam
        .control_points
        .len()
        .checked_sub(1)
        .filter(|n| *n > 0)?;
    let traj = beam.gantry_trajectory();
    let rotates = traj.is_arc();
    let layers = beam.mlc.as_ref().map_or(0, |m| m.layers.len());

    let mut segments = Vec::with_capacity(n_seg);
    let mut max_speed_per_layer = vec![0.0_f32; layers];
    let (mut max_meterset, mut max_mu_per_deg, mut max_sweep_deg) = (0.0_f32, 0.0_f32, 0.0_f32);
    let (mut stationary, mut incomparable) = (0_usize, 0_usize);

    for i in 0..n_seg {
        let (deg_from, deg_to) = match (traj.deg.get(i), traj.deg.get(i + 1)) {
            (Some(&a), Some(&b)) => (a, b),
            // `gantry_trajectory` always yields one entry per control point, so
            // this cannot happen; degrade rather than panic if it ever does.
            _ => (0.0, 0.0),
        };
        let sweep_deg = deg_to - deg_from;
        // A beam that never turns has no per-degree quantity at all; one that
        // turns may still hold the gantry still across a single segment, which
        // is a different thing and gets counted.
        let turning = sweep_deg.abs() > MOVE_EPS_DEG;
        if rotates && !turning {
            stationary += 1;
        }
        let meterset = ms.per_segment.get(i).copied().unwrap_or(0.0);
        let mu_per_deg = turning.then(|| meterset / sweep_deg.abs());

        // The divisor for leaf speed: degrees where the gantry turns, and
        // otherwise the segment itself, which is what a static beam's mm-per-
        // segment reading means.
        let divisor = if rotates {
            turning.then(|| sweep_deg.abs())
        } else {
            Some(1.0)
        };
        let mut fastest = vec![None; layers];
        let mut leaves_still = vec![false; layers];
        let mut any_incomparable = false;
        for (l, slot) in fastest.iter_mut().enumerate() {
            match fastest_leaf(beam, i, l, divisor) {
                Ok(Some(f)) => {
                    let m = &mut max_speed_per_layer[l];
                    *m = m.max(f.speed);
                    *slot = Some(f);
                }
                Ok(None) => leaves_still[l] = divisor.is_some_and(|d| d > 0.0),
                Err(Incomparable) => any_incomparable = true,
            }
        }
        if any_incomparable {
            incomparable += 1;
        }

        max_meterset = max_meterset.max(meterset);
        max_mu_per_deg = max_mu_per_deg.max(mu_per_deg.unwrap_or(0.0));
        max_sweep_deg = max_sweep_deg.max(sweep_deg.abs());
        segments.push(SegmentDynamics {
            cp: i,
            deg_from,
            deg_to,
            sweep_deg,
            meterset,
            mu_per_deg,
            fastest,
            leaves_still,
        });
    }

    Some(BeamDynamics {
        segments,
        layers,
        unit: ms.unit,
        source: ms.source,
        rotates,
        max_meterset,
        max_mu_per_deg,
        max_sweep_deg,
        max_speed_per_layer,
        total_meterset: ms.per_segment.iter().sum(),
        stationary_segments: stationary,
        incomparable_segments: incomparable,
    })
}

/// The two control points carry no comparable leaf positions for this layer.
struct Incomparable;

/// The fastest leaf of layer `l` across segment `i`, dividing the travel by
/// `divisor` (degrees of rotation, or 1 for a beam that does not rotate).
///
/// `Ok(None)` where the layer moved nothing measurable or the divisor is absent;
/// `Err` where the positions could not be compared at all, which is a different
/// thing and is counted separately.
fn fastest_leaf(
    beam: &RtPlanBeam,
    i: usize,
    l: usize,
    divisor: Option<f32>,
) -> Result<Option<LeafSpeed>, Incomparable> {
    let (Some(a), Some(b)) = (
        beam.control_points[i].mlc_positions(l),
        beam.control_points[i + 1].mlc_positions(l),
    ) else {
        return Err(Incomparable);
    };
    // The same rule `moving_leaves_of_layer` applies: vectors of different
    // lengths address different leaves and cannot be differenced.
    if a.len() != b.len() || a.is_empty() {
        return Err(Incomparable);
    }
    let Some(divisor) = divisor.filter(|d| *d > 0.0) else {
        return Ok(None);
    };

    // Bank B starts at half the vector, as DICOM writes them; leaf numbering
    // follows the leaf table so the two views name the same leaf alike.
    let half = a.len() / 2;
    let mut best: Option<LeafSpeed> = None;
    for (k, (&p0, &p1)) in a.iter().zip(b).enumerate() {
        let delta_mm = (p1 - p0).abs();
        if delta_mm <= LEAF_MOVE_EPS_MM {
            continue;
        }
        if best.is_some_and(|f| f.delta_mm >= delta_mm) {
            continue;
        }
        best = Some(LeafSpeed {
            layer: l,
            index: k,
            number: if half > 0 { k % half + 1 } else { k + 1 },
            bank_b: half > 0 && k >= half,
            delta_mm,
            speed: delta_mm / divisor,
        });
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::rt_plan::tests::{beam, one_layer, stacked, with_leaves, with_weights};

    /// `beam_dynamics` of a beam, resolving its meterset the way the viewer does.
    fn dynamics(b: &RtPlanBeam) -> BeamDynamics {
        beam_dynamics(b, &b.segment_meterset()).expect("two control points")
    }

    /// A two-control-point arc `sweep` degrees wide, with one leaf vector per
    /// control point and a cumulative meterset series.
    fn arc_with(sweep: f32, per_cp: &[&[f32]], cum: &[f32], mu: Option<f32>) -> RtPlanBeam {
        let cps: Vec<(f32, &str)> = (0..per_cp.len())
            .map(|i| {
                let t = i as f32 / (per_cp.len() - 1) as f32;
                ((sweep * t).rem_euclid(360.0), "CW")
            })
            .collect();
        with_weights(with_leaves(beam("arc", &cps), per_cp), cum, mu)
    }

    #[test]
    fn leaf_travel_is_divided_by_the_gantry_rotation() {
        // 4° of rotation, one leaf moving 8 mm → 2 mm/°.
        let b = arc_with(4.0, &[&[0.0, 10.0], &[8.0, 10.0]], &[0.0, 1.0], Some(10.0));
        let d = dynamics(&b);
        assert!(d.rotates);
        let f = d.segments[0].fastest[0].expect("a leaf moved");
        assert!((f.delta_mm - 8.0).abs() < 1e-4, "{}", f.delta_mm);
        assert!((f.speed - 2.0).abs() < 1e-4, "{}", f.speed);
        assert!((d.max_speed_per_layer[0] - 2.0).abs() < 1e-4);
    }

    #[test]
    fn the_fastest_leaf_wins_and_is_named_by_bank_and_number() {
        // Four positions: bank A leaves 1-2, bank B leaves 1-2. The big move is
        // on bank B leaf 2, i.e. index 3.
        let b = arc_with(
            2.0,
            &[&[0.0, 0.0, 10.0, 10.0], &[1.0, 2.0, 13.0, 20.0]],
            &[0.0, 1.0],
            Some(10.0),
        );
        let f = dynamics(&b).segments[0].fastest[0].expect("a leaf moved");
        assert_eq!((f.index, f.number, f.bank_b), (3, 2, true));
        assert!((f.delta_mm - 10.0).abs() < 1e-4);
        assert!((f.speed - 5.0).abs() < 1e-4);
    }

    #[test]
    fn a_static_beam_reports_travel_per_segment() {
        let b = with_weights(
            with_leaves(
                beam("static", &[(0.0, "NONE"), (0.0, "NONE")]),
                &[&[0.0, 10.0], &[3.0, 10.0]],
            ),
            &[0.0, 1.0],
            Some(10.0),
        );
        let d = dynamics(&b);
        assert!(!d.rotates);
        // No rotation anywhere, so nothing is *counted* as stationary — the
        // whole beam is, and the caption says so instead.
        assert_eq!(d.stationary_segments, 0);
        assert_eq!(d.segments[0].mu_per_deg, None);
        let f = d.segments[0].fastest[0].expect("a leaf moved");
        assert!((f.speed - 3.0).abs() < 1e-4, "mm per segment");
    }

    #[test]
    fn a_stationary_segment_inside_an_arc_has_no_per_degree_value() {
        // Turns 0 → 10°, then holds.
        let b = with_weights(
            with_leaves(
                beam("arc", &[(0.0, "CW"), (10.0, "CW"), (10.0, "CW")]),
                &[&[0.0, 10.0], &[5.0, 10.0], &[9.0, 10.0]],
            ),
            &[0.0, 0.5, 1.0],
            Some(10.0),
        );
        let d = dynamics(&b);
        assert!(d.rotates);
        assert_eq!(d.stationary_segments, 1);
        assert!(d.segments[0].fastest[0].is_some());
        assert_eq!(d.segments[1].fastest[0], None);
        assert_eq!(d.segments[1].mu_per_deg, None);
        assert_eq!(d.incomparable_segments, 0);
    }

    #[test]
    fn disagreeing_leaf_vectors_are_counted_as_incomparable() {
        let mut b = arc_with(4.0, &[&[0.0, 10.0], &[8.0, 10.0]], &[0.0, 1.0], Some(10.0));
        b.control_points[1].mlc_leaf_positions_mm = vec![Some(vec![8.0, 10.0, 12.0])];
        let d = dynamics(&b);
        assert_eq!(d.incomparable_segments, 1);
        assert_eq!(d.segments[0].fastest[0], None);
    }

    #[test]
    fn a_layer_with_no_positions_is_incomparable_not_still() {
        let mut b = arc_with(4.0, &[&[0.0, 10.0], &[8.0, 10.0]], &[0.0, 1.0], Some(10.0));
        b.control_points[1].mlc_leaf_positions_mm = vec![None];
        let d = dynamics(&b);
        assert_eq!(d.incomparable_segments, 1);
        assert_eq!(d.segments[0].fastest[0], None);
    }

    #[test]
    fn each_layer_reports_its_own_fastest_leaf() {
        let mut b = arc_with(4.0, &[&[0.0, 10.0], &[2.0, 10.0]], &[0.0, 1.0], Some(10.0));
        b.mlc = Some(stacked(1, 10.0, 5.0));
        b.control_points[0].mlc_leaf_positions_mm =
            vec![Some(vec![0.0, 10.0]), Some(vec![0.0, 10.0])];
        b.control_points[1].mlc_leaf_positions_mm =
            vec![Some(vec![2.0, 10.0]), Some(vec![6.0, 10.0])];
        let d = dynamics(&b);
        assert_eq!(d.layers, 2);
        let f = d.segments[0].fastest.clone();
        assert_eq!(f[0].expect("layer 0").layer, 0);
        assert!((f[0].unwrap().speed - 0.5).abs() < 1e-4);
        assert_eq!(f[1].expect("layer 1").layer, 1);
        assert!((f[1].unwrap().speed - 1.5).abs() < 1e-4);
        assert!((d.max_speed_per_layer[1] - 1.5).abs() < 1e-4);
    }

    #[test]
    fn a_beam_without_an_mlc_still_has_meterset_segments() {
        let b = with_weights(
            beam("nomlc", &[(0.0, "CW"), (4.0, "CW")]),
            &[0.0, 1.0],
            Some(10.0),
        );
        let d = dynamics(&b);
        assert_eq!(d.layers, 0);
        assert!(d.segments[0].fastest.is_empty());
        assert_eq!(d.incomparable_segments, 0);
        assert!((d.segments[0].meterset - 10.0).abs() < 1e-4);
    }

    #[test]
    fn meterset_matches_the_resolved_segment_meterset() {
        let b = arc_with(
            8.0,
            &[&[0.0, 10.0], &[2.0, 10.0], &[4.0, 10.0]],
            &[0.0, 0.25, 1.0],
            Some(100.0),
        );
        let ms = b.segment_meterset();
        let d = beam_dynamics(&b, &ms).expect("segments");
        assert_eq!(d.unit, MetersetUnit::MU);
        assert_eq!(d.source, MetersetSource::MetersetWeight);
        for (seg, want) in d.segments.iter().zip(&ms.per_segment) {
            assert!((seg.meterset - want).abs() < 1e-4);
        }
        assert!((d.total_meterset - 100.0).abs() < 1e-3);
        assert!((d.max_meterset - 75.0).abs() < 1e-3);
    }

    #[test]
    fn mu_per_degree_is_the_meterset_over_the_sweep() {
        // 8° in two equal segments; a quarter of the 100 MU in the first.
        let b = arc_with(
            8.0,
            &[&[0.0, 10.0], &[2.0, 10.0], &[4.0, 10.0]],
            &[0.0, 0.25, 1.0],
            Some(100.0),
        );
        let d = dynamics(&b);
        let mu_deg: Vec<f32> = d.segments.iter().map(|s| s.mu_per_deg.unwrap()).collect();
        assert!((mu_deg[0] - 6.25).abs() < 1e-3, "{:?}", mu_deg);
        assert!((mu_deg[1] - 18.75).abs() < 1e-3, "{:?}", mu_deg);
        assert!((d.max_mu_per_deg - 18.75).abs() < 1e-3);
    }

    #[test]
    fn the_time_model_converts_mu_at_the_assumed_dose_rate() {
        // 10 MU across 4°: 1 s at 600 MU/min, so 4 °/s.
        let b = arc_with(4.0, &[&[0.0, 10.0], &[8.0, 10.0]], &[0.0, 1.0], Some(10.0));
        let d = dynamics(&b);
        let s = d.seconds_at(0, 600.0).expect("MU and a rate");
        assert!((s - 1.0).abs() < 1e-4, "{s}");
        assert!((d.gantry_deg_per_s(0, 600.0).unwrap() - 4.0).abs() < 1e-4);
        assert!((d.min_beam_seconds(600.0).unwrap() - 1.0).abs() < 1e-4);
        // Twice the dose rate, half the time and twice the speed.
        assert!((d.seconds_at(0, 1200.0).unwrap() - 0.5).abs() < 1e-4);
        assert!((d.gantry_deg_per_s(0, 1200.0).unwrap() - 8.0).abs() < 1e-4);
    }

    #[test]
    fn without_beam_meterset_there_is_no_time_at_all() {
        let b = arc_with(4.0, &[&[0.0, 10.0], &[8.0, 10.0]], &[0.0, 1.0], None);
        let d = dynamics(&b);
        assert_eq!(d.unit, MetersetUnit::FractionOfBeam);
        assert_eq!(d.seconds_at(0, 600.0), None);
        assert_eq!(d.gantry_deg_per_s(0, 600.0), None);
        assert_eq!(d.min_beam_seconds(600.0), None);
        // The rate is meaningless without MU, and a zero rate never divides.
        assert_eq!(d.seconds_at(0, 0.0), None);
    }

    #[test]
    fn a_particle_meterset_does_not_convert_at_an_mu_dose_rate() {
        let mut b = arc_with(4.0, &[&[0.0, 10.0], &[8.0, 10.0]], &[0.0, 1.0], Some(1e10));
        b.primary_dosimeter_unit = Some(crate::model::DosimeterUnit::Particles);
        let d = dynamics(&b);
        assert_eq!(
            d.unit,
            MetersetUnit::Absolute(crate::model::DosimeterUnit::Particles)
        );
        assert_eq!(d.seconds_at(0, 600.0), None);
        assert_eq!(d.min_beam_seconds(600.0), None);
    }

    #[test]
    fn a_single_control_point_has_no_segment() {
        let b = beam("one", &[(0.0, "NONE")]);
        assert!(beam_dynamics(&b, &b.segment_meterset()).is_none());
    }

    #[test]
    fn jitter_below_the_displayed_precision_is_not_a_moving_leaf() {
        let b = arc_with(
            4.0,
            &[&[0.0, 10.0], &[LEAF_MOVE_EPS_MM * 0.5, 10.0]],
            &[0.0, 1.0],
            Some(10.0),
        );
        assert_eq!(dynamics(&b).segments[0].fastest[0], None);
        // …but the layer was measured, so its speed is a real 0, not a gap.
        assert!(dynamics(&b).segments[0].leaves_still[0]);
        // …and the layer count still says the layer exists.
        assert_eq!(dynamics(&b).layers, 1);
        let _ = one_layer("MLCX", 1, 10.0);
    }

    /// A 12° arc in three 4° segments, with the given cumulative meterset.
    fn three_segment_arc(cum: &[f32], mu: f32) -> BeamDynamics {
        let b = arc_with(12.0, &[&[0.0], &[0.0], &[0.0], &[0.0]], cum, Some(mu));
        dynamics(&b)
    }

    /// Time a `(deg, °/s)` polyline takes between two angles. Each piece is a
    /// linear-in-time ramp, so its time is dθ over its mean speed.
    fn seconds_between(line: &[(f32, f32)], from: f32, to: f32) -> f32 {
        line.windows(2)
            .filter(|w| w[0].0 >= from - 1e-4 && w[1].0 <= to + 1e-4)
            .map(|w| (w[1].0 - w[0].0) / ((w[0].1 + w[1].1) * 0.5))
            .sum()
    }

    #[test]
    fn the_speed_curve_is_continuous_and_never_overshoots() {
        // 30 MU over 3 × 4°, split 10/5/15 MU: 1 s, 0.5 s, 1.5 s at 600 MU/min,
        // so 4, 8 and 2.67 °/s means.
        let d = three_segment_arc(&[0.0, 1.0 / 3.0, 0.5, 1.0], 30.0);
        let curve = d.gantry_speed_profile(600.0, 50.0);
        assert_eq!(curve.len(), 1, "one unbroken curve");
        let line = &curve[0];
        // No jumps: consecutive points never differ by more than a ramp sample.
        for w in line.windows(2) {
            assert!((w[1].1 - w[0].1).abs() < 1.0, "{w:?}");
            assert!(w[1].0 >= w[0].0 - 1e-4, "angle runs forward: {w:?}");
        }
        // Each segment still reaches its own mean, and nothing goes beyond the
        // range of the means — a fast plateau does not get a spike at its ends.
        let means: Vec<f32> = (0..3)
            .map(|i| d.gantry_deg_per_s(i, 600.0).unwrap())
            .collect();
        let (lo, hi) = (2.0 / 0.75, 8.0);
        for &(_, v) in line {
            assert!(v >= lo - 1e-3 && v <= hi + 1e-3, "{v} outside {lo}..{hi}");
        }
        for (i, g) in d.segments.iter().enumerate() {
            let mid = (g.deg_from + g.deg_to) * 0.5;
            let near = line
                .iter()
                .min_by(|a, b| (a.0 - mid).abs().total_cmp(&(b.0 - mid).abs()))
                .unwrap();
            // The plateau is a straight line between the ramps; interpolate it.
            let got = line
                .windows(2)
                .find(|w| w[0].0 <= mid && w[1].0 >= mid)
                .map(|w| w[0].1 + (w[1].1 - w[0].1) * (mid - w[0].0) / (w[1].0 - w[0].0))
                .unwrap_or(near.1);
            assert!(
                (got - means[i]).abs() < 1e-3,
                "segment {i}: {got} vs {}",
                means[i]
            );
        }
        // What one side of a ramp loses, the other largely gains back.
        let total: f32 = (0..3).map(|i| d.seconds_at(i, 600.0).unwrap()).sum();
        let got = seconds_between(line, d.segments[0].deg_from, d.segments[2].deg_to);
        assert!((got - total).abs() < 0.02 * total, "{got} vs {total}");
    }

    #[test]
    fn a_too_short_segment_ramps_harder_rather_than_breaking() {
        let d = three_segment_arc(&[0.0, 1.0 / 3.0, 0.5, 1.0], 30.0);
        // 0.1 °/s² cannot possibly change speed within a segment.
        let curve = d.gantry_speed_profile(600.0, 0.1);
        assert_eq!(curve.len(), 1);
        let line = &curve[0];
        assert!((line[0].0 - d.segments[0].deg_from).abs() < 1e-3);
        assert!((line.last().unwrap().0 - d.segments[2].deg_to).abs() < 1e-3);
    }

    #[test]
    fn a_beam_off_segment_is_bridged_not_a_gap() {
        // 10 / 0 / 10 MU over 3 × 4°: the middle segment turns with the beam off.
        let d = three_segment_arc(&[0.0, 0.5, 0.5, 1.0], 20.0);
        assert_eq!(d.gantry_deg_per_s(1, 600.0), None);
        let curve = d.gantry_speed_profile(600.0, 50.0);
        assert_eq!(curve.len(), 1, "one unbroken curve: {curve:?}");
        let line = &curve[0];
        assert!((line[0].0 - d.segments[0].deg_from).abs() < 1e-3);
        assert!((line.last().unwrap().0 - d.segments[2].deg_to).abs() < 1e-3);
    }

    #[test]
    fn no_time_model_means_no_curve() {
        let b = arc_with(4.0, &[&[0.0], &[0.0]], &[0.0, 1.0], None);
        assert!(dynamics(&b).gantry_speed_profile(600.0, 10.0).is_empty());
    }
}
