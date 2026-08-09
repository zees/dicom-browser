use rayon::prelude::*;

use crate::model::{ImageVolume, PatientPosition, RtControlPoint, RtPlanBeam};

use super::geometry::{add3, cross3, dot3, normalize3, scale3};

pub(super) struct BevProjection {
    pub(super) iso_center_mm: [f32; 3],
    /// BLD-frame axes (collimator-rotated).  Used by the BEV renderer and for
    /// anything that wants BLD coordinates.
    pub(super) right: [f32; 3],
    pub(super) up: [f32; 3],
    /// Pre-collimation beam-frame axes.  Used by the MLC view to show anatomy
    /// in the natural beam orientation while the field aperture is rotated.
    pub(super) right_beam: [f32; 3],
    pub(super) up_beam: [f32; 3],
    pub(super) collimator_angle_deg: f32,
    pub(super) beam_dir: [f32; 3],
    pub(super) extent_mm: f32,
    pub(super) depth_half_mm: f32,
}

pub(super) struct BevRenderResult {
    pub(super) image: egui::ColorImage,
    pub(super) extent_mm: f32,
}

pub(super) fn compute_bev_projection(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    control_point: &RtControlPoint,
    patient_position: PatientPosition,
    iso_center_override: Option<[f32; 3]>,
    extent_override: Option<f32>,
) -> BevProjection {
    let iso_center_mm = iso_center_override
        .or(control_point.isocenter_mm)
        .unwrap_or_else(|| volume_center_patient_mm(vol, primary_iop));

    // The whole frame is built in the room and rotated into the patient once,
    // by the patient position. Rotating it as a unit is what keeps it a frame:
    // the rotation is proper, so the axes stay orthonormal and right-handed and
    // the collimator rotation below is unaffected by which position it is.
    let beam_room = beam_direction(
        control_point.gantry_angle_deg,
        control_point.patient_support_angle_deg,
    );
    let (right_room, up_room) = beam_frame_axes(beam_room, control_point.patient_support_angle_deg);
    let beam_dir = patient_position.to_patient(beam_room);
    let right_beam = patient_position.to_patient(right_room);
    let up_beam = patient_position.to_patient(up_room);

    let collimator_rad = control_point.collimator_angle_deg.to_radians();
    let right = rotate_about_axis(right_beam, beam_dir, collimator_rad);
    let up = rotate_about_axis(up_beam, beam_dir, collimator_rad);

    let mut extent_mm = 0.0_f32;
    let mut depth_half_mm = 0.0_f32;
    for corner in volume_corners_patient_mm(vol, primary_iop) {
        let rel = [
            corner[0] - iso_center_mm[0],
            corner[1] - iso_center_mm[1],
            corner[2] - iso_center_mm[2],
        ];
        extent_mm = extent_mm.max(dot3(rel, right).abs());
        extent_mm = extent_mm.max(dot3(rel, up).abs());
        depth_half_mm = depth_half_mm.max(dot3(rel, beam_dir).abs());
    }

    let computed_extent_mm = (extent_mm * 1.05).max(50.0);

    BevProjection {
        iso_center_mm,
        right,
        up,
        right_beam,
        up_beam,
        collimator_angle_deg: control_point.collimator_angle_deg,
        beam_dir,
        extent_mm: extent_override.unwrap_or(computed_extent_mm),
        depth_half_mm: (depth_half_mm * 1.05).max(100.0),
    }
}

pub(super) fn beam_reference_isocenter(
    beam: &RtPlanBeam,
    vol: &ImageVolume,
    primary_iop: [f32; 6],
) -> [f32; 3] {
    beam.control_points
        .iter()
        .find_map(|cp| cp.isocenter_mm)
        .unwrap_or_else(|| volume_center_patient_mm(vol, primary_iop))
}

