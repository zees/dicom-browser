//! RT Images: the plan-referenced DRR the MLC pane draws behind the ROI
//! shadows (plan-53), and every image of an RT Image series in the RT Image
//! set viewer (plan-87).
//!
//! The pure pieces live here: [`rt_image_to_iso_plane`] places the image's
//! pixels in the beam's isocenter plane, [`ImageToBeamMap::inverse`] goes back,
//! [`bld_to_gantry`] turns a collimator coordinate into that plane,
//! [`field_outline`] draws an exposure's jaws and leaves, and
//! [`image_shown_at`] decides whether an image belongs to the control point on
//! screen. They are the places a flip, an offset or a wrong angle would hide,
//! so all are kept free of I/O and tested on synthetic geometry.

use crate::model::{RtMlcDefinition, RtPlanBeam};

/// RT Image Plane (3002,000C) — whether the receptor is perpendicular to the
/// beam axis. Only `Normal` images can be laid flat into the beam's eye view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtImagePlane {
    Normal,
    NonNormal,
}

/// What the image is: Image Type (0008,0008) value 3 of an RT Image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtImageKind {
    Drr,
    Portal,
    Simulator,
    Radiograph,
    Blank,
    Fluence,
    /// A value the standard does not define, kept as written.
    Other(String),
    /// No third value at all.
    Unknown,
}

impl RtImageKind {
    /// From Image Type value 3, case and padding ignored.
    pub fn parse(value: &str) -> Self {
        let v = value.trim();
        match v.to_ascii_uppercase().as_str() {
            "" => RtImageKind::Unknown,
            "DRR" => RtImageKind::Drr,
            "PORTAL" => RtImageKind::Portal,
            "SIMULATOR" => RtImageKind::Simulator,
            "RADIOGRAPH" => RtImageKind::Radiograph,
            "BLANK" => RtImageKind::Blank,
            "FLUENCE" => RtImageKind::Fluence,
            _ => RtImageKind::Other(v.to_owned()),
        }
    }

    /// The value as written in the standard (or in the file, for `Other`).
    pub fn label(&self) -> &str {
        match self {
            RtImageKind::Drr => "DRR",
            RtImageKind::Portal => "PORTAL",
            RtImageKind::Simulator => "SIMULATOR",
            RtImageKind::Radiograph => "RADIOGRAPH",
            RtImageKind::Blank => "BLANK",
            RtImageKind::Fluence => "FLUENCE",
            RtImageKind::Other(s) => s,
            RtImageKind::Unknown => "?",
        }
    }

    /// Order within one beam: the reference (DRR, simulator) before what was
    /// acquired against it (portal), the rest after.
    pub fn sort_rank(&self) -> u8 {
        match self {
            RtImageKind::Drr => 0,
            RtImageKind::Simulator => 1,
            RtImageKind::Radiograph => 2,
            RtImageKind::Portal => 3,
            RtImageKind::Fluence => 4,
            RtImageKind::Blank => 5,
            RtImageKind::Other(_) => 6,
            RtImageKind::Unknown => 7,
        }
    }
}

/// The MLC of one exposure: the device definition, and the leaf positions
/// per layer, **parallel to `def.layers`** (the layer index is identity, as in
/// a plan's control points).
#[derive(Debug, Clone)]
pub struct RtImageMlc {
    pub def: RtMlcDefinition,
    pub positions_mm: Vec<Option<Vec<f32>>>,
}

/// The beam limiting devices of one exposure, in the IEC BEAM LIMITING DEVICE
/// frame, projected to the isocenter plane (as in a plan).
#[derive(Debug, Clone, Default)]
pub struct RtImageBld {
    pub jaws_x_mm: Option<[f32; 2]>,
    pub jaws_y_mm: Option<[f32; 2]>,
    pub mlc: Option<RtImageMlc>,
}

impl RtImageBld {
    pub fn is_empty(&self) -> bool {
        self.jaws_x_mm.is_none() && self.jaws_y_mm.is_none() && self.mlc.is_none()
    }
}

