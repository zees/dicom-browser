//! The key editor: one row per element of the identifier, nested sequences
//! included, edited through the plan-55 operations (`dicom_edit`). Values
//! that cannot be encoded under their VR are the only hard errors (D3).

use std::collections::HashMap;

use dicom_core::header::Header;
use dicom_core::value::{DataSetSequence, PrimitiveValue, Value};
use dicom_core::{DataElement, Tag, VR};
use dicom_object::InMemDicomObject;
use egui::{RichText, TextEdit};

use super::{ERROR_COLOR, MUTED, QueryTab, WARNING_COLOR, element_text, tag_name};
use crate::dicomhelper::dicom_edit::{
    AttrPath, EditOp, ItemChain, NumberBase, apply, charset_error, declared_charset,
    dictionary_keyword, dictionary_vr, parse_tag, parse_value, value_text,
};
use crate::dicomhelper::qr_keys::{
    self, CONTROL_KEYS, DatePreset, KEYS, Lint, MatchKind, compose_range, element_match_kind,
    key_spec, paired_time, range_parts, validate_temporal,
};

/// Every VR a key can be given (VR override, private keys).
const VRS: &[VR] = &[
    VR::AE,
    VR::AS,
    VR::AT,
    VR::CS,
    VR::DA,
    VR::DS,
    VR::DT,
    VR::FD,
    VR::FL,
    VR::IS,
    VR::LO,
    VR::LT,
    VR::OB,
    VR::OD,
    VR::OF,
    VR::OL,
    VR::OV,
    VR::OW,
    VR::PN,
    VR::SH,
    VR::SL,
    VR::SQ,
    VR::SS,
    VR::ST,
    VR::SV,
    VR::TM,
    VR::UC,
    VR::UI,
    VR::UL,
    VR::UN,
    VR::UR,
    VR::US,
    VR::UT,
    VR::UV,
];

#[derive(Default)]
pub(super) struct EditorState {
    /// The text in each value field, by element path.
    texts: HashMap<AttrPath, String>,
    /// Fields whose text could not be encoded, with the reason. Their
    /// element keeps its last good value.
    pub unapplied: HashMap<AttrPath, String>,
    add_key: Option<AddKey>,
    range: Option<RangeDraft>,
    /// Top-level key picked from the lint list.
    selected: Option<Tag>,
    scroll_to_selected: bool,
}

impl EditorState {
    /// The identifier was replaced: every buffer is stale.
    pub(super) fn reset(&mut self) {
        self.texts.clear();
        self.unapplied.clear();
        self.add_key = None;
        self.range = None;
        self.selected = None;
    }
}

struct AddKey {
    /// The data set the key goes into.
    chain: ItemChain,
    filter: String,
    /// The VR the user chose for a typed tag; `None`: the dictionary's
    /// (LO for a tag it does not know).
    raw_vr: Option<VR>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeForm {
    Single,
    From,
    To,
    Between,
    Raw,
}

struct RangeDraft {
    tag: Tag,
    vr: VR,
    form: RangeForm,
    from: String,
    to: String,
    raw: String,
    preset: Option<DatePreset>,
    /// The paired time key and its range (DA keys only).
    time: Option<TimeDraft>,
}

struct TimeDraft {
    tag: Tag,
    from: String,
    to: String,
}

enum Action {
    SetText {
        path: AttrPath,
        vr: VR,
        text: String,
    },
    SetVr {
        path: AttrPath,
        vr: VR,
    },
    Remove(AttrPath),
    AddItem(AttrPath),
    RemoveItem(AttrPath),
    OpenAddKey(ItemChain),
    AddKey {
        chain: ItemChain,
        tag: Tag,
        vr: VR,
    },
    OpenRange(Tag),
    ClearPreset(Tag),
    Select(Tag),
}

/// Everything the rows read besides the data set.
struct RowCtx<'a> {
    lints: HashMap<Tag, Vec<&'a Lint>>,
    presets: &'a [(Tag, DatePreset)],
    template_tags: &'a std::collections::HashSet<Tag>,
    today: chrono::NaiveDate,
    id: egui::Id,
}