pub(super) fn beam_extent_mm(
    beam: &RtPlanBeam,
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    patient_position: PatientPosition,
) -> f32 {
    let iso_center_mm = beam_reference_isocenter(beam, vol, primary_iop);
    beam.control_points
        .iter()
        .map(|cp| {
            compute_bev_projection(
                vol,
                primary_iop,
                cp,
                patient_position,
                Some(iso_center_mm),
                None,
            )
            .extent_mm
        })
        .fold(50.0_f32, f32::max)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_bev_image(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    beam: &RtPlanBeam,
    control_point: &RtControlPoint,
    patient_position: PatientPosition,
    wc: f64,
    ww: f64,
    size_px: usize,
    extent_mm: f32,
) -> BevRenderResult {
    let iso_center_mm = beam_reference_isocenter(beam, vol, primary_iop);
    let projection = compute_bev_projection(
        vol,
        primary_iop,
        control_point,
        patient_position,
        Some(iso_center_mm),
        Some(extent_mm),
    );
    let lower = wc - ww / 2.0;
    let range = ww.max(1.0);
    let depth = projection.depth_half_mm;
    let extent = projection.extent_mm;
    let samples = 96usize;

    let pixels: Vec<egui::Color32> = (0..size_px * size_px)
        .into_par_iter()
        .map(|idx| {
            let row = idx / size_px;
            let col = idx % size_px;

            let u = (((col as f32 + 0.5) / size_px as f32) * 2.0 - 1.0) * extent;
            let v = (1.0 - ((row as f32 + 0.5) / size_px as f32) * 2.0) * extent;
            let plane_point = add3(
                projection.iso_center_mm,
                add3(scale3(projection.right, u), scale3(projection.up, v)),
            );

            let mut best = 0.0_f32;
            let mut hit = false;
            for sample_idx in 0..samples {
                let t = -depth + (2.0 * depth) * ((sample_idx as f32 + 0.5) / samples as f32);
                let patient_point = add3(plane_point, scale3(projection.beam_dir, t));
                if let Some((zf, yf, xf)) = patient_to_voxel(primary_iop, vol, patient_point) {
                    let hu = sample_trilinear(vol, zf, yf, xf) as f64;
                    let norm = ((hu - lower) / range).clamp(0.0, 1.0) as f32;
                    best = best.max(norm);
                    hit = true;
                }
            }

            if !hit {
                return egui::Color32::BLACK;
            }

            let gray = (best * 255.0) as u8;
            egui::Color32::from_gray(gray)
        })
        .collect();

    BevRenderResult {
        image: egui::ColorImage {
            size: [size_px, size_px],
            pixels,
            source_size: egui::epaint::vec2(size_px as f32, size_px as f32),
        },
        extent_mm: extent,
    }
}

/// Oblique single-slice MPR at the beam isocenter plane.
///
/// Samples the CT volume once per pixel along the pre-collimation beam axes
/// (`right_beam` / `up_beam`), without any MIP.  The result is a square image
/// whose axes align with the non-collimated beam frame so it registers directly
/// with structure contours drawn the same way in the MLC view.
///
/// When `dose` is `Some`, the dose grid is reconstructed in the *same* beam
/// plane and blended over the CT as a colour wash, matching the dose overlay
/// shown in the axial/coronal/sagittal views.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_beam_plane_slice(
    vol: &ImageVolume,
    primary_iop: [f32; 6],
    beam: &RtPlanBeam,
    control_point: &RtControlPoint,
    patient_position: PatientPosition,
    wc: f64,
    ww: f64,
    size_px: usize,
    extent_mm: f32,
    dose: Option<&super::slice_extraction::DoseOverlayParams>,
) -> egui::ColorImage {
    use super::slice_extraction::{DoseSamplingMode, composite_dose_wash_pixel};

    let iso_center_mm = beam_reference_isocenter(beam, vol, primary_iop);
    let projection = compute_bev_projection(
        vol,
        primary_iop,
        control_point,
        patient_position,
        Some(iso_center_mm),
        Some(extent_mm),
    );
    let iso = projection.iso_center_mm;
    let right = projection.right_beam;
    let up = projection.up_beam;
    let lower = wc - ww / 2.0;
    let range = ww.max(1.0);

    let pixels: Vec<egui::Color32> = (0..size_px * size_px)
        .into_par_iter()
        .map(|idx| {
            let row = idx / size_px;
            let col = idx % size_px;
            let u = (((col as f32 + 0.5) / size_px as f32) * 2.0 - 1.0) * extent_mm;
            let v = (1.0 - ((row as f32 + 0.5) / size_px as f32) * 2.0) * extent_mm;
            let patient_mm = add3(iso, add3(scale3(right, u), scale3(up, v)));
            // CT background: mid-grey window, black outside the volume.
            let base = match patient_to_voxel(primary_iop, vol, patient_mm) {
                Some((zf, yf, xf)) => {
                    let hu = sample_trilinear(vol, zf, yf, xf) as f64;
                    let norm = ((hu - lower) / range).clamp(0.0, 1.0) as f32;
                    egui::Color32::from_gray((norm * 255.0) as u8)
                }
                None => egui::Color32::BLACK,
            };
            // Dose wash reconstructed in the same plane, blended over the CT.
            match dose {
                Some(d) => composite_dose_wash_pixel(
                    base,
                    d,
                    patient_mm,
                    DoseSamplingMode::NearestNeighbor,
                ),
                None => base,
            }
        })
        .collect();

    egui::ColorImage {
        size: [size_px, size_px],
        pixels,
        source_size: egui::epaint::vec2(size_px as f32, size_px as f32),
    }
}

