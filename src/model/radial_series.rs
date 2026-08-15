//! Detecting a **radial** (spoke) image series.
//!
//! Most series are a stack: parallel slices sharing one orientation, translated
//! along the slice normal. A radial series is not. Its images all *contain* a
//! common axis and are rotated about it like the spokes of a wheel — the
//! planning geometry used for hip labrum, shoulder, breast and rotational
//! cardiac studies.
//!
//! Nothing in the DICOM header says so. The signature is purely geometric: one
//! of the two `ImageOrientationPatient` direction cosines is *identical* on
//! every instance (that is the rotation axis) while the other sweeps around it
//! in even angular steps. `SliceLocation` and `ImagePositionPatient · normal`
//! are meaningless for such data — they are not monotonic — so any attempt to
//! order a radial series as a stack scrambles it, and no volume exists to
//! reconstruct.
//!
//! [`detect_radial`] therefore exists to keep radial data *out* of the MPR
//! viewer and route it to one that shows it as what it is.

use super::raw_frame::RawFrame;

/// Picks one of the two direction-cosine triplets out of an IOP.
type CosineSlot = fn(&[f32; 6]) -> [f32; 3];

// ── Thresholds ───────────────────────────────────────────────────────────────

/// Fewer images than this is not a recognisable sweep.
const MIN_SPOKES: usize = 5;
/// How far the shared cosine may wander before it is not one axis.
const AXIS_TOL_DEG: f32 = 1.0;
/// Two spokes closer than this are the same plane, not a sweep.
const MIN_SEPARATION_DEG: f32 = 2.0;
/// A sweep narrower than this is an angulated stack, not a radial set.
const MIN_SPAN_DEG: f32 = 60.0;
/// Angular steps must stay within this band around the median to count as even.
const STEP_MIN_RATIO: f32 = 0.4;
const STEP_MAX_RATIO: f32 = 2.5;

// ── Types ────────────────────────────────────────────────────────────────────

/// One image of a radial series.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spoke {
    /// Index into the frame vector `detect_radial` was given.
    pub frame_index: usize,
    /// Rotation about the axis, in degrees, measured from the first spoke.
    /// Monotonically increasing across [`RadialSeries::spokes`].
    pub angle_deg: f32,
}

/// A series whose images rotate about a common axis instead of stacking along
/// a normal.
#[derive(Clone, Debug)]
pub struct RadialSeries {
    /// Unit rotation axis in patient LPS.
    pub axis: [f32; 3],
    /// True when the axis is the *column* cosine (`iop[3..6]`) — i.e. the axis
    /// runs vertically down the displayed image, which is the usual layout.
    /// False when it is the row cosine and the axis runs horizontally.
    pub axis_is_vertical: bool,
    /// Spokes in rotation order, first at 0°.
    pub spokes: Vec<Spoke>,
    /// Median angular step between neighbouring spokes.
    pub step_deg: f32,
    /// Total sweep from the first spoke to the last.
    pub span_deg: f32,
}

impl RadialSeries {
    pub fn len(&self) -> usize {
        self.spokes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spokes.is_empty()
    }
}

// ── Detection ────────────────────────────────────────────────────────────────

