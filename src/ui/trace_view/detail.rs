//! Detail pane for the selected event: the negotiation table for
//! A-ASSOCIATE-RQ/AC, decoded statuses and request/response links for DIMSE
//! messages and HTTP exchanges, the command set / dataset in the attribute
//! viewer, and HTTP bodies (DICOM JSON datasets, multipart instances, text).

use dicom_core::Tag;
use dicom_core::dictionary::DataDictionary as _;
use dicom_dictionary_std::StandardDataDictionary;
use dicom_object::InMemDicomObject;
use dicom_trace::describe::{
    describe_abort, describe_http_response, describe_reject, describe_status, is_credential_header,
    pc_result_name, uid_name, user_identity_kind_name,
};
use dicom_trace::export::CapturedInstance;
use dicom_trace::{
    BodyContent, BodyPart, ConnectionId, DatasetRef, DatasetStorage, DimseMessage, DimseOp,
    Direction, EventId, EventKind, HttpBody, Operation, StowOutcome, TraceEvent, TraceStore,
    UserInfo, header as http_header,
};
use egui::RichText;

use super::{
    CapturedFile, SendTarget, TraceAction, clock, send_target_menu, status_color, uid_label,
};
use crate::ui::attribute_editor::AttributeEditorDialog;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum View {
    #[default]
    Summary,
    Command,
    Dataset,
    /// An HTTP body: one of its datasets, instances or its text.
    Body,
}

/// One thing in an HTTP body the Body view can show.
enum Item<'a> {
    Instance(&'a DatasetRef),
    /// Dataset `n` of a DICOM JSON body.
    Json(usize),
    Text(&'a [u8], bool),
    Other(&'a HttpBody),
}

fn items(body: &HttpBody) -> Vec<Item<'_>> {
    match &body.content {
        BodyContent::DicomJson { datasets, .. } => (0..*datasets).map(Item::Json).collect(),
        BodyContent::Multipart(parts) => parts.iter().filter_map(|p| item(&p.body)).collect(),
        _ => item(body).into_iter().collect(),
    }
}

/// A non-JSON body, or a multipart part, as one item.
fn item(b: &HttpBody) -> Option<Item<'_>> {
    match &b.content {
        BodyContent::Empty => None,
        BodyContent::Dicom(d) => Some(Item::Instance(d)),
        BodyContent::Text { bytes, truncated } => Some(Item::Text(bytes, *truncated)),
        BodyContent::DicomJson { json, .. } => Some(Item::Text(json, false)),
        BodyContent::Multipart(_) | BodyContent::Binary => Some(Item::Other(b)),
    }
}

#[derive(Default)]
pub(super) struct DetailState {
    view: View,
    editor: AttributeEditorDialog,
    /// What `editor` currently shows: event, view, body item.
    loaded: Option<(EventId, View, usize)>,
    load_error: Option<String>,
    /// Show user identity values instead of masking them.
    reveal_identity: bool,
    /// Show credential header values instead of masking them.
    reveal_credentials: bool,
    /// The body item shown, and the event it belongs to.
    item: usize,
    item_event: Option<EventId>,
    /// The parsed DICOM JSON of the event the Body view shows.
    json: Option<(EventId, Result<Vec<InMemDicomObject>, String>)>,
}

