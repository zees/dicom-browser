use log::debug;
use std::sync::Arc;

use crate::model::{RoiKind, RtPlan, RtPrescriptionTarget, Structure3D, StructureGeometry};

use super::{
    MprViewer, conformity, dvh, geometry,
    slice_extraction::dose_sample,
    structure_cache::structure_z_range_mm,
    types::{InfoPaneKind, MarkerKind, PointMarker},
};

impl MprViewer {
    /// INVARIANT: builds the `structures[i]`-is-identity side-arrays
    /// (`structure_visibility_touched`, `structure_deferred_large`,
    /// `structure_volume_mm3`, `structure_auto_activate_pending`,
    /// `structure_dvh_selected`) in lockstep with `structures` itself — see
    /// the field-level comment on `MprViewer::structures` in `mod.rs`.
    /// `structure_masks.rs::ensure_structure_masks` is a second site that
    /// resizes these same vecs (after auto-deferral) and must stay in sync.
    pub fn set_structures(&mut self, structures: Vec<Structure3D>) {
        self.structures = structures;
        for (i, s) in self.structures.iter().enumerate() {
            let (z_min, z_max) = structure_z_range_mm(s).unwrap_or((0.0, 0.0));
            match &s.geometry {
                StructureGeometry::Contours(cg) => debug!(
                    "3D structure[{i}] '{}' (contours={}) z_range_mm=[{z_min:.3},{z_max:.3}] source_iop={:?} source_dz={:?}",
                    s.name,
                    cg.contours.len(),
                    cg.sampling_geometry
                        .as_ref()
                        .and_then(|sp| sp.image_orientation),
                    cg.sampling_geometry
                        .as_ref()
                        .and_then(|sp| sp.slice_spacing),
                ),
                StructureGeometry::VoxelMask(mask) => debug!(
                    "3D structure[{i}] '{}' (seg mask dims={:?} spacing={:?}) z_range_mm=[{z_min:.3},{z_max:.3}]",
                    s.name, mask.dims, mask.spacing,
                ),
            }
        }
        self.structure_visibility_touched = vec![false; self.structures.len()];
        self.structure_deferred_large = vec![false; self.structures.len()];
        self.structure_volume_mm3 = vec![None; self.structures.len()];
        self.structure_auto_activate_pending = vec![false; self.structures.len()];
        // DVH selection: start empty, will be filled from the post-deferral
        // visibility on the first `ensure_structure_masks` call (which needs
        // the CT spacing to decide which structures are auto-deferred).
        self.structure_dvh_selected = vec![false; self.structures.len()];
        self.structure_dvh_selection_initialized = false;
        self.invalidate_structure_cache();
    }

    pub fn set_rt_plan(&mut self, plan: RtPlan) {
        self.rt_plan = Some(plan);
        self.bev_state.reset();
        // Sync the BEV/MLC window/level from the main viewer, BUT only if the
        // main viewer already has a meaningful value. With the new viewer
        // constructor defaulting to (0, 1) until auto-window arrives, copying
        // unconditionally would clobber the bev_state's own CT-friendly
        // defaults set by `reset()` (40 / 400) and turn the MLC backdrop into
        // a white rectangle.
        if self.window_width > 1.0 {
            self.bev_state.window_center = self.window_center;
            self.bev_state.window_width = self.window_width;
        }
        if self.has_beams() {
            self.active_info_pane = InfoPaneKind::MlcView;
        }
        self.refresh_isocenter_markers();
    }

    /// Whether the loaded plan has beams. A plan may carry only dose
    /// references, which feed the DVH pane but give the MLC pane nothing.
    pub(super) fn has_beams(&self) -> bool {
        self.rt_plan.as_ref().is_some_and(|p| !p.beams.is_empty())
    }

