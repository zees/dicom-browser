# Plan 56 — Bulk modification (the anonymizer becomes *Modify / Anonymize*)

## Goal

Change many instances at once — a series, a study or a whole patient — for
testing and correcting data: rename a patient, fix a description across a
study, add or delete attributes everywhere they occur. De-identification stays
available as one mode of the same tool.

The premise of plan 55 applies: this is an expert tool. It writes what the
user configured and nothing else, and it says clearly what it did.

## Decisions (2026-10-09)

1. **One tool, two modes.** The *Anonymize…* tab becomes *Modify /
   Anonymize…* with a mode switch:
   - **Modify** — no PS3.15 profile, no provenance stamp. Identity, UIDs,
     dates and private attributes are each an explicit choice; the change list
     does the rest.
   - **De-identify** — today's behaviour, unchanged, with today's presets.
2. **New UIDs rename the file** to `<new-sop-uid>.dcm`, as the anonymizer
   already does. With retained UIDs it is an in-place overwrite.
3. **Originals go to the recycle bin** when a run replaces them, instead of
   being deleted. A bulk change can then be undone from the OS.
4. **The Modify report shows values** (before → after). The De-identify
   report stays value-free.
5. **The change list is a table beside the rule text**, not a replacement for
   it. Both feed the same engine.

## What already exists (plan 33)

The `deident` engine, the scope tree and fetch, presets and saved profiles,
consistent UID remapping with a seed, date shifting, private-attribute
policies, the rule language (`path=value`, `-path`, sequence descent, `:n`),
*replace the originals* for folder sources, folder and zip output, and the
aggregated run report.

## 1. Engine (`dicomhelper/deident`)

### 1.1 Mode

`DeidConfig` gains `mode: JobMode { Modify, Deidentify }`
(`#[serde(default)]` → `Deidentify`, so saved profiles keep working).

| Step (plan 33 §8) | De-identify | Modify |
|---|---|---|
| 2 Private attributes | as configured | as configured (`Retain` = untouched) |
| 3 Profile table | yes | **skipped** |
| 4 UID sweep | when remapping | when remapping |
| 5 Dates | as configured | `Keep` or a shift; *Remove* is not offered (it means "follow the profile") |
| 6 Identity | as configured | as configured, plus **`Keep`** |
| 7 Rules (table, then text) | yes | yes |
| 8 Provenance stamp | yes | **skipped** — nothing is claimed |
| 9 File meta | SOP UID follows; site fields cleared | SOP UID follows **only if it changed**; nothing else touched |

`ReplaceMode` gains `Keep` (identity left as it is). `method_codes()` is empty
in Modify mode.

A new preset **Modify only** (the default of the Modify mode): identity Keep,
UIDs Retain, dates Keep, private Retain, other IDs untouched, birth date Keep.

### 1.2 Rule language additions

- **Explicit VR** on the leaf: `(0071,1001)[LO]=text`. Needed for private and
  unknown tags, which have no dictionary VR. An existing element's VR still
  wins unless the rule names one.
- **Two more assign operators:**

  | Operator | Meaning |
  |---|---|
  | `path=value` | set: create or overwrite (as today) |
  | `path?=value` | replace only if the attribute is present |
  | `path+=value` | add only if the attribute is absent |
  | `-path` | delete (as today) |

  `${keep}` still works; `+=` is the readable form of the common case.

### 1.3 The change table

`deident/changes.rs`: `ChangeRow { path: String, tag: String, vr: Option<String>,
action: ChangeAction, value: String }` with `ChangeAction { Set, ReplaceIfPresent,
AddIfAbsent, Empty, Delete }`. `path` is the sequence steps in rule syntax
(`(3006,0020)->` or empty); `tag` accepts `(gggg,eeee)`, `ggggeeee` or a
keyword. A row compiles to one rule line; `DeidConfig` gains
`changes: Vec<ChangeRow>` (serde default). The engine runs the **table rows
first, then the text rules**, so the text can refine what the table did.
Errors name *change n* or *rule line n*.

### 1.4 Values in the report

`DeidChange` gains `before`/`after: Option<String>`, filled only in Modify
mode and only where the user asked for a value (identity, birth date, other
IDs, date shifts, rules) — not for private removal or the UID sweep, where the
count is the information. `RunReport` keeps up to five distinct
`before → after` examples per `(tag, action)` with a count, values cut to 64
characters. The Markdown title and closing caveat follow the mode.

