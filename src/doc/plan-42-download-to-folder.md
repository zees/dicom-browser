# Plan 42 — "Download…" to a folder, at every tree level

Status: **implemented** (2026-09-11).

> *For all backends add the option to "Download" on all levels (Patient, Study,
> Series, Instance) in the tree view. To realize this, let the user select a
> folder, create a temporary file-system backend. In the settings dialog, add an
> option to define the "store layout" for Downloads.*

Almost nothing here is new machinery. The scope builder, the retrieve→store
engine, the folder-layout writer and the progress UI all exist; this plan wires
four existing parts together behind one menu entry and one setting. No
`DicomBackend` trait change, no DB change, no new worker.

---

## 1. Problem

### 1.1 Getting data *out* costs more than it should

Three exits exist today, and none is "put these files in a folder":

| Entry | What it does | Why it is not this |
|---|---|---|
| **Trans-Move…** | Opens the Send dialog; Direct mode resolves a typed address and stores into it ([`trans_move.rs:253`](../app/trans_move.rs#L253)) | The target is a free-text field with no folder picker ([`trans_move_dialog.rs`](../ui/trans_move_dialog.rs) has none). The user must know and type the path, and the dialog is built around DIMSE/DICOMweb destinations. |
| **Create Zip file…** | Opens a tab, fetches the scope into a temp dir, writes a `.zip` ([`create_zip_tab.rs:328`](../ui/create_zip_tab.rs#L328)) | Produces an archive. A user who wants loose files must unzip afterwards. |
| **Anonymize…** | Fetches the scope, de-identifies, writes to a chosen destination | De-identification is the point; it is not a plain copy. |

So the most ordinary export — *"give me these files on disk"* — is the one the
tree cannot do directly. The address for it is already typeable into the Send
dialog, which is precisely the tell: the capability is present and only the
affordance is missing.

### 1.2 The pieces are already built, and already fit

This is the whole reason the plan is small. Four things exist and compose:

1. **Scope → spec, all four levels.** `build_trans_move_spec(pi, si, ri, ii)`
   ([`trans_move.rs:16`](../app/trans_move.rs#L16)) already maps exactly the
   Patient / Study / Series / Instance selection this issue asks for onto a
   `TransMoveSpec`, and it tolerates an unexpanded tree: `build_shards`
   ([`trans_move_worker.rs:301`](../app/trans_move_worker.rs#L301),
   [`:325`](../app/trans_move_worker.rs#L325)) fills in an empty series or
   instance list by querying the source. A patient-level download therefore
   works without the user having clicked a single disclosure triangle.

2. **A retrieve→store engine.** `run_direct_send`
   ([`trans_move_worker.rs:438`](../app/trans_move_worker.rs#L438)) shards the
   spec, orders it into phases (images → RTStruct → RTPlan → RTDose), pulls each
   instance from the source with a retry ladder, and hands it to
   `target.store_shard`. It already carries cancellation, per-instance error
   reporting and progress messages.

3. **A store-only filesystem backend that is cheap to construct.**
   `FilesystemBackend::new` ([`scan.rs:77`](../backend/filesystem/scan.rs#L77))
   does no scan and opens no database — it stores a root path, a db path and a
   layout. `store_instance_object`
   ([`backend_impl.rs:454`](../backend/filesystem/backend_impl.rs#L454)) never
   touches the DB either. A backend built purely to receive a download is
   therefore a struct with three fields, which is what makes "temporary
   file-system backend" the right shape rather than a heavyweight detour.

4. **The folder layout, from plan 34.** `store_dir`
   ([`backend_impl.rs:552`](../backend/filesystem/backend_impl.rs#L552), built on
   [`dicomhelper/store_layout.rs`](../dicomhelper/store_layout.rs)) already turns
   a `StoreLayout` plus one instance into a destination directory, creating it,
   guarding the path length, and degrading to the flat root on any failure. The
   download inherits all of that — including the fact that a layout can never
   make a store *fail* ([plan-34 §2](plan-34-filesystem-store-layout.md), goal 5).

The feature is the connective tissue: a menu entry, a folder picker, an ad-hoc
`FileSystemConfig`, and a setting that says which layout to use.

### 1.3 It also closes plan 34's deferred follow-up

[plan-34 §7.2](plan-34-filesystem-store-layout.md) left "re-file existing files
into folders" explicitly out of scope, noting that a long-lived root that has
seen both the flat and the nested layout ends up mixed. Download from a
filesystem connection into a fresh folder *is* that command: source folder →
scope → store under the configured layout. Not the in-place migration that was
deferred, but the safe version of it, and it comes free rather than being built.

---

## 2. Goals

1. **Download…** appears on Patient, Study, Series and Instance nodes, for every
   backend, alongside the other scope actions.
2. Choosing it opens a native folder picker; picking a folder starts the download
   immediately, with no second dialog to fill in.
3. Files land under the layout configured in **Settings → General → Downloads**,
   independent of any saved connection for that folder (§3.3).
4. Progress, the per-instance log, errors and Cancel use the existing Send
   dialog's progress view — one implementation, not a second one.
5. A download never mutates the source and never indexes the destination.
6. No `DicomBackend` trait change, no schema change, no new worker.

Non-goals: a download queue or history; resuming an interrupted download;
de-duplicating against files already in the destination (a re-download
overwrites in place, §3.6); making the destination a browsable connection
(§7.4); downloading *into* a ZIP (that is **Create Zip file…**); per-download
layout override (§7.2).

---

## 3. Design

### 3.1 The action — one variant, four menus

`TreeAction::Download`, shaped exactly like `CreateZip` and `Anonymize`
([`tree_view.rs:280`](../ui/tree_view.rs#L280),
[`:286`](../ui/tree_view.rs#L286)):

```rust
/// User chose "Download…" on any hierarchy level. `si`/`ri`/`ii` are `None`
/// for levels above the chosen scope, exactly as for `CreateZip`.
Download {
    pi: usize,
    si: Option<usize>,
    ri: Option<usize>,
    ii: Option<usize>,
},
```

Added to `patient_menu`, `study_menu`, `series_menu` and `instance_menu`, placed
directly **after "Trans-Move…"** in the same separator block — it is a
trans-move with a fixed transport, and grouping it with Zip/Anonymize would
suggest it opens a tab, which it does not. Per the note at
[`tree_view.rs:600`](../ui/tree_view.rs#L600), each level's menu lives in one
function serving all three routes that raise it (right-click, ⋮, the Actions
menu bar), so four small insertions cover every entry point.

**Ungated, on purpose.** Trans-Move is offered on every backend today, and
Download takes the identical source path (`build_shards` →
`src.get_instance_object`). A backend that cannot retrieve an instance fails it
into the progress log exactly as Trans-Move already does. Adding a capability
gate here would be a new rule applied to only one of two callers of the same
code.

### 3.2 The handler — `tree_actions/download_actions.rs`

A new sibling of [`zip_actions.rs`](../app/tree_actions/zip_actions.rs), matching
its shape:

```rust
pub(super) fn handle_download(
    &mut self,
    pi: usize, si: Option<usize>, ri: Option<usize>, ii: Option<usize>,
) {
    let Some(spec) = self.build_trans_move_spec(pi, si, ri, ii) else { … };
    let Some(backend) = self.browser_tabs[self.active_browser].backend.as_ref() else { … };
    let Some(dir) = rfd::FileDialog::new()
        .set_title("Download to folder")
        .set_directory(self.settings.download_dir_or_home())
        .pick_folder() else { return };            // cancelled — nothing happens
    self.settings.download_dir = Some(dir.clone()); // remembered, §7.3
    self.start_download(spec, TransMoveSource::Backend(Arc::clone(backend)), dir, ctx);
}
```

The picker is the blocking native `rfd` dialog, as everywhere else in the app
([`create_zip_tab.rs:328`](../ui/create_zip_tab.rs#L328),
[`anonymize_tab.rs:1071`](../ui/anonymize_tab.rs#L1071)). It stalls the frame
while open; that is the established convention here and is not worth diverging
from for this one entry.

### 3.3 The temporary backend — built directly, *not* resolved

```rust
// src/app/trans_move.rs — sibling of start_trans_move
pub(super) fn start_download(
    &mut self,
    spec: TransMoveSpec,
    source: TransMoveSource,
    dir: PathBuf,
    ctx: &egui::Context,
) {
    let mut cfg = FileSystemConfig::new(dir.to_string_lossy().into_owned());
    cfg.store_layout = self.settings.download_store_layout;
    cfg.query_on_connect = false;
    let target = crate::backend::build_backend(Connection::FileSystem(cfg)).backend;
    // …identical to start_trans_move from here: cancel flag, channel,
    //   dialog.mark_running(rx, cancel), spawn_trans_move_worker(
    //       source, Some(target), spec, TransMoveTransport::Direct, …)
}
```

**This deliberately bypasses `resolve_address`.** `start_trans_move`
([`trans_move.rs:253`](../app/trans_move.rs#L253)) resolves its target string
against the saved connections first ([`address.rs:115`](../backend/address.rs#L115)),
so a folder that happens to *be* a saved connection would come back carrying
that connection's `store_layout` — silently overriding the Downloads setting the
user just configured, and only for some folders. A setting that applies to most
folders but not the ones you saved is worse than no setting. Download therefore
constructs its own config, and the Downloads layout always wins. The
counter-argument, and why it loses, is recorded in §7.2.

`build_backend` is reused rather than calling `FilesystemBackend::new` directly
so there is one construction path for filesystem backends; it hands back the
shared `filesystem_cache.db` path ([`mod.rs:91`](../backend/mod.rs#L91)), which is
**never read or written by this backend** — the download calls only
`store_shard`, whose default fans out to `store_instance_object`
([`mod.rs:413`](../backend/mod.rs#L413)), and neither touches the database.
`query_on_connect = false` is set for the same reason: nothing must be tempted to
scan the destination (§7.4).

The backend lives exactly as long as the worker thread holds its `Arc`. "Temporary"
here means *unregistered* — it never enters `address_bar.history`, never becomes a
browser tab, never appears in `connections.toml`.

### 3.4 The transfer — unchanged

`spawn_trans_move_worker(source, Some(target), spec, TransMoveTransport::Direct, …)`
([`trans_move_worker.rs:29`](../app/trans_move_worker.rs#L29)). Not one line of
the worker changes. What that buys, for free:

- Lazy expansion of an unexpanded patient or study (§1.2).
- Phase ordering, so an RTSTRUCT is written after the CT it references.
- The retrieve retry ladder against a momentarily busy source PACS.
- Cancellation via the existing `AtomicBool`.
- A store pool of `store_parallelism()` = 8 ([`mod.rs:439`](../backend/mod.rs#L439),
  not overridden by the filesystem backend) against chunks of 25 — eight threads
  writing files, which is the right shape for a local disk and needs no tuning.

### 3.5 The progress UI — the Send dialog, in download mode

`TransMoveDialog` ([`trans_move_dialog.rs:103`](../ui/trans_move_dialog.rs#L103))
already renders everything a download needs: the source label, a per-phase
progress bar, the scrolling log, the error count, Cancel, and the "close =
cancel" behaviour ([`:490`](../ui/trans_move_dialog.rs#L490)). It gains one
field:

```rust
/// `Send` shows the transport radio and the target picker; `Download` shows a
/// read-only target path and starts already running.
mode: DialogMode,
```

and an `open_for_download(spec, source, dir)` that sets `mode = Download`, clears
progress state exactly as `open_for` does ([`:169`](../ui/trans_move_dialog.rs#L169)),
and opens. In `show` ([`:195`](../ui/trans_move_dialog.rs#L195)) the mode gates
three things:

- the window title — `"Send"` vs `"Download"`;
- the transport radio ([`:246`](../ui/trans_move_dialog.rs#L246)) and the whole
  target-picker block — replaced by one read-only
  `Target:  <path>   [Open folder]` row;
- the Send button — in `Download` mode the worker is already running, so the
  button row collapses to Cancel (running) / Close (finished), which the dialog
  already distinguishes via `self.running`.

The window title is also its egui id, so the window must be given a fixed
`.id(egui::Id::new("trans_move_window"))` when the title becomes variable —
otherwise size and position reset between the two modes.

The **Open folder** button calls `crate::reveal::open_folder(&dir)` (used
already by the settings dialog's *Open Logs Folder*,
[`settings_dialog.rs:399`](../ui/settings_dialog.rs#L399)). It is the answer to
"where did my files go", and it is why the destination not being browsable in
the app (§7.4) costs the user nothing.

Rejected: a dedicated Download tab. It would re-implement ~250 lines of progress
and log rendering that already exist and would drift from the Send dialog's, for
a view the user watches once and closes.

### 3.6 What lands on disk

`store_instance_object` names every file `<sop-uid>.dcm` and writes with
`write_to_file`, which truncates. So:

- **Re-downloading the same scope into the same folder overwrites in place.**
  Same SOP UID → same layout folder → same file name. No duplicates accumulate,
  and a download interrupted halfway is repaired by running it again.
- **A cancelled download leaves the files already written.** There is no
  rollback, and inventing one would mean deleting files in a folder the user
  chose. The log shows how far it got.
- An instance whose object cannot be parsed for layout components degrades to
  the chosen root with a `warn!` — plan 34's rule, inherited unchanged.

### 3.7 The setting — global, not per connection

```rust
// src/config/settings.rs — AppSettings
/// Folder layout used by the tree's "Download…" action. Independent of any
/// filesystem *connection*'s `store_layout`: a download target is picked ad
/// hoc and is usually not a saved connection at all.
#[serde(default)]
pub download_store_layout: StoreLayout,
/// Folder the download picker opens in — the last one downloaded to. Not
/// shown in the settings UI; purely the picker's starting point.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub download_dir: Option<PathBuf>,
```

`StoreLayout` ([`config/enums.rs:354`](../config/enums.rs#L354)) is reused as-is,
including `ALL` and `label()` — the download and the connection store are the
same question about the same folders, and answering it with a second enum would
be how the two drift.

`#[serde(default)]` resolves to `PatientStudySeries`, consistent with plan-34
§7.2 and with the ZIP export's hierarchy. A download is *more* likely than a
connection store to want the hierarchy: the destination is usually a fresh,
empty hand-off folder.

**Global rather than per connection** because the setting describes the
*destination*, and a download destination has no connection to hang off. Per
*source* connection would be stranger still: the layout of the folder you
download into has nothing to do with the PACS you pulled from.

---

## 4. UI

### 4.1 Tree context menu (all four levels)

```
Search…
Patient Overview
─────────────
Trans-Move…
Download…                 ← new
Create Zip file…
Anonymize…
```

Hover text: *"Copy this patient's files into a folder on disk. The folder
structure is set in Settings → General → Downloads."*

### 4.2 Settings → General

A third grid below the existing layout and logging grids
([`settings_dialog.rs:317`](../ui/settings_dialog.rs#L317)):

```
Downloads
  Store layout:  [ Patient / Study / Series folders   ▾ ]
```

built from `StoreLayout::ALL` / `label()`, following the `dirty`-flag pattern
every other control in that tab uses, with the same hover text as the connection
dialog's combo ([`connection_settings_dialog.rs:749`](../ui/connection_settings_dialog.rs#L749))
adapted to say *"used by the tree's Download… action."*

`download_dir` gets no control (§7.3).

### 4.3 Download dialog

```
┌─ Download ──────────────────────────────────────────┐
│ Source:  PACS-01 — Patient Doe^John                 │
│ Target:  /home/me/export            [Open folder]   │
│                                                     │
│ [CT] 3 – Thorax                                     │
│ ███████████████████░░░░░░░░░  142 / 210             │
│                                                     │
│ ┌ log ──────────────────────────────────────────┐   │
│ │ • [CT] 3 – Thorax                             │   │
│ │ …                                             │   │
│ └───────────────────────────────────────────────┘   │
│ 142 done, 0 errors                       [Cancel]   │
└─────────────────────────────────────────────────────┘
```

---

## 5. Code changes

| File | Change |
|---|---|
| `src/ui/tree_view.rs` | `TreeAction::Download` variant; one entry in each of the four `*_menu` fns |
| `src/app/tree_actions/download_actions.rs` | **new** — `handle_download`: spec + folder picker + start (~60 lines) |
| `src/app/tree_actions/mod.rs` | `mod download_actions;` + dispatch arm next to `CreateZip`/`Anonymize` ([`:1149`](../app/tree_actions/mod.rs#L1149)) |
| `src/app/trans_move.rs` | **new** `start_download` — ad-hoc `FileSystemConfig`, no `resolve_address` (~30 lines) |
| `src/ui/trans_move_dialog.rs` | `DialogMode` field, `open_for_download`, mode gates in `show`, fixed window id, read-only target row + Open folder |
| `src/config/settings.rs` | `download_store_layout`, `download_dir` |
| `src/ui/settings_dialog.rs` | Downloads grid in the General tab; buffer field + apply |
| `doc/context_menus.md` | **Download…** row in all four level tables + a paragraph in the notes |
| `doc/main_window.md` | the Downloads setting in the Settings → General table |

No change to: `DicomBackend`, `trans_move_worker.rs`, the filesystem backend, the
DB schema, the scan, the tree model.

Rough size: ~250 lines added, nothing moved.

---

## 6. Testing

### Unit (pure, machine-independent)

In `src/app/trans_move.rs`, against a small extracted helper
`download_target_config(dir, layout) -> FileSystemConfig` so the decision in §3.3
is testable without a GUI:

- The config carries the **Downloads** layout, not `StoreLayout::default()`, for
  each of the three variants.
- `query_on_connect` is `false`.
- An `AppSettings` deserialized from TOML *without* `download_store_layout`
  yields `PatientStudySeries` (the upgrade path for an existing settings file).

### Integration (temp dirs, no fixtures)

Following the pattern in [`delete_impl.rs:194`](../backend/filesystem/delete_impl.rs#L194)
and the synthetic-object helpers in
[`dicomhelper/deident/tests.rs:55`](../dicomhelper/deident/tests.rs#L55) — build
the source objects in memory, so nothing depends on a clinical file:

- Seed a source root with three synthetic instances across two series of one
  study; run a download into a second temp dir with `PatientStudySeries`;
  assert the expected `patient/study/series/<sop>.dcm` paths exist and the
  source root is byte-for-byte unchanged.
- The same with `Flat` → three files in the destination root, no subfolders.
- **Run it twice** → same file count, no duplicates (§3.6).
- Two series sharing a modality and description but differing by UID land in
  different folders — plan 34's collision rule, re-asserted through this path
  because this is now its most common entry point.
- An instance that fails to retrieve increments the error count and does not
  abort the remaining instances.

### Manual GUI checklist (per `.claude/skills/verify`)

1. Right-click a **Patient** in a *collapsed* tree → Download… → pick an empty
   folder. The whole patient arrives; `patient/study/series/` on disk.
   *(This is the lazy-expansion path of §1.2 — the one most likely to break.)*
2. Repeat at **Study**, **Series** and **Instance** level; each scope downloads
   exactly its subtree, and an instance-level download still creates the three
   layout folders.
3. Do (1) again from a **DIMSE** source and from a **DICOMweb** source — the
   menu entry is ungated, so all three backend kinds must work.
4. Settings → General → Downloads → **Flat**; download again into a fresh folder
   → loose files in the root.
5. Save the destination folder as a filesystem connection with layout **Flat**,
   then download into it with the Downloads setting on
   **Patient / Study / Series** → the files nest. *(The §3.3 regression: the
   saved connection must not win.)*
6. Cancel mid-download → the dialog stops, partial files remain, the log says how
   far it got. Re-run the same download → completes, no duplicates.
7. **Open folder** in the dialog opens the destination in the file manager.
8. Download from a **filesystem** connection into a new folder → the plan-34
   re-file case of §1.3: flat source, nested destination.
9. Confirm the destination folder never appears in the tree or the address bar,
   and `connections.toml` is untouched.

---

## 7. Decisions

### 7.1 Reuse the Send engine rather than the Zip/Anonymize scope fetch

**Decided: `run_direct_send`.** The other candidate was
`prepare_scope_fetch` ([`scope_open.rs:42`](../app/tree_actions/scope_open.rs#L42)),
which Zip and Anonymize share — it also walks a scope and retrieves it in
parallel. But it retrieves into a *temp* folder for a tab to post-process, and it
has no store side at all: a download built on it would fetch every file twice
(once to temp, once copied out) or grow a second store path next to the one
plan 34 already hardened. `run_direct_send` is retrieve→store by construction,
which is exactly the operation, and it brings phase ordering and the retry ladder
that the scope fetch does not have.

The trade is that Download gets no checkbox tree to refine the selection before
it runs, which Zip and Anonymize do have. That is the right side of the trade: a
download is a one-gesture action from a tree node the user already chose, and
refinement is what **Create Zip file…** is for.

### 7.2 The Downloads layout wins over a saved connection's

**Decided: the setting always wins** (§3.3). The alternative — honour the saved
connection's `store_layout` when the picked folder happens to be one — has a
real argument behind it: plan-34 §7.1 decided that the layout is a property of
*the folder*, and a folder does not stop being that folder because it was reached
through a picker.

It loses on predictability. The user configures "Downloads: Patient / Study /
Series", downloads to ten folders, and one of them silently nests differently
because it was saved as a connection months ago — with nothing in the download
dialog saying so. Plan-34's rule was about *stores into a connection*, where the
connection is the thing the user selected; here the folder is selected by path,
and the setting is the only thing the user configured for this action.

If the mixed case ever bites, the small follow-up is to show the effective layout
in the download dialog's target row, not to change which one applies.

### 7.3 No per-download layout override, and no visible download-folder setting

**Decided: neither.** A layout dropdown in the folder picker is not possible
(it is a native dialog), so an override would need the extra configuration step
that goal 2 exists to avoid. And a configurable *default download folder* invites
the question of whether the picker should then be skipped — a "download without
asking" mode that silently writes files somewhere, which is a different feature
with a different failure mode. `download_dir` is therefore remembered but not
configurable: it only decides where the picker opens, which is pure convenience
and cannot surprise anyone.

### 7.4 The destination is not indexed and does not become a connection

**Decided: no.** Auto-opening the destination as a filesystem connection would
scan it into `filesystem_cache.db`, add a browser tab and a history entry, and
make a throwaway export folder into persistent state — for a user who asked to
copy files out, not to browse them. The **Open folder** button (§3.5) covers the
"let me see it" case, and a user who does want to browse the result can open the
folder as a connection the ordinary way.

This is also what keeps the temporary backend honest: it is constructed to
receive `store_shard` calls and dropped when the worker ends, and nothing in the
download path reads the database (§3.3).
