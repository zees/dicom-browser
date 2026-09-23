use egui::{Color32, Pos2, Rect, RichText, Stroke, Ui, Vec2};

use super::MprViewer;
use super::types::{InfoPaneKind, MaximizedQuadrant, PaneDirtyFlags};

// Submodule declarations
mod dose_wash;
mod dvh_pane;
mod geometry_pane;
mod mlc_pane;
mod patient_info;
mod registration;
mod roi_table;
pub(in crate::ui::mpr_viewer) mod three_d_pane;

// Re-export submodule functions used by this mod
use dose_wash::render_dose_wash;
use dvh_pane::render_dvh;
use geometry_pane::{render_geometry, render_geometry_compact};
use mlc_pane::{render_mlc_view, show_mlc_beam_selector};
use patient_info::{show_cursor_coordinates, show_loaded_instances, show_patient_summary};
use registration::render_registration_overlay;
use roi_table::{render_roi_table, render_roi_table_compact};
use three_d_pane::{render_three_d, show_threed_meta_controls};

// Color constants — accessible from child modules via super::
const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 240, 240);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TEXT_MUTED: Color32 = Color32::from_rgb(170, 170, 170);
const TAB_ACTIVE_FILL: Color32 = Color32::from_rgb(54, 92, 138);
const TAB_IDLE_FILL: Color32 = Color32::from_rgb(36, 36, 36);
const TAB_STROKE: Color32 = Color32::from_rgb(96, 96, 96);
const SECTION_DIVIDER: Color32 = Color32::from_rgb(120, 120, 120);
const SUBMENU_FILL: Color32 = Color32::from_rgb(24, 34, 48);
const SUBMENU_TITLE: Color32 = Color32::from_rgb(150, 190, 235);

type RenderFn = fn(
    &mut MprViewer,
    &mut Ui,
    Option<(usize, usize, usize)>,
    (f32, f32, f32),
    &mut PaneDirtyFlags,
);

#[derive(Clone, Copy, PartialEq)]
enum PaneCategory {
    /// Renders in the 4th quadrant; mutually exclusive with other View panes.
    View,
    /// Renders in the sidebar Info Panes section; mutually exclusive
    /// with other Meta panes but independent of the active View pane.
    Meta,
}

struct InfoPanePlugin {
    kind: InfoPaneKind,
    label: &'static str,
    category: PaneCategory,
    is_visible: fn(&MprViewer) -> bool,
    render: RenderFn,
}

const INFO_PANES: &[InfoPanePlugin] = &[
    InfoPanePlugin {
        kind: InfoPaneKind::ThreeD,
        label: "3D",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.volume.is_some(),
        render: render_three_d,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::MlcView,
        label: "MLC",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.rt_plan.is_some(),
        render: render_mlc_view,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Dvh,
        label: "DVH",
        category: PaneCategory::View,
        is_visible: |viewer| !viewer.structures.is_empty() && !viewer.overlays.is_empty(),
        render: render_dvh,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::RoiTable,
        label: "Objects",
        category: PaneCategory::Meta,
        is_visible: |viewer| !viewer.structures.is_empty(),
        render: render_roi_table,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::DoseWash,
        label: "Dose",
        category: PaneCategory::Meta,
        // Visible with a dose overlay, or whenever the bundle offers a dose
        // selection (covers dose-only tabs and the not-yet-decided state).
        is_visible: |viewer| !viewer.overlays.is_empty() || viewer.rt_dose_selection.is_some(),
        render: render_dose_wash,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Markers,
        label: "Geometry",
        category: PaneCategory::Meta,
        is_visible: |_viewer| true,
        render: render_geometry,
    },
    InfoPanePlugin {
        kind: InfoPaneKind::Registration,
        label: "Overlay",
        category: PaneCategory::View,
        is_visible: |viewer| viewer.reg_secondary.is_some(),
        render: render_registration_overlay,
    },
];

