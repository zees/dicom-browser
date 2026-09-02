# Plan 34 — Patient/Study/Series folders for filesystem storage

Status: **implemented** (2026-09-02). Closes
[#150](https://git.christofschadt.de/IHE-RO-Tooling/dicom-browser/issues/150)
(milestone 0.9.7).

> *Currently, files are stored in the root folder of a file-system connection.
> When reading, recursive folder structures are supported, but not for storing.
> Allow to use patient and/or patient/study/series level folders when saving data.*

Backend + config + one dialog field. No trait break: `DicomBackend` is untouched,
and only the filesystem backend's two `store_*` methods change. The DB schema,
the scan, and the tree are unaffected.

**This changes default behaviour.** The hierarchy becomes the default for every
filesystem connection, existing ones included — the flat root is treated as the
inconsistency it is (§1.2), not as a baseline to preserve. Alpha-phase decision,
confirmed 2026-09-02; see §7.2.

---

## 1. Problem

### 1.1 Storing is flat, reading is recursive

The filesystem backend writes every instance directly into the connection root:

| Method | Destination today |
|---|---|
| `store_instance_object` ([`backend_impl.rs:447`](../backend/filesystem/backend_impl.rs#L447)) | `root_path.join("<sop-uid>.dcm")` |
| `store_instance` ([`backend_impl.rs:415`](../backend/filesystem/backend_impl.rs#L415)) | `root_path.join("<sop-uid>.dcm")`, falling back to the source file name |

`store_shard` is not overridden, so the default in
[`backend/mod.rs:396`](../backend/mod.rs#L396) fans out to `store_instance_object`
one instance at a time — the whole send path funnels through those two functions
and nothing else writes into a filesystem connection.

Reading, by contrast, is fully recursive: `scan_and_sync`
([`scan.rs:109`](../backend/filesystem/scan.rs#L109)) walks the root with
`WalkDir` ([`scan.rs:127`](../backend/filesystem/scan.rs#L127)) and stores the
**full path per instance**, and `root_scope_params`
([`db/common.rs:84`](../backend/filesystem/db/common.rs#L84)) already scopes
queries with a `root/%` prefix match. So a folder hierarchy under the root costs
the reader nothing — it is supported today and simply never produced.

The result is a root folder that accumulates a flat pile of
`1.2.840.113619.….dcm` files from every patient ever sent there. It is
unnavigable outside the browser, unusable as a hand-off folder, and it makes the
one thing a folder connection is good for — being *just files* — worse than the
archive it copied from.

### 1.2 The convention already exists — in the ZIP export

`create_zip_tab::collect_entries`
([`create_zip_tab.rs:617`](../ui/create_zip_tab.rs#L617)) already builds exactly
the hierarchy this issue asks for, for the archive it writes:

```
<patient_id>_<patient_name>/<study_date>_<study_desc>/<modality>_<series_desc>/<sop_uid>.dcm
```

with each component passed through `sanitize`
([`create_zip_tab.rs:216`](../ui/create_zip_tab.rs#L216)) — illegal characters
→ `_`, trailing dots/whitespace trimmed, empty → `_` — and `sanitize_or`
([`create_zip_tab.rs:237`](../ui/create_zip_tab.rs#L237)), which falls back to
the UID when the label carries no alphanumeric content.

**This plan does not invent a naming scheme. It promotes that one** and makes the
filesystem store use it, so a folder written by "Send → folder" and a folder
unzipped from "Create ZIP" look the same.

Which reframes the issue: with the ZIP export already writing the hierarchy and
the scanner already reading it, the flat store is not a missing feature so much
as **the one place that disagrees with the rest of the app**. Two exports of the
same patient — one zipped, one sent to a folder — have no business producing
different layouts. That is why the fix is a corrected default (§7.2) rather than
an opt-in.

### 1.3 Why folder names cannot break the browser

Worth stating up front, because it bounds the whole risk surface: the index is
built by parsing each file's *contents* (`parse_dicom_file`, → `InstanceRecord`),
never by interpreting its path. A folder name is therefore **cosmetic**. A
sanitization collision (two patients whose IDs differ only in an illegal
character), a truncated component, or a mixed flat/nested root all produce the
same, correct tree. The only cost of a bad name is a confusing folder on disk.

---

## 2. Goals

1. A filesystem connection can store into `patient/`, or into
   `patient/study/series/`, or stay flat.
2. The layout matches the ZIP export's, from one shared implementation.
3. The hierarchy is the **default**, for new and existing connections alike;
   `Flat` stays available for a drop folder that genuinely wants it.
4. Files already stored flat under a root stay browsable, retrievable and
   deletable — one root may hold both layouts.
5. A store never *fails* because of the layout — an unparseable object, an
   over-long path, or an un-creatable directory degrades to the flat root with a
   `warn!`, per the parse-leniently convention.
6. No DB, scan, query, or tree change.

Non-goals: reorganizing files already on disk (no migration or "re-file"
command — a candidate follow-up, §7.2); per-study or per-series overrides;
user-editable path templates.

---

## 3. Design

### 3.1 The setting — `StoreLayout`, per connection

```rust
// src/config/enums.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreLayout {
    /// All files directly in the connection root (the pre-0.9.7 behaviour).
    Flat,
    /// One folder per patient.
    Patient,
    /// patient / study / series — matches the ZIP export.
    #[default]
    PatientStudySeries,
}
```

added to `FileSystemConfig` ([`connections.rs:144`](../config/connections.rs#L144)):

```rust
#[serde(default)]
pub store_layout: StoreLayout,
```

**Per connection, not global**, because a layout is a property of the folder: a
hand-off folder wants the hierarchy, a scratch drop folder may not, and mixing
two conventions inside one root is the outcome nobody wants. It also matches how
`query_on_connect` is already scoped, and it is where the setting was asked for.

**Upgrade behaviour.** `#[serde(default)]` resolves a missing field to
`PatientStudySeries`, so an existing `connections.toml` entry switches to the
hierarchy on first run after the update — deliberately, per §7.2. Nothing on
disk is touched: files already stored flat stay exactly where they are and stay
indexed (§3.4), and only *new* writes go into folders. A root that has seen both
is a supported state, not a broken one. The field is written back on the next
settings save, so the value becomes explicit in the file.

**Ad-hoc targets get the same default.** The Send dialog accepts a typed folder
path, which `resolve_address` ([`trans_move.rs:258`](../app/trans_move.rs#L258))
turns into `FileSystemConfig::new(addr)` via
[`address.rs:104`](../backend/address.rs#L104) when no saved connection matches.
With the hierarchy as the default, a quick unsaved send lands in the same shape
as a configured one — which is the consistency §1.2 is after. Configuring a
different layout means saving the folder as a connection (§7.1).

`FilesystemBackend` carries the value alongside `root_path`
([`scan.rs:55`](../backend/filesystem/scan.rs#L55)); `FilesystemBackend::new`
already receives the whole `FileSystemConfig`, so nothing else in the
construction path changes.

### 3.2 The path builder — `dicomhelper::store_layout`

A new module, `src/dicomhelper/store_layout.rs`, holding the sanitizers
**moved** out of `create_zip_tab.rs` plus one pure function:

```rust
pub struct PathParts<'a> {
    pub patient_id: &'a str,
    pub patient_name: &'a str,
    pub study_date: &'a str,
    pub study_description: &'a str,
    pub study_uid: &'a str,
    pub modality: &'a str,
    pub series_description: &'a str,
    pub series_uid: &'a str,
}

pub fn sanitize(s: &str) -> String;
pub fn sanitize_or(label: &str, fallback: &str) -> String;

/// Folder components for `layout` — empty for `Flat`. No file name.
pub fn relative_dirs(layout: StoreLayout, parts: &PathParts<'_>) -> Vec<String>;
```

`dicomhelper/` is the right home: it is the existing shared DICOM-utility layer,
and both `backend::filesystem` and `ui::create_zip_tab` need this without either
depending on the other. `create_zip_tab` then builds its archive paths from
`relative_dirs`, which is what keeps the two conventions from drifting — the
present duplication is exactly what let them disagree in the first place.

Component rules (the ZIP rules, plus one addition):

| Level | Label | Identity | Fallback |
|---|---|---|---|
| Patient | `<PatientID>_<PatientName>` | `PatientID` | `patient` |
| Study | `<StudyDate>_<StudyDescription>` | `StudyInstanceUID` | the UID |
| Series | `<Modality>_<SeriesDescription>` | `SeriesInstanceUID` | the UID |

ID-before-name at the patient level is the ZIP export's order and stays that way
(§7.3): it sorts and de-duplicates correctly in a folder listing, which matters
more there than readability.

**A label does not identify anything.** Two studies of one patient can share a
date and description, and two series a modality and description — rare, but it
happens, and the ZIP export has always merged them into one folder. No file is
lost (names are SOP UIDs, and the index is parsed from file *contents*), but the
folder tree then misrepresents the data.

The fix has to be a **pure function of the one instance being written**:
`store_instance_object` sees a single object, and `store_shard` can fan out
across threads, so "look at what is already there and pick the next free suffix"
would be both racy and unstable across runs. So:

> Each component ends with a short digest of the identity that level is keyed
> by — **unless the sanitized label already contains that identity verbatim.**

The exception is what keeps the common case clean, and it falls out of the same
rule in three places: a patient folder normally carries `PatientID` literally, so
it gets no digest; a study or series with no usable label *is* named after its
UID, so it gets none either; and a `PatientID` that sanitization or the length
cap mangled (`PAT/01` and `PAT_01` both → `PAT_01`) does get one, closing the
same hole at that level.

The digest is 8 hex characters of **FNV-1a**, hand-rolled: `std`'s
`DefaultHasher` explicitly does not promise a stable value across Rust releases,
and a folder name must not move when the toolchain does. Distinct UIDs therefore
give distinct folders, and a re-send of the same instance lands on the folder it
is already in.

**New: each component is truncated to 64 characters** (on a char boundary, then
re-trimmed for trailing dots and spaces). Series descriptions run long, and three
untruncated components plus a 64-character SOP UID plus the root overrun
Windows' 260-character `MAX_PATH` on a realistically deep root. The cap is
applied inside `relative_dirs`, so the ZIP export gets it too — a strict
improvement there as well.

### 3.3 Writing — `backend_impl.rs`

Both store methods gain the same three steps between "compute file name" and
"write":

```rust
let dirs = relative_dirs(self.store_layout, &parts);
let dest_dir = dirs.iter().fold(self.root_path.clone(), |p, c| p.join(c));
```

then, before use:

1. **Length guard.** If `dest_dir.join(&dest_name)` exceeds the platform limit
   (260 on Windows, 4096 elsewhere — a `const` in the new module), `warn!` and
   fall back to `self.root_path`.
2. **`create_dir_all(&dest_dir)`.** On failure, `warn!` and fall back to
   `self.root_path`. A store must not fail because a folder could not be made.
3. Write as today.

`store_instance_object` reads `PathParts` straight from the `DefaultDicomObject`
it was handed — no extra I/O, one `element` lookup per component, using the local
`prim_str` helper pattern.

`store_instance` already opens the file to read its SOP UID
([`backend_impl.rs:417`](../backend/filesystem/backend_impl.rs#L417)) and already
tolerates that open failing. That same `Option<DefaultDicomObject>` now also
yields the `PathParts`; when the open fails, the existing file-name fallback
applies **and** the layout degrades to `Flat` — same rule, one branch.

### 3.4 Nothing to do on the read side

No change to `scan_and_sync`, the schema, `load_all_for_root`,
`paths_for_series_in_root`, `file_path_for_sop_in_root`, or the tree. Stored
files are picked up by the next scan through the ordinary mtime diff, exactly as
flat ones are — which is also how the tree refreshes after a send today.

This is what makes the default change in §3.1 cheap: a root holding both flat
and nested files indexes correctly, because every row is keyed by its own full
path. Flat files written before the update keep working — same tree, same
retrieval, same delete — and no migration is required.

### 3.5 Pruning empty folders on delete

With a hierarchy, deleting a whole series leaves `patient/study/series/` behind
as empty directories. They are invisible to `WalkDir`'s file filter, so the index
is unaffected — but they accumulate.

After `delete_instances` ([`delete_impl.rs:132`](../backend/filesystem/delete_impl.rs#L132))
has trashed its files, walk each deleted file's ancestors upward, removing each
directory that is now empty, and **stop at `root_path`** — the root itself is
never removed, and neither is any directory outside it. `std::fs::remove_dir`
fails on a non-empty directory, which makes the loop self-terminating and safe
against a concurrent write. Failures are logged at `debug!` and ignored.

This is deliberately a plain `remove_dir`, not `trash::delete`: an empty
directory the app itself created is not user data worth putting in the recycle
bin.

### 3.6 Relation to plan-33 (anonymizer)

Not a question, a consequence worth recording. Plan 33's write-back goes through
`store_instance_object` ([plan-33 §9.3](plan-33-dicom-anonymizer.md)), so it
inherits this layout for free — an anonymized patient lands in its own folder
named after the *replacement* identity, which is the desired behaviour and needs
no code on that side.

Two things to re-check when the branches meet: plan 33's "replace the originals"
mode writes new UIDs, so with a hierarchy the new files land in a *new* folder
rather than beside the originals, and it is the originals' folders the user then
removes; and `UidMode::Retain` writes back to the same file name, which under a
hierarchy is also the same folder — so the mutual exclusion plan 33 already
specifies between write-back and retained UIDs is unaffected by this change.

---

## 4. UI

One control in the connection settings dialog, next to "Query on connect"
([`connection_settings_dialog.rs:643`](../ui/connection_settings_dialog.rs#L643)),
rendered only for `ConnectionKind::FileSystem` — the same `if self.buffer.kind ==`
guard the FHIR webhook field already uses:

```
Store layout:  [ Patient / Study / Series folders   ▾ ]   ← default
               Patient folder
               Flat (all files in root)
```

with a hover text naming the pattern
`<patient>/<study>/<series>/<sop-uid>.dcm`, and a note that it applies to newly
stored files only — existing files are left where they are.

The dialog's connection buffer gains `store_layout: StoreLayout`, wired through
the three existing spots (`from_connection` ~L164, `to_connection` ~L237, and the
save path ~L878).

The Send dialog is **not** changed (§7.1).

---

## 5. Code changes

| File | Change |
|---|---|
| `src/dicomhelper/store_layout.rs` | **new** — `PathParts`, `sanitize`, `sanitize_or`, `relative_dirs`, length const |
| `src/dicomhelper/mod.rs` | `pub mod store_layout;` |
| `src/config/enums.rs` | **new** `StoreLayout` enum, `#[default]` = `PatientStudySeries` |
| `src/config/connections.rs` | `FileSystemConfig.store_layout`, `#[serde(default)]`; set in `new()` |
| `src/backend/filesystem/scan.rs` | `FilesystemBackend.store_layout` field; read it in `new()` |
| `src/backend/filesystem/backend_impl.rs` | layout + `create_dir_all` + length guard in both `store_*` methods |
| `src/backend/filesystem/delete_impl.rs` | prune empty ancestor dirs after delete |
| `src/ui/connection_settings_dialog.rs` | buffer field + combo box (FS only) |
| `src/ui/create_zip_tab.rs` | drop local `sanitize`/`sanitize_or`; build paths via `relative_dirs` |
| `doc/main_window.md` | document the setting and the changed default |

Rough size: ~250 lines added, ~30 moved out of `create_zip_tab.rs`.

---

## 6. Testing

Unit tests in `store_layout.rs` (pure, machine-independent — no fixtures):

- `StoreLayout::default()` is `PatientStudySeries` — the default is load-bearing
  now, so it gets its own assertion.
- A `FileSystemConfig` deserialized from TOML *without* `store_layout` yields
  `PatientStudySeries` (the upgrade path from an existing `connections.toml`).
- `Flat` → no components; `Patient` → one; `PatientStudySeries` → three.
- Illegal characters (`\ / : * ? " < > |`, controls) → `_`.
- Trailing dot and trailing space trimmed (Windows).
- Empty and separator-only labels → the UID fallback; empty patient → `patient`.
- **Same label, different UID → different folder** (two studies sharing a date
  and description; two series sharing a modality and description). The
  regression test for the collision this fixes.
- Same UID → same folder on every call, so a re-send lands where the data
  already is.
- The UID-fallback name carries no digest (the UID already identifies it).
- A `PatientID` mangled by sanitizing (`PAT/01` vs `PAT_01`) gets a digest; an
  intact one keeps its clean name.
- A 200-character series description → truncated to 64, no trailing dot, no
  broken UTF-8 (test with a multi-byte description).
- The ZIP export's existing expectations still hold after the swap.

In `backend_impl.rs`, against a temp-dir root (the pattern `delete_impl.rs`'s
tests already use, [`delete_impl.rs:194`](../backend/filesystem/delete_impl.rs#L194)):

- `store_instance_object` with `PatientStudySeries` lands at the expected
  relative path, and a following `scan_and_sync` indexes it with the right
  patient/study/series.
- Two same-labelled studies (and series) that differ only by UID land in
  **different** folders, while staying under the one patient folder.
- The same object stored twice overwrites in place — no duplicate row.
- **Mixed root:** seed a root with flat files, store one instance under the
  hierarchy, scan → both are indexed and both resolve to the right series. This
  is the upgrade scenario, so it is the test that matters most.
- Delete removes the file *and* its now-empty ancestors, but not the root.

Manual GUI check (per `.claude/skills/verify`):

1. **Upgrade path first:** open an *existing* folder connection that already
   holds flat files, send a patient to it, confirm the old files still browse and
   retrieve while the new ones appear under `patient/study/series/`.
2. New folder connection → layout defaults to `Patient / Study / Series` in the
   dialog without being set.
3. Send a patient → folders appear as expected on disk; reconnect → tree shows
   one patient with the correct studies and series.
4. Switch that connection to `Flat`, send again → new files land in the root, the
   already-nested ones still browse.
5. Delete a series in the tree → files gone, empty folders gone, root intact.
6. ZIP export of the same patient → identical folder names to the sent copy.

---

## 7. Decisions

Resolved 2026-09-02; recorded with the reasoning because each one is a trade
that could reasonably have gone the other way.

### 7.1 The layout lives in the connection settings — not in the Send dialog

**Decided: connection settings, filesystem connections only.** The dialog's
target is a free-text address, so a per-transfer layout would apply to a folder
that may already have a configured one — two sources of truth for the same
folder, which is how a root ends up half-nested. Saving the folder as a
connection is the existing way to configure it. If the ad-hoc case proves common,
the smaller follow-up is to show the *effective* layout read-only in the dialog
once the target classifies as `AddressKind::FileSystem`.

### 7.2 The default is `PatientStudySeries`, including for existing connections

**Decided: not `Flat`.** The project is in alpha, so a default change is
acceptable, and the flat store reads as a bug rather than a baseline worth
preserving: the ZIP export already writes this hierarchy and the scanner already
reads it, so the store was the odd one out (§1.2).

This is safe to do without a migration because the index is keyed by full path
and the scan is recursive (§3.4) — existing flat files keep working untouched,
and only new writes change shape. The cost is that a long-lived root ends up
mixed, which is cosmetic; if that becomes annoying, a "re-file existing files
into folders" command is the follow-up, and it is deliberately out of scope here
so that this change stays reversible by flipping one dropdown.

`Flat` remains available for a drop folder where a flat pile is the point.

### 7.3 Patient folder name — `<PatientID>_<PatientName>`

**Decided: as the ZIP export does it.** ID-first sorts and de-duplicates
correctly, which matters more in a folder listing than readability. Both sides
now read from `relative_dirs`, so changing this later changes both at once —
which is the point of the shared module.
