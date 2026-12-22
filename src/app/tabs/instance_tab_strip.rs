use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Vec2};

use crate::app::types::{DiffSource, SpecializedViewAction, TabContent, ViewerTab};
use crate::config::TabBarPosition;
use crate::model::extract_data::ExtractionRequest;
use crate::ui::mpr_viewer::LoadedInstanceRef;
use crate::ui::tab_strip::{
    CLOSE_SIZE, MENU_SIZE, Orientation, PAD_LEFT, PAD_RIGHT, TAB_HEIGHT, TAB_MAX_WIDTH,
    TEXT_CLOSE_GAP, TabPalette, draw_baseline, paint_kebab, paint_tab_shape, strip_frame,
    tab_palette,
};

use super::tab_content_view::show_active_tab_content;

pub(in crate::app) enum TabAction {
    ViewRegistration(usize),
    ViewStructuredReport(usize),
    /// Open the PDF preview of an attribute tab's Encapsulated PDF (plan-63).
    ViewPdf(usize),
    /// Hand the tab's Encapsulated PDF to the system PDF viewer (plan-63 §5.1).
    OpenPdfExternally(usize),
    /// Open the raw attribute tree of an SR Viewer or PDF preview tab's
    /// instance.
    ViewInstanceAttributes(usize),
    SetDiffBase(usize),
    CompareWithDiffBase(usize),
    CompareWithOpenTab {
        current_idx: usize,
        other_idx: usize,
    },
    OpenTransMove(usize),
    /// Select the tab's instance in the browser tree it came from, expanding
    /// (and loading) its study and series as needed.
    FindInTree(usize),
    /// Pick a folder and download the tab's instance into it, as the tree's
    /// "Download…" does.
    DownloadInstance(usize),
    StartExtraction {
        tab_idx: usize,
        request: ExtractionRequest,
    },
    /// A query tab asks for a run (plan-83).
    Query {
        tab_idx: usize,
        request: crate::ui::query_tab::QueryTabRequest,
    },
    /// Render a phantom into a new MPR tab (plan-58 §6.2).
    PhantomPreview(Box<crate::model::phantom::PhantomRecipe>),
    /// Render a phantom and export it as DICOM (plan-58 §7).
    PhantomExport(Box<crate::ui::phantom_tab::PhantomExportRequest>),
    /// The phantom form needs a saved recipe's structure set (plan-90 §2.2):
    /// look it up by SOP Instance UID and read it.
    PhantomFindSource { tab_idx: usize, sop_uid: String },
    /// A trace tab's request: *Open in browser*, *Save as…*, start/stop a
    /// live capture (plan-65).
    Trace {
        tab_idx: usize,
        action: crate::ui::trace_view::TraceAction,
    },
    /// A MetaImage list tab's request: open files, list again (plan-79).
    MetaImageList {
        tab_idx: usize,
        action: crate::ui::metaimage_list::MetaImageListAction,
    },
    /// *Add label map…* on the MetaImage MPR tab at this index (plan-79 §6).
    AddMetaImageLabelMap(usize),
    /// *Convert to DICOM…* on the MetaImage MPR tab at this index (§7.3).
    ConvertMetaImage(usize),
    StartDelete {
        tab_idx: usize,
        request: crate::ui::delete_tab::ConfirmedDelete,
    },
    StartAnonymize {
        tab_idx: usize,
        request: Box<crate::ui::anonymize_tab::AnonymizeRequest>,
    },
    /// A *Select instances* tab hands its checked set on (plan-67 §4.4).
    Selection {
        tab_idx: usize,
        request: crate::ui::selection_tab::SelectionRequest,
    },
    /// An MPR viewer hands its defacing geometry over (plan-57 §6): to the
    /// anonymize tab `target`, or — without one — to a new anonymize tab on
    /// its study.
    DefaceSpec {
        tab_idx: usize,
        target: Option<crate::app::TabId>,
        spec: Box<crate::model::deface::DefaceSpec>,
    },
    /// An MPR viewer's *Confirm: no face* for the Strict preset: frame
    /// `for_uid` of the anonymize tab `target` shows no face.
    DefaceNoFace {
        tab_idx: usize,
        target: crate::app::TabId,
        for_uid: String,
    },
    /// A *Modify / Anonymize* tab asks for a preview, a reference check or a
    /// wider scope (plan-56).
    ModifyTool {
        tab_idx: usize,
        request: Box<crate::ui::anonymize_tab::TabRequest>,
    },
    /// Open an attribute-viewer tab for an instance identified by its UIDs.
    /// Emitted when the user clicks "View" in the MPR sidebar's Loaded Instances
    /// section; `tab_idx` is the viewer it was clicked in, whose patient the new
    /// tab is filed under.
    OpenInstanceByUid {
        tab_idx: usize,
        inst: LoadedInstanceRef,
    },
    /// Open the MLC viewer for the RT Plan shown in the attribute tab
    /// `tab_idx`. `beam_number` preselects a beam by Beam Number (300A,00C0)
    /// when the request came from a double-clicked beam row; `None` (the tab
    /// menu's "View MLC Leaves") leaves the viewer on its first beam.
    ViewMlcLeaves {
        tab_idx: usize,
        beam_number: Option<i32>,
    },
    ViewDoseReferences(usize),
    /// Apply a new RT Dose selection (indices into the viewer's
    /// `RtDoseSelection::available`) for the MPR tab at `tab_idx`.
    ApplyRtDoseSelection {
        tab_idx: usize,
        indices: Vec<usize>,
    },
    /// Load the background image set the Images pane selected on the MPR tab
    /// at `tab_idx` (plan-52).
    LoadBaseImageSet {
        tab_idx: usize,
        study_uid: String,
        series_uid: String,
    },
    /// Load the plan-referenced RT Images the MLC pane of the MPR tab at
    /// `tab_idx` asked for (plan-53).
    LoadRtImages {
        tab_idx: usize,
        images: Vec<crate::model::BundleRtImage>,
    },
    /// An inline action from the combined Patient Overview tab's panel (Stop /
    /// Resume thumbnails, Rescan, select a series not yet in the tree).
    PatientOverview {
        tab_idx: usize,
        action: crate::ui::patient_overview::PatientOverviewAction,
    },
    /// Card click-throughs from a Patient Overview tab — the same
    /// `TreeAction`s a tree row's menu or double-click would raise, to be
    /// dispatched against that tab's origin browser tab.
    PatientOverviewTree {
        tab_idx: usize,
        actions: Vec<crate::ui::tree_view::TreeAction>,
    },
    /// The attribute editor in tab `tab_idx` asks for a save, a reload or to
    /// be closed (plan-55).
    AttributeEdit {
        tab_idx: usize,
        request: crate::ui::attribute_editor::EditRequest,
    },
}

