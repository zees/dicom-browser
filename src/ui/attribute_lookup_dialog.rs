use egui::{Grid, ScrollArea, TextEdit};

use crate::dicom_attribute_lookup::global_lookup;

#[derive(Default)]
pub struct AttributeLookupDialog {
    pub open: bool,
    query: String,
    results: Vec<(String, String, String)>, // (name, tag, vr)
    /// Set for a dialog that fills a text field: every row gets an *Insert*
    /// button, and `show` returns the tag it picked.
    picker_id: Option<egui::Id>,
    /// Tag `"(GGGG,EEEE)"` of the row the user clicked, for *Search*.
    selected: Option<String>,
}

/// DICOM PS3.5 definitions for all standard VRs, plus context-dependent forms.
fn vr_tooltip(vr: &str) -> &'static str {
    match vr {
        "AE" => {
            "Application Entity\nUp to 16 characters identifying an Application Entity. Leading and trailing spaces are non-significant."
        }
        "AS" => {
            "Age String\n4 characters: nnnD (days), nnnW (weeks), nnnM (months), or nnnY (years). Example: 075Y."
        }
        "AT" => {
            "Attribute Tag\nOrdered pair of 16-bit unsigned integers representing a Data Element Tag. Example: (0018,00A0)."
        }
        "CS" => {
            "Code String\nUp to 16 characters from the set of uppercase letters, digits, space, and underscore."
        }
        "DA" => "Date\n8 characters YYYYMMDD. Example: 20030827.",
        "DS" => {
            "Decimal String\nUp to 16 characters representing a fixed-point or floating-point number. Example: -0.01."
        }
        "DT" => {
            "Date Time\nUp to 26 characters YYYYMMDDHHMMSS.FFFFFF&ZZXX. Trailing components may be omitted. Example: 20130408173155.0±0500."
        }
        "FL" => {
            "Floating Point Single\n4-byte (32-bit) IEEE 754 single-precision floating-point number."
        }
        "FD" => {
            "Floating Point Double\n8-byte (64-bit) IEEE 754 double-precision floating-point number."
        }
        "IS" => {
            "Integer String\nUp to 12 characters representing a base-10 integer. Example: -1234567."
        }
        "LO" => {
            "Long String\nUp to 64 characters. May not contain \\ or any control character except ESC."
        }
        "LT" => "Long Text\nUp to 10240 characters. May contain one or more paragraphs.",
        "OB" => {
            "Other Byte\nSequence of bytes (octet-stream) of even length. Encoding determined by negotiated Transfer Syntax."
        }
        "OD" => {
            "Other Double\nSequence of 64-bit (8-byte) IEEE 754 double-precision floats. Even-length byte stream."
        }
        "OF" => {
            "Other Float\nSequence of 32-bit (4-byte) IEEE 754 single-precision floats. Even-length byte stream."
        }
        "OL" => "Other Long\nSequence of 32-bit (4-byte) words. Even-length byte stream.",
        "OV" => {
            "Other 64-bit Very Long\nSequence of 64-bit (8-byte) words. Even-length byte stream."
        }
        "OW" => {
            "Other Word\nSequence of 16-bit (2-byte) words. Even-length byte stream. Encoding determined by negotiated Transfer Syntax."
        }
        "PN" => {
            "Person Name\nUp to 5 components separated by ^, each up to 64 characters. Components: family^given^middle^prefix^suffix."
        }
        "SH" => {
            "Short String\nUp to 16 characters. May not contain \\ or any control character except ESC."
        }
        "SL" => {
            "Signed Long\n4-byte (32-bit) two's complement signed integer. Range: −2147483648 to +2147483647."
        }
        "SQ" => {
            "Sequence of Items\nContains a sequence of zero or more Datasets (Items). Used for nested structured data."
        }
        "SS" => {
            "Signed Short\n2-byte (16-bit) two's complement signed integer. Range: −32768 to +32767."
        }
        "ST" => "Short Text\nUp to 1024 characters. May contain one or more paragraphs.",
        "SV" => {
            "Signed 64-bit Very Long\n8-byte (64-bit) two's complement signed integer. Range: −2⁶³ to +2⁶³−1."
        }
        "TM" => {
            "Time\nUp to 14 characters HHMMSS.FFFFFF. Trailing components may be omitted. Example: 183200.00."
        }
        "UC" => {
            "Unlimited Characters\nCharacter string of potentially unlimited length. May not contain \\ or any control character except ESC and LF/FF/CR."
        }
        "UI" => {
            "Unique Identifier (UID)\nUp to 64 characters from the set of digits 0–9 and '.'. Encodes a DICOM UID."
        }
        "UL" => "Unsigned Long\n4-byte (32-bit) unsigned integer. Range: 0 to 4294967295.",
        "UN" => {
            "Unknown\nSequence of bytes of even length with unknown encoding. Used when the VR is not known."
        }
        "UR" => {
            "Universal Resource Identifier or Locator\nCharacter string of potentially unlimited length encoding a URI or URL. Leading/trailing spaces non-significant."
        }
        "US" => "Unsigned Short\n2-byte (16-bit) unsigned integer. Range: 0 to 65535.",
        "UT" => {
            "Unlimited Text\nCharacter string of potentially unlimited length. May contain one or more paragraphs."
        }
        "UV" => "Unsigned 64-bit Very Long\n8-byte (64-bit) unsigned integer. Range: 0 to 2⁶⁴−1.",
        "US or SS" => {
            "Context-dependent\nUS (Unsigned Short) if Pixel Representation (0028,0103) is 0 (unsigned).\nSS (Signed Short) if Pixel Representation is 1 (signed)."
        }
        "OB or OW" => {
            "Context-dependent\nOB (Other Byte) or OW (Other Word) depending on context (e.g. bit depth or transfer syntax)."
        }
        "US or OW" => {
            "Context-dependent\nUS (Unsigned Short) or OW (Other Word) — typically used for LUT data."
        }
        _ => "",
    }
}

