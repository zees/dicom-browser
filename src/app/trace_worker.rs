//! DICOM Trace (plan-65): decodes a capture file, or captures live, into a
//! trace tab.
//!
//! The `dicom_trace` pipeline runs on its own thread; a forwarder thread here
//! relays its batches as `TaskResult::TraceBatch`, addressed by `TabId`, and
//! stops the pipeline once the tab closes or *Stop* is pressed (the tab's
//! `CancelOnDrop` fires). A live capture's interface is opened on the
//! forwarder thread, so a slow driver never blocks the UI.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use dicom_trace::export::{
    PacketSelector, captured_instances, events_csv, export_pcapng, query_results_csv,
    save_instances,
};
use dicom_trace::{
    EventBatch, KnownPeer, LiveAvailability, LiveConfig, LiveSource, PcapFileSource, Protocol,
    RecordingSource, TraceConfig, TraceHandle, TraceSession,
};
use rfd::FileDialog;

use super::DicomBrowserApp;
use super::tab_ids::CancelOnDrop;
use super::temp_dir::TempDirGuard;
use super::types::{TabContent, TabGroup, TabId, TaskResult, ViewerTabInit};
use crate::backend::{StoreItem, StoreShardError};
use crate::config::{AppSettings, Connection};
use crate::ui::trace_view::{
    CapturedFile, ExportKind, ScopeData, Selection, SendTarget, TraceAction, TraceViewer, report,
};

