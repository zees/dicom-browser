//! *Select with references…* (plan-78 §4.2): collect the outgoing-reference
//! closure of a selection tab's seeds from the local index, off the UI thread.

use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::backend::reference_closure::ClosureOptions;
use crate::backend::references::ReferenceQueryable;

use super::types::{TabId, TaskResult};

/// Collect the closure of `seeds` and send it to selection tab `tab` as
/// [`TaskResult::ReferenceClosureReady`]. All index lookups, so cheap enough
/// to re-run whenever the user toggles *Complete image series*.
pub(super) fn spawn_reference_closure(
    references: Arc<dyn ReferenceQueryable>,
    seeds: Vec<String>,
    complete_image_series: bool,
    tab: TabId,
    tx: Sender<TaskResult>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || {
        let opts = ClosureOptions {
            complete_image_series,
        };
        let result = references.outgoing_closure(&seeds, &opts).map_err(|e| {
            log::warn!("[APP] select with references: collecting the closure failed: {e}");
            e.0
        });
        if let Ok(c) = &result {
            log::info!(
                "[APP] select with references: {} seed(s) → {} member(s), {} missing, {} of another patient",
                seeds.len(),
                c.members.len(),
                c.missing.len(),
                c.other_patient.len()
            );
        }
        let _ = tx.send(TaskResult::ReferenceClosureReady {
            tab,
            complete_image_series,
            result,
        });
        ctx.request_repaint();
    });
}