/// Unit vector the beam travels along (source → isocenter) in the **room**
/// frame, from the IEC 61217 gantry and patient-support angles.
///
/// The room frame is written in patient-LPS components, which makes it
/// identical to patient LPS for a head-first supine patient and *only* for one:
/// [`PatientPosition::to_patient`] turns it into the real patient's frame, and
/// [`compute_bev_projection`] applies that to the whole beam frame at once.
/// Callers that genuinely want the room — the room's-eye linac badge, whose
/// scene is built there — use this directly.
///
/// The couch turns the patient about the room-vertical axis, which for HFS is
/// the patient's A-P axis (+Y): the beam direction is the couch-0 direction
/// `(-sin g, cos g, 0)` rotated about Y by the couch angle. A gantry-0 beam
/// therefore stays `(0, 1, 0)` for every couch angle, and a couch-90 arc orbits
/// in the sagittal plane.
pub(super) fn beam_direction(gantry_deg: f32, couch_deg: f32) -> [f32; 3] {
    let gantry = gantry_deg.to_radians();
    let couch = couch_deg.to_radians();
    normalize3([
        -gantry.sin() * couch.cos(),
        gantry.cos(),
        gantry.sin() * couch.sin(),
    ])
}

/// Screen-right and screen-up of the beam's-eye view, in the room frame (see
/// [`beam_direction`]), before the collimator angle is applied.
///
/// The reference up is the **machine's** longitudinal axis — the couch's own
/// axis, turned by the couch angle — which is the beam-limiting-device frame
/// the leaves are drawn in. Which anatomy that puts at the top of the image is
/// the patient position's business, not this function's: head-first sends the
/// crown up, feet-first sends the feet up, and both are correct pictures of the
/// same machine. Two things follow, and both are the point:
///
/// - It is *exactly* perpendicular to `beam_direction(g, couch)` for every pair
///   of angles, because the couch rotation turns the beam direction and this
///   axis together. So the cross products never degenerate, and no fallback
///   axis — no threshold — is needed anywhere.
/// - The aperture is painted in screen space at the collimator angle, i.e. it
///   assumes these axes *are* the BLD frame. For a couch-kicked beam they used
///   not to be, which put the leaves at the wrong angle over the anatomy.
///
/// The earlier version locked the reference to patient-superior and swapped to
/// patient-left once the beam came within 18° of the couch axis
/// (`|beam_dir.z| ≥ 0.95`). That swap rotates the frame by a full 90° between
/// one control point and the next: a non-coplanar arc — couch within 18° of
/// ±90, gantry sweeping through 71.8°…108.2° — flipped its anatomy sideways
/// mid-delivery while the aperture stayed put. Coplanar beams never reached the
/// threshold, which is why it survived so long.
fn beam_frame_axes(beam_dir: [f32; 3], couch_deg: f32) -> ([f32; 3], [f32; 3]) {
    let (sin_couch, cos_couch) = couch_deg.to_radians().sin_cos();
    let machine_up = [sin_couch, 0.0, cos_couch];

    // Treat the BEV as a camera looking from the source toward isocenter.
    // Using forward × up keeps the image handedness consistent with that view.
    let right_beam = normalize3(cross3(beam_dir, machine_up));
    let up_beam = normalize3(cross3(right_beam, beam_dir));
    (right_beam, up_beam)
}

