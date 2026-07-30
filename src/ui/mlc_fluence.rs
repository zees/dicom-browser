//! Fluence layer for the standalone MLC viewer.
//!
//! Owns the cache, the texture and the controls; the geometry and the aperture
//! drawing stay in [`crate::ui::mlc_view`]. The map is painted *under* the leaves
//! as a background layer rather than replacing them, the same way the MPR viewer's
//! MLC pane lays its beam-plane image under `paint_mlc_aperture`.
//!
//! The computation itself is in [`crate::model::fluence`] — this module only
//! decides what to compute, when to reuse it, and how to colour it.

use egui::{Color32, FontId, Pos2, Rect, RichText, Stroke, Ui, Vec2};

use crate::model::fluence::{self, FluenceMap, FluenceOptions, FluenceStats};
use crate::model::{Colormap, MetersetSource, MetersetUnit, RtPlanBeam};

/// Leaf transmission when the user enables it. Machine-dependent; this is a
/// typical tungsten-MLC figure and is offered as an illustration, not a
/// commissioned value.
const TRANSMISSION: f32 = 0.017;

/// Which control points the displayed map integrates over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FluenceAccum {
    /// The single segment leaving the selected control point.
    ThisCp,
    /// Everything delivered up to the selected control point.
    UpToCp,
    /// The whole beam.
    WholeBeam,
}

impl FluenceAccum {
    fn label(self) -> &'static str {
        match self {
            FluenceAccum::ThisCp => "This CP",
            FluenceAccum::UpToCp => "Up to CP",
            FluenceAccum::WholeBeam => "Whole beam",
        }
    }
}

/// User-facing settings; cheap to copy and compare.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FluenceSettings {
    pub show: bool,
    pub accum: FluenceAccum,
    pub colormap: Colormap,
    /// Scale the colours to the displayed map instead of the whole beam. Off by
    /// default so that stepping through control points does not make the colour
    /// scale flicker.
    pub auto_scale: bool,
    pub transmission: bool,
    pub spacing_mm: f32,
    /// Whether the options window is up. Lives here so the viewer only has to
    /// carry one settings struct.
    pub options_open: bool,
}

impl Default for FluenceSettings {
    fn default() -> Self {
        Self {
            show: false,
            accum: FluenceAccum::WholeBeam,
            colormap: Colormap::Viridis,
            auto_scale: false,
            transmission: false,
            spacing_mm: 1.0,
            options_open: false,
        }
    }
}

impl FluenceSettings {
    fn options(&self) -> FluenceOptions {
        FluenceOptions {
            spacing_mm: self.spacing_mm,
            leaf_transmission: if self.transmission { TRANSMISSION } else { 0.0 },
            leaf_tip_offset_mm: 0.0,
            apply_jaws: true,
            grid: None,
        }
    }
}

// ── Cache ────────────────────────────────────────────────────────────────────

pub struct FluenceCache {
    beam: usize,
    /// The options the maps were built with, `grid` forced to `base_grid` so that
    /// every view of this beam shares one lattice — otherwise the drawn quad
    /// would shift as the integrated range changed.
    opts: FluenceOptions,
    /// Whole-beam map: the normalisation reference, and the displayed map in
    /// `WholeBeam` mode.
    beam_map: FluenceMap,
    beam_max: f32,
    /// A partial integration, when one is being shown. `None` means the whole-beam
    /// map is on screen.
    view: Option<FluenceMap>,
    /// The control-point range `view` covers, used to extend it in place.
    covered: (usize, usize),
    accum: FluenceAccum,
    /// Statistics of the displayed map, refreshed with it. Cached because the
    /// control strip reads them every frame and each pass walks the whole grid.
    stats: FluenceStats,
    tex: egui::TextureHandle,
    tex_norm: f32,
    tex_colormap: Colormap,
}

impl FluenceCache {
    pub fn displayed(&self) -> &FluenceMap {
        self.view.as_ref().unwrap_or(&self.beam_map)
    }

    pub fn stats(&self) -> &FluenceStats {
        &self.stats
    }

