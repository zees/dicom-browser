# Plan 17 — "Text Colors" settings tab

## Context

Text colours are hard-coded today. The attribute viewer draws every cell through
`highlighted_label` ([helpers.rs](../ui/attribute_editor/helpers.rs), ~line 253),
which either emits a plain `RichText::new(text).small().monospace()` or builds a
`LayoutJob` whose `normal_fmt` colour is `style.visuals.text_color()` — i.e. the
egui theme colour in both branches. The patient/study/series tree
([tree_view.rs](../ui/tree_view.rs) `show_tree`, line 360) uses
`ui.selectable_label(selected, &label)` with plain strings, so it too resolves to
the theme colour. The app forces the dark theme ([main.rs](../main.rs) line 160),
so a single palette is enough.

**Goal:** a new "Text Colors" tab in the settings dialog that sets (a) the
default text colour of the attribute viewer and of the tree view, and (b) an
optional per-VR colour table for attribute *values* (Description / Type(s) /
Color), pre-filled with a VS Code Dark+ style palette.

## Design decisions

1. **Colour the value by VR, in the Value column only.** The VR is what carries
   the type information, and colouring Tag/Keyword/VM would just add noise. The
   VR column is an easy later extension (same lookup, one extra call site).

2. **Defaults are `Option<[u8; 3]>`, `None` = "use theme colour".** Existing
   installs keep their exact current look, and the dialog gets a natural
   "Use theme default" checkbox next to each colour button.
   `[u8; 3]` is what `ui.color_edit_button_srgb` wants and serialises to a
   readable `color = [206, 145, 120]` in `settings.toml`.

3. **Defaults are applied via `ui.visuals_mut().override_text_color`, not by
   threading a colour through every label call.** egui resolves plain widget
   text and `Visuals::text_color()` (used by the `LayoutJob` branch of
   `highlighted_label`) through `override_text_color`, while `.strong()`/
   `.weak()` text and any `RichText` with an explicit colour keep precedence
   (`widget_text.rs::get_text_color`). So one line at each panel root recolours
   the whole panel and leaves status/error/hint colours alone. Only the VR
   colour needs an explicit parameter, and only on one call site.

4. **The VR table is a user-owned `Vec` of rules, first match wins.** The
   pre-filled rules are a *starting point*, not a fixed schema: every cell of
   every row is editable and rows can be added and deleted (see
   "Editing the table" below). First match wins so a user-added narrow rule
   placed above a broad one takes effect.

5. **Selection still wins.** Cells inside the selection rectangle keep
   `SELECTED_TEXT_COLOR` ([helpers.rs](../ui/attribute_editor/helpers.rs) line
   248) — the blue selection fill would otherwise swallow the value colour. The
   search-hit highlight (black on yellow) is likewise unchanged.

6. **Resolved colours live in a process-global cache, not in `AppSettings`
   re-read per frame.** Settings are loaded from disk on demand today
   (`AppSettings::load_or_default()`); doing that per row is out of the
   question. A small `LazyLock<RwLock<Arc<ResolvedTextColors>>>` in a new
   `src/ui/text_colors.rs` holds the egui-side form (`Color32`s plus a
   `HashMap<[u8; 2], Color32>` VR index). Renderers `Arc::clone` it once per
   panel, not per row. Written at startup and again on Apply, so changes are
   live without a restart.

7. **Rows without a real DICOM VR keep the default colour**: sequences (`SQ`),
   sequence items, and `NodeValue::Embedded` (XML/JSON/YAML) rows. Colouring
   embedded scalars would need a second, format-specific type system.

## Default palette (VS Code Dark+)

| Description | Type(s) | Color | Hex |
| --- | --- | --- | --- |
| Strings | AE, AS, CS, LO, LT, SH, ST, UC, UR, UT | orange-tan | `#CE9178` |
| Numbers | DS, IS, FL, FD, SL, SS, SV, UL, US, UV | light green | `#B5CEA8` |
| UIDs | UI | teal | `#4EC9B0` |
| Persons | PN | soft yellow | `#DCDCAA` |
| Dates & Times | DA, DT, TM | blue | `#569CD6` |
| Binary Data | OB, OD, OF, OL, OV, OW, UN | grey | `#808080` |

The six rules cover every VR except `AT` (attribute tag) and `SQ`
(sequence) — both structural rather than value-carrying — which keep the
default colour, as do sequence-item and embedded XML/JSON/YAML rows.

Suggested default text colour if a user wants to pin it rather than follow the
theme: `#D4D4D4` (VS Code `editor.foreground`); the dialog pre-fills the colour
buttons with the current theme colour so unchecking "Use theme default" is not a
jump.

## Editing the table

The pre-filled rules are just the initial contents of a user-editable list —
nothing about a row is fixed:

- **Description** — free-text `TextEdit`. Purely a label for the user; it is
  never matched against anything.
