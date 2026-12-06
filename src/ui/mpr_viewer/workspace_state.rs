//! Capture / restore of user-adjustable [`MprViewer`] settings for workspaces.
//!
//! Lives inside the `mpr_viewer` module so it can read the viewer's private
//! fields (layout, info pane, per-structure side-arrays, BEV/3D state) without
//! widening their visibility. Only settings are captured — never the derived
//! caches (volume, masks, meshes, textures), which are rebuilt on load.
//!
//! Structure settings are matched by the stable identity `(source.key, name)`,
//! never the array index, which is not stable across a fresh load (see the
//! "Structure index i is identity" invariant).

use egui::Color32;
use log::warn;

use crate::model::RigidAdjustment;
use crate::workspace::{
    BevCamera, GeometryDto, MarkerDto, MprState, StructureSetting, ThreeDCamera,
};

use super::MprViewer;
use super::grid_view::{GridLayout, ViewMode};
use super::types::{GeometryItem, InfoPaneKind, MarkerKind, MaximizedQuadrant, MlcBackground};

fn info_pane_to_str(p: InfoPaneKind) -> &'static str {
    match p {
        InfoPaneKind::RoiTable => "roi",
        InfoPaneKind::DoseWash => "dose",
        InfoPaneKind::Markers => "markers",
        InfoPaneKind::Images => "images",
        InfoPaneKind::Registration => "registration",
        InfoPaneKind::Dvh => "dvh",
        InfoPaneKind::MlcView => "mlc",
        InfoPaneKind::ThreeD => "three_d",
    }
}

fn info_pane_from_str(s: &str) -> Option<InfoPaneKind> {
    Some(match s {
        "roi" => InfoPaneKind::RoiTable,
        "dose" => InfoPaneKind::DoseWash,
        "markers" => InfoPaneKind::Markers,
        "images" => InfoPaneKind::Images,
        "registration" => InfoPaneKind::Registration,
        "dvh" => InfoPaneKind::Dvh,
        "mlc" => InfoPaneKind::MlcView,
        "three_d" => InfoPaneKind::ThreeD,
        _ => return None,
    })
}

fn quadrant_to_str(q: MaximizedQuadrant) -> &'static str {
    match q {
        MaximizedQuadrant::Axial => "axial",
        MaximizedQuadrant::Coronal => "coronal",
        MaximizedQuadrant::Sagittal => "sagittal",
        MaximizedQuadrant::InfoPane => "info",
    }
}

fn quadrant_from_str(s: &str) -> Option<MaximizedQuadrant> {
    Some(match s {
        "axial" => MaximizedQuadrant::Axial,
        "coronal" => MaximizedQuadrant::Coronal,
        "sagittal" => MaximizedQuadrant::Sagittal,
        "info" => MaximizedQuadrant::InfoPane,
        _ => return None,
    })
}