pub(super) fn ensure_active_info_pane(viewer: &mut MprViewer) {
    // ── View pane: must stay a visible View pane ─────────────────────────────
    let view_plugin = plugin_for(viewer.active_info_pane);
    let view_valid = view_plugin.category == PaneCategory::View && (view_plugin.is_visible)(viewer);
    if !view_valid {
        if let Some(p) = INFO_PANES
            .iter()
            .filter(|p| p.category == PaneCategory::View)
            .find(|p| (p.is_visible)(viewer))
        {
            viewer.active_info_pane = p.kind;
        }
        if viewer.maximized_quadrant == Some(MaximizedQuadrant::InfoPane)
            && !pane_supports_maximize(viewer.active_info_pane)
        {
            viewer.maximized_quadrant = None;
        }
    }

    // ── Meta pane: deactivate if it is no longer visible ─────────────────────
    if let Some(meta_kind) = viewer.active_meta_pane
        && !(plugin_for(meta_kind).is_visible)(viewer)
    {
        viewer.active_meta_pane = None;
    }
}

pub(super) fn show_info_sidebar(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    ensure_active_info_pane(viewer);

    ui.vertical(|ui| {
        ui.style_mut().visuals.override_text_color = Some(TEXT_PRIMARY);

        ui.label(RichText::new("Plan").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_patient_summary(viewer, ui);

        if !viewer.loaded_instances.is_empty() {
            ui.separator();
            let title = format!("Loaded Instances ({})", viewer.loaded_instances.len());
            egui::CollapsingHeader::new(RichText::new(title).strong().color(TEXT_PRIMARY))
                .id_salt("mpr_sidebar_loaded_instances")
                .default_open(false)
                .show(ui, |ui| show_loaded_instances(viewer, ui));
        }

        if !viewer.alt_bases.is_empty() {
            ui.separator();
            ui.label(RichText::new("Base Image").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            show_base_image_selector(viewer, ui);
        }

        ui.separator();
        egui::CollapsingHeader::new(RichText::new("Center").strong().color(TEXT_PRIMARY))
            .id_salt("mpr_sidebar_center")
            .default_open(false)
            .show(ui, |ui| {
                show_cursor_coordinates(viewer, ui, vol_dims, spacing, dirty);
            });

        section_divider(ui);
        ui.label(RichText::new("View Panes").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_view_pane_buttons(viewer, ui);
        show_view_pane_options(viewer, ui);

        section_divider(ui);
        ui.label(RichText::new("Info Panes").strong().color(TEXT_PRIMARY));
        ui.add_space(4.0);
        show_info_pane_section(viewer, ui, vol_dims, spacing, dirty);

        ui.style_mut().visuals.override_text_color = None;
    });
}

/// Drop-down to swap the background image set among the KOS's registered image
/// sets. Overlays stay fixed; only the underlying images (and W/L) change. Sets
/// with no registration path to the overlay frame are shown disabled.
fn show_base_image_selector(viewer: &mut MprViewer, ui: &mut Ui) {
    let native_label = {
        let modality = viewer
            .volume
            .as_ref()
            .and_then(|v| v.modality.clone())
            .unwrap_or_else(|| "image".to_owned());
        format!("Native — {modality}")
    };
    let selected_text = if viewer.selected_base == 0 {
        native_label.clone()
    } else {
        viewer
            .alt_bases
            .get(viewer.selected_base - 1)
            .map(|b| b.label.clone())
            .unwrap_or_else(|| native_label.clone())
    };

    let mut new_sel: Option<usize> = None;
    // `width()` is a *minimum*: without a truncating wrap mode a long label
    // grows the box past the sidebar, and — because egui's region expands to
    // include it — inflates `available_width()` for every widget placed below.
    egui::ComboBox::from_id_salt("mpr_base_image")
        .selected_text(selected_text)
        .width(ui.available_width())
        .truncate()
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(viewer.selected_base == 0, &native_label)
                .clicked()
            {
                new_sel = Some(0);
            }
            for (i, base) in viewer.alt_bases.iter().enumerate() {
                let idx = i + 1;
                if base.placeable {
                    if ui
                        .selectable_label(viewer.selected_base == idx, &base.label)
                        .clicked()
                    {
                        new_sel = Some(idx);
                    }
                } else {
                    ui.add_enabled(false, egui::Button::selectable(false, &base.label))
                        .on_disabled_hover_text("No registration to the current structures");
                }
            }
        });

    if let Some(idx) = new_sel {
        viewer.select_base(idx);
    }
}

/// Heavier rule between the sidebar's major groups (View Panes, Info Panes),
/// so they don't read as siblings of the thin-separated sections above.
fn section_divider(ui: &mut Ui) {
    ui.add_space(8.0);
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 2.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 1.0, SECTION_DIVIDER);
    ui.add_space(6.0);
}