/// One item of the Exposure Sequence (3002,0030).
#[derive(Debug, Clone, Default)]
pub struct RtImageExposure {
    /// Meterset Exposure (3002,0032).
    pub meterset: Option<f32>,
    /// KVP (0018,0060).
    pub kvp: Option<f32>,
    /// Exposure Time (0018,1150), ms.
    pub exposure_time_ms: Option<f32>,
    /// The item's own angles. `None` falls back to the image's (see
    /// [`RtImageHeader::exposure_collimator_deg`]).
    pub gantry_angle_deg: Option<f32>,
    pub collimator_angle_deg: Option<f32>,
    pub patient_support_angle_deg: Option<f32>,
    pub bld: RtImageBld,
}

/// The header of an RT Image: its geometry and everything the viewer labels
/// and sorts it by. Parsed by `dicomhelper::rt::image`.
#[derive(Debug, Clone)]
pub struct RtImageHeader {
    /// RT Image Label (3002,0002); may be empty.
    pub label: String,
    /// RT Image Description (3002,0004). Some systems write machine data here
    /// (Eclipse: a window-preset string), so it is never used as a label.
    pub description: String,
    pub kind: RtImageKind,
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
    /// Gantry Angle (300A,011E).
    pub gantry_angle_deg: Option<f32>,
    /// Beam Limiting Device Angle (300A,0120): the collimator.
    pub collimator_angle_deg: Option<f32>,
    /// Patient Support Angle (300A,0122).
    pub patient_support_angle_deg: Option<f32>,
    /// Referenced Beam Number (300C,0006).
    pub referenced_beam_number: Option<i32>,
    /// Fraction Number (3002,0029).
    pub fraction_number: Option<i32>,
    pub instance_number: Option<i32>,
    /// Number of Frames (0028,0008); 1 when absent.
    pub number_of_frames: u32,
    /// Acquisition (else Content) date and time, formatted for display.
    pub acquired: String,
    /// Isocenter Position (300A,012C), patient mm. Not used in v1.
    pub isocenter_mm: Option<[f32; 3]>,
    /// The RT Plan this image references (300C,0002). Not used in v1.
    pub referenced_plan_sop_uid: Option<String>,
    pub exposures: Vec<RtImageExposure>,
}

impl Default for RtImageHeader {
    fn default() -> Self {
        Self {
            label: String::new(),
            description: String::new(),
            kind: RtImageKind::Unknown,
            plane: RtImagePlane::Normal,
            position_mm: None,
            pixel_spacing_mm: None,
            sid_mm: None,
            sad_mm: None,
            receptor_angle_deg: 0.0,
            gantry_angle_deg: None,
            collimator_angle_deg: None,
            patient_support_angle_deg: None,
            referenced_beam_number: None,
            fraction_number: None,
            instance_number: None,
            number_of_frames: 1,
            acquired: String::new(),
            isocenter_mm: None,
            referenced_plan_sop_uid: None,
            exposures: Vec::new(),
        }
    }
}

impl RtImageHeader {
    /// The image's angle, else the first exposure's that has one.
    fn angle_or_exposures(
        own: Option<f32>,
        exposures: &[RtImageExposure],
        pick: impl Fn(&RtImageExposure) -> Option<f32>,
    ) -> Option<f32> {
        own.or_else(|| exposures.iter().find_map(pick))
    }

    pub fn gantry_deg(&self) -> Option<f32> {
        Self::angle_or_exposures(self.gantry_angle_deg, &self.exposures, |e| {
            e.gantry_angle_deg
        })
    }

    pub fn collimator_deg(&self) -> Option<f32> {
        Self::angle_or_exposures(self.collimator_angle_deg, &self.exposures, |e| {
            e.collimator_angle_deg
        })
    }

