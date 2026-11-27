use std::sync::{Arc, mpsc};

use crate::model::RoiKind;

use super::{
    MprViewer,
    structure_cache::{build_structure_slice_cache_with_progress, estimate_structure_voxel_volume},
    structure_mesh::StructureMesh,
    types::{DEFER_LARGE_ROI_VOXEL_THRESHOLD, StructureBuildMsg, StructureMaskCache},
};

impl MprViewer {
    pub(super) fn invalidate_structure_cache(&mut self) {
        self.structures.masks = None;
        self.request_structure_cache_rebuild();
        self.invalidate_dvh_cache();
    }

    pub(super) fn request_structure_cache_rebuild(&mut self) {
        self.structures.masks_dirty = true;
        self.structures.masks_pending = None;
        self.structures.build_progress = None;
        self.structures.build_generation = self.structures.build_generation.wrapping_add(1);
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
        // Taken out while draining, so the handlers below can borrow the
        // structure set mutably; put back unless the build completed.
        let Some(rx) = self.structures.masks_pending.take() else {
            return;
        };
        let mut completed = false;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                StructureBuildMsg::Progress {
                    generation,
                    done,
                    total,
                } if generation == self.structures.build_generation => {
                    self.structures.build_progress = Some((done, total));
                }
                StructureBuildMsg::RoiReady {
                    generation,
                    index,
                    mesh,
                } if generation == self.structures.build_generation => {
                    self.on_structure_mesh_ready(index, mesh);
                }
                StructureBuildMsg::Done { generation }
                    if generation == self.structures.build_generation =>
                {
                    completed = true;
                    break;
                }
                _ => {}
            }
        }
        ctx.request_repaint();

        if completed {
            self.structures.build_progress = None;
            self.structures.masks_dirty = false;
        } else {
            self.structures.masks_pending = Some(rx);
        }
    }

    /// One structure's mesh arrived from the current build generation.
    fn on_structure_mesh_ready(&mut self, index: usize, mesh: StructureMesh) {
        if self.structures.masks.is_some() {
            if let Some(state) = self.structures.state_mut(index) {
                state.volume_mm3 = Some(mesh.voxel_mm3);
            }
            if let Some(cache) = self.structures.masks.as_mut()
                && index < cache.per_structure.len()
            {
                // Shared rather than owned: the MLC view's shadow worker
                // projects the same mesh off the UI thread, and cloning one
                // would be tens of megabytes.
                cache.per_structure[index] = Some(Arc::new(mesh));
            }
        }
        // An External or prescription-target mesh enters every target's
        // conformity metrics (body restriction, merged isodoses), so those
        // computed without it are stale.
        let feeds_conformity = self
            .structures
            .get(index)
            .is_some_and(|s| s.roi_kind() == Some(RoiKind::External))
            || self
                .prescription_targets()
                .iter()
                .any(|(si, _)| *si == index);
        if feeds_conformity {
            self.dvh.conformity.clear();
        }
        if self
            .structures
            .state(index)
            .is_some_and(|s| s.auto_activate_pending && !s.visibility_touched)
        {
            if let Some(roi) = self.structures.get_mut(index) {
                roi.visible = true;
            }
            if let Some(state) = self.structures.state_mut(index) {
                state.auto_activate_pending = false;
            }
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
        if !self.structures.masks_dirty
            && let Some(cache) = self.structures.masks.as_ref()
            && cache.dims == dims
            && cache.resolution_mm == resolution_mm
        {
            return;
        }

        if self.structures.masks_pending.is_some() {
            return;
        }

        if self.structures.is_empty() {
            self.structures.masks = Some(StructureMaskCache {
                dims,
                resolution_mm,
                per_structure: Vec::new(),
            });
            self.structures.masks_dirty = false;
            self.structures.build_progress = None;
            return;
        }

        if let Some(cache) = self.structures.masks.as_ref()
            && (cache.dims != dims || cache.resolution_mm != resolution_mm)
        {
            self.structures.masks = None;
            for (_, state) in self.structures.entries_mut() {
                state.volume_mm3 = None;
            }
        }

        if self.structures.masks.is_none() {
            self.structures.masks = Some(StructureMaskCache {
                dims,
                resolution_mm,
                per_structure: vec![None; self.structures.len()],
            });
        }

        // Never shown without the user asking: large ROIs (costly to build)
        // and SUPPORT ROIs (couch/immobilisation — noise, whatever their size).
        let never_auto: Vec<bool> = self
            .structures
            .entries_mut()
            .map(|(s, state)| {
                let est = estimate_structure_voxel_volume(s, resolution_mm);
                let is_large = est > DEFER_LARGE_ROI_VOXEL_THRESHOLD;
                state.deferred_large = is_large;
                is_large || s.roi_kind() == Some(RoiKind::Support)
            })
            .collect();

        let mut auto_changed = false;
        for ((s, state), &never) in self.structures.entries_mut().zip(&never_auto) {
            if never && !state.visibility_touched && s.visible {
                s.visible = false;
                auto_changed = true;
            }
        }
        if auto_changed {
            self.structures.masks_dirty = true;
        }

        // One-time default: mirror the post-deferral visibility into the DVH
        // selection so freshly-loaded ROIs that are drawn on the MPR are also
        // pre-ticked in the DVH plot. Subsequent passes keep the user's choices.
        if !self.structures.dvh_selection_initialized {
            for (s, state) in self.structures.entries_mut() {
                state.dvh_selected = s.visible;
            }
            self.structures.dvh_selection_initialized = true;
        }

        let has_any_cached = self
            .structures
            .masks
            .as_ref()
            .map(|c| c.per_structure.iter().any(|e| e.is_some()))
            .unwrap_or(false);

        if !has_any_cached {
            for ((s, state), &never) in self.structures.entries_mut().zip(&never_auto) {
                if never && !state.visibility_touched {
                    state.auto_activate_pending = false;
                    continue;
                }
                if !state.visibility_touched {
                    state.auto_activate_pending = true;
                    if s.visible {
                        s.visible = false;
                    }
                }
            }
        }

        let generation = self.structures.build_generation;
        let missing_flags: Vec<bool> = self
            .structures
            .masks
            .as_ref()
            .map(|c| c.per_structure.iter().map(|e| e.is_none()).collect())
            .unwrap_or_else(|| vec![true; self.structures.len()]);
        let build_flags: Vec<bool> = self
            .structures
            .iter()
            .zip(self.structures.states())
            .enumerate()
            .map(|(i, (s, state))| {
                let requested = state.auto_activate_pending || s.visible;
                requested && missing_flags.get(i).copied().unwrap_or(true)
            })
            .collect();
        let total = build_flags.iter().filter(|&&b| b).count();
        if total == 0 {
            self.structures.masks_dirty = false;
            self.structures.build_progress = None;
            return;
        }
        let (tx, rx) = mpsc::channel::<StructureBuildMsg>();
        let structures = self.structures.items().to_vec();
        self.structures.masks_pending = Some(rx);
        self.structures.build_progress = Some((0, total));
        self.structures.masks_dirty = false;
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
