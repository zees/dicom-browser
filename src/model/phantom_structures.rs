//! The structure-based phantom kind (plan-90): its recipe part, the source
//! structure set it is made from, and turning that source's contours into
//! the phantom crate's input (planes, frame, loops; plan-90 §2.4, §3.1).
//!
//! No dicom-rs here: `dicomhelper::rt::structure_set::phantom_source` reads
//! an RT Structure Set into a [`SourceStructureSet`].
//!
//! The recipe does not hold the contours (plan-90 §2.2). It names its
//! source by SOP Instance UID and a hash of the normalised contours, and
//! the resolved source is attached at run time ([`StructurePhantom::attach`]).

use std::sync::Arc;

use ::phantom::contour::{Loop, inside, signed_area};
use ::phantom::contour_stack::{ContourStackInput, PlaneFrame, RoiContours, slab_bounds};
use ::phantom::glam::DVec3;
use ::phantom::structures::{
    self, BodyLayers, Deface, DefacePlane, Material, RoiSpec, STRUCTURES_VERSION, StructuresSpec,
};
use ::phantom::{Aabb, Phantom, Tissue};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::structures::ContourGeometricType;

/// Contours whose positions along the normal differ by at most this lie on
/// one plane, mm (plan-90 §3.1).
pub const PLANE_TOLERANCE_MM: f64 = 0.05;

/// A contour that leaves the common plane orientation (by more than
/// [`PLANE_TOLERANCE_MM`]) but is tilted against it by at most this is a
/// sloppy contour, and dropped; tilted further, it lies in another
/// orientation, and the set cannot be stacked. Radians (about 1°).
pub const CROSSED_PLANE_RAD: f64 = 0.02;

/// Contour points are rounded to this, mm (plan-90 §2.4).
const POINT_ROUNDING_MM: f64 = 0.001;

/// Slab thickness of a structure set with a single contour plane, mm.
const SINGLE_PLANE_MM: f64 = 1.0;

// ── Source ──────────────────────────────────────────────────────────────────

/// An RT Structure Set as the phantom needs it: what a parser hands over.
#[derive(Clone, Debug, Default)]
pub struct SourceStructureSet {
    pub sop_instance_uid: String,
    /// Structure Set Label.
    pub label: String,
    pub rois: Vec<SourceRoi>,
    /// Image Position Patient of the referenced images, when known: their
    /// slices become planes too (plan-90 §3.1).
    pub image_positions: Vec<[f64; 3]>,
}

#[derive(Clone, Debug, Default)]
pub struct SourceRoi {
    pub roi_number: i32,
    pub name: String,
    pub interpreted_type: String,
    pub color: [u8; 3],
    pub contours: Vec<SourceContour>,
}

#[derive(Clone, Debug)]
pub struct SourceContour {
    pub geometric_type: ContourGeometricType,
    /// Patient mm.
    pub points: Vec<[f32; 3]>,
}

/// One ROI of a resolved source.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedRoi {
    pub roi_number: i32,
    pub name: String,
    pub interpreted_type: String,
    pub color: [u8; 3],
    /// Even-odd area times slab thickness: for the default precedence.
    pub volume_mm3: f64,
    /// Its shape's box, patient mm: places the face cut without the contours.
    pub bounds: Aabb,
}

/// A source structure set turned into the phantom crate's input. Only ROIs
/// with closed contours are in it; `contours.rois[i]` belongs to
/// `rois[i]`.
#[derive(Clone, Debug)]
pub struct ResolvedStructureSet {
    pub sop_instance_uid: String,
    pub label: String,
    /// Over the normalised contours (plan-90 §2.4).
    pub hash: u64,
    pub rois: Vec<ResolvedRoi>,
    pub contours: ContourStackInput,
    /// What was dropped on the way, per ROI.
    pub warnings: Vec<String>,
}

/// A closed contour on its way through [`ResolvedStructureSet::resolve`].
struct Kept {
    roi: usize,
    points: Vec<DVec3>,
    /// Newell's vector: the normal times twice the area.
    newell: DVec3,
}