/// Draw the instance tab strip and the active tab's content.
///
/// `visible` holds the *global* `tabs` indices of the active patient group, in
/// tab order; only those are drawn. Every index that leaves this function —
/// in a `TabAction`, in `active_tab` — stays a global index into `tabs`, valid
/// for this frame only. Tabs closed here are removed from `tabs` directly; the
/// caller then drops their per-tab app state (`forget_closed_tabs`).
pub(in crate::app) fn show_instance_tabs(
    tabs: &mut Vec<ViewerTab>,
    active_tab: &mut usize,
    visible: &[usize],
    position: TabBarPosition,
    fhir: &mut crate::app::fhir_state::FhirState,
    overview_ctx: Option<crate::ui::patient_overview::PatientOverviewCtx<'_>>,
    ui: &mut egui::Ui,
) -> Vec<TabAction> {
    let mut actions = Vec::new();
    if visible.is_empty() {
        ui.centered_and_justified(|ui| {
            ui.label(
                RichText::new("Double-click an instance in the tree to view it here.")
                    .italics()
                    .color(Color32::GRAY),
            );
        });
        return actions;
    }

    let mut close_idx: Option<usize> = None;
    let mut close_others: Option<usize> = None;
    let mut clicked_tab: Option<usize> = None;
    let diff_targets = collect_diff_targets(tabs);

    match position {
        TabBarPosition::Left => {
            egui::Panel::left("instance_tab_bar")
                .resizable(true)
                .default_size(170.0)
                .min_size(96.0)
                .show_separator_line(false)
                .frame(strip_frame(ui))
                .show(ui, |ui| {
                    // Without this the frame's outer_rect (which egui uses to persist the panel
                    // width in PanelState) would shrink to the tab-label content width, causing
                    // the panel to snap back on every mouse-release after a resize.
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .id_salt("instance_tab_scroll")
                        .show(ui, |ui| {
                            draw_tab_strip(
                                ui,
                                Orientation::Vertical,
                                tabs,
                                visible,
                                *active_tab,
                                &diff_targets,
                                &mut actions,
                                &mut close_idx,
                                &mut close_others,
                                &mut clicked_tab,
                            );
                        });
                });
        }
        TabBarPosition::Top => {
            egui::Panel::top("instance_tab_bar_top")
                .resizable(false)
                .show_separator_line(false)
                .frame(strip_frame(ui))
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt("instance_tab_scroll_h")
                        .show(ui, |ui| {
                            draw_tab_strip(
                                ui,
                                Orientation::Horizontal,
                                tabs,
                                visible,
                                *active_tab,
                                &diff_targets,
                                &mut actions,
                                &mut close_idx,
                                &mut close_others,
                                &mut clicked_tab,
                            );
                        });
                });
        }
    }

    egui::CentralPanel::default().show(ui, |ui| {
        if let Some(idx) = close_idx {
            close_tab(tabs, active_tab, visible, idx);
        }
        // Group-scoped: "close all other tabs" leaves the other patients' tabs
        // alone — they are not even on screen when the menu is used.
        if let Some(keep) = close_others
            && keep < tabs.len()
        {
            let mut keep = keep;
            for &i in visible.iter().rev() {
                if i == keep {
                    continue;
                }
                // A tab with unsaved attribute or query edits stays open.
                if matches!(&tabs[i].content, TabContent::Attribute { viewer, .. } if viewer.is_dirty())
                    || matches!(&tabs[i].content, TabContent::Query { viewer } if viewer.is_dirty())
                {
                    continue;
                }
                tabs.remove(i);
                if i < keep {
                    keep -= 1;
                }
            }
            *active_tab = keep;
        }
        if let Some(i) = clicked_tab {
            *active_tab = i;
        }
        show_active_tab_content(tabs, *active_tab, fhir, overview_ctx, ui, &mut actions);
    });

    actions
}

