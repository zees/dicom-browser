//! The Viewer's outer tab level: one tab per patient whose objects are open,
//! plus a trailing "Misc." tab for everything that belongs to no single patient
//! (a diff across two patients, the FHIR notifications view, a delete set
//! spanning patients).
//!
//! The grouping is a *display-time partition*: `instance_tabs` stays flat, so a
//! group carries the (this-frame) indices of its tabs rather than the tabs
//! themselves.

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, FontId, Pos2, Rect, Sense, Vec2};

use crate::app::types::{PatientTag, TabContent, ViewerTab};
use crate::ui::mpr_viewer::format_dicom_date;
use crate::ui::tab_strip::{
    CLOSE_SIZE, Orientation, PAD_LEFT, PAD_RIGHT, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH,
    TEXT_CLOSE_GAP, TabPalette, draw_baseline, paint_tab_shape, tab_palette,
};
use crate::ui::tree_view::format_person_name;

pub(in crate::app) enum PatientTabAction {
    /// Show this group (index into the derived group list).
    Select(usize),
    /// Close every viewer tab of this group.
    CloseGroup(usize),
    /// Export this patient's viewer tabs as a self-contained `.dwz` archive.
    /// Never raised for the "Misc." group, which is not one patient.
    ExportGroup(usize),
    /// Hide the whole Viewer area (the old "Viewer" title tab's ✕).
    HideViewer,
}

/// One patient tab: the demographics to render plus the `instance_tabs` indices
/// filed under it, in tab order.
pub(in crate::app) struct ViewerGroup {
    /// `None` for the trailing "Misc." group.
    pub tag: Option<PatientTag>,
    pub tabs: Vec<usize>,
}

impl ViewerGroup {
    /// Stable identity of this group — `None` for "Misc.". Used to remember the
    /// last-active tab per patient across frames, where the group's *position*
    /// in the list is not stable (groups appear and disappear with their tabs).
    pub fn key(&self) -> Option<(String, String)> {
        self.tag
            .as_ref()
            .map(|t| (t.id.trim().to_owned(), t.name.trim().to_owned()))
    }

    /// Tab-strip label: the patient's name, falling back to the ID.
    pub fn label(&self) -> String {
        let Some(tag) = &self.tag else {
            return "Misc.".to_owned();
        };
        let name = format_person_name(&tag.name);
        if !name.is_empty() {
            return name;
        }
        if !tag.id.trim().is_empty() {
            return tag.id.trim().to_owned();
        }
        "(unknown patient)".to_owned()
    }

    /// Hover text: the identifying attributes that don't fit on the tab.
    pub fn hover_text(&self) -> String {
        let Some(tag) = &self.tag else {
            return "Objects from mixed or unknown patients".to_owned();
        };
        let mut lines = Vec::new();
        if !tag.id.trim().is_empty() {
            lines.push(format!("ID: {}", tag.id.trim()));
        }
        if !tag.birth_date.trim().is_empty() {
            lines.push(format!("DOB: {}", format_dicom_date(&tag.birth_date)));
        }
        if !tag.sex.trim().is_empty() {
            lines.push(format!("Sex: {}", tag.sex.trim()));
        }
        if lines.is_empty() {
            "No patient identification".to_owned()
        } else {
            lines.join("\n")
        }
    }
}

/// Partition the open viewer tabs into patient groups, in order of first
/// appearance, with the "Misc." group (if any) last.
///
/// Within a group, a `PatientOverview` tab is always sorted to the front —
/// plan-39's "always the leftmost tab for this patient" — everything else
/// keeps insertion order. This is purely a display-time reorder of the
/// group's index list: `tabs` itself is untouched, so every `tab_idx` a
/// background worker is holding stays valid.
pub(in crate::app) fn derive_groups(tabs: &[ViewerTab]) -> Vec<ViewerGroup> {
    let mut groups: Vec<ViewerGroup> = Vec::new();
    let mut misc: Vec<usize> = Vec::new();

    for (i, tab) in tabs.iter().enumerate() {
        match tab.group.patient() {
            Some(tag) => {
                match groups
                    .iter_mut()
                    .find(|g| g.tag.as_ref().is_some_and(|t| t.key() == tag.key()))
                {
                    Some(g) => g.tabs.push(i),
                    None => groups.push(ViewerGroup {
                        tag: Some(tag.clone()),
                        tabs: vec![i],
                    }),
                }
            }
            None => misc.push(i),
        }
    }

    if !misc.is_empty() {
        groups.push(ViewerGroup {
            tag: None,
            tabs: misc,
        });
    }
    for group in &mut groups {
        group
            .tabs
            .sort_by_key(|&i| !matches!(tabs[i].content, TabContent::PatientOverview { .. }));
    }
    groups
}