/// Recognise a radial series, or `None` if the frames are anything else.
///
/// Deliberately strict: a false positive routes an ordinary series away from
/// the MPR viewer, which is much worse than a missed radial set (that just
/// keeps today's behaviour). An ordinary stack fails because its sweep vector
/// never moves; a multi-orientation localizer fails because its images share no
/// common axis.
pub fn detect_radial(frames: &[RawFrame]) -> Option<RadialSeries> {
    if frames.len() < MIN_SPOKES {
        return None;
    }
    // Every frame must state an orientation — a partial answer here would be a
    // guess about the frames that did not.
    let iops: Vec<[f32; 6]> = frames
        .iter()
        .map(|f| f.image_orientation())
        .collect::<Option<_>>()?;

    // The axis is whichever cosine is common to all; try both slots.
    for axis_is_vertical in [true, false] {
        let (axis_slot, sweep_slot): (CosineSlot, CosineSlot) = if axis_is_vertical {
            (|o| [o[3], o[4], o[5]], |o| [o[0], o[1], o[2]])
        } else {
            (|o| [o[0], o[1], o[2]], |o| [o[3], o[4], o[5]])
        };

        let axis = normalize3(axis_slot(&iops[0]));
        if !is_unit(axis) {
            continue;
        }
        // Sign may flip between instances without changing the axis.
        let cos_tol = AXIS_TOL_DEG.to_radians().cos();
        if !iops
            .iter()
            .all(|o| dot3(normalize3(axis_slot(o)), axis).abs() >= cos_tol)
        {
            continue;
        }

        if let Some(found) = sweep_about(&iops, axis, sweep_slot, axis_is_vertical) {
            return Some(found);
        }
    }
    None
}

/// Measure the rotation of `sweep_slot` about `axis` and decide whether it is an
/// even sweep.
fn sweep_about(
    iops: &[[f32; 6]],
    axis: [f32; 3],
    sweep_slot: CosineSlot,
    axis_is_vertical: bool,
) -> Option<RadialSeries> {
    // Right-handed reference frame in the plane perpendicular to the axis,
    // anchored on the first image so angles are relative to it.
    let e1 = normalize3(reject(sweep_slot(&iops[0]), axis));
    if !is_unit(e1) {
        return None;
    }
    let e2 = cross3(axis, e1);

    // Raw angles on [0, 360). The sweep may straddle 0°, so they are treated as
    // points on a circle until the gap below tells us where it starts.
    let mut raw: Vec<(usize, f32)> = iops
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let s = reject(sweep_slot(o), axis);
            let deg = dot3(s, e2).atan2(dot3(s, e1)).to_degrees();
            (i, deg.rem_euclid(360.0))
        })
        .collect();
    raw.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

    // The sweep begins just after the widest gap on the circle: a 180° set
    // leaves one 180° hole, and a full 360° set leaves only a normal step, in
    // which case any starting point is as good as another.
    let n = raw.len();
    let gap_after = |k: usize| (raw[(k + 1) % n].1 - raw[k].1).rem_euclid(360.0);
    let start = (0..n).max_by(|&a, &b| {
        gap_after(a)
            .partial_cmp(&gap_after(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    })? + 1;

    // Unwrap into a monotonically increasing run starting at 0°.
    let mut spokes: Vec<Spoke> = Vec::with_capacity(n);
    let base = raw[start % n].1;
    for k in 0..n {
        let (frame_index, deg) = raw[(start + k) % n];
        spokes.push(Spoke {
            frame_index,
            angle_deg: (deg - base).rem_euclid(360.0),
        });
    }

    let steps: Vec<f32> = spokes
        .windows(2)
        .map(|w| w[1].angle_deg - w[0].angle_deg)
        .collect();
    if steps.iter().any(|d| *d < MIN_SEPARATION_DEG) {
        return None; // duplicate planes: not a sweep
    }
    let step_deg = median_of(&steps)?;
    if step_deg <= 0.0
        || steps
            .iter()
            .any(|d| *d < step_deg * STEP_MIN_RATIO || *d > step_deg * STEP_MAX_RATIO)
    {
        return None; // uneven: an angulated stack or a mixed bag, not a wheel
    }
    let span_deg = spokes.last()?.angle_deg;
    if span_deg < MIN_SPAN_DEG {
        return None;
    }

    // A rotation reads equally well either way round, so run it in the
    // direction that starts at the earliest image — users think in
    // InstanceNumber, not in whichever spoke happened to follow the gap.
    if spokes.first()?.frame_index > spokes.last()?.frame_index {
        spokes.reverse();
        for s in &mut spokes {
            s.angle_deg = span_deg - s.angle_deg;
        }
    }

    Some(RadialSeries {
        axis,
        axis_is_vertical,
        spokes,
        step_deg,
        span_deg,
    })
}

// ── Vector helpers ───────────────────────────────────────────────────────────

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = dot3(v, v).sqrt();
    if len <= 1e-6 {
        return [0.0, 0.0, 0.0];
    }
    [v[0] / len, v[1] / len, v[2] / len]
}

