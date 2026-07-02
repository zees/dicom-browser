//! Trans-Move dialog — copy DICOM data from the active source backend to any target.

use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
    Arc, Mutex,
};
use std::time::Duration;

use dicom_object::open_file as dicom_open_file;
use egui::{Color32, RichText, ScrollArea, Ui};

use crate::backend::{
    classify_address, AddressKind, CMovePushScope, DicomBackend, Instance, Series,
    new_transaction_uid, SendRsScope,
};
use crate::backend::default_connection_for_address;
use crate::config::{Connection, SendDestination};

// ---------------------------------------------------------------------------
// Transport mode
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum TransMoveTransport {
    /// Browser retrieves from source and stores to target (existing behaviour).
    Direct,
    /// Source SCP pushes to an external DIMSE AE Title via C-MOVE.
    CMovePush { destination_aet: String },
    /// DICOMweb origin server pushes to a destination URL via STOW-RS.
    SendRsPush { destination_url: String },
}

// ---------------------------------------------------------------------------
// Worker → dialog channel types
// ---------------------------------------------------------------------------

pub(crate) enum TransMoveUpdate {
    SeriesStart {
        label: String,
        total: usize,
    },
    InstanceDone {
        number: String,
        done_in_series: usize,
        total_in_series: usize,
        is_error: bool,
        message: String,
    },
    Log {
        message: String,
        is_error: bool,
    },
    /// Emitted by both C-MOVE Push and SEND-RS Push on each poll/RSP.
    ServerPushProgress {
        label:     String,
        completed: u16,
        failed:    u16,
        warning:   u16,
        remaining: u16,
    },
    Done {
        total_done: usize,
        total_errors: usize,
    },
}

// ---------------------------------------------------------------------------
// Source scope (built by app.rs from tree selection)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct TransMoveInstance {
    pub sop_uid: String,
    pub sop_class_uid: String,
    pub instance_number: String,
}

#[derive(Clone, Debug)]
pub struct TransMoveSeries {
    pub series_uid: String,
    pub series_label: String,
    /// Pre-loaded instances; empty = worker queries source backend.
    pub instances: Vec<TransMoveInstance>,
}

#[derive(Clone, Debug)]
pub struct TransMoveStudy {
    pub study_uid: String,
    /// Pre-loaded series; empty = worker queries source backend.
    pub series: Vec<TransMoveSeries>,
}

/// The complete description of what should be transferred.
#[derive(Clone, Debug)]
pub struct TransMoveSpec {
    pub studies: Vec<TransMoveStudy>,
    /// Human-readable summary shown in the dialog header.
    pub source_label: String,
}

#[derive(Clone, Debug)]
pub struct LocalTransMoveInstance {
    pub path: PathBuf,
    pub instance_number: String,
}

#[derive(Clone, Debug)]
pub struct LocalTransMoveSeries {
    pub series_label: String,
    pub instances: Vec<LocalTransMoveInstance>,
}

#[derive(Clone)]
pub enum TransMoveSource {
    Backend(Arc<dyn DicomBackend>),
    LocalFiles(Vec<LocalTransMoveSeries>),
}

impl TransMoveSource {
    fn action_label(&self) -> &'static str {
        match self {
            TransMoveSource::Backend(_) => "Send",
            TransMoveSource::LocalFiles(_) => "Send",
        }
    }

    fn supports_send_rs_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b.as_send_rs_capable().is_some(),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    fn supports_cmove_push(&self) -> bool {
        match self {
            TransMoveSource::Backend(b) => b.as_cmove_push_capable().is_some(),
            TransMoveSource::LocalFiles(_) => false,
        }
    }

    fn supports_any_push(&self) -> bool {
        self.supports_send_rs_push() || self.supports_cmove_push()
    }
}

// ---------------------------------------------------------------------------
// Inline new-destination editor (shown when user clicks "+ Add…")
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NewDestEditor {
    open: bool,
    name: String,
    address: String,
    is_dimse: bool,
}

impl NewDestEditor {
    fn toggle(&mut self, is_dimse: bool) {
        if self.open && self.is_dimse == is_dimse {
            self.open = false;
        } else {
            self.open = true;
            self.is_dimse = is_dimse;
            self.name.clear();
            self.address.clear();
        }
    }

