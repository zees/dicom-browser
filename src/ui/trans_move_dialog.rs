//! Trans-Move dialog — copy DICOM data from the active source backend to any target.

use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
    Arc, Mutex,
};

use dicom_object::open_file as dicom_open_file;
use egui::{Color32, RichText, ScrollArea, Ui};

use crate::backend::{classify_address, AddressKind, DicomBackend, Instance, Series};
use crate::backend::default_connection_for_address;
use crate::config::Connection;

// ---------------------------------------------------------------------------
// Types for the background worker → dialog channel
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
            TransMoveSource::Backend(_) => "Trans-Move",
            TransMoveSource::LocalFiles(_) => "Send",
        }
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

    /// Currently typed / selected target address.
    pub target_editing: String,

    /// Event log shown in the scrollable status area.
    log: Vec<(bool, String)>, // (is_error, message)

    /// True while a transfer is running.
    running: bool,

    /// Set to true by the cancel button.
    cancel: Arc<AtomicBool>,

    /// Progress within the current series.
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
    /// Open (or re-open) the dialog for a new scope.
    /// Resets all progress state.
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

    /// Draw the dialog window. Returns `true` when a transfer should be started.
    /// The caller is responsible for actually spawning the worker (so it has access
    /// to the source backend and DimseConfig).
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        _ui: &mut Ui,
        history: &mut Vec<Connection>,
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
        egui::Window::new("Trans-Move")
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

                // ── Source info ──────────────────────────────────────────
                ui.label(
                    RichText::new(format!("Source:  {}", spec.source_label))
                        .small()
                        .color(Color32::from_gray(170)),
                );
                ui.add_space(6.0);

                // ── Target address bar ───────────────────────────────────
                ui.label("Target address:");
                ui.horizontal(|ui| {
                    // Kind badge
                    let (badge_label, badge_color) = match classify_address(&self.target_editing) {
                        AddressKind::Dimse => {
                            ("DIMSE", Color32::from_rgb(0x18, 0x5f, 0xa5))
                        }
                        AddressKind::DICOMweb => {
                            ("DICOMweb", Color32::from_rgb(0x0f, 0x6e, 0x56))
                        }
                        AddressKind::FileSystem => {
                            ("FS", Color32::from_rgb(0x85, 0x4f, 0x0b))
                        }
                    };
                    ui.label(
                        RichText::new(badge_label)
                            .small()
                            .monospace()
                            .color(Color32::WHITE)
                            .background_color(badge_color),
                    );

                    // History combo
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

                    // Free-text edit — clamp to a finite width so the sizing
                    // pass (where available_width is INFINITY) never stores
                    // infinity as the window size, which would make the next
                    // frame compute a NaN x position and crash.
                    let field_w = ui.available_width().clamp(100.0, 400.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.target_editing)
                            .desired_width(field_w)
                            .hint_text("AET@host:port  |  http://...  |  /path/to/folder"),
                    );
                });

                ui.add_space(8.0);

                // ── Buttons ──────────────────────────────────────────────
                ui.horizontal(|ui| {
                    let can_start = !self.running && !self.target_editing.trim().is_empty();
                    let action_label = self
                        .source
                        .as_ref()
                        .map(TransMoveSource::action_label)
                        .unwrap_or("Trans-Move");
                    if ui
                        .add_enabled(can_start, egui::Button::new(action_label))
                        .clicked()
                    {
                        // Persist the target address to history.
                        let addr = self.target_editing.trim().to_owned();
                        if !history.iter().any(|c| c.address() == addr) {
                            history.insert(0, default_connection_for_address(&addr));
                            history.truncate(20);
                        }
                        if let Some(source) = self.source.clone() {
                            request = Some(TransMoveRequest {
                                spec: spec.clone(),
                                source,
                                target_address: addr,
                            });
                        }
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

                // ── Progress ─────────────────────────────────────────────
                if self.running || self.total_done > 0 || self.total_errors > 0 {
                    if !self.current_series.is_empty() {
                        ui.label(
                            RichText::new(format!("Series: {}", self.current_series)).small(),
                        );
                    }
                    if self.total_in_series > 0 {
                        let frac =
                            self.done_in_series as f32 / self.total_in_series as f32;
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!(
                                    "{} / {} instances",
                                    self.done_in_series, self.total_in_series
                                )),
                        );
                    }
                    if self.total_done > 0 || self.total_errors > 0 {
                        let color = if self.total_errors > 0 {
                            Color32::YELLOW
                        } else {
                            Color32::from_gray(180)
                        };
                        ui.label(
                            RichText::new(format!(
                                "Done: {}   Errors: {}",
                                self.total_done, self.total_errors
                            ))
                            .small()
                            .color(color),
                        );
                    }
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

        // If the window was closed via the X button, stop running.
        if !still_open {
            self.open = false;
            if self.running {
                self.cancel.store(true, Ordering::Relaxed);
            }
        }

        // Keep repainting while a transfer is running.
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
                self.log
                    .push((false, format!("▶ Series: {label} ({total} instances)")));
            }
            TransMoveUpdate::InstanceDone {
                number,
                done_in_series,
                total_in_series,
                is_error,
                message,
            } => {
                self.done_in_series = done_in_series;
                self.total_in_series = total_in_series;
                if is_error {
                    self.total_errors += 1;
                    self.log
                        .push((true, format!("  ✗ #{number}: {message}")));
                } else {
                    self.total_done += 1;
                    self.log
                        .push((false, format!("  ✓ #{number}")));
                }
            }
            TransMoveUpdate::Log { message, is_error } => {
                self.log.push((is_error, message));
            }
            TransMoveUpdate::Done {
                total_done,
                total_errors,
            } => {
                self.running = false;
                let summary = if total_errors == 0 {
                    format!("✓ Complete — {total_done} instances transferred.")
                } else {
                    format!(
                        "⚠ Complete — {total_done} transferred, {total_errors} errors."
                    )
                };
                self.log.push((total_errors > 0, summary));
            }
        }
    }
}