/// Component of `v` perpendicular to unit vector `axis`.
fn reject(v: [f32; 3], axis: [f32; 3]) -> [f32; 3] {
    let d = dot3(v, axis);
    [v[0] - d * axis[0], v[1] - d * axis[1], v[2] - d * axis[2]]
}

fn is_unit(v: [f32; 3]) -> bool {
    dot3(v, v) > 0.5
}

fn median_of(values: &[f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(v[v.len() / 2])
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The rotation axis of the reference dataset — the column cosine, byte for
    /// byte identical on all 19 of its instances.
    const AXIS: [f32; 3] = [0.0353062, 0.462368, -0.885985];
    /// The row cosine of its InstanceNumber 1.
    const SPOKE_0: [f32; 3] = [0.999207, 2.35135e-09, 0.039818];

    fn frame_with(iop: [f32; 6]) -> RawFrame {
        RawFrame::Gray {
            bytes: vec![0; 8],
            rows: 2,
            cols: 2,
            bits_allocated: 16,
            pixel_repr: 0,
            rescale_slope: 1.0,
            rescale_intercept: 0.0,
            invert: false,
            image_position: Some([0.0, 0.0, 0.0]),
            image_orientation: Some(iop),
            pixel_spacing_mm: Some((1.0, 1.0)),
        }
    }

    /// Rodrigues rotation of `v` about unit `axis`. `v` is assumed perpendicular
    /// to the axis, which is true for every in-plane cosine of a radial set.
    fn rotate(v: [f32; 3], axis: [f32; 3], deg: f32) -> [f32; 3] {
        let (s, c) = deg.to_radians().sin_cos();
        let w = cross3(axis, v);
        [
            v[0] * c + w[0] * s,
            v[1] * c + w[1] * s,
            v[2] * c + w[2] * s,
        ]
    }

    /// The reference series: 19 spokes, 10° apart, sweeping 180°.
    fn reference_series() -> Vec<RawFrame> {
        (0..19)
            .map(|k| {
                let r = rotate(SPOKE_0, AXIS, -(k as f32) * 10.0);
                frame_with([r[0], r[1], r[2], AXIS[0], AXIS[1], AXIS[2]])
            })
            .collect()
    }

    fn close(a: [f32; 3], b: [f32; 3], eps: f32) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() <= eps)
    }

    #[test]
    fn the_generated_reference_matches_the_real_cosines() {
        // Guards the model of the data itself: spokes 10 and 19 of the real
        // series, verbatim from its headers.
        let frames = reference_series();
        let iop_of = |k: usize| frames[k].image_orientation().unwrap();
        let row = |o: [f32; 6]| [o[0], o[1], o[2]];
        assert!(
            close(row(iop_of(9)), [-0.0184105, 0.886688, 0.462001], 5e-6),
            "InstanceNumber 10"
        );
        assert!(
            close(row(iop_of(18)), [-0.999207, 0.0, -0.039818], 5e-6),
            "InstanceNumber 19"
        );
    }

    #[test]
    fn the_reference_series_is_detected_as_radial() {
        let radial = detect_radial(&reference_series()).expect("radial");
        assert_eq!(radial.len(), 19);
        assert!(radial.axis_is_vertical, "axis is the column cosine");
        assert!(close(radial.axis, AXIS, 1e-5));
        assert!((radial.step_deg - 10.0).abs() < 0.05, "{}", radial.step_deg);
        assert!(
            (radial.span_deg - 180.0).abs() < 0.05,
            "{}",
            radial.span_deg
        );
        // Runs from the first image, monotonically.
        assert_eq!(radial.spokes[0].frame_index, 0);
        assert!((radial.spokes[0].angle_deg - 0.0).abs() < 0.05);
        assert_eq!(radial.spokes[18].frame_index, 18);
        assert!(
            radial
                .spokes
                .windows(2)
                .all(|w| w[1].angle_deg > w[0].angle_deg)
        );
    }

    #[test]
    fn spoke_order_is_rotational_not_arrival_order() {
        // Shuffle the frames: detection must recover the sweep from geometry.
        let src = reference_series();
        let shuffled: Vec<RawFrame> = [
            4, 0, 11, 18, 2, 9, 15, 6, 13, 1, 7, 17, 3, 10, 16, 5, 12, 8, 14,
        ]
        .iter()
        .map(|&k| src[k].clone())
        .collect();
        let radial = detect_radial(&shuffled).expect("radial");
        assert_eq!(radial.len(), 19);
        assert!((radial.step_deg - 10.0).abs() < 0.05);
        assert!(
            radial
                .spokes
                .windows(2)
                .all(|w| w[1].angle_deg > w[0].angle_deg)
        );
    }

    #[test]
    fn a_full_360_degree_sweep_is_detected() {
        let frames: Vec<RawFrame> = (0..36)
            .map(|k| {
                let r = rotate(SPOKE_0, AXIS, k as f32 * 10.0);
                frame_with([r[0], r[1], r[2], AXIS[0], AXIS[1], AXIS[2]])
            })
            .collect();
        let radial = detect_radial(&frames).expect("radial");
        assert_eq!(radial.len(), 36);
        assert!((radial.step_deg - 10.0).abs() < 0.05);
        assert!((radial.span_deg - 350.0).abs() < 0.05);
    }

    #[test]
    fn an_ordinary_stack_is_not_radial() {
        let tra = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let frames: Vec<RawFrame> = (0..40).map(|_| frame_with(tra)).collect();
        assert!(detect_radial(&frames).is_none());
    }

    #[test]
    fn a_three_plane_localizer_is_not_radial() {
        let tra = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let cor = [1.0, 0.0, 0.0, 0.0, 0.0, -1.0];
        let sag = [0.0, 1.0, 0.0, 0.0, 0.0, -1.0];
        let mut frames = Vec::new();
        for iop in [tra, cor, sag] {
            frames.extend((0..5).map(|_| frame_with(iop)));
        }
        assert!(detect_radial(&frames).is_none());
    }

    #[test]
    fn a_gently_angulated_stack_is_not_radial() {
        // Slices tilting a couple of degrees across the series share an axis
        // but never sweep far enough to be a wheel.
        let frames: Vec<RawFrame> = (0..20)
            .map(|k| {
                let r = rotate(SPOKE_0, AXIS, k as f32 * 0.2);
                frame_with([r[0], r[1], r[2], AXIS[0], AXIS[1], AXIS[2]])
            })
            .collect();
        assert!(detect_radial(&frames).is_none());
    }

    #[test]
    fn an_uneven_sweep_is_not_radial() {
        let angles = [0.0f32, 12.0, 70.0, 78.0, 150.0, 158.0, 220.0];
        let frames: Vec<RawFrame> = angles
            .iter()
            .map(|&a| {
                let r = rotate(SPOKE_0, AXIS, a);
                frame_with([r[0], r[1], r[2], AXIS[0], AXIS[1], AXIS[2]])
            })
            .collect();
        assert!(detect_radial(&frames).is_none());
    }

    #[test]
    fn frames_without_an_orientation_are_not_radial() {
        let mut frames = reference_series();
        if let RawFrame::Gray {
            image_orientation, ..
        } = &mut frames[3]
        {
            *image_orientation = None;
        }
        assert!(detect_radial(&frames).is_none());
    }

    #[test]
    fn too_few_images_are_not_radial() {
        let frames: Vec<RawFrame> = reference_series().into_iter().take(4).collect();
        assert!(detect_radial(&frames).is_none());
    }
}