    /// Show the editor inline. Returns `Some(dest)` when the user clicks Save.
    fn show(&mut self, ui: &mut egui::Ui) -> Option<SendDestination> {
        if !self.open {
            return None;
        }
        let mut saved = None;
        ui.horizontal(|ui| {
            ui.label("Name:");
            ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(100.0).hint_text("optional"));
            if self.is_dimse {
                ui.label("AE Title:");
                ui.add(egui::TextEdit::singleline(&mut self.address).desired_width(120.0).hint_text("WORKSTATION"));
            } else {
                ui.label("URL:");
                ui.add(egui::TextEdit::singleline(&mut self.address).desired_width(200.0).hint_text("http://..."));
            }
            let can_save = !self.address.trim().is_empty();
            if ui.add_enabled(can_save, egui::Button::new("Add")).clicked() {
                let name = if self.name.trim().is_empty() { None } else { Some(self.name.trim().to_owned()) };
                let dest = if self.is_dimse {
                    SendDestination::Dimse { name, ae_title: self.address.trim().to_owned() }
                } else {
                    SendDestination::DicomWeb { name, url: self.address.trim().to_owned() }
                };
                saved = Some(dest);
                self.open = false;
            }
            if ui.button("Cancel").clicked() {
                self.open = false;
            }
        });
        saved
    }
}

// ---------------------------------------------------------------------------
// Dialog state
// ---------------------------------------------------------------------------

pub struct TransMoveDialog {
    pub open: bool,

    /// What to transfer (set when the dialog is opened).
    spec: Option<TransMoveSpec>,
    source: Option<TransMoveSource>,

    /// Currently typed / selected target address (Direct mode).
    pub target_editing: String,

    /// Whether Server Push mode is selected.
    push_enabled: bool,

    /// Index into the filtered `send_destinations` list for the selected destination.
    selected_dest_idx: Option<usize>,

    /// Inline editor for adding a new send destination.
    new_dest_editor: NewDestEditor,

    /// Event log shown in the scrollable status area.
    log: Vec<(bool, String)>, // (is_error, message)

    /// True while a transfer is running.
    running: bool,

    /// Set to true by the cancel button.
    cancel: Arc<AtomicBool>,

    /// Progress within the current series (Direct mode).
    current_series: String,
    done_in_series: usize,
    total_in_series: usize,

    /// Totals across all series.
    total_done: usize,
    total_errors: usize,

    /// Channel from the background worker.
    rx: Option<Receiver<TransMoveUpdate>>,
}

impl Default for TransMoveDialog {
    fn default() -> Self {
        Self {
            open: false,
            spec: None,
            source: None,
            target_editing: String::new(),
            push_enabled: false,
            selected_dest_idx: None,
            new_dest_editor: NewDestEditor::default(),
            log: Vec::new(),
            running: false,
            cancel: Arc::new(AtomicBool::new(false)),
            current_series: String::new(),
            done_in_series: 0,
            total_in_series: 0,
            total_done: 0,
            total_errors: 0,
            rx: None,
        }
    }
}

impl TransMoveDialog {
    /// Open (or re-open) the dialog for a new scope. Resets all progress state.
    pub fn open_for(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        history_first: Option<&str>,
    ) {
        self.spec = Some(spec);
        self.source = Some(source);
        self.log.clear();
        self.running = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.current_series.clear();
        self.done_in_series = 0;
        self.total_in_series = 0;
        self.total_done = 0;
        self.total_errors = 0;
        self.rx = None;
        if self.target_editing.is_empty() {
            if let Some(addr) = history_first {
                self.target_editing = addr.to_owned();
            }
        }
        self.open = true;
    }

