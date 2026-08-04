#[derive(Debug, Clone)]
pub struct RtPlan {
    pub label: String,
    /// RT Plan Description (300A,0004). Empty when absent.
    pub description: String,
    /// What the plan says about the site it treats, if anything.
    pub site: PlanSite,
    /// SOP Instance UID (0008,0018) of the plan object. Empty when the plan was
    /// parsed from an object that carries none.
    pub sop_instance_uid: String,
    /// RT Plan Date/Time (300A,0006 / 300A,0007), already formatted for display
    /// (`YYYY-MM-DD HH:MM:SS`). Empty when the plan carries neither.
    pub datetime: String,
    pub beams: Vec<RtPlanBeam>,
    /// The plan object's own Patient module. Carried so a view with no loaded
    /// image volume — the standalone MLC viewer — can still draw the room's
    /// figure for the right body. All fields empty when the plan states none.
    pub patient: PlanPatient,
    /// Dose references of structure type COORDINATES (300A,0014) that carry a
    /// point (300A,0018) — plain points in patient space, shown in the MPR
    /// viewer next to the isocenters. Empty when the plan has none.
    pub dose_ref_points: Vec<RtDoseRefPoint>,
}

/// Patient identity as written in the plan object (0010,xxxx). Display-free —
/// it exists so a viewer that has nothing but the plan can still say who the
/// plan is for.
#[derive(Debug, Clone, Default)]
pub struct PlanPatient {
    pub name: String,
    pub id: String,
    /// Raw DICOM date string (YYYYMMDD).
    pub birth_date: String,
    pub sex: String,
}

/// The site the plan states outright — all of it optional, and commonly absent.
///
/// Three tags say this, from three different eras of the standard, and a plan
/// may carry any, all or none of them:
///
/// - **Treatment Site (3010,0077)**, current, but native to the
///   second-generation RT objects (RT Physician Intent / RT Prescription);
///   vendors do write it into classic RTPLAN objects.
/// - **Treatment Site Code Sequence (3010,0078)**, the coded form.
/// - **Treatment Sites (300A,000B)**, *retired*, but it was the RT General Plan
///   module's own field for exactly this and older output still carries it.
///
/// Treatment Protocols (300A,0009) is folded into [`Self::text`]: it is not a
/// site field, but a protocol name carries the site often enough to be worth
/// the same look (`Prostate 60/20`).
#[derive(Debug, Clone, Default)]
pub struct PlanSite {
    /// Free text, in whatever language and abbreviation the department uses.
    pub text: Vec<String>,
    /// Coded entries, in sequence order.
    pub codes: Vec<PlanSiteCode>,
}

impl PlanSite {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.codes.is_empty()
    }
}

/// One Treatment Site Code Sequence item.
#[derive(Debug, Clone)]
pub struct PlanSiteCode {
    /// Coding Scheme Designator (0008,0102) — `SCT`, the retired `SRT`, …
    pub scheme: String,
    /// Code Value (0008,0100).
    pub value: String,
    /// Code Meaning (0008,0104). The human-readable term, and — being a
    /// controlled vocabulary — the most reliable free text in the whole plan.
    pub meaning: String,
}

