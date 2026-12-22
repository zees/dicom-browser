use std::sync::Arc;

use crate::config::{
    ContourCapture, ContourDisplay, DoseInterpolation, ImageInterpolation, IsoSurfaceSmoothing,
    OrientationMarker,
};
use crate::model::{Cursor3D, ImageVolume, MrAcquisition, RawFrame, RegMapping, RigidAdjustment};

use super::{InfoPaneKind, MaximizedQuadrant, MprViewer};

type PrepareForBuildResult = (
    Vec<RawFrame>,
    Vec<(usize, usize)>,
    Option<(f32, f32, f32)>,
    Option<[f32; 6]>,
    Option<String>,
    Vec<String>,           // per-frame SOPInstanceUIDs, same index as frames
    Option<MrAcquisition>, // MR sequence/region probe, MR series only
);

impl MprViewer {
    /// Switch between smoothed-mesh and raw-contour display. The mesh cache
    /// stays valid (DVH always uses it); only the overlay drawing path
    /// changes, so no rebuild is needed.
    pub fn set_contour_display(&mut self, mode: ContourDisplay) {
        self.contour_display = mode;
    }

    pub fn set_show_contour_vertices(&mut self, on: bool) {
        self.show_contour_vertices = on;
    }

    /// Show or hide the cursor value readout. Paint-time only — nothing is
    /// cached, so the next frame reflects the change.
    pub fn set_show_value_tooltip(&mut self, on: bool) {
        self.show_value_tooltip = on;
    }

    /// Set the raw-mode axial capture range. Display-only, no rebuild needed.
    pub fn set_contour_capture(&mut self, mode: ContourCapture, custom_mm: f32) {
        self.contour_capture = mode;
        self.contour_capture_mm = custom_mm;
    }

    /// Show or hide the corner patient-orientation figure. Purely a paint-time
    /// flag — nothing is cached, so the next frame reflects the change.
    pub fn set_orientation_marker(&mut self, marker: OrientationMarker) {
        self.orientation_marker = marker;
    }

    /// Update the 3D pane's iso-surface smoothing strength. Forces a fresh
    /// skin/bone build on next paint.
    pub fn set_iso_smoothing(&mut self, mode: IsoSurfaceSmoothing) {
        if self.display_3d.iso_smoothing == mode {
            return;
        }
        self.display_3d.iso_smoothing = mode;
        self.three_d_state.invalidate();
    }

    /// Toggle the 3D-pane bone iso-surface. Doesn't invalidate the iso
    /// build — the mesh stays available so re-enabling is instant. The
    /// signature change is picked up by `structure_signature` (via the
    /// upload payload), which bumps the GPU cache generation so the next
    /// paint reflects the new visibility.
    pub fn set_show_bone_surface(&mut self, on: bool) {
        self.display_3d.show_bone_surface = on;
    }

    /// Toggle the experimental MR bone estimate. Unlike
    /// [`set_show_bone_surface`](Self::set_show_bone_surface) this invalidates
    /// the iso build: the skull mesh is not extracted at all while the setting
    /// is off, so there is nothing cached to reveal.
    pub fn set_mr_bone_surface(&mut self, on: bool) {
        if self.display_3d.mr_bone_surface == on {
            return;
        }
        self.display_3d.mr_bone_surface = on;
        self.three_d_state.invalidate();
    }

    /// Change the texture filter used for slice imagery and force a re-upload of
    /// every cached texture so the new filter takes effect on the next frame.
    pub fn set_image_interpolation(&mut self, mode: ImageInterpolation) {
        if self.image_interpolation == mode {
            return;
        }
        self.image_interpolation = mode;
        self.placeholder_tex = None;
        self.grid.clear_textures();
        self.bev_state.beam_plane_tex = None;
        self.bev_state.invalidate();
        for vp in &mut self.viewports {
            vp.tex = None;
            vp.invalidate();
        }
    }

    /// Change how the dose grid is sampled. The dose layers and the beam-plane
    /// wash re-render on their own (the mode is part of the dose signature);
    /// the plan markers' dose readouts are re-sampled here, and the DVHs and
    /// conformity metrics recomputed. User markers keep the dose sampled when
    /// they were placed.
    pub fn set_dose_interpolation(&mut self, mode: DoseInterpolation) {
        if self.dose_interpolation == mode {
            return;
        }
        self.dose_interpolation = mode;
        self.refresh_isocenter_markers();
        self.invalidate_dvh_cache();
    }