impl MprViewer {
    /// Snapshot the user-adjustable settings into a serializable [`MprState`].
    pub fn capture_state(&self) -> MprState {
        let structures = self
            .structures
            .iter()
            .enumerate()
            .map(|(i, s)| StructureSetting {
                source_key: s.source.key.clone(),
                name: s.name.clone(),
                visible: s.visible,
                color: s.color.to_array(),
                dvh_selected: self.structures.state(i).is_some_and(|s| s.dvh_selected),
                visibility_touched: self
                    .structures
                    .state(i)
                    .is_some_and(|s| s.visibility_touched),
            })
            .collect();

        // Only user-placed markers are persisted; isocenter markers are
        // re-derived from the plan on load.
        let markers = self
            .markers
            .iter()
            .filter_map(|m| match &m.kind {
                MarkerKind::UserDefined { label } => Some(MarkerDto {
                    pos_mm: [m.x_mm, m.y_mm, m.z_mm],
                    label: label.clone(),
                }),
                _ => None,
            })
            .collect();

        let geometry = self
            .geometry_items
            .iter()
            .map(|g| match g {
                GeometryItem::Distance { p1, p2 } => GeometryDto::Distance { p1: *p1, p2: *p2 },
                GeometryItem::Angle { arm1, apex, arm2 } => GeometryDto::Angle {
                    arm1: *arm1,
                    apex: *apex,
                    arm2: *arm2,
                },
            })
            .collect();

        // KOS sets are re-found by label; bundle sets by series UID, since
        // their labels come from the overview and may change (plan-52).
        let selected_base_label = self
            .displayed_base()
            .filter(|b| !b.on_demand)
            .map(|b| b.label.clone());
        let selected_base_series_uid =
            self.base_select_pending().map(str::to_owned).or_else(|| {
                self.displayed_base()
                    .filter(|b| b.on_demand)
                    .map(|b| b.series_uid.clone())
            });

        MprState {
            window_center: self.window_center,
            window_width: self.window_width,
            cursor: [self.cursor.x, self.cursor.y, self.cursor.z],
            zoom: self.zoom,
            maximized_quadrant: self
                .maximized_quadrant
                .map(|q| quadrant_to_str(q).to_owned()),
            active_info_pane: Some(info_pane_to_str(self.active_info_pane).to_owned()),
            image_interpolation: self.image_interpolation,
            dose_interpolation: self.dose_interpolation,
            orientation_marker: self.orientation_marker,
            contour_display: self.contour_display,
            show_contour_vertices: self.show_contour_vertices,
            contour_capture: self.contour_capture,
            contour_capture_mm: self.contour_capture_mm,
            iso_smoothing: self.display_3d.iso_smoothing,
            show_bone_surface: self.display_3d.show_bone_surface,
            mr_bone_surface: self.display_3d.mr_bone_surface,
            show_skin_surface: self.display_3d.show_skin_surface,
            show_treatment_beams: self.display_3d.show_treatment_beams,
            show_setup_beams: self.display_3d.show_setup_beams,
            show_isodose_surfaces: self.display_3d.show_isodose_surfaces,
            isodose_alpha: self.display_3d.isodose_alpha,
            dvh_sort_alphabetical: self.dvh.sort_alphabetical,
            dvh_dose_axis_gy: self.dvh.dose_axis_gy,
            selected_base_label,
            selected_base_series_uid,
            dose_shown: self.rt_dose_selection.as_ref().map(|d| d.shown.clone()),
            reg_blend: Some(self.reg.blend),
            reg_show_primary: Some(self.reg.show_primary),
            reg_show_secondary: Some(self.reg.show_secondary),
            reg_secondary_wc: self.reg.secondary.as_ref().map(|_| self.reg.secondary_wc),
            reg_secondary_ww: self.reg.secondary.as_ref().map(|_| self.reg.secondary_ww),
            reg_drag_secondary: Some(self.reg.drag_secondary),
            reg_edit_mode: Some(self.reg.edit_mode),
            reg_adjustment: self.reg_adjusted().then(|| self.reg.adjustment.to_matrix()),
            reg_show_original: Some(self.reg.show_original),
            bev: Some(BevCamera {
                active_beam: self.bev_state.active_beam,
                active_control_point: self.bev_state.active_control_point,
                window_center: self.bev_state.window_center,
                window_width: self.bev_state.window_width,
                mlc_view_zoom: self.bev_state.mlc_view_zoom,
                mlc_full_leaves: self.bev_state.mlc_full_leaves,
                mlc_roi_projection: self.bev_state.mlc_background == MlcBackground::RoiProjection,
            }),
            three_d: Some(ThreeDCamera {
                azimuth_deg: self.three_d_state.azimuth_deg,
                elevation_deg: self.three_d_state.elevation_deg,
                radius: self.three_d_state.radius,
                target: self.three_d_state.target,
            }),
            structures,
            markers,
            geometry,
            view_mode: (self.grid.mode == ViewMode::Grid).then(|| "grid".to_owned()),
            grid_layout: Some(self.grid.layout.as_str().to_owned()),
            grid_reversed: self.grid.reversed,
            grid_first_sop_uid: self.grid.first_sop_uid(&self.slice_sop_uids),
            grid_zoom: (self.grid.zoom != 1.0).then_some(self.grid.zoom),
            grid_pan_mm: (self.grid.pan_mm != egui::Vec2::ZERO)
                .then_some([self.grid.pan_mm.x, self.grid.pan_mm.y]),
            grid_show_contours: self.grid.show_contours,
            grid_show_dose: self.grid.show_dose,
        }
    }

