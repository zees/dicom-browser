//! BRTO reference check (plan-76 §3.4): does every referenced contour lie on
//! the image it references?
//!
//! An IHE-RO BRTO structure set references one image per contour, and the
//! contour must lie in that image's plane. In raw contour mode such a contour
//! is shown on the slot holding its referenced instance — never by slab
//! distance — and flagged when its plane is more than [`BRTO_TOLERANCE_MM`]
//! from the image's `ImagePositionPatient` plane, or when the instance it
//! references is not in the series.
//!
//! Only *referenced* contours take part: a referenced SOP instance and a
//! `ReferencedImage` sampling geometry. HDSS contours (Source Pixel Planes)
//! and unreferenced ones keep the slab capture and are never flagged — unless
//! the user explicitly asks to flag missing references.

use std::collections::HashMap;

use crate::model::{SamplingGeometrySource, Structure3D, StructureGeometry};

use super::geometry::dot3;

/// How far (mm) a contour may lie from its referenced image's plane (IHE-RO
/// BRTO).
pub(super) const BRTO_TOLERANCE_MM: f32 = 0.01;

/// Where one contour belongs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ContourPlacement {
    /// No referenced image (HDSS, older exports): shown by slab capture.
    Unreferenced,
    /// References the instance in slot `z`; `distance_mm` is how far the
    /// contour's farthest point lies from that image's plane.
    OnSlot { z: usize, distance_mm: f32 },
    /// References an instance that is not in this series.
    MissingInstance,
}

impl ContourPlacement {
    /// Whether the contour fails the check. Unreferenced contours only when
    /// the user asked to flag missing references.
    pub(super) fn is_flagged(self, flag_unreferenced: bool) -> bool {
        match self {
            ContourPlacement::Unreferenced => flag_unreferenced,
            ContourPlacement::OnSlot { distance_mm, .. } => distance_mm > BRTO_TOLERANCE_MM,
            ContourPlacement::MissingInstance => true,
        }
    }

    /// One-line reason for a flagged contour.
    pub(super) fn describe(self) -> String {
        match self {
            ContourPlacement::Unreferenced => "no referenced image".to_owned(),
            ContourPlacement::OnSlot { z, distance_mm } => {
                format!(
                    "{distance_mm:.3} mm off its referenced image (slice {})",
                    z + 1
                )
            }
            ContourPlacement::MissingInstance => {
                "references an image that is not in this series".to_owned()
            }
        }
    }
}

/// The check for every structure, parallel to `MprViewer::structures`
/// (structure index is identity): `None` for a structure without contours.
pub(super) struct ReferenceCheck {
    /// What the check was computed from; recomputed when it changes.
    pub(super) key: ReferenceCheckKey,
    pub(super) per_roi: Vec<Option<Vec<ContourPlacement>>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct ReferenceCheckKey {
    pub(super) volume: usize,
    pub(super) structure_generation: u64,
    pub(super) structures: usize,
    pub(super) sop_uids: usize,
}

impl ReferenceCheck {
    pub(super) fn placements(&self, roi: usize) -> Option<&[ContourPlacement]> {
        self.per_roi.get(roi)?.as_deref()
    }