    /// The value mapped to the top of the colour ramp.
    pub fn norm(&self, s: &FluenceSettings) -> f32 {
        // A single segment carries a tiny fraction of the beam, so scaling it to
        // the whole-beam maximum would render it almost black. The colour bar
        // always reports the actual scale, so this cannot mislead.
        let v = if s.auto_scale || s.accum == FluenceAccum::ThisCp {
            self.stats.max
        } else {
            self.beam_max
        };
        if v > 0.0 { v } else { 1.0 }
    }

    pub fn unit_label(&self) -> &'static str {
        match self.displayed().unit {
            MetersetUnit::Mu => "MU",
            MetersetUnit::FractionOfBeam => "× beam",
        }
    }
}

/// Brings the cache in line with the current beam, control point and settings,
/// recomputing only what actually changed.
///
/// Stepping forward in `UpToCp` extends the existing map by the new segments
/// instead of re-integrating the prefix, which is what keeps scrolling through a
/// 180-control-point arc cheap rather than quadratic.
pub fn ensure(
    cache: &mut Option<FluenceCache>,
    ctx: &egui::Context,
    beam_idx: usize,
    beam: &RtPlanBeam,
    cp_idx: usize,
    s: &FluenceSettings,
) {
    let n = beam.control_points.len();
    if n < 2 {
        *cache = None;
        return;
    }
    let last = n - 1;
    let wanted_opts = s.options();

    // Full rebuild: a different beam, or options that change the numbers.
    let stale = match cache.as_ref() {
        None => true,
        Some(c) => {
            c.beam != beam_idx
                || c.opts.spacing_mm != wanted_opts.spacing_mm
                || c.opts.leaf_transmission != wanted_opts.leaf_transmission
                || c.opts.leaf_tip_offset_mm != wanted_opts.leaf_tip_offset_mm
                || c.opts.apply_jaws != wanted_opts.apply_jaws
        }
    };

    let mut map_dirty = false;
    if stale {
        let Some(beam_map) = fluence::compute_fluence(beam, 0..=last, &wanted_opts) else {
            *cache = None;
            return;
        };
        let stats = beam_map.stats();
        let beam_max = stats.max;
        // Pin every later view of this beam to the whole-beam lattice.
        let opts = FluenceOptions {
            grid: Some(beam_map.grid),
            ..wanted_opts
        };
        let tex = build_texture(ctx, &beam_map, beam_max.max(1e-9), s.colormap);
        *cache = Some(FluenceCache {
            beam: beam_idx,
            opts,
            beam_map,
            beam_max,
            view: None,
            covered: (0, last),
            accum: FluenceAccum::WholeBeam,
            stats,
            tex,
            tex_norm: beam_max.max(1e-9),
            tex_colormap: s.colormap,
        });
        map_dirty = true;
    }

    let Some(c) = cache.as_mut() else {
        return;
    };

    // The control-point range the requested view integrates over.
    let target = match s.accum {
        FluenceAccum::WholeBeam => (0, last),
        FluenceAccum::UpToCp => (0, cp_idx.min(last)),
        FluenceAccum::ThisCp => {
            let first = cp_idx.min(last.saturating_sub(1));
            (first, (first + 1).min(last))
        }
    };

    if c.accum != s.accum || c.covered != target {
        match s.accum {
            FluenceAccum::WholeBeam => {
                c.view = None;
            }
            FluenceAccum::UpToCp
                if c.accum == FluenceAccum::UpToCp
                    && c.view.is_some()
                    && c.covered.0 == 0
                    && target.1 > c.covered.1 =>
            {
                // Extend the prefix in place by the segments just scrolled past.
                let from = c.covered.1;
                if let Some(v) = c.view.as_mut() {
                    v.accumulate(beam, from..=target.1, &c.opts);
                }
            }
            _ => {
                let mut v = match fluence::empty_map(beam, 0..=last, &c.opts) {
                    Some(v) => v,
                    None => return,
                };
                if target.1 > target.0 {
                    v.accumulate(beam, target.0..=target.1, &c.opts);
                }
                c.view = Some(v);
            }
        }
        c.accum = s.accum;
        c.covered = target;
        map_dirty = true;
    }

    if map_dirty {
        c.stats = c.displayed().stats();
    }

    // Texture: rebuild when the map, the scale or the palette moved.
    let norm = c.norm(s);
    if map_dirty || c.tex_colormap != s.colormap || (c.tex_norm - norm).abs() > 1e-6 {
        c.tex = build_texture(ctx, c.displayed(), norm, s.colormap);
        c.tex_norm = norm;
        c.tex_colormap = s.colormap;
    }
}