/// Draw the editor; `true` when the identifier changed.
pub(super) fn show(ui: &mut egui::Ui, tab: &mut QueryTab) -> bool {
    let mut actions = Vec::new();
    let today = chrono::Local::now().date_naive();
    {
        let mut lints: HashMap<Tag, Vec<&Lint>> = HashMap::new();
        for l in &tab.lints {
            if let Some(t) = l.tag {
                lints.entry(t).or_default().push(l);
            }
        }
        let ctx = RowCtx {
            lints,
            presets: &tab.presets,
            template_tags: &tab.template_tags,
            today,
            id: tab.id,
        };
        let lint_height = (ui.available_height() * 0.3).clamp(60.0, 220.0);
        egui::Panel::bottom(tab.id.with("lints"))
            .resizable(true)
            .default_size(lint_height)
            .show(ui, |ui| show_lints(ui, &tab.lints, &mut actions));
        egui::ScrollArea::both()
            .id_salt(tab.id.with("keys"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new(tab.id.with("key_grid"))
                    .striped(true)
                    .num_columns(7)
                    .spacing([8.0, 3.0])
                    .show(ui, |ui| {
                        for title in ["", "Tag", "Keyword", "VR", "Value", "Matching", ""] {
                            ui.label(RichText::new(title).strong());
                        }
                        ui.end_row();
                        rows(
                            ui,
                            &tab.identifier,
                            &[],
                            &ctx,
                            &mut tab.editor,
                            &mut actions,
                        );
                    });
                if ui.button("➕ Add key…").clicked() {
                    actions.push(Action::OpenAddKey(Vec::new()));
                }
            });
    }
    show_add_key(ui.ctx(), tab, &mut actions);
    let range_changed = show_range(ui.ctx(), tab, today);
    apply_actions(tab, actions) || range_changed
}

fn show_lints(ui: &mut egui::Ui, lints: &[Lint], actions: &mut Vec<Action>) {
    ui.horizontal(|ui| {
        ui.strong("Warnings");
        ui.label(
            RichText::new(format!("{} — the query runs regardless", lints.len())).color(MUTED),
        );
    });
    egui::ScrollArea::vertical()
        .id_salt("query_lints")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if lints.is_empty() {
                ui.label(RichText::new("None: the identifier follows the standard.").color(MUTED));
            }
            for l in lints {
                let resp = ui.add(
                    egui::Label::new(
                        RichText::new(format!("⚠ {}", l.message)).color(WARNING_COLOR),
                    )
                    .sense(egui::Sense::click())
                    .wrap(),
                );
                if resp.clicked()
                    && let Some(t) = l.tag
                {
                    actions.push(Action::Select(t));
                }
            }
        });
}