    // -----------------------------------------------------------------------
    // Frame ingestion (mirrors SeriesViewer API so the worker pipeline is
    // unchanged)
    // -----------------------------------------------------------------------

    pub fn add_frame_with_order(
        &mut self,
        frame: RawFrame,
        instance_order: usize,
        frame_in_instance: usize,
        sop_uid: String,
    ) {
        if matches!(frame, RawFrame::Gray { .. }) {
            self.has_gray_frames = true;
        }
        self.frames.push(frame);
        self.frame_order.push((instance_order, frame_in_instance));
        self.frame_sop_uids.push(sop_uid);
    }

    /// The frames accumulated so far, for inspection before the build starts.
    ///
    /// Read by the radial check in `finalize_completed_mpr_builds`, which has to
    /// look at the per-frame orientations *without* consuming them — an
    /// ordinary series still needs them for the volume build.
    pub fn frames(&self) -> &[RawFrame] {
        &self.frames
    }

    /// InstanceNumber per accumulated frame, parallel to [`Self::frames`].
    pub fn frame_instance_numbers(&self) -> Vec<usize> {
        self.frame_order.iter().map(|(n, _)| *n).collect()
    }

    /// Drain the accumulated frames and order for off-thread volume construction.
    ///
    /// Returns `(frames, order_keys, spacing_mm, iop)`. The caller is responsible for
    /// sorting, building the `ImageVolume`, and handing it back via
    /// [`apply_volume`].
    pub fn prepare_for_build(&mut self) -> PrepareForBuildResult {
        self.building = true;
        let pending = std::mem::take(&mut self.pending);
        (
            std::mem::take(&mut self.frames),
            std::mem::take(&mut self.frame_order),
            pending.spacing_mm,
            pending.iop,
            pending.modality,
            std::mem::take(&mut self.frame_sop_uids),
            pending.mr,
        )
    }

    /// Authoritative ImageOrientationPatient for the loaded volume, falling
    /// back to the pre-volume staging hint and finally to identity for code
    /// paths that need a usable value before the build completes.
    pub fn iop(&self) -> Option<[f32; 6]> {
        self.volume
            .as_ref()
            .and_then(|v| v.iop)
            .or(self.pending.iop)
    }

    /// Same as [`iop`] but with the identity matrix `[1,0,0,0,1,0]` as the
    /// ultimate fallback so callers can use it unconditionally.
    pub fn iop_or_identity(&self) -> [f32; 6] {
        self.iop().unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    }

    /// A volume that is generated rather than loaded (a phantom) has reached
    /// `stage`: the placeholder names it, and its progress starts over.
    pub fn set_build_stage(&mut self, stage: String) {
        self.building = true;
        self.build_stage = Some(stage);
        self.build_progress = None;
    }

    /// Apply a completed volume (built off-thread) and re-centre the cursor.
    pub fn apply_volume(&mut self, volume: ImageVolume) {
        self.building = false;
        self.build_progress = None;
        self.build_stage = None;
        self.cursor = Cursor3D::centered(
            volume.cols() as u32,
            volume.rows() as u32,
            volume.n_slices(),
        );
        // The volume itself is now the authoritative source for spacing /
        // iop / modality; downstream reads go through `self.iop()` and
        // `self.spacing()` which prefer `self.volume` over the staged
        // `PendingVolumeMeta` hints.
        self.volume = Some(Arc::new(volume));
        self.bev_state.invalidate();
        self.three_d_state.invalidate();
        self.invalidate_structure_cache();
        for vp in &mut self.viewports {
            vp.reset();
        }
        self.refresh_isocenter_markers();
    }

