//! Background worker for the Delete / Delete-tree flow.
//!
//! Removes the confirmed instances via [`DeleteCapable::delete_instances`]
//! (recycle bin + index rows on the filesystem backend, non-standard DELETE
//! requests on DICOMweb), reporting progress to the confirmation tab
//! (`DeleteMsg`) and completion to the app (`TaskResult`).

use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::backend::delete::DeleteCapable;
use crate::ui::delete_tab::{ConfirmedDelete, DeleteMsg};

use super::types::TaskResult;

pub fn run_delete_worker(
    delete_backend: Arc<dyn DeleteCapable>,
    browser_id: u64,
    request: ConfirmedDelete,
    tab_tx: Sender<DeleteMsg>,
    task_tx: Sender<TaskResult>,
    ctx: egui::Context,
) {
    let mut on_progress = |done, total| {
        let _ = tab_tx.send(DeleteMsg::Progress { done, total });
        ctx.request_repaint();
    };

    match delete_backend.delete_instances(
        &request.checked,
        &request.all,
        request.max_cover,
        &mut on_progress,
    ) {
        Ok(report) => {
            let deleted = report.deleted.len();
            let failed = report.failed.len();
            let _ = tab_tx.send(DeleteMsg::Done { deleted, failed });
            let _ = task_tx.send(TaskResult::DeleteDone {
                browser_id,
                deleted,
                failed,
            });
        }
        Err(e) => {
            let _ = tab_tx.send(DeleteMsg::Error(e.0.clone()));
            // Part of the set may have been removed before the failure; refresh
            // so the tree reflects whatever actually happened.
            let _ = task_tx.send(TaskResult::DeleteDone {
                browser_id,
                deleted: 0,
                failed: request.checked.len(),
            });
        }
    }
    ctx.request_repaint();
}