fn rows(
    ui: &mut egui::Ui,
    obj: &InMemDicomObject,
    chain: &[(Tag, usize)],
    ctx: &RowCtx,
    st: &mut EditorState,
    actions: &mut Vec<Action>,
) {
    let depth = chain.len();
    let indent = ">".repeat(depth);
    for elem in obj.iter() {
        let tag = elem.tag();
        let vr = elem.vr();
        let path = AttrPath::element(chain, tag);
        let root = depth == 0;

        if ui
            .small_button("✕")
            .on_hover_text("Remove this key")
            .clicked()
        {
            actions.push(Action::Remove(path.clone()));
        }

        // Tag, with the "not in template" marker on root keys.
        let mut tag_text = RichText::new(tag.to_string()).monospace();
        let added = root && !ctx.template_tags.contains(&tag);
        if added {
            tag_text = tag_text.color(egui::Color32::from_rgb(90, 160, 220));
        }
        let tag_resp = ui.label(tag_text);
        if added {
            tag_resp.on_hover_text("Not in the template: added by you");
        }

        // Keyword, highlighted when picked from the lint list.
        let keyword = dictionary_keyword(tag).unwrap_or(if tag.group() % 2 == 1 {
            "(private)"
        } else {
            "(unknown)"
        });
        let mut kw = RichText::new(format!("{indent}{keyword}"));
        let selected = root && st.selected == Some(tag);
        if selected {
            kw = kw.background_color(ui.visuals().selection.bg_fill);
        }
        let kw_resp = ui.label(kw);
        if selected && st.scroll_to_selected {
            kw_resp.scroll_to_me(Some(egui::Align::Center));
            st.scroll_to_selected = false;
        }
        if let Some((level, kind)) = root.then(|| key_spec_hint(tag)).flatten() {
            kw_resp.on_hover_text(format!("{level} key, {kind}"));
        }

        // VR override.
        let mut new_vr = vr;
        egui::ComboBox::from_id_salt(ctx.id.with(("vr", &path)))
            .selected_text(vr.to_string())
            .width(46.0)
            .show_ui(ui, |ui| {
                for &v in VRS {
                    ui.selectable_value(&mut new_vr, v, v.to_string());
                }
            });
        if new_vr != vr {
            actions.push(Action::SetVr {
                path: path.clone(),
                vr: new_vr,
            });
        }

        // Value.
        let preset = root
            .then(|| ctx.presets.iter().find(|(t, _)| *t == tag).map(|(_, p)| *p))
            .flatten();
        let mut kind = element_match_kind(elem);
        match elem.value() {
            Value::Sequence(seq) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} item(s)", seq.items().len())).color(MUTED));
                    if ui
                        .small_button("+ item")
                        .on_hover_text("Append an empty item")
                        .clicked()
                    {
                        actions.push(Action::AddItem(path.clone()));
                    }
                });
            }
            Value::Primitive(_) if preset.is_some() => {
                let p = preset.expect("checked");
                kind = MatchKind::Range;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("⟲ {}", p.label())).italics())
                        .on_hover_text(format!(
                            "Relative: resolved when the query runs (today: {})",
                            p.resolve(ctx.today)
                        ));
                    if ui.small_button("📅").clicked() {
                        actions.push(Action::OpenRange(tag));
                    }
                    if ui
                        .small_button("✕")
                        .on_hover_text("Make this a plain value again")
                        .clicked()
                    {
                        actions.push(Action::ClearPreset(tag));
                    }
                });
            }
            Value::Primitive(pv) => {
                ui.horizontal(|ui| {
                    let text = st
                        .texts
                        .entry(path.clone())
                        .or_insert_with(|| value_text(vr, pv, NumberBase::Dec));
                    let error = st.unapplied.get(&path);
                    let mut edit = TextEdit::singleline(text).desired_width(200.0);
                    if error.is_some() {
                        edit = edit.text_color(ERROR_COLOR);
                    }
                    let resp = ui.add(edit);
                    if let Some(e) = error {
                        resp.clone().on_hover_text(format!("Not applied: {e}"));
                    }
                    if resp.changed() {
                        actions.push(Action::SetText {
                            path: path.clone(),
                            vr,
                            text: text.clone(),
                        });
                    }
                    if root
                        && matches!(vr, VR::DA | VR::TM | VR::DT)
                        && ui
                            .small_button("📅")
                            .on_hover_text("Edit as a range")
                            .clicked()
                    {
                        actions.push(Action::OpenRange(tag));
                    }
                });
            }
            _ => {
                ui.label(RichText::new("(not editable)").color(MUTED));
            }
        }
        ui.label(RichText::new(kind.label()).color(MUTED));

        // Lints.
        match ctx.lints.get(&tag).filter(|_| root) {
            Some(ls) => {
                let text = ls
                    .iter()
                    .map(|l| l.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                ui.label(RichText::new(format!("⚠ {}", ls.len())).color(WARNING_COLOR))
                    .on_hover_text(text);
            }
            None => {
                ui.label("");
            }
        }
        ui.end_row();

        // Items of a sequence, and their keys.
        if let Value::Sequence(seq) = elem.value() {
            for (i, item) in seq.items().iter().enumerate() {
                let item_path = AttrPath::item(chain, tag, i);
                if ui
                    .small_button("✕")
                    .on_hover_text("Remove this item")
                    .clicked()
                {
                    actions.push(Action::RemoveItem(item_path));
                }
                ui.label("");
                ui.label(RichText::new(format!("{indent}> Item {}", i + 1)).italics());
                ui.label("");
                if ui.small_button("➕ key…").clicked() {
                    let mut c = chain.to_vec();
                    c.push((tag, i));
                    actions.push(Action::OpenAddKey(c));
                }
                ui.label("");
                ui.label("");
                ui.end_row();
                let mut c = chain.to_vec();
                c.push((tag, i));
                rows(ui, item, &c, ctx, st, actions);
            }
        }
    }
}

/// `STUDY key, Required` etc. for the keyword's tooltip; the model does not
/// matter for the level a key belongs to, only Study Root's PATIENT fold.
fn key_spec_hint(tag: Tag) -> Option<(String, String)> {
    let (level, kind) = key_spec(qr_keys::InfoModel::PatientRoot, tag)?;
    Some((level.code().to_owned(), format!("{kind:?}")))
}

