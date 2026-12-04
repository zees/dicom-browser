//! *Select with references…* (plan-78 §4.2): collect the outgoing-reference
//! closure of a selection tab's seeds from the local index, off the UI thread.
//! A Shift-drop between tree panes (plan-81 §5.4) collects the same closure
//! for its confirmation popup.

use super::spawn::{WorkerCtx, spawn_task};
use std::sync::Arc;

use crate::backend::reference_closure::ClosureOptions;
use crate::backend::references::ReferenceQueryable;

use super::types::{TabId, TaskResult};

/// Who asked for a closure, so the result finds its way back — or is dropped
/// when the asker is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosureTarget {
    /// A *Select with references…* tab.
    SelectionTab(TabId),
    /// The confirmation of a Shift-drop, by its collection id.
    Drop(u64),
}

/// Collect the closure of `seeds` and send it to `target` as
/// [`TaskResult::ReferenceClosureReady`]. All index lookups, so cheap enough
/// to re-run whenever the user toggles *Complete image series*.
pub(super) fn spawn_reference_closure(
    references: Arc<dyn ReferenceQueryable>,
    seeds: Vec<String>,
    complete_image_series: bool,
    target: ClosureTarget,
    wctx: WorkerCtx,
) {
    spawn_task("reference-closure", wctx, move || {
        let opts = ClosureOptions {
            complete_image_series,
        };
        let result = references.outgoing_closure(&seeds, &opts).map_err(|e| {
            log::warn!("[APP] references: collecting the closure failed: {e}");
            e.0
        });
        if let Ok(c) = &result {
            log::info!(
                "[APP] references: {} seed(s) → {} member(s), {} missing, {} of another patient",
                seeds.len(),
                c.members.len(),
                c.missing.len(),
                c.other_patient.len()
            );
        }
        TaskResult::ReferenceClosureReady {
            target,
            complete_image_series,
            result,
        }
    });
}
