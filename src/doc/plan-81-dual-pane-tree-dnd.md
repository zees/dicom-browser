# Plan 81 — Dual-pane Tree View with drag-and-drop copy

## Goal

Today the Tree View shows one browser tab at a time; copying data between two
archives goes through the Trans-Move dialog (pick a node → *Send…* → type or
pick a target). Make it feel like a file manager's split view (Dolphin,
Total Commander): two trees side by side, each on its own connection, and
dragging a patient / study / series / instance (or an instance multi-selection)
from one pane onto the other copies it there, **whatever the two backends are**.

Decided up front:

- **It is always a copy.** "Trans-move" is named after C-MOVE, which is a copy
  too. There is no "move" (copy + delete source) mode.
- **The drop target is the whole pane, never a node.** DICOM data carries its
  own Patient / Study / Series identity and lands in the target's hierarchy by
  that identity. Re-filing data under another patient is attribute editing /
  anonymisation — a different feature, out of scope.
- **Dropping is confirmed** (§5.3): a stray drag must not push a patient into a
  production PACS.
- **No drag *out* to the OS.** egui/winit cannot be an OS drag source. Not
  needed: a filesystem pane on the destination folder is exactly that.
- **Invalid targets refuse the drop** with a no-drop cursor and a reason (§5.2).

Out of scope: dropping OS files into a pane (import) — a follow-up plan
(egui `dropped_files`, reusing `build_local_send_context`). C-MOVE / STOW push
transports stay in the dialog; drag-and-drop is always the Direct transport.

Reviewed by the `dicom-architect` agent before implementation; its findings
are folded in (B = was blocking, S = should-change).

**Status:** Phase 1 (split view) implemented — `app/tree_split.rs`,
`shell/browser_body.rs`, `tabs/browser_tab_strip.rs`, persistence in
`config/mod.rs`. Deviation from §3.3: overview card actions still bring the
origin tab to the front (as before), but via the non-persisting
`focus_browser_tab` rather than a temporary `with_browser` swap — a swap would
have changed what single-pane users see.

Phase 2 (drag-and-drop copy) implemented — `app/tree_drop.rs` (payload,
refusal table, confirmation, relay, §6 refresh), `trans_move_spec_of` in
`app/trans_move.rs`, `drag_source` in `ui/tree_view.rs`, dialog guards in
`ui/trans_move_dialog.rs`. Deviations:

- Rows are drag sources **only while split** (no pane to drop on otherwise),
  so a single pane keeps drag-to-scroll on its rows.
- No `partial` flag on the payload: the address bar's filter narrows which
  *patients* are listed, never a listed patient's studies, so a patient drag
  copies every study the archive returned for that patient.
- The `known` rule (§5.1) lives in `trans_move_spec_of`, so *Send…* and
  *Download…* get it too — they had the same partial-snapshot bug.
- The refusal reason is shown on the floating drag label (the pane outline is
  red); nested folders refuse in both directions.
- *Don't ask again for folder targets* can be undone in Settings → Downloads.

Phase 2b (Shift-drop copies the references too, §5.4) implemented —
`WithRefs`, `DropRefs` and `on_drop_closure_ready` in `app/tree_drop.rs`;
`ClosureTarget` in `app/reference_selection_worker.rs` routes the closure
either to a selection tab or to a drop.

Phase 3 open.

## 1. What exists