/// Two-column grid of equally sized pane buttons, shared by the View and Info
/// pane selectors. Returns the kind whose button was clicked; the caller
/// applies it, so `viewer` is only read while the grid is being laid out.
fn pane_button_grid(
    ui: &mut Ui,
    id_salt: &str,
    viewer: &MprViewer,
    plugins: &[&'static InfoPanePlugin],
    is_active: impl Fn(InfoPaneKind) -> bool,
) -> Option<InfoPaneKind> {
    let btn_w = ((ui.available_width() - 4.0) / 2.0).max(1.0);
    let mut clicked = None;

    egui::Grid::new(id_salt)
        .num_columns(2)
        .spacing([4.0, 4.0])
        .show(ui, |ui| {
            for (i, plugin) in plugins.iter().enumerate() {
                let label = RichText::new(pane_button_label(plugin, viewer))
                    .size(12.0)
                    .color(TEXT_PRIMARY);
                let button = egui::Button::new(label)
                    .fill(if is_active(plugin.kind) {
                        TAB_ACTIVE_FILL
                    } else {
                        TAB_IDLE_FILL
                    })
                    .stroke(egui::Stroke::new(1.0, TAB_STROKE));
                if ui.add_sized([btn_w, 22.0], button).clicked() {
                    clicked = Some(plugin.kind);
                }
                if (i + 1) % 2 == 0 {
                    ui.end_row();
                }
            }
            if !plugins.len().is_multiple_of(2) {
                ui.label("");
                ui.end_row();
            }
        });
    clicked
}

fn show_view_pane_buttons(viewer: &mut MprViewer, ui: &mut Ui) {
    let visible_view_plugins: Vec<&'static InfoPanePlugin> = INFO_PANES
        .iter()
        .filter(|p| p.category == PaneCategory::View && (p.is_visible)(viewer))
        .collect();

    let active = viewer.active_info_pane;
    if let Some(kind) = pane_button_grid(
        ui,
        "view_pane_buttons",
        viewer,
        &visible_view_plugins,
        |k| k == active,
    ) {
        viewer.active_info_pane = kind;
        if viewer.maximized_quadrant == Some(MaximizedQuadrant::InfoPane)
            && !pane_supports_maximize(kind)
        {
            viewer.maximized_quadrant = None;
        }
    }
}

/// Sidebar controls that belong to the active View pane (3D display toggles,
/// MLC beam/control point). Drawn in a tinted box, outlined in the selected
/// button's colour, directly under the View pane buttons so it reads as a
/// sub-menu of that pane rather than a section of its own.
fn show_view_pane_options(viewer: &mut MprViewer, ui: &mut Ui) {
    // `collapsible`: the title becomes a toggle that folds the controls away.
    let (title, show, collapsible): (&str, fn(&mut MprViewer, &mut Ui), bool) =
        match viewer.active_info_pane {
            InfoPaneKind::ThreeD => ("Display Options", show_threed_meta_controls, false),
            InfoPaneKind::MlcView => ("Beam Details", show_mlc_beam_selector, true),
            _ => return,
        };

    ui.add_space(4.0);
    egui::Frame::new()
        .fill(SUBMENU_FILL)
        .stroke(Stroke::new(1.0, TAB_ACTIVE_FILL))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::same(6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let title_text = RichText::new(title)
                .strong()
                .size(12.0)
                .color(SUBMENU_TITLE);
            if collapsible {
                let id = ui.make_persistent_id(("view_pane_options", title));
                egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    true,
                )
                .show_header(ui, |ui| {
                    ui.label(title_text);
                })
                .body(|ui| {
                    ui.add_space(2.0);
                    show(viewer, ui);
                });
            } else {
                ui.label(title_text);
                ui.add_space(2.0);
                show(viewer, ui);
            }
        });
}