/// A failed probe is repeated at most this often (Tools menu opened).
const REPROBE_AFTER: Duration = Duration::from_secs(5);
/// How long a stopping pipeline may take to hand over its final batch.
const STOP_DRAIN: Duration = Duration::from_secs(5);
/// A live capture's raw packets, in its spill directory (plan-65 §8).
const RECORDING: &str = "capture.pcapng";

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
        let mut viewer = TraceViewer::new(path.clone());
        viewer.set_connections(self.trace_peers(), self.trace_send_targets());
        let (idx, tab_id) = self.push_tab(ViewerTabInit {
            label: format!("Trace {label}"),
            detail: Some(format!("DICOM trace of {}", path.display())),
            content: TabContent::Trace {
                viewer: Box::new(viewer),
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
        let mut ports = self.trace_ports();
        ports.extend(self.trace_http_ports());
        ports.sort_unstable();
        ports.dedup();
        let ports = ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let mut viewer = TraceViewer::new_live(self.trace_live.clone(), &saved, ports);
        viewer.set_connections(self.trace_peers(), self.trace_send_targets());
        let (idx, _) = self.push_tab(ViewerTabInit {
            label: "Live capture".to_owned(),
            detail: Some("DICOM trace, live capture".to_owned()),
            content: TabContent::Trace {
                viewer: Box::new(viewer),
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

    /// *Grant rights…*: `pkexec setcap` on a worker, as it waits for the
    /// password dialog.
    fn grant_trace_rights(&mut self, tab_id: TabId) {
        let tx = self.task_tx.clone();
        let ctx = self.egui_ctx.clone();
        std::thread::Builder::new()
            .name("dicom-trace-grant".into())
            .spawn(move || {
                let result = dicom_trace::live::grant_rights();
                match &result {
                    Ok(()) => log::info!("trace: capture rights granted"),
                    Err(e) => log::warn!("trace: granting capture rights failed: {e}"),
                }
                let _ = tx.send(TaskResult::TraceRightsGranted { tab_id, result });
                ctx.request_repaint();
            })
            .map_err(|e| log::error!("trace: could not spawn grant: {e}"))
            .ok();
    }

    pub(super) fn on_trace_rights_granted(&mut self, tab_id: TabId, result: Result<(), String>) {
        if let Some(tab) = super::tab_ids::tab_mut(&mut self.instance_tabs, tab_id)
            && let TabContent::Trace { viewer, .. } = &mut tab.content
        {
            viewer.live_rights_granted(result);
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

    /// Ports on which a stream joined mid-way is taken for HTTP: the
    /// defaults plus every plain-HTTP DICOMweb connection's port.
    fn trace_http_ports(&self) -> Vec<u16> {
        let mut ports = dicom_trace::DEFAULT_HTTP_PORTS.to_vec();
        for conn in &self.address_bar.history {
            if let Connection::DicomWeb(cfg) = conn {
                ports.extend(http_endpoint(&cfg.address).map(|(_, port)| port));
            }
        }
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// The configured peers, for connection tags: each DIMSE connection's
    /// archive and, when set, the browser's own move SCP for it; each
    /// plain-HTTP DICOMweb server.
    fn trace_peers(&self) -> Vec<KnownPeer> {
        let mut peers = Vec::new();
        for conn in &self.address_bar.history {
            let name = conn
                .name()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(conn.address())
                .to_owned();
            match conn {
                Connection::Dimse(cfg) => {
                    if let Some((ae_title, host, port)) = split_dimse_address(&cfg.address) {
                        peers.push(KnownPeer {
                            name: name.clone(),
                            protocol: Protocol::Dimse,
                            ae_title,
                            host,
                            port,
                        });
                    }
                    if let (Some(ae), Some(port)) = (&cfg.move_aet, cfg.move_port) {
                        peers.push(KnownPeer {
                            name: format!("{name}: move SCP"),
                            protocol: Protocol::Dimse,
                            ae_title: ae.clone(),
                            host: String::new(),
                            port,
                        });
                    }
                }
                Connection::DicomWeb(cfg) => {
                    if let Some((host, port)) = http_endpoint(&cfg.address) {
                        peers.push(KnownPeer {
                            name,
                            protocol: Protocol::Http,
                            ae_title: String::new(),
                            host,
                            port,
                        });
                    }
                }
                _ => {}
            }
        }
        peers
    }

    /// Connections a captured instance can be sent to (FHIR stores nothing).
    fn trace_send_targets(&self) -> Vec<SendTarget> {
        self.address_bar
            .history
            .iter()
            .filter(|c| !matches!(c, Connection::Fhir(_)))
            .map(|c| SendTarget {
                label: c.display_label(),
                connection: c.clone(),
            })
            .collect()
    }

    fn trace_config(&self, spill: &Option<Arc<TempDirGuard>>) -> TraceConfig {
        TraceConfig {
            dicom_ports: self.trace_ports(),
            http_ports: self.trace_http_ports(),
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
                let (peers, targets) = (self.trace_peers(), self.trace_send_targets());
                let Some(tab) = super::tab_ids::tab_mut(&mut self.instance_tabs, tab_id) else {
                    return;
                };
                let TabContent::Trace { viewer, _spill } = &mut tab.content else {
                    return;
                };
                viewer.reset();
                viewer.set_connections(peers, targets);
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
            TraceAction::GrantRights => self.grant_trace_rights(tab_id),
            TraceAction::Restart => {
                crate::RESTART_ON_EXIT.store(true, Ordering::Relaxed);
                self.egui_ctx
                    .send_viewport_cmd(egui::ViewportCommand::Close);
            }
            TraceAction::Export { kind, scope } => self.export_trace(tab_id, kind, scope),
            TraceAction::SendInstances { instances, target } => {
                self.send_captured(tab_id, instances, *target)
            }
        }
    }

    /// *Export ▾* (plan-65 §8): asks where to, builds the text exports
    /// here (the store lives on this thread) and writes on a worker.
    fn export_trace(&mut self, tab_id: TabId, kind: ExportKind, scope: Selection) {
        let Some(tab) = self.tab_by_id(tab_id) else {
            return;
        };
        let TabContent::Trace { viewer, _spill } = &tab.content else {
            return;
        };
        let store = &viewer.store;
        let data = ScopeData::of(store, scope);
        let stem = viewer
            .source()
            .and_then(Path::file_stem)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "live-capture".to_owned());
        let stem = match scope {
            Selection::All => stem,
            Selection::Connection(c) => format!("{stem}-connection-{}", c.0),
            Selection::Study(g) => format!("{stem}-study-{}", g + 1),
        };
        // Spilled instances and a live recording live in the spill
        // directory; the job keeps it until it is done.
        let spill = _spill.clone();
        let job = |name: String, ext: &str, text: String| {
            let target = FileDialog::new()
                .set_file_name(format!("{name}.{ext}"))
                .add_filter(ext.to_uppercase(), &[ext])
                .save_file()?;
            Some(move || {
                std::fs::write(&target, text)
                    .map(|()| format!("Saved {}", target.display()))
                    .map_err(|e| format!("Could not save {}: {e}", target.display()))
            })
        };
        match kind {
            ExportKind::Packets => {
                let input = match (viewer.source(), &spill) {
                    (Some(p), _) => p.to_path_buf(),
                    (None, Some(dir)) => dir.path.join(RECORDING),
                    (None, None) => {
                        self.status = "This capture kept no packets to export".to_owned();
                        return;
                    }
                };
                let selector = PacketSelector::new(store, &data.connections(store));
                let Some(target) = FileDialog::new()
                    .set_file_name(format!("{stem}.pcapng"))
                    .add_filter("pcapng", &["pcapng"])
                    .save_file()
                else {
                    return;
                };
                self.status = format!("Exporting packets to {}…", target.display());
                self.spawn_trace_job(move || {
                    let _spill = spill;
                    let mut source = PcapFileSource::open(&input)
                        .map_err(|e| format!("Could not read {}: {e}", input.display()))?;
                    let out = std::fs::File::create(&target)
                        .map(std::io::BufWriter::new)
                        .map_err(|e| format!("Could not create {}: {e}", target.display()))?;
                    let n = export_pcapng(&mut source, out, &selector)
                        .map_err(|e| format!("Packet export failed: {e}"))?;
                    Ok(format!(
                        "Exported {} of {} packets to {}",
                        n.written,
                        n.read,
                        target.display()
                    ))
                });
            }
            ExportKind::EventsCsv => {
                let text = events_csv(store, viewer.filtered_events());
                if let Some(write) = job(format!("{stem}-events"), "csv", text) {
                    self.spawn_trace_job(write);
                }
            }
            ExportKind::QueryCsv => {
                let text = query_results_csv(store, data.scope());
                if text.lines().count() <= 1 {
                    self.status = "No C-FIND or QIDO-RS matches to export".to_owned();
                    return;
                }
                if let Some(write) = job(format!("{stem}-query-results"), "csv", text) {
                    self.spawn_trace_job(write);
                }
            }
            ExportKind::Report => {
                let Some(text) = report(store, scope) else {
                    return;
                };
                if let Some(write) = job(format!("{stem}-report"), "txt", text) {
                    self.spawn_trace_job(write);
                }
            }
            ExportKind::Instances => {
                let instances = captured_instances(store, data.scope());
                let Some(dir) = FileDialog::new().pick_folder() else {
                    return;
                };
                self.status = format!("Saving {} instances to {}…", instances.len(), dir.display());
                self.spawn_trace_job(move || {
                    let _spill = spill;
                    let report = save_instances(&instances, &dir);
                    for (uid, e) in &report.failed {
                        log::warn!("trace: could not save instance {uid}: {e}");
                    }
                    match report.failed.first() {
                        None => Ok(format!(
                            "Saved {} instances to {}",
                            report.saved.len(),
                            dir.display()
                        )),
                        Some((uid, e)) => Err(format!(
                            "Saved {} instances to {}; {} failed ({uid}: {e})",
                            report.saved.len(),
                            dir.display(),
                            report.failed.len()
                        )),
                    }
                });
            }
        }
    }

    /// *Send to*: stores captured instances on a configured connection, one
    /// batched store per SOP class and transfer syntax.
    fn send_captured(&mut self, tab_id: TabId, instances: Vec<CapturedFile>, target: SendTarget) {
        let spill = match self.tab_by_id(tab_id).map(|t| &t.content) {
            Some(TabContent::Trace { _spill, .. }) => _spill.clone(),
            _ => return,
        };
        let total = instances.len();
        let label = target.label.clone();
        self.status = format!("Sending {total} instances to {label}…");
        self.spawn_trace_job(move || {
            let _spill = spill;
            let backend = crate::backend::build_backend(target.connection).backend;
            let mut shards: BTreeMap<(String, String), Vec<PathBuf>> = BTreeMap::new();
            for i in instances {
                shards
                    .entry((i.sop_class, i.transfer_syntax))
                    .or_default()
                    .push(i.path);
            }
            let mut failures: Vec<String> = Vec::new();
            for ((sop_class, ts), paths) in shards {
                let mut reported = 0;
                let mut items = paths.iter().map(|p| StoreItem {
                    number: p
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    object: dicom_object::open_file(p).map_err(|e| e.to_string()),
                });
                let proposed: Vec<String> = [ts].into_iter().filter(|t| !t.is_empty()).collect();
                let result = backend.store_shard(&sop_class, &proposed, &mut items, &mut |o| {
                    reported += 1;
                    if let Some(e) = o.error {
                        failures.push(e);
                    }
                });
                let lost = paths.len() - reported;
                match result {
                    Ok(()) => {}
                    Err(StoreShardError::Retryable(e)) => {
                        failures.extend(std::iter::repeat_n(e, lost));
                    }
                    Err(StoreShardError::Fatal(e)) => {
                        failures.extend(std::iter::repeat_n(e.to_string(), lost));
                    }
                }
            }
            for e in &failures {
                log::warn!("trace: send to {label}: {e}");
            }
            match failures.first() {
                None => Ok(format!("Sent {total} instances to {label}")),
                Some(e) => Err(format!(
                    "Sent {} of {total} instances to {label}; {} failed: {e}",
                    total - failures.len(),
                    failures.len()
                )),
            }
        });
    }

    /// Runs an export or send off the UI thread; its outcome goes to the
    /// status bar.
    fn spawn_trace_job(&self, job: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let tx = self.task_tx.clone();
        let ctx = self.egui_ctx.clone();
        std::thread::Builder::new()
            .name("dicom-trace-export".into())
            .spawn(move || {
                let text = job().unwrap_or_else(|e| {
                    log::warn!("trace: {e}");
                    e
                });
                let _ = tx.send(TaskResult::TraceStatus(text));
                ctx.request_repaint();
            })
            .map_err(|e| log::error!("trace: could not spawn export: {e}"))
            .ok();
    }
}

/// `AET@host:port` → (AE title, host, port).
fn split_dimse_address(address: &str) -> Option<(String, String, u16)> {
    let (ae, rest) = address.split_once('@')?;
    let (host, port) = rest.rsplit_once(':')?;
    Some((
        ae.trim().to_owned(),
        host.trim().to_owned(),
        port.trim().parse().ok()?,
    ))
}

/// `http://host:port/path` → (host, port); `None` for HTTPS, whose
/// traffic the trace cannot decode.
fn http_endpoint(address: &str) -> Option<(String, u16)> {
    let rest = address
        .trim()
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|_| &address.trim()[7..])?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        // `[::1]` without a port has its colons inside the brackets.
        Some((h, p)) if !p.contains(']') => (h, p.parse().ok()?),
        _ => (authority, 80),
    };
    (!host.is_empty()).then(|| (host.to_owned(), port))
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
                // Raw packets are kept for the pcapng export.
                let source: Box<dyn dicom_trace::PacketSource> = match &cfg.spill_dir {
                    Some(dir) => {
                        Box::new(RecordingSource::new(Box::new(source), &dir.join(RECORDING)))
                    }
                    None => Box::new(source),
                };
                TraceSession::start(source, cfg)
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
    use super::{http_endpoint, port_of, split_dimse_address};

    #[test]
    fn ports_from_dimse_addresses() {
        assert_eq!(port_of("ORTHANC@localhost:4242"), Some(4242));
        assert_eq!(port_of("pacs.example.org:104"), Some(104));
        assert_eq!(port_of("AE@host"), None);
    }

    #[test]
    fn peers_from_dimse_addresses() {
        assert_eq!(
            split_dimse_address("ORTHANC@localhost:4242"),
            Some(("ORTHANC".into(), "localhost".into(), 4242))
        );
        assert_eq!(
            split_dimse_address("PACS@[::1]:104"),
            Some(("PACS".into(), "[::1]".into(), 104))
        );
        assert_eq!(split_dimse_address("pacs.example.org:104"), None);
    }

    #[test]
    fn dicomweb_endpoints() {
        assert_eq!(
            http_endpoint("http://localhost:8042/dicom-web"),
            Some(("localhost".into(), 8042))
        );
        assert_eq!(
            http_endpoint("HTTP://user:pw@pacs.example.org/rs"),
            Some(("pacs.example.org".into(), 80))
        );
        assert_eq!(
            http_endpoint("http://[::1]:8080/"),
            Some(("[::1]".into(), 8080))
        );
        assert_eq!(http_endpoint("http://[::1]/"), Some(("[::1]".into(), 80)));
        assert_eq!(http_endpoint("https://pacs.example.org/rs"), None);
    }
}