- **Type(s)** — free-text `TextEdit` holding a comma-separated VR list
  (`DS, IS, FL`). Parsed on change into `rule.vrs` (trim, upper-case, keep
  two-letter ASCII tokens). Tokens that are not a known DICOM VR, and VRs
  already claimed by an earlier row, tint the cell red with a tooltip naming
  them — they are skipped when the lookup is built, and Apply still works.
- **Color** — `color_edit_button_srgb` (egui's picker: swatch, RGB/HSV sliders,
  hex field).
- **Delete** — a `✕` button per row removes it; the affected VRs fall back to
  the default colour. Deleting every row is allowed and equivalent to turning
  the checkbox off.
- **Add row** — appends an empty rule (description `""`, no VRs, mid-grey) that
  the user fills in. Rows can be reordered with ▲/▼ buttons, which matters
  because the first matching rule wins.
- **Restore defaults** — replaces the whole list with the six rules above,
  discarding user rows (behind a confirm, since it is destructive).

The whole list is persisted verbatim in `settings.toml` under
`[text_colors]` as an array of tables, so a hand-edited config is equally
valid input.

## Changes

### 1. Config — [config.rs](../config.rs)

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VrColorRule {
    pub description: String,
    /// VR codes this rule applies to, upper-case, e.g. ["DS", "IS", …].
    pub vrs: Vec<String>,
    pub color: [u8; 3],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextColors {
    /// `None` → use the egui theme colour.
    #[serde(default)] pub attribute_default: Option<[u8; 3]>,
    #[serde(default)] pub tree_default: Option<[u8; 3]>,
    /// Master switch for the per-VR table.
    #[serde(default)] pub colorize_values: bool,
    #[serde(default = "default_vr_rules")] pub vr_rules: Vec<VrColorRule>,
}
```

- `impl Default for TextColors` → both defaults `None`, `colorize_values: false`,
  `vr_rules: default_vr_rules()` (the table above).
- `AppSettings` gains `#[serde(default)] pub text_colors: TextColors` — an old
  `settings.toml` without the section loads unchanged.

### 2. New module — `src/ui/text_colors.rs` (registered in [mod.rs](../ui/mod.rs))

```rust
pub struct ResolvedTextColors {
    pub attribute_default: Option<Color32>,
    pub tree_default: Option<Color32>,
    by_vr: HashMap<[u8; 2], Color32>,   // empty when colorize_values == false
}
impl ResolvedTextColors { pub fn for_vr(&self, vr: &str) -> Option<Color32> }

pub fn resolved() -> Arc<ResolvedTextColors>;
pub fn set(cfg: &crate::config::TextColors);
```

`set` builds the VR index in rule order with `entry().or_insert()` so the first
rule wins on duplicates, upper-casing and skipping tokens that are not two
ASCII letters.

### 3. Startup + apply wiring

- [main.rs](../main.rs) (~line 132, where `AppSettings::load_or_default()` is
  already read for the log level): call `ui::text_colors::set(&s.text_colors)`
  before the first frame. Alternatively in `DicomBrowserApp::new`
  ([mod.rs](../app/mod.rs) ~line 241) next to the other settings reads.
- [shell/mod.rs](../app/shell/mod.rs) apply block (line 630): after
  `s.text_colors = self.settings_dialog.applied_text_colors();` and `s.save()`,
  call `crate::ui::text_colors::set(&s.text_colors)`. No per-tab "changed" flag
  is needed — re-resolving is cheap and takes effect on the next frame.

### 4. Settings dialog — [settings_dialog.rs](../ui/settings_dialog.rs)

- `enum Tab` gains `TextColors`; add the selectable value ("Text Colors") after
  "3D" and the `match` arm → `show_text_colors_tab`.
- State: `text_colors: TextColors` (copied in `open_with_settings`, returned by
  `applied_text_colors()`), plus a per-row `String` buffer for the Type(s) cell
  so editing is not fought by re-formatting on every keystroke — parse into
  `rule.vrs` on change.
- Tab layout:
  - `Grid` with two rows — "Attribute viewer text:" / "Tree view text:", each
    `[x] Use theme default` + `color_edit_button_srgb` (disabled while checked,
    pre-filled with `ui.visuals().text_color()`).
  - `ui.checkbox(&mut colorize_values, "Colorize attribute values by VR")`.
  - A `TableBuilder` (Description | Type(s) | Color | ▲▼ | ✕) inside
    `add_enabled_ui(colorize_values, …)` and a `ScrollArea` with a fixed max
    height; "Add row" and "Restore defaults" buttons below — see
    "Editing the table". Unknown/duplicate VR tokens tint the Type(s) cell and
    show a hover tooltip.
  - Rows are mutated only after the table closure returns (a deferred
    `Option<RowEdit>` carrying add/remove/move-up/move-down + index), per the
    repo's egui convention. The Type(s) text buffers are kept in a parallel
    `Vec<String>` addressed by row index, so every add/remove/move must update
    both vectors together.
- The window is `.resizable(false)` with `default_size([400, 200])` — widen to
  `[560, 420]` and set `.resizable(true)` so the table fits.
- The "Log level changes take effect on next startup." hint under the buttons is
  shown whenever `dirty` — it is misleading for this tab, so gate it on
  `self.log_level_changed` (new flag, set in the General tab).

### 5. Attribute viewer

- [mod.rs](../ui/attribute_editor/mod.rs) `show_inline`: after the status/empty
  early-returns, `if let Some(c) = text_colors::resolved().attribute_default {
  ui.visuals_mut().override_text_color = Some(c); }` — covers the search bar,
  the RT panel and the table, all children of this `ui`.
- [helpers.rs](../ui/attribute_editor/helpers.rs): `highlighted_label` gains a
  `color: Option<Color32>` parameter used in both branches (fast path
  `RichText::color`, `LayoutJob` path as `normal_fmt.color`), with `selected`
  still overriding it. The four non-value call sites in
  [tree_view.rs](../ui/attribute_editor/tree_view.rs) pass `None`.
- [tree_view.rs](../ui/attribute_editor/tree_view.rs): resolve the cache once
  before the `ScrollArea` (line ~63); in the row loop compute
  `let val_color = match &node.value {
      NodeValue::Primitive { vr, .. } | NodeValue::Other { vr } => tc.for_vr(vr),
      _ => None,
  };` and pass it to the Value column's `highlighted_label` (line 447).

### 6. Tree view — [tree_view.rs](../ui/tree_view.rs)

At the top of `show_tree` (line ~372), before the `ScrollArea`:
`if let Some(c) = text_colors::resolved().tree_default { ui.visuals_mut().override_text_color = Some(c); }`.
Note this also recolours the label of the *selected* row (the blue selection
fill still marks it) and leaves the `SEARCH_HIT_COLOR` dots and the
available/missing reference colours (lines 1127-1128) untouched, since those
set an explicit `RichText::color`.

## Out of scope

- Light-theme variants of the palette (the app pins the dark theme).
- Colouring the detail dialog, diff viewer, SR/RT panels, or the DICOMweb/FHIR
  views.
- Background colours, font size/family, per-tag (as opposed to per-VR) rules,
  and import/export of colour schemes.

## Verification

- `cargo build`, `cargo clippy --all-targets`, `cargo test`.
- Unit tests in `src/ui/text_colors.rs`:
  - every VR in the default rules resolves to that rule's colour; `AT` and `SQ`
    resolve to `None`; lookup is case-insensitive on the stored rule.
  - `colorize_values == false` → `for_vr` always `None`.
  - a VR listed in two rules resolves to the first rule's colour; junk tokens
    (`""`, `"XYZ"`, `"1"`) are skipped without panicking.
- Config test: `AppSettings` round-trips through toml with `text_colors`, and a
  `settings.toml` string *without* a `[text_colors]` section still parses
  (defaults filled in).
- Manual GUI checklist (`/find-test-data` for any CT instance with an RTSTRUCT
  nearby; a PN-rich instance is any patient study):
  1. Settings → "Text Colors" tab opens, shows both default rows checked as
     "Use theme default" and the six pre-filled rules; the table is greyed out.
  2. Tick "Colorize attribute values by VR" → Apply → the attribute viewer
     shows PatientName in yellow, SOPClassUID/TransferSyntaxUID in teal,
     SliceThickness/WindowCenter in green, Modality/Manufacturer in orange-tan,
     StudyDate/StudyTime in blue, PixelData `<binary>` in grey. No restart
     needed.
  3. Tag/Keyword/VM/VR columns and the RT summary panel keep the default
     colour; the file-name header and status messages are unchanged.
  4. Drag-select a block of value cells → selected cells stay dark-on-blue
     (readable), unselected keep their VR colour. Ctrl-C still copies TSV.
  5. Type a search term → yellow highlight is unchanged; unmatched parts of a
     value keep the VR colour.
  6. Edit an existing row: change the "Numbers" colour, rename its description,
     and move `DS` out of "Numbers" into a new row `Decimals / DS` placed above
     it → Apply → `DS` values take the new row's colour, other numerics keep
     the old one; reopening the dialog shows all of it persisted (also check
     `settings.toml`).
  7. Delete the "Binary Data" row → Apply → `<binary>` values fall back to the
     default colour. Re-add it via "Add row" and type the VRs back.
  8. Move a row up/down with ▲/▼ so a VR is claimed by two rows → the upper
     row wins, the lower cell is flagged as duplicate; Apply still works.
  9. Type an invalid VR (`ZZ`) → cell is flagged, Apply does not crash, nothing
     is coloured by it.
  10. "Restore defaults" → confirm prompt, then the table returns to the six
      rules and user rows are gone; the two default colours are untouched.
  11. Uncheck "Use theme default" for the tree view, pick a strong colour →
      Apply → patient/study/series/instance labels recolour, the search-hit dots
      and the reference-availability colours in the tree footer do not.
  12. Untick "Colorize attribute values by VR" → Apply → values go back to a
      single colour, but the rules survive (re-tick restores them).
  13. Restart the app → all of the above is still in effect.
  14. Sequence rows (`SQ`), sequence items, an `AT`-valued attribute, and an
      XML/JSON-unfolded attribute render in the default colour.