/// A Dose Reference Sequence (300A,0010) item of structure type COORDINATES:
/// a bare point in patient space, without an ROI or a volume behind it.
#[derive(Debug, Clone)]
pub struct RtDoseRefPoint {
    /// Dose Reference Number (300A,0012).
    pub number: i32,
    /// Dose Reference Description (300A,0016). May be empty.
    pub description: String,
    /// Dose Reference Point Coordinates (300A,0018), patient LPS mm.
    pub point_mm: [f32; 3],
    /// Dose accumulated at this reference over the whole plan, in Gy — the same
    /// value the DoseReference Viewer shows (see `DoseReferenceEntry`). `None`
    /// when no beam dose could be attributed to the reference.
    pub calculated_dose_gy: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct RtPlanBeam {
    pub number: i32,
    pub name: String,
    pub description: String,
    pub treatment_machine_name: String,
    pub source_axis_distance_mm: Option<f32>,
    pub treatment_delivery_type: String,
    pub mlc: Option<RtMlcDefinition>,
    pub control_points: Vec<RtControlPoint>,
    /// FinalCumulativeMetersetWeight (300A,010E) — the denominator that turns the
    /// per-control-point cumulative weights into fractions of the beam.
    pub final_cumulative_meterset_weight: Option<f32>,
    /// BeamMeterset (300A,0086) in MU, from the fraction group's Referenced Beam
    /// Sequence. Absent for plans that carry no fraction scheme.
    pub beam_meterset: Option<f32>,
    /// BeamDose (300A,0084) per fraction, in Gy.
    pub beam_dose_gy: Option<f32>,
    /// NumberOfFractionsPlanned (300A,0078) of the fraction group this beam is
    /// referenced from.
    pub fractions: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct RtControlPoint {
    pub index: usize,
    pub gantry_angle_deg: f32,
    pub gantry_rotation_direction: String,
    pub collimator_angle_deg: f32,
    pub patient_support_angle_deg: f32,
    pub isocenter_mm: Option<[f32; 3]>,
    pub jaws_x_mm: Option<[f32; 2]>,
    pub jaws_y_mm: Option<[f32; 2]>,
    pub mlc_leaf_positions_mm: Option<Vec<f32>>,
    /// CumulativeMetersetWeight (300A,0134), as written — normalise by the beam's
    /// `final_cumulative_meterset_weight`, not by assuming it runs 0..1.
    pub cumulative_meterset_weight: Option<f32>,
    /// The largest CumulativeDoseReferenceCoefficient (300A,010C) across this
    /// control point's Referenced Dose Reference Sequence. A monotone 0..1 dose
    /// weight, used only when the meterset weights are missing.
    pub cumulative_dose_ref_coeff: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct RtMlcDefinition {
    pub device_type: String,
    pub leaf_boundaries_mm: Vec<f32>,
}

// ── Per-segment meterset ─────────────────────────────────────────────────────

/// What the numbers in [`SegmentMeterset::per_segment`] mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetersetUnit {
    /// Monitor units — BeamMeterset was available.
    Mu,
    /// Fraction of the beam's total meterset; the values sum to 1.
    FractionOfBeam,
}

/// Which attribute the weights came from. The UI surfaces anything but
/// `MetersetWeight` so a physicist knows the numbers are a substitute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetersetSource {
    /// CumulativeMetersetWeight (300A,0134) — the authoritative source.
    MetersetWeight,
    /// CumulativeDoseReferenceCoefficient (300A,010C) — a dose-weight stand-in.
    DoseReferenceCoefficient,
    /// Nothing usable in the plan; every segment was given an equal share.
    Uniform,
}

/// Largest value in a cumulative series, or 0 for an empty one.
fn series_max(w: &[f32]) -> f32 {
    w.iter().fold(0.0_f32, |a, &b| a.max(b))
}

/// The meterset delivered in each segment `i → i+1` of a beam.
#[derive(Debug, Clone)]
pub struct SegmentMeterset {
    /// One entry per segment, so `control_points.len() - 1` entries.
    pub per_segment: Vec<f32>,
    pub unit: MetersetUnit,
    pub source: MetersetSource,
}

impl SegmentMeterset {
    pub fn total(&self) -> f32 {
        self.per_segment.iter().sum()
    }
}

impl RtPlanBeam {
    /// Resolves how much beam is delivered between each pair of control points.
    ///
    /// The fallback ladder is CumulativeMetersetWeight → the cumulative dose
    /// reference coefficient → an equal share per segment, and it lives here so
    /// that no caller re-derives it. Scaling to MU needs BeamMeterset, which
    /// comes from the fraction group; without it the result is a fraction of the
    /// beam and [`MetersetUnit`] says so.
    ///
    /// Cumulative weights must not decrease. A plan that violates that is
    /// malformed, so the offending segment is clamped to zero rather than
    /// subtracting meterset back out of the beam.
    pub fn segment_meterset(&self) -> SegmentMeterset {
        let n_seg = self.control_points.len().saturating_sub(1);
        if n_seg == 0 {
            return SegmentMeterset {
                per_segment: Vec::new(),
                unit: MetersetUnit::FractionOfBeam,
                source: MetersetSource::Uniform,
            };
        }

        // Both candidate sources are cumulative series over the control points,
        // normalised by the value the series ends at. The divisor is the larger
        // of the declared total and the series maximum: the declared value is
        // authoritative, but a malformed series that overshoots it must not
        // normalise to more than the beam's whole meterset.
        let from_weights = self
            .collect_cumulative(|cp| cp.cumulative_meterset_weight)
            .map(|w| {
                let declared = self.final_cumulative_meterset_weight.unwrap_or(0.0);
                let denom = declared.max(series_max(&w));
                (w, denom, MetersetSource::MetersetWeight)
            });
        let from_coeff = || {
            self.collect_cumulative(|cp| cp.cumulative_dose_ref_coeff)
                .map(|w| {
                    let denom = series_max(&w);
                    (w, denom, MetersetSource::DoseReferenceCoefficient)
                })
        };

        let resolved = from_weights
            .or_else(from_coeff)
            .and_then(|(w, denom, src)| {
                // A flat series carries no information — treat it as missing rather
                // than dividing by (near) zero and producing an all-zero fluence.
                if denom <= 1e-6 {
                    return None;
                }
                let per_segment: Vec<f32> = w
                    .windows(2)
                    .map(|p| ((p[1] - p[0]) / denom).max(0.0))
                    .collect();
                (per_segment.iter().sum::<f32>() > 1e-6).then_some((per_segment, src))
            });

        let (mut per_segment, source) = resolved.unwrap_or_else(|| {
            log::warn!(
                "[rtplan] beam '{}': no usable cumulative meterset weights; \
                 assuming an equal share across {} segments",
                self.name,
                n_seg
            );
            (vec![1.0 / n_seg as f32; n_seg], MetersetSource::Uniform)
        });

        let unit = match self.beam_meterset.filter(|m| *m > 0.0) {
            Some(mu) => {
                for v in &mut per_segment {
                    *v *= mu;
                }
                MetersetUnit::Mu
            }
            None => MetersetUnit::FractionOfBeam,
        };

        SegmentMeterset {
            per_segment,
            unit,
            source,
        }
    }