/// Returned by `show()` when the user presses Trans-Move.
pub struct TransMoveRequest {
    pub spec: TransMoveSpec,
    pub source: TransMoveSource,
    pub target_address: String,
}

// ---------------------------------------------------------------------------
// Background worker
// ---------------------------------------------------------------------------

/// Spawn the trans-move worker on a new thread.
pub fn spawn_trans_move_worker(
    source: TransMoveSource,
    target: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_trans_move(source, target, spec, cancel, tx.clone(), ctx.clone());
        }));
        if let Err(e) = result {
            let msg = if let Some(s) = e.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = e.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_owned()
            };
            let _ = tx.send(TransMoveUpdate::Log {
                message: format!("Internal error (panic): {msg}"),
                is_error: true,
            });
            let _ = tx.send(TransMoveUpdate::Done { total_done: 0, total_errors: 1 });
            ctx.request_repaint();
        }
    });
}

/// Retrieve one instance from `source` and store it to `target`.
/// Retries with exponential backoff on association-level rejections.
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
            std::thread::sleep(std::time::Duration::from_millis(wait_ms));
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
        if cancel.load(Ordering::Relaxed) {
            break 'studies;
        }

        // Resolve series list (query if not pre-loaded).
        let series_list: Vec<TransMoveSeries> = if study.series.is_empty() {
            match source.query_series(&study.study_uid) {
                Ok(vec) => vec
                    .into_iter()
                    .map(series_to_spec)
                    .collect(),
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
            if cancel.load(Ordering::Relaxed) {
                break 'studies;
            }

            // Resolve instance list.
            let instances: Vec<TransMoveInstance> = if series.instances.is_empty() {
                match source.query_instances(&study.study_uid, &series.series_uid, "") {
                    Ok(vec) => vec.into_iter().map(instance_to_spec).collect(),
                    Err(e) => {
                        let _ = tx.send(TransMoveUpdate::Log {
                            message: format!(
                                "Error querying instances for series {}: {e}",
                                series.series_uid
                            ),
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

            // ── Parallel worker pool ─────────────────────────────────────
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
                    let inst = match inst {
                        Ok(i) => i,
                        Err(_) => return,
                    };
                    let error = if cancel.load(Ordering::Relaxed) {
                        Some("cancelled".to_owned())
                    } else {
                        transfer_instance_from_backend(
                            &*source, &*target,
                            &study_uid, &series_uid,
                            &inst, &cancel,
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

            if cancel.load(Ordering::Relaxed) {
                break 'studies;
            }
        }
    }

    let _ = tx.send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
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
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        let total_in_series = series.instances.len();
        let _ = tx.send(TransMoveUpdate::SeriesStart {
            label: series.series_label.clone(),
            total: total_in_series,
        });
        ctx.request_repaint();

        for (index, inst) in series.instances.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            let error = transfer_local_instance(&*target, inst).err();
            let is_error = error.is_some();
            if is_error {
                total_errors += 1;
            } else {
                total_done += 1;
            }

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

    let _ = tx.send(TransMoveUpdate::Done {
        total_done,
        total_errors,
    });
    ctx.request_repaint();
}

fn run_trans_move(
    source: TransMoveSource,
    target: Arc<dyn DicomBackend>,
    spec: TransMoveSpec,
    cancel: Arc<AtomicBool>,
    tx: Sender<TransMoveUpdate>,
    ctx: egui::Context,
) {
    match source {
        TransMoveSource::Backend(source) => {
            run_backend_trans_move(source, target, spec, cancel, tx, ctx);
        }
        TransMoveSource::LocalFiles(series_list) => {
            run_local_send(target, series_list, cancel, tx, ctx);
        }
    }
}

// ── Conversion helpers ───────────────────────────────────────────────────────

fn series_to_spec(s: Series) -> TransMoveSeries {
    let label = if s.series_description.is_empty() {
        format!("[{}] #{}", s.modality, s.series_number)
    } else {
        format!("[{}] {} – {}", s.modality, s.series_number, s.series_description)
    };
    TransMoveSeries {
        series_uid: s.series_instance_uid,
        series_label: label,
        instances: Vec::new(),
    }
}

fn instance_to_spec(i: Instance) -> TransMoveInstance {
    TransMoveInstance {
        sop_uid: i.sop_instance_uid,
        sop_class_uid: i.sop_class_uid,
        instance_number: i.instance_number,
    }
}