impl ResolvedStructureSet {
    /// Normalise `src`'s closed contours, find their common plane frame and
    /// planes, and lay them out for the phantom crate. Fails when the
    /// contour planes are not parallel or nothing spans an area.
    pub fn resolve(src: &SourceStructureSet) -> Result<Self, String> {
        let mut warnings = Vec::new();
        let mut hasher = Sha256::new();
        let mut rois = Vec::new();
        let mut kept: Vec<Kept> = Vec::new();
        for roi in &src.rois {
            let closed: Vec<&SourceContour> = roi
                .contours
                .iter()
                .filter(|c| c.geometric_type.is_closed() && c.points.len() >= 3)
                .collect();
            if closed.is_empty() {
                // Point ROIs are not wanted (plan-90 §1.2); anything else is
                // worth a word.
                let only_points = roi
                    .contours
                    .iter()
                    .all(|c| c.geometric_type == ContourGeometricType::Point);
                if !only_points {
                    warnings.push(format!("{}: no closed contours; left out", roi.name));
                }
                continue;
            }
            hasher.update(b"roi");
            hasher.update(roi.roi_number.to_le_bytes());
            let index = rois.len();
            for c in closed {
                hasher.update(b"contour");
                let points: Vec<DVec3> = c
                    .points
                    .iter()
                    .map(|p| DVec3::from(p.map(|v| round(v as f64))))
                    .collect();
                for p in &points {
                    for v in p.to_array() {
                        hasher.update(((v / POINT_ROUNDING_MM).round() as i64).to_le_bytes());
                    }
                }
                kept.push(Kept {
                    roi: index,
                    newell: newell(&points),
                    points,
                });
            }
            rois.push(ResolvedRoi {
                roi_number: roi.roi_number,
                name: roi.name.clone(),
                interpreted_type: roi.interpreted_type.trim().to_uppercase(),
                color: roi.color,
                volume_mm3: 0.0,
                bounds: Aabb::EMPTY,
            });
        }
        let hash = u64::from_le_bytes(hasher.finalize()[..8].try_into().expect("8 bytes"));

        // The reference normal: the largest contour's, pointing along its
        // largest positive component (+z for an axial set).
        let reference = kept
            .iter()
            .max_by(|a, b| a.newell.length().total_cmp(&b.newell.length()))
            .map(|k| k.newell)
            .filter(|n| n.length() > 1e-9)
            .ok_or("no contour spans an area")?
            .normalize();
        let axis = reference.abs().max_position();
        let normal = if reference[axis] < 0.0 { -reference } else { reference };
        // Rounding noise off: an axial set gets the exact axial frame, so its
        // planes are the images' planes to the last bit.
        let normal = DVec3::from(normal.to_array().map(|c| if c.abs() < 1e-9 { 0.0 } else { c }))
            .normalize();

        // Degenerate contours (no area) go. A contour that is not flat
        // across the common normal is dropped when it is only a little
        // tilted, and stops everything when it lies in another orientation.
        kept.retain(|k| k.newell.length() > 1e-9);
        let mut off_plane = vec![0usize; rois.len()];
        let mut flat_kept = Vec::with_capacity(kept.len());
        for k in kept {
            let d: Vec<f64> = k.points.iter().map(|p| p.dot(normal)).collect();
            let mean = d.iter().sum::<f64>() / d.len() as f64;
            if d.iter().all(|v| (v - mean).abs() <= PLANE_TOLERANCE_MM) {
                flat_kept.push(k);
            } else if k.newell.normalize().cross(normal).length() <= CROSSED_PLANE_RAD.sin() {
                off_plane[k.roi] += 1;
            } else {
                return Err(format!(
                    "{}: its contours are not parallel to the others' planes",
                    rois[k.roi].name
                ));
            }
        }
        let kept = flat_kept;
        if kept.is_empty() {
            return Err("no contour lies flat in the common plane".to_owned());
        }

        let (lo, hi) = kept.iter().flat_map(|k| &k.points).fold(
            (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(a, b), p| (a.min(*p), b.max(*p)),
        );
        let frame = PlaneFrame::new(normal, ((lo + hi) / 2.0).round()).expect("a unit normal");

        // Each contour in the frame, and the position of its plane.
        let flat: Vec<(usize, Loop, f64)> = kept
            .iter()
            .map(|k| {
                let projected: Vec<([f64; 2], f64)> =
                    k.points.iter().map(|p| frame.project(*p)).collect();
                let d = projected.iter().map(|p| p.1).sum::<f64>() / projected.len() as f64;
                (k.roi, projected.into_iter().map(|p| p.0).collect(), d)
            })
            .collect();
        for (i, n) in off_plane.iter().enumerate().filter(|(_, n)| **n > 0) {
            warnings.push(format!(
                "{}: {n} contour(s) leave their plane by more than {PLANE_TOLERANCE_MM} mm; dropped",
                rois[i].name
            ));
        }

        let positions: Vec<f64> = flat
            .iter()
            .map(|f| f.2)
            .chain(src.image_positions.iter().map(|p| frame.project(DVec3::from(*p)).1))
            .collect();
        let planes = cluster(positions);
        let mut per_roi: Vec<RoiContours> = vec![RoiContours::default(); rois.len()];
        for (roi, l, d) in flat {
            per_roi[roi].loops_per_plane.push((nearest(&planes, d), vec![l]));
        }
        let slabs = slab_bounds(&planes, SINGLE_PLANE_MM);
        let contours = ContourStackInput {
            frame,
            planes,
            single_plane_mm: SINGLE_PLANE_MM,
            rois: per_roi,
        };
        for (i, roi) in rois.iter_mut().enumerate() {
            roi.volume_mm3 = volume(&contours.rois[i], &slabs);
            roi.bounds = contours.roi_box(i);
        }
        Ok(Self {
            sop_instance_uid: src.sop_instance_uid.clone(),
            label: src.label.clone(),
            hash,
            rois,
            contours,
            warnings,
        })
    }
}

fn round(v: f64) -> f64 {
    (v / POINT_ROUNDING_MM).round() * POINT_ROUNDING_MM
}

/// Newell's method: a polygon's normal times twice its area.
fn newell(points: &[DVec3]) -> DVec3 {
    let n = points.len();
    (0..n).fold(DVec3::ZERO, |acc, i| {
        let (a, b) = (points[i], points[(i + 1) % n]);
        acc + DVec3::new(
            (a.y - b.y) * (a.z + b.z),
            (a.z - b.z) * (a.x + b.x),
            (a.x - b.x) * (a.y + b.y),
        )
    })
}

/// Positions within [`PLANE_TOLERANCE_MM`] of their neighbour merged into
/// one plane at their mean; sorted.
fn cluster(mut positions: Vec<f64>) -> Vec<f64> {
    positions.sort_by(f64::total_cmp);
    let mut planes = Vec::new();
    let mut group: Vec<f64> = Vec::new();
    for p in positions {
        if group.last().is_some_and(|q| p - q > PLANE_TOLERANCE_MM) {
            planes.push(group.iter().sum::<f64>() / group.len() as f64);
            group.clear();
        }
        group.push(p);
    }
    if !group.is_empty() {
        planes.push(group.iter().sum::<f64>() / group.len() as f64);
    }
    planes
}

/// Index of the plane nearest `d`.
fn nearest(planes: &[f64], d: f64) -> usize {
    let i = planes.partition_point(|p| *p < d);
    match (i.checked_sub(1), planes.get(i)) {
        (Some(j), Some(p)) if d - planes[j] <= p - d => j,
        (Some(j), None) => j,
        _ => i,
    }
}

/// Even-odd area per plane times its slab thickness. Loops are taken as
/// nested (each a hole of the next larger one containing it), which holds
/// for any structure set that does not overlap its own contours.
fn volume(roi: &RoiContours, slabs: &[(f64, f64)]) -> f64 {
    let mut by_plane: std::collections::BTreeMap<usize, Vec<&Loop>> = Default::default();
    for (k, ls) in &roi.loops_per_plane {
        by_plane.entry(*k).or_default().extend(ls);
    }
    by_plane
        .iter()
        .map(|(k, ls)| {
            let area: f64 = (0..ls.len())
                .map(|a| {
                    let others: Vec<Loop> = (0..ls.len())
                        .filter(|b| *b != a)
                        .map(|b| ls[b].clone())
                        .collect();
                    let [x, y] = ls[a][0];
                    let sign = if inside(&others, x, y) { -1.0 } else { 1.0 };
                    sign * signed_area(ls[a]).abs()
                })
                .sum();
            let (lo, hi) = slabs[*k];
            area.max(0.0) * (hi - lo)
        })
        .sum()
}

// ── Recipe ──────────────────────────────────────────────────────────────────

/// The recipe part of a structure-based phantom (plan-90 §2.2).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StructurePhantom {
    /// The code version this recipe was made for.
    pub version: u32,
    pub source: SourceRef,
    pub body: BodyLayers,
    /// The face cut. A recipe from before it existed has none.
    #[serde(default = "no_deface")]
    pub deface: Deface,
    /// In source ROI order.
    pub rois: Vec<RoiSetting>,
    /// CT value outside the External, HU.
    pub background_hu: f32,
    /// The source, once resolved; never saved.
    #[serde(skip)]
    pub resolved: Option<Arc<ResolvedStructureSet>>,
}