    /// Collects a per-control-point cumulative value, but only when *every*
    /// control point carries it — a partially populated series cannot be
    /// differenced meaningfully.
    fn collect_cumulative(&self, get: impl Fn(&RtControlPoint) -> Option<f32>) -> Option<Vec<f32>> {
        self.control_points.iter().map(get).collect()
    }

    /// Which MLC leaves move somewhere in this beam.
    ///
    /// One flag per entry of [`RtControlPoint::mlc_leaf_positions_mm`] (bank A
    /// then bank B), true when the leaf's position differs from its position at
    /// the first control point in at least one later one. Leaves that stay
    /// parked for the whole beam carry no information, so a view may hide them.
    ///
    /// `None` means *show everything*, because no leaf can be called static:
    /// fewer than two control points carry leaf positions, their lengths
    /// disagree, or the MLC never moves at all (a static field, where hiding
    /// the static leaves would empty the view).
    pub fn moving_leaves(&self) -> Option<Vec<bool>> {
        let mut per_cp = self
            .control_points
            .iter()
            .filter_map(|cp| cp.mlc_leaf_positions_mm.as_deref());
        let first = per_cp.next()?;
        let mut moving = vec![false; first.len()];
        let mut any = false;
        for positions in per_cp {
            if positions.len() != first.len() {
                return None;
            }
            for (i, (&p, &p0)) in positions.iter().zip(first).enumerate() {
                if (p - p0).abs() > LEAF_MOVE_EPS_MM {
                    moving[i] = true;
                    any = true;
                }
            }
        }
        any.then_some(moving)
    }
}

/// Below this two leaf positions count as the same (mm) — the precision leaf
/// positions are read and displayed at.
pub const LEAF_MOVE_EPS_MM: f32 = 0.05;

// ── Gantry trajectory ────────────────────────────────────────────────────────

/// A stretch of control points over which the gantry turns one way.
///
/// `start`/`end` index into [`BeamTrajectory::deg`]; `sweep_deg` is the signed
/// rotation across the run (positive = CW / increasing gantry angle).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Run {
    pub start: usize,
    pub end: usize,
    pub sweep_deg: f32,
}