/// Draw the patient tab strip. Actions are returned for the caller to apply
/// after the strip has been drawn (deferred-mutation convention).
pub(in crate::app) fn show_patient_tab_strip(
    ui: &mut egui::Ui,
    groups: &[ViewerGroup],
    active: usize,
) -> Vec<PatientTabAction> {
    let mut actions = Vec::new();
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        // The hide button sits at the right edge; the tabs scroll in what's left.
        let hide_w = TAB_HEIGHT + 2.0;
        let strip_w = (ui.available_width() - hide_w).max(0.0);
        egui::ScrollArea::horizontal()
            .id_salt("patient_tab_scroll")
            .max_width(strip_w)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (i, group) in groups.iter().enumerate() {
                        let rect = draw_one_patient_tab(
                            ui,
                            i,
                            group,
                            i == active,
                            &pal,
                            &font,
                            &mut actions,
                        );
                        if i == active {
                            active_rect = Some(rect);
                        }
                    }
                });
            });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            draw_hide_button(ui, &pal, &mut actions);
        });
    });

    // The line along the content-facing edge, broken where the active tab merges
    // into the view.
    draw_baseline(ui, Orientation::Horizontal, active_rect, pal.border);
    actions
}

fn draw_one_patient_tab(
    ui: &mut egui::Ui,
    i: usize,
    group: &ViewerGroup,
    is_active: bool,
    pal: &TabPalette,
    font: &FontId,
    actions: &mut Vec<PatientTabAction>,
) -> Rect {
    let label = group.label();

    // ---- size + allocate ----
    let natural = ui
        .painter()
        .layout_no_wrap(label.clone(), font.clone(), pal.text_active)
        .size()
        .x;
    let w = PAD_LEFT + natural + TEXT_CLOSE_GAP + CLOSE_SIZE + PAD_RIGHT;
    let size = Vec2::new(w.clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH), TAB_HEIGHT);
    let (rect, body_resp) = ui.allocate_exact_size(size, Sense::click());

    // Close-button hit area. Registered after the body so it wins the click
    // where the two overlap.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD_RIGHT - CLOSE_SIZE / 2.0, rect.center().y),
        Vec2::splat(CLOSE_SIZE),
    );
    let close_resp = ui.interact(
        close_rect,
        ui.scope_id().with("patient_tab_close").with(i),
        Sense::click(),
    );

    let hovered = body_resp.hovered() && !close_resp.hovered();
    paint_tab_shape(ui, rect, Orientation::Horizontal, is_active, hovered, pal);

    // Label, elided with an ellipsis when it does not fit.
    let content_left = rect.left() + PAD_LEFT;
    let text_right = close_rect.left() - TEXT_CLOSE_GAP;
    let text_w = (text_right - content_left).max(0.0);
    let text_color = if is_active {
        pal.text_active
    } else {
        pal.text_inactive
    };
    let mut job = LayoutJob::single_section(label, TextFormat::simple(font.clone(), text_color));
    job.wrap = TextWrapping::truncate_at_width(text_w);
    let galley = ui.painter().layout_job(job);
    let text_pos = Pos2::new(content_left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, text_color);

    // Close glyph.
    if close_resp.hovered() {
        ui.painter()
            .rect_filled(close_rect.shrink(1.5), 3.0, pal.close_hover_bg);
    }
    let close_col = if close_resp.hovered() {
        pal.close_hover_fg
    } else {
        pal.close_idle
    };
    ui.painter().text(
        close_rect.center(),
        Align2::CENTER_CENTER,
        "✕",
        FontId::proportional(11.0),
        close_col,
    );
    let close_tip = if group.tag.is_some() {
        "Close all tabs of this patient"
    } else {
        "Close all Misc. tabs"
    };
    if close_resp.on_hover_text(close_tip).clicked() {
        actions.push(PatientTabAction::CloseGroup(i));
    }

    let body_resp = body_resp.on_hover_text(group.hover_text());
    if body_resp.clicked() {
        actions.push(PatientTabAction::Select(i));
    }
    let is_patient = group.tag.is_some();
    body_resp.context_menu(|ui| {
        if ui.button(close_tip).clicked() {
            actions.push(PatientTabAction::CloseGroup(i));
            ui.close();
        }
        // Only a real patient is an export scope; "Misc." spans patients.
        if is_patient {
            ui.separator();
            if ui
                .button("Export this Patient (.dwz)...")
                .on_hover_text(
                    "Bundle this patient's tabs with every DICOM file they need, so they \
                     re-open without the original archives.",
                )
                .clicked()
            {
                actions.push(PatientTabAction::ExportGroup(i));
                ui.close();
            }
        }
    });

    rect
}

