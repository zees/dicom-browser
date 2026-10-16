//! The *Geometric* section of the phantom form (plan-61 §8): template, body
//! and the shape table with an editor for the selected shape.
//!
//! Shapes are entered as numbers, as in virtual-ct. Edits that change the
//! list (add, duplicate, delete, move) are collected while the table draws
//! and applied after it; rows keep their widget ids by a serial number per
//! shape, not by position, since rows move.

use egui::RichText;
use phantom::geometric::{BodyBox, IDENTITY, Template, rotated};
use phantom::{GeometricPhantom, ShapeKind, ShapeSpec};

/// The geometric form's own state.
pub(super) struct GeometricForm {
    /// The row the editor shows.
    selected: Option<usize>,
    /// A serial number per shape, parallel to the list: stable row ids.
    serials: Vec<u64>,
    next_serial: u64,
    template: Template,
    /// The angle the rotate buttons turn by, degrees.
    rotate_deg: f64,
}

impl Default for GeometricForm {
    fn default() -> Self {
        Self {
            selected: None,
            serials: Vec::new(),
            next_serial: 0,
            template: Template::OneOfEach,
            rotate_deg: 15.0,
        }
    }
}

/// A change to the shape list, applied once the table has let go of it.
enum Action {
    Select(usize),
    Add(ShapeKind),
    Duplicate(usize),
    Delete(usize),
    Move(usize, isize),
}

impl GeometricForm {
    fn serial(&mut self) -> u64 {
        self.next_serial += 1;
        self.next_serial
    }

