//! Connection list: one entry per association or HTTP connection, coloured
//! by outcome, C-MOVE store sub-associations nested under the association
//! of their C-MOVE, and tagged with the configured connection they reached.

use std::collections::HashMap;

use dicom_trace::peers::peer_name;
use dicom_trace::{
    AssociationState, CloseReason, Connection, ConnectionBody, ConnectionId, KnownPeer, TraceStore,
};
use egui::{Color32, RichText};

use super::clock;

/// Returns the new selection when the user picked an entry (`Some(None)` =
/// all connections).
pub(super) fn show(
    ui: &mut egui::Ui,
    store: &TraceStore,
    peers: &[KnownPeer],
    selected: Option<ConnectionId>,
) -> Option<Option<ConnectionId>> {
    let mut pick = None;
    egui::ScrollArea::vertical()
        .id_salt("trace_assoc_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let all = format!("All connections ({} events)", store.events().len());
            if ui.selectable_label(selected.is_none(), all).clicked() {
                pick = Some(None);
            }
            ui.separator();
            if store.connections().is_empty() && store.finished() {
                ui.label(
                    RichText::new("No DICOM associations or HTTP traffic in this capture.")
                        .italics()
                        .color(ui.visuals().weak_text_color()),
                );
            }
            for (i, depth) in tree_order(store) {
                let conn = &store.connections()[i];
                if let Some(id) = entry(ui, store, peers, conn, depth, selected) {
                    pick = Some(Some(id));
                }
            }
        });
    pick
}

/// Connection positions in display order with their nesting depth: each
/// association followed by its C-MOVE sub-associations. Display-only; the
/// store's order is untouched.
fn tree_order(store: &TraceStore) -> Vec<(usize, usize)> {
    let conns = store.connections();
    let pos: HashMap<ConnectionId, usize> = conns
        .iter()
        .enumerate()
        .map(|(i, c)| (c.meta.id, i))
        .collect();
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut roots = Vec::new();
    for (i, c) in conns.iter().enumerate() {
        match store
            .move_parent(c.meta.id)
            .and_then(|(t, _)| pos.get(&t.connection))
        {
            Some(&parent) if parent != i => children.entry(parent).or_default().push(i),
            _ => roots.push(i),
        }
    }
    let mut out = Vec::with_capacity(conns.len());
    let mut seen = vec![false; conns.len()];
    let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&i| (i, 0)).collect();
    loop {
        while let Some((i, depth)) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            out.push((i, depth));
            if let Some(kids) = children.get(&i) {
                stack.extend(kids.iter().rev().map(|&k| (k, depth + 1)));
            }
        }
        // Parent links that form a cycle (a garbled capture) have no root;
        // show them at the top level rather than not at all.
        match seen.iter().position(|s| !s) {
            Some(i) => stack.push((i, 0)),
            None => break,
        }
    }
    out
}

fn entry(
    ui: &mut egui::Ui,
    store: &TraceStore,
    peers: &[KnownPeer],
    conn: &Connection,
    depth: usize,
    selected: Option<ConnectionId>,
) -> Option<ConnectionId> {
    let id = conn.meta.id;
    let (title, color, note) = describe(ui, conn);
    let indent = 14.0 * depth as f32;
    let mut text = egui::text::LayoutJob::default();
    // Wrap to the panel instead of widening it.
    text.wrap.max_width = ui.available_width() - indent;
    text.wrap.break_anywhere = true;
    let font = |size: f32| egui::FontId::proportional(size);
    if depth > 0 {
        text.append(
            "↳ ",
            0.0,
            egui::TextFormat {
                color: ui.visuals().weak_text_color(),
                font_id: font(13.0),
                ..Default::default()
            },
        );
    }
    text.append(
        &title,
        0.0,
        egui::TextFormat {
            color,
            font_id: font(13.0),
            ..Default::default()
        },
    );
    let tag = peer_name(peers, conn);
    if let Some(tag) = tag {
        text.append(
            &format!("  [{tag}]"),
            0.0,
            egui::TextFormat {
                color: ui.visuals().strong_text_color(),
                font_id: font(12.0),
                ..Default::default()
            },
        );
    }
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
            font_id: font(11.0),
            ..Default::default()
        },
    );
    let closed = conn
        .meta
        .closed
        .map(|(_, r)| r.describe())
        .unwrap_or("connection still open");
    let or_dash = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".to_owned());
    let mut hover = match &conn.body {
        ConnectionBody::Dimse(a) => format!(
            "{note}\nCalling AE: {}\nCalled AE: {}\n{closed}",
            or_dash(&a.calling_ae),
            or_dash(&a.called_ae),
        ),
        ConnectionBody::Http(h) => format!(
            "{note}\nHost: {}\nUser agent: {}\nServer: {}\n{closed}",
            or_dash(&h.host),
            or_dash(&h.user_agent),
            or_dash(&h.server_software),
        ),
    };
    if let Some(tag) = tag {
        hover += &format!("\nServer matches the configured connection \"{tag}\"");
    }
    if let Some((t, confirmed)) = store.move_parent(id) {
        hover += &format!(
            "\nStore sub-association of C-MOVE message {} on association #{} ({})",
            t.message_id,
            t.connection.0,
            if confirmed {
                "confirmed by Move Originator"
            } else {
                "inferred from the Move Destination"
            }
        );
    }
    let resp = ui
        .horizontal(|ui| {
            ui.add_space(indent);
            ui.selectable_label(selected == Some(id), text)
        })
        .inner
        .on_hover_text(hover);
    resp.clicked().then_some(id)
}

/// Title, colour and a one-line outcome for a connection.
fn describe(ui: &egui::Ui, conn: &Connection) -> (String, Color32, &'static str) {
    let title = conn.label();
    let ok = Color32::from_rgb(90, 180, 90);
    let open = conn
        .meta
        .closed
        .is_none_or(|(_, r)| r == CloseReason::EndOfCapture);
    let (color, note) = if conn.desynced() {
        (
            ui.visuals().warn_fg_color,
            "Packets missing from the capture",
        )
    } else {
        match &conn.body {
            ConnectionBody::Http(_) => http_outcome(ui, conn, open, ok),
            ConnectionBody::Dimse(a) => association_outcome(ui, a.state, open, ok),
        }
    };
    (title, color, note)
}

fn http_outcome(
    ui: &egui::Ui,
    conn: &Connection,
    open: bool,
    ok: Color32,
) -> (Color32, &'static str) {
    match conn.meta.closed {
        _ if open => (ui.visuals().hyperlink_color, "HTTP connection, still open"),
        Some((_, CloseReason::Rst)) => (ui.visuals().warn_fg_color, "HTTP connection, reset"),
        _ => (ok, "HTTP connection, closed"),
    }
}

fn association_outcome(
    ui: &egui::Ui,
    state: AssociationState,
    open: bool,
    ok: Color32,
) -> (Color32, &'static str) {
    match state {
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
}