## 2. Writing back (`app/anonymize_worker.rs`)

- **Recycle bin.** *Replace the originals* writes `<final>.dcm.part`, moves the
  original to the recycle bin (`trash`, as Delete does), then renames the part
  file. If the original cannot be moved, the part file is removed and the
  instance fails — nothing is overwritten without a way back.
- **Targeted update instead of a full rescan.** Today `AnonymizeDone` re-runs
  the whole top-level query. Instead the worker re-indexes the removed and
  written paths through `EditableStore::reindex_files` (plan 55 G1–G4) and
  gathers the tree update the same way the attribute editor's save does. The
  app then applies it through one shared handler — browser trees, instance
  rows of loaded series, RT-bundle and thumbnail caches, the "changed on disk"
  bar on other tabs — extracted from `task_handler/attr_saved.rs`. If the
  gathering fails, the old full refresh is the fallback.

## 3. The tab (`ui/anonymize_tab.rs`)

- **Naming.** Menu entry and tab: *Modify / Anonymize…*. The heading, run
  button (*✏ Modify* / *🕶 Anonymize*), progress text and report file name
  follow the mode.
- **Mode switch** at the top. Switching applies that mode's default preset and
  keeps the change table and rule text. The preset combo lists the presets of
  the current mode.
- **Settings shown per mode.** Modify hides the profile-only rows (patient
  characteristics, device/institution identity, clean descriptors, the
  deviation warning) and the *Remove* date option, and adds *Keep* to the
  identity rows.
- **Change table**: one row per change — *Where* (sequence path, optional),
  *Attribute* (tag or keyword; the keyword is shown once it resolves), *VR*
  (from the dictionary, editable for private/unknown tags), *Action*, *Value*,
  ✕. *+ Add change*. Errors per row; the run button is disabled while any row
  or rule line fails.
- **Rule text** stays below, collapsed, as *Advanced: rule text*.
- **Replace confirmation** says the originals go to the recycle bin.

## 4. Scope and reference warnings

The tab knows its scope level (patient / study / series / instance).

- **Patient-level attributes below patient scope** — identity not *Keep*, or a
  table row / rule on group `0010` or `PatientID`/`PatientName`: *"The
  patient's other studies keep their old values."* + **Widen scope to the
  patient**.
- **Study-level attributes below study scope** (StudyInstanceUID, StudyDate,
  StudyTime, StudyDescription, AccessionNumber, StudyID,
  ReferringPhysicianName): the same, + **Widen scope to the study**.
- **UIDs remapped below patient scope**: objects outside the scope that
  reference the scope's instances keep pointing at the old UIDs. For folder
  sources the tab offers **Check references from outside the scope**, which
  asks the reference index (`ReferenceQueryable::references_to`) on a worker
  and lists them; the remedy offered is **Widen scope to the patient**, which
  brings them into the job so the same UID map rewrites them.

*Widen scope* opens a new tab on the wider scope carrying the current
settings, change table and rules; the old tab stays as it is.

## 5. Preview

**Preview the first selected instance** runs the engine on one retrieved copy
on a worker (through the app — `ui/` opens no files) and shows the change list
(`diff::change_lines`, plan 55) with values. It writes nothing.

## 6. Files

| File | Change |
|---|---|
| `dicomhelper/deident/config.rs` | `JobMode`, `ReplaceMode::Keep`, `Preset::Modify`, `changes` |
| `dicomhelper/deident/changes.rs` (new) | `ChangeRow`, compile to rule lines, tests |
| `dicomhelper/deident/rules.rs` | `[VR]`, `?=`, `+=` |
| `dicomhelper/deident/mod.rs` | mode-dependent pipeline, rows before text, values |
| `dicomhelper/deident/report.rs` | values, mode-aware Markdown |
| `app/anonymize_worker.rs` | recycle bin, re-index, preview, reference check |
| `app/attr_edit.rs` | shared `gather_rewrite_update` |
| `app/task_handler/attr_saved.rs` | shared `apply_rewrite` |
| `app/task_handler/misc.rs` | `AnonymizeDone` uses it |
| `ui/anonymize_tab.rs` | mode, table, warnings, preview, naming |
| `ui/tree_view.rs` | menu label |
| `doc/tools.md` | user documentation |