/// Colours a map into a texture. Row 0 of the image is the *top*, i.e. the
/// largest BLD *y*, matching the screen transform's flipped vertical axis.
fn build_texture(
    ctx: &egui::Context,
    map: &FluenceMap,
    norm: f32,
    colormap: Colormap,
) -> egui::TextureHandle {
    let g = map.grid;
    let mut pixels = Vec::with_capacity(g.len());
    for iy in (0..g.ny).rev() {
        let row = &map.data[iy * g.nx..(iy + 1) * g.nx];
        pixels.extend(row.iter().map(|&v| colormap.map(v / norm, 1.0)));
    }
    ctx.load_texture(
        "mlc_fluence",
        egui::ColorImage {
            size: [g.nx, g.ny],
            pixels,
            source_size: egui::epaint::vec2(g.nx as f32, g.ny as f32),
        },
        egui::TextureOptions::LINEAR,
    )
}

// ── Painting ─────────────────────────────────────────────────────────────────

/// Maps BLD mm to screen pixels, including the collimator rotation. Mirrors the
/// transform `paint_mlc_aperture` builds, so the layers line up exactly.
#[derive(Clone, Copy)]
pub struct BldTransform {
    pub center: Pos2,
    pub scale: f32,
    pub cos_c: f32,
    pub sin_c: f32,
}

impl BldTransform {
    pub fn bld_to_screen(self, u: f32, v: f32) -> Pos2 {
        let (x, y) = (
            u * self.cos_c - v * self.sin_c,
            u * self.sin_c + v * self.cos_c,
        );
        Pos2::new(self.center.x + x * self.scale, self.center.y - y * self.scale)
    }

    /// Screen back to unrotated BLD mm.
    pub fn screen_to_bld(self, p: Pos2) -> (f32, f32) {
        let x = (p.x - self.center.x) / self.scale;
        let y = -(p.y - self.center.y) / self.scale;
        (
            x * self.cos_c + y * self.sin_c,
            -x * self.sin_c + y * self.cos_c,
        )
    }
}

/// Draws the map as a single textured quad. Rotated by the collimator angle when
/// one is applied, which is why this is a mesh rather than `Painter::image`.
pub fn paint_layer(painter: &egui::Painter, cache: &FluenceCache, t: BldTransform) {
    let [x0, y0, x1, y1] = cache.displayed().grid.bounds_mm();
    // Image row 0 is the top, so uv y=0 belongs to the larger BLD y.
    let corners = [
        ((x0, y1), (0.0, 0.0)),
        ((x1, y1), (1.0, 0.0)),
        ((x0, y0), (0.0, 1.0)),
        ((x1, y0), (1.0, 1.0)),
    ];
    let mut mesh = egui::Mesh::with_texture(cache.tex.id());
    for ((bx, by), (u, v)) in corners {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: t.bld_to_screen(bx, by),
            uv: Pos2::new(u, v),
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 2, 1, 3]);
    painter.add(egui::Shape::Mesh(std::sync::Arc::new(mesh)));
}

/// A horizontal colour ramp with its scale, in the bottom-left of the canvas.
///
/// Painted rather than laid out: the MLC view drives its panes from explicit
/// rects, and adding real widgets inside the canvas would grow the content past
/// the available width and ratchet the window open.
pub fn paint_color_bar(painter: &egui::Painter, rect: Rect, cache: &FluenceCache, norm: f32) {
    const W: f32 = 130.0;
    const H: f32 = 9.0;
    const STEPS: usize = 64;

    let origin = Pos2::new(rect.min.x + 8.0, rect.max.y - 22.0);
    let slice_w = W / STEPS as f32;
    for i in 0..STEPS {
        let t = i as f32 / (STEPS - 1) as f32;
        let x = origin.x + i as f32 * slice_w;
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(x, origin.y), Vec2::new(slice_w + 0.5, H)),
            0.0,
            cache.tex_colormap.map(t, 1.0),
        );
    }
    painter.rect_stroke(
        Rect::from_min_size(origin, Vec2::new(W, H)),
        0.0,
        Stroke::new(0.5, Color32::from_gray(120)),
        egui::StrokeKind::Outside,
    );

    let font = FontId::monospace(9.0);
    let fg = Color32::from_gray(190);
    painter.text(
        Pos2::new(origin.x, origin.y + H + 1.0),
        egui::Align2::LEFT_TOP,
        "0",
        font.clone(),
        fg,
    );
    painter.text(
        Pos2::new(origin.x + W, origin.y + H + 1.0),
        egui::Align2::RIGHT_TOP,
        format!("{:.3} {}", norm, cache.unit_label()),
        font,
        fg,
    );
}

