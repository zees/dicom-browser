//! Background worker for the Delete / Delete-tree flow.
//!
//! Moves the selected instances to the OS recycle bin and removes their index
//! rows (via [`DeleteCapable::delete_instances`]), reporting progress to the
//! confirmation tab (`DeleteMsg`) and completion to the app (`TaskResult`).

use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::backend::delete::DeleteCapable;
use crate::ui::delete_tab::DeleteMsg;

use super::types::TaskResult;

pub fn run_delete_worker(
    delete_backend: Arc<dyn DeleteCapable>,
    sop_uids: Vec<String>,
    tab_tx: Sender<DeleteMsg>,
    task_tx: Sender<TaskResult>,
    ctx: egui::Context,
) {
    let mut on_progress = |done, total| {
        let _ = tab_tx.send(DeleteMsg::Progress { done, total });
        ctx.request_repaint();
    };

    match delete_backend.delete_instances(&sop_uids, &mut on_progress) {
        Ok(report) => {
            let deleted = report.deleted.len();
            let failed = report.failed.len();
            let _ = tab_tx.send(DeleteMsg::Done { deleted, failed });
            let _ = task_tx.send(TaskResult::DeleteDone { deleted, failed });
        }
        Err(e) => {
            let _ = tab_tx.send(DeleteMsg::Error(e.0.clone()));
            // Files may have been trashed before the DB step failed; refresh so
            // the tree reflects whatever actually happened on disk.
            let _ = task_tx.send(TaskResult::DeleteDone {
                deleted: 0,
                failed: sop_uids.len(),
            });
        }
    }
    ctx.request_repaint();
}