    /// Fresh serials when the list was replaced from outside (a template, a
    /// loaded recipe).
    fn sync(&mut self, n: usize) {
        if self.serials.len() != n {
            self.serials = (0..n).map(|_| self.serial()).collect();
        }
        if self.selected.is_some_and(|i| i >= n) {
            self.selected = n.checked_sub(1);
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, g: &mut GeometricPhantom) {
        self.sync(g.shapes.len());
        self.template_row(ui, g);
        ui.add_space(4.0);
        window_row(ui, g);
        egui::CollapsingHeader::new("Body")
            .id_salt("phantom_geo_body")
            .default_open(true)
            .show(ui, |ui| body_grid(ui, &mut g.body, &mut g.background_hu));
        egui::CollapsingHeader::new(format!("Shapes ({})", g.shapes.len()))
            .id_salt("phantom_geo_shapes")
            .default_open(true)
            .show(ui, |ui| {
                ui.weak("Painted in list order: where shapes overlap, the later one wins.");
                let action = self.table(ui, g);
                if let Some(a) = action {
                    self.apply(a, g);
                }
                if let Some(i) = self.selected {
                    ui.separator();
                    self.editor(ui, &mut g.shapes[i]);
                }
            });
        for w in g.warnings() {
            ui.colored_label(ui.visuals().warn_fg_color, format!("⚠ {w}"));
        }
    }

    fn template_row(&mut self, ui: &mut egui::Ui, g: &mut GeometricPhantom) {
        ui.horizontal(|ui| {
            ui.label("Template");
            egui::ComboBox::from_id_salt("phantom_geo_template")
                .selected_text(self.template.label())
                .show_ui(ui, |ui| {
                    for t in Template::ALL {
                        ui.selectable_value(&mut self.template, t, t.label());
                    }
                });
            if ui
                .button("Use")
                .on_hover_text("Replace the shapes with the template's (the body stays)")
                .clicked()
            {
                g.shapes = self.template.phantom().shapes;
                self.serials.clear();
                self.selected = None;
                self.sync(g.shapes.len());
            }
        });
    }

    /// One row per shape. Returns the list change asked for.
    fn table(&mut self, ui: &mut egui::Ui, g: &mut GeometricPhantom) -> Option<Action> {
        let mut action = None;
        egui::Grid::new("phantom_geo_table")
            .num_columns(6)
            .spacing([10.0, 4.0])
            .striped(true)
            .show(ui, |ui| {
                ui.weak("Shown");
                ui.weak("");
                ui.weak("Name");
                ui.weak("Kind");
                ui.weak("HU");
                ui.weak("Size");
                ui.end_row();
                for (i, s) in g.shapes.iter_mut().enumerate() {
                    let serial = self.serials[i];
                    ui.push_id(serial, |ui| {
                        ui.checkbox(&mut s.visible, "")
                            .on_hover_text("A hidden shape is not built: no ROI, no dose");
                    });
                    let [r, gr, b] = s.color;
                    ui.label(RichText::new("■").color(egui::Color32::from_rgb(r, gr, b)));
                    let selected = self.selected == Some(i);
                    if ui
                        .push_id(serial, |ui| ui.selectable_label(selected, &s.name))
                        .inner
                        .clicked()
                    {
                        action = Some(Action::Select(i));
                    }
                    ui.label(s.kind.name());
                    ui.label(format!("{}", s.hu));
                    ui.weak(s.kind.describe());
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            ui.menu_button("Add ▾", |ui| {
                for k in ShapeKind::ALL {
                    if ui.button(k.name()).clicked() {
                        action = Some(Action::Add(k));
                        ui.close();
                    }
                }
            });
            let sel = self.selected;
            let n = g.shapes.len();
            let enabled = |ok: bool| ok && sel.is_some();
            if ui
                .add_enabled(enabled(true), egui::Button::new("Duplicate"))
                .clicked()
            {
                action = sel.map(Action::Duplicate);
            }
            if ui
                .add_enabled(enabled(true), egui::Button::new("Delete"))
                .clicked()
            {
                action = sel.map(Action::Delete);
            }
            if ui
                .add_enabled(
                    enabled(sel.is_some_and(|i| i > 0)),
                    egui::Button::new("⏶ Up"),
                )
                .on_hover_text("Earlier: painted under the shapes after it")
                .clicked()
            {
                action = sel.map(|i| Action::Move(i, -1));
            }
            if ui
                .add_enabled(
                    enabled(sel.is_some_and(|i| i + 1 < n)),
                    egui::Button::new("⏷ Down"),
                )
                .on_hover_text("Later: painted over the shapes before it")
                .clicked()
            {
                action = sel.map(|i| Action::Move(i, 1));
            }
        });
        action
    }

    fn apply(&mut self, action: Action, g: &mut GeometricPhantom) {
        match action {
            Action::Select(i) => {
                self.selected = (self.selected != Some(i)).then_some(i);
            }
            Action::Add(kind) => {
                let n = g
                    .shapes
                    .iter()
                    .filter(|s| s.kind.name() == kind.name())
                    .count();
                let name = format!("{} {}", kind.name(), n + 1);
                g.shapes.push(ShapeSpec::new(&name, kind, [0.0; 3], 100.0));
                let serial = self.serial();
                self.serials.push(serial);
                self.selected = Some(g.shapes.len() - 1);
            }
            Action::Duplicate(i) => {
                let mut copy = g.shapes[i].clone();
                copy.name = format!("{} copy", copy.name);
                g.shapes.insert(i + 1, copy);
                let serial = self.serial();
                self.serials.insert(i + 1, serial);
                self.selected = Some(i + 1);
            }
            Action::Delete(i) => {
                g.shapes.remove(i);
                self.serials.remove(i);
                self.selected = None;
            }
            Action::Move(i, by) => {
                let j = (i as isize + by) as usize;
                g.shapes.swap(i, j);
                self.serials.swap(i, j);
                self.selected = Some(j);
            }
        }
    }

    /// Every value of the selected shape.
    fn editor(&mut self, ui: &mut egui::Ui, s: &mut ShapeSpec) {
        egui::Grid::new("phantom_geo_editor")
            .num_columns(2)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut s.name).desired_width(200.0));
                ui.end_row();

                ui.label("Kind");
                let mut kind = s.kind;
                egui::ComboBox::from_id_salt("phantom_geo_kind")
                    .selected_text(kind.name())
                    .show_ui(ui, |ui| {
                        for k in ShapeKind::ALL {
                            if ui
                                .selectable_label(k.name() == kind.name(), k.name())
                                .clicked()
                            {
                                kind = k;
                            }
                        }
                    })
                    .response
                    .on_hover_text(
                        "Centre, HU and rotation stay; the size starts at the kind's default",
                    );
                if kind.name() != s.kind.name() {
                    if s.color == s.kind.default_color() {
                        s.color = kind.default_color();
                    }
                    s.kind = kind;
                }
                ui.end_row();

                ui.label("Centre");
                ui.horizontal(|ui| {
                    for (axis, v) in ["x", "y", "z"].iter().zip(s.center_mm.iter_mut()) {
                        ui.label(*axis);
                        ui.add(mm(v, -500.0..=500.0));
                    }
                });
                ui.end_row();

                dimension_rows(ui, &mut s.kind);

                ui.label("CT value");
                ui.add(
                    egui::DragValue::new(&mut s.hu)
                        .range(-1024.0..=3071.0)
                        .speed(1.0)
                        .suffix(" HU"),
                );
                ui.end_row();

                ui.label("Colour");
                ui.color_edit_button_srgb(&mut s.color);
                ui.end_row();

                ui.label("Dose");
                ui.add(
                    egui::DragValue::new(&mut s.dose_gy)
                        .range(0.0..=65.0)
                        .speed(0.05)
                        .max_decimals(3)
                        .suffix(" Gy"),
                )
                .on_hover_text(
                    "The dose inside the shape in an RT Dose export; 0: none. A shape \
                     with a dose is a target (PTV).",
                );
                ui.end_row();

                ui.label("Rotation");
                ui.horizontal(|ui| {
                    ui.label("turn by");
                    ui.add(
                        egui::DragValue::new(&mut self.rotate_deg)
                            .range(-180.0..=180.0)
                            .speed(0.5)
                            .suffix("°"),
                    );
                    ui.label("about");
                    for (axis, name) in ["X", "Y", "Z"].iter().enumerate() {
                        if ui
                            .button(*name)
                            .on_hover_text(format!("Turn the shape about the patient {name} axis"))
                            .clicked()
                        {
                            s.rotation = rotated(&s.rotation, axis, self.rotate_deg);
                        }
                    }
                    if ui
                        .add_enabled(s.rotation != IDENTITY, egui::Button::new("Reset"))
                        .clicked()
                    {
                        s.rotation = IDENTITY;
                    }
                });
                ui.end_row();

                ui.label("");
                ui.vertical(|ui| {
                    for row in &s.rotation {
                        ui.weak(
                            RichText::new(format!(
                                "{:>8.4} {:>8.4} {:>8.4}",
                                row[0], row[1], row[2]
                            ))
                            .monospace(),
                        );
                    }
                });
                ui.end_row();
            });
    }
}