fn no_deface() -> Deface {
    Deface {
        enabled: false,
        ..Deface::default()
    }
}

/// Two recipes are the same when everything saved is, and they have the
/// same source attached (or none).
impl PartialEq for StructurePhantom {
    fn eq(&self, o: &Self) -> bool {
        self.version == o.version
            && self.source == o.source
            && self.body == o.body
            && self.deface == o.deface
            && self.rois == o.rois
            && self.background_hu == o.background_hu
            && self.resolved.as_ref().map(|r| r.hash) == o.resolved.as_ref().map(|r| r.hash)
    }
}

/// Which structure set a recipe is made from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceRef {
    pub sop_instance_uid: String,
    /// [`ResolvedStructureSet::hash`] when the recipe was made.
    pub contour_hash: u64,
    /// Structure Set Label, for the form.
    pub label: String,
}

/// One source ROI's settings (plan-90 §2.2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoiSetting {
    /// The source's ROI Number: the key.
    pub roi_number: i32,
    pub name: String,
    pub interpreted_type: String,
    pub include: bool,
    pub material: Material,
    /// Higher wins where ROIs overlap (plan-90 §4.2).
    pub precedence: i32,
    /// Gy; 0: none.
    pub dose_gy: f32,
    pub color: [u8; 3],
}