/// Remove tab `idx` and keep `active_tab` pointing at a sensible neighbour:
/// the next tab of the same patient group, else the previous one, else whatever
/// is left. Indices above the removed one shift down by one.
fn close_tab(tabs: &mut Vec<ViewerTab>, active_tab: &mut usize, visible: &[usize], idx: usize) {
    if idx >= tabs.len() {
        return;
    }
    // Unsaved attribute edits are not thrown away by a click on ✕: the tab
    // comes to the front and asks (plan-55 §4).
    if let TabContent::Attribute { viewer, .. } = &mut tabs[idx].content
        && !viewer.request_close()
    {
        *active_tab = idx;
        return;
    }
    // Likewise a stored query with unsaved edits (plan-83 §7.3).
    if let TabContent::Query { viewer } = &mut tabs[idx].content
        && !viewer.request_close()
    {
        *active_tab = idx;
        return;
    }
    // Pick the successor *before* the removal shifts the indices.
    let successor = visible.iter().position(|&v| v == idx).and_then(|p| {
        visible
            .get(p + 1)
            .or_else(|| p.checked_sub(1).and_then(|q| visible.get(q)))
            .copied()
    });
    tabs.remove(idx);
    if tabs.is_empty() {
        *active_tab = 0;
        return;
    }
    let mut next = if *active_tab == idx {
        successor.unwrap_or(idx)
    } else {
        *active_tab
    };
    if next > idx {
        next -= 1;
    }
    *active_tab = next.min(tabs.len() - 1);
}

// ---------------------------------------------------------------------------
// Tab-strip rendering (drives the shared visual toolkit in `ui::tab_strip`)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn draw_tab_strip(
    ui: &mut egui::Ui,
    orientation: Orientation,
    tabs: &[ViewerTab],
    visible: &[usize],
    active_tab: usize,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
    clicked_tab: &mut Option<usize>,
) {
    let pal = tab_palette(ui);
    let font = FontId::proportional(13.0);
    let mut active_rect: Option<Rect> = None;
    let tab_count = visible.len();

    match orientation {
        Orientation::Horizontal => {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for &i in visible {
                    let tab = &tabs[i];
                    let rect = draw_one_tab(
                        ui,
                        orientation,
                        i,
                        tab,
                        tab_count,
                        active_tab == i,
                        &pal,
                        &font,
                        diff_targets,
                        actions,
                        close_idx,
                        close_others,
                        clicked_tab,
                    );
                    if active_tab == i {
                        active_rect = Some(rect);
                    }
                }
            });
        }
        Orientation::Vertical => {
            ui.spacing_mut().item_spacing.y = 3.0;
            for &i in visible {
                let tab = &tabs[i];
                let rect = draw_one_tab(
                    ui,
                    orientation,
                    i,
                    tab,
                    tab_count,
                    active_tab == i,
                    &pal,
                    &font,
                    diff_targets,
                    actions,
                    close_idx,
                    close_others,
                    clicked_tab,
                );
                if active_tab == i {
                    active_rect = Some(rect);
                }
            }
        }
    }

    // The line along the content-facing edge, broken where the active tab
    // merges into the view — the main cue that these are attached tabs.
    draw_baseline(ui, orientation, active_rect, pal.border);
}

