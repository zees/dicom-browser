# Plan 21 — Patient tabs in the Viewer

## Problem

Every opened object lands in one flat `instance_tabs` strip, regardless of which
patient it belongs to. Opening instances of two patients mixes them in a single
strip, which is both confusing and clinically risky (a DIFF, an MPR and an
attribute tab of three different patients look identical on the strip).

## Goal

Introduce a second, outer tab level in the Viewer area: **patient tabs**. The
per-area title tab (`area_title_tab(ui, "Viewer")`) is replaced by a strip of
patient tabs; the existing instance tab strip below it shows only the tabs of
the selected patient.

- Each patient tab is labelled with the **patient name**; its tooltip shows
  **ID**, **DOB** and **Sex**.
- A trailing **"Misc."** tab collects everything that is not attributable to a
  single patient — most importantly diffs between instances of two different
  patients.
- With nothing open at all, the strip degrades to today's single **"Viewer"**
  title tab.

## Decisions (confirmed with the user)

1. **Patient identity = PatientID + PatientName** (both trimmed). Backend /
   connection is *not* part of the identity: the same patient fetched from two
   archives shares one patient tab (which is what makes cross-archive
   reconciliation diffs land in the patient's own tab rather than in "Misc.").
2. **Close semantics**: each patient tab carries a ✕ that closes *all* viewer
   tabs of that patient. A separate, right-aligned ✕ at the end of the strip
   hides the Viewer panel (today's `area_title_tab` behaviour, tooltip
   "Hide Viewer").
3. **Misc. + re-homing**: genuinely patient-less tabs (FHIR Notifications,
   cross-patient diff, a delete set spanning patients) stay in "Misc." for their
   lifetime. A tab opened before its patient is known (deep link / open-by-UID)
   starts as *unresolved* — displayed under "Misc." — and is re-homed to the
   right patient tab once the DICOM object arrives.

## Non-goals

- No change to the browser tab strip, the Structure View, or the MPR viewer
  itself.
- No persistence of patient tabs across restarts (there is no viewer-tab
  persistence today).
- No reordering / drag-and-drop of patient tabs.

## Core design decision: keep `instance_tabs` flat

`TaskResult` addresses viewer tabs by `tab_idx: usize` — an index into
`DicomBrowserApp::instance_tabs` — in ~30 message variants, captured by worker
threads at spawn time. Nesting tabs (`Vec<PatientGroup { tabs: Vec<ViewerTab> }>`)
would invalidate every one of those, and every `self.instance_tabs.iter()
.position(..)` dedup lookup.

**Therefore `instance_tabs` stays a single flat `Vec<ViewerTab>` and
`active_tab` stays a global index into it.** Grouping is a *display-time*
partition: each tab carries the group it belongs to, and the strip renders only
the tabs of the shown group. This mirrors the existing "structure index `i` is
identity" invariant in the MPR viewer — grouping must never renumber the
underlying vector.

The **shown patient group is derived**, not stored: it is the group of
`instance_tabs[active_tab]`. That removes any chance of the two drifting apart,
and it means every existing `self.active_tab = idx` focus path (dedup hits,
navigation, "View" from the MPR sidebar) automatically brings the correct
patient tab forward with no extra code.

## Data model

`src/app/types.rs`:

```rust
/// Patient demographics carried by a viewer tab. Identity for grouping is
/// `(id, name)` only — see `key()`; `birth_date`/`sex` are display payload for
/// the patient tab's tooltip.
#[derive(Clone, Debug, Default)]
pub(super) struct PatientTag {
    pub id: String,
    pub name: String,
    pub birth_date: String,
    pub sex: String,
}

impl PatientTag {
    /// Grouping identity: PatientID + PatientName, both trimmed.
    pub fn key(&self) -> (&str, &str) { (self.id.trim(), self.name.trim()) }
}

/// Which patient tab a viewer tab is filed under.
#[derive(Clone, Debug)]
pub(super) enum TabGroup {
    Patient(PatientTag),
    /// Deliberately not a single patient (cross-patient diff, FHIR
    /// notifications, a delete set spanning patients). Shown under "Misc."
    /// and never re-homed.
    Misc,
    /// Patient not known yet. Shown under "Misc."; the task handler re-homes
    /// the tab once the object arrives.
    Unresolved,
}
```

`ViewerTab` gains `pub group: TabGroup`.

`DiffSource` gains a `group: TabGroup` in **both** variants plus a
`fn group(&self) -> &TabGroup` accessor, next to the existing `sop_uid()` /
`label()` accessors. This is what lets `open_diff_between` decide between the
patient's tab and "Misc." without re-deriving anything: the group travels with
the source through `diff_base`, `diff_source_for_tab` and
`find_open_diff_source_by_sop_uid`.

Helpers on `DicomBrowserApp`:

- `fn patient_tag(&self, pi: usize) -> PatientTag` — from
  `browser_tabs[active_browser].patients[pi]` (all four fields already exist on
  `backend::Patient`). Replaces the four-`clone()` boilerplate the same way
  `patient_info_of` already does for the MPR viewer; `patient_info_of` becomes a
  thin conversion from `PatientTag` so the two cannot drift.
- `fn patient_tag_from_object(obj: &DefaultDicomObject) -> PatientTag` — reads
  (0010,0010)/(0010,0020)/(0010,0030)/(0010,0040) leniently (missing → empty,
  no panic, per the parsing convention).

## Assigning a group at each open site

There are 24 `instance_tabs.push(ViewerTab { .. })` sites. Almost all already
have `pi` in scope, so the change is one extra field per site:

| Site | Group |
|---|---|
| `tree_actions/mod.rs` (series MPR, attribute, extract-data ×2), `tree_actions/viewer_open.rs` (RTSTRUCT, SEG, KOS, dose, RT bundle…), `tree_actions/remote_open.rs` (attribute, SR, REG), `navigation.rs`, `tree_actions/zip_actions.rs`, `tree_actions/delete_actions.rs` | `Patient(self.patient_tag(pi))` — delete over a multi-patient selection → `Misc` |
| `local_files.rs` (×4 — instance, SR, MLC, dose-ref) | `Patient(patient_tag_from_object(&obj))` — the object is parsed right there |
| `app_ui/tab_actions.rs` "OpenInstanceByUid" (from the MPR sidebar) | group of the originating MPR tab (its `PatientInfo` is already correct) |
| `tree_actions/mod.rs:942` (open-by-UID / deep link) | `Unresolved` → re-homed on `InstanceFileReady` |
| `diff.rs` `open_diff_between` | `left.group() == right.group()` (by `key()`) → that patient, else `Misc` |
| `diff.rs` `open_local_diff_files` | both files are parsed for their SOP UIDs already — same rule on the two `PatientTag`s |
| `tree_actions/fhir_actions.rs` notifications | `Misc` (singleton, patient-less) |
| `tree_actions/fhir_actions.rs` ImagingStudy | `Patient(self.patient_tag(pi))` when the study is in the loaded tree, else `Unresolved` |

Re-homing (`TabGroup::Unresolved` → `Patient`) happens in exactly two places in
`task_handler/mod.rs`:

- `InstanceFileReady` (line ~127) — the `DefaultDicomObject` is in hand.
- `DiffViewerReady` (line ~272) — both objects are in hand; equal keys → that
  patient, differing keys → `Misc`.

Re-homing only ever fires on a tab whose group is `Unresolved`, so a deliberate
`Misc` tab never moves. Because the shown group is derived from `active_tab`, a
re-home of the *active* tab switches the visible patient tab in the same frame —
intended.

## UI

### New: `src/app/tabs/patient_tab_strip.rs`

Mirrors `browser_tab_strip.rs` (same `ui::tab_strip` toolkit: `tab_palette`,
`paint_tab_shape`, `draw_baseline`, `PAD_*`/`TAB_*` metrics), so all three
strips stay visually identical.

```rust
pub(in crate::app) enum PatientTabAction {
    Select(usize),   // index into the derived group list
    CloseGroup(usize),
    HideViewer,
}

pub(in crate::app) fn show_patient_tab_strip(
    ui: &mut egui::Ui,
    groups: &[ViewerGroup],   // derived, see below
    active: usize,
) -> Vec<PatientTabAction>
```

- Label: `format_person_name(&tag.name)` — promoted from private in
  `ui/tree_view.rs` to `pub(crate)` and reused, so patient names read the same
  in the tree and on the tab. Empty name → the PatientID → `"(unknown patient)"`.
- Tooltip: `ID: …` / `DOB: …` (via `mpr_viewer::format_dicom_date`, likewise
  widened rather than duplicated) / `Sex: …`; empty fields are omitted. Misc.
  tooltip: "Objects from mixed or unknown patients".
- Per-tab ✕ → `CloseGroup` (tooltip "Close all tabs of this patient").
- Right-aligned ✕ after the last tab → `HideViewer` (tooltip "Hide Viewer").
- Context menu per tab: "Close all tabs of this patient".
- Horizontal `ScrollArea` (many patients), `id_salt("patient_tab_scroll")`.
- Empty `instance_tabs` → falls back to today's `area_title_tab(ui, "Viewer")`.

### Group derivation

A pure function, recomputed each frame — no state to keep in sync:

```rust
/// One patient tab: the demographics to render plus the `instance_tabs`
/// indices that belong to it, in tab order.
pub(in crate::app) struct ViewerGroup {
    pub tag: Option<PatientTag>,   // None = the trailing "Misc." tab
    pub tabs: Vec<usize>,          // global indices into `instance_tabs`
}

fn derive_groups(tabs: &[ViewerTab]) -> Vec<ViewerGroup>
```

Order = first appearance of each patient key in `instance_tabs`; the "Misc."
group (all `Misc` + `Unresolved` tabs) is always last, and is omitted when
empty.

### Instance strip filtering

`show_instance_tabs` gains a `visible: &[usize]` parameter (the active group's
`tabs`). Inside `draw_tab_strip` the loops change from
`for (i, tab) in tabs.iter().enumerate()` to `for &i in visible { let tab = &tabs[i]; … }`.
**Every index handed to `TabAction`, `close_idx`, `close_others`, `clicked_tab`
and the widget `id_salt`s stays the global index** — that is the whole point of
keeping the vector flat, and it means `tab_menu_body`, `show_active_tab_content`
and all of `handle_tab_actions` are untouched.

Two behavioural adjustments inside the strip:

- `close_others` (`Close all other tabs`) becomes group-scoped: it removes the
  *visible* tabs except the kept one, instead of today's `swap(0, keep);
  truncate(1)`. Tabs of other patients survive. Same for the `tab_count > 1`
  enable check, which becomes `visible.len() > 1`.
- `collect_diff_targets` stays **global** — diffing against another patient's
  open instance is exactly the workflow that produces a "Misc." tab. Entries
  from another patient are suffixed with that patient's name so the menu is
  unambiguous.

### `app_ui/mod.rs`

Both call sites (right-panel Viewer at ~366 and full-width Viewer at ~407)
replace

```rust
if area_title_tab(ui, "Viewer") { self.show_viewer = false; }
let actions = show_instance_tabs(&mut self.instance_tabs, &mut self.active_tab, …);
```

with a single `self.show_viewer_area(ui)` helper (new, in `app_ui/`) that
derives the groups, draws the patient strip, applies `PatientTabAction`s
(deferred-mutation convention), and calls `show_instance_tabs` with the active
group's `visible` slice. Keeping it in one helper removes today's duplication
between the two call sites.

Group switching (`Select(g)`): set `active_tab` to the group's remembered
last-active tab when that index is still in the group, else its last tab. The
memory is a `Vec<((String, String), usize)>` cache on the app
(`last_active_in_group`), updated whenever `active_tab` changes and index-fixed
up in the one place a tab is removed. It is a *cache*: any stale entry falls
back to "last tab of the group", so it can never corrupt state.

`CloseGroup(g)`: remove the group's tabs (descending index order), then clamp
`active_tab` into range — the existing close path's clamping rule.

## Edge cases

- **Last tab of the active group closed** → `active_tab` clamps to another
  group's tab; the strip follows because the shown group is derived. If
  `instance_tabs` becomes empty, the strip falls back to the "Viewer" title tab.
- **Stale `tab_idx` from a worker after a close** — unchanged behaviour; this
  plan neither improves nor worsens it (another argument for the flat vector).
- **MPR fullscreen** (`self.mpr_fullscreen`) renders `instance_tabs[active_tab]`
  directly and needs no change.
- **Empty patient name and ID** (badly anonymised objects) → one shared
  `("", "")` group labelled "(unknown patient)"; not folded into "Misc.", since
  those objects *are* one patient as far as the data says.

## Files touched

| File | Change |
|---|---|
| `src/app/types.rs` | `PatientTag`, `TabGroup`, `ViewerTab.group`, `DiffSource::group` + accessor |
| `src/app/tabs/patient_tab_strip.rs` | **new** — the patient strip |
| `src/app/tabs/mod.rs` | export the new strip |
| `src/app/tabs/instance_tab_strip.rs` | `visible: &[usize]` filtering; group-scoped "close others"; diff-target labels |
| `src/app/app_ui/mod.rs` (+ new `app_ui/viewer_area.rs`) | patient strip + group switching, replacing both `area_title_tab(ui, "Viewer")` sites |
| `src/app/mod.rs` | `last_active_in_group` field |
| `src/app/{tree_actions/*,local_files.rs,navigation.rs,diff.rs,app_ui/tab_actions.rs}` | one `group:` field per `ViewerTab` push; `patient_tag()` helper |
| `src/app/task_handler/mod.rs` | re-home `Unresolved` tabs on `InstanceFileReady` / `DiffViewerReady` |
| `src/ui/tree_view.rs`, `src/ui/mpr_viewer/mod.rs` | widen `format_person_name` / `format_dicom_date` visibility |
| `doc/main_window.md`, `doc/viewers.md` | document the patient tab level |

## Implementation order

1. `PatientTag` / `TabGroup` / `ViewerTab.group` + `patient_tag()` helpers;
   fill in `TabGroup::Unresolved` at every push site — compiles, no behaviour
   change (the strip still shows everything).
2. Resolve the real group at each push site (table above), including the
   `DiffSource.group` plumbing and the diff cross-patient rule.
3. `derive_groups` + `patient_tab_strip.rs` + `viewer_area.rs`; instance strip
   filtering. This is the frame where the feature becomes visible.
4. Group-scoped "close others", `CloseGroup`, `last_active_in_group`.
5. Re-homing in the task handler.
6. Docs.

## Tests

Automated (machine-independent, no fixtures):

- `derive_groups`: ordering by first appearance; `Misc` + `Unresolved` folded
  into one trailing group; empty input → no groups.
- `PatientTag::key`: trimming; ID+name identity; differing name with equal ID →
  two groups.
- Diff grouping rule: equal keys → `Patient`, differing keys → `Misc`.

Manual GUI checklist (per `.claude/skills/verify`) — to run at step 3 and again
at the end:

1. Open two series of **different patients** → two patient tabs, each showing
   only its own instance tabs; tooltips show ID / DOB / Sex.
2. Open a second object of patient A → appears in A's tab, does not disturb B.
3. Diff two instances **of the same patient** → stays in that patient's tab.
4. Diff an instance of A against an open instance of B ("Diff against open
   file") → a new **Misc.** tab appears and is selected.
5. "Close all other tabs" in patient A → B's tabs survive.
6. ✕ on patient tab B → all B tabs close, A stays, selection lands in A.
7. Right-aligned ✕ → the Viewer panel hides; View menu → Viewer restores it,
   with the same patient tab selected.
8. Close every tab → strip falls back to the plain "Viewer" title tab.
9. Drop a local DICOM file on the window → filed under its own patient.
10. Open a deep link / "View" from the MPR sidebar's Loaded Instances → tab
    starts in Misc. (if unresolved) and jumps to the right patient once loaded.
11. Tab bar position Left **and** Top; MPR fullscreen toggle; narrow window
    (patient strip scrolls horizontally, labels elide).
