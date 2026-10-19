//! The event table: one virtualised row per event of the filtered index.

use dicom_trace::describe::{describe_abort, describe_reject, describe_status, uid_name};
use dicom_trace::{Direction, EventId, EventKind, TraceStore};
use egui::RichText;
use egui_extras::{Column, TableBuilder};

use super::status_color;

const ROW_HEIGHT: f32 = 18.0;

/// Returns the event the user clicked.
pub(super) fn show(
    ui: &mut egui::Ui,
    store: &TraceStore,
    index: &[EventId],
    selected: Option<EventId>,
    show_association: bool,
    scroll_to_selected: bool,
    // Keep the newest rows in view (a running live capture).
    follow: bool,
) -> Option<EventId> {
    if index.is_empty() {
        ui.centered_and_justified(|ui| {
            let text = if store.events().is_empty() {
                if store.finished() {
                    "No DIMSE traffic decoded."
                } else {
                    "Decoding…"
                }
            } else {
                "No events match the filter."
            };
            ui.label(
                RichText::new(text)
                    .italics()
                    .color(ui.visuals().weak_text_color()),
            );
        });
        return None;
    }
    let origin = store.events().first().map(|e| e.ts);
    let error = ui.visuals().error_fg_color;
    // Fixed row height: cells truncate, never wrap.
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    let mut clicked = None;
    let mut table = TableBuilder::new(ui)
        .id_salt("trace_events")
        .striped(true)
        .resizable(true)
        .sense(egui::Sense::click())
        .stick_to_bottom(follow)
        .auto_shrink([false, false])
        .column(Column::initial(48.0).at_least(36.0).clip(true)) // #
        .column(Column::initial(84.0).at_least(60.0).clip(true)) // time
        .column(Column::initial(64.0).at_least(40.0).clip(true)) // Δt
        .column(Column::initial(22.0).at_least(18.0).clip(true)); // direction
    if show_association {
        table = table.column(Column::initial(150.0).at_least(60.0).clip(true));
    }
    table = table
        .column(Column::initial(150.0).at_least(80.0).clip(true)) // operation
        .column(Column::initial(54.0).at_least(40.0).clip(true)) // message ID
        .column(Column::initial(190.0).at_least(60.0).clip(true)) // status
        .column(Column::initial(200.0).at_least(60.0).clip(true)) // SOP class
        .column(Column::remainder().at_least(120.0).clip(true)) // instance / info
        .column(Column::initial(70.0).at_least(50.0).clip(true)); // RTT
    if scroll_to_selected
        && let Some(row) = selected.and_then(|s| index.iter().position(|i| *i == s))
    {
        table = table.scroll_to_row(row, Some(egui::Align::Center));
    }
    table
        .header(20.0, |mut h| {
            h.col(|ui| {
                ui.strong("#");
            });
            h.col(|ui| {
                ui.strong("Time");
            })
            .1
            .on_hover_text("Seconds since the first decoded event");
            h.col(|ui| {
                ui.strong("Δt");
            });
            h.col(|ui| {
                ui.strong("");
            });
            if show_association {
                h.col(|ui| {
                    ui.strong("Association");
                });
            }
            h.col(|ui| {
                ui.strong("Operation");
            });
            h.col(|ui| {
                ui.strong("Msg ID");
            });
            h.col(|ui| {
                ui.strong("Status");
            });
            h.col(|ui| {
                ui.strong("SOP class");
            });
            h.col(|ui| {
                ui.strong("Instance / details");
            });
            h.col(|ui| {
                ui.strong("RTT");
            });
        })
        .body(|body| {
            body.rows(ROW_HEIGHT, index.len(), |mut row| {
                let i = row.index();
                let id = index[i];
                let Some(ev) = store.event(id) else {
                    return;
                };
                row.set_selected(selected == Some(id));
                let since = |t: std::time::SystemTime| {
                    origin
                        .and_then(|o| t.duration_since(o).ok())
                        .unwrap_or_default()
                        .as_secs_f64()
                };
                let dt = i
                    .checked_sub(1)
                    .and_then(|p| store.event(index[p]))
                    .and_then(|prev| ev.ts.duration_since(prev.ts).ok());
                row.col(|ui| {
                    ui.label(RichText::new(id.0.to_string()).weak());
                });
                row.col(|ui| {
                    ui.label(format!("{:.3}", since(ev.ts)));
                });
                row.col(|ui| {
                    if let Some(dt) = dt {
                        ui.label(RichText::new(format!("{:.1} ms", dt.as_secs_f64() * 1e3)).weak());
                    }
                });
                row.col(|ui| {
                    ui.label(match ev.direction {
                        Direction::ClientToServer => "→",
                        Direction::ServerToClient => "←",
                    })
                    .on_hover_text(match ev.direction {
                        Direction::ClientToServer => "association requestor → acceptor",
                        Direction::ServerToClient => "acceptor → association requestor",
                    });
                });
                if show_association {
                    row.col(|ui| {
                        if let Some(c) = store.connection(ev.connection) {
                            let a = c.association();
                            ui.label(format!(
                                "#{} {} → {}",
                                c.meta.id.0,
                                a.calling_ae.as_deref().unwrap_or("?"),
                                a.called_ae.as_deref().unwrap_or("?")
                            ));
                        }
                    });
                }
                row.col(|ui| {
                    let label = ev.kind.label();
                    let rt = match &ev.kind {
                        EventKind::AssociateRj { .. }
                        | EventKind::Abort { .. }
                        | EventKind::Desync { .. }
                        | EventKind::ProtocolError { .. } => RichText::new(label).color(error),
                        EventKind::Dimse(_) => RichText::new(label).strong(),
                        _ => RichText::new(label),
                    };
                    ui.label(rt);
                });
                let msg = match &ev.kind {
                    EventKind::Dimse(m) => Some(m.as_ref()),
                    _ => None,
                };
                row.col(|ui| {
                    if let Some(m) = msg {
                        match (m.message_id, m.responds_to) {
                            (Some(id), _) => ui.label(id.to_string()),
                            (None, Some(id)) => ui.label(format!("↩ {id}")),
                            _ => ui.label(""),
                        };
                    }
                });
                row.col(|ui| {
                    if let Some(code) = msg.and_then(|m| m.status) {
                        let info = describe_status(msg.unwrap().op, code);
                        ui.label(RichText::new(info.text).color(status_color(ui, info.category)));
                    }
                });
                row.col(|ui| {
                    if let Some(uid) = msg.and_then(|m| m.command.sop_class()) {
                        ui.label(uid_name(uid).unwrap_or(uid)).on_hover_text(uid);
                    }
                });
                row.col(|ui| {
                    let text = details(&ev.kind);
                    ui.label(&text).on_hover_text(text);
                });
                row.col(|ui| {
                    let tx = store
                        .transaction_of(id)
                        .filter(|t| t.responses.last() == Some(&id) && t.final_status.is_some());
                    if let Some(rtt) = tx.and_then(|t| t.rtt) {
                        ui.label(format!("{:.1} ms", rtt.as_secs_f64() * 1e3));
                    }
                });
                if row.response().clicked() {
                    clicked = Some(id);
                }
            });
        });
    clicked
}