#[allow(clippy::too_many_arguments)]
fn draw_one_tab(
    ui: &mut egui::Ui,
    orientation: Orientation,
    i: usize,
    tab: &ViewerTab,
    tab_count: usize,
    is_active: bool,
    pal: &TabPalette,
    font: &FontId,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
    clicked_tab: &mut Option<usize>,
) -> Rect {
    let loading = tab_is_loading(tab);

    // ---- size + allocate ----
    // Top tabs are sized to their label (plus padding / spinner / close
    // button) with a maximum cap, so they are only as wide as they need to be.
    // Sidebar tabs all fill the column instead — label-sized tabs of ragged
    // widths look broken when stacked.
    let natural = ui
        .painter()
        .layout_no_wrap(tab.label.clone(), font.clone(), pal.text_active)
        .size()
        .x;
    let leading = if loading { CLOSE_SIZE } else { 0.0 };
    // `MENU_SIZE` is reserved unconditionally even though the ⋮ is only painted
    // on the active/hovered tab: sizing it in keeps the tab geometry and the
    // label's elision point constant, so nothing shifts or re-truncates as the
    // pointer sweeps across the strip.
    let w = PAD_LEFT + leading + natural + TEXT_CLOSE_GAP + MENU_SIZE + CLOSE_SIZE + PAD_RIGHT;
    let (min, max) = match orientation {
        // Sidebar tabs span the whole panel width, so every tab in the column
        // is the same width; long labels elide.
        Orientation::Vertical => {
            let full = ui.available_width();
            (full, full)
        }
        // Top tabs hug their label — no floor, so a short "CT" tab stays narrow
        // instead of padding out to a fixed minimum; only the maximum is capped.
        Orientation::Horizontal => (0.0, TAB_MAX_WIDTH),
    };
    let size = Vec2::new(w.clamp(min, max), TAB_HEIGHT);
    let (rect, body_resp) = ui.allocate_exact_size(size, Sense::click());

    // Close-button hit area. Registered after the body so it wins the click
    // where the two overlap.
    let close_rect = Rect::from_center_size(
        Pos2::new(rect.right() - PAD_RIGHT - CLOSE_SIZE / 2.0, rect.center().y),
        Vec2::splat(CLOSE_SIZE),
    );
    let close_resp = ui.interact(
        close_rect,
        ui.scope_id().with("tab_close").with(tab.id),
        Sense::click(),
    );

    // "More actions" (⋮) hit area, left of the ✕. Registered like the ✕ so it
    // wins the click over the tab body. It is always interactive; only the glyph
    // is conditional, and the glyph shows whenever the pointer is anywhere on
    // the tab — so an invisible ⋮ can never be under the pointer.
    let menu_rect = Rect::from_center_size(
        Pos2::new(close_rect.left() - MENU_SIZE / 2.0, rect.center().y),
        Vec2::new(MENU_SIZE, CLOSE_SIZE),
    );
    let menu_resp = ui.interact(
        menu_rect,
        ui.scope_id().with("tab_menu").with(tab.id),
        Sense::click(),
    );
    let menu_open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&menu_resp));

    let hovered = body_resp.hovered() && !close_resp.hovered() && !menu_resp.hovered();
    paint_tab_shape(ui, rect, orientation, is_active, hovered, pal);

    // Leading spinner for tabs whose content is still loading.
    let mut content_left = rect.left() + PAD_LEFT;
    if loading {
        let spin_rect = Rect::from_min_size(
            Pos2::new(content_left, rect.center().y - CLOSE_SIZE / 2.0),
            Vec2::splat(CLOSE_SIZE),
        );
        egui::Spinner::new().size(13.0).paint_at(ui, spin_rect);
        content_left += CLOSE_SIZE;
    }

    // Label, elided with an ellipsis when it does not fit.
    let text_right = menu_rect.left() - TEXT_CLOSE_GAP;
    let text_w = (text_right - content_left).max(0.0);
    let text_color = if is_active {
        pal.text_active
    } else {
        pal.text_inactive
    };
    let mut job = LayoutJob::single_section(
        tab.label.clone(),
        TextFormat::simple(font.clone(), text_color),
    );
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
    let close_resp = close_resp.on_hover_text("Close tab");

    // ⋮ glyph — the visible cue that this tab has a menu. Painted on the active
    // tab (a stable, always-present example of the affordance) and on whichever
    // tab the pointer is over, so the strip stays quiet at rest.
    if is_active || menu_open || body_resp.hovered() || close_resp.hovered() {
        let col = if menu_resp.hovered() || menu_open {
            pal.text_active
        } else {
            pal.close_idle
        };
        paint_kebab(
            ui,
            menu_rect,
            col,
            menu_resp.hovered().then_some(pal.close_hover_bg),
        );
    }
    let menu_resp = menu_resp.on_hover_text("Tab actions (or right-click the tab)");

    let body_resp = if loading {
        body_resp
    } else {
        body_resp.on_hover_text(tab_hover_text(tab))
    };

    if close_resp.clicked() {
        *close_idx = Some(i);
    } else if body_resp.clicked() && !menu_resp.clicked() && !loading {
        // The ⋮ opens the popup below — it must not also switch tabs.
        *clicked_tab = Some(i);
    }

    // Right-click anywhere on the tab and the ⋮ button open the *same* menu.
    tab_context_menu(
        &body_resp,
        &menu_resp,
        i,
        tab,
        tab_count,
        diff_targets,
        actions,
        close_idx,
        close_others,
    );

    rect
}

