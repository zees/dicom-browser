# Plan 83 — Custom query editor

Status: **phases 1–6 implemented; the plan is complete for now.** Phases 7
(negotiation and command options) and 8 (filesystem backend) are out of scope for
now (§9, §10): they stay described below for a later plan or revision.

### Implementation notes (phases 1–2)

- `dicomhelper::qr_keys` (`tables`, `template`, `matching`, `lint`). Where the code
  differs from §3: `lint(&LintContext, obj)` takes a context (model, level hint and the
  phase-7 `relational` / `combined_datetime` flags) in place of `(model, level_hint)`.
  `template(model, level, kind, charset)` takes the SpecificCharacterSet value, so the
  template stays free of config. Ethnic Group is left out of the tables because it is
  retired in the dictionary. A TM range whose end is earlier than its start is not
  flagged, because it reads as spanning midnight.
- The DIMSE backend now builds its STUDY/SERIES/IMAGE identifiers from the
  "App default" template (`app_identifier`, `qr_keys::APP_DEFAULT_KEYS`), so the
  template is what the app sends. Two tests cover this: the filled-templates lint test
  and `instance_identifiers_lint_clean_for_every_modality`.
- `FindEvent` has two more terminal variants than §4: `Rejected` (association or
  presentation context refused) and `Aborted { by_peer }`. `Response` has
  `decode_error`, and `Done` has `after_cancel`. `RawFindRequest` has no
  `ext_negotiation` (phase 7, out of scope for now).
- `dimse/cfind.rs`: `cfind_exchange` is the core, and `OnCancel::Abort` (the app's own
  queries) / `OnCancel::CCancel { grace }` (raw queries, 5 s) decide what a stop does.
  Behaviour change in the app's own queries: a non-pending *warning* status now ends
  the query, as the standard says. Before, the receive loop kept waiting after one.

### Implementation notes (phase 3)

- View: `ui/query_tab/` (`mod.rs` holds the state, header and run intake; `editor.rs`
  the key rows, *Add key* and the range window; `results.rs` the table, detail pane and
  response diff). App: `app/query_worker.rs` (open, connection list, run).
  `TabContent::Query`, `TabAction::Query`. Entry points: *Tools → New Query…*, a
  browser tab's context menu *New query…*, and the address bar's ⋯ button.
- Where the code differs from §5.2: there is no `TaskResult::QueryEvent` and no run
  generation. The tab owns the receiver and the `QueryCancel`, as the extract tab
  does. When the tab closes, or a new run replaces the old one, the receiver is
  dropped. The worker's next send then fails and it cancels the query, so the TabId
  invariant holds without a round trip. Events go one per message: the tab drains
  everything that has arrived each frame, and batching in the worker would only delay
  a slow trickle.
- Key editing reuses `dicom_edit` (`apply`/`EditOp`, `parse_value`, `charset_error`),
  the layer under the plan-55 viewer, not the viewer itself: that is tied to a file,
  save, review and conflicts. A value that cannot be encoded is shown in red and is not
  applied (D3's only hard error). *Add key* ranks the level's keys first, then control
  keys, then other levels, then the dictionary (`global_lookup`). A typed tag gets any
  VR.
- The result detail renders `dicom_file::build_tree`, the attribute viewer's own rows.
  The response diff is `qr_keys::value_matches`. Rows are capped at `MAX_ROWS` (5000,
  a constant, not yet a setting), and responses past that are still counted.
- Ranges: `qr_keys::DatePreset` is resolved only in what is sent. Phase 5 stores the
  preset. The date-time pair is one control that spells out the independent matching
  (combined matching would come with phase 7, out of scope for now).
- From phase 7: the Priority picker. The backend already sent the priority. It is
  the only part of phase 7 that was built.
- Filesystem connections answer "raw queries are not supported" (phase 8 is out of
  scope for now).

### Implementation notes (phase 4)

- Translation: `qr_keys::qido_query(model, level_hint, identifier, &QidoOptions)` →
  `QidoQuery { resource, params, notes }`, `target()` percent-encodes it, keeping
  `* , ^ :` readable. Pure and unit-tested. The level is the identifier's
  QueryRetrieveLevel; the tab's level is used only when the identifier has none (with
  a note). PATIENT, or a level value QIDO-RS does not know, is `Err` and *Run* is
  disabled. Where the code differs from §6: Patient Root is not refused. QIDO-RS has
  no models, so the keys go out as they are, with a note. A UID list is sent
  comma-separated. Parameters use keywords (`ggggeeee` for unnamed tags), including in
  dotted sequence paths. Sequence keys with a value become dotted *matching*
  parameters, not only `includefield`.