/// The trailing ✕ that hides the Viewer area — what the old "Viewer" title tab's
/// close button did, kept where the user expects it.
fn draw_hide_button(ui: &mut egui::Ui, pal: &TabPalette, actions: &mut Vec<PatientTabAction>) {
    let size = Vec2::splat(CLOSE_SIZE + 4.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect.shrink(1.5), 3.0, pal.close_hover_bg);
    }
    let col = if resp.hovered() {
        pal.close_hover_fg
    } else {
        pal.close_idle
    };
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "✕",
        FontId::proportional(11.0),
        col,
    );
    if resp.on_hover_text("Hide Viewer").clicked() {
        actions.push(PatientTabAction::HideViewer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::types::{TabContent, TabGroup, TabId};

    fn tab(group: TabGroup) -> ViewerTab {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        ViewerTab {
            id: TabId::for_test(NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
            label: String::new(),
            detail: None,
            origin_address: String::new(),
            group,
            source_changed: false,
            load_error: None,
            content: TabContent::FhirNotifications {
                viewer: Box::new(
                    crate::ui::fhir_notifications_view::FhirNotificationsView::default(),
                ),
            },
        }
    }

    fn patient(id: &str, name: &str) -> TabGroup {
        TabGroup::of(PatientTag {
            id: id.to_owned(),
            name: name.to_owned(),
            birth_date: String::new(),
            sex: String::new(),
        })
    }

    #[test]
    fn groups_follow_first_appearance_with_misc_last() {
        let tabs = vec![
            tab(patient("P1", "DOE^JANE")),
            tab(TabGroup::Misc),
            tab(patient("P2", "ROE^RICHARD")),
            tab(patient("P1", "DOE^JANE")),
            tab(TabGroup::Unresolved),
        ];
        let groups = derive_groups(&tabs);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].tabs, vec![0, 3]);
        assert_eq!(groups[1].tabs, vec![2]);
        // Misc. is last and holds both the deliberate and the unresolved tab.
        assert!(groups[2].tag.is_none());
        assert_eq!(groups[2].tabs, vec![1, 4]);
    }

    #[test]
    fn no_misc_group_without_misc_tabs() {
        let tabs = vec![tab(patient("P1", "DOE^JANE"))];
        let groups = derive_groups(&tabs);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].tag.is_some());
        assert!(derive_groups(&[]).is_empty());
    }

    /// Grouping identity is PatientID *and* name: a differing name is a
    /// different patient tab even under the same ID.
    #[test]
    fn identity_is_id_and_name() {
        let tabs = vec![
            tab(patient("P1", "DOE^JANE")),
            tab(patient("P1", " DOE^JANE ")),
            tab(patient("P1", "DOE^JANET")),
        ];
        let groups = derive_groups(&tabs);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].tabs, vec![0, 1]);
        assert_eq!(groups[1].tabs, vec![2]);
    }

    #[test]
    fn labels_fall_back_from_name_to_id() {
        let named = ViewerGroup {
            tag: Some(PatientTag {
                id: "P1".to_owned(),
                name: "DOE^JANE".to_owned(),
                birth_date: "19850312".to_owned(),
                sex: "F".to_owned(),
            }),
            tabs: vec![0],
        };
        assert_eq!(named.label(), "DOE, JANE");
        assert_eq!(named.hover_text(), "ID: P1\nDOB: 12.03.1985\nSex: F");

        let id_only = ViewerGroup {
            tag: Some(PatientTag {
                id: "P2".to_owned(),
                ..Default::default()
            }),
            tabs: vec![1],
        };
        assert_eq!(id_only.label(), "P2");

        let anonymous = ViewerGroup {
            tag: Some(PatientTag::default()),
            tabs: vec![2],
        };
        assert_eq!(anonymous.label(), "(unknown patient)");
        assert_eq!(anonymous.hover_text(), "No patient identification");

        let misc = ViewerGroup {
            tag: None,
            tabs: vec![3],
        };
        assert_eq!(misc.label(), "Misc.");
    }
}