fn rotate_about_axis(v: [f32; 3], axis: [f32; 3], angle_rad: f32) -> [f32; 3] {
    let axis = normalize3(axis);
    let cos = angle_rad.cos();
    let sin = angle_rad.sin();
    let term1 = scale3(v, cos);
    let term2 = scale3(cross3(axis, v), sin);
    let term3 = scale3(axis, dot3(axis, v) * (1.0 - cos));
    add3(add3(term1, term2), term3)
}

fn volume_center_patient_mm(vol: &ImageVolume, primary_iop: [f32; 6]) -> [f32; 3] {
    let (dz, dy, dx) = vol.spacing;
    let z = (vol.n_slices().saturating_sub(1) as f32) * dz * 0.5;
    let y = (vol.rows().saturating_sub(1) as f32) * dy * 0.5;
    let x = (vol.cols().saturating_sub(1) as f32) * dx * 0.5;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]];
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]];
    let normal = cross3(col_dir, row_dir);
    add3(
        vol.origin,
        add3(
            scale3(col_dir, x),
            add3(scale3(row_dir, y), scale3(normal, z)),
        ),
    )
}

fn volume_corners_patient_mm(vol: &ImageVolume, primary_iop: [f32; 6]) -> [[f32; 3]; 8] {
    let (dz, dy, dx) = vol.spacing;
    let max_z = (vol.n_slices().saturating_sub(1) as f32) * dz;
    let max_y = (vol.rows().saturating_sub(1) as f32) * dy;
    let max_x = (vol.cols().saturating_sub(1) as f32) * dx;
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]];
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]];
    let normal = cross3(col_dir, row_dir);
    let x_vec = scale3(col_dir, max_x);
    let y_vec = scale3(row_dir, max_y);
    let z_vec = scale3(normal, max_z);
    let origin = vol.origin;

    [
        origin,
        add3(origin, x_vec),
        add3(origin, y_vec),
        add3(add3(origin, x_vec), y_vec),
        add3(origin, z_vec),
        add3(add3(origin, z_vec), x_vec),
        add3(add3(origin, z_vec), y_vec),
        add3(add3(add3(origin, z_vec), x_vec), y_vec),
    ]
}

fn patient_to_voxel(
    primary_iop: [f32; 6],
    vol: &ImageVolume,
    patient_mm: [f32; 3],
) -> Option<(f32, f32, f32)> {
    let col_dir = [primary_iop[0], primary_iop[1], primary_iop[2]];
    let row_dir = [primary_iop[3], primary_iop[4], primary_iop[5]];
    let normal = cross3(col_dir, row_dir);
    let offset = [
        patient_mm[0] - vol.origin[0],
        patient_mm[1] - vol.origin[1],
        patient_mm[2] - vol.origin[2],
    ];
    let (dz, dy, dx) = vol.spacing;
    if dx <= 0.0 || dy <= 0.0 || dz <= 0.0 {
        return None;
    }
    let x = dot3(offset, col_dir) / dx;
    let y = dot3(offset, row_dir) / dy;
    let z = dot3(offset, normal) / dz;

    let max_x = vol.cols().saturating_sub(1) as f32;
    let max_y = vol.rows().saturating_sub(1) as f32;
    let max_z = vol.n_slices().saturating_sub(1) as f32;
    if x < 0.0 || y < 0.0 || z < 0.0 || x > max_x || y > max_y || z > max_z {
        return None;
    }
    Some((z, y, x))
}

