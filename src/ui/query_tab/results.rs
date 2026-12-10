//! Raw results (plan-83 §5.1): one row per response with its status, one
//! column per requested key, the full returned identifier of the selected
//! row, and the keys whose returned value does not match what was asked.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use dicom_core::header::Header;
use dicom_core::value::Value;
use dicom_core::{Tag, VR};
use dicom_object::InMemDicomObject;
use egui::RichText;
use egui_extras::{Column, TableBuilder};

use super::{ERROR_COLOR, MUTED, WARNING_COLOR, element_text, status_text, tag_name};
use crate::backend::{FindEvent, http_status_text};
use crate::dicomhelper::dicom_edit::dictionary_keyword;
use crate::dicomhelper::dicom_file::{AttrNode, NodeValue, build_tree};
use crate::dicomhelper::qr_keys::{QrLevel, is_control_key, value_matches};
use dicom_dictionary_std::tags;

/// Rows kept for display; responses past it are still counted, so an
/// accidental universal query does not exhaust memory.
pub(super) const MAX_ROWS: usize = 5000;

/// A key of the identifier as sent.
struct Requested {
    tag: Tag,
    vr: VR,
    /// The matching value; `None` for a sequence.
    value: Option<String>,
}

struct Row {
    status: u16,
    identifier: Option<InMemDicomObject>,
    decode_error: Option<String>,
    elapsed: Duration,
    /// Requested keys whose returned value does not match the query value,
    /// with that value.
    mismatches: Vec<(Tag, String)>,
}

#[derive(Default)]
pub(super) struct Results {
    requested: Vec<Requested>,
    rows: Vec<Row>,
    /// Pending responses received, kept or not.
    pub(super) total: usize,
    pub final_event: Option<FindEvent>,
    pub error: Option<String>,
    started: Option<Instant>,
    selected: Option<usize>,
    show_extra: bool,
    /// Returned keys that were not requested, over all kept rows.
    pub(super) extra: BTreeSet<Tag>,
    pub(super) mismatched_rows: usize,
    /// The run went out as QIDO-RS: statuses are HTTP statuses.
    web: bool,
    /// The identifier is what was sent, so answers are compared with it.
    compare: bool,
    /// The browser tab the run went to: results go back to it, whatever the
    /// tab's connection picker says now.
    pub(super) browser_id: Option<u64>,
    /// The level the run asked at, when known.
    pub(super) level: Option<QrLevel>,
}

/// What the user asked the results to do in the browser (plan-83 phase 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResultAction {
    /// STUDY rows into the browser tab's tree: replacing it, or added to it.
    LoadStudies { replace: bool },
    /// Select row `i`'s node in the tree, loading what leads to it.
    Reveal(usize),
}

/// The tree node a row names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RevealTarget {
    pub study_uid: String,
    pub series_uid: Option<String>,
    pub sop_uid: Option<String>,
}

impl Results {
    /// A new run of `sent`: forget the last one. `web`: sent as QIDO-RS.
    /// `compare`: `sent` is what went out, so the response diff applies; a
    /// hand-typed QIDO-RS request is not, and then every returned key shows.
    pub(super) fn start(&mut self, sent: &InMemDicomObject, web: bool, compare: bool) {
        *self = Results {
            requested: sent
                .iter()
                .map(|e| Requested {
                    tag: e.tag(),
                    vr: e.vr(),
                    value: element_text(e),
                })
                .collect(),
            started: Some(Instant::now()),
            show_extra: self.show_extra || !compare,
            web,
            compare,
            ..Results::default()
        };
    }

    pub(super) fn push(&mut self, event: FindEvent) {
        match event {
            FindEvent::Response {
                status,
                identifier,
                decode_error,
                elapsed,
            } => {
                self.total += 1;
                if self.rows.len() >= MAX_ROWS {
                    return;
                }
                let mismatches = identifier
                    .as_ref()
                    .map(|id| self.mismatches(id))
                    .unwrap_or_default();
                if !mismatches.is_empty() {
                    self.mismatched_rows += 1;
                }
                if let Some(id) = &identifier {
                    for e in id.iter() {
                        if !self.requested.iter().any(|r| r.tag == e.tag()) {
                            self.extra.insert(e.tag());
                        }
                    }
                }
                self.rows.push(Row {
                    status,
                    identifier,
                    decode_error,
                    elapsed,
                    mismatches,
                });
            }
            terminal => self.final_event = Some(terminal),
        }
    }

