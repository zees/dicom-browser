//! DICOM Trace (plan-65): decodes a capture file, or captures live, into a
//! trace tab.
//!
//! The `dicom_trace` pipeline runs on its own thread; a forwarder thread here
//! relays its batches as `TaskResult::TraceBatch`, addressed by `TabId`, and
//! stops the pipeline once the tab closes or *Stop* is pressed (the tab's
//! `CancelOnDrop` fires). A live capture's interface is opened on the
//! forwarder thread, so a slow driver never blocks the UI.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use dicom_trace::{
    EventBatch, LiveAvailability, LiveConfig, LiveSource, PcapFileSource, TraceConfig, TraceHandle,
    TraceSession,
};

use super::DicomBrowserApp;
use super::tab_ids::CancelOnDrop;
use super::temp_dir::TempDirGuard;
use super::types::{TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::config::{AppSettings, Connection};
use crate::ui::trace_view::{TraceAction, TraceViewer};

/// A failed probe is repeated at most this often (Tools menu opened).
const REPROBE_AFTER: Duration = Duration::from_secs(5);
/// How long a stopping pipeline may take to hand over its final batch.
const STOP_DRAIN: Duration = Duration::from_secs(5);

/// What the forwarder runs: an already started session (files), or one it
/// starts itself (live capture: opening the interface may take a while).
enum Start {
    Ready(TraceHandle, mpsc::Receiver<EventBatch>),
    Live(LiveConfig, TraceConfig),
}

impl DicomBrowserApp {
    /// *Tools → DICOM Trace → Open Capture File…*, or a pcap/pcapng file
    /// opened like any other file.
    pub(super) fn open_trace_file(&mut self, path: PathBuf) {
        if let Some(idx) = self.instance_tabs.iter().position(|t| {
            matches!(&t.content, TabContent::Trace { viewer, .. } if viewer.source() == Some(&path))
        }) {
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
        let spill = new_spill_dir();
        let cfg = self.trace_config(&spill);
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
        self.spawn_forwarder(tab_id, Start::Ready(handle, rx), spill);
    }

    /// *Tools → DICOM Trace → Live Capture…*: a tab at its capture setup bar
    /// (or the guidance, when capture rights are missing).
    pub(super) fn open_live_trace_tab(&mut self) {
        let saved = AppSettings::load_or_default().trace_live;
        let ports = self
            .trace_ports()
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let (idx, _) = self.push_tab(ViewerTabInit {
            label: "Live capture".to_owned(),
            detail: Some("DICOM trace, live capture".to_owned()),
            content: TabContent::Trace {
                viewer: Box::new(TraceViewer::new_live(
                    self.trace_live.clone(),
                    &saved,
                    ports,
                )),
                _spill: None,
            },
            origin_address: String::new(),
            group: TabGroup::Misc,
        });
        self.active_tab = idx;
        self.show_viewer = true;
    }

    /// *Tools → DICOM Trace → Live Capture…*, enabled per the probe
    /// (plan-65 §6.3): disabled with what to install when no library loads,
    /// enabled (opening the rights guidance) when only rights are missing.
    pub(super) fn live_capture_menu_item(&mut self, ui: &mut egui::Ui) {
        let (enabled, hover) = match &self.trace_live {
            None => (false, "Checking for libpcap / Npcap…".to_owned()),
            Some(LiveAvailability::Unavailable { reason }) => (false, reason.clone()),
            Some(LiveAvailability::NeedsRights { .. }) => (
                true,
                "Capture rights are missing; the tab explains how to grant them".to_owned(),
            ),
            Some(LiveAvailability::Available { version, .. }) => (
                true,
                format!("Capture DICOM traffic on a network interface ({version})"),
            ),
        };
        let button = ui.add_enabled(enabled, egui::Button::new("Live Capture..."));
        let button = if enabled {
            button.on_hover_text(hover)
        } else {
            button.on_disabled_hover_text(hover)
        };
        if button.clicked() {
            self.open_live_trace_tab();
            ui.close();
        }
    }

    /// Probes libpcap/Npcap and capture rights on a background thread.
    pub(super) fn start_trace_probe(&mut self) {
        if self.trace_probe_running {
            return;
        }
        self.trace_probe_running = true;
        self.trace_probe = Some(Instant::now());
        let tx = self.task_tx.clone();
        let ctx = self.egui_ctx.clone();
        std::thread::Builder::new()
            .name("dicom-trace-probe".into())
            .spawn(move || {
                let _ = tx.send(TaskResult::TraceLiveProbed(dicom_trace::live::probe()));
                ctx.request_repaint();
            })
            .map_err(|e| log::error!("trace: could not spawn probe: {e}"))
            .ok();
    }

    /// The *Tools* menu is open: retry a failed probe, so installing the
    /// library or granting rights takes effect without a restart.
    pub(super) fn reprobe_trace_if_stale(&mut self) {
        let failed = !matches!(self.trace_live, Some(LiveAvailability::Available { .. }));
        let stale = self
            .trace_probe
            .is_none_or(|t| t.elapsed() >= REPROBE_AFTER);
        if failed && stale {
            self.start_trace_probe();
        }
    }

    pub(super) fn on_trace_live_probed(&mut self, a: LiveAvailability) {
        self.trace_probe_running = false;
        if self.trace_live.as_ref() != Some(&a) {
            log::info!("trace: live capture {a:?}");
        }
        for tab in &mut self.instance_tabs {
            if let TabContent::Trace { viewer, .. } = &mut tab.content {
                viewer.set_live_availability(a.clone());
            }
        }
        self.trace_live = Some(a);
    }

    pub(super) fn on_trace_live_started(&mut self, tab_id: TabId, warnings: Vec<String>) {
        if let Some(tab) = super::tab_ids::tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Trace { viewer, .. } = &mut tab.content
        {
            viewer.live_started(warnings);
            self.status = format!("Capturing: {}", viewer.title());
        }
    }

    pub(super) fn on_trace_live_failed(&mut self, tab_id: TabId, message: String) {
        self.tab_pending.workers.remove(&tab_id);
        if let Some(tab) = super::tab_ids::tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Trace { viewer, .. } = &mut tab.content
        {
            viewer.live_failed(message);
            self.status = "Live capture could not start".to_owned();
        }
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

    fn trace_config(&self, spill: &Option<Arc<TempDirGuard>>) -> TraceConfig {
        TraceConfig {
            dicom_ports: self.trace_ports(),
            spill_dir: spill.as_ref().map(|g| g.path.clone()),
            ..Default::default()
        }
    }

    fn spawn_forwarder(&mut self, tab_id: TabId, start: Start, spill: Option<Arc<TempDirGuard>>) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.tab_pending
            .workers
            .insert(tab_id, CancelOnDrop(Arc::clone(&cancel)));
        let tx = self.task_tx.clone();
        let ctx = self.egui_ctx.clone();
        std::thread::Builder::new()
            .name("dicom-trace-forward".into())
            .spawn(move || forward(start, tab_id, tx, ctx, cancel, spill))
            .map_err(|e| log::error!("trace: could not spawn forwarder: {e}"))
            .ok();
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
            viewer.title(),
            viewer.store.connections().len(),
            viewer.store.events().len()
        );
        if !within_budget {
            // Stops the pipeline; what was decoded stays on screen.
            self.tab_pending.workers.remove(&tab_id);
            self.status = format!("{summary} — event limit reached, stopped");
        } else if finished {
            self.tab_pending.workers.remove(&tab_id);
            self.status = match viewer.store.error() {
                Some(e) => format!("{summary} — stopped: {e}"),
                None if viewer.is_live() => format!("Capture stopped, {summary}"),
                None => format!("Decoded {summary}"),
            };
        }
    }

    /// A trace tab's request.
    pub(super) fn handle_trace_action(&mut self, tab_id: TabId, action: TraceAction) {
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
            TraceAction::StartLive { config, remember } => {
                AppSettings::remember_trace_live(&remember);
                let spill = new_spill_dir();
                let cfg = self.trace_config(&spill);
                let Some(tab) = super::tab_ids::tab_mut(&mut self.instance_tabs, tab_id) else {
                    return;
                };
                let TabContent::Trace { viewer, _spill } = &mut tab.content else {
                    return;
                };
                viewer.reset();
                *_spill = spill.clone();
                tab.label = format!("Live {}", config.interface);
                self.status = format!("Starting capture on {}…", config.interface);
                self.spawn_forwarder(tab_id, Start::Live(config, cfg), spill);
            }
            TraceAction::StopLive => {
                // Dropping the worker's flag stops the pipeline; its final
                // batch marks the tab stopped.
                self.tab_pending.workers.remove(&tab_id);
            }
            TraceAction::Reprobe => self.start_trace_probe(),
        }
    }
}

