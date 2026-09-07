use egui::{Color32, RichText, Ui};
use egui_extras::{Column, TableBuilder};

use crate::backend::{DicomAttribute, Patient};
use crate::model::RtBundleState;
use crate::ui::series_overview::SeriesOverviewPanel;
use crate::ui::tree_view::{SelectionLevel, TreeAction, TreeSelection};

const TAG_MAX_CHARS: usize = 28;
const NAME_MAX_CHARS: usize = 48;
const VALUE_MAX_CHARS: usize = 80;

const SEARCH_HIT_COLOR: Color32 = Color32::from_rgb(255, 180, 0);

/// Which tab the Structure View panel shows. One variant = one tab in the
/// panel's tab strip; this is the extension point for adding new structural
/// representations.
///
/// See `src/ui/doc/three-panel-architecture.md` for the full design.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum StructureViewContent {
    /// DICOM Query/Retrieve attributes for the selected tree node, plus C-FIND search.
    #[default]
    QueryAttributes,
    /// RT treatment bundle overview (RT Plan + RT Struct + RT Dose groupings).
    RtBundles,
    /// Thumbnail overview of every series of a patient, newest first.
    SeriesOverview,
}

/// Context passed from the app for the Query Attributes content type.
pub struct QueryAttributesSearch<'a> {
    /// Whether the search panel should be shown at all.
    pub active: bool,
    /// One-shot request to focus the text field; cleared once honoured.
    pub focus_request: &'a mut bool,
    /// Set when the user presses Esc in an empty field, asking the caller to
    /// close the search panel (and clear any highlights).
    pub close_request: &'a mut bool,
    /// Editable search text buffer.
    pub text: &'a mut String,
    /// True while background C-FIND queries are in flight.
    pub running: bool,
    /// Number of C-FIND queries still outstanding.
    pub pending: usize,
    /// Total C-FIND queries launched for this search.
    pub total: usize,
}