    /// HU from the primary volume plus dose from the first visible overlay at a
    /// patient-space point. Out-of-volume points sample as 0 HU / no dose.
    /// Shared by the isocenter and dose-reference plan markers.
    fn sample_point(&self, p: [f32; 3]) -> (f32, Option<f32>) {
        let Some(vol) = &self.volume else {
            return (0.0, None);
        };

        let iop = self.iop_or_identity();
        let col_dir = [iop[0], iop[1], iop[2]];
        let row_dir = [iop[3], iop[4], iop[5]];
        let normal = geometry::cross3(col_dir, row_dir);
        let (dz, dy, dx) = vol.spacing;

        let off = [
            p[0] - vol.origin[0],
            p[1] - vol.origin[1],
            p[2] - vol.origin[2],
        ];
        let xi = (geometry::dot3(off, col_dir) / dx).round() as isize;
        let yi = (geometry::dot3(off, row_dir) / dy).round() as isize;
        let zi = (geometry::dot3(off, normal) / dz).round() as isize;
        let nx = vol.cols() as isize;
        let ny = vol.rows() as isize;
        let nz = vol.n_slices() as isize;
        let hu = if xi >= 0 && xi < nx && yi >= 0 && yi < ny && zi >= 0 && zi < nz {
            vol.data[[zi as usize, yi as usize, xi as usize]]
        } else {
            0.0
        };

        // Sample dose at the patient-space position.
        let dose_gy = self.overlays.iter().find(|o| o.visible).and_then(|ov| {
            let d_iop = ov.iop;
            let d_col = [d_iop[0], d_iop[1], d_iop[2]];
            let d_row = [d_iop[3], d_iop[4], d_iop[5]];
            let d_nrm = geometry::cross3(d_col, d_row);
            let (d_dz, d_dy, d_dx) = ov.volume.spacing;
            let d_orig = ov.volume.origin;
            let doff = [p[0] - d_orig[0], p[1] - d_orig[1], p[2] - d_orig[2]];
            let dc = geometry::dot3(doff, d_col) / d_dx;
            let dr = geometry::dot3(doff, d_row) / d_dy;
            let dz_f = geometry::dot3(doff, d_nrm) / d_dz;
            let vnz = ov.volume.n_slices() as f32;
            let vnr = ov.volume.rows() as f32;
            let vnc = ov.volume.cols() as f32;
            if dz_f < 0.0 || dz_f >= vnz || dr < 0.0 || dr >= vnr || dc < 0.0 || dc >= vnc {
                return None;
            }
            Some(dose_sample(
                &ov.volume,
                self.dose_interpolation,
                dz_f,
                dr,
                dc,
            ))
        });

        (hu, dose_gy)
    }

    /// Immutable markers derived from the RT plan: one per unique beam isocenter,
    /// followed by one per COORDINATES dose reference point.
    fn compute_plan_markers(&self) -> Vec<PointMarker> {
        let Some(plan) = &self.rt_plan else {
            return Vec::new();
        };
        if self.volume.is_none() {
            return Vec::new();
        }

        // Collect unique patient-space isocenters (< 0.5 mm tolerance per axis).
        let mut unique: Vec<[f32; 3]> = Vec::new();
        for beam in &plan.beams {
            for cp in &beam.control_points {
                let Some(iso) = cp.isocenter_mm else {
                    continue;
                };
                let dup = unique.iter().any(|e| {
                    (iso[0] - e[0]).abs() < 0.5
                        && (iso[1] - e[1]).abs() < 0.5
                        && (iso[2] - e[2]).abs() < 0.5
                });
                if !dup {
                    unique.push(iso);
                }
            }
        }

        let mut markers: Vec<PointMarker> = unique
            .into_iter()
            .enumerate()
            .map(|(i, iso)| {
                let (hu, dose_gy) = self.sample_point(iso);
                PointMarker {
                    x_mm: iso[0],
                    y_mm: iso[1],
                    z_mm: iso[2],
                    hu,
                    dose_gy,
                    kind: MarkerKind::Isocenter(i + 1),
                }
            })
            .collect();

        markers.extend(plan.dose_ref_points.iter().map(|dr| {
            let (hu, dose_gy) = self.sample_point(dr.point_mm);
            PointMarker {
                x_mm: dr.point_mm[0],
                y_mm: dr.point_mm[1],
                z_mm: dr.point_mm[2],
                hu,
                dose_gy,
                kind: MarkerKind::DoseReference {
                    number: dr.number,
                    description: dr.description.clone(),
                    calculated_dose_gy: dr.calculated_dose_gy,
                },
            }
        }));

        markers
    }