    pub fn couch_deg(&self) -> Option<f32> {
        Self::angle_or_exposures(self.patient_support_angle_deg, &self.exposures, |e| {
            e.patient_support_angle_deg
        })
    }

    /// The collimator angle an exposure's devices are rotated by: its own,
    /// else the image's, else 0.
    pub fn exposure_collimator_deg(&self, exposure: &RtImageExposure) -> f32 {
        exposure
            .collimator_angle_deg
            .or(self.collimator_angle_deg)
            .unwrap_or(0.0)
    }

    /// The summed meterset of the exposures, when any is above zero. A DRR
    /// carries 0, and "0.0 MU" next to a DRR is noise.
    pub fn meterset(&self) -> Option<f32> {
        let total: f32 = self.exposures.iter().filter_map(|e| e.meterset).sum();
        (total > 0.0).then_some(total)
    }
}

/// Frame 1 of an RT Image with the geometry that places it in the beam.
#[derive(Debug, Clone)]
pub struct RtImage2d {
    pub sop_uid: String,
    pub rows: usize,
    pub cols: usize,
    /// Rescaled pixel values, row-major, `rows * cols` long.
    pub pixels: Vec<f32>,
    /// Display window `(center, width)` in rescaled units: the image's own VOI
    /// when it has one, else the 1st–99th percentile of its pixels.
    pub window: (f64, f64),
    /// Draw dark where the window says bright: MONOCHROME1, or a Pixel
    /// Intensity Relationship Sign (0028,1041) of −1 — the two cancel.
    pub invert: bool,
    pub header: RtImageHeader,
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

    /// The way back: beam-plane `(u, v)` mm to pixel `(col, row)`. `None` when
    /// the map is singular (a zero pixel spacing or scale), which
    /// [`rt_image_to_iso_plane`] never builds.
    pub fn inverse(&self) -> Option<BeamToImageMap> {
        let [a, c] = self.per_col;
        let [b, d] = self.per_row;
        // [u, v] = origin + [[a, b], [c, d]] · [col, row]
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        Some(BeamToImageMap {
            origin: self.origin,
            inv: [[d / det, -b / det], [-c / det, a / det]],
        })
    }
}

/// The inverse of an [`ImageToBeamMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeamToImageMap {
    origin: [f32; 2],
    inv: [[f32; 2]; 2],
}

impl BeamToImageMap {
    /// Beam-plane `(u, v)` mm to pixel `(col, row)`.
    pub fn map(&self, uv: [f32; 2]) -> [f32; 2] {
        let du = uv[0] - self.origin[0];
        let dv = uv[1] - self.origin[1];
        [
            self.inv[0][0] * du + self.inv[0][1] * dv,
            self.inv[1][0] * du + self.inv[1][1] * dv,
        ]
    }
}

/// Rotate a point by an angle given as its `cos`/`sin`: counter-clockwise for
/// a positive angle, with `+x` turning into `+y`.
///
/// This is *the* collimator rotation: a beam limiting device coordinate goes
/// into the gantry frame through it, in the MLC pane, the standalone MLC
/// viewer and the RT Image set viewer alike, so the three can never disagree
/// on its sign.
#[inline]
pub fn rotate_cs(cos: f32, sin: f32, p: [f32; 2]) -> [f32; 2] {
    [p[0] * cos - p[1] * sin, p[0] * sin + p[1] * cos]
}

/// A point of the IEC BEAM LIMITING DEVICE frame in the gantry frame before
/// collimation, at the isocenter plane — what [`rt_image_to_iso_plane`]
/// places the pixels in.
pub fn bld_to_gantry(collimator_deg: f32, p: [f32; 2]) -> [f32; 2] {
    let (s, c) = collimator_deg.to_radians().sin_cos();
    rotate_cs(c, s, p)
}

/// How far a jaw edge is drawn when the other jaw pair is missing, in mm:
/// beyond any receptor, so the clipped line crosses the whole image.
const UNBOUNDED_EDGE_MM: f32 = 2000.0;