- `RawFindRequest.qido_target`: the request relative to the base URL. The tab always
  sends it (generated or typed); without it the backend translates with default
  options. `backend/dicomweb/raw_query.rs` refuses an absolute URL to any other host
  (the connection's credentials stay with it), as `FindEvent::Rejected`.
- New terminal event `FindEvent::HttpDone { status, request, warnings, message }`.
  An HTTP error status is a result, not `Err`, with the body excerpt as `message`. A
  200 whose body is not a JSON array gets `message` too. Each answer object is a
  `Response` carrying the HTTP status (decoded by `json_instance::query_answer_object`,
  the same smoothing as retrieved metadata). Stop: HTTP has no cancel, so a stop
  before sending or before the body is read ends in `Aborted`. A body already being
  read is waited for.
- Tab: `ConnectionChoice.web`. The QIDO strip (`ui/query_tab/qido.rs`) shows
  `limit`/`offset`/`fuzzymatching`/`includefield=all`, the request as an editable
  line, and the translation's notes. Edited text is *detached* until *Reset*. A
  detached run is not compared with the identifier (`Results::start(.., compare =
  false)`), and its returned-but-not-requested keys show at once.
- Logging: `info` has the resource path and parameter *names*; the full URL is at
  `debug`.

### Implementation notes (phase 5)

- Document: `qr_keys::document`, with `StoredQuery`, `parse_query` and `to_json`. The
  wire form follows §7.1, minus `negotiation`, which phase 7 would add; unknown fields are
  ignored, so it can be added without a version bump. `fingerprint()` (the document
  without name, description and times) drives the dirty marker.
  - The identifier codec is our own, not `dicom_json`: DS/IS are written as strings
    so a malformed number survives, empty values are `null`, binary is
    `InlineBinary`, and a PN value goes whole into `Alphabetic`.
  - Loading is per element: a bad tag, VR or value is left out with a warning.
  - A file with no `format` whose keys are all tags loads as a bare DICOM JSON
    identifier (Study Root).
- Where the code differs from §7.1: element order is tag order, because
  `InMemDicomObject` is sorted. A save writes the identifier with the presets
  resolved for today, as the plan's fallback; the editor's own copy and the
  fingerprint keep the unresolved one.
- Exchange: `qr_keys::exchange`.
  - `findscu_command(target, model, identifier)` builds `-S`/`-P`, `-aet`/`-aec`,
    host and port from the DIMSE address, and one `-k '(gggg,eeee)=v'` per leaf;
    sequences use dcmtk's `(gggg,eeee)[n].(gggg,eeee)` paths. TLS adds
    `+tls KEY.pem CERT.pem` placeholders.
  - `identifier_file` writes Explicit VR LE with the FIND SOP class in the meta.
- Library: `app/query_library.rs`, `config_dir()/queries/<slug>.json`, written
  through a temporary `.json.part` file. Small local files are read and written on
  the UI thread, as settings are. An unreadable file is still listed, so it can be
  deleted.
- Tab:
  - `ui/query_tab/store.rs` adds the toolbar: *Load ▾* (library with a filter;
    right-click for *Open in new tab* / *Delete…*; *Open file…* for `.json` or a
    `.dcm` identifier), *Save* (Ctrl+S), *Save as…* (name and description, always a
    new library entry), *Save to file…*, *History ▾* and *Export ▾* (copy as
    `findscu`, copy identifier as DICOM JSON, identifier as `.dcm`, results as CSV,
    results as a folder of `.dcm`).
  - The tab does no I/O; `QueryTabRequest` grew variants that
    `app::query_worker::handle_query_request` serves.
  - A loaded query is taken over exactly, with every key counted as template, so a
    level change asks before re-templating.
  - Dirty marker `•` in the title. Closing a dirty tab (✕, *close others*, quitting
    the app) and loading over it ask first. A never-saved query is scratch: never
    dirty, never asks.
- History: per tab, in memory only (30 runs). It holds patient data, so it never
  touches disk (§7.5, the private option). An entry restores into the editor.
- Not done (follow-ups): a library manager window (rename = *Save as* + delete,
  multi-select import/export = copy files in the folder), recent files in *Load ▾*,
  and *Queries ▸* in the browser tab's context menu (it would have to scan the
  library while the menu draws).