    pub(super) fn invalidate_dvh_cache(&mut self) {
        self.dvh_cache.clear();
        self.conformity_cache.clear();
        self.dvh_dirty = true;
    }

    /// Lazily fill `dvh_cache` for the structures selected for the DVH, using
    /// the dose overlay at `dose_idx`. Idempotent and cheap when nothing has
    /// changed.
    ///
    /// Computes **at most one** structure per call and returns whether more
    /// work remains, so ticking a dozen ROIs streams the curves in over
    /// consecutive frames instead of freezing the UI thread once. The caller
    /// must request a repaint while this returns `true`.
    pub(super) fn ensure_dvh_cache(&mut self, dose_idx: usize) -> bool {
        let n = self.structures.len();
        if self.dvh_dirty {
            self.dvh_cache.clear();
            self.dvh_cache.resize_with(n, || None);
            self.conformity_cache.clear();
            self.dvh_dirty = false;
        } else if self.dvh_cache.len() != n {
            self.dvh_cache.resize_with(n, || None);
        }
        if self.conformity_cache.len() != n {
            self.conformity_cache.resize_with(n, || None);
        }

        let Some(overlay) = self.overlays.get(dose_idx) else {
            return false;
        };
        let Some(cache) = self.structure_masks.as_ref() else {
            return false;
        };
        let dose_volume = Arc::clone(&overlay.volume);
        let dose_iop = overlay.iop;
        // RT structure contours are stored relative to the CT volume origin
        // (see `rtstruct_worker::materialize_structures`). Pass the CT origin
        // so DVH dose voxel positions land in the same frame as the mesh.
        let mesh_frame_origin = self.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);

