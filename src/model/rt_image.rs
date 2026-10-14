//! A plan-referenced RT Image (in practice a DRR) as the MLC pane draws it
//! behind the ROI shadows (plan-53).
//!
//! Two pure pieces live here: [`rt_image_to_iso_plane`], which places the
//! image's pixels in the beam's isocenter plane, and [`image_shown_at`], which
//! decides whether an image belongs to the control point on screen. Both are
//! the places a flip, an offset or a wrong angle would hide, so both are kept
//! free of I/O and tested on synthetic geometry.

use crate::model::RtPlanBeam;

/// RT Image Plane (3002,000C) — whether the receptor is perpendicular to the
/// beam axis. Only `Normal` images can be laid flat into the beam's eye view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtImagePlane {
    Normal,
    NonNormal,
}

/// Frame 1 of an RT Image with the geometry that places it in the beam.
#[derive(Debug, Clone)]
pub struct RtImage2d {
    pub sop_uid: String,
    /// RT Image Label (3002,0002); may be empty.
    pub label: String,
    pub rows: usize,
    pub cols: usize,
    /// Rescaled pixel values, row-major, `rows * cols` long.
    pub pixels: Vec<f32>,
    /// Gantry Angle (300A,011E).
    pub gantry_angle_deg: Option<f32>,
    /// Patient Support Angle (300A,0122).
    pub patient_support_angle_deg: Option<f32>,
    /// RT Image Plane (3002,000C); `Normal` when absent.
    pub plane: RtImagePlane,
    /// RT Image Position (3002,0012): x, y (mm) of the centre of the first
    /// pixel in the IEC X-RAY IMAGE RECEPTOR frame.
    pub position_mm: Option<[f32; 2]>,
    /// Image Plane Pixel Spacing (3002,0011): (row spacing, column spacing) in
    /// mm, in the receptor plane.
    pub pixel_spacing_mm: Option<[f32; 2]>,
    /// RT Image SID (3002,0026): source to receptor distance, mm.
    pub sid_mm: Option<f32>,
    /// Radiation Machine SAD (3002,0022), mm.
    pub sad_mm: Option<f32>,
    /// X-Ray Image Receptor Angle (3002,000E), degrees; 0 when absent.
    pub receptor_angle_deg: f32,
    /// Display window `(center, width)` in rescaled units: the image's own VOI
    /// when it has one, else the 1st–99th percentile of its pixels.
    pub window: (f64, f64),
    /// Draw dark where the window says bright: MONOCHROME1, or a Pixel
    /// Intensity Relationship Sign (0028,1041) of −1 — the two cancel.
    pub invert: bool,
}

/// Affine map from pixel `(col, row)` — pixel centres, `(0, 0)` the first —
/// to beam-plane `(u, v)` mm at the isocenter, `u` along IEC X and `v` along
/// IEC Y of the gantry frame before the collimator rotation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageToBeamMap {
    pub origin: [f32; 2],
    pub per_col: [f32; 2],
    pub per_row: [f32; 2],
}

impl ImageToBeamMap {
    pub fn map(&self, col: f32, row: f32) -> [f32; 2] {
        [
            self.origin[0] + col * self.per_col[0] + row * self.per_row[0],
            self.origin[1] + col * self.per_col[1] + row * self.per_row[1],
        ]
    }
}

/// Where the image's pixels land in the isocenter plane, or `None` when the
/// image cannot be placed there (`NON_NORMAL`, or no pixel spacing).
///
/// - In the receptor plane, `u = pos_x + col·Δc` and `v = pos_y − row·Δr`:
///   Y points up, rows run down. Without an RT Image Position the image is
///   centred on the beam axis.
/// - The receptor is rotated by its angle about the beam axis.
/// - Everything is scaled by `SAD / SID` — the magnification the ROI shadows
///   are projected with. Without both distances the image is taken as already
///   at the isocenter.
///
/// The IEC image receptor frame turns with the gantry but **not** with the
/// collimator, so the result is in the pane's pre-collimation frame.
pub fn rt_image_to_iso_plane(img: &RtImage2d) -> Option<ImageToBeamMap> {
    if img.plane != RtImagePlane::Normal {
        return None;
    }
    let [dr, dc] = img.pixel_spacing_mm?;
    if !(dr > 0.0 && dc > 0.0) {
        return None;
    }
    let [px, py] = img.position_mm.unwrap_or([
        -(img.cols.saturating_sub(1) as f32) * dc / 2.0,
        (img.rows.saturating_sub(1) as f32) * dr / 2.0,
    ]);
    let scale = match (img.sad_mm, img.sid_mm) {
        (Some(sad), Some(sid)) if sad > 0.0 && sid > 0.0 => sad / sid,
        _ => 1.0,
    };
    let (s, c) = img.receptor_angle_deg.to_radians().sin_cos();
    let rot = |u: f32, v: f32| [scale * (u * c - v * s), scale * (u * s + v * c)];
    Some(ImageToBeamMap {
        origin: rot(px, py),
        per_col: rot(dc, 0.0),
        per_row: rot(0.0, -dr),
    })
}