/// A length in mm.
fn mm(v: &mut f64, range: std::ops::RangeInclusive<f64>) -> egui::DragValue<'_> {
    egui::DragValue::new(v)
        .range(range)
        .speed(0.5)
        .max_decimals(2)
        .suffix(" mm")
}

/// The dimension rows of a kind.
fn dimension_rows(ui: &mut egui::Ui, kind: &mut ShapeKind) {
    let size = 0.0..=1000.0;
    let row = |ui: &mut egui::Ui, label: &str, v: &mut f64| {
        ui.label(label);
        ui.add(mm(v, size.clone()));
        ui.end_row();
    };
    match kind {
        ShapeKind::Sphere { r } => row(ui, "Radius", r),
        ShapeKind::Cuboid { size } => {
            row(ui, "Size x", &mut size[0]);
            row(ui, "Size y", &mut size[1]);
            row(ui, "Size z", &mut size[2]);
        }
        ShapeKind::Cylinder { r, h } | ShapeKind::Cone { r, h } => {
            row(ui, "Radius", r);
            row(ui, "Height", h);
        }
        ShapeKind::ConeFrustum { r_bottom, r_top, h } => {
            row(ui, "Bottom radius", r_bottom);
            row(ui, "Top radius", r_top);
            row(ui, "Height", h);
        }
        ShapeKind::Pyramid { w, d, h } => {
            row(ui, "Base width (x)", w);
            row(ui, "Base depth (y)", d);
            row(ui, "Height", h);
        }
        ShapeKind::TruncatedPyramid {
            w_bottom,
            d_bottom,
            w_top,
            d_top,
            h,
        } => {
            row(ui, "Bottom width (x)", w_bottom);
            row(ui, "Bottom depth (y)", d_bottom);
            row(ui, "Top width (x)", w_top);
            row(ui, "Top depth (y)", d_top);
            row(ui, "Height", h);
        }
        ShapeKind::Torus { major, minor } => {
            row(ui, "Ring radius", major);
            row(ui, "Tube radius", minor);
        }
        ShapeKind::Ellipsoid { radii } => {
            row(ui, "Radius x", &mut radii[0]);
            row(ui, "Radius y", &mut radii[1]);
            row(ui, "Radius z", &mut radii[2]);
        }
    }
}

