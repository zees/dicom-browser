//! Live-capture setup and status bar of a trace tab (plan-65 §6.3, §6.4):
//! availability guidance, interface picker, hosts/ports, the generated BPF
//! filter with an edit escape hatch and inline validation, Start/Stop.

use dicom_trace::LiveAvailability;
use dicom_trace::live::{self, Interface};
use egui::RichText;

use super::TraceAction;
use crate::config::TraceLiveSettings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Setup,
    Starting,
    Running,
    Stopped,
}

/// *Grant rights…* on the missing-rights guidance (Linux, `pkexec`).
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Grant {
    Idle,
    /// The authorization dialog is open.
    Asking,
    /// Set on the binary; they apply from the next start.
    Granted,
    Failed(String),
}

pub(super) struct LiveState {
    /// `None` while the startup probe hasn't answered.
    availability: Option<LiveAvailability>,
    /// Loaded once the library is available; refreshed on request.
    interfaces: Option<Result<Vec<Interface>, String>>,
    interface: String,
    host_a: String,
    host_b: String,
    ports: String,
    /// Default ports text, for "reset".
    default_ports: String,
    edit_raw: bool,
    raw_filter: String,
    /// Validation of the last filter text checked.
    check: Option<(String, Result<(), String>)>,
    /// The *Capture settings* window (hosts, ports, filter) is open.
    settings_open: bool,
    pub(super) phase: Phase,
    /// Device and filter of the running/last capture.
    pub(super) running_on: Option<(String, String)>,
    error: Option<String>,
    warnings: Vec<String>,
    grant: Grant,
}

impl LiveState {
    pub(super) fn new(
        availability: Option<LiveAvailability>,
        saved: &TraceLiveSettings,
        default_ports: String,
    ) -> Self {
        Self {
            availability,
            interfaces: None,
            interface: saved.interface.clone(),
            host_a: saved.host_a.clone(),
            host_b: saved.host_b.clone(),
            ports: saved.ports.clone().unwrap_or_else(|| default_ports.clone()),
            default_ports,
            edit_raw: saved.raw_filter.is_some(),
            raw_filter: saved.raw_filter.clone().unwrap_or_default(),
            check: None,
            settings_open: false,
            phase: Phase::Setup,
            running_on: None,
            error: None,
            warnings: Vec::new(),
            grant: Grant::Idle,
        }
    }

    pub(super) fn set_availability(&mut self, a: LiveAvailability) {
        if self.availability.as_ref() != Some(&a) {
            self.interfaces = None;
        }
        self.availability = Some(a);
    }

    pub(super) fn started(&mut self, warnings: Vec<String>) {
        self.phase = Phase::Running;
        self.warnings = warnings;
    }

    pub(super) fn failed(&mut self, message: String) {
        self.phase = Phase::Setup;
        self.error = Some(message);
    }