fn show_info_pane_section(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    // Toggle buttons for visible Info panes — mutually exclusive, and a click
    // on the open one closes it.
    let visible_meta: Vec<&'static InfoPanePlugin> = INFO_PANES
        .iter()
        .filter(|p| p.category == PaneCategory::Meta && (p.is_visible)(viewer))
        .collect();

    if visible_meta.is_empty() {
        ui.label(
            RichText::new("No info panes available.")
                .small()
                .italics()
                .color(TEXT_MUTED),
        );
        return;
    }

    let active = viewer.active_meta_pane;
    if let Some(kind) = pane_button_grid(ui, "info_pane_buttons", viewer, &visible_meta, |k| {
        active == Some(k)
    }) {
        viewer.active_meta_pane = if active == Some(kind) {
            None
        } else {
            Some(kind)
        };
    }

    // Content for the active meta pane.
    let Some(meta_kind) = viewer.active_meta_pane else {
        return;
    };
    let Some(meta_plugin) = visible_meta.iter().find(|p| p.kind == meta_kind) else {
        return;
    };

    ui.add_space(4.0);
    ui.separator();

    // The Info Panes section is the last thing in the sidebar, so it may use all the
    // room left below it: a fixed cap would scroll the pane while empty space
    // sits underneath. `auto_shrink` is off on the x-axis so the content (and
    // the scrollbar) spans the full sidebar width instead of hugging the
    // widest row; it stays on for y so a short table doesn't claim the space.
    // Clamp to what is actually left — a fixed floor here pushed the scroll area
    // past the bottom of the sidebar whenever the sections above filled it.
    let max_height = ui.available_height().max(0.0);
    egui::ScrollArea::vertical()
        .id_salt(("meta_pane_content", meta_plugin.label))
        .auto_shrink([false, true])
        .max_height(max_height)
        .show(ui, |ui| match meta_kind {
            InfoPaneKind::RoiTable => {
                render_roi_table_compact(viewer, ui, vol_dims, spacing, dirty)
            }
            InfoPaneKind::Markers => render_geometry_compact(viewer, ui, vol_dims, spacing, dirty),
            _ => (meta_plugin.render)(viewer, ui, vol_dims, spacing, dirty),
        });
}

pub(super) fn show_info_content(
    viewer: &mut MprViewer,
    ui: &mut Ui,
    vol_dims: Option<(usize, usize, usize)>,
    spacing: (f32, f32, f32),
    dirty: &mut PaneDirtyFlags,
) {
    ensure_active_info_pane(viewer);

    let plugin = plugin_for(viewer.active_info_pane);
    // Capture the full pane rect before render funcs allocate from it — the
    // maximize/restore button anchors to this rect's top-right.
    let outer_rect = ui.available_rect_before_wrap();

    // Views that manage their own input (scroll/drag) fill the entire content
    // area — skip the header and scroll wrapper so nothing intercepts their events.
    if viewer.active_info_pane == InfoPaneKind::MlcView
        || viewer.active_info_pane == InfoPaneKind::ThreeD
    {
        (plugin.render)(viewer, ui, vol_dims, spacing, dirty);
    } else {
        ui.vertical(|ui| {
            ui.style_mut().visuals.override_text_color = Some(TEXT_PRIMARY);
            ui.horizontal(|ui| {
                ui.label(RichText::new(plugin.label).strong().color(TEXT_PRIMARY));
            });
            ui.separator();

            egui::ScrollArea::vertical()
                .id_salt(("mpr_info_content", plugin.label))
                .show(ui, |ui| {
                    (plugin.render)(viewer, ui, vol_dims, spacing, dirty);
                });
            ui.style_mut().visuals.override_text_color = None;
        });
    }

    // Draw the maximize/restore button last so it overlays the pane content
    // (the 3D pane paints a wgpu callback; the button is regular egui shapes
    // and paints in insertion order, i.e. on top).
    if viewer.active_info_pane == InfoPaneKind::Dvh {
        draw_dvh_sort_button(viewer, ui, outer_rect);
    }
    draw_maximize_button(viewer, ui, outer_rect);
}