fn sample_trilinear(vol: &ImageVolume, zf: f32, yf: f32, xf: f32) -> f32 {
    let nz = vol.n_slices() as isize;
    let ny = vol.rows() as isize;
    let nx = vol.cols() as isize;

    let z0 = zf.floor() as isize;
    let y0 = yf.floor() as isize;
    let x0 = xf.floor() as isize;
    let z1 = (z0 + 1).min(nz - 1);
    let y1 = (y0 + 1).min(ny - 1);
    let x1 = (x0 + 1).min(nx - 1);

    let tz = zf - z0 as f32;
    let ty = yf - y0 as f32;
    let tx = xf - x0 as f32;

    let s = |z: isize, y: isize, x: isize| -> f32 {
        if z < 0 || y < 0 || x < 0 || z >= nz || y >= ny || x >= nx {
            return 0.0;
        }
        vol.data[[z as usize, y as usize, x as usize]]
    };

    let c00 = s(z0, y0, x0) * (1.0 - tx) + s(z0, y0, x1) * tx;
    let c01 = s(z0, y1, x0) * (1.0 - tx) + s(z0, y1, x1) * tx;
    let c10 = s(z1, y0, x0) * (1.0 - tx) + s(z1, y0, x1) * tx;
    let c11 = s(z1, y1, x0) * (1.0 - tx) + s(z1, y1, x1) * tx;
    let c0 = c00 * (1.0 - ty) + c01 * ty;
    let c1 = c10 * (1.0 - ty) + c11 * ty;
    c0 * (1.0 - tz) + c1 * tz
}

#[cfg(test)]
mod tests {
    use super::{PatientPosition, beam_direction, beam_frame_axes};