/// The data set at `chain`, for reading.
fn dataset<'a>(root: &'a InMemDicomObject, chain: &[(Tag, usize)]) -> Option<&'a InMemDicomObject> {
    crate::dicomhelper::dicom_edit::dataset_at(root, chain)
}

fn apply_actions(tab: &mut QueryTab, actions: Vec<Action>) -> bool {
    let mut changed = false;
    for action in actions {
        match action {
            Action::SetText { path, vr, text } => {
                let Some(tag) = path.leaf else { continue };
                let charset = declared_charset(&tab.identifier);
                let parsed = parse_value(vr, &text, NumberBase::Dec).and_then(|pv| {
                    match charset_error(vr, &text, charset.as_deref()) {
                        Some(e) => Err(e),
                        None => Ok(pv),
                    }
                });
                match parsed {
                    Ok(pv) => {
                        tab.editor.unapplied.remove(&path);
                        changed |= put(tab, &path.items, DataElement::new(tag, vr, pv));
                    }
                    Err(e) => {
                        tab.editor.unapplied.insert(path, e);
                    }
                }
            }
            Action::SetVr { path, vr } => {
                let Some(tag) = path.leaf else { continue };
                let elem = if vr == VR::SQ {
                    DataElement::new(tag, VR::SQ, DataSetSequence::from(Vec::new()))
                } else {
                    let text = tab.editor.texts.get(&path).cloned().unwrap_or_default();
                    match parse_value(vr, &text, NumberBase::Dec) {
                        Ok(pv) => {
                            tab.editor.unapplied.remove(&path);
                            DataElement::new(tag, vr, pv)
                        }
                        Err(e) => {
                            tab.editor.unapplied.insert(path.clone(), e);
                            DataElement::new(tag, vr, PrimitiveValue::Empty)
                        }
                    }
                };
                changed |= put(tab, &path.items, elem);
            }
            Action::Remove(path) => {
                let Some(tag) = path.leaf else { continue };
                if apply(
                    &mut tab.identifier,
                    EditOp::Remove {
                        dataset: path.items.clone(),
                        tag,
                    },
                )
                .is_ok()
                {
                    changed = true;
                    if path.items.is_empty() {
                        tab.presets.retain(|(t, _)| *t != tag);
                    }
                    // Paths below a removed sequence are gone too.
                    tab.editor.texts.clear();
                    tab.editor.unapplied.clear();
                }
            }
            Action::AddItem(seq) => {
                let len = dataset(&tab.identifier, &seq.items)
                    .and_then(|d| seq.leaf.and_then(|t| d.get(t)))
                    .and_then(|e| e.items().map(<[_]>::len))
                    .unwrap_or(0);
                changed |= apply(
                    &mut tab.identifier,
                    EditOp::InsertItem {
                        seq,
                        index: len,
                        item: InMemDicomObject::new_empty(),
                    },
                )
                .is_ok();
            }
            Action::RemoveItem(item) => {
                let Some((seq, index)) = item.as_item() else {
                    continue;
                };
                if apply(&mut tab.identifier, EditOp::RemoveItem { seq, index }).is_ok() {
                    changed = true;
                    tab.editor.texts.clear();
                    tab.editor.unapplied.clear();
                }
            }
            Action::OpenAddKey(chain) => {
                tab.editor.add_key = Some(AddKey {
                    chain,
                    filter: String::new(),
                    raw_vr: None,
                });
            }
            Action::AddKey { chain, tag, vr } => {
                let elem = if vr == VR::SQ {
                    DataElement::new(tag, VR::SQ, DataSetSequence::from(Vec::new()))
                } else {
                    DataElement::new(tag, vr, PrimitiveValue::Empty)
                };
                tab.editor.texts.remove(&AttrPath::element(&chain, tag));
                changed |= put(tab, &chain, elem);
                if chain.is_empty() {
                    tab.editor.selected = Some(tag);
                    tab.editor.scroll_to_selected = true;
                }
            }
            Action::OpenRange(tag) => tab.editor.range = open_range(tab, tag),
            Action::ClearPreset(tag) => {
                tab.presets.retain(|(t, _)| *t != tag);
                tab.editor.texts.remove(&AttrPath::element(&[], tag));
                changed = true;
            }
            Action::Select(tag) => {
                tab.editor.selected = Some(tag);
                tab.editor.scroll_to_selected = true;
            }
        }
    }
    changed
}