fn pane_supports_maximize(kind: InfoPaneKind) -> bool {
    matches!(
        kind,
        InfoPaneKind::ThreeD | InfoPaneKind::Dvh | InfoPaneKind::MlcView,
    )
}

fn draw_dvh_sort_button(viewer: &mut MprViewer, ui: &mut Ui, outer_rect: Rect) {
    const BTN_H: f32 = 22.0;
    const BTN_W: f32 = 36.0;
    const BTN_PAD: f32 = 6.0;
    const BTN_GAP: f32 = 4.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            outer_rect.max.x - BTN_H - BTN_PAD - BTN_GAP - BTN_W,
            outer_rect.min.y + BTN_PAD,
        ),
        Vec2::new(BTN_W, BTN_H),
    );
    let (label, tooltip) = if viewer.dvh_sort_alphabetical {
        ("Vol", "Sort by volume at cursor (largest first)")
    } else {
        ("A-Z", "Sort alphabetically by name")
    };
    let response = ui.put(
        btn_rect,
        egui::Button::new(RichText::new(label).size(10.0).color(TEXT_PRIMARY))
            .fill(TAB_IDLE_FILL)
            .stroke(Stroke::new(1.0, TAB_STROKE)),
    );
    if response.clicked() {
        viewer.dvh_sort_alphabetical = !viewer.dvh_sort_alphabetical;
    }
    response.on_hover_text(tooltip);
}

fn draw_maximize_button(viewer: &mut MprViewer, ui: &mut Ui, outer_rect: Rect) {
    let info_maximized = viewer.maximized_quadrant == Some(MaximizedQuadrant::InfoPane);
    // Show the button when the active pane supports maximize, or when the
    // info pane is already maximized (so the user always has a way to restore).
    if !pane_supports_maximize(viewer.active_info_pane) && !info_maximized {
        return;
    }

    const BTN_SIZE: f32 = 22.0;
    const BTN_PAD: f32 = 6.0;
    let btn_rect = Rect::from_min_size(
        Pos2::new(
            outer_rect.max.x - BTN_SIZE - BTN_PAD,
            outer_rect.min.y + BTN_PAD,
        ),
        Vec2::splat(BTN_SIZE),
    );
    let (label, tooltip) = if info_maximized {
        ("⊟", "Restore the four-quadrant layout")
    } else {
        ("⛶", "Maximize this pane to cover all four viewports")
    };
    let response = ui.put(
        btn_rect,
        egui::Button::new(RichText::new(label).size(14.0).color(TEXT_PRIMARY))
            .fill(TAB_IDLE_FILL)
            .stroke(Stroke::new(1.0, TAB_STROKE)),
    );
    let clicked = response.clicked();
    let hovered = response.hovered();
    if clicked || hovered {
        log::debug!(
            "[layout] info-pane button: hovered={hovered} clicked={clicked} active_pane={:?}",
            viewer.active_info_pane,
        );
    }
    if clicked {
        viewer.maximized_quadrant = if info_maximized {
            None
        } else {
            Some(MaximizedQuadrant::InfoPane)
        };
    }
    response.on_hover_text(tooltip);
}

fn plugin_for(kind: InfoPaneKind) -> &'static InfoPanePlugin {
    INFO_PANES
        .iter()
        .find(|plugin| plugin.kind == kind)
        .unwrap_or(&INFO_PANES[0])
}

fn pane_button_label(plugin: &InfoPanePlugin, viewer: &MprViewer) -> String {
    match plugin.kind {
        InfoPaneKind::RoiTable => format!("{} ({})", plugin.label, viewer.structures.len()),
        InfoPaneKind::Markers => {
            let n = viewer.markers.len() + viewer.geometry_items.len();
            if n > 0 {
                format!("{} ({n})", plugin.label)
            } else {
                plugin.label.to_owned()
            }
        }
        _ => plugin.label.to_owned(),
    }
}