// ── Controls ─────────────────────────────────────────────────────────────────

/// The fluence control strip: the toggle, the active mode, and a button opening
/// [`options_window`].
///
/// Deliberately narrow. The centre pane is only a few hundred pixels wide, and
/// this view drives its panes from explicit rects — content wider than the pane
/// makes egui's resizable window ratchet itself open a little further every frame.
/// So the settings live in a separate window rather than inline, and what remains
/// is wrapped in a hidden-scrollbar scroll area to clip rather than grow.
pub fn controls(ui: &mut Ui, s: &mut FluenceSettings, cache: Option<&FluenceCache>) {
    const SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
    let before = *s;

    egui::ScrollArea::horizontal()
        .id_salt("mlc_fluence_strip")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut s.show, "Fluence");
                if !s.show {
                    // The options are only reachable while the layer is on, so a
                    // window left open over a hidden layer would take edits that
                    // change nothing visible.
                    s.options_open = false;
                    ui.label(
                        RichText::new("meterset through the aperture — not dose")
                            .small()
                            .italics()
                            .color(SECONDARY),
                    );
                    return;
                }
                ui.label(RichText::new(s.accum.label()).small().color(SECONDARY));
                if ui
                    .small_button("Options…")
                    .on_hover_text("Accumulation, colour map, grid and modelling options")
                    .clicked()
                {
                    s.options_open = true;
                }

                if let Some(c) = cache {
                    let st = c.stats();
                    ui.separator();
                    ui.label(
                        RichText::new(format!(
                            "{:.3} {} · {:.0} mm²",
                            st.max,
                            c.unit_label(),
                            st.equivalent_area_mm2
                        ))
                        .small(),
                    )
                    .on_hover_text(
                        "Peak value, and the equivalent open area — the area of a \
                         uniform field with the same integral and peak. Much smaller \
                         than the geometric field area for a heavily modulated beam.",
                    );
                }
            });
        });

    // Anything that makes the numbers mean something other than "MU of this beam
    // through the aperture" is called out, rather than being left for the user to
    // infer from a value that looks plausible.
    if s.show
        && let Some(c) = cache
    {
        let m = c.displayed();
        let mut notes: Vec<String> = Vec::new();
        match m.source {
            MetersetSource::MetersetWeight => {}
            MetersetSource::DoseReferenceCoefficient => notes.push(
                "no cumulative meterset weights: weighted by the dose reference \
                 coefficient instead"
                    .to_owned(),
            ),
            MetersetSource::Uniform => notes.push(
                "no meterset weights in the plan: every segment assumed to carry an \
                 equal share"
                    .to_owned(),
            ),
        }
        if m.unit == MetersetUnit::FractionOfBeam {
            notes.push("no BeamMeterset: values are fractions of the beam, not MU".to_owned());
        }
        if m.collimator_varies {
            notes.push(
                "the collimator angle varies across these control points; the map is \
                 in the first one's frame"
                    .to_owned(),
            );
        }
        for n in notes {
            ui.label(
                RichText::new(format!("⚠ {n}"))
                    .small()
                    .italics()
                    .color(Color32::from_rgb(230, 180, 90)),
            );
        }
    }

    if before != *s {
        ui.ctx().request_repaint();
    }
}

