// ---------------------------------------------------------------------------
// Standalone 3D preview of a single `Structure3D`.
//
// Renders one structure as an orbitable surface using the MPR viewer's wgpu
// mesh renderer, without needing a CT `ImageVolume`: the mesh is built purely
// from the structure's contours (or voxel mask) on a background thread. Used by
// the attribute editor's ROI 3D dialog, where only the RTSTRUCT file is loaded.
// ---------------------------------------------------------------------------

use std::sync::{Arc, mpsc};

use egui::{Color32, RichText, Sense, Ui};

use crate::model::{Structure3D, StructureGeometry};

use super::info_pane::three_d_pane::draw_three_d_orientation_labels;
use super::structure_cache::resolve_contour_sampling;
use super::structure_mesh::{build_structure_mesh, build_structure_mesh_from_mask};
use super::three_d::{
    DEFAULT_AZIMUTH_DEG, DEFAULT_ELEVATION_DEG, MeshUpload, SurfaceMesh, ThreeDPaintCallback,
    build_view_proj, fresh_generation, structure_to_surface_with_offset,
};

/// Default SDF grid spacing (dz, dy, dx) for the standalone mesh build. There is
/// no CT voxel grid to borrow here; this matches the mesh unit-test spacing and
/// is plenty for a preview.
const PREVIEW_SPACING: (f32, f32, f32) = (2.0, 1.0, 1.0);

/// A self-contained 3D preview of one [`Structure3D`], rendered with the MPR
/// viewer's wgpu surface renderer. The mesh is built once on a background
/// thread; the camera then orbits/zooms around the object's centre.
pub struct StructurePreview {
    name: String,
    color: Color32,
    /// Globally-unique id so the shared GPU mesh cache treats this preview as
    /// distinct from any open MPR 3D view.
    generation: u64,

    // Camera: orbit around `target` at distance `radius`.
    azimuth_deg: f32,
    elevation_deg: f32,
    radius: f32,
    base_radius: f32,
    target: [f32; 3],

    // Background build → CPU surface mesh.
    pending: Option<mpsc::Receiver<Option<SurfaceMesh>>>,
    surface: Option<Arc<SurfaceMesh>>,
    build_failed: bool,
    camera_initialized: bool,
}

impl StructurePreview {
    /// Kick off the background mesh build for `structure`.
    pub fn new(structure: &Structure3D) -> Self {
        let (tx, rx) = mpsc::channel();
        let structure = structure.clone();
        let roi_name = structure.name.clone();
        rayon::spawn(move || {
            let mesh = match &structure.geometry {
                StructureGeometry::Contours(cg) => {
                    let resolved = resolve_contour_sampling(cg, &roi_name);
                    if resolved.is_empty() {
                        None
                    } else {
                        build_structure_mesh(&resolved, PREVIEW_SPACING)
                    }
                }
                StructureGeometry::VoxelMask(mask) => build_structure_mesh_from_mask(mask),
            };
            // No origin shift: the preview renders in absolute patient LPS.
            let surface = mesh.map(|m| structure_to_surface_with_offset(&m, [0.0, 0.0, 0.0]));
            let _ = tx.send(surface);
        });

        Self {
            name: structure.name.clone(),
            color: structure.color,
            generation: fresh_generation(),
            azimuth_deg: DEFAULT_AZIMUTH_DEG,
            elevation_deg: DEFAULT_ELEVATION_DEG,
            radius: 300.0,
            base_radius: 300.0,
            target: [0.0, 0.0, 0.0],
            pending: Some(rx),
            surface: None,
            build_failed: false,
            camera_initialized: false,
        }
    }

