use std::sync::{Arc, mpsc};

use super::{MprViewer, bev, slice_extraction::DoseOverlayParams, types::BevRenderMsg};

impl MprViewer {
    pub(super) fn active_beam(&self) -> Option<&crate::model::RtPlanBeam> {
        self.rt_plan
            .as_ref()
            .and_then(|plan| plan.beams.get(self.bev_state.active_beam))
    }

    pub(super) fn active_control_point(&self) -> Option<&crate::model::RtControlPoint> {
        self.active_beam()
            .and_then(|beam| beam.control_points.get(self.bev_state.active_control_point))
    }

    /// How the patient lies on the couch, for turning a beam's machine angles
    /// into patient coordinates.
    ///
    /// The plan's own patient setup wins: it is the statement the beam angles
    /// were authored against, and a plan may be viewed on an image series that
    /// was acquired in a different position. The series' (0018,5100) is the
    /// fallback, and HFS the last resort — which is what every beam frame in
    /// this viewer silently assumed before this existed, so a dataset that
    /// states nothing looks exactly as it did.
    pub(super) fn patient_position(
        &self,
        beam: Option<&crate::model::RtPlanBeam>,
    ) -> crate::model::PatientPosition {
        self.stated_patient_position(beam).unwrap_or_default()
    }

    /// The same, but `None` when neither the plan nor the image series states a
    /// position — the case [`patient_position`](Self::patient_position) resolves
    /// to HFS by assumption. Views that name the position they drew in use this
    /// to say which of the two it was.
    pub(super) fn stated_patient_position(
        &self,
        beam: Option<&crate::model::RtPlanBeam>,
    ) -> Option<crate::model::PatientPosition> {
        beam.and_then(|b| b.patient_position)
            .or(self.image_patient_position)
    }

    pub(super) fn set_active_beam(&mut self, beam_index: usize) {
        let Some(plan) = self.rt_plan.as_ref() else {
            return;
        };
        let max_index = plan.beams.len().saturating_sub(1);
        let beam_index = beam_index.min(max_index);
        if self.bev_state.active_beam != beam_index {
            self.bev_state.active_beam = beam_index;
            self.bev_state.active_control_point = 0;
            self.bev_state.base_extent_mm = 150.0;
            self.bev_state.invalidate();
        }
    }

    pub(super) fn step_bev_control_point(&mut self, delta: i32) {
        let Some(beam) = self.active_beam() else {
            return;
        };
        let max_index = beam.control_points.len().saturating_sub(1) as i32;
        let next =
            (self.bev_state.active_control_point as i32 + delta).clamp(0, max_index) as usize;
        self.set_bev_control_point(next);
    }

    /// Jump to one control point of the active beam, clamped to what the beam
    /// has. Everything derived from the beam geometry is invalidated, exactly as
    /// for a single step.
    pub(super) fn set_bev_control_point(&mut self, index: usize) {
        let Some(beam) = self.active_beam() else {
            return;
        };
        let next = index.min(beam.control_points.len().saturating_sub(1));
        if self.bev_state.active_control_point != next {
            self.bev_state.active_control_point = next;
            self.bev_state.invalidate();
        }
    }

    pub(super) fn zoom_bev(&mut self, scroll_delta: f32) {
        if scroll_delta == 0.0 {
            return;
        }
        self.bev_state.zoom = crate::ui::zoom::zoom_by_scroll(self.bev_state.zoom, scroll_delta);
        self.bev_state.invalidate();
    }

    pub(super) fn adjust_bev_windowing(&mut self, delta_x: f32, delta_y: f32) {
        if delta_x == 0.0 && delta_y == 0.0 {
            return;
        }
        self.bev_state.window_width = (self.bev_state.window_width + delta_x as f64 * 2.0).max(1.0);
        self.bev_state.window_center -= delta_y as f64 * 2.0;
        self.bev_state.invalidate();
    }