/// The gantry angle of a beam over its control points, *unwrapped* into a
/// continuous series.
///
/// The raw `GantryAngle` of each control point is confined to 0–360 and so says
/// nothing about which way the gantry travelled between two control points — an
/// arc from 181° to 179° is a 2° nudge or a 358° sweep depending on
/// `GantryRotationDirection`. `deg` resolves that: it starts at the first
/// control point's raw angle and accumulates the signed per-segment rotation, so
/// it may leave the 0–360 range (181 → 539) and it may reverse when a
/// non-conforming plan swings the gantry back. Feed its values straight to
/// `bev::beam_direction`, which is periodic and does not care about the range.
#[derive(Debug, Clone, Default)]
pub struct BeamTrajectory {
    /// Unwrapped gantry angle, one entry per control point.
    pub deg: Vec<f32>,
    /// Couch (patient support) angle, one entry per control point.
    pub couch_deg: Vec<f32>,
    /// Monotone runs; a new run begins wherever the direction of travel flips.
    /// Empty for a static beam.
    pub runs: Vec<Run>,
}

/// Below this the gantry counts as stationary between two control points.
const MOVE_EPS: f32 = 1e-3;

/// Wraps a raw angle difference into (-180, 180].
fn wrap_signed(diff: f32) -> f32 {
    let mut d = diff % 360.0;
    if d > 180.0 {
        d -= 360.0;
    }
    if d <= -180.0 {
        d += 360.0;
    }
    d
}

/// Normalised `GantryRotationDirection`. DICOM (300A,011F) defines exactly
/// `CW`, `CC` and `NONE`; anything else is treated as undeclared.
fn declared_dir(cp: &RtControlPoint) -> Option<i8> {
    match cp
        .gantry_rotation_direction
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "CW" => Some(1),
        "CC" => Some(-1),
        _ => None,
    }
}

impl RtPlanBeam {
    /// Unwraps the gantry angle across every control point.
    ///
    /// Per segment (control point `i` → `i+1`) the direction declared on `i`
    /// decides the sign; `NONE` or a missing direction falls back to the nearest
    /// neighbouring segment that does declare one, and finally to the shortest
    /// path. That fallback is what makes plans work whose first control point
    /// says `NONE` and only declares the direction from the second one on —
    /// non-conforming (IHE-RO TPPC requires it on the first), but common enough
    /// in the wild.
    ///
    /// A declared direction implying more than a half turn in a single segment
    /// is taken at face value in a sparsely sampled beam — a two-point arc
    /// encodes its whole sweep that way. In a densely sampled beam it cannot be
    /// real: the hardware path would have been sampled, so the same figure means
    /// a mislabelled direction and the shortest path is used instead.
    pub fn gantry_trajectory(&self) -> BeamTrajectory {
        let cps = &self.control_points;
        if cps.is_empty() {
            return BeamTrajectory::default();
        }

        let couch_deg: Vec<f32> = cps.iter().map(|cp| cp.patient_support_angle_deg).collect();
        let mut deg = Vec::with_capacity(cps.len());
        deg.push(cps[0].gantry_angle_deg);
        if cps.len() == 1 {
            return BeamTrajectory {
                deg,
                couch_deg,
                runs: Vec::new(),
            };
        }

        // Directions declared per segment, before any fallback.
        let declared: Vec<Option<i8>> = cps[..cps.len() - 1].iter().map(declared_dir).collect();
        let diffs: Vec<f32> = cps
            .windows(2)
            .map(|w| wrap_signed(w[1].gantry_angle_deg - w[0].gantry_angle_deg))
            .collect();

        // A beam sampled this finely cannot legitimately jump half a turn in one
        // segment; below the threshold a big step is how a sparse arc is encoded.
        const DENSE_SEGMENTS: usize = 8;
        let dense = diffs.iter().filter(|d| d.abs() > MOVE_EPS).count() >= DENSE_SEGMENTS;
        let mut warned = false;

        for (i, &diff) in diffs.iter().enumerate() {
            // Undeclared segments borrow the nearest neighbour's direction; a
            // segment that does not move needs no direction at all.
            let dir = declared[i].or_else(|| {
                if diff.abs() <= MOVE_EPS {
                    return None;
                }
                let before = declared[..i].iter().rev().find_map(|d| *d);
                before.or_else(|| declared[i + 1..].iter().find_map(|d| *d))
            });

            let mut delta = match dir {
                Some(1) if diff < 0.0 => diff + 360.0,
                Some(-1) if diff > 0.0 => diff - 360.0,
                _ => diff,
            };

            if dense && delta.abs() > 180.0 {
                if !warned {
                    log::warn!(
                        "[rtplan] beam '{}' cp {}: rotation direction implies a {:.1}° step \
                         across {} control points; using the {:.1}° shortest path instead",
                        self.name,
                        i,
                        delta,
                        cps.len(),
                        diff,
                    );
                    warned = true;
                }
                delta = diff;
            }

            deg.push(deg[i] + delta);
        }

        let runs = build_runs(&deg);
        BeamTrajectory {
            deg,
            couch_deg,
            runs,
        }
    }
}