    /// Draw the dialog window. Returns `Some(request)` when the user presses Send.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        _ui: &mut Ui,
        history: &mut Vec<Connection>,
        send_destinations: &mut Vec<SendDestination>,
    ) -> Option<TransMoveRequest> {
        // Drain any pending updates from the worker.
        {
            let updates: Vec<TransMoveUpdate> = self
                .rx
                .as_ref()
                .map(|rx| std::iter::from_fn(|| rx.try_recv().ok()).collect())
                .unwrap_or_default();
            for update in updates {
                self.apply_update(update);
            }
        }

        if !self.open {
            return None;
        }

        let mut request: Option<TransMoveRequest> = None;

        let mut still_open = self.open;
        egui::Window::new("Send")
            .open(&mut still_open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .min_width(400.0)
            .show(ctx, |ui| {
                let spec = match &self.spec {
                    Some(s) => s.clone(),
                    None => return,
                };

                let source = match &self.source {
                    Some(s) => s.clone(),
                    None => return,
                };

                // ── Source info ──────────────────────────────────────────
                ui.label(
                    RichText::new(format!("Source:  {}", spec.source_label))
                        .small()
                        .color(Color32::from_gray(170)),
                );
                ui.add_space(6.0);

                // ── Transport selector ───────────────────────────────────
                if source.supports_any_push() {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.push_enabled, false, "Direct");
                        ui.radio_value(&mut self.push_enabled, true, "Server Push");
                    });
                    ui.add_space(4.0);
                } else {
                    self.push_enabled = false;
                }

                // ── Target picker ─────────────────────────────────────────
                if self.push_enabled {
                    // Filter destinations by what the source supports.
                    let is_send_rs = source.supports_send_rs_push();
                    let is_cmove  = source.supports_cmove_push();
                    let compatible: Vec<(usize, &SendDestination)> = send_destinations
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| match d {
                            SendDestination::DicomWeb { .. } => is_send_rs,
                            SendDestination::Dimse { .. }    => is_cmove,
                        })
                        .collect();

                    ui.horizontal(|ui| {
                        ui.label("Destination:");

                        let label = self.selected_dest_idx
                            .and_then(|idx| send_destinations.get(idx))
                            .map(|d| d.display_label())
                            .unwrap_or_else(|| "(none)".to_owned());

                        egui::ComboBox::from_id_salt("sendrs_dest_combo")
                            .selected_text(&label)
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                for (orig_idx, dest) in &compatible {
                                    let sel = self.selected_dest_idx == Some(*orig_idx);
                                    if ui.selectable_label(sel, dest.display_label()).clicked() {
                                        self.selected_dest_idx = Some(*orig_idx);
                                    }
                                }
                                if compatible.is_empty() {
                                    ui.label(RichText::new("No compatible destinations saved.").small().color(Color32::YELLOW));
                                }
                            });

                        // Add DIMSE / DICOMweb shortcut buttons.
                        if is_cmove && ui.small_button("+ AET").clicked() {
                            self.new_dest_editor.toggle(true);
                        }
                        if is_send_rs && ui.small_button("+ URL").clicked() {
                            self.new_dest_editor.toggle(false);
                        }
                    });

                    // Inline new-destination editor.
                    if let Some(new_dest) = self.new_dest_editor.show(ui) {
                        send_destinations.push(new_dest);
                        self.selected_dest_idx = Some(send_destinations.len() - 1);
                    }
                } else {
                    // Direct mode: free-text address bar with history combo.
                    ui.label("Target address:");
                    ui.horizontal(|ui| {
                        let (badge_label, badge_color) = match classify_address(&self.target_editing) {
                            AddressKind::Dimse => ("DIMSE", Color32::from_rgb(0x18, 0x5f, 0xa5)),
                            AddressKind::DICOMweb => ("DICOMweb", Color32::from_rgb(0x0f, 0x6e, 0x56)),
                            AddressKind::FileSystem => ("FS", Color32::from_rgb(0x85, 0x4f, 0x0b)),
                        };
                        ui.label(
                            RichText::new(badge_label)
                                .small()
                                .monospace()
                                .color(Color32::WHITE)
                                .background_color(badge_color),
                        );

                        let truncated = if self.target_editing.len() > 40 {
                            format!("…{}", &self.target_editing[self.target_editing.len() - 39..])
                        } else {
                            self.target_editing.clone()
                        };
                        egui::ComboBox::from_id_salt("transmove_target_combo")
                            .selected_text(&truncated)
                            .width(230.0)
                            .show_ui(ui, |ui| {
                                for entry in history.clone() {
                                    let sel = entry.address() == self.target_editing;
                                    if ui.selectable_label(sel, entry.display_label()).clicked() {
                                        self.target_editing = entry.address().to_owned();
                                    }
                                }
                            });

                        let field_w = ui.available_width().clamp(100.0, 400.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.target_editing)
                                .desired_width(field_w)
                                .hint_text("AET@host:port  |  http://...  |  /path/to/folder"),
                        );
                    });
                }

                ui.add_space(8.0);

                // ── Buttons ──────────────────────────────────────────────
                ui.horizontal(|ui| {
                    let can_start = if !self.running {
                        if self.push_enabled {
                            self.selected_dest_idx
                                .and_then(|idx| send_destinations.get(idx))
                                .is_some()
                        } else {
                            !self.target_editing.trim().is_empty()
                        }
                    } else {
                        false
                    };

                    let action_label = source.action_label();
                    if ui.add_enabled(can_start, egui::Button::new(action_label)).clicked() {
                        let transport = if self.push_enabled {
                            match self.selected_dest_idx.and_then(|i| send_destinations.get(i)) {
                                Some(SendDestination::Dimse { ae_title, .. }) =>
                                    TransMoveTransport::CMovePush { destination_aet: ae_title.clone() },
                                Some(SendDestination::DicomWeb { url, .. }) =>
                                    TransMoveTransport::SendRsPush { destination_url: url.clone() },
                                None => TransMoveTransport::Direct,
                            }
                        } else {
                            let addr = self.target_editing.trim().to_owned();
                            if !history.iter().any(|c| c.address() == addr) {
                                history.insert(0, default_connection_for_address(&addr));
                                history.truncate(20);
                            }
                            TransMoveTransport::Direct
                        };

                        let target_address = if self.push_enabled {
                            String::new()
                        } else {
                            self.target_editing.trim().to_owned()
                        };

                        request = Some(TransMoveRequest {
                            spec: spec.clone(),
                            source: source.clone(),
                            target_address,
                            transport,
                        });
                    }

                    if self.running {
                        if ui.button("Cancel").clicked() {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.log.push((false, "Cancelling…".to_owned()));
                        }
                        ui.add(egui::Spinner::new().size(16.0));
                    }
                });

                ui.add_space(6.0);

                // ── Progress (Direct mode) ────────────────────────────────
                if !self.push_enabled && (self.running || self.total_done > 0 || self.total_errors > 0) {
                    if !self.current_series.is_empty() {
                        ui.label(RichText::new(format!("Series: {}", self.current_series)).small());
                    }
                    if self.total_in_series > 0 {
                        let frac = self.done_in_series as f32 / self.total_in_series as f32;
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!("{} / {} instances", self.done_in_series, self.total_in_series)),
                        );
                    }
                }
                if self.total_done > 0 || self.total_errors > 0 {
                    let color = if self.total_errors > 0 { Color32::YELLOW } else { Color32::from_gray(180) };
                    ui.label(
                        RichText::new(format!("Done: {}   Errors: {}", self.total_done, self.total_errors))
                            .small()
                            .color(color),
                    );
                    ui.add_space(4.0);
                }

                // ── Log area ─────────────────────────────────────────────
                if !self.log.is_empty() {
                    ui.separator();
                    ScrollArea::vertical()
                        .id_salt("transmove_log")
                        .max_height(200.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for (is_err, msg) in &self.log {
                                let color = if *is_err {
                                    Color32::from_rgb(220, 80, 80)
                                } else {
                                    Color32::from_gray(190)
                                };
                                ui.label(RichText::new(msg).small().monospace().color(color));
                            }
                        });
                }
            });

        if !still_open {
            self.open = false;
            if self.running {
                self.cancel.store(true, Ordering::Relaxed);
            }
        }

        if self.running {
            ctx.request_repaint();
        }

        request
    }

    /// Called by app.rs once the worker has been spawned.
    pub fn mark_running(&mut self, rx: Receiver<TransMoveUpdate>, cancel: Arc<AtomicBool>) {
        self.rx = Some(rx);
        self.cancel = cancel;
        self.running = true;
        self.total_done = 0;
        self.total_errors = 0;
        self.log.clear();
    }

    fn apply_update(&mut self, update: TransMoveUpdate) {
        match update {
            TransMoveUpdate::SeriesStart { label, total } => {
                self.current_series = label.clone();
                self.total_in_series = total;
                self.done_in_series = 0;
                self.log.push((false, format!("▶ Series: {label} ({total} instances)")));
            }
            TransMoveUpdate::InstanceDone { number, done_in_series, total_in_series, is_error, message } => {
                self.done_in_series = done_in_series;
                self.total_in_series = total_in_series;
                if is_error {
                    self.total_errors += 1;
                    self.log.push((true, format!("  ✗ #{number}: {message}")));
                } else {
                    self.total_done += 1;
                    self.log.push((false, format!("  ✓ #{number}")));
                }
            }
            TransMoveUpdate::Log { message, is_error } => {
                self.log.push((is_error, message));
            }
            TransMoveUpdate::ServerPushProgress { label, completed, failed, warning, remaining } => {
                // Update the last log entry for this label in-place to avoid flooding.
                let new_msg = format!("  {label}  ✓{completed}  ✗{failed}  ⚠{warning}  ↻{remaining}");
                if let Some(last) = self.log.last_mut() {
                    if !last.0 && last.1.contains(&label) {
                        last.1 = new_msg;
                        return;
                    }
                }
                self.log.push((false, new_msg));
            }
            TransMoveUpdate::Done { total_done, total_errors } => {
                self.running = false;
                let summary = if total_errors == 0 {
                    format!("✓ Complete — {total_done} transferred.")
                } else {
                    format!("⚠ Complete — {total_done} transferred, {total_errors} errors.")
                };
                self.log.push((total_errors > 0, summary));
            }
        }
    }
}