/// The fluence options, in their own window so the viewer's centre pane keeps its
/// width. Call once per frame at context level, alongside the viewer window.
pub fn options_window(ctx: &egui::Context, s: &mut FluenceSettings) {
    if !s.options_open {
        return;
    }
    const SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
    let before = *s;
    let mut open = s.options_open;

    egui::Window::new("Fluence options")
        .id(egui::Id::new("mlc_fluence_options"))
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .default_width(280.0)
        .show(ctx, |ui| {
            ui.label(
                RichText::new("Integrate over")
                    .small()
                    .color(SECONDARY),
            );
            for a in [
                FluenceAccum::WholeBeam,
                FluenceAccum::UpToCp,
                FluenceAccum::ThisCp,
            ] {
                ui.radio_value(&mut s.accum, a, a.label())
                    .on_hover_text(match a {
                        FluenceAccum::WholeBeam => "Every control point of the beam.",
                        FluenceAccum::UpToCp => {
                            "Everything delivered up to the selected control point — \
                             scroll the control point to watch the fluence build up."
                        }
                        FluenceAccum::ThisCp => {
                            "Only the segment leaving the selected control point. Always \
                             auto-scaled, since one segment carries a small fraction of \
                             the beam."
                        }
                    });
            }

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(2.0);

            egui::Grid::new("mlc_fluence_opts_grid")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Colour map").small().color(SECONDARY));
                    egui::ComboBox::from_id_salt("mlc_fluence_cmap")
                        .selected_text(colormap_name(s.colormap))
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for c in [Colormap::Viridis, Colormap::Hot, Colormap::Jet] {
                                ui.selectable_value(&mut s.colormap, c, colormap_name(c));
                            }
                        });
                    ui.end_row();

                    ui.label(RichText::new("Grid").small().color(SECONDARY));
                    egui::ComboBox::from_id_salt("mlc_fluence_grid")
                        .selected_text(format!("{:.1} mm", s.spacing_mm))
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for g in [1.0_f32, 0.5] {
                                ui.selectable_value(&mut s.spacing_mm, g, format!("{g:.1} mm"));
                            }
                        });
                    ui.end_row();
                });

            ui.add_space(4.0);
            ui.checkbox(&mut s.auto_scale, "Auto-scale colours")
                .on_hover_text(
                    "Scale the colours to the map on screen instead of to the whole \
                     beam. Off keeps the scale steady while stepping through control \
                     points; the colour bar always shows the actual scale.",
                );
            ui.checkbox(&mut s.transmission, "Leaf transmission")
                .on_hover_text(format!(
                    "Model {:.1}% leakage through closed leaves. A typical figure, not \
                     a commissioned value for any particular machine.",
                    TRANSMISSION * 100.0
                ));

            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Fluence is the meterset that passed through the aperture. It is not \
                     a dose calculation: no patient, no scatter, no depth. For an arc it \
                     is integrated over all gantry angles.",
                )
                .small()
                .italics()
                .color(SECONDARY),
            );
        });

    s.options_open = open;
    if before != *s {
        ctx.request_repaint();
    }
}

fn colormap_name(c: Colormap) -> &'static str {
    match c {
        Colormap::Viridis => "Viridis",
        Colormap::Hot => "Hot",
        Colormap::Jet => "Jet",
        Colormap::Wash => "Wash",
    }
}

/// Value at the hovered point, formatted for the canvas tooltip.
pub fn hover_readout(cache: &FluenceCache, u: f32, v: f32) -> Option<String> {
    let value = cache.displayed().sample_mm(u, v)?;
    Some(format!(
        "{:.3} {}  ({:.1}, {:.1}) mm",
        value,
        cache.unit_label(),
        u,
        v
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bld_transform_round_trips() {
        for coll_deg in [0.0_f32, 30.0, -45.0, 90.0] {
            let r = coll_deg.to_radians();
            let t = BldTransform {
                center: Pos2::new(300.0, 200.0),
                scale: 2.5,
                cos_c: r.cos(),
                sin_c: r.sin(),
            };
            for (u, v) in [(0.0, 0.0), (10.0, -20.0), (-35.5, 7.25)] {
                let (bu, bv) = t.screen_to_bld(t.bld_to_screen(u, v));
                assert!(
                    (bu - u).abs() < 1e-3 && (bv - v).abs() < 1e-3,
                    "at {coll_deg}°: ({u},{v}) → ({bu},{bv})"
                );
            }
        }
    }
}