    /// Attach a secondary volume as registration overlay.  Invalidates all viewports.
    pub fn apply_reg_overlay(
        &mut self,
        secondary: ImageVolume,
        iop: [f32; 6],
        mapping: RegMapping,
        wc: f64,
        ww: f64,
    ) {
        self.reg.secondary = Some(Arc::new(secondary));
        self.reg.secondary_iop = Some(iop);
        // A workspace restore may have run before the REG arrived; its edit is
        // applied here rather than dropped. Deformable registrations cannot be
        // edited (plan-51), so a saved edit does not apply to them.
        let (adjustment, show_original) = self
            .reg
            .pending_adjustment
            .take()
            .unwrap_or((RigidAdjustment::IDENTITY, false));
        match mapping {
            RegMapping::Rigid { fwd, inv } => {
                self.reg.deformable = None;
                self.reg.matrix_loaded = Some((fwd, inv));
                self.reg.adjustment = adjustment;
                self.reg.show_original = show_original;
                self.refresh_reg_matrices();
            }
            RegMapping::Deformable(mapping, info) => {
                self.reg.field = super::field_layer::FieldOverlay::default();
                self.reg.deformable = Some((mapping, info));
                self.reg.show_undeformed = false;
                self.reg.matrix_loaded = None;
                self.reg.matrix_fwd = None;
                self.reg.matrix_inv = None;
                self.reg.adjustment = RigidAdjustment::IDENTITY;
                self.reg.show_original = false;
                self.reg.edit_mode = false;
            }
        }
        let (wc, ww) = self.reg.pending_secondary_wl.take().unwrap_or((wc, ww));
        self.reg.secondary_wc = wc;
        self.reg.secondary_ww = ww;
        // A registration tab has nothing for the 3D pane to show, so bring up
        // the Overlay pane in place of the automatic defaults (3D, or the
        // initial MLC view that has no plan here). Any other pane was chosen
        // on purpose — by the user while the secondary loaded, or by a
        // workspace restore — and is kept.
        if matches!(
            self.active_info_pane,
            InfoPaneKind::ThreeD | InfoPaneKind::MlcView
        ) {
            self.active_info_pane = InfoPaneKind::Registration;
            // The Overlay pane cannot be maximized.
            if self.maximized_quadrant == Some(MaximizedQuadrant::InfoPane) {
                self.maximized_quadrant = None;
            }
        }
        for vp in &mut self.viewports {
            vp.invalidate();
        }
    }

    /// Registration edit mode is on and there is a registration to edit.
    pub(super) fn reg_edit_active(&self) -> bool {
        self.reg.edit_mode && self.reg.secondary.is_some() && self.reg.matrix_loaded.is_some()
    }

    /// Whether the registration differs from the one loaded from the REG.
    pub(super) fn reg_adjusted(&self) -> bool {
        !self.reg.adjustment.is_identity()
    }

    /// Whether the registration as loaded is displayed in place of the
    /// edited one.
    pub(super) fn reg_showing_original(&self) -> bool {
        self.reg.show_original && self.reg_adjusted()
    }

    /// Switch the display between the registration as loaded and the edited
    /// one; the edits are kept either way. The caller marks the viewports
    /// dirty.
    pub(super) fn set_reg_show_original(&mut self, original: bool) {
        self.reg.show_original = original;
        self.refresh_reg_matrices();
    }

    /// Apply a further rigid step to the secondary image set. Editing always
    /// acts on the edited registration, so the display switches back to it.
    /// The caller marks the viewports dirty.
    pub(super) fn adjust_registration(&mut self, step: impl FnOnce(&mut RigidAdjustment)) {
        self.reg.show_original = false;
        step(&mut self.reg.adjustment);
        self.refresh_reg_matrices();
    }

    /// Drop every edit, back to the registration as loaded. The caller marks
    /// the viewports dirty.
    pub(super) fn reset_registration_adjustment(&mut self) {
        self.reg.adjustment = RigidAdjustment::IDENTITY;
        self.reg.show_original = false;
        self.refresh_reg_matrices();
    }

    pub(super) fn refresh_reg_matrices(&mut self) {
        if let Some((fwd, inv)) = &self.reg.matrix_loaded {
            let adjustment = if self.reg.show_original {
                RigidAdjustment::IDENTITY
            } else {
                self.reg.adjustment
            };
            let (fwd, inv) = adjustment.apply(fwd, inv);
            self.reg.matrix_fwd = Some(fwd);
            self.reg.matrix_inv = Some(inv);
        }
    }
}