### Implementation notes (phase 6)

- Results remember where the run went (`Results::set_origin(browser_id, level)`), so
  retargeting the connection picker afterwards does not send them elsewhere. The
  level is the identifier's QueryRetrieveLevel. A hand-typed QIDO-RS request has
  none: it is unknown, and the STUDY-only actions are not offered.
- STUDY results: *Replace its tree* / *Add to its tree*
  (`app/query_browser.rs::load_query_results_into_browser`). Rows go through
  `backend::dimse::patients_from_study_rows`, the browser's own `patient_with_study`,
  grouped by patient ID and with duplicate studies dropped. Rows without a Study
  Instance UID are skipped and counted in the message.
  - Replace empties the tree, bumps the query generation (old in-flight loads are
    dropped) and merges with `tree_update::merge_patients`, which sorts. Add only
    merges.
  - Both clear `snapshot_key` (D6): the tree is a filtered view, and nothing
    is written to the archive cache until the next unfiltered query (⟳).
  - Refused while the tab is still loading its own tree.
- *Reveal in tree* (detail pane button, or double-click a row) for any row whose
  study is a single UID, from the row or from the query. Series and instance UIDs
  are used only at their levels.
  - It drives the existing `PendingNavigation`, which loads series and instances on
    the way and now centres the selection at study and series level too.
  - Where the code differs from §8: a study the tree does not hold is not *offered*
    for loading, it is looked up at once. A STUDY-level raw find by UID
    (`TaskResult::QueryStudyFetched`, dropped if the tree was replaced meanwhile)
    is merged in, then the reveal continues. A SERIES row in Study Root carries no
    patient keys, so "load its patient" had nothing to go on.

Today the only way to query an archive is the address-bar search: its text becomes
`*text*` in Patient Name (`app/navigation.rs::query_tab_from_backend`), sent in a fixed
STUDY-level Study Root identifier (`backend/dimse/mod.rs::query_studies_impl`,
`backend/dicomweb/qido.rs::query_studies_impl`). `StudyQuery` has fields for date range,
modality, accession and description, but no UI sets them.

This plan adds a **query editor**: the user picks an information model and a level, gets
the minimum identifier for it, then edits it freely. Keys can be changed, added and
removed, including keys that make the query **wrong on purpose**. Dates and times can be
given as ranges. Results come back as raw identifiers with their DIMSE status, not only
as a tree.

| Phase | Delivers | Depends on |
|---|---|---|
| 1 | Key tables (PS3.4 C.6) and the identifier builder/linter, no UI | — |
| 2 | `DicomBackend::raw_find`: DIMSE, all decorators, per-response status | — |
| 3 | Query tab: model/level, template, key editor, date/time range editor, result table | 1, 2 |
| 4 | DICOMweb (QIDO-RS) translation, with a raw query-string override | 2, 3 |
| 5 | Store/load queries (library + files), history, import/export (`.dcm`, `findscu` command line) | 1, 3 |
| 6 | Load results into a browser tab / reveal in tree | 3 |
| 7 | *Out of scope for now.* Extended negotiation and command-level options (priority, SOP class) | 2, 3 |
| 8 | *Out of scope for now.* Optional: filesystem backend matcher over the local index | 2 |

---

## 1. Current state

