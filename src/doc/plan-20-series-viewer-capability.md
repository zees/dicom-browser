# plan-20 — Modality-aware "View" entry on the series context menu

Today every series row offers **View Series** unconditionally
([tree_view.rs:776](../ui/tree_view.rs#L776)). For most non-image modalities
there is no series viewer at all, so the entry either opens a tab that never
finishes loading, or renders garbage. This plan replaces the single hard-coded
entry with a *capability lookup*: one function says what a given series can be
viewed as, and both the menu and the dispatcher derive their behaviour from it.

## 1. Current state

- **Menu**: `resp.context_menu(...)` on the series row unconditionally pushes
  `TreeAction::ViewSeries(pi, si, ri)` ([tree_view.rs:775-779](../ui/tree_view.rs#L775-L779)).
- **Dispatch**: [tree_actions/mod.rs:57](../app/tree_actions/mod.rs#L57) special-cases
  SEG (→ `open_seg_viewer`) and otherwise builds a `TabContent::Mpr` tab and lets
  the series worker stream frames. Any modality without pixel data ends there.
- **Per-instance viewers already exist** and are wired to the *instance* context
  menu ([tree_view.rs:959-1040](../ui/tree_view.rs#L959-L1040)):
  REG → `ViewRegistration`, RTSTRUCT → `ViewRtStructureSet`,
  SEG → `ViewSegmentation`, RTPLAN → `ViewMlcLeaves` / `ViewDoseReferences`,
  KO → `ViewKeyObjectSelection`, SR/KO → `ViewInstanceAttributes`.
- **RTDOSE has no tree entry at all**; a dose is only reachable through the RT
  bundle viewer ([tree_actions/mod.rs:662](../app/tree_actions/mod.rs#L662):
  `open_dose_viewer` + `load_dose_selection(as_primary = true)`).

So the fix is mostly *routing*, not new viewers: the series menu should offer the
viewer that already exists for that modality, and offer nothing when none does.

## 2. The capability function

New in [src/backend/modality.rs](../backend/modality.rs), next to the existing
`is_*` predicates (it is backend-independent classification, same as the rest of
that module):

```rust
/// What "view this whole series" means for a given modality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesViewer {
    /// Decode the instances as an image stack into an MPR volume.
    ImageStack,
    /// SEG: reconstruct all segments of the series over their source images.
    Segmentation,
    /// RTSTRUCT: contours over the referenced image set (per instance).
    StructureSet,
    /// RTDOSE: dose grid as the primary volume (per instance).
    Dose,
    /// REG: registration-transformed secondary volume (per instance).
    Registration,
    /// KO: composite of the referenced content (per instance).
    KeyObject,
    /// RTPLAN: MLC leaves and dose references (per instance, two entries).
    RtPlan,
}

/// The viewer a series of this modality opens, or `None` when the modality has
/// no series-level viewer (SR, PR, …). An empty/unknown modality string is
/// treated as an image stack — see the fail-open note below.
pub fn series_viewer(modality: &str) -> Option<SeriesViewer>;

/// True when the viewer acts on one selected instance rather than the whole
/// series (everything except `ImageStack` and `Segmentation`).
pub fn is_per_instance(v: SeriesViewer) -> bool;
```

Mapping:

| Modality | `series_viewer` | Menu entry |
|---|---|---|
| `is_image_modality` (CT, MR, PT, NM, CR, DX, US, SC, XA, …) | `ImageStack` | **View Series** |
| RTIMAGE | `ImageStack` | **View Series** |
| SEG | `Segmentation` | **View Segmentation** |
| RTSTRUCT | `StructureSet` | **View RT Structure Set** |
| RTDOSE | `Dose` | **View Dose** |
| REG | `Registration` | **View Registration** |
| KO | `KeyObject` | **View** |
| RTPLAN | `RtPlan` | **View MLC Leaves**, **View Dose References** |
| SR, PR, AU, DOC, RESP, HD, … | `None` | *(no view entry)* |
| empty / unrecognised | `ImageStack` | **View Series** |

Two deliberate calls:

- **RTIMAGE counts as an image stack.** It is a real image SOP class; it is
  excluded from `is_image_modality` only because that predicate also drives
  ImagePositionPatient-based instance sorting
  ([modality.rs:133](../backend/modality.rs#L133)). Keep `is_image_modality`
  unchanged and add RTIMAGE in `series_viewer` only.
- **Unknown modality strings fail open.** The DICOM modality vocabulary is
  open-ended and some backends (DICOMweb responses without `00080060`, sparse
  C-FIND replies) return an empty string. Hiding the only way to look at data is
  worse than a viewer that reports "no image data"; the deny list is explicit and
  covers the modalities that actually show up in this tree.

Unit-testable with no DICOM files — pure string → enum.

## 3. Menu changes ([src/ui/tree_view.rs](../ui/tree_view.rs))

Replace the unconditional button at
[tree_view.rs:775-779](../ui/tree_view.rs#L775-L779) with a `match` on
`series_viewer(&series.modality)`:

- `None` → render nothing (the menu then starts at **Search…**; no separator
  churn — the following `ui.separator()` calls already group the rest).
- `ImageStack` / `Segmentation` → one entry, pushes `ViewSeries(pi, si, ri)` as
  today. SEG keeps flowing through `ViewSeries` because the dispatcher already
  routes it to `open_seg_viewer`; only the *label* changes.
- Per-instance viewers → the menu resolves the instance itself and pushes the
  **existing** instance-level `TreeAction` (`ViewRtStructureSet`,
  `ViewRegistration`, `ViewMlcLeaves`, `ViewDoseReferences`,
  `ViewKeyObjectSelection`). No new `TreeAction` variants needed except `ViewDose`
  (§5).

Instance resolution for the per-instance viewers, in the menu closure (it has
`&series`, so `series.instances` and `series.load_state` are in hand):

| Series state | Behaviour |
|---|---|
| `Loaded`, exactly 1 instance | Direct entry → that instance's index. |
| `Loaded`, N > 1 | `ui.menu_button(label, …)` submenu, one row per instance, labelled `#<InstanceNumber> …<uid tail>` (reuse the instance-label helper already used for the instance rows). |
| `Loaded`, 0 instances | Entry omitted. |
| `NotLoaded` / `Loading` | Entry shown but `ui.add_enabled(false, …)` with hover text *"Expand the series to load its instances first."* Phase 4 upgrades this. |

Keep the existing snapshot + deferred-action pattern: the closure only pushes
into `actions`, never mutates app state.

## 4. Dispatcher guard ([src/app/tree_actions/mod.rs:57](../app/tree_actions/mod.rs#L57))

`ViewSeries` handling becomes a `match series_viewer(&modality)`:

- `ImageStack` → existing streaming path (unchanged).
- `Segmentation` → existing `open_seg_viewer` branch (unchanged, just moved into
  the match arm so the SEG special case and the capability table are stated once).
- Any per-instance variant reaching `ViewSeries` → resolve to the sole instance
  if there is exactly one, else set
  `self.status = "<MODALITY> series has no series-level viewer — use the instance context menu"`.
- `None` → status message, no tab.

This guard matters because `ViewSeries` is the generic "open this series" action;
a future caller (locator handling, workspace restore, a double-click binding)
should not be able to create a doomed MPR tab.

## 5. RTDOSE series entry (new wiring, no new viewer)

Add `TreeAction::ViewDose { pi, si, ri, ii }` and a handler that mirrors the
dose-only bundle path at [tree_actions/mod.rs:662](../app/tree_actions/mod.rs#L662):

```rust
let tab_idx = self.open_dose_viewer(pi, sop_uid.clone(), true);
std::thread::spawn(move || {
    load_dose_selection(backend, vec![selection_of(sop_uid)], HashMap::new(),
                        /* as_primary */ true, tab_idx, tx, ctx);
});
```

Check the exact element type of `load_dose_selection`'s selection vector when
implementing (it carries study/series/SOP/class UIDs per dose). Wire the same
entry into the **instance** context menu too — an RTDOSE instance currently
offers no viewer at all, which is the same bug one level down.

## 6. Phasing

1. **Capability function + tests** — `series_viewer`, `is_per_instance`, unit
   tests for every row of the table. No behaviour change yet.
2. **Menu + dispatcher** (§3, §4) — the actual fix: correct labels, no entry for
   SR/PR, per-instance routing, disabled-when-unloaded. Ship-able on its own.
3. **RTDOSE** (§5) — series and instance entries.
4. *(Optional)* **Deferred view for unloaded series** — replace the disabled
   entry with: push `LoadInstances(pi, si, ri)` plus a
   `pending_series_view: Option<(pi, si, ri, SeriesViewer)>` on the browser tab,
   consumed in `on_instances_loaded`
   ([task_handler/browser.rs:208](../app/task_handler/browser.rs#L208)). Model it
   on the existing `pending_navigation` field
   ([browser_tab.rs:122](../app/browser_tab.rs#L122),
   `try_progress_pending_navigation` at
   [navigation.rs:504](../app/navigation.rs#L504)) — same lifetime rules, and it
   must be cleared on query-generation change and on load error.

## 7. Documentation to update

- [doc/context_menus.md](../../doc/context_menus.md) — the Series Level table
  (line ~41) gains a "shown when" column for the view entries, like the Instance
  Level section already has.
- [doc/main_window.md](../../doc/main_window.md) line ~132 and
  [doc/index.md](../../doc/index.md) line ~32 — "right-click a series and choose
  View Series" needs the "for image series" qualifier.
- `.claude/skills/run/SKILL.md` line ~39 — same qualifier in the smoke-test step.

## 8. Manual test checklist (GUI — user verifies)

For each, right-click the **series** row:

1. CT/MR series → **View Series** only; opens MPR as before.
2. SEG series → **View Segmentation**; opens the SEG composite (same tab identity
   `SEG:<series-uid>` as the instance-level entry, i.e. no duplicate tab).
3. RTSTRUCT series, 1 instance → **View RT Structure Set** opens directly; with a
   multi-structure-set series → submenu listing each instance.
4. RTPLAN series → **View MLC Leaves** + **View Dose References**, no *View Series*.
5. RTDOSE series → **View Dose** opens the dose as the primary greyscale volume.
6. REG series → **View Registration**.
7. KO series → **View**; composite opens.
8. SR / PR series → *no* view entry; **Search…** is the first item and the rest of
   the menu (Trans-Move, DicomLocator, Extract Data, Zip, Delete) is unchanged.
9. Collapsed (never-expanded) RTSTRUCT series → entry disabled with hover text;
   after expanding, it works (or, with phase 4, it loads and opens directly).
10. A series whose modality the server left empty → **View Series** still offered.

Plus `cargo build`, `cargo clippy --all-targets`, `cargo test` (the new unit
tests are machine-independent).