| Piece | Where | Use here |
|---|---|---|
| Per-connection state cluster | `app/browser_tab.rs` `BrowserTab` | One pane shows one `BrowserTab`; one new field, `pane` (§3.1) |
| Per-tab egui id salt | `shell/browser_body.rs` `push_id(("browser_tab", tab.id))` | Two trees on screen do not share scroll/collapse state |
| Tree-area shortcuts scoped by hover | `shell/browser_body.rs` `show_tree_view_area` | Become per-pane by passing the pane rect and `bi` |
| Temporary `active_browser` swap around a dispatch | `tree_actions/anonymize_actions.rs:188-192`, `deface_actions.rs:158-175` | The dispatch rule for a pane's actions (§3.2) |
| Workers capture backend + `browser_id` at dispatch; results routed by id | `tree_actions/tree_load.rs:31-38`, `task_handler/*` | Nothing reachable from a pane's actions needs to know which pane is focused |
| Backend-agnostic copy engine | `app/trans_move_worker.rs` `spawn_trans_move_worker(source, Some(target), spec, Direct, …)` | Drop = spec + the target pane's live `Arc<dyn DicomBackend>` |
| Spec from one node | `app/trans_move.rs` `build_trans_move_spec` | Refactored to take `&BrowserTab` (§5.1) |
| Spec from the instance multi-selection | `multi_selection.resolve` → `picked_tree` → `ScopeTree::to_trans_move_spec` (`tree_actions/selection_actions.rs:73-79`, `ui/scope_tree.rs:772-821`) | The multi-selection drag, as is |
| "Started before the dialog opens" progress mode | `TransMoveDialog::open_for_download` + `mark_running` (plan-42) | Phase 2 progress (§7) |
| Change-poll refresh: bounded reload of expanded patients, new patients discovered under the tab's filter | `task_handler/browser.rs` `on_changes_polled` (164-203), `discover_new_patients` (423-529) | Refreshing a DIMSE / DICOMweb target after a drop (§6) |
| Folder watcher reconciles + merges new patients | plan-35, `on_folder_synced` → `merge_patients` (`task_handler/browser.rs:98-156`, `tree_update.rs:581`) | Refreshing a watched filesystem target — nothing to add (§6) |
| Archive identity | `sqlite_cache::archive_key`, `backend::watch::is_within_root` | "Same archive" / nested-root refusal (§5.2) |

## 2. How the user opens the second pane

Three ways, all ending in the same state; the menu entry is the durable one
(a context menu is never the only route to a command):

1. **View → Split Tree View** (checkbox, **Ctrl+Shift+D**). Ctrl+\\ was
   considered and rejected: on a German layout `\` is AltGr+ß, which Windows
   reports as Ctrl+Alt. F3 (Dolphin's key) is already Find-next here.
2. **A split button "◫" in the "Patients" header row**, next to ⟳ / + / −,
   tooltip naming the shortcut.
3. **Browser tab context menu → "Move to other pane"** (opens the split if it
   is closed).

Opening the split moves the tab *after* the focused one to the right pane if
there are two or more tabs; otherwise the right pane gets a new blank tab,
which shows the existing connection picker. Unchecking merges the right pane's
tabs back into the left; nothing is closed or disconnected.

Later, not in this plan: dragging a browser tab from one strip onto the other.

When split:

- Each pane has its **own tab strip** with its own `[+]`. A tab lives in
  exactly one pane. The same archive can still be open in both panes as two
  tabs (but a drop between them is refused, §5.2).
- One pane is **focused**, drawn with an accent outline. A pointer press in a
  pane focuses it (§3.2); **F6** switches focus (the Windows pane-cycling key).
  The global address bar, the menu bar's *Actions* menu, Ctrl+1..9 and the
  Structure View drawer follow the focused pane.
- Orientation: **side by side** by default; *View → Split orientation →
  Stacked* puts them top/bottom, which fits better while the Viewer takes 2/3
  of the window. The divider is draggable; its fraction is persisted.

## 3. Pane model

### 3.1 State — `active_browser` stays the single source of truth (B2)

```rust
pub(super) enum PaneSide { Left, Right }

// on BrowserTab
pub pane: PaneSide,                // Left for every tab while not split

// on DicomBrowserApp
pub tree_split: Option<TreeSplit>, // None = single pane (today's behaviour)