- **Levels**: STUDY (top-level), SERIES (by study UID) and IMAGE (by study + series UID).
  All Study Root. Nothing queries at PATIENT level, and nothing uses Patient Root, except
  a plan-46 probe.
- **Identifiers** are built inline in each backend. A `SpecificCharacterSet` is added
  automatically (`cfind_charset_element`).
- **Responses**: `do_cfind_stream_cancellable` (`dimse/cfind.rs`) treats `FF00` and `FF01`
  the same way and drops the status. On failure it returns a `BackendError` string with
  the error comment and the offending element (`pdu::dimse_failure`). A raw query needs
  the status of every response.
- **Answers** are mapped into `Patient/Study/Series/Instance`. Everything returned lands
  in `attributes` (`dimse/attr.rs::collect_attributes`), flattened to strings. Sequences
  lose their structure.
- **Decorators**: `RecordingBackend` and `CachingBackend` wrap every backend and delegate
  each trait method explicitly.
- **Reusable UI**: the plan-55 attribute editor (`ui/attribute_editor/edit/`) and
  `AttributeLookupDialog` in picker mode (`ui/attribute_lookup_dialog.rs`).
- **Plan-68** (proposed) adds per-connection *persistent* extra return keys. This plan is
  the ad-hoc, single-query counterpart. The two share the key tables (§3) and the
  "deeper-level tag" warning.

---

## 2. Decisions

**D1. A tool tab, not a modal dialog.** Result tables are large. Users compare queries.
A modal would lose the results when it closes. The tab works like `delete_tab` /
`extract_data_tab`: `TabContent::Query`, created via `push_tab`. It is opened from the
browser tab's menu ("New query…") and from the address bar (a ⋯ button next to search).
The tab takes the address-bar search text as its initial Patient Name value.

**D2. The tab names its connection by `BrowserTab::id`.** On *Run* it resolves the id,
clones the `Arc<dyn DicomBackend>`, and hands that to the worker. If the browser tab is
gone, *Run* is disabled and shows "connection closed". The query and the earlier results
are kept. A connection picker lets the user retarget the tab to another open browser tab.

**D3. The editor sends what the user built, and nothing else.** This is the plan-55
premise again: violations are **lint warnings, never errors**. The only hard errors are
values that cannot be *encoded* (for example, non-numeric text in a `US`). The
automatic `SpecificCharacterSet` becomes a visible key that the template inserts. The
user can edit or delete it; the backend does not re-add it.

**D4. Templates give the minimum, not the app's choices.** Choosing model + level offers:
- **Minimal**: `QueryRetrieveLevel`, the unique keys of every level above (empty
  placeholders the user must fill), and the level's own unique key as universal match.
- **Required keys**: Minimal + every key of type **R** at that level (PS3.4 C.6.1/C.6.2).
- **App default**: exactly what the browser sends today for that level, so a user can
  reproduce and then mutate a normal query.
- **Saved…**: any stored query (phase 5), used as a starting point.

Changing the level after editing asks first, then re-applies the template. Keys the user
added stay in the editor, marked "not in template".

**D5. A raw result first, the tree second.** Each response is a row: index, status
(`FF00`/`FF01`/final), and the identifier as a `DefaultDicomObject`-like tree.
Sequences are kept. Mapping results into the browser tree is an explicit action
(phase 6), never automatic. Raw results can be anything: missing UIDs, wrong level,
keys from other levels.

**D6. A custom query never touches the archive tree cache.** It is a filtered query by
construction. Results loaded into a browser tab (phase 6) go in as a *filtered* load
(`unfiltered = false`), so no snapshot is written.

**D7. DIMSE has full fidelity. DICOMweb gets a translation. FHIR is out of scope.**
QIDO-RS cannot express everything a C-FIND identifier can, and the reverse is also
true (`limit`, `offset`, `fuzzymatching`). The DICOMweb path shows the generated URL
and lets the user edit the query string directly. That is DICOMweb's equivalent of a
malformed identifier.

---

## 3. Phase 1 — Key tables and the identifier model (`dicomhelper::qr_keys`)

DICOM-level data, so it lives in `dicomhelper` (no egui), unit-tested.

