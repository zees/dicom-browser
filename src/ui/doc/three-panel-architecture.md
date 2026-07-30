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
│  Patient /   │  Tabbed, one tab per │  Tabbed viewer area:      │
│  Study tree  │  StructureView-      │  Instance attributes,     │
│              │  Content variant:    │  Series (2D), MPR (3D),   │
│              │  • QueryAttributes   │  SR, Diff, …              │
│              │  • RtBundles         │                           │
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
extension point for different structural representations of DICOM data.

Content variants:
- **`QueryAttributes`** — Shows the DICOM attributes of the selected tree node
  (patient / study / series / instance level), plus a search panel for C-FIND queries.
- **`RtBundles`** — Groups RT Dose, RT Plan, RT Structure Set, and image series that
  belong to a single clinical treatment plan. The individual instances are secondary;
  the bundle as a whole is the clinical object of interest.

Unlike the Browser and Viewer strips, the tab set is not a `Vec` the user grows:
a tab exists when its state exists. `QueryAttributes` always applies to the tree
selection, so it is always present and non-closable; `RtBundles` appears once
`BrowserTab::rt_bundle_state` is populated, and its ✕ drops that state.

Both `structure_view_content` (the active tab) and `rt_bundle_state` live on
`BrowserTab`, not on `DicomBrowserApp`: `RtBundleState::pi` indexes *that tab's*
`patients` and its rows resolve against that tab's backend, so the state is only
meaningful relative to one connection. `run_rt_bundle_worker` carries the
originating `browser_id` and every `RtBundles*` `TaskResult` returns it, so a
late result lands on the tab that asked rather than the active one.

The View menu shows/hides the whole panel (`show_structure_view`, app-wide).

- Tab strip drawn by `app::tabs::show_structure_tab_strip`
- Active tab's body rendered by `ui::structure_view::show_structure_view`
- Content dispatch inside `show_structure_view` via match on `StructureViewContent`

### 3. Viewer (`show_viewer`)

The tabbed viewer area. Each tab holds one `ViewerTab` (typed by `TabContent`).
When the Browser is hidden the Viewer expands to fill the full window.

Current tab types (`TabContent`):
| Variant | Description |
|---------|-------------|
| `Attribute` | DICOM attribute tree for a single instance |
| `Series` | 2D image stack (frame-by-frame) |
| `Mpr` | 3D MPR viewer (axial / coronal / sagittal) with optional RT Struct overlay |
| `StructuredReport` | SR document tree |
| `Diff` | Side-by-side DICOM attribute diff |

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