pub(super) struct TreeSplit {
    pub orientation: SplitOrientation, // SideBySide | Stacked
    pub fraction: f32,                 // divider position, 0.2..0.8
    pub other_active: u64,             // BrowserTab::id shown in the non-focused pane
}
```

- **Focus is derived**: `focused = browser_tabs[active_browser].pane`. There is
  no separate `focused` field, and no `[u64; 2]` — `active_browser` is written
  directly in 13 places (`navigation.rs:489/503/505`,
  `task_handler/browser.rs:230`, `workspace_restore.rs:231/344/382/439`, the
  temporary swaps), and a second copy of the truth would drift from them.
- **`normalize_split()`** runs once per frame before drawing: if
  `other_active` names no tab, or a tab in the focused pane, replace it by the
  first tab of the other pane; if a pane has no tabs, close the split. Every
  existing writer of `active_browser` is then safe without being touched.
- **One `Vec<BrowserTab>`** with a `pane` field, not two Vecs: 250+ call sites
  index `browser_tabs[bi]`, and `browser_idx_by_id`, the watcher and the
  change poller iterate all tabs.
- **One way in**: `push_browser_tab(tab, pane)` (like `push_tab` in
  `app/tab_ids.rs`) for all five pushes (`navigation.rs:488`,
  `workspace_restore.rs:228/342/426`, startup in `mod.rs:356/362`). New tabs go
  into the focused pane.
- **Closing** (`close_browser_tab`, `navigation.rs:496-509`): the guard counts
  tabs *per pane* (a pane's last tab is not closable — Q4 resolved), and the
  successor is picked within the same pane, so focus never jumps panes.
- **Ctrl+1..9** (`tab_actions.rs:50-77`) maps the digit to the Nth tab *of the
  focused pane*.
- **Tab strip** (`browser_tab_strip.rs`): takes a pane filter, still emits
  global indices; `closable` counted per pane; its scroll `id_salt` is scoped
  per pane (`push_id(side)`).

### 3.2 Drawing, focus and dispatch (B1, B3, B4)

`show_tree_view_area` splits `area_rect` into two pane rects and calls
`show_browser_pane(ui, bi, pane_rect) -> Vec<TreeAction>` for each.

**Focus and dispatch are separate.** `show_tree` emits actions without any
input — automatic `LoadInstances` (`tree_view.rs:1915-1927`) and
`LoadReferences` whenever a reference row is drawn (`tree_view.rs:2252-2262`)
— so "focus the pane that produced actions" would hand focus to whichever
pane is auto-loading, every frame (and each focus change clears the address
bar's search text, `navigation.rs:521-526`).

- **Focus** changes only on a pointer press inside a pane rect whose top layer
  at that point is the pane's own (`ctx.layer_id_at(pos)`), so a press on the
  right pane's context menu or combo popup overlapping the left pane does not
  focus the left one; and on F6. Focusing calls `activate_browser_tab` minus
  the persist (§3.3).
- **Dispatch** of a pane's actions runs with `active_browser` temporarily set to
  that pane's tab, restored afterwards unless the pane was focused this frame
  — the swap pattern of `anonymize_actions.rs` / `deface_actions.rs`, factored
  into one helper `with_browser(bi, |app| app.handle_tree_actions(..))`. This is
  why no `TreeAction` handler changes.
- `show_browser_body` stops dispatching inline (`browser_body.rs:669`) and
  returns its actions. **Every** `self.browser()` / `self.active_browser` in it
  becomes `self.browser_tabs[bi]` / `bi`: header buttons, `folder_changed`, the
  loading / cached / stopped banners, `show_last_known_view`,
  `show_query_checkin_banner`, and `active_fhir_config()` (`browser_body.rs:637`)
  which becomes `fhir_config_of(bi)` — otherwise the other pane's row menus show
  the focused tab's FHIR items.
- **Keyboard shortcuts** are scoped by hover, not focus, so the pane under the
  pointer may be the unfocused one. Those that call `handle_tree_actions`
  directly — Ctrl+F → `OpenSearch` (`browser_body.rs:183`), Enter →
  `InstanceActivated` (`browser_body.rs:277`) — go through `with_browser(bi, …)`;
  F5 / Ctrl+F5 / F3 / arrows already take a tab index.
- **The blank-tab picker** (`show_browser_tab_picker`, `browser_body.rs:757-780`)
  takes `bi`: its ComboBox id is salted with `browser_tabs[bi].id` (today
  `self.browser().id`), and a pick sets `browser_tabs[bi].address`, focuses
  `bi`, and calls `connect_tab(bi, true)` — not `connect_to_address()`, which
  connects `self.active_browser` (`navigation.rs:275`).
- The **Structure View drawer** anchors to the focused pane's rect (capped at
  half of that pane).
- `tab_status_prefix` (`task_handler/browser.rs:38-44`) tags messages from
  non-active tabs; during a temporary swap the unfocused pane's messages lose
  their `[name]` prefix. Acceptable; noted.

### 3.3 Persistence (S2)

- `persist_address_history` (`navigation.rs:579-607`) writes `open_tabs` +
  `active_tab`. Add `open_tab_panes: Vec<PaneSide>`, filled **inside the same
  loop** that skips blank and ephemeral tabs so it stays aligned with
  `open_tabs` (missing ⇒ all Left: old configs load, a downgrade ignores it),
  plus `tree_split: Option<{orientation, fraction}>` and `other_active_tab:
  Option<usize>` (index into `open_tabs` of the non-focused pane's active tab,
  restored into `TreeSplit::other_active`; `active_tab` keeps naming the
  focused one). If every right-pane tab
  was skipped, the restored split has an empty pane and `normalize_split`
  closes it.
- **Do not persist on focus change**; persist on split toggle, tab moved
  between panes, divider released, tab activated via its strip.
- `dispatch_patient_overview_tree` (`tab_actions.rs:774-777`) switches to the
  non-persisting `with_browser`, and gains the missing `else { return; }`:
  today, if the overview's origin tab is gone it dispatches positional actions
  against whichever tab is active — a pre-existing bug the split makes likelier.
- Workspace *Replace* clears `browser_tabs` (`workspace_restore.rs:197`): reset
  `tree_split` there. Split state is **not** stored in workspaces in this plan
  (`Workspace` has no browser-tab list, only `connections`).

## 4. The drag source (tree rows)

Rows are `selectable_label`s sensing click; add drag with
`resp.interact(Sense::drag())`. egui keeps a click a click below its drag
threshold. Side effect: drag-to-scroll no longer starts on a row inside the
tree's ScrollArea (`tree_view.rs:1687`) — acceptable on desktop (wheel and
scrollbar remain).

`tree_view` is a pure view and knows positions only. On the frame a row's drag
starts it emits `TreeAction::DragStarted { pi, si, ri, ii }`. The app — in that
same frame, while positions are valid — builds the payload (§5.1) and sets it
with `egui::DragAndDrop::set_payload`. Nothing positional survives the frame.

If the dragged row is an instance in the tab's `multi_selection`, the payload
is the whole multi-selection; otherwise the row alone.

While a payload is up, a small label follows the pointer ("*NAME — Study
2024-01-01*", "*12 instances*").

## 5. The drop

### 5.1 Payload — the spec, built at drag start (S3)

```rust
pub struct TreeDragPayload {
    pub browser_id: u64,          // source BrowserTab::id
    pub spec: TransMoveSpec,      // UID-only, built in the drag-start frame
    pub patient_ids: Vec<String>, // for the target refresh (§6)
    pub label: String,            // floating label + confirmation
    pub partial: bool,            // see below
}
```

`TransMoveSpec` is UID-only (`backend/trans_move.rs:66-140`), so carrying it
satisfies the tree-identity invariant without `NodeKey`s, `find_node` at drop
time or "node vanished" handling. Sources:

- one node: `build_trans_move_spec`, refactored from "position in the active
  tab" to `fn build_trans_move_spec(tab: &BrowserTab, pi, si, ri, ii)` — needed
  anyway for the unfocused pane; existing callers pass `self.browser()`.
- the multi-selection: the existing `resolve` → `picked_tree` →
  `ScopeTree::to_trans_move_spec` path, with its tested All/Only rules.

No general merge/dedupe: `MultiSelection` is instances of one patient
(`tree_view.rs:43-55`), so "a study plus one of its series" cannot be dragged.

**What is "known" is what gets copied (S4).** When `known` is non-empty,
`build_shards` uses it as-is and never re-queries
(`trans_move_worker.rs:288-332`). So:

- a node whose `load_state` is not `Loaded`, or any node while the tab is
  `loading_patients` / a filesystem scan is filling `read_during_scan`, gets
  `All { known: vec![] }` — the worker then queries the archive for the full
  list instead of copying a partial snapshot;
- a **patient** drag copies the studies the tree shows; if the tab carries a
  search filter, `partial = true` and the confirmation says "studies shown in
  this (filtered) tree".

### 5.2 Drop zone and validity (S5)

Each pane's tree rect is a drop zone: `contains_pointer` +
`dnd_hover_payload::<TreeDragPayload>()` / `dnd_release_payload`. While
hovered, the pane is outlined — accent when valid, red with a one-line reason
when not — and the cursor is `Copy` / `NoDrop`. The Structure View drawer (a
`Middle`-order Area) would swallow drops over the focused pane's right side:
**it is hidden while a payload is up**.

| Refused when | Reason shown |
|---|---|
| Target tab is the source tab | — (no highlight) |
| Target tab has no backend (blank, not connected) | "Connect this tab first" |
| Same archive: equal `sqlite_cache::archive_key` (not the address string) | "Same archive" |
| Two filesystem roots nested in each other (`backend::watch::is_within_root`) — the source's watcher would index the copies mid-transfer | "Folder is inside the source folder" |
| Target is `Connection::Fhir` | "This connection cannot receive DICOM" |
| Target is a zip / `.dwz` tab (`backend_zip_guard.is_some()`, set at `task_handler/misc.rs:80` and `workspace_restore.rs:341`) | "Read-only: a temporary extract" |
| A transfer is running (Phase 2 only, §7) | "A transfer is running" |

The FHIR check is on the target tab's `Connection` (like `is_filesystem`), not a
new `DicomBackend::accepts_store()`: a trait default of `true` that every
wrapper must forward fails open the day a wrapper forgets.

Esc during a drag needs nothing: egui's `DragAndDrop` consumes Esc and clears
the payload (`egui-0.37.0/src/drag_and_drop.rs:37-66`), so `show_tree`'s own
Esc handler (`tree_view.rs:1678-1684`) does not see it.

### 5.3 Confirmation

On a valid release, a small anchored popup (not a modal window) at the drop
point:

> Copy **NAME — Study 2024-01-01** (2 series, 412 instances shown)
> from *Local folder* to **PACS_X**?   [Copy] [Cancel]

- Enter = Copy, Esc / click-away = Cancel.
- *"Don't ask again for folder targets"* — only when the target is a filesystem
  connection, persisted in `AppSettings`. Remote targets always ask.

Copy resolves the source and target by id (`browser_idx_by_id`; either gone ⇒
abort with a status) and starts the worker with both tabs' backend `Arc`s.

### 5.4 Shift: copy with references (Phase 2b)

Holding **Shift** at the drop copies the dragged instance — or the picks —
*and everything it references*. This is the outgoing-reference closure of
plan-78's *Select with references…*: a dose brings its plan, the plan its
structure set, the structure set its image series.

- **Read on release, not at drag start.** Shift is checked every frame, so
  it can be pressed or let go mid-drag; the floating label follows it
  ("… + references" / "Copy with references to X"). Without Shift, a drag
  that could take references hints "Hold Shift to include its references".
  A Shift-click range pick is a click, not a drag, so the two do not clash.
- **Seeds are fixed at drag start**: `TreeDragPayload::ref_seeds`, the SOP
  Instance UIDs of the dragged instance or of the picks (UIDs only, as the
  tree identity invariant requires). A patient, study or series drag has
  none.
- **Refusals** (added to the §5.2 table, before *A transfer is running*):
  Shift over a patient / study / series drag → "References: drag an
  instance or the picks"; a source without a local reference index (anything
  but a folder connection — the same limit as *Select with references…*;
  plan-80's remote cache is navigational only) → "References need a folder
  source". Shift never falls back silently to a plain copy.
- **Collected after the drop, in the confirmation.** The closure needs index
  queries, so the popup opens with "Collecting references…" and the worker
  (`spawn_reference_closure`, target `ClosureTarget::Drop(id)`) reports
  back. Then it shows the instance / series count, the scope summary and
  the `reference_tree` warnings (references not available locally,
  instances of another patient left out). *Copy* is enabled only once the
  closure is collected and not empty. *Complete image series* (default on,
  as in the selection tab) re-collects under a new id; a result for an
  older id or a cancelled drop is dropped.
- **Always confirmed**, even into a folder whose confirmation was turned
  off: what is copied is only known once the closure is collected.
- **What is copied** is `reference_tree(closure).to_trans_move_spec()`, the
  same spec the selection tab's *Trans-Move…* would build: whole series
  where the closure holds all of one, single instances otherwise. The
  target refresh (§6) uses the closure's studies.

## 6. After the copy: the target tree (S6, Q2 resolved)

Use the refresh paths that exist; add none.

- **Filesystem target, watched** (`WatchMode::Native`, the default,
  `config/enums.rs:338-346`): **nothing on Done.** The watcher reconciles the
  written paths during the copy (750 ms debounce) and `on_folder_synced` →
  `merge_patients` inserts new patients too. No race either way: a filesystem
  `start_patient_reload` / `start_study_reload` re-indexes the patient's folders
  first (`patient_reload.rs:68-96`).
- **Filesystem target, watcher off**: set `folder_changed` (●).
- **DICOMweb with a change feed**: the poller covers it — nothing on Done.
- **DIMSE, or DICOMweb without a feed**: build `ChangedScope { patient_id,
  study_uid }` entries from the payload and call
  `on_changes_polled(&[target_id], …)` (`task_handler/browser.rs:164-203`):
  bounded reload of expanded patients, loaded series refreshed, new patients
  discovered under the tab's search filter. Not for filesystem targets, where
  `query_studies` would scan the whole root.

`store_instance*` does **not** change to return paths: that is a trait-signature
change across four backends, two wrappers and the test fakes for the
watcher-off corner case.

## 7. Progress and concurrent transfers (S7)

The completion route is built once and survives into Phase 3:
`spawn_trans_move_worker` is a bare `std::thread::spawn`
(`trans_move_worker.rs:31-40`); a drop wraps it in a small relay on
`spawn_stream(self.worker())` that forwards `TransMoveUpdate`s to the progress
UI and, on Done, sends
`TaskResult::DropCopied { target_browser_id, scopes, done, errors }`, which
`task_handler` turns into §6. Routing state stays out of `ui/`.

**Phase 2:** the drop opens the existing `TransMoveDialog` in its
started-already mode, as Download does. Changes:

- `download_dir: PathBuf` generalises into a read-only *target label*; no third
  mode.
- `open_for` / `open_for_download` currently reset `running` and drop `rx`
  without checking (`ui/trans_move_dialog.rs:188-239`): a *Send…* or *Download*
  started during a drop would orphan it. Guard both (and drops) while running.
- Closing the window cancels the transfer (`trans_move_dialog.rs:607-611`):
  the close button says so ("Cancel transfer").
- One transfer at a time; drops are refused while one runs (§5.2).

**Phase 3 (Explorer feel):** a **Transfers** panel replaces the single running
slot: one row per job (source → target, progress, counts, expandable errors,
Cancel); several jobs at once; Send and Download runs join it, and
`TransMoveDialog` goes back to being only a configuration form.

Placement: a **strip under the tree area**, spanning both panes (it belongs to
neither). It is hidden while there are no jobs, appears when one starts, and
can be collapsed to a one-line summary ("2 transfers · 63 %"). Finished jobs
stay listed (✓ / ⚠ n errors) until dismissed, so a failure is not missed. Its
height is bounded (a few rows, scrolling past that) and does not count against
the tree panes' minimum size.

## 8. Phases

1. **Split view.** `PaneSide`, `TreeSplit`, `normalize_split`,
   `push_browser_tab`, per-pane close / Ctrl+1..9 / strips,
   `show_browser_pane(bi, rect)`, focus-on-press + F6, `with_browser` dispatch,
   picker on `bi`, `fhir_config_of`, drawer on the focused pane, persistence,
   the `dispatch_patient_overview_tree` fix. No DnD yet — already useful for
   comparing two archives.
2. **Drag-and-drop copy.** Row drag sense, `DragStarted`, payload built at drag
   start (incl. the `known`-is-partial rule), drop zones and refusals,
   confirmation, `build_trans_move_spec(&BrowserTab, …)`, the relay +
   `TaskResult::DropCopied`, §6 refresh, dialog guards.
2b. **Shift-drop with references** (§5.4): seeds on the payload, Shift read
   at release, the two refusals, the closure collected in the confirmation.
3. **Transfers strip** under the tree area: concurrent jobs; Send and Download
   runs join it.

Unit tests (machine-independent): `normalize_split` (dangling id, wrong-pane
id, empty pane), per-pane close successor, persistence alignment of
`open_tab_panes` with skipped tabs, the drag-spec `known` rule (loaded vs.
loading vs. filtered), the refusal table as a pure function over two tabs'
connection data.

## 9. Manual test checklist

Phase 1

- View → Split Tree View with one tab: right pane shows the connection picker;
  picking a connection there connects *that* pane, even while the left pane is
  focused. With three tabs: the one after the focused tab moves right.
  Unchecking merges them back, all still connected.
- Ctrl+Shift+D and ◫ toggle the same state (also on a German layout); tab
  context menu *Move to other pane* works both ways.
- Click into each pane: outline, address bar, *Actions* menu and Ctrl+1..9
  follow it. F6 switches focus. A context menu of the right pane that overlaps
  the left pane: clicking it does not focus the left pane.
- Expand a large series in the unfocused pane (instances auto-load): focus does
  not move, and text typed in the address bar's search is not cleared.
- Hover the unfocused pane: F5, arrows, Enter, Ctrl+F act on *that* pane.
  Right-click a row there: its menu (incl. FHIR entries) belongs to that pane's
  connection.
- Structure View drawer sits over the focused pane only.
- A pane's last tab cannot be closed. Closing the focused pane's tab keeps
  focus in that pane.
- Open a Patient Overview from the right pane, focus the left pane, use a card
  action in the overview: it acts on the right pane's tree.
- Restart: split, orientation, divider, pane assignment and both panes' active
  tabs restored; focus on the pane that had it.

Phase 2

- Drag a series from a folder pane to a PACS pane: confirmation, Copy, progress,
  target study shows the series afterwards.
- Drag a whole patient the PACS target does not have: after Done it appears
  (filtered tree: only if it matches the filter).
- Folder → folder (watched): copies appear without pressing ⟳.
- Drag a series while its instances are still loading: the full series is
  copied, not the part shown.
- Multi-select three instances, drag one of them: all three are copied.
- Refused targets: same tab, blank tab, same archive in both panes, a folder
  inside the source folder, FHIR, a zip tab — no-drop cursor, reason, nothing
  starts. Drop over where the Structure View drawer was: works (drawer hidden).
- While dragging, let a partial query reshape the source tree: the copied data
  is still what was dragged.
- Esc mid-drag cancels. A click without movement still selects a row.
- While a drop's transfer runs: a further drop, *Send…* and *Download* are
  refused, not silently replacing it. Closing the dialog cancels, and says so.
- Folder target with "don't ask again": no confirmation next time; a PACS target
  still asks.

Phase 2b

- Folder pane → other pane: drag an RT Dose instance, press Shift mid-drag:
  label switches to "… + references"; release Shift: back to plain copy, with
  the "Hold Shift" hint. Drop with Shift: popup shows "Collecting
  references…", then counts and scope; Copy copies dose, plan, structure set
  and the CT series. Check the target tree.
- Untick *Complete image series*: re-collects; only the referenced CT
  images are listed. Esc while collecting: nothing starts.
- Multi-select two instances, Shift-drag one: closure of both.
- Shift over a series / study / patient drag, and Shift from a PACS pane:
  refused with the reason, no drop.
- An instance whose references are partly missing locally: warning shown in
  the popup (hover lists them); Copy still copies what is there.
- Folder target with "don't ask again": a Shift-drop still asks.

## 10. Decisions

- **Q1** Both pane assignment and each pane's active tab are persisted
  (§3.3: `active_tab` + `other_active_tab`).
- **Q2** Filesystem target refresh relies on the watcher (§6).
- **Q3** The Transfers panel is a strip under the tree area (§7).
- **Q4** A pane's last tab is not closable (§3.1).