    /// The full beam frame in patient LPS, the way `compute_bev_projection`
    /// builds it: room frame first, then one rotation by the patient position.
    /// Returns `(beam_dir, right, up)`.
    fn patient_frame(
        gantry_deg: f32,
        couch_deg: f32,
        position: PatientPosition,
    ) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let beam_room = beam_direction(gantry_deg, couch_deg);
        let (right_room, up_room) = beam_frame_axes(beam_room, couch_deg);
        (
            position.to_patient(beam_room),
            position.to_patient(right_room),
            position.to_patient(up_room),
        )
    }

    fn assert_vec3_close(actual: [f32; 3], expected: [f32; 3]) {
        for (actual_component, expected_component) in actual.into_iter().zip(expected) {
            assert!(
                (actual_component - expected_component).abs() <= 1e-4,
                "expected {expected_component}, got {actual_component}",
            );
        }
    }

    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    /// Angle between two unit vectors, in degrees.
    fn angle_deg(a: [f32; 3], b: [f32; 3]) -> f32 {
        dot(a, b).clamp(-1.0, 1.0).acos().to_degrees()
    }

    #[test]
    fn gantry_zero_uses_source_view_handedness() {
        let beam_dir = beam_direction(0.0, 0.0);
        let (right, up) = beam_frame_axes(beam_dir, 0.0);

        assert_vec3_close(beam_dir, [0.0, 1.0, 0.0]);
        assert_vec3_close(right, [1.0, 0.0, 0.0]);
        assert_vec3_close(up, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn gantry_zero_beam_is_couch_invariant() {
        // An AP beam travels along the couch rotation axis, so turning the
        // couch must not move it.
        for couch in [0.0, 30.0, 90.0, 290.0, 330.0] {
            assert_vec3_close(beam_direction(0.0, couch), [0.0, 1.0, 0.0]);
        }
    }

    #[test]
    fn couch_rotation_tilts_the_arc_plane_about_y() {
        // Couch 0: a gantry orbit lies in the transverse plane (normal +Z).
        for g in [30.0, 90.0, 200.0] {
            assert!(beam_direction(g, 0.0)[2].abs() <= 1e-4);
        }
        // Couch 90: the same orbit lies in the sagittal plane (normal +X);
        // the gantry-90 lateral beam has become a vertex beam along +Z.
        for g in [30.0, 90.0, 200.0] {
            assert!(beam_direction(g, 90.0)[0].abs() <= 1e-4);
        }
        assert_vec3_close(beam_direction(90.0, 90.0), [0.0, 0.0, 1.0]);
        // Couch 270 (= -90) mirrors: vertex beam from the other side.
        assert_vec3_close(beam_direction(90.0, 270.0), [0.0, 0.0, -1.0]);
    }

    /// Orthonormal at *every* angle pair, not just the cardinal ones — the
    /// cardinal set is exactly what let a frame that breaks in between through.
    #[test]
    fn beam_frame_axes_stay_orthonormal_everywhere() {
        let norm = |v: [f32; 3]| dot(v, v).sqrt();
        for couch_i in 0..72 {
            for gantry_i in 0..72 {
                let (gantry_deg, couch_deg) = (gantry_i as f32 * 5.0, couch_i as f32 * 5.0);
                let beam_dir = beam_direction(gantry_deg, couch_deg);
                let (right, up) = beam_frame_axes(beam_dir, couch_deg);
                let ctx = format!("g={gantry_deg} t={couch_deg}");

                assert!(dot(beam_dir, right).abs() <= 1e-4, "{ctx}");
                assert!(dot(beam_dir, up).abs() <= 1e-4, "{ctx}");
                assert!(dot(right, up).abs() <= 1e-4, "{ctx}");
                assert!((norm(beam_dir) - 1.0).abs() <= 1e-4, "{ctx}");
                assert!((norm(right) - 1.0).abs() <= 1e-4, "{ctx}");
                assert!((norm(up) - 1.0).abs() <= 1e-4, "{ctx}");
            }
        }
    }

    /// The frame must turn *continuously* as a beam sweeps: a jump between two
    /// control points shows up as the anatomy flipping sideways under an
    /// aperture that stays put, which is what a non-coplanar arc used to do at
    /// `|beam_dir.z| = 0.95`.
    #[test]
    fn the_beam_frame_never_jumps_as_the_gantry_sweeps() {
        // Couch 90 is the case that broke; 71.8° and 108.2° are where the old
        // threshold sat, and the sweep steps across both.
        for couch_deg in [0.0, 45.0, 89.0, 90.0, 91.0, 270.0, 315.0] {
            for step in 0..720 {
                let (a, b) = (step as f32 * 0.5, step as f32 * 0.5 + 0.5);
                let (right_a, up_a) = beam_frame_axes(beam_direction(a, couch_deg), couch_deg);
                let (right_b, up_b) = beam_frame_axes(beam_direction(b, couch_deg), couch_deg);
                // Half a degree of gantry may turn the frame by half a degree,
                // never by more. The old code turned it by 90° here.
                for (x, y, axis) in [(right_a, right_b, "right"), (up_a, up_b, "up")] {
                    let turned = angle_deg(x, y);
                    assert!(
                        turned <= 0.75,
                        "couch {couch_deg}: {axis} turned {turned:.1}° \
                         between gantry {a} and {b}"
                    );
                }
            }
        }
    }

    /// A head-first supine plan must look *exactly* as it did before the
    /// patient position entered the beam frame — the room frame and patient LPS
    /// are the same thing there, and every existing test above pins the room.
    #[test]
    fn head_first_supine_leaves_the_beam_frame_alone() {
        for couch_deg in [0.0, 45.0, 90.0, 270.0] {
            for gantry_deg in [0.0, 37.0, 90.0, 180.0, 271.0] {
                let beam_room = beam_direction(gantry_deg, couch_deg);
                let (right_room, up_room) = beam_frame_axes(beam_room, couch_deg);
                let (beam, right, up) = patient_frame(gantry_deg, couch_deg, PatientPosition::Hfs);
                assert_vec3_close(beam, beam_room);
                assert_vec3_close(right, right_room);
                assert_vec3_close(up, up_room);
            }
        }
    }

    /// The reported bug. A feet-first supine patient is turned 180° about the
    /// room vertical, so the same machine angles land on the other side of the
    /// body and the beam's-eye view puts the feet at the top — the aperture is
    /// drawn in the machine's frame and does not move, so getting this wrong
    /// shows up as anatomy rotated 180° under the leaves.
    #[test]
    fn feet_first_supine_turns_the_beam_frame_by_180_degrees() {
        // Gantry 0 is an AP beam either way: it travels along the couch's
        // rotation axis, which no patient position touches.
        let (beam, right, up) = patient_frame(0.0, 0.0, PatientPosition::Ffs);
        assert_vec3_close(beam, [0.0, 1.0, 0.0]);
        // …but the image is mirrored: screen-right is the patient's right and
        // screen-up is inferior, both the opposite of the HFS picture.
        assert_vec3_close(right, [-1.0, 0.0, 0.0]);
        assert_vec3_close(up, [0.0, 0.0, -1.0]);

        // Gantry 90: the source stands on the patient's right, so the beam
        // travels toward their left (+x), where HFS has it travelling to −x.
        let (beam, _, up) = patient_frame(90.0, 0.0, PatientPosition::Ffs);
        assert_vec3_close(beam, [1.0, 0.0, 0.0]);
        assert_vec3_close(up, [0.0, 0.0, -1.0]);
    }

    /// Prone flips the *other* pair: the patient's left–right and the beam's
    /// entry side both reverse, while the head stays at the top of the view.
    #[test]
    fn prone_flips_left_right_and_entry_side_but_not_the_head() {
        let (beam, right, up) = patient_frame(0.0, 0.0, PatientPosition::Hfp);
        // Gantry 0 is still straight down onto the couch — which is now the
        // patient's back, so the beam runs posterior → anterior.
        assert_vec3_close(beam, [0.0, -1.0, 0.0]);
        assert_vec3_close(right, [-1.0, 0.0, 0.0]);
        assert_vec3_close(up, [0.0, 0.0, 1.0]);
    }

    /// Whatever the position, the frame stays an orthonormal right-handed
    /// camera: `right = beam × up`. A left-handed frame would mirror the BEV,
    /// which is the same clinical error as putting the beam on the wrong side.
    #[test]
    fn every_position_keeps_an_orthonormal_right_handed_frame() {
        use PatientPosition as P;
        for position in [
            P::Hfs,
            P::Ffs,
            P::Hfp,
            P::Ffp,
            P::Hfdr,
            P::Hfdl,
            P::Ffdr,
            P::Ffdl,
        ] {
            for couch_i in 0..12 {
                for gantry_i in 0..12 {
                    let (g, t) = (gantry_i as f32 * 30.0, couch_i as f32 * 30.0);
                    let (beam, right, up) = patient_frame(g, t, position);
                    let ctx = format!("{} g={g} t={t}", position.as_str());
                    assert!(dot(beam, right).abs() <= 1e-4, "{ctx}");
                    assert!(dot(beam, up).abs() <= 1e-4, "{ctx}");
                    assert!(dot(right, up).abs() <= 1e-4, "{ctx}");
                    let cross = [
                        beam[1] * up[2] - beam[2] * up[1],
                        beam[2] * up[0] - beam[0] * up[2],
                        beam[0] * up[1] - beam[1] * up[0],
                    ];
                    assert!(dot(cross, right) > 0.999, "{ctx}: frame is left-handed");
                }
            }
        }
    }

    /// Cranial stays up, whatever the gantry does — and for a kicked couch,
    /// "cranial" is the couch's own long axis, because that is the axis the
    /// leaves are mounted against.
    #[test]
    fn the_beam_frame_up_is_the_couch_axis() {
        for gantry_deg in [0.0, 37.0, 90.0, 180.0, 271.0] {
            // Coplanar: patient-superior, exactly as before this was fixed —
            // no coplanar plan changes appearance.
            let (_, up) = beam_frame_axes(beam_direction(gantry_deg, 0.0), 0.0);
            assert_vec3_close(up, [0.0, 0.0, 1.0]);

            // Couch 90: the patient's head now points along +X in the room, so
            // that is what the beam's-eye view puts at the top.
            let (_, up) = beam_frame_axes(beam_direction(gantry_deg, 90.0), 90.0);
            assert_vec3_close(up, [1.0, 0.0, 0.0]);
        }
    }
}