    /// Name of the previewed structure (for the dialog title).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Draw the preview into `ui`, filling the available area.
    pub fn ui(&mut self, ui: &mut Ui) {
        // Drain the background build.
        if let Some(rx) = self.pending.take() {
            match rx.try_recv() {
                Ok(Some(surface)) => {
                    self.init_camera(&surface);
                    self.surface = Some(Arc::new(surface));
                }
                Ok(None) => self.build_failed = true,
                Err(mpsc::TryRecvError::Empty) => {
                    self.pending = Some(rx);
                    ui.ctx().request_repaint();
                }
                Err(mpsc::TryRecvError::Disconnected) => self.build_failed = true,
            }
        }

        if self.build_failed {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Could not reconstruct a 3D surface for this ROI.")
                        .italics()
                        .color(Color32::GRAY),
                );
            });
            return;
        }

        let Some(surface) = self.surface.clone() else {
            ui.centered_and_justified(|ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Building 3D surface…");
                });
            });
            return;
        };

        // Allocate the whole available area for the viewport.
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::click_and_drag());
        if rect.width() < 8.0 || rect.height() < 8.0 {
            return;
        }
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::BLACK);

        // Interaction: drag = orbit, Ctrl+scroll = zoom (mirrors the MPR 3D pane).
        if response.dragged_by(egui::PointerButton::Primary) {
            let delta = ui.input(|i| i.pointer.delta());
            self.azimuth_deg += delta.x * 0.5;
            self.elevation_deg = (self.elevation_deg + delta.y * 0.5).clamp(-85.0, 85.0);
        }
        let ctrl_scroll = ui.input(|i| {
            if !response.hovered() {
                return 0.0;
            }
            i.events.iter().fold(0.0, |acc, e| match e {
                egui::Event::MouseWheel {
                    delta, modifiers, ..
                } if modifiers.ctrl => acc + delta.y,
                _ => acc,
            })
        });
        if ctrl_scroll != 0.0 {
            let factor = (1.0 - ctrl_scroll.signum() * 0.1).clamp(0.5, 1.5);
            self.radius = (self.radius * factor).clamp(5.0, self.base_radius * 5.0);
            ui.ctx().request_repaint();
        }

        let pixels_per_point = ui.ctx().pixels_per_point();
        let viewport_size = (
            (rect.width() * pixels_per_point).round().max(1.0) as u32,
            (rect.height() * pixels_per_point).round().max(1.0) as u32,
        );

        let aspect = rect.width() / rect.height().max(1.0);
        let (view_proj, camera_pos) = build_view_proj(
            self.target,
            self.azimuth_deg,
            self.elevation_deg,
            self.radius,
            aspect,
        );
        // Light along the camera forward direction.
        let light_dir = {
            let d = [
                self.target[0] - camera_pos[0],
                self.target[1] - camera_pos[1],
                self.target[2] - camera_pos[2],
            ];
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
            [d[0] / len, d[1] / len, d[2] / len]
        };

        let upload = MeshUpload {
            skin: None,
            bone: None,
            structures: vec![(surface, self.color)],
            // The single-structure preview never shows dose.
            isodose: Vec::new(),
        };
        let callback = ThreeDPaintCallback {
            view_proj,
            camera_pos,
            light_dir,
            generation: self.generation,
            viewport_size,
            isodose_alpha: 1.0,
            upload: Some(upload),
        };
        painter.add(eframe::egui_wgpu::Callback::new_paint_callback(
            rect, callback,
        ));

        // Orientation axes + L/R/A/P/S/I labels. The helper anchors them at the
        // viewport centre, which the look-at camera maps to `target` (the object
        // centre and orbit pivot) — so the axes emanate from the object centre.
        draw_three_d_orientation_labels(&painter, rect, self.target, camera_pos);
    }

    /// Frame the camera on the mesh's bounding box (object centre = orbit pivot).
    fn init_camera(&mut self, surface: &SurfaceMesh) {
        if self.camera_initialized {
            return;
        }
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for v in &surface.vertices {
            for a in 0..3 {
                min[a] = min[a].min(v[a]);
                max[a] = max[a].max(v[a]);
            }
        }
        if !min[0].is_finite() {
            return;
        }
        self.target = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        let diag =
            ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2) + (max[2] - min[2]).powi(2))
                .sqrt();
        self.radius = (diag * 0.5).max(1.0) * 2.5;
        self.base_radius = self.radius;
        self.camera_initialized = true;
    }
}