    /// The response diff: keys the SCP returned with a value the query
    /// excludes — a filter it ignored (plan-68 D4).
    fn mismatches(&self, id: &InMemDicomObject) -> Vec<(Tag, String)> {
        if !self.compare {
            return Vec::new();
        }
        self.requested
            .iter()
            .filter(|r| !is_control_key(r.tag))
            .filter_map(|r| {
                let query = r.value.as_deref()?;
                let returned = id.get(r.tag).and_then(element_text)?;
                (value_matches(r.vr, query, &returned) == Some(false))
                    .then(|| (r.tag, query.trim().to_owned()))
            })
            .collect()
    }

    /// One line for the header: count, final status, time.
    pub(super) fn summary(&self) -> Option<String> {
        let started = self.started?;
        let mut s = format!("{} response(s)", self.total);
        if self.total > self.rows.len() {
            s.push_str(&format!(" ({} shown)", self.rows.len()));
        }
        let elapsed = match &self.final_event {
            Some(FindEvent::Done {
                status, elapsed, ..
            }) => {
                s.push_str(&format!(" · final {}", status_text(*status)));
                *elapsed
            }
            Some(FindEvent::HttpDone {
                status, elapsed, ..
            }) => {
                s.push_str(&format!(" · {}", http_status_text(*status)));
                *elapsed
            }
            Some(FindEvent::Rejected { elapsed, .. }) => {
                s.push_str(" · rejected");
                *elapsed
            }
            Some(FindEvent::Aborted {
                by_peer, elapsed, ..
            }) => {
                s.push_str(if *by_peer {
                    " · aborted by the SCP"
                } else {
                    " · aborted"
                });
                *elapsed
            }
            _ => started.elapsed(),
        };
        s.push_str(&format!(" · {:.2} s", elapsed.as_secs_f64()));
        if self.mismatched_rows > 0 {
            s.push_str(&format!(
                " · {} differ from the query",
                self.mismatched_rows
            ));
        }
        Some(s)
    }

    /// Where the run went and at what level.
    pub(super) fn set_origin(&mut self, browser_id: Option<u64>, level: Option<QrLevel>) {
        self.browser_id = browser_id;
        self.level = level;
    }

    /// The study, series and instance row `i` names. The study comes from
    /// the row, or from the query when it asked for one study (a SERIES or
    /// IMAGE query need not return its parent key). Series and instance only
    /// at their levels, when the level is known.
    pub(super) fn reveal_target(&self, i: usize) -> Option<RevealTarget> {
        let id = self.rows.get(i)?.identifier.as_ref()?;
        let single = |v: &str| {
            let v = v.trim_matches(['\0', ' ']);
            (!v.is_empty() && !v.contains(['\\', '*', '?'])).then(|| v.to_owned())
        };
        let uid = |tag| id.get(tag).and_then(element_text).and_then(|v| single(&v));
        let study_uid = uid(tags::STUDY_INSTANCE_UID).or_else(|| {
            self.requested
                .iter()
                .find(|r| r.tag == tags::STUDY_INSTANCE_UID)
                .and_then(|r| r.value.as_deref())
                .and_then(single)
        })?;
        let at_least = |l: QrLevel| self.level.is_none_or(|lv| lv >= l);
        Some(RevealTarget {
            study_uid,
            series_uid: uid(tags::SERIES_INSTANCE_UID).filter(|_| at_least(QrLevel::Series)),
            sop_uid: uid(tags::SOP_INSTANCE_UID).filter(|_| at_least(QrLevel::Image)),
        })
    }

    pub(super) fn has_rows(&self) -> bool {
        !self.rows.is_empty()
    }

    /// The kept rows' identifiers, for export.
    pub(super) fn identifiers(&self) -> Vec<InMemDicomObject> {
        self.rows
            .iter()
            .filter_map(|r| r.identifier.clone())
            .collect()
    }

