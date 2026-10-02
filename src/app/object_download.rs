//! Retrieve one RT object for a viewer tab, reporting its download to the tab
//! as it arrives (`MprViewer::object_downloads`).

use crate::app::types::TabId;
use std::sync::mpsc;

use dicom_object::DefaultDicomObject;

use crate::backend::{BackendError, DicomBackend, RetrieveRef, TransferMeter};
use crate::model::ObjectDownload;

use super::types::TaskResult;

/// Where a download's progress goes: the tab it is for.
pub(super) struct DownloadReport<'a> {
    pub tab_id: TabId,
    pub tx: &'a mpsc::Sender<TaskResult>,
    pub ctx: &'a egui::Context,
}

/// Retrieve `item` in full, shown on the report's tab as `label` from the
/// moment it is requested until it has arrived or failed.
///
/// Goes through the metered batch path, so backends that can see their
/// transfer report bytes and rate; the others still show the line, without
/// numbers, for as long as the retrieve takes.
pub(super) fn retrieve_reporting(
    backend: &dyn DicomBackend,
    item: &RetrieveRef,
    label: &str,
    report: &DownloadReport,
) -> Result<DefaultDicomObject, BackendError> {
    let sender = {
        let (tx, ctx) = (report.tx.clone(), report.ctx.clone());
        let (tab_id, sop_uid) = (report.tab_id, item.sop_uid.clone());
        move |download: Option<ObjectDownload>| {
            let msg = TaskResult::ObjectDownload {
                tab_id,
                sop_uid: sop_uid.clone(),
                download,
            };
            if tx.send(msg).is_ok() {
                ctx.request_repaint();
            }
        }
    };
    let start = ObjectDownload {
        label: label.to_owned(),
        bytes: 0,
        expected: 0,
        bytes_per_sec: 0.0,
    };
    sender(Some(start.clone()));

    let meter = {
        let sender = sender.clone();
        TransferMeter::new(1, move |s| {
            sender(Some(ObjectDownload {
                bytes: s.bytes,
                expected: s.expected,
                bytes_per_sec: s.bytes_per_sec,
                ..start.clone()
            }))
        })
    };
    let mut object = None;
    let batch = backend.get_instance_objects_metered(
        std::slice::from_ref(item),
        None,
        &meter,
        &mut |out| object = Some(out.object),
    );
    sender(None);
    match (object, batch) {
        (Some(result), _) => result,
        (None, Err(e)) => Err(e),
        (None, Ok(())) => Err(BackendError("the archive returned nothing".to_owned())),
    }
}