    /// Flagged contours of one ROI: `(contour index, placement)`.
    pub(super) fn flagged(
        &self,
        roi: usize,
        flag_unreferenced: bool,
    ) -> Vec<(usize, ContourPlacement)> {
        self.placements(roi)
            .map(|p| {
                p.iter()
                    .copied()
                    .enumerate()
                    .filter(|(_, c)| c.is_flagged(flag_unreferenced))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Place every contour of `structures` (MPR-local mm) against the series.
///
/// `slice_sop_uids[z]` is the instance in slot `z` (empty for a gap);
/// `slot_plane_mm(z)` the offset of that instance's IPP plane along `normal`
/// (a unit vector), relative to the volume origin — the same frame the
/// contours are in.
pub(super) fn check_structures(
    structures: &[Structure3D],
    slice_sop_uids: &[String],
    slot_plane_mm: impl Fn(usize) -> f32,
    normal: [f32; 3],
) -> Vec<Option<Vec<ContourPlacement>>> {
    let slot_of: HashMap<&str, usize> = slice_sop_uids
        .iter()
        .enumerate()
        .filter(|(_, uid)| !uid.is_empty())
        .map(|(z, uid)| (uid.as_str(), z))
        .collect();
    structures
        .iter()
        .map(|s| {
            let StructureGeometry::Contours(cg) = &s.geometry else {
                return None;
            };
            Some(
                cg.contours
                    .iter()
                    .enumerate()
                    .map(|(k, points)| {
                        let referenced = cg
                            .contour_sampling
                            .get(k)
                            .and_then(|m| m.referenced_sop_instance_uid.as_deref())
                            .filter(|_| {
                                matches!(
                                    cg.effective_sampling_geometry(k).map(|g| &g.source),
                                    Some(SamplingGeometrySource::ReferencedImage)
                                )
                            });
                        let Some(uid) = referenced else {
                            return ContourPlacement::Unreferenced;
                        };
                        let Some(&z) = slot_of.get(uid) else {
                            return ContourPlacement::MissingInstance;
                        };
                        let plane = slot_plane_mm(z);
                        let distance_mm = points
                            .iter()
                            .map(|p| (dot3(*p, normal) - plane).abs())
                            .fold(0.0_f32, f32::max);
                        ContourPlacement::OnSlot { z, distance_mm }
                    })
                    .collect(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ContourGeometry, ContourSamplingMetadata, SamplingGeometry, StructureSource,
    };

    fn geometry(source: SamplingGeometrySource) -> SamplingGeometry {
        SamplingGeometry {
            source,
            image_orientation: Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            image_position: Some([0.0; 3]),
            pixel_spacing: Some((1.0, 1.0)),
            slice_spacing: Some(5.0),
        }
    }

    fn square(z: f32) -> Vec<[f32; 3]> {
        vec![
            [0.0, 0.0, z],
            [10.0, 0.0, z],
            [10.0, 10.0, z],
            [0.0, 10.0, z],
        ]
    }

    fn roi(
        contours: Vec<(Vec<[f32; 3]>, Option<&str>)>,
        source: SamplingGeometrySource,
    ) -> Structure3D {
        let (contours, contour_sampling) = contours
            .into_iter()
            .map(|(pts, uid)| {
                (
                    pts,
                    ContourSamplingMetadata {
                        referenced_sop_instance_uid: uid.map(str::to_owned),
                        ..Default::default()
                    },
                )
            })
            .unzip();
        Structure3D {
            name: "R".to_owned(),
            interpreted_type: String::new(),
            roi_number: Some(1),
            color: egui::Color32::RED,
            visible: true,
            geometry: StructureGeometry::Contours(ContourGeometry {
                sampling_geometry: Some(geometry(source)),
                contours,
                contour_sampling,
            }),
            source: StructureSource::default(),
        }
    }

    /// Slots at 0, 5, 10, 13 mm (a 5 → 3 mm transition).
    fn check(s: &[Structure3D]) -> Vec<Option<Vec<ContourPlacement>>> {
        let uids: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let planes = [0.0, 5.0, 10.0, 13.0];
        check_structures(s, &uids, |z| planes[z], [0.0, 0.0, 1.0])
    }

    #[test]
    fn contour_on_its_referenced_image_is_placed_and_not_flagged() {
        let got = check(&[roi(
            vec![(square(13.0), Some("d"))],
            SamplingGeometrySource::ReferencedImage,
        )]);
        let p = got[0].as_ref().unwrap()[0];
        assert_eq!(
            p,
            ContourPlacement::OnSlot {
                z: 3,
                distance_mm: 0.0
            }
        );
        assert!(!p.is_flagged(false));
    }

    #[test]
    fn contour_one_mm_off_its_image_is_flagged() {
        let got = check(&[roi(
            vec![(square(11.0), Some("c"))],
            SamplingGeometrySource::ReferencedImage,
        )]);
        let p = got[0].as_ref().unwrap()[0];
        // Still placed on its referenced image, not the nearer slot by distance.
        assert!(matches!(p, ContourPlacement::OnSlot { z: 2, .. }));
        assert!(p.is_flagged(false));
        assert!(p.describe().contains("1.000 mm"), "{}", p.describe());
    }

    #[test]
    fn reference_to_a_missing_instance_is_flagged() {
        let got = check(&[roi(
            vec![(square(5.0), Some("zz"))],
            SamplingGeometrySource::ReferencedImage,
        )]);
        let p = got[0].as_ref().unwrap()[0];
        assert_eq!(p, ContourPlacement::MissingInstance);
        assert!(p.is_flagged(false));
    }

    #[test]
    fn hdss_and_unreferenced_contours_are_never_flagged_or_snapped() {
        // An HDSS ROI may carry references, but its geometry is its own.
        let hdss = roi(
            vec![(square(7.3), Some("b"))],
            SamplingGeometrySource::SourcePixelPlanes,
        );
        let plain = roi(
            vec![(square(7.3), None)],
            SamplingGeometrySource::ReferencedImage,
        );
        for p in check(&[hdss, plain]).into_iter().flatten().flatten() {
            assert_eq!(p, ContourPlacement::Unreferenced);
            assert!(!p.is_flagged(false));
        }
        // Only an explicit conformance check flags a missing reference.
        assert!(ContourPlacement::Unreferenced.is_flagged(true));
    }
}
