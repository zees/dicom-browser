//! Association list: one entry per association, coloured by outcome.

use dicom_trace::{AssociationState, CloseReason, Connection, ConnectionId, TraceStore};
use egui::{Color32, RichText};

use super::clock;

/// Returns the new selection when the user picked an entry (`Some(None)` =
/// all associations).
pub(super) fn show(
    ui: &mut egui::Ui,
    store: &TraceStore,
    selected: Option<ConnectionId>,
) -> Option<Option<ConnectionId>> {
    let mut pick = None;
    egui::ScrollArea::vertical()
        .id_salt("trace_assoc_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let all = format!("All associations ({} events)", store.events().len());
            if ui.selectable_label(selected.is_none(), all).clicked() {
                pick = Some(None);
            }
            ui.separator();
            if store.connections().is_empty() && store.finished() {
                ui.label(
                    RichText::new("No DICOM associations in this capture.")
                        .italics()
                        .color(ui.visuals().weak_text_color()),
                );
            }
            for conn in store.connections() {
                let id = conn.meta.id;
                let (title, color, note) = describe(ui, conn);
                let a = conn.association();
                let mut text = egui::text::LayoutJob::default();
                // Wrap to the panel instead of widening it.
                text.wrap.max_width = ui.available_width();
                text.wrap.break_anywhere = true;
                text.append(
                    &title,
                    0.0,
                    egui::TextFormat {
                        color,
                        font_id: egui::FontId::proportional(13.0),
                        ..Default::default()
                    },
                );
                text.append(
                    &format!(
                        "\n{} → {}  {}  ({} ops, {} failed)",
                        conn.meta.client,
                        conn.meta.server,
                        clock(conn.meta.opened_at),
                        conn.stats.requests,
                        conn.stats.failed
                    ),
                    0.0,
                    egui::TextFormat {
                        color: ui.visuals().weak_text_color(),
                        font_id: egui::FontId::proportional(11.0),
                        ..Default::default()
                    },
                );
                let resp = ui.selectable_label(selected == Some(id), text);
                let resp = resp.on_hover_text(format!(
                    "{note}\nCalling AE: {}\nCalled AE: {}\n{}",
                    a.calling_ae.as_deref().unwrap_or("—"),
                    a.called_ae.as_deref().unwrap_or("—"),
                    conn.meta
                        .closed
                        .map(|(_, r)| r.describe())
                        .unwrap_or("connection still open"),
                ));
                if resp.clicked() {
                    pick = Some(Some(id));
                }
            }
        });
    pick
}

/// Title, colour and a one-line outcome for an association.
fn describe(ui: &egui::Ui, conn: &Connection) -> (String, Color32, &'static str) {
    let a = conn.association();
    let title = format!(
        "#{} {} → {}",
        conn.meta.id.0,
        a.calling_ae.as_deref().unwrap_or("?"),
        a.called_ae.as_deref().unwrap_or("?")
    );
    let ok = Color32::from_rgb(90, 180, 90);
    let open = conn
        .meta
        .closed
        .is_none_or(|(_, r)| r == CloseReason::EndOfCapture);
    let (color, note) = if a.desynced {
        (
            ui.visuals().warn_fg_color,
            "Packets missing from the capture",
        )
    } else {
        match a.state {
            AssociationState::Rejected => (ui.visuals().error_fg_color, "Association rejected"),
            AssociationState::Aborted => (ui.visuals().error_fg_color, "Association aborted"),
            AssociationState::Released => (ok, "Released normally"),
            AssociationState::Accepted if open => (ui.visuals().hyperlink_color, "Still open"),
            AssociationState::Accepted => (
                ui.visuals().warn_fg_color,
                "Connection closed without release",
            ),
            AssociationState::Requested if open => (
                ui.visuals().hyperlink_color,
                "Waiting for the acceptor's answer",
            ),
            AssociationState::Requested => (
                ui.visuals().error_fg_color,
                "Connection closed before the association was answered",
            ),
            AssociationState::Unknown => (
                ui.visuals().weak_text_color(),
                "Capture started mid-association: no negotiation seen",
            ),
        }
    };
    (title, color, note)
}