/// Wires a tab's two menu routes — right-click anywhere on the tab, and the ⋮
/// button — to one shared menu body, so the routes cannot drift apart.
#[allow(clippy::too_many_arguments)]
fn tab_context_menu(
    resp: &egui::Response,
    menu_resp: &egui::Response,
    i: usize,
    tab: &ViewerTab,
    tab_count: usize,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
) {
    let mut body = |ui: &mut egui::Ui| {
        tab_menu_body(
            ui,
            i,
            tab,
            tab_count,
            diff_targets,
            actions,
            close_idx,
            close_others,
        );
    };
    resp.context_menu(&mut body);
    egui::Popup::menu(menu_resp).show(&mut body);
}

/// The tab menu itself: the specialized/diff/trans-move actions that used to sit
/// behind the inline "..." button, plus the Close entries.
#[allow(clippy::too_many_arguments)]
fn tab_menu_body(
    ui: &mut egui::Ui,
    i: usize,
    tab: &ViewerTab,
    tab_count: usize,
    diff_targets: &[(usize, String)],
    actions: &mut Vec<TabAction>,
    close_idx: &mut Option<usize>,
    close_others: &mut Option<usize>,
) {
    let has_menu = tab_has_instance_menu(tab) && !tab_is_loading(tab);
    {
        if has_menu {
            if let Some(action) = tab_specialized_action(tab) {
                match action {
                    SpecializedViewAction::Registration => {
                        if ui.button("View Registration").clicked() {
                            actions.push(TabAction::ViewRegistration(i));
                            ui.close();
                        }
                    }
                    SpecializedViewAction::StructuredReport => {
                        if ui.button("View Structured Report").clicked() {
                            actions.push(TabAction::ViewStructuredReport(i));
                            ui.close();
                        }
                    }
                    SpecializedViewAction::EncapsulatedPdf => {
                        if ui.button("Preview PDF").clicked() {
                            actions.push(TabAction::ViewPdf(i));
                            ui.close();
                        }
                        if ui.button("Open in PDF viewer").clicked() {
                            actions.push(TabAction::OpenPdfExternally(i));
                            ui.close();
                        }
                    }
                    SpecializedViewAction::RtPlan => {
                        if ui.button("View MLC Leaves").clicked() {
                            actions.push(TabAction::ViewMlcLeaves {
                                tab_idx: i,
                                beam_number: None,
                            });
                            ui.close();
                        }
                        if ui.button("View Dose References").clicked() {
                            actions.push(TabAction::ViewDoseReferences(i));
                            ui.close();
                        }
                    }
                }
                ui.separator();
            }
            if matches!(
                tab.content,
                TabContent::StructuredReport { .. } | TabContent::EncapsulatedPdf { .. }
            ) {
                if ui.button("View DICOM attributes").clicked() {
                    actions.push(TabAction::ViewInstanceAttributes(i));
                    ui.close();
                }
                ui.separator();
            }
            if ui.button("Set as Diff File A").clicked() {
                actions.push(TabAction::SetDiffBase(i));
                ui.close();
            }
            if ui.button("Compare with Diff File A").clicked() {
                actions.push(TabAction::CompareWithDiffBase(i));
                ui.close();
            }
            if diff_targets.iter().any(|(idx, _)| *idx != i) {
                ui.menu_button("Diff against open file", |ui| {
                    for (other_idx, other_label) in diff_targets {
                        if *other_idx == i {
                            continue;
                        }
                        if ui.button(other_label).clicked() {
                            actions.push(TabAction::CompareWithOpenTab {
                                current_idx: i,
                                other_idx: *other_idx,
                            });
                            ui.close();
                        }
                    }
                });
            } else {
                ui.add_enabled(false, egui::Button::new("Diff against open file"));
            }
            ui.separator();
            if ui.button("Trans-Move").clicked() {
                actions.push(TabAction::OpenTransMove(i));
                ui.close();
            }
            // A directly opened local file has no browser tree to point at.
            if ui
                .add_enabled(!tab_is_local_file(tab), egui::Button::new("Find in Tree"))
                .on_disabled_hover_text("Opened from a local file — it is not in a browser tree.")
                .clicked()
            {
                actions.push(TabAction::FindInTree(i));
                ui.close();
            }
            if ui
                .button("Download…")
                .on_hover_text(
                    "Copy this instance into a folder on disk. The folder structure is \
                     set in Settings \u{2192} General \u{2192} Downloads.",
                )
                .clicked()
            {
                actions.push(TabAction::DownloadInstance(i));
                ui.close();
            }
            ui.separator();
        }
        if crate::app::metaimage_worker::metaimage_path_of(tab).is_some() {
            if ui
                .add_enabled(!tab_is_loading(tab), egui::Button::new("Add label map…"))
                .on_hover_text(
                    "Show an integer MetaImage on this image's grid as structures, one \
                     per label. Replaces the label map shown before.",
                )
                .on_disabled_hover_text("The image is still loading.")
                .clicked()
            {
                actions.push(TabAction::AddMetaImageLabelMap(i));
                ui.close();
            }
            if ui
                .button("Convert to DICOM…")
                .on_hover_text(
                    "Open this folder's MetaImage list with this file selected and \
                     the conversion form shown.",
                )
                .clicked()
            {
                actions.push(TabAction::ConvertMetaImage(i));
                ui.close();
            }
            ui.separator();
        }
        if ui.button("Close tab").clicked() {
            *close_idx = Some(i);
            ui.close();
        }
        if ui
            .add_enabled(tab_count > 1, egui::Button::new("Close all other tabs"))
            .clicked()
        {
            *close_others = Some(i);
            ui.close();
        }
    }
}

