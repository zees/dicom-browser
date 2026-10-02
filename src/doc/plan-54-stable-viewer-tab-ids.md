# Plan 54 — Stable viewer tab ids

## Goal

Background results reach the viewer tab they were started for, no matter what
happens to the other tabs in the meantime. Results for a tab that was closed are
dropped.

## The bug

Every viewer worker addresses its tab by **position** in `instance_tabs`:
`open_*_viewer` records `tab_idx = instance_tabs.len()`, the worker sends
`TaskResult::… { tab_idx, … }`, and the handler applies it with
`instance_tabs.get_mut(tab_idx)`. Closing a tab removes it with `Vec::remove`,
which shifts every later tab down by one. A worker still loading for a later
tab then delivers into the wrong slot:

- slot past the end, or not an MPR tab → the result is dropped silently and the
  real tab spins on `loading: true` forever;
- slot holding another MPR tab → that tab gets the wrong volume/structures.

Observed (2026-10-01): "View Segmentation" on a SEG series. The SEG parsed and
the source CT C-MOVE succeeded, but `MprVolumeReady` was never applied
(no `[load-timing] … volume applied` line) because a tab was closed during the
~3 s load. The SEG tab stayed stuck at "SEG"/loading. Closing and reopening it
worked.

The same shift also misroutes state the app keeps per tab:

- `frame_inbox` (`(tab_idx, …)` tuples) and `pending_done` — streamed frames
  of a series land in the wrong viewer;
- `pending_workspace_mpr` — workspace-restored MPR settings are applied to the
  wrong tab, or never applied.

## Precedent: browser tabs already do this

`BrowserTab` has `id: u64` ("Stable, monotonically-assigned id, never reused.
Task results are routed by this id"), allocated from `next_browser_id`. Results
carry `browser_id`, and `browser_idx_by_id` (`app/mod.rs`) resolves the id to the
current index, or `None` once the tab is closed. Viewer tabs get the same
mechanism.

## What must not change

- `active_tab`, the tab strip, patient groups (`TabGroup`,
  `last_active_in_group`), `already_open` lookups and every other **UI-side**
  use of positions keep working on indices. Positions are fine for anything
  computed and used within one frame. Only values that **outlive a frame**
  (crossing a thread, or stored in app state) switch to ids.
- Tab open/close behaviour, the successor choice in `close_tab`, workspace
  save/load format (it stores no tab indices).
- Worker completion semantics (CLAUDE.md: `SeriesViewerTotal`/`Done` for
  streamed frames, `MprVolumeReady` without `SeriesViewerDone` for in-memory
  volumes).

## Design

### `TabId`

```rust
/// Stable identity of a viewer tab, never reused. Everything that refers to a
/// tab across frames (task results, pending per-tab state) holds this, never
/// a position in `instance_tabs`, which shifts when a tab is closed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct TabId(u64);
```

Use a newtype, not a bare `u64` like `browser_id`. Changing a field from
`tab_idx: usize` to `tab: TabId` makes the compiler flag **every** site that
still passes a position, so the migration can't miss one. A bare integer would
compile wherever a stray index is passed.

- `ViewerTab` gains `pub id: TabId`.
- `DicomBrowserApp` gains `next_tab_id: u64`.
- One constructor path: `fn push_tab(&mut self, tab: ViewerTabInit) -> (usize,
  TabId)` (or `ViewerTab::new(id, …)` plus `alloc_tab_id()`). Today there are
  37 `ViewerTab { … }` literals across 15 files. Routing them through one
  helper means an id can't be forgotten.
- Lookup helpers next to `browser_idx_by_id`:

  ```rust
  fn tab_idx_by_id(&self, id: TabId) -> Option<usize>;
  fn tab_by_id_mut(&mut self, id: TabId) -> Option<&mut ViewerTab>;
  ```

  A linear scan, like `browser_idx_by_id`. Tab counts are tens, results are a
  handful per frame.

### Results and per-tab state

- Every `TaskResult` variant with `tab_idx: usize` (45 today) becomes
  `tab: TabId`. Handlers replace `self.instance_tabs.get_mut(tab_idx)` with
  `self.tab_by_id_mut(tab)` (77 lookup sites). A `None` means the tab is gone:
  drop the result, `debug!` log it.
- `frame_inbox`: `(TabId, …)`. `pending_done`: `HashSet<TabId>`.
  `pending_workspace_mpr`: `HashMap<TabId, PendingMpr>`.
- Handlers that do need the position (e.g. to set `active_tab`) resolve it
  with `tab_idx_by_id` at that moment and don't keep it.

### Closing a tab

The three removal sites (`instance_tab_strip.rs` close / close-others,
`viewer_area.rs` close-group) go through one `fn remove_tab(&mut self, idx)`.
It removes the tab and purges that tab's `frame_inbox` entries, its
`pending_done` and `pending_workspace_mpr` entries. Today those leak, or get
applied to the wrong tab. Workers still running for it keep running and their
results are dropped on arrival (see *Out of scope*).

### Widget ids

Check whether any viewer state is salted by tab **index** (`id_salt`,
`make_persistent_id`). If so, salt it by `TabId` instead. Otherwise closing a
tab hands one tab's egui memory (scroll, collapsed panes) to its neighbour.
This is the same bug class, at a smaller scale.

## Steps

Each step builds, passes clippy/tests and can be committed on its own. The
newtype keeps the intermediate states honest.

1. **Id plumbing.** `TabId`, `ViewerTab.id`, `next_tab_id`, the constructor
   helper, `tab_idx_by_id`/`tab_by_id_mut`, and `remove_tab` for the three
   removal sites. Migrate the 37 construction sites. Behaviour is unchanged.
2. **Streaming series path.** Series worker results (`SeriesViewerTotal`,
   frames, `SeriesViewerDone`, `MprBuildProgress`, `MprVolumeReady`,
   `MprSliceSopUids`, W/L, errors), plus `frame_inbox`/`pending_done`
   and their purge in `remove_tab`. This is the most-used path, so it goes first.
3. **RT / composite workers.** rtstruct, seg, kos, dose, reg, rtplan,
   trans_move, RT bundles: `Structures3DReady`, overlays, dose selection,
   and the rest of `task_handler/rt.rs`.
4. **Remaining variants.** Patient overview, series overview, diff,
   `task_handler/misc.rs`, `browser.rs`, plus `pending_workspace_mpr`
   (`workspace_restore.rs`).
5. **Cleanup.** No `tab_idx: usize` left in `TaskResult`. Update the
   `ViewerTab.group` doc comment, which currently promises "every `tab_idx` in
   `TaskResult` remains a global index", and the CLAUDE.md invariants (new
   bullet: *viewer tabs are addressed across frames by `TabId`, never by
   position*). Do the widget-id check from above.

