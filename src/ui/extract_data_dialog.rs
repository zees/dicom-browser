use egui::{ScrollArea, TextEdit};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Persisted types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectedTag {
    pub tag: String,  // "(GGGG,EEEE)"
    pub name: String, // human-readable keyword
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractPreset {
    pub name: String,
    pub tags: Vec<SelectedTag>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExtractPresets {
    pub presets: Vec<ExtractPreset>,
}

impl ExtractPresets {
    fn path() -> std::path::PathBuf {
        crate::config::config_dir().join("extract_presets.json")
    }

    pub fn load_or_default() -> Self {
        let path = Self::path();
        if path.exists() {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, s);
        }
    }
}

// ---------------------------------------------------------------------------
// Dialog scope and action
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum ExtractionScope {
    Study { pi: usize, si: usize },
    Series { pi: usize, si: usize, ri: usize },
}

pub enum ExtractDialogAction {
    Extract {
        scope: ExtractionScope,
        tags: Vec<SelectedTag>,
        context_label: String,
    },
}

// ---------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ExtractDataDialog {
    pub open: bool,
    context_label: String,
    selected_tags: Vec<SelectedTag>,
    search_query: String,
    search_results: Vec<(String, String, String)>, // (name, tag, vr)
    presets: ExtractPresets,
    preset_name_input: String,
    scope: Option<ExtractionScope>,
}

impl ExtractDataDialog {
    pub fn open(&mut self, scope: ExtractionScope, context_label: String) {
        self.open = true;
        self.context_label = context_label;
        self.scope = Some(scope);
        self.search_query.clear();
        self.search_results.clear();
        self.presets = ExtractPresets::load_or_default();
    }

    fn update_search(&mut self) {
        let q = self.search_query.trim();
        if q.len() < 2 {
            self.search_results.clear();
            return;
        }
        let q_upper = q.to_uppercase();
        let q_lower = q.to_lowercase();
        let lookup = crate::dicom_attribute_lookup::global_lookup();
        let mut results: Vec<(String, String, String)> = lookup
            .entries
            .iter()
            .filter(|(tag, (name, _))| {
                tag.contains(&*q_upper) || name.to_lowercase().contains(&*q_lower)
            })
            .map(|(tag, (name, vr))| (name.clone(), tag.clone(), vr.clone()))
            .collect();
        results.sort_by(|a, b| a.0.cmp(&b.0));
        results.truncate(100);
        self.search_results = results;
    }

    /// Show the dialog. Returns an action when the user clicks Extract.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<ExtractDialogAction> {
        if !self.open {
            return None;
        }

        let mut open = self.open;
        let mut action = None;
        // Close signals from inside the closure cannot write to `open` while it
        // is borrowed by `.open(&mut open)`, so we use a Cell.
        let close_flag = std::cell::Cell::new(false);

        let title = format!("Extract Data – {}", self.context_label);
        egui::Window::new(title)
            .id(egui::Id::new("extract_data_dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([720.0, 560.0])
            .show(ctx, |ui| {
                // ── Two-column tag area ─────────────────────────────────────
                ui.columns(2, |cols| {
                    // Left: search
                    let ui = &mut cols[0];
                    ui.strong("Search DICOM Tags");
                    ui.add_space(4.0);
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.search_query)
                            .hint_text("e.g. PatientName  or  0010")
                            .desired_width(f32::INFINITY),
                    );
                    if resp.changed() {
                        self.update_search();
                    }
                    ui.add_space(4.0);
                    ScrollArea::vertical()
                        .id_salt("extract_search_scroll")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            if self.search_results.is_empty()
                                && self.search_query.trim().len() >= 2
                            {
                                ui.label("No results.");
                                return;
                            }
                            for (name, tag, vr) in self.search_results.clone() {
                                let already = self.selected_tags.iter().any(|t| t.tag == tag);
                                ui.horizontal(|ui| {
                                    if already {
                                        ui.label("✓");
                                    } else if ui.small_button("+").clicked() {
                                        self.selected_tags
                                            .push(SelectedTag { tag, name: name.clone() });
                                    }
                                    ui.label(&name)
                                        .on_hover_text(format!("{vr}"));
                                });
                            }
                        });

                    // Right: selected tags
                    let ui = &mut cols[1];
                    ui.strong(format!("Selected Tags ({})", self.selected_tags.len()));
                    ui.add_space(4.0);
                    let mut remove_idx = None;
                    ScrollArea::vertical()
                        .id_salt("extract_selected_scroll")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            for (i, sel) in self.selected_tags.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    if ui.small_button("×").clicked() {
                                        remove_idx = Some(i);
                                    }
                                    ui.label(&sel.name);
                                    ui.weak(&sel.tag);
                                });
                            }
                        });
                    if let Some(i) = remove_idx {
                        self.selected_tags.remove(i);
                    }
                });

                ui.separator();

                // ── Preset management ───────────────────────────────────────
                ui.strong("Presets");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.preset_name_input)
                            .hint_text("preset name")
                            .desired_width(140.0),
                    );
                    if ui.button("Save").on_hover_text("Save current tags as a preset").clicked()
                        && !self.preset_name_input.trim().is_empty()
                    {
                        let name = self.preset_name_input.trim().to_owned();
                        let tags = self.selected_tags.clone();
                        if let Some(existing) =
                            self.presets.presets.iter_mut().find(|p| p.name == name)
                        {
                            existing.tags = tags;
                        } else {
                            self.presets.presets.push(ExtractPreset { name, tags });
                        }
                        self.presets.save();
                        self.preset_name_input.clear();
                    }
                });

                if !self.presets.presets.is_empty() {
                    ui.add_space(4.0);
                    let mut delete_idx = None;
                    ui.horizontal_wrapped(|ui| {
                        for (i, preset) in self.presets.presets.iter().enumerate() {
                            if ui
                                .button(&preset.name)
                                .on_hover_text("Click to load this preset")
                                .clicked()
                            {
                                self.selected_tags = preset.tags.clone();
                            }
                            if ui
                                .small_button("×")
                                .on_hover_text("Delete this preset")
                                .clicked()
                            {
                                delete_idx = Some(i);
                            }
                        }
                    });
                    if let Some(i) = delete_idx {
                        self.presets.presets.remove(i);
                        self.presets.save();
                    }
                }

                ui.separator();

                // ── Action buttons ──────────────────────────────────────────
                ui.horizontal(|ui| {
                    let can_extract =
                        !self.selected_tags.is_empty() && self.scope.is_some();
                    if ui
                        .add_enabled(can_extract, egui::Button::new("Extract"))
                        .on_disabled_hover_text("Add at least one tag to extract")
                        .clicked()
                    {
                        if let Some(scope) = self.scope.clone() {
                            action = Some(ExtractDialogAction::Extract {
                                scope,
                                tags: self.selected_tags.clone(),
                                context_label: self.context_label.clone(),
                            });
                            // Dialog stays open so the user can adjust tags and re-extract.
                        }
                    }
                    if ui.button("Close").clicked() {
                        close_flag.set(true);
                    }
                });
            });

        if close_flag.get() {
            open = false;
        }
        self.open = open;
        action
    }
}