/// Splits an unwrapped angle series into monotone runs, ignoring segments that
/// do not move. Returns empty when the gantry never turns.
fn build_runs(deg: &[f32]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut start = 0usize;
    let mut sign = 0i8;

    for i in 0..deg.len().saturating_sub(1) {
        let step = deg[i + 1] - deg[i];
        if step.abs() < MOVE_EPS {
            continue;
        }
        let s = if step > 0.0 { 1 } else { -1 };
        if sign == 0 {
            // First movement of the beam: the run starts here, not at index 0,
            // so leading stationary control points are not drawn as a turn.
            start = i;
            sign = s;
        } else if s != sign {
            runs.push(Run {
                start,
                end: i,
                sweep_deg: deg[i] - deg[start],
            });
            start = i;
            sign = s;
        }
    }

    if sign != 0 {
        let end = deg.len() - 1;
        runs.push(Run {
            start,
            end,
            sweep_deg: deg[end] - deg[start],
        });
    }
    runs
}

impl BeamTrajectory {
    /// True when the gantry actually turns (more than 1° of travel in total).
    pub fn is_arc(&self) -> bool {
        self.traveled_deg() > 1.0
    }

    /// Total path length in degrees — the sum of every run, direction ignored.
    /// An arc that swings out and back reports both legs.
    pub fn traveled_deg(&self) -> f32 {
        self.runs.iter().map(|r| r.sweep_deg.abs()).sum()
    }

    /// Signed rotation from the first to the last control point. Cancels out for
    /// an arc that returns to its start.
    pub fn net_sweep_deg(&self) -> f32 {
        match (self.deg.first(), self.deg.last()) {
            (Some(f), Some(l)) => l - f,
            _ => 0.0,
        }
    }

    /// Raw (0–360) gantry angle at a control point, for display.
    pub fn wrapped_at(&self, i: usize) -> f32 {
        self.deg.get(i).map(|d| d.rem_euclid(360.0)).unwrap_or(0.0)
    }