fn tab_is_loading(tab: &ViewerTab) -> bool {
    match &tab.content {
        TabContent::Attribute { loading, .. } => *loading,
        TabContent::Mpr { loading, .. } => *loading,
        // Radial tabs are only created once every frame is decoded.
        TabContent::Radial { .. } => false,
        // The filmstrip shows its own progress; the tab stays usable.
        TabContent::RtImages { viewer, .. } => viewer.is_loading(),
        TabContent::Diff { loading, .. } => *loading,
        TabContent::StructuredReport { loading, .. }
        | TabContent::EncapsulatedPdf { loading, .. } => *loading,
        TabContent::ExtractData { .. } => false,
        TabContent::CreateZip { .. } => false,
        TabContent::Selection { .. } => false,
        TabContent::Phantom { .. } => false,
        TabContent::Query { viewer } => viewer.busy(),
        TabContent::Trace { viewer, .. } => viewer.busy(),
        TabContent::MetaImageList { viewer } => viewer.busy(),
        TabContent::Anonymize { .. } => false,
        TabContent::Delete { .. } => false,
        TabContent::DoseReference { loading, .. } => *loading,
        TabContent::MlcLeaves { loading, .. } => *loading,
        TabContent::FhirNotifications { .. } => false,
        TabContent::FhirResource { loading, .. } => *loading,
        // "Loading" here means a spinner over the whole tab; the combined
        // panel shows its own per-half progress instead.
        TabContent::PatientOverview { .. } => false,
    }
}