    pub(super) fn rights_granted(&mut self, result: Result<(), String>) {
        self.grant = match result {
            Ok(()) => Grant::Granted,
            Err(e) => Grant::Failed(e),
        };
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Running)
    }

    /// The BPF expression the fields describe.
    fn filter(&self) -> Result<String, String> {
        if self.edit_raw {
            Ok(self.raw_filter.trim().to_owned())
        } else {
            live::build_filter(&self.host_a, &self.host_b, &self.ports)
        }
    }

    fn settings(&self) -> TraceLiveSettings {
        TraceLiveSettings {
            interface: self.interface.clone(),
            host_a: self.host_a.clone(),
            host_b: self.host_b.clone(),
            ports: (self.ports.trim() != self.default_ports.trim()).then(|| self.ports.clone()),
            raw_filter: self.edit_raw.then(|| self.raw_filter.clone()),
        }
    }

    /// Picks the saved interface if present, else `any` (Linux), else the
    /// first interface that is up and not loopback.
    fn pick_default_interface(&mut self, list: &[Interface]) {
        if list.iter().any(|i| i.name == self.interface) {
            return;
        }
        self.interface = list
            .iter()
            .find(|i| i.name == "any")
            .or_else(|| list.iter().find(|i| i.up && i.running && !i.loopback))
            .or(list.first())
            .map(|i| i.name.clone())
            .unwrap_or_default();
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) -> Option<TraceAction> {
        let mut action = None;
        let error = ui.visuals().error_fg_color;
        let warn = ui.visuals().warn_fg_color;
        match self.availability.clone() {
            None => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label("Checking for libpcap / Npcap…");
                });
            }
            Some(LiveAvailability::Unavailable { reason }) => {
                ui.label(RichText::new(reason).color(error));
                if ui.button("Check again").clicked() {
                    action = Some(TraceAction::Reprobe);
                }
            }
            Some(LiveAvailability::NeedsRights { version, hint }) => {
                ui.label(RichText::new(hint).color(warn));
                // *Grant rights…* and *Copy command* only where there is a
                // command (Linux); macOS has none (plan-66 M3).
                let command = live::rights_command();
                if command.is_some() {
                    ui.horizontal(|ui| match &self.grant {
                        Grant::Idle | Grant::Failed(_) => {
                            if ui
                                .button("Grant rights…")
                                .on_hover_text(
                                    "Run the command with your password (pkexec), then restart \
                                     the browser",
                                )
                                .clicked()
                            {
                                self.grant = Grant::Asking;
                                action = Some(TraceAction::GrantRights);
                            }
                        }
                        Grant::Asking => {
                            ui.add(egui::Spinner::new());
                            ui.label("Waiting for authorization…");
                        }
                        Grant::Granted => {
                            ui.label("Rights granted; they apply from the next start.");
                            if ui.button("Restart now").clicked() {
                                action = Some(TraceAction::Restart);
                            }
                        }
                    });
                }
                if let Grant::Failed(e) = &self.grant {
                    ui.label(RichText::new(e).color(error));
                }
                ui.horizontal(|ui| {
                    if let Some(command) = command
                        && ui.button("Copy command").clicked()
                    {
                        ui.ctx().copy_text(command);
                    }
                    if ui.button("Check again").clicked() {
                        action = Some(TraceAction::Reprobe);
                    }
                    ui.label(RichText::new(version).small().weak());
                });
            }
            Some(LiveAvailability::Available { version, warning }) => {
                if let Some(w) = warning {
                    ui.label(RichText::new(w).color(warn));
                }
                action = match self.phase {
                    Phase::Running | Phase::Starting => self.show_running(ui),
                    Phase::Setup | Phase::Stopped => self.show_setup(ui, &version),
                };
            }
        }
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).color(error));
            // A permission-denied Start carries the rights hint (with a
            // command on Linux only).
            if let Some(command) = live::rights_command()
                && e.contains(&command)
                && ui.button("Copy command").clicked()
            {
                ui.ctx().copy_text(command);
            }
        }
        for w in &self.warnings {
            ui.label(RichText::new(w).color(warn));
        }
        action
    }

    fn show_running(&mut self, ui: &mut egui::Ui) -> Option<TraceAction> {
        let mut action = None;
        ui.horizontal(|ui| {
            if self.phase == Phase::Starting {
                ui.add(egui::Spinner::new());
                ui.label("Starting capture…");
            } else {
                ui.label(RichText::new("●").color(ui.visuals().error_fg_color));
                let (dev, filter) = self.running_on.clone().unwrap_or_default();
                // The BPF filter only as a tooltip: inline, its width pins the panel.
                ui.label(RichText::new(format!("Capturing on {dev}")).strong())
                    .on_hover_text(RichText::new(filter).monospace());
            }
            if ui.button("⏹ Stop").clicked() {
                action = Some(TraceAction::StopLive);
            }
        });
        action
    }

    fn show_setup(&mut self, ui: &mut egui::Ui, version: &str) -> Option<TraceAction> {
        let mut action = None;
        if self.interfaces.is_none() {
            let list = live::interfaces();
            if let Ok(list) = &list {
                self.pick_default_interface(list);
            }
            self.interfaces = Some(list);
        }
        // Validated every frame: Start depends on it, the window may be closed.
        let filter = self.filter();
        if let Ok(f) = &filter
            && self.check.as_ref().is_none_or(|(checked, _)| checked != f)
        {
            self.check = Some((f.clone(), live::check_filter(f)));
        }
        let problem = match &filter {
            Err(e) => Some(e.clone()),
            Ok(_) => match &self.check {
                Some((_, Err(e))) => Some(e.clone()),
                _ => None,
            },
        };
        let mut refresh = false;
        ui.horizontal(|ui| {
            ui.label("Interface");
            match &self.interfaces {
                Some(Ok(list)) => {
                    let current = list
                        .iter()
                        .find(|i| i.name == self.interface)
                        .map(interface_label)
                        .unwrap_or_else(|| "(choose)".to_owned());
                    egui::ComboBox::from_id_salt("trace_live_iface")
                        .width(320.0)
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            for i in list {
                                ui.selectable_value(
                                    &mut self.interface,
                                    i.name.clone(),
                                    interface_label(i),
                                );
                            }
                        });
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                }
                None => {}
            }
            refresh = ui
                .small_button("⟳")
                .on_hover_text("Refresh the list")
                .clicked();
            let hover = match &filter {
                Ok(f) if f.is_empty() => {
                    "Hosts, ports and filter — capturing everything".to_owned()
                }
                Ok(f) => format!("Hosts, ports and filter — current filter:\n{f}"),
                Err(e) => e.clone(),
            };
            if ui.button("Settings…").on_hover_text(hover).clicked() {
                self.settings_open = !self.settings_open;
            }
            let label = if self.phase == Phase::Stopped {
                "▶ Start new capture"
            } else {
                "▶ Start capture"
            };
            let start = ui
                .add_enabled(
                    problem.is_none() && !self.interface.is_empty(),
                    egui::Button::new(label),
                )
                .on_hover_text(if self.phase == Phase::Stopped {
                    "Replaces the trace shown below"
                } else {
                    "Capture on the chosen interface"
                });
            if start.clicked()
                && let Ok(filter) = &filter
            {
                self.error = None;
                self.warnings.clear();
                self.phase = Phase::Starting;
                self.settings_open = false;
                self.running_on = Some((self.interface.clone(), filter.clone()));
                action = Some(TraceAction::StartLive {
                    config: dicom_trace::LiveConfig {
                        interface: self.interface.clone(),
                        filter: filter.clone(),
                    },
                    remember: self.settings(),
                });
            }
            ui.label(RichText::new(version).small().weak());
        });
        if let Some(p) = &problem {
            ui.label(
                RichText::new(format!("Capture filter: {p}")).color(ui.visuals().error_fg_color),
            );
        }
        if refresh {
            self.interfaces = None;
        }
        self.show_settings_window(ui.ctx(), problem.as_deref());
        action
    }

    /// Hosts, ports and the BPF filter (with its *Edit* escape hatch).
    fn show_settings_window(&mut self, ctx: &egui::Context, problem: Option<&str>) {
        let mut open = self.settings_open;
        let mut close = false;
        egui::Window::new("Capture settings")
            .id(egui::Id::unique("trace_live_settings"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                egui::Grid::new("trace_live_setup")
                    .num_columns(2)
                    .spacing([8.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Hosts");
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                !self.edit_raw,
                                egui::TextEdit::singleline(&mut self.host_a)
                                    .hint_text("any host")
                                    .desired_width(140.0),
                            );
                            ui.label("↔");
                            ui.add_enabled(
                                !self.edit_raw,
                                egui::TextEdit::singleline(&mut self.host_b)
                                    .hint_text("any host")
                                    .desired_width(140.0),
                            );
                        });
                        ui.end_row();
                        ui.label("Ports");
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                !self.edit_raw,
                                egui::TextEdit::singleline(&mut self.ports)
                                    .hint_text("all TCP ports")
                                    .desired_width(240.0),
                            );
                            if ui
                                .add_enabled(!self.edit_raw, egui::Button::new("Defaults").small())
                                .clicked()
                            {
                                self.ports = self.default_ports.clone();
                            }
                        });
                        ui.end_row();
                        ui.label("Filter");
                        let generated =
                            live::build_filter(&self.host_a, &self.host_b, &self.ports);
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut self.edit_raw, "Edit").changed()
                                && self.edit_raw
                                && self.raw_filter.is_empty()
                            {
                                self.raw_filter = generated.clone().unwrap_or_default();
                            }
                            if self.edit_raw {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.raw_filter)
                                        .font(egui::TextStyle::Monospace)
                                        .hint_text("BPF expression, empty = everything")
                                        .desired_width(420.0),
                                );
                            } else if let Ok(f) = &generated {
                                ui.label(RichText::new(f).monospace());
                            }
                        });
                        ui.end_row();
                    });
                if let Some(p) = problem {
                    ui.label(RichText::new(p).color(ui.visuals().error_fg_color));
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    close = ui.button("Close").clicked();
                    ui.label(
                        RichText::new("Hosts and ports only limit what is captured; DICOM is recognised by content.")
                            .small()
                            .weak(),
                    );
                });
            });
        self.settings_open = open && !close;
    }
}

fn interface_label(i: &Interface) -> String {
    let mut s = match &i.description {
        Some(d) if !d.is_empty() && *d != i.name => format!("{d} ({})", i.name),
        _ => i.name.clone(),
    };
    if !i.addresses.is_empty() {
        let addrs: Vec<String> = i.addresses.iter().map(ToString::to_string).collect();
        s += &format!(" — {}", addrs.join(", "));
    }
    if !i.up {
        s += " [down]";
    }
    s
}