    /// Samples control points `start..=end` as `(gantry_deg, couch_deg)` pairs no
    /// more than `step_deg` of gantry rotation apart, interpolating the couch
    /// alongside so non-coplanar arcs follow the real path. The control point
    /// angles themselves are always included, so nothing is cut across.
    pub fn sample_range(&self, start: usize, end: usize, step_deg: f32) -> Vec<(f32, f32)> {
        let step = step_deg.max(0.1);
        let end = end.min(self.deg.len().saturating_sub(1));
        let mut out = Vec::new();
        if self.deg.is_empty() || start > end {
            return out;
        }
        out.push((self.deg[start], self.couch_deg[start]));
        for i in start..end {
            let (a, b) = (self.deg[i], self.deg[i + 1]);
            let (ca, cb) = (self.couch_deg[i], self.couch_deg[i + 1]);
            let n = ((b - a).abs() / step).ceil().max(1.0) as usize;
            for k in 1..=n {
                let t = k as f32 / n as f32;
                out.push((a + (b - a) * t, ca + (cb - ca) * t));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beam(name: &str, cps: &[(f32, &str)]) -> RtPlanBeam {
        RtPlanBeam {
            number: 1,
            name: name.to_owned(),
            description: String::new(),
            treatment_machine_name: String::new(),
            source_axis_distance_mm: Some(1000.0),
            treatment_delivery_type: "TREATMENT".to_owned(),
            mlc: None,
            control_points: cps
                .iter()
                .enumerate()
                .map(|(i, &(g, d))| RtControlPoint {
                    index: i,
                    gantry_angle_deg: g,
                    gantry_rotation_direction: d.to_owned(),
                    collimator_angle_deg: 0.0,
                    patient_support_angle_deg: 0.0,
                    isocenter_mm: Some([0.0, 0.0, 0.0]),
                    jaws_x_mm: None,
                    jaws_y_mm: None,
                    mlc_leaf_positions_mm: None,
                    cumulative_meterset_weight: None,
                    cumulative_dose_ref_coeff: None,
                })
                .collect(),
            final_cumulative_meterset_weight: None,
            beam_meterset: None,
            beam_dose_gy: None,
            fractions: None,
        }
    }

    /// Attaches a cumulative meterset series (one value per control point) and
    /// the beam MU, so meterset resolution can be exercised without a fixture.
    fn with_weights(mut b: RtPlanBeam, cum: &[f32], mu: Option<f32>) -> RtPlanBeam {
        for (cp, &w) in b.control_points.iter_mut().zip(cum) {
            cp.cumulative_meterset_weight = Some(w);
        }
        b.final_cumulative_meterset_weight = cum.last().copied();
        b.beam_meterset = mu;
        b
    }

    /// Attaches one leaf-position vector per control point (bank A then bank B,
    /// as DICOM writes them).
    fn with_leaves(mut b: RtPlanBeam, per_cp: &[&[f32]]) -> RtPlanBeam {
        for (cp, p) in b.control_points.iter_mut().zip(per_cp) {
            cp.mlc_leaf_positions_mm = Some(p.to_vec());
        }
        b
    }

    /// Dense arc from `first` to `last`, `n` control points, direction declared
    /// from the second control point on — the shape Varian writes.
    fn dense_arc(first: f32, sweep: f32, n: usize, dir: &str) -> RtPlanBeam {
        let mut cps = vec![(first, "NONE")];
        for i in 1..n {
            let t = (i - 1) as f32 / (n - 2) as f32;
            cps.push(((first + sweep * t).rem_euclid(360.0), dir));
        }
        // The last control point declares NONE again, as in real plans.
        let last = cps.len() - 1;
        cps[last].1 = "NONE";
        beam("arc", &cps)
    }

    #[test]
    fn leading_none_does_not_collapse_a_full_arc() {
        // 181° → 179° clockwise: the long way round, not a 2° nudge.
        let t = dense_arc(181.0, 358.0, 176, "CW").gantry_trajectory();
        assert!((t.net_sweep_deg() - 358.0).abs() < 0.5, "{t:?}");
        assert!((t.traveled_deg() - 358.0).abs() < 0.5);
        assert_eq!(t.runs.len(), 1);
        assert!((t.wrapped_at(t.deg.len() - 1) - 179.0).abs() < 0.5);
        assert!(t.is_arc());
    }

    #[test]
    fn counter_clockwise_mirrors() {
        let t = dense_arc(179.0, -358.0, 176, "CC").gantry_trajectory();
        assert!((t.net_sweep_deg() + 358.0).abs() < 0.5, "{t:?}");
        assert_eq!(t.runs.len(), 1);
        assert!((t.wrapped_at(t.deg.len() - 1) - 181.0).abs() < 0.5);
    }

    #[test]
    fn two_point_arc_trusts_its_direction() {
        // The whole sweep in a single segment — the sparse encoding, where a
        // step past 180° is legitimate and must not be second-guessed.
        let t = beam("sparse", &[(181.0, "CW"), (179.0, "NONE")]).gantry_trajectory();
        assert!((t.net_sweep_deg() - 358.0).abs() < 0.01, "{t:?}");
        assert_eq!(t.runs.len(), 1);
    }

    #[test]
    fn sparse_arc_keeps_large_steps() {
        let t =
            beam("sparse3", &[(181.0, "CW"), (300.0, "CW"), (179.0, "NONE")]).gantry_trajectory();
        assert!((t.net_sweep_deg() - 358.0).abs() < 0.01, "{t:?}");
        assert_eq!(t.runs.len(), 1);
    }

    #[test]
    fn swing_back_reports_both_legs() {
        // Out clockwise, then back counter-clockwise to the start.
        let mut cps: Vec<(f32, &str)> = (0..=10).map(|i| (i as f32 * 10.0, "CW")).collect();
        cps.extend((0..10).rev().map(|i| (i as f32 * 10.0, "CC")));
        let t = beam("swing", &cps).gantry_trajectory();
        assert_eq!(t.runs.len(), 2, "{:?}", t.runs);
        assert!((t.runs[0].sweep_deg - 100.0).abs() < 0.01);
        assert!((t.runs[1].sweep_deg + 100.0).abs() < 0.01);
        assert!((t.traveled_deg() - 200.0).abs() < 0.01);
        assert!(t.net_sweep_deg().abs() < 0.01);
        assert!(t.is_arc());
    }

    #[test]
    fn static_beam_is_not_an_arc() {
        let t = beam("static", &[(45.0, "NONE"), (45.0, "NONE")]).gantry_trajectory();
        assert!(!t.is_arc());
        assert!(t.runs.is_empty());
        assert!(t.net_sweep_deg().abs() < 0.01);
    }

    #[test]
    fn dense_beam_rejects_a_mislabelled_direction() {
        // Small clockwise steps with one segment wrongly marked CC: taken at
        // face value that segment would add a spurious ~-358°.
        let mut cps: Vec<(f32, &str)> = (0..=20).map(|i| (i as f32 * 2.0, "CW")).collect();
        cps[10].1 = "CC";
        let t = beam("mislabelled", &cps).gantry_trajectory();
        assert!((t.net_sweep_deg() - 40.0).abs() < 0.01, "{t:?}");
        assert_eq!(t.runs.len(), 1);
    }

    // ── Segment meterset ─────────────────────────────────────────────────────

    #[test]
    fn meterset_weights_difference_into_segments() {
        let b = with_weights(
            beam("mu", &[(0.0, "NONE"), (0.0, "NONE"), (0.0, "NONE")]),
            &[0.0, 0.25, 1.0],
            Some(400.0),
        );
        let m = b.segment_meterset();
        assert_eq!(m.source, MetersetSource::MetersetWeight);
        assert_eq!(m.unit, MetersetUnit::Mu);
        assert_eq!(m.per_segment.len(), 2);
        assert!((m.per_segment[0] - 100.0).abs() < 0.01, "{m:?}");
        assert!((m.per_segment[1] - 300.0).abs() < 0.01);
        assert!((m.total() - 400.0).abs() < 0.01);
    }

    #[test]
    fn weights_are_normalised_by_the_final_weight_not_assumed_to_be_one() {
        // A plan whose weights run 0..100 rather than 0..1.
        let mut b = with_weights(
            beam("scaled", &[(0.0, "NONE"), (0.0, "NONE")]),
            &[0.0, 100.0],
            Some(250.0),
        );
        b.final_cumulative_meterset_weight = Some(100.0);
        let m = b.segment_meterset();
        assert!((m.per_segment[0] - 250.0).abs() < 0.01, "{m:?}");
    }

    #[test]
    fn without_beam_meterset_the_unit_is_relative() {
        let b = with_weights(
            beam("rel", &[(0.0, "NONE"), (0.0, "NONE")]),
            &[0.0, 1.0],
            None,
        );
        let m = b.segment_meterset();
        assert_eq!(m.unit, MetersetUnit::FractionOfBeam);
        assert!((m.total() - 1.0).abs() < 0.01);
    }

    #[test]
    fn falls_back_to_the_dose_reference_coefficient() {
        let mut b = beam("coeff", &[(0.0, "NONE"), (0.0, "NONE"), (0.0, "NONE")]);
        for (cp, w) in b.control_points.iter_mut().zip([0.0, 0.4, 1.0]) {
            cp.cumulative_dose_ref_coeff = Some(w);
        }
        b.beam_meterset = Some(100.0);
        let m = b.segment_meterset();
        assert_eq!(m.source, MetersetSource::DoseReferenceCoefficient);
        assert!((m.per_segment[0] - 40.0).abs() < 0.01, "{m:?}");
        assert!((m.per_segment[1] - 60.0).abs() < 0.01);
    }

    #[test]
    fn no_weights_at_all_gives_an_equal_share() {
        let b = beam("none", &[(0.0, "NONE"), (0.0, "NONE"), (0.0, "NONE")]);
        let m = b.segment_meterset();
        assert_eq!(m.source, MetersetSource::Uniform);
        assert_eq!(m.per_segment.len(), 2);
        assert!((m.per_segment[0] - 0.5).abs() < 0.01, "{m:?}");
    }

    #[test]
    fn a_flat_weight_series_is_treated_as_missing() {
        // Every CP reports the same cumulative weight: no information, and
        // dividing by the (zero) span would yield an all-zero beam.
        let b = with_weights(
            beam("flat", &[(0.0, "NONE"), (0.0, "NONE")]),
            &[1.0, 1.0],
            Some(80.0),
        );
        let m = b.segment_meterset();
        assert_eq!(m.source, MetersetSource::Uniform);
        assert!((m.total() - 80.0).abs() < 0.01, "{m:?}");
    }

    #[test]
    fn a_decreasing_weight_is_clamped_and_never_over_delivers() {
        // Malformed: the series peaks at 0.8 and then falls back to 0.6, so the
        // declared total (0.6) is inconsistent with the data. The dip must not
        // subtract meterset, and normalising must not push the beam past its MU.
        let b = with_weights(
            beam("bad", &[(0.0, "NONE"), (0.0, "NONE"), (0.0, "NONE")]),
            &[0.0, 0.8, 0.6],
            Some(100.0),
        );
        let m = b.segment_meterset();
        assert!(m.per_segment.iter().all(|&v| v >= 0.0), "{m:?}");
        assert!(m.total() <= 100.01, "over-delivered: {m:?}");
        assert!((m.per_segment[0] - 100.0).abs() < 0.01, "{m:?}");
    }

    #[test]
    fn a_partial_weight_series_does_not_count() {
        // Only some control points carry the weight: differencing it would
        // silently invent segment metersets.
        let mut b = beam("partial", &[(0.0, "NONE"), (0.0, "NONE"), (0.0, "NONE")]);
        b.control_points[0].cumulative_meterset_weight = Some(0.0);
        b.control_points[2].cumulative_meterset_weight = Some(1.0);
        assert_eq!(b.segment_meterset().source, MetersetSource::Uniform);
    }

    // ── Moving leaves ────────────────────────────────────────────────────────

    #[test]
    fn only_the_leaves_that_travel_are_reported_as_moving() {
        // Two leaf pairs; the first sweeps open, the second stays parked closed.
        let b = with_leaves(
            beam("mlc", &[(0.0, "NONE"), (0.0, "NONE"), (0.0, "NONE")]),
            &[
                &[-10.0, 0.0, 10.0, 0.0],
                &[-20.0, 0.0, 20.0, 0.0],
                &[-30.0, 0.0, 30.0, 0.0],
            ],
        );
        assert_eq!(b.moving_leaves(), Some(vec![true, false, true, false]));
    }

    #[test]
    fn jitter_below_the_displayed_precision_is_still_parked() {
        let b = with_leaves(
            beam("jitter", &[(0.0, "NONE"), (0.0, "NONE")]),
            &[&[-10.0, 5.0], &[-10.02, 5.5]],
        );
        assert_eq!(b.moving_leaves(), Some(vec![false, true]));
    }

    #[test]
    fn a_beam_whose_mlc_never_moves_hides_nothing() {
        let b = with_leaves(
            beam("frozen", &[(0.0, "NONE"), (0.0, "NONE")]),
            &[&[-10.0, 10.0], &[-10.0, 10.0]],
        );
        assert_eq!(b.moving_leaves(), None);
    }

    #[test]
    fn a_single_control_point_hides_nothing() {
        let b = with_leaves(beam("one", &[(0.0, "NONE")]), &[&[-10.0, 10.0]]);
        assert_eq!(b.moving_leaves(), None);
    }

    #[test]
    fn disagreeing_leaf_counts_hide_nothing() {
        // Malformed: the banks cannot be compared index by index, so no leaf may
        // be called static.
        let b = with_leaves(
            beam("ragged", &[(0.0, "NONE"), (0.0, "NONE")]),
            &[&[-10.0, 10.0], &[-10.0, 0.0, 10.0, 0.0]],
        );
        assert_eq!(b.moving_leaves(), None);
    }

    #[test]
    fn a_beam_without_leaf_data_hides_nothing() {
        assert_eq!(
            beam("nomlc", &[(0.0, "NONE"), (0.0, "NONE")]).moving_leaves(),
            None
        );
    }

    #[test]
    fn sampling_subdivides_and_keeps_the_ends() {
        let t = beam("sparse", &[(181.0, "CW"), (179.0, "NONE")]).gantry_trajectory();
        let pts = t.sample_range(0, t.deg.len() - 1, 5.0);
        assert_eq!(pts.len(), 73); // 358° / 5° → 72 steps + the start point
        assert!((pts[0].0 - 181.0).abs() < 0.01);
        assert!((pts[pts.len() - 1].0 - 539.0).abs() < 0.01);
    }
}