/// The tab's tooltip: the identifying detail line (if the object carried one)
/// above the SOP Instance UID / file name, closed by the menu hint — the
/// zero-pixel half of making the tab's actions discoverable.
fn tab_hover_text(tab: &ViewerTab) -> String {
    let base = tab_hover_base(tab);
    let ident = match tab.detail.as_deref().map(str::trim) {
        Some(detail) if !detail.is_empty() => format!("{detail}\n{base}"),
        _ => base,
    };
    format!("{ident}\n\nRight-click or ⋮ for actions")
}

fn tab_hover_base(tab: &ViewerTab) -> String {
    match &tab.content {
        // Instances opened from the tree (`ViewInstanceAttributes`) carry an empty
        // `path` — the object is fetched through the backend rather than a known
        // file, for every backend including the local filesystem one — so
        // `file_name()` yields nothing there; fall back to the SOP UID rather than
        // showing an empty tooltip. Only directly-opened local files have a path.
        TabContent::Attribute { path, sop_uid, .. } => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sop_uid.clone()),
        // A MetaImage tab's key is `metaimage:<path>`: show the path.
        TabContent::Mpr { series_uid, .. } => series_uid
            .strip_prefix(crate::app::metaimage_worker::METAIMAGE_TAB_PREFIX)
            .unwrap_or(series_uid)
            .to_owned(),
        TabContent::Radial {
            series_uid, viewer, ..
        } => {
            format!("{}\n{}", viewer.summary(), series_uid)
        }
        TabContent::RtImages {
            series_uid, viewer, ..
        } => format!("{}\n{}", viewer.summary(), series_uid),
        TabContent::Diff {
            left_sop_uid,
            right_sop_uid,
            ..
        } => format!("{} vs {}", left_sop_uid, right_sop_uid),
        TabContent::StructuredReport { sop_uid, .. }
        | TabContent::EncapsulatedPdf { sop_uid, .. } => sop_uid.clone(),
        TabContent::ExtractData { viewer, .. } => viewer.context_label.clone(),
        TabContent::CreateZip { viewer } => viewer.context_label.clone(),
        TabContent::Selection { viewer, .. } => viewer.context_label.clone(),
        TabContent::Phantom { viewer } => viewer.context_label(),
        TabContent::Query { viewer } => viewer.title(),
        TabContent::Trace { viewer, .. } => viewer.title(),
        TabContent::MetaImageList { viewer } => viewer.context_label(),
        TabContent::Anonymize { viewer, .. } => viewer.context_label.clone(),
        TabContent::Delete { viewer, .. } => viewer.context_label.clone(),
        TabContent::DoseReference { sop_uid, .. } => sop_uid.clone(),
        TabContent::MlcLeaves { sop_uid, .. } => sop_uid.clone(),
        TabContent::FhirNotifications { .. } => "FHIR notifications".to_owned(),
        TabContent::FhirResource { study_uid, .. } => study_uid.clone(),
        TabContent::PatientOverview { archive_key, .. } => archive_key.clone(),
    }
}

fn tab_has_instance_menu(tab: &ViewerTab) -> bool {
    matches!(
        tab.content,
        TabContent::Attribute { .. }
            | TabContent::StructuredReport { .. }
            | TabContent::EncapsulatedPdf { .. }
    )
}

fn tab_is_local_file(tab: &ViewerTab) -> bool {
    matches!(
        &tab.content,
        TabContent::Attribute {
            diff_source: DiffSource::Local { .. },
            ..
        } | TabContent::StructuredReport {
            diff_source: DiffSource::Local { .. },
            ..
        } | TabContent::EncapsulatedPdf {
            diff_source: DiffSource::Local { .. },
            ..
        }
    )
}

fn tab_specialized_action(tab: &ViewerTab) -> Option<SpecializedViewAction> {
    match &tab.content {
        TabContent::Attribute {
            specialized_view,
            loading,
            ..
        } if !*loading => *specialized_view,
        _ => None,
    }
}