/// The smallest difference between two angles, in degrees, in `[0, 180]`.
pub fn angle_diff_deg(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// Below this the gantry is taken as not moving, and two angles as equal.
const ANGLE_EPS_DEG: f32 = 0.05;
/// The smallest angular window an arc image is matched within.
const MIN_ARC_TOLERANCE_DEG: f32 = 0.5;

/// Whether an image with these angles belongs to control point `cp_idx` of
/// `beam`.
///
/// - A **static beam** (gantry constant over every control point) shows its
///   image at every control point, with or without a gantry angle.
/// - On an **arc** the image belongs only to the control point whose gantry
///   angle is nearest its own, and only within half the local control-point
///   spacing (never less than 0.5°). An arc image without a gantry angle
///   belongs nowhere.
/// - A patient support angle that differs from the control point's rules the
///   image out.
pub fn image_shown_at(
    beam: &RtPlanBeam,
    cp_idx: usize,
    gantry_deg: Option<f32>,
    support_deg: Option<f32>,
) -> bool {
    let cps = &beam.control_points;
    let Some(cp) = cps.get(cp_idx) else {
        return false;
    };
    if let Some(t) = support_deg
        && angle_diff_deg(t, cp.patient_support_angle_deg) > MIN_ARC_TOLERANCE_DEG
    {
        return false;
    }
    let first = cps[0].gantry_angle_deg;
    let is_static = cps
        .iter()
        .all(|c| angle_diff_deg(c.gantry_angle_deg, first) <= ANGLE_EPS_DEG);
    if is_static {
        return true;
    }
    let Some(g) = gantry_deg else {
        return false;
    };
    // Nearest control point; the first of equals, so exactly one wins.
    let (nearest, diff) = cps
        .iter()
        .enumerate()
        .map(|(i, c)| (i, angle_diff_deg(c.gantry_angle_deg, g)))
        .fold(
            (0, f32::INFINITY),
            |best, cur| {
                if cur.1 < best.1 { cur } else { best }
            },
        );
    if nearest != cp_idx {
        return false;
    }
    let gap = |a: usize, b: usize| angle_diff_deg(cps[a].gantry_angle_deg, cps[b].gantry_angle_deg);
    let mut spacing: f32 = 0.0;
    if nearest > 0 {
        spacing = spacing.max(gap(nearest - 1, nearest));
    }
    if nearest + 1 < cps.len() {
        spacing = spacing.max(gap(nearest, nearest + 1));
    }
    diff <= (spacing / 2.0).max(MIN_ARC_TOLERANCE_DEG)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RtControlPoint;

    fn image(rows: usize, cols: usize) -> RtImage2d {
        RtImage2d {
            sop_uid: "DRR".to_owned(),
            label: String::new(),
            rows,
            cols,
            pixels: vec![0.0; rows * cols],
            gantry_angle_deg: None,
            patient_support_angle_deg: None,
            plane: RtImagePlane::Normal,
            position_mm: None,
            pixel_spacing_mm: Some([1.0, 1.0]),
            sid_mm: None,
            sad_mm: None,
            receptor_angle_deg: 0.0,
            window: (0.0, 1.0),
            invert: false,
        }
    }

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    /// RT Image Position puts the centre of a 101×101 image, 0.5 mm pixels,
    /// on the beam axis; rows run down, columns right.
    #[test]
    fn the_centre_pixel_lands_on_the_axis() {
        let mut img = image(101, 101);
        img.pixel_spacing_mm = Some([0.5, 0.5]);
        img.position_mm = Some([-25.0, 25.0]);
        let m = rt_image_to_iso_plane(&img).unwrap();
        assert!(close(m.map(50.0, 50.0), [0.0, 0.0]));
        assert!(
            close(m.map(0.0, 0.0), [-25.0, 25.0]),
            "first pixel top-left"
        );
        assert!(close(m.map(100.0, 0.0), [25.0, 25.0]), "columns run +u");
        assert!(close(m.map(0.0, 100.0), [-25.0, -25.0]), "rows run −v");
    }

    /// Without a position the image is centred on the axis.
    #[test]
    fn a_missing_position_centres_the_image() {
        let m = rt_image_to_iso_plane(&image(11, 21)).unwrap();
        assert!(close(m.map(10.0, 5.0), [0.0, 0.0]));
    }

    /// A receptor at 1500 mm with a 1000 mm SAD shrinks by 2/3 onto the
    /// isocenter plane.
    #[test]
    fn the_image_is_scaled_by_sad_over_sid() {
        let mut img = image(3, 3);
        img.position_mm = Some([-150.0, 150.0]);
        img.pixel_spacing_mm = Some([150.0, 150.0]);
        img.sad_mm = Some(1000.0);
        img.sid_mm = Some(1500.0);
        let m = rt_image_to_iso_plane(&img).unwrap();
        assert!(close(m.map(0.0, 0.0), [-100.0, 100.0]));
        assert!(close(m.map(2.0, 1.0), [100.0, 0.0]));
    }

    /// A 90° receptor angle turns +u into +v (counter-clockwise seen from the
    /// source).
    #[test]
    fn a_90_degree_receptor_angle_rotates_the_image() {
        let mut img = image(3, 3);
        img.position_mm = Some([-1.0, 1.0]);
        img.receptor_angle_deg = 90.0;
        let m = rt_image_to_iso_plane(&img).unwrap();
        assert!(close(m.map(1.0, 1.0), [0.0, 0.0]), "the centre stays put");
        assert!(
            close(m.map(2.0, 1.0), [0.0, 1.0]),
            "a column step is now +v"
        );
        assert!(close(m.map(1.0, 2.0), [1.0, 0.0]), "a row step is now +u");
    }

    #[test]
    fn non_normal_or_unspaced_images_are_not_placed() {
        let mut img = image(3, 3);
        img.plane = RtImagePlane::NonNormal;
        assert!(rt_image_to_iso_plane(&img).is_none());
        let mut img = image(3, 3);
        img.pixel_spacing_mm = None;
        assert!(rt_image_to_iso_plane(&img).is_none());
    }

    fn beam(gantry: &[f32]) -> RtPlanBeam {
        RtPlanBeam {
            number: 1,
            name: String::new(),
            description: String::new(),
            treatment_machine_name: String::new(),
            source_axis_distance_mm: Some(1000.0),
            beam_type: String::new(),
            treatment_delivery_type: String::new(),
            mlc: None,
            control_points: gantry
                .iter()
                .enumerate()
                .map(|(index, &g)| RtControlPoint {
                    index,
                    gantry_angle_deg: g,
                    gantry_rotation_direction: String::new(),
                    collimator_angle_deg: 0.0,
                    patient_support_angle_deg: 0.0,
                    isocenter_mm: None,
                    jaws_x_mm: None,
                    jaws_y_mm: None,
                    mlc_leaf_positions_mm: Vec::new(),
                    cumulative_meterset_weight: None,
                    cumulative_dose_ref_coeff: None,
                })
                .collect(),
            final_cumulative_meterset_weight: None,
            beam_meterset: None,
            primary_dosimeter_unit: None,
            beam_dose_gy: None,
            fractions: None,
            patient_position: None,
        }
    }

    #[test]
    fn a_static_beam_shows_its_image_everywhere() {
        let b = beam(&[90.0, 90.0, 90.0]);
        assert!((0..3).all(|cp| image_shown_at(&b, cp, Some(270.0), None)));
        assert!(image_shown_at(&b, 1, None, None), "even without an angle");
    }

    #[test]
    fn an_arc_image_belongs_to_its_nearest_control_point_only() {
        let b = beam(&[0.0, 10.0, 20.0, 30.0]);
        let shown: Vec<usize> = (0..4)
            .filter(|&cp| image_shown_at(&b, cp, Some(11.0), None))
            .collect();
        assert_eq!(shown, [1]);
        assert!(!(0..4).any(|cp| image_shown_at(&b, cp, None, None)));
        // Beyond the arc's end by more than half a spacing: nowhere.
        assert!(!(0..4).any(|cp| image_shown_at(&b, cp, Some(40.0), None)));
    }

    #[test]
    fn an_arc_through_zero_matches_across_the_wrap() {
        let b = beam(&[350.0, 0.0, 10.0]);
        assert!(image_shown_at(&b, 1, Some(359.5), None));
        assert!(image_shown_at(&b, 0, Some(-9.0), None));
    }

    #[test]
    fn densely_sampled_arcs_still_match_within_half_a_degree() {
        let b = beam(&[0.0, 0.2, 0.4, 0.6]);
        assert!(image_shown_at(&b, 3, Some(1.0), None));
    }

    #[test]
    fn a_different_couch_angle_rules_the_image_out() {
        let b = beam(&[90.0, 90.0]);
        assert!(image_shown_at(&b, 0, Some(90.0), Some(0.0)));
        assert!(image_shown_at(&b, 0, Some(90.0), Some(359.8)));
        assert!(!image_shown_at(&b, 0, Some(90.0), Some(15.0)));
    }
}
