# Three-Panel Architecture

## Overview

The application is structured around three named UI areas. Each has a stable identity
in both the code and the View menu.

```
┌─────────────────────────────────────────────────────────────────┐
│  Menu bar / Address bar                                         │
├──────────────┬──────────────────────┬───────────────────────────┤
│              │                      │                           │
│   Browser    │   Structure View     │        Viewer             │
│              │                      │                           │
│  Patient /   │  One permanent tab:  │  Tabbed viewer area:      │
│  Study tree  │  QueryAttributes     │  Patient Overview, MPR,   │
│              │                      │  Instance attributes,     │
│              │                      │  Series (2D), SR, Diff, … │
│              │                      │                           │
├──────────────┴──────────────────────┴───────────────────────────┤
│  Status bar                                                     │
└─────────────────────────────────────────────────────────────────┘
```

Each area can be toggled independently via the **View** menu.

---

## The Three Areas

### 1. Browser (`show_browser`)

The hierarchical tree of Patients → Studies → Series → Instances loaded from the
active backend (filesystem, DIMSE, DICOMweb). Unchanged by this refactoring.

- Rendered by `ui::tree_view::show_tree`
- Actions returned as `TreeAction` enum, handled in `app::tree_actions`

### 2. Structure View (`show_structure_view`)

A tabbed panel; each tab is one `StructureViewContent` variant. This is the
extension point for different structural representations of DICOM data — today
that's only `QueryAttributes` (DICOM attributes of the selected tree node, plus
a search panel for C-FIND queries), always present and non-closable.

RT Bundles and Series Overview used to live here too (`RtBundles`,
`SeriesOverview` variants, each present exactly while a singleton
`BrowserTab::rt_bundle_state` / `series_overview_state` was populated). Plan-39
moved both to the Viewer as the combined `PatientOverview` tab — see below —
because that singleton meant only one patient's RT Bundles (or Series Overview)
could exist at a time, discarding a second patient's query. The tab strip's
machinery for multiple/closable tabs is gone with them; what remains is a
single permanent tab.

The View menu shows/hides the whole panel (`show_structure_view`, app-wide).

- Tab strip drawn by `app::tabs::show_structure_tab_strip`
- Active tab's body rendered by `ui::structure_view::show_structure_view`

### 3. Viewer (`show_viewer`)

The tabbed viewer area. Each tab holds one `ViewerTab` (typed by `TabContent`).
When the Browser is hidden the Viewer expands to fill the full window. Tabs are
grouped by patient (`app::tabs::patient_tab_strip`); within a group, a
`PatientOverview` tab is always sorted first.

Current tab types (`TabContent`):
| Variant | Description |
|---------|-------------|
| `PatientOverview` | Series Overview (left) + RT Bundles (right) for one patient from one source, resizable split. At most one per patient per browser tab (the same patient opened from two folders/archives gets two, each querying its own backend) — see `src/doc/plan-39-patient-overview-tab.md`. |
| `Attribute` | DICOM attribute tree for a single instance |
| `Series` | 2D image stack (frame-by-frame) |
| `Mpr` | 3D MPR viewer (axial / coronal / sagittal) with optional RT Struct overlay |
| `StructuredReport` | SR document tree |
| `Diff` | Side-by-side DICOM attribute diff |

One tree action opens it: **Patient Overview**, on a patient node (its context
menu, or the 👁 button on the row). It runs both halves at once over every study
the patient has. The two used to be separate entries ("Series Overview" /
"View RT Data"), offered at patient *and* study level; once both panels became
permanently visible in one tab, triggering only one left the other blank for no
reason the user could see, so there is a single patient-level trigger.

`PatientOverview`'s state (`ui::patient_overview::PatientOverviewTab`) holds the
Series Overview and RT Bundles halves as `Option`s — `None` is the honest empty
state for a half that has not been run, not a spinner for work nobody started.
The backend, the originating
browser tab id and the thumbnail-queue handles live as sibling fields on the
`TabContent::PatientOverview` variant itself (not inside `PatientOverviewTab`),
the same split `Anonymize`/`Delete` tabs use — `ui::` modules cannot see
`app`-private types like the thumbnail queue. Card actions (View, double-click,
…) switch `active_browser` to that origin browser tab before dispatching the
resulting `TreeAction`s, since every `TreeAction` handler implicitly addresses
`self.active_browser`.

- Rendered by `app::tabs::show_instance_tabs`
- Background loading via `app::TaskResult` channel

---

## Extension: Adding a New Structure View Content Type

1. Add a variant to `StructureViewContent` in `src/ui/structure_view.rs`
2. Add a `match` arm in `ui::structure_view::show_structure_view`
3. Implement the rendering logic as a private helper in `structure_view.rs`
   (or its own `ui::` module, as `rt_bundle_viewer` does)
4. Add the tab to `app::tabs::structure_tab_strip`, along with the condition
   under which it exists and what closing it discards
5. In `app::tree_actions` (or wherever the trigger lives), set
   `self.browser_tabs[self.active_browser].structure_view_content =
   StructureViewContent::NewVariant` and `self.show_structure_view = true`

## Extension: Adding a New Viewer Tab Type

1. Add a variant to `TabContent` in `src/app/types.rs`
2. Add rendering in `app::tabs::show_instance_tabs`
3. Add a `TaskResult` variant if background loading is needed (`app::types`)
4. Handle the result in `app::task_handler`
5. Spawn the background worker from `app::tree_actions`