## 7. Phases

| # | Content | Done when |
|---|---|---|
| 1 | Engine: mode, Keep, Modify preset, `[VR]`, `?=`, `+=`, table rows, values in the report | unit tests: Modify leaves everything but the requested changes byte-identical and writes no stamp; De-identify output unchanged; operators; private tag with explicit VR; report values only in Modify |
| 2 | Recycle bin, re-index and shared rewrite handler | test: replace path moves the original out and writes the new file; manual |
| 3 | Tab: naming, mode switch, per-mode settings, change table | manual |
| 4 | Scope warnings, widen scope, reference check | manual |
| 5 | Preview | manual |

## 8. Manual test checklist

On a copy of a folder with an RT set (see plan 55 §11):

1. Right-click a study → *Modify / Anonymize…*. Mode *Modify*, preset *Modify
   only*.
2. Patient Name → *Replace with* `TEST^RENAMED`. The warning *other studies
   keep their old values* appears; *Widen scope to the patient* opens a
   patient-level tab with the same settings.
3. Add table rows: StudyDescription *Set* `Fixed`; `(3006,0020)->`
   ROIDescription *Add if absent* `x`; a private tag with VR `LO` *Set*;
   InstitutionName *Delete*. *Preview* shows exactly these changes with values.
4. Destination *Replace the originals* → confirm. The originals are in the
   recycle bin; the tree shows the renamed patient without a full rescan;
   `dcmdump` shows no `PatientIdentityRemoved` and an unchanged file meta
   (UIDs retained).
5. Report: values before → after.
6. Switch to *De-identify*, preset *Full*: settings and report are as before
   this plan; the stamp is written.
7. Modify with *Replace UIDs* at series scope: *Check references* lists the
   RTSTRUCT referencing the series.

## Implementation notes

Where the code departs from, or adds to, the text above.

- **The tab opens in Modify mode** (*Modify only*); De-identify is one click.
- **A Modify run that changes nothing is not offered** — the run button says
  *Nothing to change yet*. Otherwise it would rewrite every file and, when
  replacing, fill the recycle bin for nothing.
- **De-identify is unchanged byte for byte.** The one engine change that could
  have touched it — skipping a birth date that already holds its target
  value — applies in Modify mode only. The 108 pre-existing engine tests pass
  unmodified.
- **Modify and the file meta:** only `MediaStorageSOPInstanceUID`, and only
  when the run replaced the SOP Instance UID; source AE title and private
  information stay (De-identify still clears them).
- **`${patient_name}` / `${patient_id}`** are empty when identity is *Keep*;
  `${keep}` on the attribute itself reuses its value.
- **Recycle bin** is one `trash::delete` per original, after the new version
  is written to `.dcm.part` and before it is renamed into place
  (`replace_discarding`, tested with a folder standing in for the bin). On
  Windows each move costs a shell call, so a large series takes noticeably
  longer than the old overwrite.
- **Other tabs:** `apply_rewrite` (shared with the attribute editor) now also
  marks open **attribute** tabs of rewritten instances.
- **Widen scope** resolves the patient/study by identity in the browser tab
  the original came from, opens the new tab there, and hands it the whole
  config (settings, table, rules). The old tab stays.
- **Reference check** reports referrers outside the scope; the remedy offered
  is *Widen scope to the patient* — including individual referrers in a job
  is not implemented.
- **Profile export / import** (added after the plan): *Export…* writes one
  profile as `{format: "dicom-browser-modify-profile", version, name,
  config}`, the UID seed only when ticked; *Import…* also accepts a bare
  profile or config, refuses a newer `version`, adds the profile to the saved
  list (suffix *(imported)* on a clashing name) and loads it.
  `DeidProfile::{to_export_json, from_export_json}` in `deident/config.rs`,
  tested there.
- **Files:** `deident/changes.rs` (table → rules), `anonymize_worker.rs`
  (`build_engine`, `run_preview`, `run_ref_check`, `replace_via_recycle_bin`),
  `attr_edit.rs` (`gather_rewrite`), `task_handler/attr_saved.rs`
  (`apply_rewrite`), `tree_actions/anonymize_actions.rs`
  (`handle_modify_tool`, `widen_modify_scope`), user docs in `doc/tools.md`.