/// A private directory for captured instances, deleted with the tab
/// (captures carry patient data, plan-65 R4).
fn new_spill_dir() -> Option<Arc<TempDirGuard>> {
    let dir = std::env::temp_dir().join(format!("dicom-browser-trace-{}", uuid::Uuid::new_v4()));
    match super::pdf_external::create_private_dir(&dir) {
        Ok(()) => Some(Arc::new(TempDirGuard { path: dir })),
        Err(e) => {
            log::warn!("trace: no spill directory ({e}); instances stay in memory");
            None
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
    start: Start,
    tab_id: TabId,
    tx: mpsc::Sender<TaskResult>,
    ctx: egui::Context,
    cancel: Arc<AtomicBool>,
    // Held until the pipeline has stopped, so the directory is never deleted
    // under a spill write; the tab holds it as long as it shows the trace.
    _spill: Option<Arc<TempDirGuard>>,
) {
    let send = |r: TaskResult| {
        let ok = tx.send(r).is_ok();
        ctx.request_repaint();
        ok
    };
    let (mut handle, rx) = match start {
        Start::Ready(handle, rx) => (handle, rx),
        Start::Live(live, cfg) => {
            let started = LiveSource::open(&live).and_then(|(source, warnings)| {
                TraceSession::start(Box::new(source), cfg)
                    .map(|(h, rx)| (h, rx, warnings))
                    .map_err(|e| e.to_string())
            });
            match started {
                Ok((handle, rx, warnings)) => {
                    send(TaskResult::TraceLiveStarted { tab_id, warnings });
                    (handle, rx)
                }
                Err(message) => {
                    send(TaskResult::TraceLiveFailed { tab_id, message });
                    return;
                }
            }
        }
    };
    let mut stop_deadline: Option<Instant> = None;
    loop {
        if stop_deadline.is_none() && cancel.load(Ordering::Relaxed) {
            // Let the pipeline flush and hand over its final batch.
            handle.request_stop();
            stop_deadline = Some(Instant::now() + STOP_DRAIN);
        }
        if stop_deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(batch) => {
                let finished = batch.finished;
                let batch = Box::new(batch);
                if !send(TaskResult::TraceBatch { tab_id, batch }) || finished {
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