/// The open instances that can be diffed against, as `(global tab index,
/// menu label)`.
///
/// Deliberately spans *all* patients, not just the active group: diffing an
/// instance against another patient's is exactly the workflow that produces a
/// "Misc." tab. When the targets span more than one patient, each label is
/// suffixed with its patient so the menu cannot be misread.
fn collect_diff_targets(tabs: &[ViewerTab]) -> Vec<(usize, String)> {
    let mut targets: Vec<(usize, String)> = tabs
        .iter()
        .enumerate()
        .filter_map(|(idx, tab)| match &tab.content {
            TabContent::Attribute { loading, path, .. } if !*loading => {
                let detail = path.file_name().unwrap_or_default().to_string_lossy();
                let label = if detail.is_empty() {
                    tab.label.clone()
                } else {
                    format!("{}: {}", tab.label, detail)
                };
                Some((idx, label))
            }
            TabContent::StructuredReport {
                loading, sop_uid, ..
            }
            | TabContent::EncapsulatedPdf {
                loading, sop_uid, ..
            } if !*loading => Some((idx, format!("{}: {}", tab.label, sop_uid))),
            _ => None,
        })
        .collect();

    let mut keys: Vec<(&str, &str)> = targets
        .iter()
        .map(|(idx, _)| match tabs[*idx].group.patient() {
            Some(p) => p.key(),
            None => ("", ""),
        })
        .collect();
    keys.sort_unstable();
    keys.dedup();
    if keys.len() > 1 {
        for (idx, label) in &mut targets {
            if let Some(p) = tabs[*idx].group.patient() {
                let name = crate::ui::tree_view::format_person_name(&p.name);
                if !name.is_empty() {
                    label.push_str(&format!(" · {name}"));
                }
            }
        }
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::types::{TabGroup, TabId};

    fn tab(label: &str) -> ViewerTab {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        ViewerTab {
            id: TabId::for_test(NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)),
            label: label.to_owned(),
            detail: None,
            origin_address: String::new(),
            group: TabGroup::Unresolved,
            source_changed: false,
            load_error: None,
            content: TabContent::FhirNotifications {
                viewer: Box::new(
                    crate::ui::fhir_notifications_view::FhirNotificationsView::default(),
                ),
            },
        }
    }

    fn labels(tabs: &[ViewerTab]) -> Vec<&str> {
        tabs.iter().map(|t| t.label.as_str()).collect()
    }

    /// Closing the active tab selects the next tab *of the same patient group*,
    /// not the neighbour in the flat vector.
    #[test]
    fn close_active_tab_selects_next_in_group() {
        let mut tabs = vec![tab("A1"), tab("B1"), tab("A2"), tab("A3")];
        let visible = vec![0, 2, 3]; // group A
        let mut active = 2; // A2
        close_tab(&mut tabs, &mut active, &visible, 2);
        assert_eq!(labels(&tabs), ["A1", "B1", "A3"]);
        assert_eq!(tabs[active].label, "A3");
    }

    /// With no later tab in the group, the previous one takes over.
    #[test]
    fn close_last_tab_in_group_selects_previous() {
        let mut tabs = vec![tab("A1"), tab("B1"), tab("A2")];
        let visible = vec![0, 2];
        let mut active = 2;
        close_tab(&mut tabs, &mut active, &visible, 2);
        assert_eq!(labels(&tabs), ["A1", "B1"]);
        assert_eq!(tabs[active].label, "A1");
    }

    /// Closing an inactive tab below the active one keeps the same tab active.
    #[test]
    fn close_earlier_tab_keeps_active_tab() {
        let mut tabs = vec![tab("A1"), tab("B1"), tab("A2")];
        let visible = vec![0, 2];
        let mut active = 2;
        close_tab(&mut tabs, &mut active, &visible, 0);
        assert_eq!(labels(&tabs), ["B1", "A2"]);
        assert_eq!(tabs[active].label, "A2");
    }

    #[test]
    fn closing_the_only_tab_leaves_an_empty_strip() {
        let mut tabs = vec![tab("A1")];
        let mut active = 0;
        close_tab(&mut tabs, &mut active, &[0], 0);
        assert!(tabs.is_empty());
        assert_eq!(active, 0);
    }
}