fn put(tab: &mut QueryTab, chain: &[(Tag, usize)], element: DataElement<InMemDicomObject>) -> bool {
    apply(
        &mut tab.identifier,
        EditOp::Put {
            dataset: chain.to_vec(),
            element,
        },
    )
    .is_ok()
}

// ── Add key ──

fn show_add_key(ctx: &egui::Context, tab: &mut QueryTab, actions: &mut Vec<Action>) {
    let Some(add) = &mut tab.editor.add_key else {
        return;
    };
    let present: std::collections::HashSet<Tag> = dataset(&tab.identifier, &add.chain)
        .map(|d| d.iter().map(|e| e.tag()).collect())
        .unwrap_or_default();
    let (model, level) = (tab.model, tab.level);
    let mut open = true;
    let mut picked: Option<(Tag, VR)> = None;
    let where_ = if add.chain.is_empty() {
        "the identifier".to_owned()
    } else {
        let (seq, i) = add.chain[add.chain.len() - 1];
        format!("item {} of {}", i + 1, tag_name(seq))
    };
    egui::Window::new("Add key")
        .id(tab.id.with("add_key"))
        .open(&mut open)
        .default_size([460.0, 480.0])
        .show(ctx, |ui| {
            ui.label(RichText::new(format!("Into {where_}")).color(MUTED));
            ui.add(
                TextEdit::singleline(&mut add.filter)
                    .hint_text("Filter: keyword, or (gggg,eeee)")
                    .desired_width(f32::INFINITY),
            );
            let f = add.filter.trim().to_lowercase();
            let shown = |tag: Tag| {
                !present.contains(&tag)
                    && (f.is_empty()
                        || tag.to_string().to_lowercase().contains(&f)
                        || dictionary_keyword(tag).is_some_and(|k| k.to_lowercase().contains(&f)))
            };
            // Free entry: any tag, any VR (private keys, wrong VRs on purpose).
            ui.horizontal(|ui| {
                let parsed = parse_tag(add.filter.trim());
                ui.label("Tag:");
                match &parsed {
                    Ok(t) => {
                        ui.monospace(t.to_string());
                    }
                    Err(_) => {
                        ui.label(RichText::new("—").color(MUTED));
                    }
                }
                let dict_vr = parsed.as_ref().ok().and_then(|t| dictionary_vr(*t));
                egui::ComboBox::from_id_salt("add_key_vr")
                    .selected_text(add.raw_vr.or(dict_vr).unwrap_or(VR::LO).to_string())
                    .width(50.0)
                    .show_ui(ui, |ui| {
                        for &v in VRS {
                            ui.selectable_value(&mut add.raw_vr, Some(v), v.to_string());
                        }
                    });
                if let Ok(t) = parsed
                    && ui.button("Add").clicked()
                {
                    picked = Some((t, add.raw_vr.or(dict_vr).unwrap_or(VR::LO)));
                }
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let mut section = |ui: &mut egui::Ui, title: &str, list: Vec<Tag>| {
                        let list: Vec<Tag> = list.into_iter().filter(|t| shown(*t)).collect();
                        if list.is_empty() {
                            return;
                        }
                        ui.strong(title);
                        for t in list {
                            let vr = dictionary_vr(t).unwrap_or(VR::UN);
                            if ui
                                .selectable_label(false, format!("{}  {vr}", tag_name(t)))
                                .clicked()
                            {
                                picked = Some((t, vr));
                            }
                        }
                        ui.add_space(4.0);
                    };
                    let at = |pred: &dyn Fn(qr_keys::QrLevel) -> bool| -> Vec<Tag> {
                        KEYS.iter()
                            .filter_map(|k| key_spec(model, k.tag).map(|(l, _)| (k.tag, l)))
                            .filter(|(_, l)| pred(*l))
                            .map(|(t, _)| t)
                            .collect()
                    };
                    section(ui, &format!("{} keys", level.code()), at(&|l| l == level));
                    section(ui, "Control keys", CONTROL_KEYS.to_vec());
                    section(ui, "Other levels", at(&|l| l != level));
                    if f.len() >= 2 {
                        let lookup = crate::dicom_attribute_lookup::global_lookup();
                        let mut dict: Vec<Tag> = lookup
                            .entries
                            .iter()
                            .filter(|(tag, (name, _))| {
                                tag.to_lowercase().contains(&f) || name.to_lowercase().contains(&f)
                            })
                            .filter_map(|(tag, _)| parse_tag(tag).ok())
                            .filter(|t| {
                                !KEYS.iter().any(|k| k.tag == *t) && !CONTROL_KEYS.contains(t)
                            })
                            .collect();
                        dict.sort();
                        dict.truncate(100);
                        section(ui, "Dictionary", dict);
                    }
                });
        });
    if let Some((tag, vr)) = picked {
        actions.push(Action::AddKey {
            chain: add.chain.clone(),
            tag,
            vr,
        });
    }
    if !open {
        tab.editor.add_key = None;
    }
}