- `enum InfoModel { PatientRoot, StudyRoot }`. Patient/Study Only is retired; leave it
  out. Modality Worklist and UPS are listed in §11 as follow-ups.
- `enum QrLevel { Patient, Study, Series, Image }`. `QrLevel::valid_in(model)`: Study
  Root has no PATIENT level. Patient-level keys go into the STUDY identifier, as they do
  today.
- `static KEYS: &[QrKey]`: `{ tag, level, kind: Unique | Required | Optional, models }`.
  These come from the PS3.4 C.6.1.1.x / C.6.2.1.x tables, transcribed by hand with a
  comment naming the table. Tags use `tags::*` constants. VRs come from the dictionary,
  not from the table.
- `fn template(model, level, kind: TemplateKind) -> InMemDicomObject`.
- `fn lint(model, level_hint, obj) -> Vec<Lint>`. Non-blocking warnings, each naming the
  element:
  - `QueryRetrieveLevel` missing, multi-valued, or not one of the four values;
  - a parent level's unique key missing, empty, or using wildcards/ranges/lists (only
    single-value or UID-list matching is allowed there in a hierarchical query);
  - a key from a level *below* the query level (needs relational negotiation, §9);
  - a key not in the level's table (optional at best: the SCP may ignore it);
  - a matching form the VR does not allow: a range on a non-DA/TM/DT key, wildcards in
    `UI`/`DA`/`TM`/`DT`, a UID list outside a UID key;
  - a malformed range (`20240231`, from > to, two dashes);
  - a value too long for its VR, or with the wrong character repertoire;
  - a Date range and a Time range both set without combined date-time negotiation (§5.3).
- `MatchKind` classifier for a value: universal / single / wildcard / range / UID list /
  empty-value (`""`) / sequence. The editor shows it per row, so the user can see how the
  SCP *should* read each key.

### Tests
Template contents per model × level × kind. Each lint fires on a minimal example, and
none fires on each "App default" template (that is also the regression test that today's
queries are clean). `MatchKind` covers every form.

---

## 4. Phase 2 — `raw_find` on the backend

```rust
pub struct RawFindRequest {
    pub model: InfoModel,           // picks the Affected SOP Class
    pub sop_class_override: Option<String>, // phase 7: send any UID
    pub priority: u16,              // phase 7; default 0 (MEDIUM)
    pub identifier: InMemDicomObject,
    pub ext_negotiation: Option<Vec<u8>>,   // phase 7
}

pub enum FindEvent {
    Response { status: u16, identifier: Option<InMemDicomObject>, elapsed: Duration },
    Done { status: u16, error_comment: String, offending: Vec<Tag>, elapsed: Duration },
}

fn raw_find(&self, req: &RawFindRequest, cancel: &QueryCancel,
            on_event: &mut dyn FnMut(FindEvent)) -> Result<(), BackendError>
```

- Default: `Err("raw queries are not supported by this connection")`.
- **Every decorator must delegate it** (`RecordingBackend`, `CachingBackend`, and any
  other `impl DicomBackend` that wraps another backend). This is the trap: the trait's
  default would quietly make the feature "unsupported" behind the wrapper. Add a test
  that the decorated DIMSE backend does not return the default.
- DIMSE: split `do_cfind_stream_cancellable` so that its core yields
  `(status, Option<dataset>)` per response. The existing wrappers keep their behaviour on
  top of that core. A failure status is a `Done` event, **not** an `Err`: a refusal is a
  result the user asked to see. `Err` stays for transport/association failures.
  Presentation context: the model's SOP class (or the override). An SOP class the SCP
  rejects is reported as "presentation context rejected", which is again a result.
- Cancel: today a stop aborts the association. Send a proper **C-CANCEL-RQ** first and
  abort only if the SCP does not finish within a short grace period. A query editor is
  where users test that an SCP honours C-CANCEL, so the editor shows which of the two
  happened.
- Logging: the identifier holds PHI. Log the level, model, key *tags* and status at
  `info`. Values go at `debug` only, following the identifier-logging fix in `71f5bf9`.