/// Render the body of the active Structure View tab.
///
/// Dispatches to a content-specific renderer based on `content`; the tab strip
/// above it is drawn by the caller (`app::tabs::show_structure_tab_strip`).
///
/// Returns `true` when the `QueryAttributes` tab's Search or Clear was pressed;
/// always `false` for tabs that have no such control.
///
/// The argument list is long because it is a dispatcher: each tab's context is
/// independent, and bundling them into one struct would only move the same
/// fields to the call site.
#[allow(clippy::too_many_arguments)]
pub fn show_structure_view(
    ui: &mut Ui,
    content: &StructureViewContent,
    patients: &[Patient],
    selection: &TreeSelection,
    search: &mut QueryAttributesSearch,
    rt_bundle_state: Option<&mut RtBundleState>,
    rt_bundle_textures: &mut crate::ui::series_overview::ThumbTextureCache,
    rt_bundle_actions: &mut Vec<TreeAction>,
    series_overview: &mut SeriesOverviewPanel<'_>,
) -> bool {
    match content {
        StructureViewContent::QueryAttributes => {
            show_query_attributes(ui, patients, selection, search)
        }
        StructureViewContent::RtBundles => {
            crate::ui::rt_bundle_viewer::show_rt_bundles(
                ui,
                rt_bundle_state,
                rt_bundle_textures,
                rt_bundle_actions,
            );
            false
        }
        StructureViewContent::SeriesOverview => {
            crate::ui::series_overview::show_series_overview(ui, series_overview);
            false
        }
    }
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> (String, bool) {
    let mut it = text.chars();
    let preview: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() {
        (format!("{preview}..."), true)
    } else {
        (preview, false)
    }
}

fn show_query_attributes(
    ui: &mut Ui,
    patients: &[Patient],
    selection: &TreeSelection,
    search: &mut QueryAttributesSearch,
) -> bool {
    let mut search_triggered = false;

    let level = selection.level();

    if level == SelectionLevel::None {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Nothing selected")
                    .italics()
                    .color(Color32::GRAY),
            );
        });
        return false;
    }

    let pi = selection.patient_idx.unwrap();
    let patient = &patients[pi];

    // Build sections to display (accumulated top-down)
    let mut sections_raw: Vec<(&str, &Vec<DicomAttribute>)> =
        vec![("Patient Level", &patient.attributes)];
    if let Some(si) = selection.study_idx {
        let study = &patient.studies[si];
        sections_raw.push(("Study Level", &study.attributes));
        if let Some(ri) = selection.series_idx {
            let series = &study.series[ri];
            sections_raw.push(("Series Level", &series.attributes));
            if let Some(ii) = selection.instance_idx {
                sections_raw.push(("Instance Level", &series.instances[ii].attributes));
            }
        }
    }

    // Deduplicate: skip attributes whose tag already appeared in a higher-level section
    let mut seen_tags: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let sections: Vec<(&str, Vec<&DicomAttribute>)> = sections_raw
        .into_iter()
        .filter_map(|(title, attrs)| {
            let unique: Vec<&DicomAttribute> = attrs
                .iter()
                .filter(|a| seen_tags.insert(a.tag.as_str()))
                .collect();
            if unique.is_empty() {
                None
            } else {
                Some((title, unique))
            }
        })
        .collect();

    // Header row
    let level_str = match level {
        SelectionLevel::Patient => "Patient",
        SelectionLevel::Study => "Study",
        SelectionLevel::Series => "Series",
        SelectionLevel::Instance => "Instance",
        SelectionLevel::None => "",
    };
    ui.horizontal(|ui| {
        ui.heading("DICOM Query Attributes");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("▸ {}", level_str))
                    .small()
                    .color(Color32::from_rgb(0x18, 0x5f, 0xa5)),
            );
        });
    });

    // ── Search panel ────────────────────────────────────────────────────────
    if search.active {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("🔍 Search").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("✕ Clear").clicked() {
                    search.text.clear();
                    // Signal caller to clear marks by returning true with empty text
                    search_triggered = true;
                }
            });
        });

        ui.horizontal(|ui| {
            let search_id = ui.make_persistent_id("attr_query_search_field");
            let text_edit = egui::TextEdit::singleline(search.text)
                .id(search_id)
                .hint_text("Search attributes…")
                .desired_width(ui.available_width() - 64.0);
            let resp = ui.add(text_edit);
            if *search.focus_request {
                resp.request_focus();
                *search.focus_request = false;
            }
            if resp.has_focus() {
                // By default egui swallows Escape to surrender focus before our
                // code runs. Lock Escape to the widget (keeping the text-edit
                // arrow/tab behaviour) so we receive it and can clear/close.
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        search_id,
                        egui::EventFilter {
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            tab: false,
                            escape: true,
                        },
                    )
                });
            }
            // Esc in the field: clear the text (ready for a new term) if there is
            // any, otherwise ask the caller to close the panel.
            if resp.has_focus()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                if search.text.is_empty() {
                    *search.close_request = true;
                } else {
                    search.text.clear();
                    resp.request_focus();
                    // Clear stale highlights via the empty-text path.
                    search_triggered = true;
                }
            }
            let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Search").clicked() || enter_pressed) && !search.text.is_empty() {
                search_triggered = true;
            }
        });

        ui.label(
            RichText::new("Enter to search · F3 / Shift+F3 to step matches")
                .small()
                .color(Color32::from_gray(140)),
        );

        if search.running {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                if search.total > 0 {
                    let done = search.total.saturating_sub(search.pending);
                    ui.label(
                        RichText::new(format!("Querying… {}/{}", done, search.total))
                            .small()
                            .color(Color32::from_gray(160)),
                    );
                } else {
                    ui.label(
                        RichText::new("Searching…")
                            .small()
                            .color(Color32::from_gray(160)),
                    );
                }
                ui.ctx().request_repaint();
            });
        }

        ui.add_space(2.0);
    }

    ui.separator();

    // Pre-compute the needle for highlighting (lowercase).
    let needle = if search.active && !search.text.is_empty() {
        search.text.to_lowercase()
    } else {
        String::new()
    };

    // One ScrollArea wrapping all sections. Horizontal scrolling is enabled
    // too: when the panel is narrower than the table's minimum column widths,
    // the panel's clip rect would otherwise silently cut off the Name/Value
    // columns with no way to reach them.
    egui::ScrollArea::both()
        .id_salt("structure_view_scroll")
        .show(ui, |ui| {
            for (section_title, attrs) in &sections {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(*section_title)
                        .strong()
                        .color(Color32::from_rgb(0x18, 0x5f, 0xa5)),
                );
                ui.separator();

                // TableBuilder with scroll disabled so the outer ScrollArea drives scrolling
                TableBuilder::new(ui)
                    .id_salt(format!("tbl_{}", section_title))
                    .striped(true)
                    .resizable(true)
                    .vscroll(false) // outer ScrollArea handles scrolling
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(110.0).at_least(80.0)) // Tag
                    .column(Column::initial(180.0).at_least(120.0)) // Name
                    .column(Column::remainder().at_least(80.0)) // Value
                    .header(22.0, |mut h: egui_extras::TableRow<'_, '_>| {
                        h.col(|ui| {
                            ui.strong("Tag");
                        });
                        h.col(|ui| {
                            ui.strong("Name");
                        });
                        h.col(|ui| {
                            ui.strong("Value");
                        });
                    })
                    .body(|mut body: egui_extras::TableBody<'_>| {
                        for attr in attrs.iter().copied() {
                            let is_hit = !needle.is_empty()
                                && (attr.tag.to_lowercase().contains(&needle)
                                    || attr.name.to_lowercase().contains(&needle)
                                    || attr.value.to_lowercase().contains(&needle));

                            body.row(20.0, |mut row: egui_extras::TableRow<'_, '_>| {
                                row.col(|ui| {
                                    ui.horizontal(|ui| {
                                        if is_hit {
                                            ui.label(
                                                RichText::new("●")
                                                    .color(SEARCH_HIT_COLOR)
                                                    .monospace()
                                                    .small(),
                                            );
                                        }
                                        let (tag_display, tag_truncated) =
                                            truncate_with_ellipsis(&attr.tag, TAG_MAX_CHARS);
                                        let resp = ui.label(
                                            RichText::new(&tag_display).monospace().small().color(
                                                if is_hit {
                                                    SEARCH_HIT_COLOR
                                                } else {
                                                    Color32::from_rgb(0x88, 0x78, 0x00)
                                                },
                                            ),
                                        );
                                        if tag_truncated {
                                            resp.on_hover_text(&attr.tag);
                                        }
                                    });
                                });
                                row.col(|ui| {
                                    let (name_display, name_truncated) =
                                        truncate_with_ellipsis(&attr.name, NAME_MAX_CHARS);
                                    let text = if is_hit {
                                        RichText::new(&name_display).color(SEARCH_HIT_COLOR)
                                    } else {
                                        RichText::new(&name_display)
                                    };
                                    let resp = ui.label(text);
                                    if name_truncated {
                                        resp.on_hover_text(&attr.name);
                                    }
                                });
                                row.col(|ui| {
                                    let (value_display, value_truncated) =
                                        truncate_with_ellipsis(&attr.value, VALUE_MAX_CHARS);
                                    let text = if is_hit {
                                        RichText::new(&value_display)
                                            .monospace()
                                            .small()
                                            .color(SEARCH_HIT_COLOR)
                                    } else {
                                        RichText::new(&value_display).monospace().small()
                                    };
                                    let resp = ui.label(text);
                                    if value_truncated {
                                        resp.on_hover_text(&attr.value);
                                    }
                                });
                            });
                        }
                    });

                ui.add_space(8.0);
            }
        });

    search_triggered
}