    /// Restore user-adjustable settings from a workspace [`MprState`]. Call
    /// after the volume and structures have been populated so per-structure
    /// settings can be matched by identity; derived caches are invalidated so
    /// the restored settings take visual effect.
    pub fn apply_state(&mut self, st: &MprState) {
        self.window_center = st.window_center;
        self.window_width = st.window_width;
        self.cursor.x = st.cursor[0];
        self.cursor.y = st.cursor[1];
        self.cursor.z = st.cursor[2];
        if st.zoom > 0.0 {
            self.zoom = st.zoom;
        }
        self.maximized_quadrant = st.maximized_quadrant.as_deref().and_then(quadrant_from_str);
        self.grid.restore(
            if st.view_mode.as_deref() == Some("grid") {
                ViewMode::Grid
            } else {
                ViewMode::Mpr
            },
            st.grid_layout
                .as_deref()
                .and_then(GridLayout::parse)
                .unwrap_or_default(),
            st.grid_reversed,
            st.grid_first_sop_uid.clone(),
            (
                st.grid_zoom.unwrap_or(1.0),
                st.grid_pan_mm.map_or(egui::Vec2::ZERO, egui::Vec2::from),
            ),
        );
        self.grid.show_contours = st.grid_show_contours;
        self.grid.show_dose = st.grid_show_dose;
        if let Some(pane) = st.active_info_pane.as_deref().and_then(info_pane_from_str) {
            self.active_info_pane = pane;
        }

        self.image_interpolation = st.image_interpolation;
        self.dose_interpolation = st.dose_interpolation;
        self.orientation_marker = st.orientation_marker;
        self.contour_display = st.contour_display;
        self.show_contour_vertices = st.show_contour_vertices;
        self.contour_capture = st.contour_capture;
        self.contour_capture_mm = st.contour_capture_mm;
        self.display_3d.iso_smoothing = st.iso_smoothing;
        self.display_3d.show_bone_surface = st.show_bone_surface;
        self.display_3d.mr_bone_surface = st.mr_bone_surface;
        self.display_3d.show_skin_surface = st.show_skin_surface;
        self.display_3d.show_treatment_beams = st.show_treatment_beams;
        self.display_3d.show_setup_beams = st.show_setup_beams;
        self.display_3d.show_isodose_surfaces = st.show_isodose_surfaces;
        // Clamp rather than trust the file: a hand-edited 0 would restore
        // shells that are switched on but invisible.
        self.display_3d.isodose_alpha = st.isodose_alpha.clamp(
            *super::ISODOSE_ALPHA_RANGE.start(),
            *super::ISODOSE_ALPHA_RANGE.end(),
        );
        self.dvh.sort_alphabetical = st.dvh_sort_alphabetical;
        self.dvh.dose_axis_gy = st.dvh_dose_axis_gy;

        if let Some(b) = st.reg_blend {
            self.reg.blend = b;
        }
        if let Some(v) = st.reg_show_primary {
            self.reg.show_primary = v;
        }
        if let Some(v) = st.reg_show_secondary {
            self.reg.show_secondary = v;
        }
        if let Some(v) = st.reg_drag_secondary {
            self.reg.drag_secondary = v;
        }
        if let Some(v) = st.reg_edit_mode {
            self.reg.edit_mode = v;
        }
        // The registration edit. A non-rigid matrix (hand-edited file) is
        // dropped with a warning rather than allowed to shear the overlay.
        let adjustment = match st.reg_adjustment {
            Some(m) => match RigidAdjustment::from_matrix(m) {
                Some(adj) => Some(adj),
                None => {
                    warn!("workspace: registration edit is not a rigid motion; ignoring it");
                    None
                }
            },
            None => Some(RigidAdjustment::IDENTITY),
        };
        if let Some(adj) = adjustment {
            let show_original = st.reg_show_original.unwrap_or(false);
            if self.reg.matrix_loaded.is_some() {
                self.reg.adjustment = adj;
                self.reg.show_original = show_original;
                self.refresh_reg_matrices();
                for vp in &mut self.viewports {
                    vp.invalidate();
                }
            } else {
                // The REG loads in parallel with the primary volume and may
                // arrive after this call; `apply_reg_overlay` then picks it up.
                self.reg.pending_adjustment = Some((adj, show_original));
            }
        }

        if let (Some(wc), Some(ww)) = (st.reg_secondary_wc, st.reg_secondary_ww) {
            // The secondary volume loads in parallel with the primary and may
            // arrive after this call; `apply_reg_overlay` then picks it up.
            if self.reg.secondary.is_some() {
                self.reg.secondary_wc = wc;
                self.reg.secondary_ww = ww.max(1.0);
            } else {
                self.reg.pending_secondary_wl = Some((wc, ww.max(1.0)));
            }
        }

        if let Some(bev) = &st.bev {
            self.bev_state.active_beam = bev.active_beam;
            self.bev_state.active_control_point = bev.active_control_point;
            self.bev_state.window_center = bev.window_center;
            self.bev_state.window_width = bev.window_width;
            if bev.mlc_view_zoom > 0.0 {
                self.bev_state.mlc_view_zoom = bev.mlc_view_zoom;
            }
            self.bev_state.mlc_full_leaves = bev.mlc_full_leaves;
            self.bev_state.mlc_background = if bev.mlc_roi_projection {
                MlcBackground::RoiProjection
            } else {
                MlcBackground::Image
            };
            self.bev_state.mlc_roi_shadows = None;
            self.bev_state.invalidate();
        }
        if let Some(td) = &st.three_d {
            self.three_d_state.azimuth_deg = td.azimuth_deg;
            self.three_d_state.elevation_deg = td.elevation_deg;
            if td.radius > 0.0 {
                self.three_d_state.radius = td.radius;
            }
            self.three_d_state.target = td.target;
        }

        // Per-structure settings, matched by stable identity.
        if !st.structures.is_empty() && !self.structures.is_empty() {
            for (s, state) in self.structures.entries_mut() {
                if let Some(setting) = st
                    .structures
                    .iter()
                    .find(|ws| ws.source_key == s.source.key && ws.name == s.name)
                {
                    s.visible = setting.visible;
                    let [r, g, b, a] = setting.color;
                    s.color = Color32::from_rgba_premultiplied(r, g, b, a);
                    state.dvh_selected = setting.dvh_selected;
                    state.visibility_touched = setting.visibility_touched;
                }
            }
            // Honor the restored DVH selection instead of re-mirroring visibility,
            // and rebuild masks/DVH so the restored visibility/colors show.
            self.structures.dvh_selection_initialized = true;
            self.structures.masks_dirty = true;
            self.dvh.dirty = true;
        }

        // Restore the placed markers and measurements (drawing-only state).
        self.markers = st
            .markers
            .iter()
            .map(|m| super::types::PointMarker {
                x_mm: m.pos_mm[0],
                y_mm: m.pos_mm[1],
                z_mm: m.pos_mm[2],
                hu: 0.0,
                dose_gy: None,
                kind: MarkerKind::UserDefined {
                    label: m.label.clone(),
                },
            })
            .collect();
        self.geometry_items = st
            .geometry
            .iter()
            .map(|g| match g {
                GeometryDto::Distance { p1, p2 } => GeometryItem::Distance { p1: *p1, p2: *p2 },
                GeometryDto::Angle { arm1, apex, arm2 } => GeometryItem::Angle {
                    arm1: *arm1,
                    apex: *apex,
                    arm2: *arm2,
                },
            })
            .collect();

        // Alternate base swap (needs the alternate volumes to be loaded).
        if let Some(label) = &st.selected_base_label
            && let Some(idx) = self.bases.sets.iter().position(|b| &b.label == label)
        {
            self.select_base(idx + 1);
        }
        if st.selected_base_series_uid.is_some() {
            self.set_pending_base_selection(st.selected_base_series_uid.clone());
        }

        // Dose selection: re-apply the shown subset through the normal pipeline.
        if let Some(shown) = &st.dose_shown
            && let Some(sel) = self.rt_dose_selection.as_mut()
            && shown.len() == sel.available.len()
        {
            sel.shown = shown.clone();
            sel.staged = shown.clone();
            let indices: Vec<usize> = shown
                .iter()
                .enumerate()
                .filter_map(|(i, &s)| s.then_some(i))
                .collect();
            sel.pending_apply = Some(indices);
        }
    }
}