The variant field rename can't be split per variant if the worker helpers are
shared (e.g. `fail(tx, ctx, tab_idx, …)` in seg/kos workers). Migrate a whole
worker family per step.

## Out of scope

- **Cancelling workers of closed tabs.** After this plan their results are
  dropped harmlessly, but the retrieve/decode still runs to completion and
  wastes network and CPU. A per-tab `Arc<AtomicBool>` cancel flag checked
  between instances is a possible follow-up if this matters on slow archives.
- Browser tabs: already id-routed.
- Tab reordering (drag and drop): not supported today. With ids it would
  become safe to add.

## Testing

Automated (`cargo test`):

- `remove_tab` purges `frame_inbox`, `pending_done` and `pending_workspace_mpr`
  for the removed tab only, and leaves other tabs' entries intact.
- Ids are unique and never reused across open/close/open.
- A result sent for tab B after tab A (before B) was closed is applied to B. A
  result for a closed tab is dropped. This test drives the handler directly with
  hand-built `TaskResult`s, no GUI needed.

Manual (user):

1. Open several tabs. Start "View Segmentation" on a SEG series and close an
   **earlier** tab while it loads → the SEG tab finishes loading with the CT and
   segments, and is labelled with the series description.
2. Same with a plain "View Series" on a large series, closing an earlier tab
   mid-stream → the series completes in its own tab and no other viewer changes.
3. Start a load, then close **that** tab before it finishes → no error, no other
   tab affected. The log shows the dropped results at debug level.
4. "Close group" on another patient while a tab of this patient loads → same as 1.
5. Restore a workspace with several MPR tabs and close one of the first tabs
   while they load → the remaining tabs get their own W/L, visibility and colours.
6. Regression: normal open/close, close-others, close-group, tab switching, RT
   bundle, dose, KOS and diff tabs behave as before.