impl AttributeLookupDialog {
    /// A dialog that picks a tag for a text field. `id` keeps its window
    /// apart from the menu's dialog and from other pickers.
    pub fn picker(id: egui::Id) -> Self {
        Self {
            picker_id: Some(id),
            ..Self::default()
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.results.clear();
        self.selected = None;
    }

    fn update_results(&mut self) {
        let q = self.query.trim();
        if q.len() < 3 {
            self.results.clear();
            self.selected = None;
            return;
        }
        // Tag strings are uppercase "(GGGG,EEEE)"; names are mixed case.
        let q_upper = q.to_uppercase();
        let q_lower = q.to_lowercase();
        let lookup = global_lookup();
        let mut matches: Vec<(String, String, String)> = lookup
            .entries
            .iter()
            .filter(|(tag, (name, _))| {
                tag.contains(&*q_upper) || name.to_lowercase().contains(&*q_lower)
            })
            .map(|(tag, (name, vr))| (name.clone(), tag.clone(), vr.clone()))
            .collect();
        matches.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some(sel) = &self.selected
            && !matches.iter().any(|(_, tag, _)| tag == sel)
        {
            self.selected = None;
        }
        self.results = matches;
    }

    /// Draws the dialog. In picker mode, returns the tag `"(GGGG,EEEE)"` whose
    /// *Insert* button was clicked this frame; the dialog stays open so a
    /// sequence path can be built one tag at a time.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<String> {
        if !self.open {
            return None;
        }
        let picker = self.picker_id.is_some();
        let mut picked = None;
        let mut clicked_tag: Option<String> = None;
        let mut open = self.open;
        egui::Window::new("Lookup DICOM Attribute")
            .id(self
                .picker_id
                .unwrap_or_else(|| egui::Id::unique("attribute_lookup_dialog")))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 420.0])
            .show(ctx, |ui| {
                ui.label("Search by name or tag fragment (min. 3 characters):");
                if picker {
                    ui.label(
                        egui::RichText::new("Insert puts the tag at the text cursor.")
                            .weak()
                            .small(),
                    );
                }
                ui.add_space(4.0);
                let response = ui.add(
                    TextEdit::singleline(&mut self.query)
                        .hint_text("e.g. Patient  or  0010  or  (0010,0010)")
                        .desired_width(f32::INFINITY),
                );
                if response.changed() {
                    self.update_results();
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                if self.results.is_empty() {
                    if self.query.trim().len() >= 3 {
                        ui.label("No attributes found.");
                    }
                } else {
                    ui.horizontal(|ui| {
                        ui.label(format!("{} attribute(s) found:", self.results.len()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let search = ui
                                .add_enabled(self.selected.is_some(), egui::Button::new("Search"))
                                .on_hover_text(
                                    "Search the DICOM Standard for the selected attribute",
                                )
                                .on_disabled_hover_text("Select an attribute in the list first");
                            if search.clicked()
                                && let Some(tag) = &self.selected
                            {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
                                    "https://dicom.nema.org/search/?q=%22{tag}%22"
                                )));
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        Grid::new("lookup_results")
                            .num_columns(if picker { 4 } else { 3 })
                            .spacing([16.0, 4.0])
                            .striped(true)
                            .show(ui, |ui| {
                                ui.strong("Name");
                                ui.strong("Tag");
                                ui.strong("VR");
                                if picker {
                                    ui.label("");
                                }
                                ui.end_row();
                                for (name, tag, vr) in &self.results {
                                    let is_selected = self.selected.as_deref() == Some(tag);
                                    if ui.selectable_label(is_selected, name).clicked() {
                                        clicked_tag = Some(tag.clone());
                                    }
                                    ui.label(egui::RichText::new(tag).monospace());
                                    let tooltip = vr_tooltip(vr);
                                    let vr_label = ui.label(egui::RichText::new(vr).monospace());
                                    if !tooltip.is_empty() {
                                        vr_label.on_hover_text(tooltip);
                                    }
                                    if picker
                                        && ui
                                            .small_button("Insert")
                                            .on_hover_text("Insert this tag at the cursor")
                                            .clicked()
                                    {
                                        picked = Some(tag.clone());
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                }
            });
        if let Some(tag) = clicked_tag {
            self.selected = Some(tag);
        }
        self.open = open;
        picked
    }
}