/// Returned by `show()` when the user presses Send.
pub struct TransMoveRequest {
    pub spec: TransMoveSpec,
    pub source: TransMoveSource,
    /// Target address string (non-empty only for Direct mode).
    pub target_address: String,
    pub transport: TransMoveTransport,
}

// ---------------------------------------------------------------------------
// Background worker
// ---------------------------------------------------------------------------

/// Spawn the trans-move worker on a new thread.
pub fn spawn_trans_move_worker(
    source: TransMoveSource,
    target: Option<Arc<dyn DicomBackend>>,
    spec: TransMoveSpec,
    transport: TransMoveTransport,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_trans_move(source, target, spec, transport, cancel, tx.clone(), ctx.clone());
        }));
        if let Err(e) = result {
            let msg = if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            let _ = tx.send(TransMoveUpdate::Log { message: format!("Internal error (panic): {msg}"), is_error: true });
            let _ = tx.send(TransMoveUpdate::Done { total_done: 0, total_errors: 1 });
            ctx.request_repaint();
        }
    });
}

fn run_trans_move(
    source: TransMoveSource,
    target: Option<Arc<dyn DicomBackend>>,
    spec: TransMoveSpec,
    transport: TransMoveTransport,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    match transport {
        TransMoveTransport::Direct => {
            match source {
                TransMoveSource::Backend(src) => {
                    run_backend_trans_move(src, target.unwrap(), spec, cancel, tx, ctx);
                }
                TransMoveSource::LocalFiles(series_list) => {
                    run_local_send(target.unwrap(), series_list, cancel, tx, ctx);
                }
            }
        }
        TransMoveTransport::CMovePush { destination_aet } => {
            if let TransMoveSource::Backend(src) = source {
                run_cmove_push(src, spec, destination_aet, cancel, tx, ctx);
            }
        }
        TransMoveTransport::SendRsPush { destination_url } => {
            if let TransMoveSource::Backend(src) = source {
                run_send_rs_push(src, spec, destination_url, cancel, tx, ctx);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Direct mode worker (unchanged from original)
// ---------------------------------------------------------------------------

fn transfer_instance_from_backend(
    source: &dyn DicomBackend,
    target: &dyn DicomBackend,
    study_uid: &str,
    series_uid: &str,
    inst: &TransMoveInstance,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let delays_ms: &[u64] = &[
        500, 1_000, 2_000, 4_000, 4_000, 4_000,
        4_000, 4_000, 4_000, 4_000, 4_000, 4_000,
        4_000, 4_000, 4_000,
    ];
    let mut last_err = String::new();
    for (attempt, &wait_ms) in std::iter::once(&0u64).chain(delays_ms.iter()).enumerate() {
        if attempt > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_owned());
            }
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
        match source.get_instance_object(study_uid, series_uid, &inst.sop_uid, &inst.sop_class_uid) {
            Ok(obj) => {
                return target.store_instance_object(&obj).map_err(|e| format!("store: {e}"));
            }
            Err(e) => {
                last_err = e.to_string();
                if !last_err.contains("association") {
                    break;
                }
            }
        }
    }
    Err(format!("retrieve: {last_err}"))
}

fn transfer_local_instance(
    target: &dyn DicomBackend,
    inst: &LocalTransMoveInstance,
) -> Result<(), String> {
    let obj = dicom_open_file(&inst.path)
        .map_err(|e| format!("open {}: {e}", inst.path.display()))?;
    target.store_instance_object(&obj).map_err(|e| format!("store: {e}"))
}

fn run_backend_trans_move(
    source: Arc<dyn DicomBackend>,
    target: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) { break 'studies; }

        let series_list: Vec<TransMoveSeries> = if study.series.is_empty() {
            match source.query_series(&study.study_uid) {
                Ok(vec) => vec.into_iter().map(series_to_spec).collect(),
                Err(e) => {
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("Error querying series for {}: {e}", study.study_uid),
                        is_error: true,
                    });
                    ctx.request_repaint();
                    total_errors += 1;
                    continue 'studies;
                }
            }
        } else {
            study.series.clone()
        };

        for series in &series_list {
            if cancel.load(Ordering::Relaxed) { break 'studies; }

            let instances: Vec<TransMoveInstance> = if series.instances.is_empty() {
                match source.query_instances(&study.study_uid, &series.series_uid, "") {
                    Ok(vec) => vec.into_iter().map(instance_to_spec).collect(),
                    Err(e) => {
                        let _ = tx.send(TransMoveUpdate::Log {
                            message: format!("Error querying instances for series {}: {e}", series.series_uid),
                            is_error: true,
                        });
                        ctx.request_repaint();
                        total_errors += 1;
                        continue;
                    }
                }
            } else {
                series.instances.clone()
            };

            let total_in_series = instances.len();
            let _ = tx.send(TransMoveUpdate::SeriesStart {
                label: series.series_label.clone(),
                total: total_in_series,
            });
            ctx.request_repaint();

            struct InstResult { number: String, error: Option<String> }

            let workers = 8usize.min(total_in_series.max(1));
            let (inst_tx, inst_rx) = mpsc::channel::<TransMoveInstance>();
            let inst_rx = Arc::new(Mutex::new(inst_rx));
            let (res_tx, res_rx) = mpsc::channel::<InstResult>();

            for _ in 0..workers {
                let inst_rx = Arc::clone(&inst_rx);
                let res_tx = res_tx.clone();
                let source = Arc::clone(&source);
                let target = Arc::clone(&target);
                let study_uid = study.study_uid.clone();
                let series_uid = series.series_uid.clone();
                let cancel = Arc::clone(&cancel);
                std::thread::spawn(move || loop {
                    let inst = { inst_rx.lock().unwrap().recv() };
                    let inst = match inst { Ok(i) => i, Err(_) => return };
                    let error = if cancel.load(Ordering::Relaxed) {
                        Some("cancelled".to_owned())
                    } else {
                        transfer_instance_from_backend(
                            &*source, &*target, &study_uid, &series_uid, &inst, &cancel,
                        ).err()
                    };
                    let _ = res_tx.send(InstResult { number: inst.instance_number, error });
                });
            }
            drop(res_tx);

            for inst in instances {
                let _ = inst_tx.send(inst);
            }
            drop(inst_tx);

            let mut done_in_series = 0usize;
            #[allow(clippy::explicit_counter_loop)]
            for res in res_rx {
                done_in_series += 1;
                let is_error = res.error.is_some();
                if is_error { total_errors += 1; } else { total_done += 1; }
                let _ = tx.send(TransMoveUpdate::InstanceDone {
                    number: res.number,
                    done_in_series,
                    total_in_series,
                    is_error,
                    message: res.error.unwrap_or_default(),
                });
                ctx.request_repaint();
            }

            if cancel.load(Ordering::Relaxed) { break 'studies; }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done { total_done, total_errors });
    ctx.request_repaint();
}

fn run_local_send(
    target: Arc<dyn DicomBackend>,
    series_list: Vec<LocalTransMoveSeries>,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    for series in &series_list {
        if cancel.load(Ordering::Relaxed) { break; }

        let total_in_series = series.instances.len();
        let _ = tx.send(TransMoveUpdate::SeriesStart {
            label: series.series_label.clone(),
            total: total_in_series,
        });
        ctx.request_repaint();

        for (index, inst) in series.instances.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) { break; }

            let error = transfer_local_instance(&*target, inst).err();
            let is_error = error.is_some();
            if is_error { total_errors += 1; } else { total_done += 1; }

            let _ = tx.send(TransMoveUpdate::InstanceDone {
                number: inst.instance_number.clone(),
                done_in_series: index + 1,
                total_in_series,
                is_error,
                message: error.unwrap_or_default(),
            });
            ctx.request_repaint();
        }
    }

    let _ = tx.send(TransMoveUpdate::Done { total_done, total_errors });
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// C-MOVE Push worker
// ---------------------------------------------------------------------------

fn run_cmove_push(
    source: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    destination_aet: String,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let capable = source.as_cmove_push_capable()
        .expect("C-MOVE Push dispatched but source is not CMovePushCapable");
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) { break 'studies; }

        let series_list: Vec<TransMoveSeries> = if study.series.is_empty() {
            match source.query_series(&study.study_uid) {
                Ok(vec) => vec.into_iter().map(series_to_spec).collect(),
                Err(e) => {
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("C-MOVE Push: error querying series for {}: {e}", study.study_uid),
                        is_error: true,
                    });
                    ctx.request_repaint();
                    total_errors += 1;
                    continue 'studies;
                }
            }
        } else {
            study.series.clone()
        };

        for series in &series_list {
            if cancel.load(Ordering::Relaxed) { break 'studies; }

            let scope = CMovePushScope {
                study_uid:  study.study_uid.clone(),
                series_uid: Some(series.series_uid.clone()),
                sop_uid:    None,
            };
            let label = series.series_label.clone();
            let _ = tx.send(TransMoveUpdate::Log {
                message: format!("▶ C-MOVE Push: {label} → {destination_aet}"),
                is_error: false,
            });
            ctx.request_repaint();

            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let label2 = label.clone();
            let result = capable.cmove_push(&scope, &destination_aet, &mut |p| {
                let _ = tx2.send(TransMoveUpdate::ServerPushProgress {
                    label:     label2.clone(),
                    completed: p.completed,
                    failed:    p.failed,
                    warning:   p.warning,
                    remaining: p.remaining,
                });
                ctx2.request_repaint();
            });
            match result {
                Ok(()) => { total_done += 1; }
                Err(e) => {
                    total_errors += 1;
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("  ✗ C-MOVE Push error for {label}: {e}"),
                        is_error: true,
                    });
                    ctx.request_repaint();
                }
            }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done { total_done, total_errors });
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// SEND-RS Push worker
// ---------------------------------------------------------------------------

