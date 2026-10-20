//! Statistics view (plan-65 §7): per operation type, final statuses, and
//! per association.

use std::time::Duration;

use dicom_trace::peers::peer_name;
use dicom_trace::stats::TraceStatistics;
use dicom_trace::{ConnectionId, KnownPeer, TraceStore};
use egui::RichText;

use super::{bytes_label, status_color};

/// Returns an association the user picked.
pub(super) fn show(
    ui: &mut egui::Ui,
    store: &TraceStore,
    peers: &[KnownPeer],
    stats: &TraceStatistics,
) -> Option<ConnectionId> {
    let mut pick = None;
    egui::ScrollArea::both()
        .id_salt("trace_stats_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.heading("Operations");
            if stats.ops.is_empty() {
                ui.label(RichText::new("No DIMSE requests decoded.").italics().weak());
            } else {
                operations(ui, stats);
            }
            ui.add_space(12.0);
            ui.heading("Final statuses");
            if stats.statuses.is_empty() {
                ui.label(
                    RichText::new("No final responses decoded.")
                        .italics()
                        .weak(),
                );
            } else {
                statuses(ui, stats);
            }
            ui.add_space(12.0);
            ui.heading("Associations");
            pick = associations(ui, store, peers, stats);
        });
    pick
}

fn ms(d: Option<Duration>) -> String {
    d.map(|d| format!("{:.1} ms", d.as_secs_f64() * 1e3))
        .unwrap_or_else(|| "—".to_owned())
}

fn operations(ui: &mut egui::Ui, stats: &TraceStatistics) {
    let error = ui.visuals().error_fg_color;
    let warn = ui.visuals().warn_fg_color;
    egui::Grid::new("trace_stats_ops")
        .striped(true)
        .num_columns(9)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            for h in [
                "Operation",
                "Requests",
                "Answered",
                "Failed",
                "Warnings",
                "Dataset bytes",
                "RTT min",
                "RTT median",
                "RTT max",
            ] {
                ui.strong(h);
            }
            ui.end_row();
            for o in &stats.ops {
                ui.label(o.op.name());
                ui.label(o.requests.to_string());
                ui.label(o.answered.to_string())
                    .on_hover_text("Requests whose final response is in the capture");
                let colored = |n: usize, c| {
                    let t = RichText::new(n.to_string());
                    if n > 0 { t.color(c) } else { t }
                };
                ui.label(colored(o.failed, error));
                ui.label(colored(o.warnings, warn));
                ui.label(if o.dataset_bytes > 0 {
                    bytes_label(o.dataset_bytes)
                } else {
                    String::new()
                });
                ui.label(ms(o.rtt_min));
                ui.label(ms(o.rtt_median));
                ui.label(ms(o.rtt_max));
                ui.end_row();
            }
        });
}

fn statuses(ui: &mut egui::Ui, stats: &TraceStatistics) {
    egui::Grid::new("trace_stats_status")
        .striped(true)
        .num_columns(3)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            ui.strong("Operation");
            ui.strong("Status");
            ui.strong("Count");
            ui.end_row();
            for s in &stats.statuses {
                ui.label(s.op.name());
                ui.label(RichText::new(&s.info.text).color(status_color(ui, s.info.category)));
                ui.label(s.count.to_string());
                ui.end_row();
            }
        });
}

fn associations(
    ui: &mut egui::Ui,
    store: &TraceStore,
    peers: &[KnownPeer],
    stats: &TraceStatistics,
) -> Option<ConnectionId> {
    let mut pick = None;
    let error = ui.visuals().error_fg_color;
    egui::Grid::new("trace_stats_assoc")
        .striped(true)
        .num_columns(8)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            for h in [
                "Association",
                "Duration",
                "Requests",
                "Failed",
                "Operations",
                "Bytes →",
                "Bytes ←",
                "Throughput",
            ] {
                ui.strong(h);
            }
            ui.end_row();
            for a in &stats.associations {
                let Some(conn) = store.connection(a.id) else {
                    continue;
                };
                let assoc = conn.association();
                let mut name = format!(
                    "#{} {} → {}",
                    a.id.0,
                    assoc.calling_ae.as_deref().unwrap_or("?"),
                    assoc.called_ae.as_deref().unwrap_or("?")
                );
                if let Some(tag) = peer_name(peers, conn) {
                    name += &format!("  [{tag}]");
                }
                if ui
                    .link(name)
                    .on_hover_text("Show this association's events")
                    .clicked()
                {
                    pick = Some(a.id);
                }
                ui.label(format!("{:.3} s", a.duration.as_secs_f64()));
                ui.label(a.requests.to_string());
                let failed = RichText::new(a.failed.to_string());
                ui.label(if a.failed > 0 {
                    failed.color(error)
                } else {
                    failed
                });
                let ops: Vec<String> = a
                    .ops
                    .iter()
                    .map(|(op, n)| format!("{n}× {}", op.name()))
                    .collect();
                ui.label(ops.join(", "));
                ui.label(bytes_label(a.bytes[0]))
                    .on_hover_text("Requestor → acceptor");
                ui.label(bytes_label(a.bytes[1]))
                    .on_hover_text("Acceptor → requestor");
                ui.label(
                    a.throughput
                        .map(|t| format!("{}/s", bytes_label(t as u64)))
                        .unwrap_or_else(|| "—".to_owned()),
                );
                ui.end_row();
            }
        });
    pick
}
