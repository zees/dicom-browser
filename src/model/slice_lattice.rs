//! Placing a sorted slice stack onto the spatial lattice it actually lies on.
//!
//! An [`ImageVolume`](super::ImageVolume) is a uniform grid: slice `z` sits at
//! `origin + z * dz` along the slice normal. Dropping the frames that happen to
//! be present onto consecutive `z` indices is only correct while the series is
//! complete. When instances are missing — a retrieval that lost objects, a
//! sparsely archived study, a series someone pruned — the stack *closes up*
//! over the hole: every slice above the gap is reconstructed at the wrong
//! patient coordinate, so the coronal/sagittal views are squashed and every
//! structure, dose and registration overlay lands on the wrong anatomy.
//!
//! [`plan_slice_lattice`] recovers the grid instead. It reads the frames'
//! `ImagePositionPatient` projections onto the slice normal, infers the step
//! the present slices share, and reports which lattice slot each frame owns —
//! leaving the slots nobody claims empty, so the images that *are* there keep
//! their true position.
//!
//! A stack that is ordered but not evenly stepped — acquired in zones of
//! different slice thickness, say — is reported as [`StackLayout::NonUniform`]
//! with every frame's measured offset (plan-76): the volume then keeps one slot
//! per image at its own position instead of forcing it onto one step.
//!
//! Deliberately conservative: every rejection path (no positions, duplicates,
//! mixed orientations) falls back to plain consecutive stacking at the header
//! spacing. A wrong lattice would misplace a series that is perfectly fine
//! today, which is far worse than declining to repair one that is not.

use super::raw_frame::RawFrame;

// ── Thresholds ───────────────────────────────────────────────────────────────

/// Below this, there is no step to measure.
const MIN_FRAMES: usize = 2;
/// Two positions closer together than this are the same plane, not a step.
const MIN_STEP_MM: f32 = 1e-3;
/// How far a gap may sit from an exact multiple of the inferred step, as a
/// fraction of that step. At 0.5 the nearest multiple is ambiguous; well below
/// it keeps genuinely irregular spacing out.
const LATTICE_TOL: f32 = 0.2;
/// How far any slice may sit from its slot on the fitted uniform grid for the
/// stack to be stored as uniform. IPP rounding jitter is far below this; a
/// stack whose slices really alternate (4.8 / 5.2 mm, say) is above it and
/// keeps its measured positions, so every image is shown where it was acquired.
const UNIFORM_RESIDUAL_MM: f32 = 0.05;
/// Blank slices cost exactly as much memory as real ones, so a stack is only
/// expanded while the filler stays under this budget. Beyond it the "gap" is
/// almost certainly two unrelated acquisitions sharing a SeriesInstanceUID
/// rather than a handful of lost instances, and the stack keeps one slot per
/// image at its measured position instead.
const MAX_GAP_BYTES: usize = 256 * 1024 * 1024;

// ── Types ────────────────────────────────────────────────────────────────────

/// How a sorted, single-orientation slice stack lies along its normal.
#[derive(Clone, Debug, PartialEq)]
pub enum StackLayout {
    /// The slices sit on a uniform grid, possibly with holes in it.
    Lattice(SliceLattice),
    /// The slices are ordered but not evenly stepped (acquired in zones of
    /// different thickness, or alternating steps): one slot per frame, at the
    /// measured `offsets_mm` (relative to frame 0, strictly increasing).
    NonUniform { offsets_mm: Vec<f32> },
}

impl StackLayout {
    /// Offset along the normal (relative to frame 0) of every frame, measured
    /// from its IPP.
    pub fn frame_offsets_mm(&self) -> &[f32] {
        match self {
            StackLayout::Lattice(l) => &l.frame_offsets_mm,
            StackLayout::NonUniform { offsets_mm } => offsets_mm,
        }
    }
}