        let mut computed_one = false;
        for si in 0..n {
            if !self
                .structure_dvh_selected
                .get(si)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            if self.dvh_cache[si].is_some() {
                continue;
            }
            let Some(mesh) = cache.per_structure.get(si).and_then(|m| m.as_ref()) else {
                // No mesh yet (still building, or a deferred large ROI) —
                // nothing to compute, and nothing to wait for on this pass.
                continue;
            };
            if computed_one {
                return true; // more to do, next frame
            }
            let d = dvh::compute_dvh(mesh, &dose_volume, dose_iop, mesh_frame_origin);
            self.dvh_cache[si] = Some(d);
            computed_one = true;
        }
        false
    }

    /// The plan's prescription targets resolved to structure indices, in plan
    /// order, one entry per structure (the first dose reference naming it).
    ///
    /// A target is the RTSTRUCT ROI whose ROI Number the dose reference names,
    /// in the structure set the plan references. When no loaded structure set
    /// carries that UID but only one is loaded, that one is used — UIDs do not
    /// always survive an export or de-identification, ROI numbers do.
    pub(super) fn prescription_targets(&self) -> Vec<(usize, &RtPrescriptionTarget)> {
        let Some(plan) = self.rt_plan.as_ref() else {
            return Vec::new();
        };
        let rtstruct_keys: Vec<&str> = {
            let mut keys: Vec<&str> = self
                .structures
                .iter()
                .filter(|s| s.source.modality == "RTSTRUCT")
                .map(|s| s.source.key.as_str())
                .collect();
            keys.sort_unstable();
            keys.dedup();
            keys
        };
        let key = match plan.referenced_structure_set_uid.as_deref() {
            Some(uid) if rtstruct_keys.contains(&uid) => uid,
            _ if rtstruct_keys.len() == 1 => rtstruct_keys[0],
            _ => return Vec::new(),
        };

        let mut out: Vec<(usize, &RtPrescriptionTarget)> = Vec::new();
        for target in &plan.prescription_targets {
            let Some(si) = self.structures.iter().position(|s| {
                s.source.modality == "RTSTRUCT"
                    && s.source.key == key
                    && s.roi_number == Some(target.roi_number)
            }) else {
                continue;
            };
            if !out.iter().any(|(o, _)| *o == si) {
                out.push((si, target));
            }
        }
        out
    }

    /// Conformity metrics of structure `si`: `None` while not computed yet,
    /// `Some(None)` when the target misses the dose grid.
    pub(super) fn conformity(&self, si: usize) -> Option<Option<&conformity::Conformity>> {
        self.conformity_cache
            .get(si)
            .and_then(|c| c.as_ref())
            .map(|c| c.as_ref())
    }

    /// Lazily fill `conformity_cache` for the DVH-selected prescription
    /// targets, from the dose overlay at `dose_idx`. Like
    /// [`Self::ensure_dvh_cache`], computes at most one target per call and
    /// returns whether more work remains. Call it after `ensure_dvh_cache`
    /// has cleared its dirty flag, which also discards this cache.
    pub(super) fn ensure_conformity_cache(&mut self, dose_idx: usize) -> bool {
        let n = self.structures.len();
        if self.conformity_cache.len() != n {
            self.conformity_cache.resize_with(n, || None);
        }
        let (Some(overlay), Some(cache)) =
            (self.overlays.get(dose_idx), self.structure_masks.as_ref())
        else {
            return false;
        };
        let mesh = |si: usize| cache.per_structure.get(si).and_then(|m| m.as_deref());

        let targets = self.prescription_targets();
        let pending = targets.iter().find(|(si, _)| {
            self.structure_dvh_selected
                .get(*si)
                .copied()
                .unwrap_or(false)
                && self.conformity_cache[*si].is_none()
                && mesh(*si).is_some()
        });
        let Some(&(si, target)) = pending else {
            return false;
        };
        let rx_gy = target.prescription_dose_gy;
        let target_mesh = mesh(si).expect("checked above");
        let others: Vec<(usize, &super::structure_mesh::StructureMesh)> = targets
            .iter()
            .filter(|(o, _)| *o != si)
            .filter_map(|&(o, _)| mesh(o).map(|m| (o, m)))
            .collect();
        let body = self
            .structures
            .iter()
            .enumerate()
            .filter(|(_, s)| s.roi_kind() == Some(RoiKind::External))
            .find_map(|(i, _)| mesh(i));
        let mesh_frame_origin = self.volume.as_ref().map(|v| v.origin).unwrap_or([0.0; 3]);

        let result = conformity::compute_conformity(
            target_mesh,
            rx_gy,
            &others,
            body,
            &overlay.volume,
            overlay.iop,
            mesh_frame_origin,
        );
        if result.is_none() {
            debug!(
                "conformity: '{}' misses the dose grid",
                self.structures[si].name
            );
        }
        self.conformity_cache[si] = Some(result);
        true
    }

    /// Rebuilds the plan-derived markers (isocenters, COORDINATES dose reference
    /// points) while keeping the user-placed ones, which always sort last.
    pub(super) fn refresh_isocenter_markers(&mut self) {
        let user_markers: Vec<PointMarker> = self
            .markers
            .drain(..)
            .filter(|m| matches!(m.kind, MarkerKind::UserDefined { .. }))
            .collect();
        let mut plan_markers = self.compute_plan_markers();
        plan_markers.extend(user_markers);
        self.markers = plan_markers;
    }
}