/// Round trip of the workspace state through JSON (plan-77 phase 6): the
/// viewer fields that `capture_state` / `apply_state` touch are being regrouped
/// into sub-states, and the saved format must not notice.
///
/// Not covered: the alternate-base selection and the dose subset, which need
/// loaded base sets / a multi-dose bundle to be meaningful.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        ContourCapture, ContourDisplay, DoseInterpolation, ImageInterpolation, IsoSurfaceSmoothing,
        OrientationMarker,
    };
    use crate::model::{
        ContourGeometry, ImageVolume, RegMapping, Structure3D, StructureGeometry, StructureSource,
    };
    use crate::ui::mpr_viewer::types::PatientInfo;
    use ndarray::Array3;

    const IDENTITY: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];

    fn structure(name: &str, key: &str) -> Structure3D {
        Structure3D {
            name: name.to_owned(),
            interpreted_type: "ORGAN".to_owned(),
            roi_number: None,
            color: Color32::from_rgb(10, 20, 30),
            visible: false,
            geometry: StructureGeometry::Contours(ContourGeometry {
                sampling_geometry: None,
                contours: Vec::new(),
                contour_sampling: Vec::new(),
            }),
            source: StructureSource {
                modality: "RTSTRUCT".to_owned(),
                label: String::new(),
                key: key.to_owned(),
            },
        }
    }

    /// What a load delivers before the restore: structures and the REG.
    fn load_structures(v: &mut MprViewer) {
        v.set_structures(vec![structure("PTV", "rs1"), structure("Lung", "rs1")]);
    }

    fn load_reg(v: &mut MprViewer) {
        let secondary = ImageVolume::uniform(
            Array3::zeros((2, 2, 2)),
            (1.0, 1.0, 1.0),
            [0.0; 3],
            Some([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            Some("CT".to_owned()),
        );
        let mapping = RegMapping::Rigid {
            fwd: IDENTITY,
            inv: IDENTITY,
        };
        v.apply_reg_overlay(
            secondary,
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            mapping,
            40.0,
            400.0,
        );
    }

    /// A new viewer seeded from the default settings, not from this machine's
    /// settings file, which `MprViewer::new` reads.
    fn fresh_viewer() -> MprViewer {
        let s = crate::config::AppSettings::default();
        let mut v = MprViewer::new(PatientInfo::default());
        v.image_interpolation = s.image_interpolation;
        v.dose_interpolation = s.dose_interpolation;
        v.orientation_marker = s.orientation_marker;
        v.contour_display = s.contour_display;
        v.show_contour_vertices = s.show_contour_vertices;
        v.contour_capture = s.contour_capture;
        v.contour_capture_mm = s.contour_capture_mm;
        v.display_3d = super::super::three_d::Display3dOptions::from_settings(&s);
        v
    }

    /// A viewer with every captured setting off its default, so a field the
    /// restore drops shows up as a difference.
    fn edited_viewer() -> MprViewer {
        let mut v = fresh_viewer();
        load_structures(&mut v);
        load_reg(&mut v);

        v.window_center = 123.0;
        v.window_width = 456.0;
        v.cursor.x = 1.5;
        v.cursor.y = 2.5;
        v.cursor.z = 3.5;
        v.zoom = 2.25;
        v.maximized_quadrant = Some(MaximizedQuadrant::Coronal);
        v.active_info_pane = InfoPaneKind::Dvh;

        v.image_interpolation = ImageInterpolation::Nearest;
        v.dose_interpolation = DoseInterpolation::Nearest;
        v.orientation_marker = OrientationMarker::LettersOnly;
        v.contour_display = ContourDisplay::Raw;
        v.show_contour_vertices = true;
        v.contour_capture = ContourCapture::Custom;
        v.contour_capture_mm = 1.75;
        v.display_3d.iso_smoothing = IsoSurfaceSmoothing::Smooth;
        v.display_3d.show_bone_surface = false;
        v.display_3d.mr_bone_surface = true;
        v.display_3d.show_skin_surface = false;
        v.display_3d.show_treatment_beams = false;
        v.display_3d.show_setup_beams = true;
        v.display_3d.show_isodose_surfaces = true;
        v.display_3d.isodose_alpha = 0.6;
        v.dvh.sort_alphabetical = true;
        v.dvh.dose_axis_gy = true;
        // Grid view (plan-82). No volume here, so the first image stays the
        // pending restore target — which is exactly what a save before the
        // series has loaded must write back.
        v.grid.restore(
            ViewMode::Grid,
            GridLayout::FourByThree,
            true,
            Some("1.2.826.0.1.3680043.2.1125.9".to_owned()),
            (2.5, egui::Vec2::new(-12.0, 7.5)),
        );
        v.grid.show_contours = true;
        v.grid.show_dose = true;

        v.reg.blend = 0.8;
        v.reg.show_primary = false;
        v.reg.show_secondary = false;
        v.reg.secondary_wc = -50.0;
        v.reg.secondary_ww = 900.0;
        v.reg.drag_secondary = true;
        v.reg.edit_mode = true;
        v.adjust_registration(|adj| {
            *adj = RigidAdjustment::from_matrix([
                [1.0, 0.0, 0.0, 4.0],
                [0.0, 1.0, 0.0, -2.0],
                [0.0, 0.0, 1.0, 0.5],
                [0.0, 0.0, 0.0, 1.0],
            ])
            .expect("a translation is rigid");
        });
        v.reg.show_original = true;

        v.bev_state.active_beam = 2;
        v.bev_state.active_control_point = 7;
        v.bev_state.window_center = 11.0;
        v.bev_state.window_width = 22.0;
        v.bev_state.mlc_view_zoom = 1.5;
        v.bev_state.mlc_full_leaves = true;
        v.bev_state.mlc_background = MlcBackground::RoiProjection;
        v.three_d_state.azimuth_deg = 33.0;
        v.three_d_state.elevation_deg = -12.0;
        v.three_d_state.radius = 250.0;
        v.three_d_state.target = [1.0, 2.0, 3.0];

        v.structures[0].visible = true;
        v.structures[1].color = Color32::from_rgb(200, 100, 50);
        for (i, (dvh, touched)) in [(false, true), (true, false)].into_iter().enumerate() {
            let state = v.structures.state_mut(i).expect("two structures");
            state.dvh_selected = dvh;
            state.visibility_touched = touched;
        }

        v.markers.push(super::super::types::PointMarker {
            x_mm: 1.0,
            y_mm: 2.0,
            z_mm: 3.0,
            hu: 0.0,
            dose_gy: None,
            kind: MarkerKind::UserDefined {
                label: "M1".to_owned(),
            },
        });
        v.geometry_items.push(GeometryItem::Distance {
            p1: [0.0, 0.0, 0.0],
            p2: [10.0, 0.0, 0.0],
        });
        v.geometry_items.push(GeometryItem::Angle {
            arm1: [1.0, 0.0, 0.0],
            apex: [0.0, 0.0, 0.0],
            arm2: [0.0, 1.0, 0.0],
        });
        v
    }

    /// Capture, through JSON text as a saved workspace holds it.
    fn saved(v: &MprViewer) -> (MprState, serde_json::Value) {
        let text = serde_json::to_string(&v.capture_state()).expect("serialize");
        let st: MprState = serde_json::from_str(&text).expect("deserialize");
        let value = serde_json::from_str(&text).expect("parse");
        (st, value)
    }

    /// Field-by-field comparison, so a failure names the field.
    fn assert_same(restored: &serde_json::Value, saved: &serde_json::Value) {
        let (restored, saved) = (restored.as_object().unwrap(), saved.as_object().unwrap());
        for (key, value) in saved {
            assert_eq!(restored.get(key), Some(value), "`{key}` not restored");
        }
        assert_eq!(restored.len(), saved.len());
    }

    #[test]
    fn restore_after_load_reproduces_the_saved_state() {
        let (st, before) = saved(&edited_viewer());

        let mut restored = fresh_viewer();
        load_structures(&mut restored);
        load_reg(&mut restored);
        restored.apply_state(&st);

        assert_same(&saved(&restored).1, &before);
    }

    /// The REG loads in parallel and may land after the restore; its edit and
    /// secondary window are held until then.
    #[test]
    fn restore_before_reg_arrives_reproduces_the_saved_state() {
        let (st, before) = saved(&edited_viewer());

        let mut restored = fresh_viewer();
        load_structures(&mut restored);
        restored.apply_state(&st);
        load_reg(&mut restored);

        assert_same(&saved(&restored).1, &before);
    }

    /// The edited viewer differs from a fresh one in every captured field
    /// that a fresh viewer can hold, so the tests above are not vacuous.
    #[test]
    fn edited_viewer_differs_from_fresh() {
        let (_, edited) = saved(&edited_viewer());
        let mut fresh = fresh_viewer();
        load_structures(&mut fresh);
        load_reg(&mut fresh);
        let (_, fresh) = saved(&fresh);
        let (edited, fresh) = (edited.as_object().unwrap(), fresh.as_object().unwrap());
        // Unset in both: no alternate base, no multi-dose bundle.
        let not_exercised = [
            "selected_base_label",
            "selected_base_series_uid",
            "dose_shown",
        ];
        for (key, value) in edited {
            if not_exercised.contains(&key.as_str()) {
                continue;
            }
            assert_ne!(Some(value), fresh.get(key), "`{key}` is at its default");
        }
    }
}