    /// The kept rows as CSV (RFC 4180): `#`, status, the requested keys, then
    /// every returned key that was not requested. A sequence is its item
    /// count; a key not returned is an empty field.
    pub(super) fn to_csv(&self) -> String {
        let columns: Vec<Tag> = self
            .requested
            .iter()
            .map(|r| r.tag)
            .chain(self.extra.iter().copied())
            .collect();
        let mut out = String::new();
        let header = ["#".to_owned(), "Status".to_owned()].into_iter().chain(
            columns
                .iter()
                .map(|t| dictionary_keyword(*t).map_or_else(|| t.to_string(), str::to_owned)),
        );
        push_csv_line(&mut out, header);
        for (i, r) in self.rows.iter().enumerate() {
            let values = columns.iter().map(|t| {
                let Some(elem) = r.identifier.as_ref().and_then(|id| id.get(*t)) else {
                    return String::new();
                };
                match elem.value() {
                    Value::Sequence(seq) => format!("[{} item(s)]", seq.items().len()),
                    _ => element_text(elem).unwrap_or_default().trim().to_owned(),
                }
            });
            let line = [(i + 1).to_string(), self.row_status(r.status)]
                .into_iter()
                .chain(values);
            push_csv_line(&mut out, line);
        }
        out
    }

    /// A response row's status: DIMSE, or the HTTP status of the answer it
    /// came in.
    fn row_status(&self, status: u16) -> String {
        if self.web {
            format!("HTTP {status}")
        } else {
            status_text(status)
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, res: &mut Results, id: egui::Id) -> Option<ResultAction> {
    let mut action = None;
    show_outcome(ui, res);
    if res.rows.is_empty() {
        if res.started.is_some() && res.final_event.is_some() {
            let text = if res.web {
                "No answer objects: nothing matched."
            } else {
                "No pending responses: nothing matched."
            };
            ui.label(RichText::new(text).color(MUTED));
        } else if res.started.is_none() {
            ui.label(RichText::new("Run the query to see the responses here.").color(MUTED));
        }
        return None;
    }
    if res.level == Some(QrLevel::Study) {
        ui.horizontal(|ui| {
            ui.label("Studies into the browser tab:");
            if ui
                .button("Replace its tree")
                .on_hover_text(
                    "Show exactly these studies, as a search does; ⟳ brings the whole archive back",
                )
                .clicked()
            {
                action = Some(ResultAction::LoadStudies { replace: true });
            }
            if ui
                .button("Add to its tree")
                .on_hover_text("Merge these studies into the tree it shows")
                .clicked()
            {
                action = Some(ResultAction::LoadStudies { replace: false });
            }
        });
    }
    if !res.extra.is_empty() {
        let label = format!(
            "{} {} key(s) returned but not requested",
            if res.show_extra { "Hide" } else { "Show" },
            res.extra.len()
        );
        if ui.small_button(label).clicked() {
            res.show_extra = !res.show_extra;
        }
    }
    if let Some(sel) = res.selected.and_then(|i| res.rows.get(i)) {
        let height = (ui.available_height() * 0.4).max(160.0);
        egui::Panel::bottom(id.with("result_detail"))
            .resizable(true)
            .default_size(height)
            .show(ui, |ui| {
                let index = res.selected.unwrap_or(0);
                let revealable = res.reveal_target(index).is_some();
                if show_detail(ui, sel, &res.row_status(sel.status), index, revealable, id) {
                    action = Some(ResultAction::Reveal(index));
                }
            });
    }
    if let Some(i) = show_table(ui, res) {
        action = Some(ResultAction::Reveal(i));
    }
    action
}

fn show_outcome(ui: &mut egui::Ui, res: &Results) {
    if let Some(e) = &res.error {
        ui.label(RichText::new(format!("⚠ {e}")).color(ERROR_COLOR));
    }
    match &res.final_event {
        Some(FindEvent::Done {
            status,
            error_comment,
            offending,
            after_cancel,
            ..
        }) => {
            let failure = status & 0xF000 != 0 && *status != 0xFE00;
            let mut text = format!("Final status {}", status_text(*status));
            if *after_cancel {
                text.push_str(" — the SCP honoured the C-CANCEL");
            }
            if !error_comment.is_empty() {
                text.push_str(&format!(": {error_comment}"));
            }
            if !offending.is_empty() {
                let list: Vec<String> = offending.iter().map(|t| tag_name(*t)).collect();
                text.push_str(&format!(" [offending: {}]", list.join(", ")));
            }
            let color = if failure { ERROR_COLOR } else { MUTED };
            ui.label(RichText::new(text).color(color));
        }
        Some(FindEvent::HttpDone {
            status,
            request,
            warnings,
            message,
            ..
        }) => {
            ui.add(egui::Label::new(RichText::new(request).monospace().color(MUTED)).wrap());
            let mut text = format!("Final status {}", http_status_text(*status));
            if !message.is_empty() {
                text.push_str(&format!(": {message}"));
            }
            let color = if *status >= 300 || !message.is_empty() {
                ERROR_COLOR
            } else {
                MUTED
            };
            ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
            for w in warnings {
                ui.label(RichText::new(format!("Warning: {w}")).color(WARNING_COLOR));
            }
        }
        Some(FindEvent::Rejected { reason, .. }) => {
            ui.label(RichText::new(format!("Rejected: {reason}")).color(ERROR_COLOR));
        }
        Some(FindEvent::Aborted {
            by_peer, reason, ..
        }) => {
            let who = if *by_peer {
                "The SCP ended the association"
            } else {
                "Aborted after the stop"
            };
            ui.label(RichText::new(format!("{who}: {reason}")).color(WARNING_COLOR));
        }
        _ => {}
    }
}

/// Returns a row the user double-clicked to reveal.
fn show_table(ui: &mut egui::Ui, res: &mut Results) -> Option<usize> {
    let extra: Vec<Tag> = if res.show_extra {
        res.extra.iter().copied().collect()
    } else {
        Vec::new()
    };
    let columns: Vec<Tag> = res
        .requested
        .iter()
        .map(|r| r.tag)
        .chain(extra.iter().copied())
        .collect();
    let n_requested = res.requested.len();
    let mut clicked = None;
    let mut reveal = None;
    egui::ScrollArea::horizontal()
        .id_salt("query_results_h")
        .show(ui, |ui| {
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::exact(48.0))
                .column(Column::initial(110.0).clip(true))
                .columns(
                    Column::initial(130.0).resizable(true).clip(true),
                    columns.len(),
                )
                .min_scrolled_height(80.0)
                .header(20.0, |mut header| {
                    header.col(|ui| {
                        ui.strong("#");
                    });
                    header.col(|ui| {
                        ui.strong("Status");
                    });
                    for (i, &t) in columns.iter().enumerate() {
                        header.col(|ui| {
                            let kw = dictionary_keyword(t).unwrap_or("(private)");
                            let mut text = RichText::new(kw).strong();
                            if i >= n_requested {
                                text = text.italics().color(MUTED);
                            }
                            ui.label(text).on_hover_text(if i >= n_requested {
                                format!("{}\nReturned but not requested", tag_name(t))
                            } else {
                                tag_name(t)
                            });
                        });
                    }
                })
                .body(|body| {
                    body.rows(18.0, res.rows.len(), |mut row| {
                        let i = row.index();
                        let r = &res.rows[i];
                        row.set_selected(res.selected == Some(i));
                        row.col(|ui| {
                            ui.label(format!("{}", i + 1));
                        });
                        row.col(|ui| {
                            let mut text = RichText::new(res.row_status(r.status)).monospace();
                            if r.decode_error.is_some() {
                                text = text.color(ERROR_COLOR);
                            }
                            ui.label(text);
                        });
                        for &t in &columns {
                            row.col(|ui| cell(ui, r, t));
                        }
                        let response = row.response();
                        if response.double_clicked() {
                            reveal = Some(i);
                        } else if response.clicked() {
                            clicked = Some(i);
                        }
                    });
                });
        });
    if let Some(i) = clicked {
        res.selected = (res.selected != Some(i)).then_some(i);
    }
    if let Some(i) = reveal {
        res.selected = Some(i);
    }
    reveal
}

fn cell(ui: &mut egui::Ui, row: &Row, tag: Tag) {
    let Some(id) = &row.identifier else {
        ui.label(RichText::new("—").color(MUTED));
        return;
    };
    let Some(elem) = id.get(tag) else {
        ui.label(RichText::new("∅").color(MUTED))
            .on_hover_text("Requested, but not in the response");
        return;
    };
    let text = match elem.value() {
        Value::Sequence(seq) => format!("[{} item(s)]", seq.items().len()),
        _ => element_text(elem).unwrap_or_default().trim().to_owned(),
    };
    match row.mismatches.iter().find(|(t, _)| *t == tag) {
        Some((_, query)) => {
            ui.label(RichText::new(&text).color(WARNING_COLOR))
                .on_hover_text(format!("Does not match the query value `{query}`"));
        }
        None if text.is_empty() => {
            ui.label(RichText::new("(empty)").color(MUTED));
        }
        None => {
            ui.label(text);
        }
    }
}

/// Returns whether the user asked to reveal the row in the tree.
fn show_detail(
    ui: &mut egui::Ui,
    row: &Row,
    status: &str,
    index: usize,
    revealable: bool,
    id: egui::Id,
) -> bool {
    let mut reveal = false;
    ui.horizontal(|ui| {
        ui.strong(format!("Response {}", index + 1));
        ui.label(
            RichText::new(format!("{status} · {:.3} s", row.elapsed.as_secs_f64())).color(MUTED),
        );
        reveal = ui
            .add_enabled(revealable, egui::Button::new("🔎 Reveal in tree"))
            .on_hover_text("Select this row's node in the browser tab, loading its study if needed")
            .on_disabled_hover_text("The row names no single Study Instance UID")
            .clicked();
    });
    if let Some(e) = &row.decode_error {
        ui.label(RichText::new(format!("Identifier did not decode: {e}")).color(ERROR_COLOR));
    }
    for (tag, query) in &row.mismatches {
        ui.label(
            RichText::new(format!(
                "⚠ {} does not match the query value `{query}`: the SCP ignored that filter, \
                 or matches differently",
                tag_name(*tag)
            ))
            .color(WARNING_COLOR),
        );
    }
    let Some(identifier) = &row.identifier else {
        ui.label(RichText::new("No identifier in this response.").color(MUTED));
        return reveal;
    };
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt(id.with(("detail", index)))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for node in build_tree(identifier) {
                show_node(ui, &node);
            }
        });
    reveal
}