/// The "instance / details" cell.
fn details(kind: &EventKind) -> String {
    match kind {
        EventKind::AssociateRq(rq) => format!(
            "{} → {}, {} presentation contexts",
            rq.calling_ae,
            rq.called_ae,
            rq.contexts.len()
        ),
        EventKind::AssociateAc(ac) => {
            let accepted = ac.contexts.iter().filter(|c| c.accepted()).count();
            format!("{accepted} of {} contexts accepted", ac.contexts.len())
        }
        EventKind::AssociateRj {
            result,
            source,
            reason,
        } => describe_reject(*result, *source, *reason),
        EventKind::Abort { source, reason } => describe_abort(*source, *reason),
        EventKind::ReleaseRq | EventKind::ReleaseRp => String::new(),
        EventKind::Desync { bytes_missing, .. } => {
            format!("{bytes_missing} bytes missing from the capture")
        }
        EventKind::ProtocolError { message } => message.clone(),
        EventKind::Dimse(m) => {
            let mut parts = Vec::new();
            if let Some(uid) = m.command.sop_instance() {
                parts.push(uid.to_owned());
            }
            if let Some(dest) = &m.command.move_destination {
                parts.push(format!("to {dest}"));
            }
            if let (Some(c), Some(f)) = (m.command.completed, m.command.failed) {
                let r = m
                    .command
                    .remaining
                    .map(|r| format!(", {r} remaining"))
                    .unwrap_or_default();
                parts.push(format!("{c} completed, {f} failed{r}"));
            }
            if let Some(comment) = &m.command.error_comment {
                parts.push(format!("\"{comment}\""));
            }
            if let Some(ds) = &m.dataset {
                let values: Vec<&str> =
                    ds.summary.iter().map(|(_, v)| v.as_str()).take(3).collect();
                if parts.is_empty() && !values.is_empty() {
                    parts.push(values.join(" · "));
                }
            }
            if m.parse_error.is_some() {
                parts.push("⚠ decoding problem".to_owned());
            }
            parts.join("  ")
        }
    }
}