impl StructurePhantom {
    /// A recipe for `resolved` with the defaults of plan-90 §4.2.
    pub fn from_source(resolved: Arc<ResolvedStructureSet>) -> Self {
        // Default precedence: targets (GTV > CTV > PTV), other ROI-only
        // ones, then materials, smaller ones first.
        let rank = |r: &ResolvedRoi| match r.interpreted_type.as_str() {
            "GTV" => 0,
            "CTV" => 1,
            "PTV" => 2,
            _ if default_material(&r.name, &r.interpreted_type) == Material::RoiOnly => 3,
            _ => 4,
        };
        let mut order: Vec<usize> = (0..resolved.rois.len()).collect();
        order.sort_by(|&a, &b| {
            let (ra, rb) = (&resolved.rois[a], &resolved.rois[b]);
            rank(ra)
                .cmp(&rank(rb))
                .then(ra.volume_mm3.total_cmp(&rb.volume_mm3))
                .then(a.cmp(&b))
        });
        let n = order.len() as i32;
        let mut precedence = vec![0; order.len()];
        for (pos, &i) in order.iter().enumerate() {
            precedence[i] = n - pos as i32;
        }
        let rois = resolved
            .rois
            .iter()
            .zip(precedence)
            .map(|(r, precedence)| RoiSetting {
                roi_number: r.roi_number,
                name: r.name.clone(),
                interpreted_type: r.interpreted_type.clone(),
                include: default_include(&r.interpreted_type),
                material: default_material(&r.name, &r.interpreted_type),
                precedence,
                dose_gy: if r.interpreted_type == "PTV" { 1.0 } else { 0.0 },
                color: r.color,
            })
            .collect();
        Self {
            version: STRUCTURES_VERSION,
            source: SourceRef {
                sop_instance_uid: resolved.sop_instance_uid.clone(),
                contour_hash: resolved.hash,
                label: resolved.label.clone(),
            },
            body: BodyLayers::default(),
            deface: Deface::default(),
            rois,
            background_hu: -1000.0,
            resolved: Some(resolved),
        }
    }

    /// Attach the resolved source to a loaded recipe. Fails, attaching
    /// nothing, when it is another structure set or its contours changed.
    pub fn attach(&mut self, resolved: Arc<ResolvedStructureSet>) -> Result<(), String> {
        if resolved.sop_instance_uid != self.source.sop_instance_uid {
            return Err("not the structure set this recipe was made from".to_owned());
        }
        if resolved.hash != self.source.contour_hash {
            return Err("the source structure set changed since this recipe was made".to_owned());
        }
        self.resolved = Some(resolved);
        Ok(())
    }

    /// Index of the External among `rois`: the first of type EXTERNAL, else
    /// the first named External or Body.
    pub fn external(&self) -> Option<usize> {
        find_external(self.rois.iter().map(|r| (r.name.as_str(), r.interpreted_type.as_str())))
    }

    /// Where the face is cut, and the name of the ROI that decides it: as
    /// the build does it, from the boxes alone. `None` when it is off, or
    /// without a source, an External or an ROI to place it by.
    pub fn deface_plane(&self) -> Option<(DefacePlane, &str)> {
        let resolved = self.resolved.as_ref()?;
        let external = self.rois[self.external()?].roi_number;
        let bounds = |number| {
            let r = resolved.rois.iter().find(|r| r.roi_number == number)?;
            Some(r.bounds)
        };
        let rois = self
            .rois
            .iter()
            .enumerate()
            .filter(|(_, r)| r.include && r.roi_number != external)
            .filter_map(|(i, r)| Some((i, bounds(r.roi_number)?)));
        let plane = self.deface.plane(&bounds(external)?, rois)?;
        Some((plane, &self.rois[plane.roi].name))
    }

    /// The phantom crate's input; fails without a source or an External.
    pub fn spec(&self) -> Result<StructuresSpec, String> {
        let resolved = self
            .resolved
            .as_ref()
            .ok_or("the source structure set is not available")?;
        let external_number = self
            .external()
            .map(|i| self.rois[i].roi_number)
            .ok_or("no External: no ROI of type EXTERNAL or named External or Body")?;
        let mut external = None;
        let rois = resolved
            .rois
            .iter()
            .enumerate()
            .map(|(i, r)| {
                if r.roi_number == external_number {
                    external = Some(i);
                }
                match self.rois.iter().find(|s| s.roi_number == r.roi_number) {
                    Some(s) => RoiSpec {
                        name: s.name.clone(),
                        color: s.color,
                        include: s.include,
                        material: s.material,
                        precedence: s.precedence,
                        dose_gy: s.dose_gy,
                        // Dose comes from `dose_gy` alone: a target flag
                        // would give every GTV and CTV a default dose too.
                        target: false,
                        interpreted_type: (!s.interpreted_type.is_empty())
                            .then(|| s.interpreted_type.clone()),
                    },
                    None => RoiSpec {
                        name: r.name.clone(),
                        color: r.color,
                        include: false,
                        material: Material::RoiOnly,
                        precedence: 0,
                        dose_gy: 0.0,
                        target: false,
                        interpreted_type: None,
                    },
                }
            })
            .collect();
        Ok(StructuresSpec {
            contours: resolved.contours.clone(),
            external: external.ok_or("the External has no closed contours")?,
            body: self.body,
            deface: self.deface,
            rois,
            background_hu: self.background_hu,
        })
    }