### Tests
A fake SCP (or the existing DIMSE test harness, `#[ignore]` without `storescp` where
needed) answering `FF00`, `FF01`, `A700`, `C000` with comment and offending element.
Check the event sequence and that a failure is `Ok` with `Done`.

---

## 5. Phase 3 — The query tab

### 5.1 Layout
- **Header**: connection (picker, D2), model, level, template + *Apply*, and *Run* /
  *Stop*. After a run: response count, final status, time.
- **Key editor** (left): one row per element showing tag, keyword, VR, value,
  `MatchKind`, and lint icons. It reuses plan-55's editing (add/remove element, add
  sequence, add item, edit value, VR override). It edits an in-memory `InMemDicomObject`
  with no file behind it. *Add key…* opens `AttributeLookupDialog` in picker mode, ranked
  so that keys of the current level come first. Private tags can be added as raw
  `(gggg,eeee)` with a chosen VR.
- **Lint list** under the editor. Click a lint to select its row. *Run* stays enabled
  regardless.
- **Results** (right): a table with one column per key in the identifier, plus a
  "returned but not requested" column group that is collapsed by default. Cells show
  ∅ for a key that was requested but absent, which is different from returned-empty.
  Selecting a row shows the full returned dataset in the attribute viewer. The table
  shows the first N rows (setting, default 5 000) and keeps counting past that, so an
  accidental universal query does not exhaust memory.
- **Response diff**: for each result, flag keys whose value does not match what was
  asked (for example, an SCP that ignored a date range). Plan-68 D4 points out that
  archives ignore filters they do not support. This makes that visible and runs
  locally against the returned values.

### 5.2 Worker
`app/query_worker.rs` runs `raw_find` on a cloned backend and streams
`TaskResult::QueryEvent { tab: TabId, run: u64, event }`, batching rows like plan-45.
`run` is a per-tab generation: events from a superseded or stopped run are dropped. A
closed tab resolves to `None` and its events are dropped (TabId invariant).

### 5.3 Date / time ranges
A range widget for any DA, TM or DT key, opened from the row:
- **Forms**: single value, `from-`, `-to`, `from-to`, and *raw text* (the escape hatch
  for invalid ranges).
- **Presets** relative to *now*: today, yesterday, last 7 / 30 / 365 days, this
  month/year. A preset is resolved to fixed values **when the query runs**, and the
  stored query keeps the preset, so a saved "last 7 days" stays relative.
- **TM** with optional fractional seconds. **DT** with an optional UTC offset.
- **Date + time pairs** (StudyDate/StudyTime, SeriesDate/SeriesTime, …): without the
  *combined date-time matching* extended negotiation, the SCP matches the two ranges
  *independently*. So `20240101-20240102` with `2200-0200` does **not** mean "the
  night across the two days". The widget offers "date-time range" as one control. If
  the option is not negotiated (phase 7), it warns and shows what the two separate
  keys will actually match.
- **Timezone**: `TimezoneOffsetFromUTC` (0008,0201) as an optional key in the
  template, with a note that only SCPs supporting timezone adjustment act on it.

### Manual test checklist (to be filled when built)
Each template per level against a known archive, a deliberately broken query per lint
class, a range per form, stop during a long query, and closing the source browser tab
mid-run.

---

## 6. Phase 4 — DICOMweb

- Level → resource: STUDY `/studies`, SERIES `/series` or `/studies/{uid}/series`,
  IMAGE `/instances`, `/studies/{uid}/instances`, `/studies/{uid}/series/{uid}/instances`.
  Which form is used depends on whether the parent UIDs are present (single-valued).
  PATIENT and Patient Root: not expressible. The tab says so.
- Keys with a value → `{keyword}={value}`. Universal keys → `includefield`. Sequence
  leaves → dotted `includefield` paths (as `query_instances_with_keys` does).
  `SpecificCharacterSet` is dropped with a note (HTTP is UTF-8).
- Extra controls only for DICOMweb: `limit`, `offset`, `fuzzymatching`, and
  `includefield=all`.