/// Name, size and CT values of the body and the background.
fn body_grid(ui: &mut egui::Ui, body: &mut BodyBox, background_hu: &mut f32) {
    egui::Grid::new("phantom_geo_body_grid")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            ui.label("Name");
            ui.add(egui::TextEdit::singleline(&mut body.name).desired_width(200.0));
            ui.end_row();
            ui.label("Size");
            ui.horizontal(|ui| {
                for (axis, v) in ["x", "y", "z"].iter().zip(body.size_mm.iter_mut()) {
                    ui.label(*axis);
                    ui.add(mm(v, 1.0..=1000.0));
                }
            })
            .response
            .on_hover_text("Centred on patient (0, 0, 0)");
            ui.end_row();
            ui.label("CT value");
            ui.add(
                egui::DragValue::new(&mut body.hu)
                    .range(-1024.0..=3071.0)
                    .speed(1.0)
                    .suffix(" HU"),
            );
            ui.end_row();
            ui.label("Colour");
            ui.color_edit_button_srgb(&mut body.color);
            ui.end_row();
            ui.label("Background");
            ui.add(
                egui::DragValue::new(background_hu)
                    .range(-1024.0..=3071.0)
                    .speed(1.0)
                    .suffix(" HU"),
            )
            .on_hover_text("Outside the body");
            ui.end_row();
        });
}

/// *Window*: from the materials, or fixed.
fn window_row(ui: &mut egui::Ui, g: &mut GeometricPhantom) {
    ui.horizontal(|ui| {
        ui.label("Window");
        let mut auto = g.window.is_none();
        if ui
            .checkbox(&mut auto, "from the materials")
            .on_hover_text(
                "Centred on the CT values of the body and the shapes, 20 % plus \
                 100 HU wider than their range (virtual-ct's rule)",
            )
            .changed()
        {
            g.window = if auto {
                None
            } else {
                let (c, w) = g.window();
                Some([c, w])
            };
        }
        match &mut g.window {
            Some([c, w]) => {
                ui.add(egui::DragValue::new(c).speed(1.0).prefix("C "));
                ui.add(
                    egui::DragValue::new(w)
                        .range(1.0..=10_000.0)
                        .speed(1.0)
                        .prefix("W "),
                );
            }
            None => {
                let (c, w) = g.window();
                ui.weak(format!("C {c:.0} W {w:.0}"));
            }
        }
    });
}