    pub fn build(&self) -> Result<Phantom, String> {
        self.build_reporting(&mut |_, _| {})
    }

    /// [`build`](Self::build) with `progress(done, total)` as it goes.
    pub fn build_reporting(
        &self,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<Phantom, String> {
        structures::build_reporting(&self.spec()?, progress).map_err(|e| e.to_string())
    }

    /// The phantom's extent, without building it.
    pub fn bounds(&self) -> Result<Aabb, String> {
        structures::bounds(&self.spec()?).map_err(|e| e.to_string())
    }

    /// A field of view for the export's in-plane extent: the External's
    /// larger in-plane size plus a margin, in 50 mm steps, at least 250 mm;
    /// 500 mm before the source is resolved.
    pub fn fov_mm(&self) -> f64 {
        let size = self.resolved.as_ref().and_then(|r| {
            let number = self.rois[self.external()?].roi_number;
            let b = r.rois.iter().find(|x| x.roi_number == number)?.bounds;
            (!b.is_empty()).then(|| b.size())
        });
        match size {
            Some(s) => ((s.x.max(s.y) as f64 + 20.0) / 50.0).ceil().max(5.0) * 50.0,
            None => 500.0,
        }
    }

    /// Whether any included ROI gets a dose.
    pub fn has_targets(&self) -> bool {
        self.rois.iter().any(|r| r.include && r.dose_gy > 0.0)
    }
}

/// The first of `(name, interpreted type)` that is the External.
fn find_external<'a>(rois: impl Iterator<Item = (&'a str, &'a str)> + Clone) -> Option<usize> {
    rois.clone()
        .position(|(_, t)| t.trim().eq_ignore_ascii_case("EXTERNAL"))
        .or_else(|| {
            rois.clone().position(|(n, _)| {
                let n = n.trim();
                n.eq_ignore_ascii_case("external") || n.eq_ignore_ascii_case("body")
            })
        })
}

/// Whether an ROI of this type is included by default: not a couch or
/// a fixation device, which would widen the volume for nothing.
pub fn default_include(interpreted_type: &str) -> bool {
    !matches!(interpreted_type, "SUPPORT" | "FIXATION")
}

/// An ROI's default material (plan-90 §4.2): by name, then by type.
pub fn default_material(name: &str, interpreted_type: &str) -> Material {
    by_name(name).unwrap_or_else(|| by_type(interpreted_type))
}

/// The name table, case-insensitive, TG-263 laterality suffixes stripped.
fn by_name(name: &str) -> Option<Material> {
    let lower = name.trim().to_lowercase();
    let n = lower
        .strip_suffix("_l")
        .or_else(|| lower.strip_suffix("_r"))
        .unwrap_or(&lower);
    let tissue = |t| Some(Material::Tissue(t));
    match n {
        "brain" => tissue(Tissue::GrayMatter),
        "brainstem" | "spinalcord" | "spinal_cord" => tissue(Tissue::WhiteMatter),
        "eye" | "globe" => tissue(Tissue::Vitreous),
        "lens" => tissue(Tissue::Lens),
        "parotid" | "glnd_submand" | "submandibular" => tissue(Tissue::FattyGland),
        "thyroid" | "glnd_thyroid" => tissue(Tissue::Thyroid),
        "lung" | "lungs" => Some(Material::FixedHu(-850.0)),
        "trachea" | "airway" => Some(Material::FixedHu(-1000.0)),
        "heart" => tissue(Tissue::Blood),
        "bladder" => Some(Material::FixedHu(5.0)),
        "mandible" | "spine" => tissue(Tissue::CancellousBone),
        _ if n.starts_with("bone_") || n.starts_with("femur") || n.starts_with("vertebra") => {
            tissue(Tissue::CancellousBone)
        }
        _ if n.starts_with("a_") || n.starts_with("v_") => tissue(Tissue::Blood),
        _ if n.starts_with("musc") => tissue(Tissue::Muscle),
        _ => None,
    }
}