    pub(super) fn ensure_bev_texture(&mut self, ctx: &egui::Context, size_px: usize) {
        if let Some(rx) = &self.bev_state.pending
            && let Ok(BevRenderMsg { image, extent_mm }) = rx.try_recv()
        {
            self.bev_state.tex =
                Some(ctx.load_texture("mpr_bev", image, self.slice_texture_options()));
            self.bev_state.extent_mm = extent_mm;
            self.bev_state.pending = None;
        }

        let Some(vol) = self.volume.as_ref().map(Arc::clone) else {
            return;
        };
        let Some(beam) = self.active_beam().cloned() else {
            return;
        };
        let Some(control_point) = self.active_control_point().cloned() else {
            return;
        };

        let size_px = size_px.max(128);
        if self.bev_state.requested_size_px != size_px {
            self.bev_state.requested_size_px = size_px;
            self.bev_state.invalidate();
        }
        if !self.bev_state.dirty || self.bev_state.pending.is_some() {
            if self.bev_state.pending.is_some() {
                ctx.request_repaint();
            }
            return;
        }

        let iop = self.iop_or_identity();
        let patient_position = self.patient_position(Some(&beam));
        let base_extent_mm = bev::beam_extent_mm(&beam, &vol, iop, patient_position);
        self.bev_state.base_extent_mm = base_extent_mm;
        let render_extent_mm = (base_extent_mm / self.bev_state.zoom.max(0.1)).max(1.0);
        let wc = self.bev_state.window_center;
        let ww = self.bev_state.window_width;
        let (tx, rx) = mpsc::channel();
        let ctx2 = ctx.clone();
        self.bev_state.pending = Some(rx);
        self.bev_state.dirty = false;
        rayon::spawn(move || {
            let result = bev::render_bev_image(
                &vol,
                iop,
                &beam,
                &control_point,
                patient_position,
                wc,
                ww,
                size_px,
                render_extent_mm,
            );
            let _ = tx.send(BevRenderMsg {
                image: result.image,
                extent_mm: result.extent_mm,
            });
            ctx2.request_repaint();
        });
    }

    pub(super) fn ensure_beam_plane_texture(
        &mut self,
        ctx: &egui::Context,
        size_px: usize,
        view_extent: f32,
    ) {
        if let Some(rx) = &self.bev_state.beam_plane_pending
            && let Ok(BevRenderMsg { image, extent_mm }) = rx.try_recv()
        {
            self.bev_state.beam_plane_tex =
                Some(ctx.load_texture("mpr_beam_plane", image, self.slice_texture_options()));
            self.bev_state.beam_plane_extent_mm = extent_mm;
            self.bev_state.beam_plane_pending = None;
        }

        let Some(vol) = self.volume.as_ref().map(Arc::clone) else {
            return;
        };
        let Some(beam) = self.active_beam().cloned() else {
            return;
        };
        let Some(cp) = self.active_control_point().cloned() else {
            return;
        };

        let size_px = size_px.max(64);
        if self.bev_state.beam_plane_size_px != size_px {
            self.bev_state.beam_plane_size_px = size_px;
            self.bev_state.beam_plane_dirty = true;
        }
        if (self.bev_state.beam_plane_extent_mm - view_extent).abs() > 0.5 {
            self.bev_state.beam_plane_dirty = true;
        }

        // Dose wash: snapshot the first visible overlay so it can be reconstructed
        // in the beam plane alongside the CT. Re-render the slice when the dose
        // changes (show/hide, alpha, display range, or the dose volume itself).
        let dose_snapshot: Option<DoseOverlayParams> = self
            .overlays
            .iter()
            .find(|o| o.visible)
            .map(|o| DoseOverlayParams {
                volume: Arc::clone(&o.volume),
                iop: o.iop,
                alpha: o.alpha,
                display_range: o.display_range,
                colormap: o.colormap,
                dose_stops: Arc::new(o.dose_stops.clone()),
            });
        let dose_sig = dose_snapshot.as_ref().map_or(0u64, |d| {
            let mut h = Arc::as_ptr(&d.volume) as u64;
            h ^= (d.alpha.to_bits() as u64).rotate_left(1);
            h ^= (d.display_range.0.to_bits() as u64).rotate_left(17);
            h ^= (d.display_range.1.to_bits() as u64).rotate_left(31);
            h ^= (d.dose_stops.len() as u64).rotate_left(43);
            h
        });
        if self.bev_state.beam_plane_dose_sig != dose_sig {
            self.bev_state.beam_plane_dose_sig = dose_sig;
            self.bev_state.beam_plane_dirty = true;
        }

        if !self.bev_state.beam_plane_dirty || self.bev_state.beam_plane_pending.is_some() {
            if self.bev_state.beam_plane_pending.is_some() {
                ctx.request_repaint();
            }
            return;
        }

        let iop = self.iop_or_identity();
        let patient_position = self.patient_position(Some(&beam));
        let wc = self.bev_state.window_center;
        let ww = self.bev_state.window_width;
        let (tx, rx) = mpsc::channel::<BevRenderMsg>();
        let ctx2 = ctx.clone();
        self.bev_state.beam_plane_pending = Some(rx);
        self.bev_state.beam_plane_dirty = false;
        rayon::spawn(move || {
            let image = bev::render_beam_plane_slice(
                &vol,
                iop,
                &beam,
                &cp,
                patient_position,
                wc,
                ww,
                size_px,
                view_extent,
                dose_snapshot.as_ref(),
            );
            let _ = tx.send(BevRenderMsg {
                image,
                extent_mm: view_extent,
            });
            ctx2.request_repaint();
        });
    }
}