impl DetailState {
    /// Returns an event to select (a request/response link) and an action.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        store: &TraceStore,
        selected: Option<EventId>,
        send_targets: &[SendTarget],
    ) -> (Option<EventId>, Option<TraceAction>) {
        let mut select = None;
        let mut action = None;
        let Some(ev) = selected.and_then(|id| store.event(id)) else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("Select an event to see its details.")
                        .italics()
                        .color(ui.visuals().weak_text_color()),
                );
            });
            return (None, None);
        };
        header(ui, store, ev, &mut select);
        if self.item_event != Some(ev.id) {
            self.item_event = Some(ev.id);
            self.item = 0;
        }
        let msg = match &ev.kind {
            EventKind::Dimse(m) => Some(m.as_ref()),
            _ => None,
        };
        let body = match &ev.kind {
            EventKind::HttpRequest(r) => Some(&r.body),
            EventKind::HttpResponse(r) => Some(&r.body),
            _ => None,
        };
        let body_items = body.map(items).unwrap_or_default();
        self.item = self.item.min(body_items.len().saturating_sub(1));
        if body.is_some() {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.view, View::Summary, "Summary");
                ui.add_enabled_ui(!body_items.is_empty(), |ui| {
                    ui.selectable_value(&mut self.view, View::Body, "Body");
                });
                if body_items.len() > 1 {
                    ui.separator();
                    let n = body_items.len();
                    if ui.small_button("◀").clicked() {
                        self.item = self.item.saturating_sub(1);
                    }
                    let mut shown = self.item + 1;
                    ui.add(egui::DragValue::new(&mut shown).range(1..=n));
                    self.item = shown - 1;
                    if ui.small_button("▶").clicked() {
                        self.item = (self.item + 1).min(n - 1);
                    }
                    ui.label(format!("of {n}"));
                }
                if let Some(Item::Instance(ds)) = body_items.get(self.item) {
                    ui.separator();
                    let inst = CapturedInstance::of_part(ev.id, ds);
                    dataset_buttons(ui, &inst, send_targets, &mut action);
                }
            });
        }
        if let Some(m) = msg {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.view, View::Summary, "Summary");
                ui.selectable_value(&mut self.view, View::Command, "Command set");
                ui.add_enabled_ui(m.dataset.is_some(), |ui| {
                    ui.selectable_value(&mut self.view, View::Dataset, "Dataset");
                });
                ui.separator();
                instance_buttons(ui, m, send_targets, &mut action);
            });
        }
        ui.separator();
        let view = match (msg, body) {
            (Some(m), _) if self.view == View::Dataset && m.dataset.is_none() => View::Summary,
            (Some(_), _) if self.view == View::Body => View::Summary,
            (Some(_), _) => self.view,
            (None, Some(_)) if self.view == View::Body && !body_items.is_empty() => View::Body,
            _ => View::Summary,
        };
        if let (View::Body, Some(b)) = (view, body) {
            self.show_body(ui, ev, b, &body_items);
            return (select, action);
        }
        match (view, msg) {
            (View::Command | View::Dataset, Some(m)) => {
                if self.loaded != Some((ev.id, view, 0)) {
                    self.load(ev.id, m, view);
                }
                if let Some(e) = &self.load_error {
                    ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                } else {
                    ui.push_id("trace_attr_view", |ui| {
                        self.editor.show_inline(ui);
                    });
                }
            }
            _ => {
                egui::ScrollArea::both()
                    .id_salt("trace_detail_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| match &ev.kind {
                        EventKind::AssociateRq(_) | EventKind::AssociateAc(_) => {
                            self.negotiation(ui, store, ev);
                        }
                        EventKind::Dimse(m) => {
                            dimse_summary(ui, store, ev, m, &mut select);
                        }
                        EventKind::HttpRequest(_) | EventKind::HttpResponse(_) => {
                            if let Some(part) = http_summary(
                                ui,
                                store,
                                ev,
                                &mut select,
                                &mut self.reveal_credentials,
                            ) {
                                self.item = part;
                                self.view = View::Body;
                            }
                        }
                        other => simple_summary(ui, other),
                    });
            }
        }
        (select, action)
    }

    /// The Body view: a dataset in the attribute viewer, or text.
    fn show_body(&mut self, ui: &mut egui::Ui, ev: &TraceEvent, body: &HttpBody, items: &[Item]) {
        let weak = |ui: &mut egui::Ui, text: String| {
            ui.label(
                RichText::new(text)
                    .italics()
                    .color(ui.visuals().weak_text_color()),
            );
        };
        let Some(item) = items.get(self.item) else {
            return;
        };
        match item {
            Item::Text(bytes, truncated) => {
                if *truncated {
                    weak(
                        ui,
                        "Only the first 4 MiB of this body were kept.".to_owned(),
                    );
                }
                show_text(ui, bytes);
            }
            Item::Other(b) => weak(
                ui,
                format!(
                    "{}, {} bytes: not kept (bulk data, images and multipart parts the trace does not decode).",
                    b.content_type.as_deref().unwrap_or("no Content-Type"),
                    b.len
                ),
            ),
            Item::Instance(_) | Item::Json(_) => {
                if self.loaded != Some((ev.id, View::Body, self.item)) {
                    self.load_body_item(ev, body, item);
                }
                if let Some(e) = &self.load_error {
                    ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                } else {
                    ui.push_id("trace_attr_view", |ui| {
                        self.editor.show_inline(ui);
                    });
                }
            }
        }
    }

    fn load_body_item(&mut self, ev: &TraceEvent, body: &HttpBody, item: &Item) {
        self.loaded = Some((ev.id, View::Body, self.item));
        self.load_error = None;
        let label = ev.kind.label();
        match item {
            Item::Instance(ds) => {
                let title = format!("Instance in #{} {label}", ev.id.0);
                let outcome = match ds.load_file(None, None) {
                    Ok(file) => {
                        self.editor.view_file_object(title, file);
                        Ok(())
                    }
                    Err(_) => ds.load().map(|obj| self.editor.view_dataset(title, &obj)),
                };
                if let Err(e) = outcome {
                    self.load_error = Some(format!("Could not parse: {e}"));
                }
            }
            Item::Json(i) => {
                if self.json.as_ref().map(|(id, _)| *id) != Some(ev.id) {
                    let parsed = body
                        .content
                        .dicom_json()
                        .unwrap_or_else(|| Err("not DICOM JSON".to_owned()));
                    self.json = Some((ev.id, parsed));
                }
                match self.json.as_ref().map(|(_, r)| r) {
                    Some(Ok(objects)) => match objects.get(*i) {
                        Some(obj) => {
                            let title = format!(
                                "Dataset {} of {} in #{} {label}",
                                i + 1,
                                objects.len(),
                                ev.id.0
                            );
                            self.editor.view_dataset(title, obj);
                        }
                        None => self.load_error = Some("No such dataset.".to_owned()),
                    },
                    Some(Err(e)) => self.load_error = Some(format!("Could not parse: {e}")),
                    None => {}
                }
            }
            Item::Text(..) | Item::Other(_) => {}
        }
    }

    fn load(&mut self, id: EventId, m: &DimseMessage, view: View) {
        self.loaded = Some((id, view, 0));
        self.load_error = None;
        let outcome = match (view, &m.dataset) {
            (View::Dataset, None) => {
                self.load_error = Some("This message has no dataset.".to_owned());
                return;
            }
            (View::Dataset, Some(ds)) => {
                let ts = uid_name(&ds.transfer_syntax).unwrap_or(&ds.transfer_syntax);
                let title = format!("Dataset of #{} {} — {ts}", id.0, m.op.name());
                // With a file meta behind the tree, Pixel Data renders; a
                // dataset without SOP UIDs (a query) falls back to the tree.
                let c = &m.command;
                match ds.load_file(
                    c.affected_sop_class.as_deref(),
                    c.affected_sop_instance.as_deref(),
                ) {
                    Ok(file) => {
                        self.editor.view_file_object(title, file);
                        Ok(())
                    }
                    Err(_) => ds.load().map(|obj| self.editor.view_dataset(title, &obj)),
                }
            }
            _ => m.command_object().map(|obj| {
                let title = format!("Command set of #{} {}", id.0, m.op.name());
                self.editor.view_dataset(title, &obj)
            }),
        };
        if let Err(e) = outcome {
            self.load_error = Some(format!("Could not parse: {e}"));
        }
    }

    /// The presentation-context table and both sides' user information.
    fn negotiation(&mut self, ui: &mut egui::Ui, store: &TraceStore, ev: &TraceEvent) {
        let dicom_trace::Negotiation { rq, ac, rows } = store.negotiation(ev.connection);
        let accepted = rows.iter().filter(|r| r.accepted()).count();
        ui.strong(format!(
            "Presentation contexts: {} proposed, {}",
            rows.len(),
            if ac.is_some() {
                format!("{accepted} accepted, {} rejected", rows.len() - accepted)
            } else {
                "no A-ASSOCIATE-AC captured".to_owned()
            }
        ));
        let error = ui.visuals().error_fg_color;
        egui::Grid::new("trace_negotiation")
            .striped(true)
            .num_columns(5)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                ui.strong("ID");
                ui.strong("Abstract syntax");
                ui.strong("Proposed transfer syntaxes");
                ui.strong("Result");
                ui.strong("Accepted transfer syntax");
                ui.end_row();
                for r in &rows {
                    let rejected = ac.is_some() && !r.accepted();
                    let color = |t: RichText| if rejected { t.color(error) } else { t };
                    ui.label(r.id.to_string());
                    let abs = if r.abstract_syntax.is_empty() {
                        "(A-ASSOCIATE-RQ not captured)".to_owned()
                    } else {
                        uid_name(&r.abstract_syntax)
                            .unwrap_or(&r.abstract_syntax)
                            .to_owned()
                    };
                    ui.label(color(RichText::new(abs)))
                        .on_hover_text(&r.abstract_syntax);
                    let proposed: Vec<&str> = r
                        .proposed_ts
                        .iter()
                        .map(|t| uid_name(t).unwrap_or(t))
                        .collect();
                    ui.label(proposed.join("\n"))
                        .on_hover_text(r.proposed_ts.join("\n"));
                    let result = match (r.result, ac.is_some()) {
                        (u8::MAX, false) => "—".to_owned(),
                        (u8::MAX, true) => "missing from A-ASSOCIATE-AC".to_owned(),
                        (code, _) => pc_result_name(code).to_owned(),
                    };
                    ui.label(color(RichText::new(result)));
                    match &r.accepted_ts {
                        Some(ts) => ui.label(uid_name(ts).unwrap_or(ts)).on_hover_text(ts),
                        None => ui.label(""),
                    };
                    ui.end_row();
                }
            });

        ui.add_space(10.0);
        ui.strong("Association parameters");
        let note_rq = rq.and_then(|r| r.lenient_note.as_deref());
        let note_ac = ac.and_then(|a| a.lenient_note.as_deref());
        let reveal = self.reveal_identity;
        egui::Grid::new("trace_user_info")
            .striped(true)
            .num_columns(3)
            .spacing([12.0, 4.0])
            .show(ui, |ui| {
                ui.label("");
                ui.strong("Requestor (A-ASSOCIATE-RQ)");
                ui.strong("Acceptor (A-ASSOCIATE-AC)");
                ui.end_row();
                let mut row = |name: &str, a: String, b: String| {
                    ui.label(name);
                    ui.label(a);
                    ui.label(b);
                    ui.end_row();
                };
                row(
                    "Calling / called AE",
                    rq.map(|r| format!("{} → {}", r.calling_ae, r.called_ae))
                        .unwrap_or_default(),
                    ac.map(|a| format!("{} → {}", a.calling_ae, a.called_ae))
                        .unwrap_or_default(),
                );
                row(
                    "Application context",
                    rq.map(|r| uid_label(&r.application_context))
                        .unwrap_or_default(),
                    ac.map(|a| uid_label(&a.application_context))
                        .unwrap_or_default(),
                );
                row(
                    "Protocol version",
                    rq.map(|r| r.protocol_version.to_string())
                        .unwrap_or_default(),
                    ac.map(|a| a.protocol_version.to_string())
                        .unwrap_or_default(),
                );
                let users = (rq.map(|r| &r.user), ac.map(|a| &a.user));
                let both = |f: &dyn Fn(&UserInfo) -> String| {
                    (
                        users.0.map(f).unwrap_or_default(),
                        users.1.map(f).unwrap_or_default(),
                    )
                };
                let (a, b) = both(&|u| match u.max_pdu_length {
                    Some(0) => "unlimited".to_owned(),
                    Some(n) => format!("{n} bytes"),
                    None => "not sent".to_owned(),
                });
                row("Max PDU length received", a, b);
                let (a, b) = both(&|u| u.implementation_class_uid.clone().unwrap_or_default());
                row("Implementation class UID", a, b);
                let (a, b) = both(&|u| u.implementation_version_name.clone().unwrap_or_default());
                row("Implementation version", a, b);
                let (a, b) = both(&|u| {
                    u.async_ops
                        .map(|(i, p)| format!("{i} invoked / {p} performed"))
                        .unwrap_or_else(|| "not negotiated (synchronous)".to_owned())
                });
                row("Asynchronous operations", a, b);
                let (a, b) = both(&|u| {
                    u.roles
                        .iter()
                        .map(|r| {
                            let roles = match (r.scu, r.scp) {
                                (true, true) => "SCU+SCP",
                                (true, false) => "SCU",
                                (false, true) => "SCP",
                                (false, false) => "none",
                            };
                            format!(
                                "{}: {roles}",
                                uid_name(&r.sop_class).unwrap_or(&r.sop_class)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                row("SCP/SCU role selection", a, b);
                let (a, b) = both(&|u| match &u.user_identity {
                    Some(id) => {
                        let value = |v: &[u8]| {
                            if reveal {
                                String::from_utf8_lossy(v).into_owned()
                            } else {
                                format!("•••• ({} bytes)", v.len())
                            }
                        };
                        let mut s = format!(
                            "{}{}\nprimary: {}",
                            user_identity_kind_name(id.kind),
                            if id.positive_response_requested {
                                ", response requested"
                            } else {
                                ""
                            },
                            value(&id.primary)
                        );
                        if !id.secondary.is_empty() {
                            s += &format!("\nsecondary: {}", value(&id.secondary));
                        }
                        s
                    }
                    None => match &u.user_identity_response {
                        Some(r) => format!("server response ({} bytes)", r.len()),
                        None => String::new(),
                    },
                });
                row("User identity", a, b);
                let (a, b) = both(&|u| {
                    u.extended_negotiation
                        .iter()
                        .map(|(uid, data)| {
                            format!("{}: {} bytes", uid_name(uid).unwrap_or(uid), data.len())
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                row("Extended negotiation", a, b);
                let (a, b) = both(&|u| {
                    u.unknown
                        .iter()
                        .map(|(t, d)| format!("item {t:02X}H, {} bytes", d.len()))
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                row("Other user items", a, b);
                if note_rq.is_some() || note_ac.is_some() {
                    row(
                        "Decoding note",
                        note_rq.unwrap_or_default().to_owned(),
                        note_ac.unwrap_or_default().to_owned(),
                    );
                }
            });
        let has_identity = rq.is_some_and(|r| r.user.user_identity.is_some());
        if has_identity {
            ui.checkbox(&mut self.reveal_identity, "Reveal user identity values");
        }
    }
}

/// `#id  label  time  from → to`, and the C-MOVE a sub-association serves.
fn header(ui: &mut egui::Ui, store: &TraceStore, ev: &TraceEvent, select: &mut Option<EventId>) {
    let (from, to) = match store.connection(ev.connection) {
        Some(c) => match ev.direction {
            Direction::ClientToServer => (c.meta.client.to_string(), c.meta.server.to_string()),
            Direction::ServerToClient => (c.meta.server.to_string(), c.meta.client.to_string()),
        },
        None => Default::default(),
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("#{}", ev.id.0)).weak());
        ui.label(RichText::new(ev.kind.label()).strong().size(15.0));
        ui.label(clock(ev.ts));
        ui.label(RichText::new(format!("{from} → {to}")).weak());
        if let Some(c) = store.connection(ev.connection)
            && let Some(g) = store.web_study_of(ev.id)
        {
            ui.separator();
            ui.label(RichText::new(c.label()).weak());
            ui.label(format!("study: {}", store.web_study_label(g)));
        }
        if let Some((t, confirmed)) = store.move_parent(ev.connection) {
            ui.separator();
            ui.label("Sub-operation of");
            if ui
                .link(format!(
                    "C-MOVE #{} on association #{}",
                    t.request.0, t.connection.0
                ))
                .on_hover_text(if confirmed {
                    "Confirmed by the C-STORE's Move Originator fields"
                } else {
                    "Inferred: this association's called AE is the C-MOVE's Move Destination"
                })
                .clicked()
            {
                *select = Some(t.request);
            }
        }
    });
}

/// The first event of an association, to jump to it.
fn first_event(store: &TraceStore, conn: ConnectionId) -> Option<EventId> {
    store.connection(conn)?.event_ids.first().copied()
}

fn simple_summary(ui: &mut egui::Ui, kind: &EventKind) {
    let error = ui.visuals().error_fg_color;
    match kind {
        EventKind::AssociateRj {
            result,
            source,
            reason,
        } => {
            ui.label(RichText::new(describe_reject(*result, *source, *reason)).color(error));
            let hint = match (*source, *reason) {
                (1, 3) => Some(
                    "The acceptor does not know the calling AE title: check that it is configured on the peer.",
                ),
                (1, 7) => Some(
                    "The called AE title is wrong for this peer: check the AE title in the requestor's configuration.",
                ),
                (1, 2) => Some("The peer does not support the DICOM application context."),
                (3, _) => Some(
                    "The peer is overloaded or has reached its association limit; retrying later may work.",
                ),
                _ => None,
            };
            if let Some(h) = hint {
                ui.label(RichText::new(h).italics());
            }
        }
        EventKind::Abort { source, reason } => {
            ui.label(RichText::new(describe_abort(*source, *reason)).color(error));
        }
        EventKind::ReleaseRq => {
            ui.label("Release of the association requested.");
        }
        EventKind::ReleaseRp => {
            ui.label("Release confirmed.");
        }
        EventKind::Desync {
            bytes_missing,
            bytes_discarded,
        } => {
            ui.label(
                RichText::new(format!(
                    "{bytes_missing} bytes of this direction are missing from the capture \
                     (packet loss while capturing, or a capture filter)."
                ))
                .color(ui.visuals().warn_fg_color),
            );
            if *bytes_discarded > 0 {
                ui.label(format!(
                    "{bytes_discarded} already-received bytes of an incomplete message were discarded."
                ));
            }
            ui.label("Decoding resumed at the next PDU header; messages in flight across the gap are marked.");
        }
        EventKind::ProtocolError { message } => {
            ui.label(RichText::new(message).color(error));
        }
        _ => {}
    }
}

fn dimse_summary(
    ui: &mut egui::Ui,
    store: &TraceStore,
    ev: &TraceEvent,
    m: &DimseMessage,
    select: &mut Option<EventId>,
) {
    let assoc = store
        .connection(ev.connection)
        .and_then(|c| c.association());
    let error = ui.visuals().error_fg_color;
    egui::Grid::new("trace_dimse")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            let row = |ui: &mut egui::Ui, name: &str, value: RichText| {
                ui.label(name);
                ui.label(value);
                ui.end_row();
            };
            let ctx = assoc.and_then(|a| a.contexts.iter().find(|c| c.id == m.pc_id));
            let pc = match ctx {
                Some(c) => format!(
                    "{} — {} — {}",
                    m.pc_id,
                    uid_name(&c.abstract_syntax).unwrap_or(&c.abstract_syntax),
                    c.accepted_ts
                        .as_deref()
                        .map(|t| uid_name(t).unwrap_or(t))
                        .unwrap_or("not accepted")
                ),
                None => format!("{} (negotiation not captured)", m.pc_id),
            };
            row(ui, "Presentation context", RichText::new(pc));
            if let Some(id) = m.message_id {
                row(ui, "Message ID", RichText::new(id.to_string()));
            }
            if let Some(id) = m.responds_to {
                row(ui, "Responds to message ID", RichText::new(id.to_string()));
            }
            if let Some(code) = m.status {
                let info = describe_status(m.op, code);
                let color = status_color(ui, info.category);
                row(ui, "Status", RichText::new(info.text).color(color).strong());
            }
            let c = &m.command;
            if let Some(v) = &c.error_comment {
                row(ui, "Error comment", RichText::new(v).color(error));
            }
            if !c.offending_elements.is_empty() {
                let tags: Vec<String> =
                    c.offending_elements.iter().map(|t| tag_label(*t)).collect();
                row(
                    ui,
                    "Offending elements",
                    RichText::new(tags.join("\n")).color(error),
                );
            }
            if let Some(v) = c.error_id {
                row(ui, "Error ID", RichText::new(format!("{v:04X}H")));
            }
            for (name, uid) in [
                ("Affected SOP class", &c.affected_sop_class),
                ("Requested SOP class", &c.requested_sop_class),
                ("Affected SOP instance", &c.affected_sop_instance),
                ("Requested SOP instance", &c.requested_sop_instance),
            ] {
                if let Some(uid) = uid {
                    row(ui, name, RichText::new(uid_label(uid)));
                }
            }
            if let Some(p) = c.priority {
                let name = match p {
                    0 => "medium",
                    1 => "high",
                    2 => "low",
                    _ => "invalid",
                };
                row(ui, "Priority", RichText::new(name));
            }
            if let Some(v) = &c.move_destination {
                row(ui, "Move destination", RichText::new(v));
            }
            if c.remaining.is_some() || c.completed.is_some() || c.failed.is_some() {
                let n = |v: Option<u16>| v.map(|v| v.to_string()).unwrap_or_else(|| "—".to_owned());
                row(
                    ui,
                    "Sub-operations",
                    RichText::new(format!(
                        "{} remaining, {} completed, {} failed, {} warning",
                        n(c.remaining),
                        n(c.completed),
                        n(c.failed),
                        n(c.warning)
                    )),
                );
            }
            if let Some(ae) = &c.move_originator_ae {
                let id = c
                    .move_originator_message_id
                    .map(|i| format!(", message ID {i}"))
                    .unwrap_or_default();
                row(ui, "Move originator", RichText::new(format!("{ae}{id}")));
            }
            if let Some(v) = c.event_type_id {
                row(ui, "Event type ID", RichText::new(v.to_string()));
            }
            if let Some(v) = c.action_type_id {
                row(ui, "Action type ID", RichText::new(v.to_string()));
            }
            if let Some(ds) = &m.dataset {
                let ts = uid_name(&ds.transfer_syntax).unwrap_or(&ds.transfer_syntax);
                let guessed = if m.ts_guessed {
                    " (guessed: negotiation not captured)"
                } else {
                    ""
                };
                row(
                    ui,
                    "Dataset",
                    RichText::new(format!("{} bytes, {ts}{guessed}", ds.len)),
                );
                for (tag, value) in &ds.summary {
                    row(ui, &tag_name(*tag), RichText::new(value));
                }
                if let Some(e) = &ds.parse_error {
                    row(ui, "Dataset problem", RichText::new(e).color(error));
                }
            }
            if let Some(e) = &m.parse_error {
                row(ui, "Decoding problem", RichText::new(e).color(error));
            }
        });

    ui.add_space(8.0);
    transaction_links(ui, store, ev, m.op.is_response(), select);
}

/// The request's responses, or the response's request, with the round
/// trip; C-MOVE sub-associations.
fn transaction_links(
    ui: &mut egui::Ui,
    store: &TraceStore,
    ev: &TraceEvent,
    is_response: bool,
    select: &mut Option<EventId>,
) {
    match store.transaction_of(ev.id) {
        Some(tx) if tx.request == ev.id => {
            ui.horizontal_wrapped(|ui| {
                if tx.responses.is_empty() {
                    ui.label(
                        RichText::new("No response captured.").color(ui.visuals().warn_fg_color),
                    );
                } else {
                    ui.label(format!("Responses ({}):", tx.responses.len()));
                    let shown: Vec<EventId> = if tx.responses.len() > 12 {
                        tx.responses[..5]
                            .iter()
                            .chain(&tx.responses[tx.responses.len() - 5..])
                            .copied()
                            .collect()
                    } else {
                        tx.responses.clone()
                    };
                    for (i, id) in shown.iter().enumerate() {
                        if tx.responses.len() > 12 && i == 5 {
                            ui.label("…");
                        }
                        if ui.link(format!("#{}", id.0)).clicked() {
                            *select = Some(*id);
                        }
                    }
                }
                if let Some(rtt) = tx.rtt {
                    ui.label(format!("round trip {:.1} ms", rtt.as_secs_f64() * 1e3));
                }
                if let Some(cancel) = tx.cancel
                    && ui.link(format!("C-CANCEL #{}", cancel.0)).clicked()
                {
                    *select = Some(cancel);
                }
            });
            sub_associations(ui, store, tx, select);
        }
        Some(tx) => {
            ui.horizontal(|ui| {
                ui.label("Request:");
                if ui
                    .link(format!("#{} {}", tx.request.0, tx.op.name()))
                    .clicked()
                {
                    *select = Some(tx.request);
                }
                if tx.responses.last() == Some(&ev.id)
                    && let Some(rtt) = tx.rtt
                {
                    ui.label(format!("round trip {:.1} ms", rtt.as_secs_f64() * 1e3));
                }
            });
            sub_associations(ui, store, tx, select);
        }
        None if is_response => {
            ui.label(
                RichText::new("The request for this response is not in the capture.")
                    .italics()
                    .color(ui.visuals().weak_text_color()),
            );
        }
        None => {}
    }
}

/// A C-MOVE's store sub-associations, as links.
fn sub_associations(
    ui: &mut egui::Ui,
    store: &TraceStore,
    tx: &dicom_trace::Transaction,
    select: &mut Option<EventId>,
) {
    if tx.op != Operation::Dimse(DimseOp::CMoveRq) {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if tx.sub_associations.is_empty() {
            ui.label(
                RichText::new(
                    "No store sub-association found in the capture \
                     (another host, not captured, or none needed).",
                )
                .italics()
                .color(ui.visuals().weak_text_color()),
            );
            return;
        }
        ui.label("Store sub-associations:");
        for &sub in &tx.sub_associations {
            let Some(c) = store.connection(sub) else {
                continue;
            };
            let confirmed = c
                .association()
                .and_then(|a| a.move_parent)
                .is_some_and(|l| l.confirmed);
            let text = format!(
                "{}{}",
                c.label(),
                if confirmed { "" } else { " (inferred)" }
            );
            if ui.link(text).clicked()
                && let Some(first) = first_event(store, sub)
            {
                *select = Some(first);
            }
        }
    });
}

/// *Open in browser* / *Save as…* / *Send to* for a captured C-STORE
/// instance, or why there is none. Shown in the sub-tab row, so every view
/// has it.
fn instance_buttons(
    ui: &mut egui::Ui,
    m: &DimseMessage,
    send_targets: &[SendTarget],
    action: &mut Option<TraceAction>,
) {
    if m.op != DimseOp::CStoreRq {
        return;
    }
    match &m.dataset {
        Some(dataset) => dataset_buttons(
            ui,
            &CapturedInstance {
                event: EventId(0),
                dataset: dataset.clone(),
                sop_class: m.command.affected_sop_class.clone(),
                sop_instance: m.command.affected_sop_instance.clone(),
            },
            send_targets,
            action,
        ),
        None => weak_note(ui, "The instance's dataset is not in the capture"),
    }
}

fn weak_note(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .italics()
            .color(ui.visuals().weak_text_color()),
    );
}

/// The buttons for one captured instance (C-STORE or DICOMweb).
fn dataset_buttons(
    ui: &mut egui::Ui,
    inst: &CapturedInstance,
    send_targets: &[SendTarget],
    action: &mut Option<TraceAction>,
) {
    let path = match &inst.dataset.storage {
        DatasetStorage::Spilled(path) => path,
        DatasetStorage::InMemory(_) => {
            return weak_note(
                ui,
                "Instance not written to the temporary folder (see the log); only the dataset view is available",
            );
        }
    };
    if ui
        .button("Open in browser")
        .on_hover_text("Open the captured instance like any other DICOM file")
        .clicked()
    {
        *action = Some(TraceAction::OpenInstance(path.clone()));
    }
    if ui.button("Save as…").clicked() {
        let name = inst.sop_instance.as_deref().unwrap_or("instance");
        *action = Some(TraceAction::SaveInstance {
            path: path.clone(),
            suggested_name: format!("{name}.dcm"),
        });
    }
    ui.add_enabled_ui(!send_targets.is_empty(), |ui| {
        ui.menu_button("Send to", |ui| {
            if let Some(target) = send_target_menu(ui, send_targets) {
                *action = Some(TraceAction::SendInstances {
                    instances: vec![CapturedFile {
                        path: path.clone(),
                        sop_class: inst.sop_class.clone().unwrap_or_default(),
                        transfer_syntax: inst.dataset.transfer_syntax.clone(),
                    }],
                    target: Box::new(target),
                });
            }
        })
        .response
        .on_hover_text("Send the captured instance to a configured connection")
        .on_disabled_hover_text("No connection to send to is configured");
    });
}

/// Request line or status, body, multipart parts, STOW-RS outcome, the
/// request/response links and the headers (credentials masked). Returns a
/// multipart part the user asked to see.
fn http_summary(
    ui: &mut egui::Ui,
    store: &TraceStore,
    ev: &TraceEvent,
    select: &mut Option<EventId>,
    reveal: &mut bool,
) -> Option<usize> {
    let error = ui.visuals().error_fg_color;
    let (headers, body, stow, is_response) = match &ev.kind {
        EventKind::HttpRequest(r) => (&r.headers, &r.body, None, false),
        EventKind::HttpResponse(r) => (&r.headers, &r.body, r.stow.as_ref(), true),
        _ => return None,
    };
    egui::Grid::new("trace_http")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .striped(true)
        .show(ui, |ui| {
            let row = |ui: &mut egui::Ui, name: &str, value: RichText| {
                ui.label(name);
                ui.label(value);
                ui.end_row();
            };
            match &ev.kind {
                EventKind::HttpRequest(r) => {
                    row(
                        ui,
                        "Request",
                        RichText::new(format!("{} {} {}", r.method, r.target, r.version))
                            .monospace(),
                    );
                    row(ui, "Service", RichText::new(r.service.name()));
                    for (name, uid) in [
                        ("Study", &r.resource.study),
                        ("Series", &r.resource.series),
                        ("Instance", &r.resource.instance),
                    ] {
                        if let Some(uid) = uid {
                            row(ui, name, RichText::new(uid));
                        }
                    }
                }
                EventKind::HttpResponse(r) => {
                    let info = describe_http_response(r);
                    let color = status_color(ui, info.category);
                    row(ui, "Status", RichText::new(info.text).color(color).strong());
                    if !r.reason.is_empty() {
                        row(ui, "Reason phrase", RichText::new(&r.reason));
                    }
                    let service = match r.seq {
                        Some(_) => r.service.name().to_owned(),
                        None => "unknown (request not in the capture)".to_owned(),
                    };
                    row(ui, "Service", RichText::new(service));
                    if let Some(w) = http_header(&r.headers, "warning") {
                        row(
                            ui,
                            "Warning",
                            RichText::new(w).color(ui.visuals().warn_fg_color),
                        );
                    }
                    if let Some(loc) = http_header(&r.headers, "location") {
                        row(ui, "Location", RichText::new(loc));
                    }
                }
                _ => {}
            }
            row(ui, "Body", RichText::new(body_line(body)));
            if let Some(p) = &body.problem {
                row(ui, "Body problem", RichText::new(p).color(error));
            }
        });
    if let Some(s) = stow {
        ui.add_space(8.0);
        stow_outcome(ui, s);
    }
    let mut show_part = None;
    if let BodyContent::Multipart(parts) = &body.content {
        ui.add_space(8.0);
        show_part = parts_table(ui, parts);
    }
    ui.add_space(8.0);
    transaction_links(ui, store, ev, is_response, select);
    ui.add_space(8.0);
    egui::CollapsingHeader::new(format!("Headers ({})", headers.len()))
        .id_salt("trace_http_headers")
        .default_open(true)
        .show(ui, |ui| {
            egui::Grid::new("trace_http_header_grid")
                .num_columns(2)
                .spacing([12.0, 2.0])
                .striped(true)
                .show(ui, |ui| {
                    for (name, value) in headers {
                        ui.label(RichText::new(name).monospace());
                        if is_credential_header(name) && !*reveal {
                            ui.label(format!("•••• ({} bytes)", value.len()));
                        } else {
                            ui.label(RichText::new(value).monospace());
                        }
                        ui.end_row();
                    }
                });
            if headers.iter().any(|(n, _)| is_credential_header(n)) {
                ui.checkbox(reveal, "Reveal credential values (Authorization, Cookie)");
            }
        });
    show_part
}

/// `1234 bytes (567 transferred, gzip) — 3 instances`.
fn body_line(body: &HttpBody) -> String {
    if body.wire_len == 0 && matches!(body.content, BodyContent::Empty) {
        return "none".to_owned();
    }
    let mut s = format!("{} bytes", body.len);
    if body.wire_len != body.len || body.content_encoding.is_some() {
        s += &format!(
            " ({} transferred{})",
            body.wire_len,
            body.content_encoding
                .as_deref()
                .map(|e| format!(", {e}"))
                .unwrap_or_default()
        );
    }
    if let Some(ct) = &body.content_type {
        s += &format!(", {ct}");
    }
    let summary = body.summary();
    if matches!(
        body.content,
        BodyContent::DicomJson { .. } | BodyContent::Dicom(_) | BodyContent::Multipart(_)
    ) && !summary.is_empty()
    {
        s += &format!(" — {summary}");
    }
    s
}

/// One row per multipart part; returns the part whose *Show* was clicked.
fn parts_table(ui: &mut egui::Ui, parts: &[BodyPart]) -> Option<usize> {
    let mut picked = None;
    let error = ui.visuals().error_fg_color;
    ui.strong(format!("Multipart body: {} parts", parts.len()));
    egui::Grid::new("trace_http_parts")
        .num_columns(5)
        .spacing([12.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            for h in ["#", "Content type", "Size", "Contents", ""] {
                ui.strong(h);
            }
            ui.end_row();
            // Parts without content are not in the Body view's items.
            let mut item = 0;
            for (i, p) in parts.iter().enumerate() {
                ui.label((i + 1).to_string());
                ui.label(p.body.content_type.as_deref().unwrap_or("—"));
                ui.label(format!("{} bytes", p.body.len));
                let contents = match &p.body.content {
                    BodyContent::Dicom(d) => {
                        let inst = CapturedInstance::of_part(EventId(0), d);
                        format!(
                            "{} {}",
                            inst.sop_class
                                .as_deref()
                                .map(|c| uid_name(c).unwrap_or(c))
                                .unwrap_or("instance"),
                            inst.sop_instance.as_deref().unwrap_or("")
                        )
                    }
                    _ => p.body.summary(),
                };
                match &p.body.problem {
                    Some(problem) => {
                        ui.label(RichText::new(format!("{contents} ⚠ {problem}")).color(error))
                    }
                    None => ui.label(contents),
                };
                if matches!(p.body.content, BodyContent::Empty) {
                    ui.label("");
                } else {
                    if ui.small_button("Show").clicked() {
                        picked = Some(item);
                    }
                    item += 1;
                }
                ui.end_row();
            }
        });
    picked
}

/// STOW-RS: stored and failed instances with their reasons.
fn stow_outcome(ui: &mut egui::Ui, s: &StowOutcome) {
    let error = ui.visuals().error_fg_color;
    let warn = ui.visuals().warn_fg_color;
    ui.strong(format!(
        "STOW-RS outcome: {} stored, {} failed",
        s.stored.len(),
        s.failed.len()
    ));
    egui::Grid::new("trace_stow")
        .num_columns(3)
        .spacing([12.0, 2.0])
        .striped(true)
        .show(ui, |ui| {
            for (failed, list) in [(true, &s.failed), (false, &s.stored)] {
                for i in list {
                    let outcome = if failed { "failed" } else { "stored" };
                    ui.label(if failed {
                        RichText::new(outcome).color(error)
                    } else {
                        RichText::new(outcome)
                    });
                    ui.label(i.sop_instance.as_deref().unwrap_or("?"))
                        .on_hover_text(i.sop_class.as_deref().map(uid_label).unwrap_or_default());
                    match i.reason {
                        Some(code) => {
                            let info = describe_status(DimseOp::CStoreRsp, code);
                            ui.label(RichText::new(info.text).color(if failed {
                                error
                            } else {
                                warn
                            }))
                        }
                        None => ui.label(""),
                    };
                    ui.end_row();
                }
            }
        });
}

/// A body's text; JSON is pretty-printed. Long texts are cut for display.
fn show_text(ui: &mut egui::Ui, bytes: &[u8]) {
    const SHOW_MAX: usize = 256 << 10;
    let mut text = serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .filter(|_| bytes.len() <= SHOW_MAX)
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned());
    if text.len() > SHOW_MAX {
        let mut cut = SHOW_MAX;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text += "\n… (cut for display)";
    }
    egui::ScrollArea::both()
        .id_salt("trace_body_text")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).monospace())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

fn tag_name(tag: Tag) -> String {
    StandardDataDictionary
        .by_tag(tag)
        .map(|e| e.alias.to_owned())
        .unwrap_or_else(|| format!("({:04X},{:04X})", tag.0, tag.1))
}

fn tag_label(tag: Tag) -> String {
    match StandardDataDictionary.by_tag(tag) {
        Some(e) => format!("({:04X},{:04X}) {}", tag.0, tag.1, e.alias),
        None => format!("({:04X},{:04X})", tag.0, tag.1),
    }
}