/// The grid a sorted slice stack lies on.
#[derive(Clone, Debug, PartialEq)]
pub struct SliceLattice {
    /// Distance between neighbouring lattice slots in mm, measured from the
    /// frame positions themselves rather than taken from `SliceThickness` /
    /// `SpacingBetweenSlices`.
    pub spacing_mm: f32,
    /// One entry per Z slot, in the order the volume stores them: the index of
    /// the frame occupying it, or `None` where the series has no image.
    pub slots: Vec<Option<usize>>,
    /// `Some` when the frames fit the lattice's slots (so the gaps are known)
    /// but not tightly enough to be drawn on a uniform grid: the offset of
    /// every slot, the occupied ones measured, the gaps spread evenly between
    /// their neighbours.
    pub slot_offsets_mm: Option<Vec<f32>>,
    /// Measured offset of each frame (relative to frame 0).
    pub frame_offsets_mm: Vec<f32>,
}

impl SliceLattice {
    /// Number of slots with no image behind them.
    pub fn missing(&self) -> usize {
        self.slots.iter().filter(|s| s.is_none()).count()
    }

    /// Total number of Z slots, gaps included.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

// ── Planning ─────────────────────────────────────────────────────────────────

/// Work out how `frames` lie along their normal, or `None` when they are not a
/// parallel, strictly ordered stack with known positions and the caller should
/// keep stacking them consecutively at the header spacing.
///
/// `frames` must already be sorted ascending along the slice normal — the
/// order the volume builder stacks them in. `iop` is the series
/// ImageOrientationPatient; when absent the frames' own is used, falling back
/// to a patient-axial normal.
///
/// A complete, evenly stepped stack comes back as an identity lattice
/// (`missing() == 0`) whose `spacing_mm` is the measured step.
pub fn plan_slice_lattice(frames: &[RawFrame], iop: Option<[f32; 6]>) -> Option<StackLayout> {
    if frames.len() < MIN_FRAMES {
        return None;
    }

    let reference_iop = iop
        .or_else(|| frames.iter().find_map(|f| f.image_orientation()))
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    // Projecting a stack onto one normal only means something if every image
    // shares that plane orientation. A multi-orientation localizer must not be
    // laid out on a lattice at all.
    if frames
        .iter()
        .filter_map(|f| f.image_orientation())
        .any(|o| !iop_matches(o, reference_iop))
    {
        return None;
    }
    let normal = slice_normal(reference_iop);

    // Projection of each frame's IPP onto the normal — its coordinate along the
    // stacking axis — relative to the first frame. Accumulated in f64 so the
    // differences keep their precision at patient coordinates near 1000 mm.
    let mut absolute = Vec::with_capacity(frames.len());
    for frame in frames {
        let p = frame.image_position()?;
        absolute.push(
            p[0] as f64 * normal[0] as f64
                + p[1] as f64 * normal[1] as f64
                + p[2] as f64 * normal[2] as f64,
        );
    }
    let offsets: Vec<f32> = absolute.iter().map(|o| (o - absolute[0]) as f32).collect();

    // Strictly increasing is the caller's contract; anything else (duplicate
    // positions from a multi-frame instance, an unsorted or reversed list) is
    // not a stack this can reason about.
    let deltas: Vec<f32> = offsets.windows(2).map(|w| w[1] - w[0]).collect();
    if deltas.iter().any(|&d| d < MIN_STEP_MM) {
        return None;
    }

    // The true step is the smallest one present — every gap is a whole multiple
    // of it. The median is the fallback for stacks whose smallest delta is
    // itself an outlier (a near-duplicate slice, say).
    let mut sorted = deltas.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let candidates = [sorted[0], sorted[(sorted.len() - 1) / 2]];

    let slice_bytes = {
        let (rows, cols) = frames[0].dims();
        rows as usize * cols as usize * std::mem::size_of::<f32>()
    };

    let non_uniform = |offsets: Vec<f32>| {
        Some(StackLayout::NonUniform {
            offsets_mm: offsets,
        })
    };

    for step in candidates {
        if step < MIN_STEP_MM {
            continue;
        }
        let Some(steps) = fit_lattice(&deltas, step) else {
            continue;
        };
        let inserted: usize = steps.iter().map(|k| k - 1).sum();
        if inserted.saturating_mul(slice_bytes) > MAX_GAP_BYTES {
            log::warn!(
                "Slice stack has gaps needing {inserted} blank slices ({:.0} MB) — over budget; \
                 keeping one slot per image at its measured position. Check whether this series \
                 holds two acquisitions",
                (inserted * slice_bytes) as f64 / (1024.0 * 1024.0)
            );
            return non_uniform(offsets);
        }

        let mut slots = vec![None; frames.len() + inserted];
        let mut frame_slot = Vec::with_capacity(frames.len());
        slots[0] = Some(0);
        frame_slot.push(0usize);
        let mut z = 0usize;
        for (i, k) in steps.iter().enumerate() {
            z += k;
            slots[z] = Some(i + 1);
            frame_slot.push(z);
        }
        // Refine the step across the whole stack rather than trusting a single
        // delta: the total span over the slots it covers averages out IPP
        // rounding jitter.
        let span = offsets[offsets.len() - 1];
        let spacing_mm = if slots.len() > 1 {
            span / (slots.len() - 1) as f32
        } else {
            step
        };
        // How far the measured positions sit from that uniform grid. Above the
        // jitter tolerance, drawing the slices on the grid would misplace them.
        let residual = offsets
            .iter()
            .zip(&frame_slot)
            .map(|(o, &z)| (o - z as f32 * spacing_mm).abs())
            .fold(0.0_f32, f32::max);
        let slot_offsets_mm = if residual <= UNIFORM_RESIDUAL_MM {
            None
        } else if inserted == 0 {
            return non_uniform(offsets);
        } else {
            Some(spread_gap_offsets(&offsets, &frame_slot, slots.len()))
        };
        return Some(StackLayout::Lattice(SliceLattice {
            spacing_mm,
            slots,
            slot_offsets_mm,
            frame_offsets_mm: offsets,
        }));
    }

    // Ordered, single orientation, but no common step: keep every image at the
    // position it was acquired at.
    non_uniform(offsets)
}

/// Offsets for every lattice slot: occupied slots keep their frame's measured
/// offset; the slots of a gap are spread evenly between the two frames around
/// it (strictly increasing, since those frames are).
fn spread_gap_offsets(offsets: &[f32], frame_slot: &[usize], n_slots: usize) -> Vec<f32> {
    let mut out = vec![0.0_f32; n_slots];
    for (i, w) in frame_slot.windows(2).enumerate() {
        let (z0, z1) = (w[0], w[1]);
        let (a, b) = (offsets[i], offsets[i + 1]);
        for (j, slot) in out[z0..=z1].iter_mut().enumerate() {
            *slot = a + (b - a) * j as f32 / (z1 - z0) as f32;
        }
    }
    out
}

/// How many lattice steps each delta spans, or `None` if any of them is not
/// (close enough to) a whole number of `step`s.
fn fit_lattice(deltas: &[f32], step: f32) -> Option<Vec<usize>> {
    let tol = step * LATTICE_TOL;
    deltas
        .iter()
        .map(|&d| {
            let k = (d / step).round();
            (k >= 1.0 && (d - k * step).abs() <= tol).then_some(k as usize)
        })
        .collect()
}

/// Unit slice normal = row cosine × column cosine.
fn slice_normal(iop: [f32; 6]) -> [f32; 3] {
    let r = [iop[0], iop[1], iop[2]];
    let c = [iop[3], iop[4], iop[5]];
    let n = [
        r[1] * c[2] - r[2] * c[1],
        r[2] * c[0] - r[0] * c[2],
        r[0] * c[1] - r[1] * c[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if len > f32::EPSILON {
        [n[0] / len, n[1] / len, n[2] / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Same plane orientation, allowing for the rounding in a DS-encoded cosine.
fn iop_matches(a: [f32; 6], b: [f32; 6]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-3)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const AXIAL: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

    fn frame_at(z: f32) -> RawFrame {
        frame_at_oriented(z, AXIAL)
    }

    fn frame_at_oriented(z: f32, iop: [f32; 6]) -> RawFrame {
        RawFrame::Gray {
            bytes: vec![0; 2],
            rows: 1,
            cols: 1,
            bits_allocated: 16,
            pixel_repr: 0,
            rescale_slope: 1.0,
            rescale_intercept: 0.0,
            invert: false,
            image_position: Some([0.0, 0.0, z]),
            image_orientation: Some(iop),
            pixel_spacing_mm: Some((1.0, 1.0)),
        }
    }

    fn stack(zs: &[f32]) -> Vec<RawFrame> {
        zs.iter().map(|&z| frame_at(z)).collect()
    }

    /// The lattice result, panicking on anything else.
    fn lattice(zs: &[f32]) -> SliceLattice {
        match plan_slice_lattice(&stack(zs), Some(AXIAL)) {
            Some(StackLayout::Lattice(l)) => l,
            other => panic!("expected a lattice for {zs:?}, got {other:?}"),
        }
    }

    #[test]
    fn complete_stack_is_an_identity_lattice() {
        let lattice = lattice(&[0.0, 3.0, 6.0, 9.0]);
        assert_eq!(lattice.missing(), 0);
        assert_eq!(lattice.slots, vec![Some(0), Some(1), Some(2), Some(3)]);
        assert!((lattice.spacing_mm - 3.0).abs() < 1e-4);
    }

    #[test]
    fn one_missing_slice_leaves_its_slot_empty() {
        // 6.0 is absent.
        let lattice = lattice(&[0.0, 3.0, 9.0, 12.0]);
        assert_eq!(
            lattice.slots,
            vec![Some(0), Some(1), None, Some(2), Some(3)]
        );
        assert_eq!(lattice.missing(), 1);
        assert!((lattice.spacing_mm - 3.0).abs() < 1e-4);
    }

    #[test]
    fn a_run_of_missing_slices() {
        // Present: 0, 2, 8, 10 on a 2 mm grid — two lost in the middle.
        let lattice = lattice(&[0.0, 2.0, 8.0, 10.0]);
        assert_eq!(
            lattice.slots,
            vec![Some(0), Some(1), None, None, Some(2), Some(3)]
        );
        assert_eq!(lattice.missing(), 2);
        assert!((lattice.spacing_mm - 2.0).abs() < 1e-4);
    }

    #[test]
    fn descending_or_duplicate_positions_are_rejected() {
        assert!(plan_slice_lattice(&stack(&[9.0, 6.0, 3.0, 0.0]), Some(AXIAL)).is_none());
        // Every frame of a multi-frame instance carries the instance IPP.
        assert!(plan_slice_lattice(&stack(&[0.0, 0.0, 0.0, 0.0]), Some(AXIAL)).is_none());
    }

    #[test]
    fn irregular_spacing_keeps_measured_positions() {
        // 2.0 is not a whole number of 1.3 mm steps.
        let Some(StackLayout::NonUniform { offsets_mm }) =
            plan_slice_lattice(&stack(&[10.0, 11.3, 13.3, 14.6]), Some(AXIAL))
        else {
            panic!("expected non-uniform");
        };
        for (got, want) in offsets_mm.iter().zip([0.0, 1.3, 3.3, 4.6]) {
            assert!((got - want).abs() < 1e-4, "{offsets_mm:?}");
        }
    }

    #[test]
    fn zoned_stack_is_non_uniform_with_exact_offsets() {
        // 5 mm, then 3 mm, then 5 mm — no common step within 20 %.
        let zs = [
            -931.5, -926.5, -921.5, -918.5, -915.5, -912.5, -907.5, -902.5,
        ];
        let Some(StackLayout::NonUniform { offsets_mm }) =
            plan_slice_lattice(&stack(&zs), Some(AXIAL))
        else {
            panic!("expected non-uniform");
        };
        let want = [0.0, 5.0, 10.0, 13.0, 16.0, 19.0, 24.0, 29.0];
        assert_eq!(offsets_mm.len(), want.len());
        for (got, want) in offsets_mm.iter().zip(want) {
            assert!((got - want).abs() < 1e-4, "{offsets_mm:?}");
        }
    }

    #[test]
    fn alternating_steps_are_not_forced_onto_a_grid() {
        // 4.8 / 5.2 alternating fits a 5 mm lattice within 20 %, but every
        // second slice would be drawn 0.2 mm off its IPP.
        assert!(matches!(
            plan_slice_lattice(&stack(&[0.0, 4.8, 10.0, 14.8, 20.0]), Some(AXIAL)),
            Some(StackLayout::NonUniform { .. })
        ));
    }

    #[test]
    fn imprecise_lattice_with_gap_keeps_gap_and_positions() {
        // 3 mm grid, 9.0 missing, and 6.2 sits 0.2 mm off its slot.
        let l = lattice(&[0.0, 3.0, 6.2, 12.0]);
        assert_eq!(l.slots, vec![Some(0), Some(1), Some(2), None, Some(3)]);
        let offsets = l.slot_offsets_mm.expect("positions kept");
        assert_eq!(offsets.len(), 5);
        assert!((offsets[2] - 6.2).abs() < 1e-4);
        assert!((offsets[3] - 9.1).abs() < 1e-4);
        assert!((offsets[4] - 12.0).abs() < 1e-4);
    }

    #[test]
    fn uniformly_coarse_stack_is_not_a_gap() {
        // Every second slice absent looks exactly like a 6 mm series, and a
        // 6 mm series is what it geometrically is.
        let lattice = lattice(&[0.0, 6.0, 12.0, 18.0]);
        assert_eq!(lattice.missing(), 0);
        assert!((lattice.spacing_mm - 6.0).abs() < 1e-4);
    }

    #[test]
    fn position_jitter_still_fits() {
        let lattice = lattice(&[0.0, 2.98, 6.01, 9.0]);
        assert_eq!(lattice.missing(), 0);
        assert!((lattice.spacing_mm - 3.0).abs() < 0.05);
        // Within the jitter tolerance: drawn on the uniform grid.
        assert_eq!(lattice.slot_offsets_mm, None);
    }

    #[test]
    fn mixed_orientations_are_rejected() {
        let frames = vec![
            frame_at_oriented(0.0, AXIAL),
            frame_at_oriented(3.0, AXIAL),
            frame_at_oriented(6.0, [1.0, 0.0, 0.0, 0.0, 0.0, -1.0]),
        ];
        assert!(plan_slice_lattice(&frames, None).is_none());
    }

    #[test]
    fn absurd_gap_is_refused_rather_than_filled() {
        // Three neighbours and one image 100 m away: filling that lattice would
        // cost hundreds of GB, so the stack is left alone.
        let mut frames = stack(&[0.0, 1.0, 2.0, 100_000.0]);
        for f in &mut frames {
            if let RawFrame::Gray { rows, cols, .. } = f {
                *rows = 512;
                *cols = 512;
            }
        }
        // Over the blank-slice budget: one slot per image, at its position.
        assert!(matches!(
            plan_slice_lattice(&frames, Some(AXIAL)),
            Some(StackLayout::NonUniform { .. })
        ));
    }

    #[test]
    fn two_frames_measure_their_step() {
        assert!(plan_slice_lattice(&stack(&[0.0]), Some(AXIAL)).is_none());
        let l = lattice(&[0.0, 3.0]);
        assert!((l.spacing_mm - 3.0).abs() < 1e-5);
    }

    #[test]
    fn frames_without_positions_are_rejected() {
        let mut frames = stack(&[0.0, 3.0, 6.0]);
        if let RawFrame::Gray { image_position, .. } = &mut frames[1] {
            *image_position = None;
        }
        assert!(plan_slice_lattice(&frames, Some(AXIAL)).is_none());
    }
}