- The generated URL is shown and can be **edited as text**. Once edited, the key
  editor is detached ("query string overridden") until the user resets it.
- `FindEvent`: HTTP status as the final status. Each JSON object is converted to a
  dataset by the existing `json.rs`. A `Warning` header is shown as the final comment.
  204 and an empty 200 are both zero results.

---

## 7. Phase 5 — Storing and loading queries, history, exchange

### 7.1 What a stored query is
A *query document*: one self-contained, versioned JSON value.

```json
{
  "format": "dicom-browser-query", "version": 1,
  "name": "Night shift CTs, broken level", "description": "…",
  "model": "StudyRoot", "level": "STUDY",
  "identifier": { "00080052": { "vr": "CS", "Value": ["STUDY"] }, … },
  "ranges": { "00080020": { "preset": "last_7_days" } },
  "negotiation": { "relational": false, "combined_datetime": true },
  "command": { "priority": 0, "sop_class": null },
  "dicomweb": { "query_string_override": null, "limit": null, "offset": null,
                "fuzzymatching": false },
  "created": "…", "modified": "…"
}
```

- **Identifier as DICOM JSON (PS3.18 F)**: lossless for everything the editor can
  build. That includes sequences, empty values, private tags with their VR, and values
  that are invalid for their VR. Encode deliberately wrong values as the raw string.
  `InlineBinary` covers binary VRs.
- **Element order** is kept as written. DICOM sorts it on the wire anyway, but the
  editor shows the user's order.
- **Relative presets** are stored as presets. The concrete range is worked out at run
  time (§5.3), and the identifier holds the last resolved value only as a fallback for
  other tools.
- **Not stored**: the connection and results. A query is a test case that runs against
  any archive. The last-used connection may be remembered as a *hint* only.
- **Versioned**: `version` is checked on load. An unknown higher version is refused
  with a message. Unknown fields are ignored, so a newer minor writer stays readable.
- **Loading is lenient**: a bad element (unparseable tag, unknown VR) is loaded as far
  as possible, flagged with a warning, and never stops the rest from loading.
  Deliberately broken queries must survive a save/load round trip unchanged.

### 7.2 Where queries live
- **Library**: `config_dir()/queries/`, one `<slug>.json` per query. Separate files
  diff, sync and share better than one big TOML. They can also be copied by hand.
- **Files**: *Save to file…* / *Open file…* with any path, for test suites kept in
  a repo or sent to a colleague. Opening a file does not add it to the library.
  *Add to library* is a separate action.
- Both paths use the same `QueryDocument` (serde) in `dicomhelper::qr_keys::document`.
  It has no egui dependency and is unit-tested.

### 7.3 UI in the query tab
- **Header**: *Load ▾*, which lists the library with a filter box, shows recent
  files, and has *Open file…*. Also *Save* (Ctrl+S), *Save as…*, and *Save to file…*.
- **Dirty marker**: the tab title shows the query name and `•` when the editor differs
  from the stored version. Closing a dirty tab, or loading over it, asks first.
- **Library manager** (from *Load ▾ → Manage…*): rename, duplicate, delete (with
  confirmation), edit the description, import/export several queries at once, and
  *Open in new tab*.
- Loading sets model, level, negotiation, command and DICOMweb options **exactly as
  stored**. No template is applied, and no lint "fixes" anything. If a loaded
  query's model/level is not supported by the current connection (Patient Root on
  DICOMweb), it still loads, and *Run* explains why it can't send.
- **Run a saved query directly**: in a browser tab's context menu, *Queries ▸ <name>*
  opens a query tab with the query loaded, and runs it if you hold Shift.

### 7.4 Tests
- Round trip document → editor model → document is identical for: a sequence with
  nested items, an empty value, `""` empty-value matching, a private tag, an invalid
  DA value, and a missing `QueryRetrieveLevel`.
- A relative preset survives the round trip as a preset.
- A version-2 file is refused, and a file with unknown fields is accepted.
- A file with one corrupt element loads with a warning.