/// The jaws and leaf tips of one exposure as polylines in the BLD frame (mm
/// at the isocenter), ready to be put through [`bld_to_gantry`] and the
/// image map point by point — every map on the way is affine, so a straight
/// segment stays straight.
///
/// - Jaws: the X × Y rectangle; with one pair only, its two edges, long.
/// - MLC: per layer, the stepped outline of each bank's leaf tips across the
///   leaf boundaries, limited to the jaw opening. Every layer is drawn on its
///   own and nothing is filled: on a stacked MLC the delivered aperture is the
///   *intersection* of the layers, and an outline per layer claims neither
///   that nor a union.
pub fn field_outline(bld: &RtImageBld) -> Vec<Vec<[f32; 2]>> {
    let mut lines = Vec::new();
    match (bld.jaws_x_mm, bld.jaws_y_mm) {
        (Some([x0, x1]), Some([y0, y1])) => {
            lines.push(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]);
        }
        (Some(jx), None) => {
            for x in jx {
                lines.push(vec![[x, -UNBOUNDED_EDGE_MM], [x, UNBOUNDED_EDGE_MM]]);
            }
        }
        (None, Some(jy)) => {
            for y in jy {
                lines.push(vec![[-UNBOUNDED_EDGE_MM, y], [UNBOUNDED_EDGE_MM, y]]);
            }
        }
        (None, None) => {}
    }
    if let Some(mlc) = &bld.mlc {
        for (l, layer) in mlc.def.layers.iter().enumerate() {
            let Some(positions) = mlc.positions_mm.get(l).and_then(|p| p.as_deref()) else {
                continue;
            };
            let travel_y = layer.travel_is_y();
            // Leaves travel along `along`; boundaries run across them.
            let (across_jaw, along_jaw) = if travel_y {
                (bld.jaws_x_mm, bld.jaws_y_mm)
            } else {
                (bld.jaws_y_mm, bld.jaws_x_mm)
            };
            let pairs = (positions.len() / 2).min(layer.leaf_boundaries_mm.len().saturating_sub(1));
            let b_off = positions.len() / 2;
            for bank in 0..2 {
                let mut line: Vec<[f32; 2]> = Vec::new();
                for k in 0..pairs {
                    let mut e0 = layer.leaf_boundaries_mm[k];
                    let mut e1 = layer.leaf_boundaries_mm[k + 1];
                    if e0 > e1 {
                        std::mem::swap(&mut e0, &mut e1);
                    }
                    if let Some([lo, hi]) = across_jaw {
                        e0 = e0.max(lo);
                        e1 = e1.min(hi);
                    }
                    if e1 <= e0 {
                        // Behind a jaw: ends the current run.
                        if line.len() > 1 {
                            lines.push(std::mem::take(&mut line));
                        }
                        line.clear();
                        continue;
                    }
                    let mut tip = positions[k + bank * b_off];
                    if let Some([lo, hi]) = along_jaw {
                        tip = tip.clamp(lo, hi);
                    }
                    let pt = |across: f32| {
                        if travel_y {
                            [across, tip]
                        } else {
                            [tip, across]
                        }
                    };
                    line.push(pt(e0));
                    line.push(pt(e1));
                }
                if line.len() > 1 {
                    lines.push(line);
                }
            }
        }
    }
    lines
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
    let h = &img.header;
    if h.plane != RtImagePlane::Normal {
        return None;
    }
    let [dr, dc] = h.pixel_spacing_mm?;
    if !(dr > 0.0 && dc > 0.0) {
        return None;
    }
    let [px, py] = h.position_mm.unwrap_or([
        -(img.cols.saturating_sub(1) as f32) * dc / 2.0,
        (img.rows.saturating_sub(1) as f32) * dr / 2.0,
    ]);
    let scale = magnification_to_iso(h);
    let (s, c) = h.receptor_angle_deg.to_radians().sin_cos();
    let rot = |u: f32, v: f32| [scale * (u * c - v * s), scale * (u * s + v * c)];
    Some(ImageToBeamMap {
        origin: rot(px, py),
        per_col: rot(dc, 0.0),
        per_row: rot(0.0, -dr),
    })
}

