//! Trans-Move dialog — copy DICOM data from the active source backend to any target.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::Receiver,
};

use egui::{Color32, RichText, ScrollArea, Ui};

use crate::backend::default_connection_for_address;
use crate::backend::trans_move::{
    TransMoveRequest, TransMoveSource, TransMoveSpec, TransMoveTransport, TransMoveUpdate,
};
use crate::backend::{AddressKind, classify_address};
use crate::config::{Connection, SendDestination};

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
            ui.add(
                egui::TextEdit::singleline(&mut self.name)
                    .desired_width(100.0)
                    .hint_text("optional"),
            );
            if self.is_dimse {
                ui.label("AE Title:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.address)
                        .desired_width(120.0)
                        .hint_text("WORKSTATION"),
                );
            } else {
                ui.label("URL:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.address)
                        .desired_width(200.0)
                        .hint_text("http://..."),
                );
            }
            let can_save = !self.address.trim().is_empty();
            if ui.add_enabled(can_save, egui::Button::new("Add")).clicked() {
                let name = if self.name.trim().is_empty() {
                    None
                } else {
                    Some(self.name.trim().to_owned())
                };
                let dest = if self.is_dimse {
                    SendDestination::Dimse {
                        name,
                        ae_title: self.address.trim().to_owned(),
                    }
                } else {
                    SendDestination::DicomWeb {
                        name,
                        url: self.address.trim().to_owned(),
                    }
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

/// Which of the two jobs this dialog is doing. `Send` is the configurable
/// Trans-Move: pick a transport and a target, then press Send. `Download`
/// (plan-42) is started before the dialog opens — the target is already
/// chosen and the transport is fixed — so it shows the target read-only and
/// nothing to press but Cancel. A drag-and-drop copy between the panes of the
/// split Tree View (plan-81) is the same kind of job, onto a connection
/// instead of a folder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DialogMode {
    Send,
    Download,
}

/// The fixed target of a [`DialogMode::Download`] job, shown read-only.
#[derive(Clone)]
enum StartedTarget {
    /// "Download…" into a folder picked beforehand.
    Folder(std::path::PathBuf),
    /// A drop onto the other pane: that pane's connection, by name.
    Connection(String),
}

pub struct TransMoveDialog {
    pub open: bool,

    /// Whether this is a configurable Send or a running Download.
    mode: DialogMode,

    /// Destination, shown read-only in `DialogMode::Download`.
    started_target: Option<StartedTarget>,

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
            mode: DialogMode::Send,
            started_target: None,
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
    /// A transfer is in flight. The dialog holds one transfer at a time, so
    /// nothing may open it for another until this one is done (plan-81 §7).
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Open (or re-open) the dialog for a new scope. Resets all progress state.
    ///
    /// Refused — `false`, and the running transfer brought to the front —
    /// while a transfer runs: resetting would orphan it.
    #[must_use]
    pub fn open_for(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        history_first: Option<&str>,
    ) -> bool {
        if self.running {
            self.open = true;
            return false;
        }
        self.mode = DialogMode::Send;
        self.started_target = None;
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
        if self.target_editing.is_empty()
            && let Some(addr) = history_first
        {
            self.target_editing = addr.to_owned();
        }
        self.open = true;
        true
    }

    /// Open the dialog as a download progress view. Unlike [`open_for`] the
    /// transfer is started by the caller straight afterwards (via
    /// `mark_running`), so this never produces a `TransMoveRequest`.
    /// Refused like [`open_for`] while a transfer runs.
    #[must_use]
    pub fn open_for_download(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        dir: std::path::PathBuf,
    ) -> bool {
        self.open_started(spec, source, StartedTarget::Folder(dir))
    }

    /// Open the dialog as the progress view of a drag-and-drop copy onto the
    /// connection named `target` (plan-81 §7); otherwise like
    /// [`open_for_download`](Self::open_for_download).
    #[must_use]
    pub fn open_for_copy(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        target: String,
    ) -> bool {
        self.open_started(spec, source, StartedTarget::Connection(target))
    }

    fn open_started(
        &mut self,
        spec: TransMoveSpec,
        source: TransMoveSource,
        target: StartedTarget,
    ) -> bool {
        if self.running {
            self.open = true;
            return false;
        }
        self.mode = DialogMode::Download;
        self.started_target = Some(target);
        self.spec = Some(spec);
        self.source = Some(source);
        self.log.clear();
        self.running = false;
        self.push_enabled = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.current_series.clear();
        self.done_in_series = 0;
        self.total_in_series = 0;
        self.total_done = 0;
        self.total_errors = 0;
        self.rx = None;
        self.open = true;
        true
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

        let is_download = self.mode == DialogMode::Download;
        // The title is also an egui Window's id by default, so it must be
        // pinned explicitly now that the title varies — otherwise size and
        // position reset between the two modes.
        let title = match &self.started_target {
            _ if !is_download => "Send",
            Some(StartedTarget::Connection(_)) => "Copy",
            _ => "Download",
        };
        let mut still_open = self.open;
        egui::Window::new(title)
            .id(egui::Id::unique("trans_move_window"))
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
                let scope = spec.scope_summary();
                if !scope.is_empty() {
                    ui.label(
                        RichText::new(format!("Sends:  {scope}"))
                            .small()
                            .color(Color32::from_gray(170)),
                    );
                }
                ui.add_space(6.0);

                // A partial series can only be pushed instance by instance;
                // C-MOVE Push is offered only where that works, never as a
                // SERIES-level move that would send more (plan-67 D4).
                let cmove_blocked = (source.supports_cmove_push()
                    && spec.has_instance_subset()
                    && !source.supports_instance_cmove_push())
                .then_some(
                    "C-MOVE Push is unavailable: this archive does not serve \
                     instance-level C-MOVE, and the selection includes part of a \
                     series. Select whole series, or use Direct.",
                );
                let is_send_rs = source.supports_send_rs_push();
                let is_cmove = source.supports_cmove_push() && cmove_blocked.is_none();

                // ── Transport selector ───────────────────────────────────
                // A download's transport is fixed (Direct into a folder), so the
                // radio is Send-only.
                if is_download {
                    self.push_enabled = false;
                } else if source.supports_any_push() {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.push_enabled, false, "Direct");
                        ui.radio_value(&mut self.push_enabled, true, "Server Push");
                    });
                    ui.add_space(4.0);
                } else {
                    self.push_enabled = false;
                }

                // ── Target picker ─────────────────────────────────────────
                if is_download {
                    // Already chosen (folder picker, or the pane dropped on) —
                    // shown, not edited.
                    ui.horizontal(|ui| {
                        ui.label("Target:");
                        match self.started_target.clone() {
                            Some(StartedTarget::Folder(dir)) => {
                                ui.label(
                                    RichText::new(dir.to_string_lossy().into_owned())
                                        .monospace()
                                        .small(),
                                );
                                if ui.small_button("Open folder").clicked() {
                                    let _ = crate::reveal::open_folder(&dir);
                                }
                            }
                            Some(StartedTarget::Connection(name)) => {
                                ui.label(RichText::new(name).strong());
                            }
                            None => {}
                        }
                    });
                } else if self.push_enabled {
                    if let Some(reason) = cmove_blocked {
                        ui.label(RichText::new(reason).small().color(Color32::YELLOW));
                    }
                    // Filter destinations by what the source supports.
                    let compatible: Vec<(usize, &SendDestination)> = send_destinations
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| match d {
                            SendDestination::DicomWeb { .. } => is_send_rs,
                            SendDestination::Dimse { .. } => is_cmove,
                        })
                        .collect();

                    ui.horizontal(|ui| {
                        ui.label("Destination:");

                        let label = self
                            .selected_dest_idx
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
                                    ui.label(
                                        RichText::new("No compatible destinations saved.")
                                            .small()
                                            .color(Color32::YELLOW),
                                    );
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
                        let (badge_label, badge_color) =
                            match classify_address(&self.target_editing) {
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

                        let truncated = if self.target_editing.len() > 40 {
                            format!(
                                "…{}",
                                &self.target_editing[self.target_editing.len() - 39..]
                            )
                        } else {
                            self.target_editing.clone()
                        };
                        egui::ComboBox::from_id_salt("transmove_target_combo")
                            .selected_text(&truncated)
                            .width(230.0)
                            .show_ui(ui, |ui| {
                                // Archives first, then the send-only targets
                                // (#163) — typed addresses saved on Send.
                                let (targets, archives): (Vec<_>, Vec<_>) =
                                    history.iter().partition(|c| c.send_only());
                                for (heading, group) in
                                    [("Connections", archives), ("Send targets", targets)]
                                {
                                    if group.is_empty() {
                                        continue;
                                    }
                                    ui.label(RichText::new(heading).small().weak());
                                    for entry in group {
                                        let sel = entry.address() == self.target_editing;
                                        if ui.selectable_label(sel, entry.display_label()).clicked()
                                        {
                                            self.target_editing = entry.address().to_owned();
                                        }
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
                    // A download is already running when the dialog opens; there
                    // is nothing to start, only to cancel or close.
                    let can_start = if is_download {
                        false
                    } else if !self.running {
                        if self.push_enabled {
                            // The selection may be left over from another
                            // source, or be a destination this spec can't use.
                            self.selected_dest_idx
                                .and_then(|idx| send_destinations.get(idx))
                                .is_some_and(|d| match d {
                                    SendDestination::DicomWeb { .. } => is_send_rs,
                                    SendDestination::Dimse { .. } => is_cmove,
                                })
                        } else {
                            !self.target_editing.trim().is_empty()
                        }
                    } else {
                        false
                    };

                    let action_label = source.action_label();
                    if !is_download
                        && ui
                            .add_enabled(can_start, egui::Button::new(action_label))
                            .clicked()
                    {
                        let transport = if self.push_enabled {
                            match self
                                .selected_dest_idx
                                .and_then(|i| send_destinations.get(i))
                            {
                                Some(SendDestination::Dimse { ae_title, .. }) => {
                                    TransMoveTransport::CMovePush {
                                        destination_aet: ae_title.clone(),
                                    }
                                }
                                Some(SendDestination::DicomWeb { url, .. }) => {
                                    TransMoveTransport::SendRsPush {
                                        destination_url: url.clone(),
                                    }
                                }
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
                        if ui.button("Cancel transfer").clicked() {
                            self.cancel.store(true, Ordering::Relaxed);
                            self.log.push((false, "Cancelling…".to_owned()));
                        }
                        ui.add(egui::Spinner::new().size(16.0));
                    }
                });
                if self.running {
                    ui.label(
                        RichText::new("Closing this window cancels the transfer.")
                            .small()
                            .weak(),
                    );
                }

                ui.add_space(6.0);

                // ── Progress (Direct mode) ────────────────────────────────
                if !self.push_enabled
                    && (self.running || self.total_done > 0 || self.total_errors > 0)
                {
                    if !self.current_series.is_empty() {
                        ui.label(RichText::new(format!("Series: {}", self.current_series)).small());
                    }
                    if self.total_in_series > 0 {
                        let frac = self.done_in_series as f32 / self.total_in_series as f32;
                        ui.add(egui::ProgressBar::new(frac).text(format!(
                            "{} / {} instances",
                            self.done_in_series, self.total_in_series
                        )));
                    }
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
                self.log
                    .push((false, format!("▶ Series: {label} ({total} instances)")));
            }
            TransMoveUpdate::InstanceDone {
                number,
                modality,
                done_in_series,
                total_in_series,
                is_error,
                message,
            } => {
                self.done_in_series = done_in_series;
                self.total_in_series = total_in_series;
                let tag = if modality.is_empty() {
                    String::new()
                } else {
                    format!("[{modality}] ")
                };
                if is_error {
                    self.total_errors += 1;
                    self.log
                        .push((true, format!("  ✗ {tag}#{number}: {message}")));
                } else {
                    self.total_done += 1;
                    self.log.push((false, format!("  ✓ {tag}#{number}")));
                }
            }
            TransMoveUpdate::Log { message, is_error } => {
                self.log.push((is_error, message));
            }
            TransMoveUpdate::ServerPushProgress {
                label,
                completed,
                failed,
                warning,
                remaining,
            } => {
                // Update this label's progress line in place to avoid flooding.
                // Several transactions report in turn (SEND-RS polls up to
                // eight at once), so the line need not be the last one — but
                // a later ▶/✗ line for the label starts a fresh one.
                let prefix = format!("  {label}  ✓");
                let new_msg = format!("{prefix}{completed}  ✗{failed}  ⚠{warning}  ↻{remaining}");
                for entry in self.log.iter_mut().rev() {
                    if !entry.1.contains(&label) {
                        continue;
                    }
                    if !entry.0 && entry.1.starts_with(&prefix) {
                        entry.1 = new_msg;
                        return;
                    }
                    break;
                }
                self.log.push((false, new_msg));
            }
            TransMoveUpdate::Done {
                total_done,
                total_errors,
            } => {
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