### 7.5 History
- **History**: the last N runs per connection (identifier, time, count, final status)
  in the same file. A setting turns this off. The history holds patient identifiers on
  disk, so it is off by default, or values are kept only in memory (decide at
  implementation time; default to the more private option).
### 7.6 Exchange with other tools

- **Export/import**: identifier as DICOM JSON, as a `.dcm` dataset (what
  `findscu` accepts as a query file), and *Copy as `findscu` command line*
  (`-S/-P`, `-k` per key, AE titles from the connection). Results export as CSV and as
  a folder of `.dcm` identifiers. These cover "reproduce this against dcmtk" and "attach
  it to a bug report".

---

## 8. Phase 6 — Into the browser

- STUDY-level results (with patient keys) → *Load into browser tab*. The rows are
  grouped with the same `patient_with_study` mapping and applied as a filtered load
  (D6). Rows without a Study Instance UID are skipped and counted in the status message.
- SERIES/IMAGE results → *Reveal in tree*: resolve by UID (`NodeKey`/`find_node`,
  never by position). A row whose parents are not in the tree offers to load its
  patient first.
- The address-bar search can later be reframed as "Patient Name template, one key".
  That is not part of this plan.

---

## 9. Phase 7 — Negotiation and command options (out of scope for now)

**Not planned for now.** What exists: the Priority picker (phase 3), and a
stored query's `sop_class`, which is kept and sent but cannot be edited in the
UI. Lints run with `relational` and `combined_datetime` off, and the range window
warns that date and time are matched separately. Without this phase, those
warnings are the right answer. The design below stays for a later revision.

dicom-ul 0.10 supports `UserVariableItem::SopClassExtendedNegotiationSubItem`. Offer
checkboxes for the C-FIND extended negotiation bytes (PS3.4 C.5.1.1.2):
relational queries, combined date-time matching, fuzzy semantic PN matching,
timezone query adjustment, and enhanced multi-frame conversion. Show what the SCP
**accepted** (the AC sub-item) next to what was asked. Lints then use the *accepted*
options: a deeper-level key is fine with relational queries accepted.

Command options: Priority (LOW/MEDIUM/HIGH), and an arbitrary Affected SOP Class UID
(testing an SCP's handling of unknown classes).

## 10. Phase 8 — Filesystem backend (out of scope for now)

**Not planned for now.** Filesystem connections answer "raw queries are not
supported" (the trait's default). The design below stays for a later revision.

Run the identifier against the SQLite index, using the matching rules from
`qr_keys`, for the attributes the index holds. Keys it cannot evaluate are reported
as "not evaluated" rather than treated as matching. This is useful for comparing an
archive's answer with the local truth for the same data. It is only worth doing if
that comparison is wanted.

---

## 11. Out of scope / follow-ups

- **Byte-level malformation** (odd lengths, unsorted tags, duplicate elements, a VR
  that disagrees with the declared transfer syntax). `InMemDicomObject` cannot hold
  them. If needed, a "raw identifier bytes" mode would send a hex buffer as the
  P-DATA payload. That would be a separate plan; `hex_grid.rs` exists for the editor.
- **Modality Worklist** (`1.2.840.10008.5.1.4.31`) and **UPS** queries. These are the
  same machinery with their own key tables. They become cheap once `InfoModel` is an
  open enum.
- **C-MOVE/C-GET from results**: retrieving a raw row's study through the existing
  workers, once phase 6 has put it in a tree.
- Persistent per-connection return keys are plan-68.
- Phases 7 and 8 (§9, §10) and the phase-5 follow-ups (a library manager window,
  recent files in *Load ▾*, *Queries ▸* in the browser tab's context menu).

## 12. Risks

- **Decorator delegation** (§4): the main correctness risk. It is covered by a test.
- **Refactoring `do_cfind_stream_cancellable`**: every existing query uses it. The
  existing wrappers must keep their semantics exactly (`FF01` is still a result, and a
  failure is still `Err` for them).
- **Key table drift from the standard**: transcribe once, cite the table, and test
  the templates. The tables change rarely.
- **PHI**: in logs, in history, in exported files. Everything that writes values
  goes through the debug-level / opt-in path described above.