/// The interpreted-type table.
fn by_type(interpreted_type: &str) -> Material {
    match interpreted_type.trim().to_uppercase().as_str() {
        "GTV" => Material::Tissue(Tissue::Tumor),
        "CTV" | "PTV" | "TREATED_VOLUME" | "IRRAD_VOLUME" | "CONTROL" | "DOSE_REGION"
        | "MARKER" | "REGISTRATION" | "ISOCENTER" => Material::RoiOnly,
        "CAVITY" => Material::FixedHu(-1000.0),
        "BOLUS" => Material::FixedHu(0.0),
        "SUPPORT" | "FIXATION" => Material::FixedHu(-400.0),
        _ => Material::Tissue(Tissue::SoftTissue),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::phantom::{PhantomDefinition, PhantomExportSettings, PhantomRecipe};
    use ::phantom::glam::{DMat3, Vec3};

    fn closed(points: Vec<[f32; 3]>) -> SourceContour {
        SourceContour {
            geometric_type: ContourGeometricType::ClosedPlanar,
            points,
        }
    }

    /// A square of half-width `h` around `(cx, cy)` at `z`, anticlockwise.
    fn square(cx: f32, cy: f32, h: f32, z: f32) -> Vec<[f32; 3]> {
        vec![
            [cx - h, cy - h, z],
            [cx + h, cy - h, z],
            [cx + h, cy + h, z],
            [cx - h, cy + h, z],
        ]
    }

    fn roi(number: i32, name: &str, t: &str, contours: Vec<SourceContour>) -> SourceRoi {
        SourceRoi {
            roi_number: number,
            name: name.to_owned(),
            interpreted_type: t.to_owned(),
            color: [10, 20, 30],
            contours,
        }
    }

    /// External: a 100 mm square on planes 0–40 mm every 2.5 mm; GTV, CTV,
    /// PTV nested squares on 15–25 mm; Brain; a point ROI; an open one.
    pub(crate) fn source() -> SourceStructureSet {
        let zs: Vec<f32> = (0..=16).map(|i| i as f32 * 2.5).collect();
        let on = |h: f32, lo: f32, hi: f32| -> Vec<SourceContour> {
            zs.iter()
                .filter(|z| (lo..=hi).contains(*z))
                .map(|z| closed(square(0.0, 0.0, h, *z)))
                .collect()
        };
        SourceStructureSet {
            sop_instance_uid: "1.2.3".to_owned(),
            label: "Test set".to_owned(),
            rois: vec![
                roi(1, "Body", "EXTERNAL", on(50.0, 0.0, 40.0)),
                roi(2, "PTV", "PTV", on(20.0, 15.0, 25.0)),
                roi(3, "CTV", "CTV", on(15.0, 15.0, 25.0)),
                roi(4, "GTV", "GTV", on(10.0, 15.0, 25.0)),
                roi(5, "Brain", "ORGAN", on(40.0, 5.0, 35.0)),
                roi(6, "Iso", "ISOCENTER", vec![SourceContour {
                    geometric_type: ContourGeometricType::Point,
                    points: vec![[0.0, 0.0, 20.0]],
                }]),
                roi(7, "Line", "MARKER", vec![SourceContour {
                    geometric_type: ContourGeometricType::OpenPlanar,
                    points: vec![[0.0, 0.0, 20.0], [5.0, 0.0, 20.0], [5.0, 5.0, 20.0]],
                }]),
                roi(8, "Couch", "SUPPORT", on(48.0, 0.0, 2.5)),
            ],
            image_positions: Vec::new(),
        }
    }

    #[test]
    fn an_axial_set_resolves_to_its_planes() {
        let r = ResolvedStructureSet::resolve(&source()).unwrap();
        let names: Vec<_> = r.rois.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["Body", "PTV", "CTV", "GTV", "Brain", "Couch"]);
        // The point ROI goes silently, the open one with a word.
        assert_eq!(r.warnings, ["Line: no closed contours; left out"]);
        assert_eq!(r.contours.frame.n, DVec3::Z);
        assert_eq!(r.contours.planes.len(), 17);
        let z0 = r.contours.frame.origin.z;
        assert!((r.contours.planes[0] + z0).abs() < 1e-9, "planes relative to the origin");
        // 100 × 100 mm over 17 slabs of 2.5 mm.
        assert!((r.rois[0].volume_mm3 - 100.0 * 100.0 * 42.5).abs() < 1e-6);
    }

    #[test]
    fn contours_within_the_tolerance_share_a_plane() {
        let mut s = source();
        s.rois[1].contours[0].points.iter_mut().for_each(|p| p[2] += 0.03);
        let r = ResolvedStructureSet::resolve(&s).unwrap();
        assert_eq!(r.contours.planes.len(), 17);
        s.rois[1].contours[0].points.iter_mut().for_each(|p| p[2] += 0.1);
        let r = ResolvedStructureSet::resolve(&s).unwrap();
        assert_eq!(r.contours.planes.len(), 18);
    }

    #[test]
    fn image_positions_become_planes() {
        let mut s = source();
        s.image_positions = vec![[0.0, 0.0, -2.5], [0.0, 0.0, 0.0]];
        let r = ResolvedStructureSet::resolve(&s).unwrap();
        assert_eq!(r.contours.planes.len(), 18);
    }

    #[test]
    fn tilted_contours_keep_their_frame() {
        let rot = DMat3::from_rotation_x(0.3);
        let mut s = source();
        for c in s.rois.iter_mut().flat_map(|r| &mut r.contours) {
            for p in &mut c.points {
                *p = (rot * DVec3::from(p.map(f64::from))).as_vec3().to_array();
            }
        }
        let r = ResolvedStructureSet::resolve(&s).unwrap();
        assert!((r.contours.frame.n - rot * DVec3::Z).length() < 1e-5);
        assert_eq!(r.contours.planes.len(), 17);
    }

    #[test]
    fn clockwise_contours_resolve_the_same() {
        let mut s = source();
        for c in s.rois.iter_mut().flat_map(|r| &mut r.contours) {
            c.points.reverse();
        }
        let r = ResolvedStructureSet::resolve(&s).unwrap();
        assert_eq!(r.contours.frame.n, DVec3::Z);
    }

    #[test]
    fn crossed_planes_and_stray_contours_are_reported() {
        let mut s = source();
        s.rois[4].contours.push(closed(vec![
            [0.0, -5.0, 0.0],
            [0.0, 5.0, 0.0],
            [0.0, 5.0, 10.0],
            [0.0, -5.0, 10.0],
        ]));
        let e = ResolvedStructureSet::resolve(&s).unwrap_err();
        assert!(e.starts_with("Brain:"), "{e}");

        let mut s = source();
        s.rois[4].contours[0].points[0][2] += 0.5;
        let r = ResolvedStructureSet::resolve(&s).unwrap();
        assert!(r.warnings.iter().any(|w| w.starts_with("Brain: 1 contour(s) leave")));
    }

    #[test]
    fn the_hash_follows_the_contours() {
        let a = ResolvedStructureSet::resolve(&source()).unwrap().hash;
        assert_eq!(a, ResolvedStructureSet::resolve(&source()).unwrap().hash);
        let mut s = source();
        s.rois[3].contours[0].points[0][0] += 0.01;
        assert_ne!(a, ResolvedStructureSet::resolve(&s).unwrap().hash);
        let mut s = source();
        s.rois[3].name = "Renamed".to_owned();
        assert_eq!(a, ResolvedStructureSet::resolve(&s).unwrap().hash, "names are settings");
    }

    #[test]
    fn default_materials_by_name_then_type() {
        assert_eq!(default_material("Brain", "ORGAN"), Material::Tissue(Tissue::GrayMatter));
        assert_eq!(default_material("Parotid_L", "ORGAN"), Material::Tissue(Tissue::FattyGland));
        assert_eq!(default_material("lung_r", "AVOIDANCE"), Material::FixedHu(-850.0));
        assert_eq!(default_material("Bone_Mandible", ""), Material::Tissue(Tissue::CancellousBone));
        assert_eq!(default_material("GTVp", "GTV"), Material::Tissue(Tissue::Tumor));
        assert_eq!(default_material("PTV_60", "PTV"), Material::RoiOnly);
        assert_eq!(default_material("Couch", "SUPPORT"), Material::FixedHu(-400.0));
        assert_eq!(default_material("Ring", ""), Material::Tissue(Tissue::SoftTissue));
        assert!(!default_include("SUPPORT") && default_include("ORGAN"));
    }

    #[test]
    fn defaults_rank_targets_then_small_before_large() {
        let r = Arc::new(ResolvedStructureSet::resolve(&source()).unwrap());
        let sp = StructurePhantom::from_source(r);
        let p = |name: &str| sp.rois.iter().find(|r| r.name == name).unwrap().precedence;
        assert!(p("GTV") > p("CTV") && p("CTV") > p("PTV") && p("PTV") > p("Brain"));
        assert!(p("Brain") > p("Body"), "smaller first");
        let ptv = sp.rois.iter().find(|r| r.name == "PTV").unwrap();
        assert_eq!((ptv.dose_gy, ptv.material), (1.0, Material::RoiOnly));
        assert!(!sp.rois.iter().find(|r| r.name == "Couch").unwrap().include);
        assert_eq!(sp.external(), Some(0));
    }

    #[test]
    fn the_phantom_is_built_from_the_source() {
        let r = Arc::new(ResolvedStructureSet::resolve(&source()).unwrap());
        let recipe = PhantomRecipe::structures(StructurePhantom::from_source(r));
        let phantom = recipe.try_build().unwrap();
        assert_eq!(recipe.bounds().unwrap(), phantom.bounds());
        let label = |p: Vec3| {
            let id = phantom.tree().label_at(p);
            phantom.tree().info(id).map(|i| i.name.clone())
        };
        assert_eq!(label(Vec3::new(0.0, 0.0, 20.0)).as_deref(), Some("GTV"));
        assert_eq!(label(Vec3::new(12.0, 0.0, 20.0)).as_deref(), Some("Brain"), "CTV paints nothing");
        assert_eq!(label(Vec3::new(30.0, 0.0, 10.0)).as_deref(), Some("Brain"));
        assert_eq!(label(Vec3::new(41.0, 0.0, 20.0)).as_deref(), Some("Body core"));
        assert_eq!(label(Vec3::new(45.0, 0.0, 20.0)).as_deref(), Some("Subcutaneous fat"));
        assert_eq!(label(Vec3::new(49.5, 0.0, 20.0)).as_deref(), Some("Body"), "skin");
        assert!(phantom.structures().iter().all(|s| s.name != "Couch"), "not included");
        let ptv = phantom.structures().iter().find(|s| s.name == "PTV").unwrap();
        assert_eq!(ptv.interpreted_type.as_deref(), Some("PTV"));
        assert_eq!(crate::model::phantom::interpreted_type(ptv), "PTV");
        assert!(recipe.has_targets());
    }

    #[test]
    fn a_recipe_round_trips_without_its_source_and_reattaches() {
        let r = Arc::new(ResolvedStructureSet::resolve(&source()).unwrap());
        let recipe = PhantomRecipe::structures(StructurePhantom::from_source(r.clone()));
        let def = PhantomDefinition {
            export: PhantomExportSettings::for_recipe(&recipe),
            recipe: recipe.clone(),
        };
        let mut back = PhantomDefinition::from_json(&def.to_json()).unwrap().recipe;
        assert!(back.structures_part().unwrap().resolved.is_none());
        assert_eq!(back.fingerprint(), recipe.fingerprint(), "the source is not hashed in");
        assert!(back.try_build().err().unwrap().contains("not available"));

        let mut other = source();
        other.rois[3].contours[0].points[0][0] += 1.0;
        let changed = Arc::new(ResolvedStructureSet::resolve(&other).unwrap());
        let s = back.structures_mut().unwrap();
        assert!(s.attach(changed).unwrap_err().contains("changed"));
        s.attach(r).unwrap();
        assert_eq!(back, recipe);
        assert!(back.try_build().is_ok());
    }

    #[test]
    fn the_face_cut_is_on_by_default_and_named() {
        let r = Arc::new(ResolvedStructureSet::resolve(&source()).unwrap());
        let mut s = StructurePhantom::from_source(r);
        assert!(s.deface.enabled);
        // Brain reaches y = −40, the External −50; Couch is not included.
        let (plane, name) = s.deface_plane().unwrap();
        assert_eq!((name, plane.y_mm, plane.removed_mm), ("Brain", -45.0, 5.0));
        let phantom = s.build().unwrap();
        assert_eq!(phantom.tree().label_at(Vec3::new(0.0, -45.5, 20.0)), 0);
        assert_ne!(phantom.tree().label_at(Vec3::new(0.0, -44.5, 20.0)), 0);

        s.rois.iter_mut().find(|r| r.name == "Brain").unwrap().include = false;
        assert_eq!(s.deface_plane().unwrap().1, "PTV");
        s.deface.enabled = false;
        assert!(s.deface_plane().is_none());
    }

    #[test]
    fn a_recipe_from_before_the_face_cut_keeps_the_face() {
        let r = Arc::new(ResolvedStructureSet::resolve(&source()).unwrap());
        let recipe = PhantomRecipe::structures(StructurePhantom::from_source(r));
        let def = PhantomDefinition {
            export: PhantomExportSettings::for_recipe(&recipe),
            recipe,
        };
        let mut json: serde_json::Value = serde_json::from_str(&def.to_json()).unwrap();
        fn drop_deface(v: &mut serde_json::Value) -> bool {
            let Some(o) = v.as_object_mut() else {
                return false;
            };
            o.remove("deface").is_some() || o.values_mut().any(drop_deface)
        }
        assert!(drop_deface(&mut json));
        let back = PhantomDefinition::from_json(&json.to_string()).unwrap().recipe;
        assert!(!back.structures_part().unwrap().deface.enabled);
    }

    #[test]
    fn without_an_external_nothing_is_built() {
        let mut s = source();
        s.rois[0].interpreted_type = "ORGAN".to_owned();
        s.rois[0].name = "Skin".to_owned();
        let r = Arc::new(ResolvedStructureSet::resolve(&s).unwrap());
        let recipe = PhantomRecipe::structures(StructurePhantom::from_source(r));
        assert!(recipe.try_build().err().unwrap().starts_with("no External"));
    }
}
