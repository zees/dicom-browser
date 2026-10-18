//! DICOM Trace (plan-65 P1): decodes a capture file into a trace tab.
//!
//! The `dicom_trace` pipeline runs on its own thread; a forwarder thread here
//! relays its batches as `TaskResult::TraceBatch`, addressed by `TabId`, and
//! stops the pipeline once the tab closes (its `CancelOnDrop` fires).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use dicom_trace::{PcapFileSource, TraceConfig, TraceSession};

use super::DicomBrowserApp;
use super::tab_ids::CancelOnDrop;
use super::temp_dir::TempDirGuard;
use super::types::{TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::config::Connection;
use crate::ui::trace_view::{TraceAction, TraceViewer};

impl DicomBrowserApp {
    /// *Tools → DICOM Trace → Open Capture File…*, or a pcap/pcapng file
    /// opened like any other file.
    pub(super) fn open_trace_file(&mut self, path: PathBuf) {
        if let Some(idx) = self.instance_tabs.iter().position(
            |t| matches!(&t.content, TabContent::Trace { viewer, .. } if viewer.source() == path),
        ) {
            self.active_tab = idx;
            self.show_viewer = true;
            return;
        }
        let source = match PcapFileSource::open(&path) {
            Ok(s) => s,
            Err(e) => {
                self.status = format!("Could not open capture {}: {e}", path.display());
                return;
            }
        };
        // Captured instances carry patient data: a private directory,
        // deleted with the tab (plan-65 R4).
        let spill_dir =
            std::env::temp_dir().join(format!("dicom-browser-trace-{}", uuid::Uuid::new_v4()));
        let spill = match super::pdf_external::create_private_dir(&spill_dir) {
            Ok(()) => Some(Arc::new(TempDirGuard {
                path: spill_dir.clone(),
            })),
            Err(e) => {
                log::warn!("trace: no spill directory ({e}); instances stay in memory");
                None
            }
        };
        let cfg = TraceConfig {
            dicom_ports: self.trace_ports(),
            spill_dir: spill.as_ref().map(|g| g.path.clone()),
            ..Default::default()
        };
        let (handle, rx) = match TraceSession::start(Box::new(source), cfg) {
            Ok(r) => r,
            Err(e) => {
                self.status = format!("Could not start decoding {}: {e}", path.display());
                return;
            }
        };
        self.record_recent_local_file(
            &path,
            Some(&super::recent_items::RecentItemMetadata::for_local_path(
                &path,
            )),
        );

        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Trace".to_owned());
        let (idx, tab_id) = self.push_tab(ViewerTabInit {
            label: format!("Trace {label}"),
            detail: Some(format!("DICOM trace of {}", path.display())),
            content: TabContent::Trace {
                viewer: Box::new(TraceViewer::new(path.clone())),
                _spill: spill.clone(),
            },
            origin_address: String::new(),
            group: TabGroup::Misc,
        });
        self.active_tab = idx;
        self.show_viewer = true;
        self.status = format!("Decoding {}…", path.display());

        let cancel = Arc::new(AtomicBool::new(false));
        self.tab_pending
            .workers
            .insert(tab_id, CancelOnDrop(Arc::clone(&cancel)));
        let tx = self.task_tx.clone();
        let ctx = self.egui_ctx.clone();
        std::thread::Builder::new()
            .name("dicom-trace-forward".into())
            .spawn(move || forward(handle, rx, tab_id, tx, ctx, cancel, spill))
            .map_err(|e| log::error!("trace: could not spawn forwarder: {e}"))
            .ok();
    }

    /// Ports on which a stream joined mid-way is taken for DIMSE: the
    /// defaults plus every port of the configured DIMSE connections.
    fn trace_ports(&self) -> Vec<u16> {
        let mut ports = dicom_trace::DEFAULT_DICOM_PORTS.to_vec();
        for conn in &self.address_bar.history {
            if let Connection::Dimse(cfg) = conn {
                ports.extend(port_of(&cfg.address));
                ports.extend(cfg.move_port);
            }
        }
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// Applies decoded traffic to its tab; dropped if the tab has closed.
    pub(super) fn on_trace_batch(&mut self, tab_id: TabId, batch: dicom_trace::EventBatch) {
        let finished = batch.finished;
        let Some(tab) = super::tab_ids::tab_mut(&mut self.instance_tabs, tab_id) else {
            return;
        };
        let TabContent::Trace { viewer, .. } = &mut tab.content else {
            return;
        };
        let within_budget = viewer.ingest(batch);
        let summary = format!(
            "{}: {} associations, {} events",
            viewer.source().display(),
            viewer.store.connections().len(),
            viewer.store.events().len()
        );
        if !within_budget {
            // Stops the pipeline; what was decoded stays on screen.
            self.tab_pending.workers.remove(&tab_id);
            self.status = format!("{summary} — event limit reached, decoding stopped");
        } else if finished {
            self.tab_pending.workers.remove(&tab_id);
            self.status = format!("Decoded {summary}");
        }
    }

    /// A trace tab's request (*Open in browser*, *Save as…*).
    pub(super) fn handle_trace_action(&mut self, action: TraceAction) {
        match action {
            TraceAction::OpenInstance(path) => self.open_captured_instance(path),
            TraceAction::SaveInstance {
                path,
                suggested_name,
            } => {
                let Some(target) = rfd::FileDialog::new()
                    .set_file_name(&suggested_name)
                    .add_filter("DICOM", &["dcm"])
                    .save_file()
                else {
                    return;
                };
                self.status = match std::fs::copy(&path, &target) {
                    Ok(_) => format!("Saved {}", target.display()),
                    Err(e) => format!("Could not save {}: {e}", target.display()),
                };
            }
        }
    }
}

/// `AET@host:port` → port.
fn port_of(address: &str) -> Option<u16> {
    address
        .rsplit('@')
        .next()?
        .rsplit(':')
        .next()?
        .trim()
        .parse()
        .ok()
}

fn forward(
    mut handle: dicom_trace::TraceHandle,
    rx: mpsc::Receiver<dicom_trace::EventBatch>,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
    cancel: Arc<AtomicBool>,
    // Held until the pipeline has stopped, so the directory is never deleted
    // under a spill write; the tab holds it as long as it shows the trace.
    _spill: Option<Arc<TempDirGuard>>,
) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(batch) => {
                let finished = batch.finished;
                if tx
                    .send(TaskResult::TraceBatch {
                        tab_id,
                        batch: Box::new(batch),
                    })
                    .is_err()
                {
                    break;
                }
                ctx.request_repaint();
                if finished {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    handle.stop();
}

/// Whether `path` is a pcap/pcapng capture rather than a DICOM file.
pub(super) fn is_capture_file(path: &Path) -> bool {
    dicom_trace::is_capture_file(path)
}

#[cfg(test)]
mod tests {
    use super::port_of;

    #[test]
    fn ports_from_dimse_addresses() {
        assert_eq!(port_of("ORTHANC@localhost:4242"), Some(4242));
        assert_eq!(port_of("pacs.example.org:104"), Some(104));
        assert_eq!(port_of("AE@host"), None);
    }
}