// ── Date / time ranges ──

fn open_range(tab: &QueryTab, tag: Tag) -> Option<RangeDraft> {
    let elem = tab.identifier.get(tag)?;
    let vr = elem.vr();
    let value = element_text(elem).unwrap_or_default();
    let value = value.trim().to_owned();
    let preset = tab.presets.iter().find(|(t, _)| *t == tag).map(|(_, p)| *p);
    let (form, from, to) = if value.is_empty() {
        (RangeForm::Between, String::new(), String::new())
    } else if let Some((f, t)) = range_parts(vr, &value) {
        let form = match (f.is_empty(), t.is_empty()) {
            (false, true) => RangeForm::From,
            (true, false) => RangeForm::To,
            _ => RangeForm::Between,
        };
        (form, f, t)
    } else if validate_temporal(vr, &value).is_ok() && !value.contains('-') {
        (RangeForm::Single, value.clone(), String::new())
    } else {
        (RangeForm::Raw, String::new(), String::new())
    };
    let time = (vr == VR::DA).then(|| paired_time(tag)).flatten().map(|t| {
        let v = tab
            .identifier
            .get(t)
            .and_then(element_text)
            .unwrap_or_default();
        let (from, to) =
            range_parts(VR::TM, &v).unwrap_or_else(|| (v.trim().to_owned(), v.trim().to_owned()));
        TimeDraft { tag: t, from, to }
    });
    Some(RangeDraft {
        tag,
        vr,
        form,
        from,
        to,
        raw: value,
        preset,
        time,
    })
}

impl RangeDraft {
    fn value(&self) -> String {
        match self.form {
            RangeForm::Single => compose_range(&self.from, "", true),
            RangeForm::From => compose_range(&self.from, "", false),
            RangeForm::To => compose_range("", &self.to, false),
            RangeForm::Between => {
                if self.from.trim().is_empty() && self.to.trim().is_empty() {
                    String::new()
                } else {
                    compose_range(&self.from, &self.to, false)
                }
            }
            RangeForm::Raw => self.raw.clone(),
        }
    }
}

impl TimeDraft {
    fn value(&self) -> String {
        let (f, t) = (self.from.trim(), self.to.trim());
        match (f.is_empty(), t.is_empty()) {
            (true, true) => String::new(),
            _ if f == t => f.to_owned(),
            _ => compose_range(f, t, false),
        }
    }
}