/// The factor receptor mm are scaled by onto the isocenter plane: `SAD / SID`,
/// or 1 without both. With SID = SAD (Eclipse DRRs, plan-87 §4) it is 1, and
/// the image is taken as lying in the isocenter plane already.
pub fn magnification_to_iso(h: &RtImageHeader) -> f32 {
    match (h.sad_mm, h.sid_mm) {
        (Some(sad), Some(sid)) if sad > 0.0 && sid > 0.0 => sad / sid,
        _ => 1.0,
    }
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
            rows,
            cols,
            pixels: vec![0.0; rows * cols],
            window: (0.0, 1.0),
            invert: false,
            header: RtImageHeader {
                pixel_spacing_mm: Some([1.0, 1.0]),
                ..RtImageHeader::default()
            },
        }
    }

    fn close_by(a: [f32; 2], b: [f32; 2], eps: f32) -> bool {
        (a[0] - b[0]).abs() < eps && (a[1] - b[1]).abs() < eps
    }

    /// The inverse undoes the forward map, with a receptor angle and a
    /// magnification in it.
    #[test]
    fn the_inverse_round_trips_the_map() {
        let mut img = image(200, 300);
        img.header.pixel_spacing_mm = Some([0.4, 0.5]);
        img.header.position_mm = Some([-70.0, 40.0]);
        img.header.receptor_angle_deg = 30.0;
        img.header.sad_mm = Some(1000.0);
        img.header.sid_mm = Some(1500.0);
        let m = rt_image_to_iso_plane(&img).unwrap();
        let inv = m.inverse().unwrap();
        for (c, r) in [(0.0, 0.0), (123.0, 45.5), (299.0, 199.0)] {
            let back = inv.map(m.map(c, r));
            assert!(close_by(back, [c, r], 1e-2), "{back:?} vs {c},{r}");
        }
    }

    #[test]
    fn a_singular_map_has_no_inverse() {
        let m = ImageToBeamMap {
            origin: [0.0, 0.0],
            per_col: [1.0, 0.0],
            per_row: [2.0, 0.0],
        };
        assert!(m.inverse().is_none());
    }

    /// The collimator turns `+x` into `+y` at 90°, back at 270°: the rotation
    /// the MLC pane applied before it was shared (`u·cos − v·sin`,
    /// `u·sin + v·cos`).
    #[test]
    fn the_collimator_rotation_has_the_established_sign() {
        assert!(close_by(bld_to_gantry(0.0, [3.0, 4.0]), [3.0, 4.0], 1e-5));
        assert!(close_by(bld_to_gantry(90.0, [1.0, 0.0]), [0.0, 1.0], 1e-5));
        assert!(close_by(bld_to_gantry(90.0, [0.0, 1.0]), [-1.0, 0.0], 1e-5));
        assert!(close_by(
            bld_to_gantry(270.0, [1.0, 0.0]),
            [0.0, -1.0],
            1e-5
        ));
        // The same as the pane's inline form, for an arbitrary angle.
        let (s, c) = 33.0_f32.to_radians().sin_cos();
        let (u, v) = (12.0, -7.0);
        assert!(close_by(
            bld_to_gantry(33.0, [u, v]),
            [u * c - v * s, u * s + v * c],
            1e-5
        ));
    }

    fn jaws(x: [f32; 2], y: [f32; 2]) -> RtImageBld {
        RtImageBld {
            jaws_x_mm: Some(x),
            jaws_y_mm: Some(y),
            mlc: None,
        }
    }

    /// A symmetric 10 × 10 cm field at collimator 0, SID 1500, SAD 1000,
    /// 0.4 mm pixels on a 1001 × 1001 receptor centred on the axis: at the
    /// isocenter a pixel is 0.4·(1000/1500) mm, so ±50 mm is ±187.5 pixels
    /// about the centre pixel 500.
    #[test]
    fn a_field_lands_on_the_expected_pixels() {
        let mut img = image(1001, 1001);
        img.header.pixel_spacing_mm = Some([0.4, 0.4]);
        img.header.sad_mm = Some(1000.0);
        img.header.sid_mm = Some(1500.0);
        let inv = rt_image_to_iso_plane(&img).unwrap().inverse().unwrap();
        let rect = &field_outline(&jaws([-50.0, 50.0], [-50.0, 50.0]))[0];
        let px: Vec<[f32; 2]> = rect
            .iter()
            .map(|&p| inv.map(bld_to_gantry(0.0, p)))
            .collect();
        // (x0, y0) is the lower left in the beam frame: left and *down* the
        // image, so a larger row.
        assert!(close_by(px[0], [312.5, 687.5], 1e-2), "{:?}", px[0]);
        assert!(close_by(px[2], [687.5, 312.5], 1e-2), "{:?}", px[2]);
    }

    #[test]
    fn a_rectangle_or_two_long_edges_for_the_jaws() {
        let rect = field_outline(&jaws([-10.0, 20.0], [-30.0, 40.0]));
        assert_eq!(rect.len(), 1);
        assert_eq!(rect[0].len(), 5, "closed");
        let only_y = field_outline(&RtImageBld {
            jaws_y_mm: Some([-5.0, 5.0]),
            ..RtImageBld::default()
        });
        assert_eq!(only_y.len(), 2);
        assert!(only_y.iter().all(|l| l[0][0] < -1000.0 && l[1][0] > 1000.0));
        assert!(field_outline(&RtImageBld::default()).is_empty());
    }

    fn mlcx(boundaries: Vec<f32>) -> crate::model::RtMlcLayer {
        crate::model::RtMlcLayer {
            device_type: "MLCX".into(),
            label: "X".into(),
            leaf_boundaries_mm: boundaries,
            travel_angle_deg: 0.0,
            proximal_distance_mm: None,
        }
    }

    /// Two pairs, 10 mm wide: bank A tips at −20 / −30, bank B at 20 / 25.
    /// Each bank is one stepped line; tips past the X jaws are clamped onto
    /// them, and a pair behind the Y jaws is left out.
    #[test]
    fn leaf_tips_make_a_stepped_line_per_bank_inside_the_jaws() {
        let bld = RtImageBld {
            jaws_x_mm: Some([-25.0, 40.0]),
            jaws_y_mm: Some([-10.0, 10.0]),
            mlc: Some(RtImageMlc {
                def: RtMlcDefinition {
                    layers: vec![mlcx(vec![-20.0, -10.0, 0.0, 10.0])],
                    encoding: crate::model::MlcEncoding::Enumerated,
                },
                // Pair 0 lies at y −20…−10: behind the Y jaw.
                positions_mm: vec![Some(vec![0.0, -20.0, -30.0, 0.0, 20.0, 25.0])],
            }),
        };
        let lines = field_outline(&bld);
        assert_eq!(lines.len(), 3, "jaw rectangle + one line per bank");
        let bank_a = &lines[1];
        assert_eq!(
            bank_a,
            &vec![[-20.0, -10.0], [-20.0, 0.0], [-25.0, 0.0], [-25.0, 10.0]],
            "−30 clamped onto the X jaw at −25"
        );
        let bank_b = &lines[2];
        assert_eq!(
            bank_b,
            &vec![[20.0, -10.0], [20.0, 0.0], [25.0, 0.0], [25.0, 10.0]]
        );
    }

    /// A stacked MLC draws each layer on its own.
    #[test]
    fn every_layer_of_a_stacked_mlc_gets_its_own_lines() {
        let layer = |label: &str| crate::model::RtMlcLayer {
            label: label.into(),
            ..mlcx(vec![-5.0, 5.0])
        };
        let bld = RtImageBld {
            mlc: Some(RtImageMlc {
                def: RtMlcDefinition {
                    layers: vec![layer("X1"), layer("X2")],
                    encoding: crate::model::MlcEncoding::VendorLayered,
                },
                positions_mm: vec![Some(vec![-3.0, 3.0]), Some(vec![-2.0, 4.0])],
            }),
            ..RtImageBld::default()
        };
        assert_eq!(field_outline(&bld).len(), 4);
    }

    #[test]
    fn image_kinds_parse_and_sort_drr_before_portal() {
        assert_eq!(RtImageKind::parse(" drr "), RtImageKind::Drr);
        assert_eq!(RtImageKind::parse("PORTAL"), RtImageKind::Portal);
        assert_eq!(RtImageKind::parse(""), RtImageKind::Unknown);
        assert_eq!(
            RtImageKind::parse("Vendor X"),
            RtImageKind::Other("Vendor X".into())
        );
        assert_eq!(RtImageKind::Other("Vendor X".into()).label(), "Vendor X");
        assert!(RtImageKind::Drr.sort_rank() < RtImageKind::Portal.sort_rank());
    }

    #[test]
    fn an_exposures_own_collimator_angle_wins() {
        let mut h = RtImageHeader {
            collimator_angle_deg: Some(10.0),
            ..RtImageHeader::default()
        };
        let own = RtImageExposure {
            collimator_angle_deg: Some(45.0),
            ..RtImageExposure::default()
        };
        assert_eq!(h.exposure_collimator_deg(&own), 45.0);
        assert_eq!(h.exposure_collimator_deg(&RtImageExposure::default()), 10.0);
        h.collimator_angle_deg = None;
        assert_eq!(h.exposure_collimator_deg(&RtImageExposure::default()), 0.0);
        // The image's angle, else the first exposure's.
        h.exposures = vec![own];
        assert_eq!(h.collimator_deg(), Some(45.0));
    }

    #[test]
    fn a_zero_meterset_is_no_meterset() {
        let mut h = RtImageHeader {
            exposures: vec![RtImageExposure {
                meterset: Some(0.0),
                ..RtImageExposure::default()
            }],
            ..RtImageHeader::default()
        };
        assert_eq!(h.meterset(), None);
        h.exposures.push(RtImageExposure {
            meterset: Some(12.5),
            ..RtImageExposure::default()
        });
        assert_eq!(h.meterset(), Some(12.5));
    }

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
    }

    /// RT Image Position puts the centre of a 101×101 image, 0.5 mm pixels,
    /// on the beam axis; rows run down, columns right.
    #[test]
    fn the_centre_pixel_lands_on_the_axis() {
        let mut img = image(101, 101);
        img.header.pixel_spacing_mm = Some([0.5, 0.5]);
        img.header.position_mm = Some([-25.0, 25.0]);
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
        img.header.position_mm = Some([-150.0, 150.0]);
        img.header.pixel_spacing_mm = Some([150.0, 150.0]);
        img.header.sad_mm = Some(1000.0);
        img.header.sid_mm = Some(1500.0);
        let m = rt_image_to_iso_plane(&img).unwrap();
        assert!(close(m.map(0.0, 0.0), [-100.0, 100.0]));
        assert!(close(m.map(2.0, 1.0), [100.0, 0.0]));
    }

    /// A 90° receptor angle turns +u into +v (counter-clockwise seen from the
    /// source).
    #[test]
    fn a_90_degree_receptor_angle_rotates_the_image() {
        let mut img = image(3, 3);
        img.header.position_mm = Some([-1.0, 1.0]);
        img.header.receptor_angle_deg = 90.0;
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
        img.header.plane = RtImagePlane::NonNormal;
        assert!(rt_image_to_iso_plane(&img).is_none());
        let mut img = image(3, 3);
        img.header.pixel_spacing_mm = None;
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
