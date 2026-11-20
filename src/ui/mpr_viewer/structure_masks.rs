use std::sync::{Arc, mpsc};

use crate::model::RoiKind;

use super::{
    MprViewer,
    structure_cache::{build_structure_slice_cache_with_progress, estimate_structure_voxel_volume},
    types::{DEFER_LARGE_ROI_VOXEL_THRESHOLD, StructureBuildMsg, StructureMaskCache},
};

impl MprViewer {
    pub(super) fn invalidate_structure_cache(&mut self) {
        self.structure_masks = None;
        self.request_structure_cache_rebuild();
        self.invalidate_dvh_cache();
    }

    pub(super) fn request_structure_cache_rebuild(&mut self) {
        self.structure_masks_dirty = true;
        self.structure_masks_pending = None;
        self.structure_build_progress = None;
        self.structure_build_generation = self.structure_build_generation.wrapping_add(1);
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` while the background volume build is in progress
    /// (frames have been drained but `volume` is not yet set).
    pub fn is_building(&self) -> bool {
        self.building
    }

    pub(super) fn poll_structure_cache_build(&mut self, ctx: &egui::Context) {
        let mut completed = false;

        if let Some(rx) = &self.structure_masks_pending {
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    StructureBuildMsg::Progress {
                        generation,
                        done,
                        total,
                    } if generation == self.structure_build_generation => {
                        self.structure_build_progress = Some((done, total));
                    }
                    StructureBuildMsg::RoiReady {
                        generation,
                        index,
                        mesh,
                    } if generation == self.structure_build_generation => {
                        if self.structure_volume_mm3.len() <= index {
                            self.structure_volume_mm3.resize(index + 1, None);
                        }
                        if let Some(global_cache) = self.structure_masks.as_mut() {
                            self.structure_volume_mm3[index] = Some(mesh.voxel_mm3);
                            if index < global_cache.per_structure.len() {
                                // Shared rather than owned: the MLC view's
                                // shadow worker projects the same mesh off the
                                // UI thread, and cloning one would be tens of
                                // megabytes.
                                global_cache.per_structure[index] = Some(Arc::new(mesh));
                            }
                        }
                        // An External or prescription-target mesh enters every
                        // target's conformity metrics (body restriction, merged
                        // isodoses), so those computed without it are stale.
                        let feeds_conformity = self
                            .structures
                            .get(index)
                            .is_some_and(|s| s.roi_kind() == Some(RoiKind::External))
                            || self
                                .prescription_targets()
                                .iter()
                                .any(|(si, _)| *si == index);
                        if feeds_conformity {
                            self.conformity_cache.clear();
                        }
                        if self
                            .structure_auto_activate_pending
                            .get(index)
                            .copied()
                            .unwrap_or(false)
                            && !self
                                .structure_visibility_touched
                                .get(index)
                                .copied()
                                .unwrap_or(false)
                        {
                            if let Some(roi) = self.structures.get_mut(index) {
                                roi.visible = true;
                            }
                            if let Some(flag) = self.structure_auto_activate_pending.get_mut(index)
                            {
                                *flag = false;
                            }
                        }
                    }
                    StructureBuildMsg::Done { generation }
                        if generation == self.structure_build_generation =>
                    {
                        completed = true;
                        break;
                    }
                    _ => {}
                }
            }
            ctx.request_repaint();
        }

        if completed {
            self.structure_masks_pending = None;
            self.structure_build_progress = None;
            self.structure_masks_dirty = false;
        }
    }

    pub(super) fn ensure_structure_masks(
        &mut self,
        dims: (usize, usize, usize),
        // `VolumeGeometry::resolution_hint_mm`: the SDF grid resolution, never
        // a position.
        resolution_mm: (f32, f32, f32),
        ctx: &egui::Context,
    ) {
        if !self.structure_masks_dirty
            && let Some(cache) = self.structure_masks.as_ref()
            && cache.dims == dims
            && cache.resolution_mm == resolution_mm
        {
            return;
        }

        if self.structure_masks_pending.is_some() {
            return;
        }

        if self.structures.is_empty() {
            self.structure_masks = Some(StructureMaskCache {
                dims,
                resolution_mm,
                per_structure: Vec::new(),
            });
            self.structure_masks_dirty = false;
            self.structure_build_progress = None;
            return;
        }

        if self.structure_visibility_touched.len() != self.structures.len() {
            self.structure_visibility_touched = vec![false; self.structures.len()];
        }
        if self.structure_deferred_large.len() != self.structures.len() {
            self.structure_deferred_large = vec![false; self.structures.len()];
        }
        if self.structure_auto_activate_pending.len() != self.structures.len() {
            self.structure_auto_activate_pending = vec![false; self.structures.len()];
        }
        if self.structure_volume_mm3.len() != self.structures.len() {
            self.structure_volume_mm3 = vec![None; self.structures.len()];
        }
        if self.structure_dvh_selected.len() != self.structures.len() {
            self.structure_dvh_selected = vec![false; self.structures.len()];
        }

        if let Some(cache) = self.structure_masks.as_ref()
            && (cache.dims != dims || cache.resolution_mm != resolution_mm)
        {
            self.structure_masks = None;
            self.structure_volume_mm3 = vec![None; self.structures.len()];
        }

        if self.structure_masks.is_none() {
            self.structure_masks = Some(StructureMaskCache {
                dims,
                resolution_mm,
                per_structure: vec![None; self.structures.len()],
            });
        }

        // Never shown without the user asking: large ROIs (costly to build)
        // and SUPPORT ROIs (couch/immobilisation — noise, whatever their size).
        let never_auto: Vec<bool> = (0..self.structures.len())
            .map(|i| {
                let est = estimate_structure_voxel_volume(&self.structures[i], resolution_mm);
                let is_large = est > DEFER_LARGE_ROI_VOXEL_THRESHOLD;
                self.structure_deferred_large[i] = is_large;
                is_large || self.structures[i].roi_kind() == Some(RoiKind::Support)
            })
            .collect();

        let mut auto_changed = false;
        for (i, &never) in never_auto.iter().enumerate() {
            if never && !self.structure_visibility_touched[i] && self.structures[i].visible {
                self.structures[i].visible = false;
                auto_changed = true;
            }
        }
        if auto_changed {
            self.structure_masks_dirty = true;
        }

        // One-time default: mirror the post-deferral visibility into the DVH
        // selection so freshly-loaded ROIs that are drawn on the MPR are also
        // pre-ticked in the DVH plot. Subsequent passes keep the user's choices.
        if !self.structure_dvh_selection_initialized {
            for i in 0..self.structures.len() {
                if let Some(sel) = self.structure_dvh_selected.get_mut(i) {
                    *sel = self.structures[i].visible;
                }
            }
            self.structure_dvh_selection_initialized = true;
        }

        let has_any_cached = self
            .structure_masks
            .as_ref()
            .map(|c| c.per_structure.iter().any(|e| e.is_some()))
            .unwrap_or(false);

        if !has_any_cached {
            for (i, &never) in never_auto.iter().enumerate() {
                if never && !self.structure_visibility_touched[i] {
                    self.structure_auto_activate_pending[i] = false;
                    continue;
                }
                if !self.structure_visibility_touched[i] {
                    self.structure_auto_activate_pending[i] = true;
                    if self.structures[i].visible {
                        self.structures[i].visible = false;
                    }
                }
            }
        }

        let generation = self.structure_build_generation;
        let missing_flags: Vec<bool> = self
            .structure_masks
            .as_ref()
            .map(|c| c.per_structure.iter().map(|e| e.is_none()).collect())
            .unwrap_or_else(|| vec![true; self.structures.len()]);
        let build_flags: Vec<bool> = (0..self.structures.len())
            .map(|i| {
                let requested = self
                    .structure_auto_activate_pending
                    .get(i)
                    .copied()
                    .unwrap_or(false)
                    || self.structures.get(i).map(|s| s.visible).unwrap_or(false);
                requested && missing_flags.get(i).copied().unwrap_or(true)
            })
            .collect();
        let total = build_flags.iter().filter(|&&b| b).count();
        if total == 0 {
            self.structure_masks_dirty = false;
            self.structure_build_progress = None;
            return;
        }
        let (tx, rx) = mpsc::channel::<StructureBuildMsg>();
        let structures = self.structures.clone();
        self.structure_masks_pending = Some(rx);
        self.structure_build_progress = Some((0, total));
        self.structure_masks_dirty = false;
        ctx.request_repaint();

        std::thread::spawn(move || {
            build_structure_slice_cache_with_progress(
                &structures,
                &build_flags,
                dims,
                resolution_mm,
                generation,
                &tx,
            );
            let _ = tx.send(StructureBuildMsg::Done { generation });
        });
    }
}