/// The range window; `true` when it applied a change.
fn show_range(ctx: &egui::Context, tab: &mut QueryTab, today: chrono::NaiveDate) -> bool {
    let Some(draft) = &mut tab.editor.range else {
        return false;
    };
    let mut open = true;
    let mut apply_now = false;
    let fmt = match draft.vr {
        VR::DA => "YYYYMMDD",
        VR::TM => "HHMMSS[.FFFFFF]",
        _ => "YYYYMMDDHHMMSS[.FFFFFF][&ZZXX]",
    };
    egui::Window::new(format!("Range: {}", tag_name(draft.tag)))
        .id(tab.id.with("range"))
        .open(&mut open)
        .resizable(false)
        .show(ctx, |ui| {
            if matches!(draft.vr, VR::DA | VR::DT) {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Relative:");
                    for p in DatePreset::ALL {
                        if ui
                            .selectable_label(draft.preset == Some(p), p.label())
                            .on_hover_text(format!("Today: {}", p.resolve(today)))
                            .clicked()
                        {
                            draft.preset = Some(p);
                        }
                    }
                    if draft.preset.is_some() && ui.small_button("fixed").clicked() {
                        draft.preset = None;
                    }
                });
                if let Some(p) = draft.preset {
                    ui.label(
                        RichText::new(format!(
                            "Stays relative: resolved when the query runs ({} today).",
                            p.resolve(today)
                        ))
                        .color(MUTED),
                    );
                }
                ui.separator();
            }
            ui.add_enabled_ui(draft.preset.is_none(), |ui| {
                ui.horizontal(|ui| {
                    for (form, label) in [
                        (RangeForm::Single, "single"),
                        (RangeForm::From, "from-"),
                        (RangeForm::To, "-to"),
                        (RangeForm::Between, "from-to"),
                        (RangeForm::Raw, "raw text"),
                    ] {
                        ui.radio_value(&mut draft.form, form, label);
                    }
                });
                egui::Grid::new("range_fields")
                    .num_columns(2)
                    .show(ui, |ui| match draft.form {
                        RangeForm::Raw => {
                            ui.label("Value");
                            ui.add(TextEdit::singleline(&mut draft.raw).hint_text("sent as typed"));
                            ui.end_row();
                        }
                        form => {
                            if form != RangeForm::To {
                                ui.label(if form == RangeForm::Single {
                                    "Value"
                                } else {
                                    "From"
                                });
                                ui.add(TextEdit::singleline(&mut draft.from).hint_text(fmt));
                                ui.end_row();
                            }
                            if matches!(form, RangeForm::To | RangeForm::Between) {
                                ui.label("To");
                                ui.add(TextEdit::singleline(&mut draft.to).hint_text(fmt));
                                ui.end_row();
                            }
                        }
                    });
                let value = draft.value();
                ui.horizontal(|ui| {
                    ui.label("Sends:");
                    ui.monospace(if value.is_empty() {
                        "(universal)"
                    } else {
                        &value
                    });
                });
                if let Err(e) = validate_temporal(draft.vr, &value) {
                    ui.label(RichText::new(format!("⚠ {e} (sent anyway)")).color(WARNING_COLOR));
                }
            });
            if let Some(time) = &mut draft.time {
                ui.separator();
                ui.label(format!("Time of day — {}", tag_name(time.tag)));
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut time.from)
                            .hint_text("HHMM")
                            .desired_width(70.0),
                    );
                    ui.label("to");
                    ui.add(
                        TextEdit::singleline(&mut time.to)
                            .hint_text("HHMM")
                            .desired_width(70.0),
                    );
                });
                let tv = time.value();
                if !tv.is_empty() {
                    let dates = match draft.preset {
                        Some(p) => p.resolve(today),
                        None => draft.value(),
                    };
                    // Combined date-time matching is never negotiated (plan-83 phase 7 is out of scope):
                    // spell out what the two keys will match.
                    ui.label(
                        RichText::new(format!(
                            "⚠ Without combined date-time matching the SCP matches the two keys \
                             independently: any day in {} AND, on each of those days, a time in \
                             {tv}. \"From 22:00 on the first day to 02:00 on the last\" cannot \
                             be expressed this way.",
                            if dates.is_empty() {
                                "(any)".to_owned()
                            } else {
                                dates
                            },
                        ))
                        .color(WARNING_COLOR),
                    );
                }
            }
            ui.separator();
            if ui.button("Apply").clicked() {
                apply_now = true;
            }
        });
    if apply_now {
        let draft = tab.editor.range.take().expect("open");
        let tag = draft.tag;
        tab.presets.retain(|(t, _)| *t != tag);
        if let Some(p) = draft.preset {
            tab.presets.push((tag, p));
        } else {
            put(tab, &[], DataElement::new(tag, draft.vr, draft.value()));
        }
        tab.editor.texts.remove(&AttrPath::element(&[], tag));
        tab.editor.unapplied.remove(&AttrPath::element(&[], tag));
        if let Some(time) = draft.time {
            let tv = time.value();
            if !tv.is_empty() || tab.identifier.get(time.tag).is_some() {
                let vr = tab.identifier.get(time.tag).map_or(VR::TM, |e| e.vr());
                put(tab, &[], DataElement::new(time.tag, vr, tv));
                tab.editor.texts.remove(&AttrPath::element(&[], time.tag));
            }
        }
        return true;
    }
    if !open {
        tab.editor.range = None;
    }
    false
}
