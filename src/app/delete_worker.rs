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

/// How many distinct failure messages the tab shows before deferring to the log.
const MAX_REASONS: usize = 5;

/// The distinct failure messages of a report, in encounter order. A batch that
/// fails usually fails for one reason (an unreachable server, deletion switched
/// off), so the list is short; a genuinely heterogeneous failure is truncated
/// with a pointer to the log rather than flooding the tab.
fn distinct_reasons(failed: &[(String, String)]) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    for (_, msg) in failed {
        if reasons.iter().any(|r| r == msg) {
            continue;
        }
        if reasons.len() == MAX_REASONS {
            reasons.push(format!(
                "(further, different errors omitted — see the log for all {} failures)",
                failed.len()
            ));
            break;
        }
        reasons.push(msg.clone());
    }
    reasons
}

/// `instance_cache` is the store and archive key this archive's retrievals are
/// cached under, if they are: what was deleted on the archive is dropped from
/// it too (plan-50 §4.5).
pub fn run_delete_worker(
    delete_backend: Arc<dyn DeleteCapable>,
    instance_cache: Option<(crate::instance_cache::InstanceCache, String)>,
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
            if let Some((cache, key)) = &instance_cache {
                cache.forget_instances(key, &report.deleted);
            }
            let deleted = report.deleted.len();
            let failed = report.failed.len();
            let _ = tab_tx.send(DeleteMsg::Done {
                deleted,
                failed,
                reasons: distinct_reasons(&report.failed),
            });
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

#[cfg(test)]
mod tests {
    use super::{MAX_REASONS, distinct_reasons};

    fn failures(msgs: &[&str]) -> Vec<(String, String)> {
        msgs.iter()
            .enumerate()
            .map(|(i, m)| (format!("sop{i}"), (*m).to_owned()))
            .collect()
    }

    /// The common case: every instance failed for the same reason (a server
    /// that answers 405 to each request), which must be stated once.
    #[test]
    fn one_shared_cause_is_reported_once() {
        let failed = failures(&["HTTP 405"; 40]);
        assert_eq!(distinct_reasons(&failed), vec!["HTTP 405".to_owned()]);
    }

    #[test]
    fn distinct_causes_keep_encounter_order() {
        let failed = failures(&["a", "b", "a", "c"]);
        assert_eq!(distinct_reasons(&failed), vec!["a", "b", "c"]);
    }

    #[test]
    fn heterogeneous_failures_are_truncated_with_a_pointer_to_the_log() {
        let msgs: Vec<String> = (0..MAX_REASONS + 3).map(|i| format!("err{i}")).collect();
        let failed = failures(&msgs.iter().map(String::as_str).collect::<Vec<_>>());
        let reasons = distinct_reasons(&failed);
        assert_eq!(reasons.len(), MAX_REASONS + 1);
        assert_eq!(reasons[..MAX_REASONS], msgs[..MAX_REASONS]);
        assert!(reasons[MAX_REASONS].contains(&format!("{} failures", MAX_REASONS + 3)));
    }

    /// Exactly `MAX_REASONS` distinct causes fit — nothing was omitted, so no
    /// "see the log" line may be appended.
    #[test]
    fn exactly_max_reasons_is_not_truncated() {
        let msgs: Vec<String> = (0..MAX_REASONS).map(|i| format!("err{i}")).collect();
        let mut all = msgs.clone();
        all.extend(msgs.clone()); // repeats must not trip the cap
        let failed = failures(&all.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(distinct_reasons(&failed), msgs);
    }
}