fn show_node(ui: &mut egui::Ui, node: &AttrNode) {
    let head = format!("{} {}", node.tag, node.keyword);
    match &node.value {
        NodeValue::Primitive { vr, display, .. } => {
            ui.horizontal(|ui| {
                ui.monospace(head);
                ui.label(RichText::new(vr).color(MUTED));
                ui.add(egui::Label::new(display.as_str()).selectable(true).wrap());
            });
        }
        NodeValue::Sequence { display, .. } => {
            egui::CollapsingHeader::new(format!("{head}  {display}"))
                .id_salt(&node.path)
                .default_open(true)
                .show(ui, |ui| {
                    for c in &node.children {
                        show_node(ui, c);
                    }
                });
        }
        NodeValue::SequenceItem { index } => {
            egui::CollapsingHeader::new(format!("Item {}", index + 1))
                .id_salt(&node.path)
                .default_open(true)
                .show(ui, |ui| {
                    for c in &node.children {
                        show_node(ui, c);
                    }
                });
        }
        NodeValue::Other { vr } => {
            ui.horizontal(|ui| {
                ui.monospace(head);
                ui.label(RichText::new(format!("{vr} (binary)")).color(MUTED));
            });
        }
        NodeValue::Embedded { value, .. } => {
            ui.label(format!("{} {value}", node.keyword));
        }
    }
}

fn push_csv_line(out: &mut String, fields: impl Iterator<Item = String>) {
    let fields: Vec<String> = fields
        .map(|f| {
            if f.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", f.replace('"', "\"\""))
            } else {
                f
            }
        })
        .collect();
    out.push_str(&fields.join(","));
    out.push_str("\r\n");
}