fn run_send_rs_push(
    source: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    destination_url: String,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    let capable = source.as_send_rs_capable()
        .expect("SEND-RS Push dispatched but source is not SendRsCapable");
    let mut total_done = 0usize;
    let mut total_errors = 0usize;

    'studies: for study in &spec.studies {
        if cancel.load(Ordering::Relaxed) { break 'studies; }

        // Determine scope variant as owned strings, reconstructed fresh each time needed.
        // Single-series, single-instance → Instances scope; single-series → Series scope; else Studies.
        let study_uid_owned = study.study_uid.clone();
        let scope_series_uid: Option<String> = if study.series.len() == 1 {
            Some(study.series[0].series_uid.clone())
        } else {
            None
        };
        let is_single_instance = study.series.len() == 1 && study.series[0].instances.len() == 1;

        let make_scope = || -> SendRsScope<'_> {
            match (&scope_series_uid, is_single_instance) {
                (Some(series_uid), true) =>
                    SendRsScope::Instances { study_uid: &study_uid_owned, series_uid },
                (Some(_), false) =>
                    SendRsScope::Series { study_uid: &study_uid_owned },
                (None, _) =>
                    SendRsScope::Studies,
            }
        };

        let label: String = if is_single_instance {
            let s = &study.series[0];
            format!("Instance {} in {}", s.instances[0].sop_uid, s.series_label)
        } else if let Some(s) = study.series.first().filter(|_| study.series.len() == 1) {
            s.series_label.clone()
        } else {
            format!("Study {}", study.study_uid)
        };

        let tx_uid = new_transaction_uid();
        let _ = tx.send(TransMoveUpdate::Log {
            message: format!("▶ SEND-RS Push: {label} → {destination_url}"),
            is_error: false,
        });
        ctx.request_repaint();

        let post_result = capable.post_send_request(make_scope(), &tx_uid, &destination_url, &[]);
        let initial = match post_result {
            Ok(r) => r,
            Err(e) => {
                total_errors += 1;
                let _ = tx.send(TransMoveUpdate::Log {
                    message: format!("  ✗ SEND-RS POST error for {label}: {e}"),
                    is_error: true,
                });
                ctx.request_repaint();
                continue 'studies;
            }
        };

        // Emit initial progress.
        let _ = tx.send(TransMoveUpdate::ServerPushProgress {
            label:     label.clone(),
            completed: initial.completed,
            failed:    initial.failed,
            warning:   initial.warning,
            remaining: initial.remaining,
        });
        ctx.request_repaint();

        // Check if already terminal.
        use crate::backend::SendRsStatus;
        if !matches!(initial.status, SendRsStatus::Pending) {
            if matches!(initial.status, SendRsStatus::Success | SendRsStatus::Warning) {
                total_done += 1;
            } else {
                total_errors += 1;
            }
            continue 'studies;
        }

        let poll_secs = initial.retry_after.unwrap_or(5).clamp(2, 30);

        // Polling loop.
        loop {
            if cancel.load(Ordering::Relaxed) { break; }

            std::thread::sleep(Duration::from_secs(poll_secs));

            if cancel.load(Ordering::Relaxed) { break; }

            let poll_result = capable.get_send_result(make_scope(), &tx_uid);
            match poll_result {
                Err(e) => {
                    total_errors += 1;
                    let _ = tx.send(TransMoveUpdate::Log {
                        message: format!("  ✗ SEND-RS poll error for {label}: {e}"),
                        is_error: true,
                    });
                    ctx.request_repaint();
                    break;
                }
                Ok(r) => {
                    let _ = tx.send(TransMoveUpdate::ServerPushProgress {
                        label:     label.clone(),
                        completed: r.completed,
                        failed:    r.failed,
                        warning:   r.warning,
                        remaining: r.remaining,
                    });
                    ctx.request_repaint();

                    match r.status {
                        SendRsStatus::Pending => continue,
                        SendRsStatus::Success => { total_done += 1; break; }
                        SendRsStatus::Warning => { total_done += 1; break; }
                        SendRsStatus::Failure => { total_errors += 1; break; }
                    }
                }
            }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done { total_done, total_errors });
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Conversion helpers
// ---------------------------------------------------------------------------

fn series_to_spec(s: Series) -> TransMoveSeries {
    let label = if s.series_description.is_empty() {
        format!("[{}] #{}", s.modality, s.series_number)
    } else {
        format!("[{}] {} – {}", s.modality, s.series_number, s.series_description)
    };
    TransMoveSeries { series_uid: s.series_instance_uid, series_label: label, instances: Vec::new() }
}

fn instance_to_spec(i: Instance) -> TransMoveInstance {
    TransMoveInstance {
        sop_uid: i.sop_instance_uid,
        sop_class_uid: i.sop_class_uid,
        instance_number: i.instance_number,
    }
}
