# Plan 33 — DICOM Anonymizer (PS3.15 Annex E de-identification)

Status: phases 0-5 **implemented**; the optional phase 6 is open. New tool, opened from the tree context menu like *Create Zip
file…* / *Delete*. Adds a de-identification engine in `dicomhelper/`, an
`Anonymize` tab in `ui/`, a worker in `app/`, and a generated PS3.15 Table E.1-1
action table. Also flips two "Not implemented" statements in the conformance
statement (`doc/dcs/01_overview.md` §1.6, `doc/dcs/08_security.md` §8.4.4).

See also: `plan-08-layering-assessment.md` (where code may live),
`plan-32-harmonized-retrieval.md` (`retrieve_parallelism`, the fetch pool this
reuses), `plan-22-dwz-workspace-archive.md` (the "no de-identification" note this
plan makes obsolete for the new tool).

---

## 1. Goal and non-goals

### 1.1 Goal

One tool that turns any tree scope (Patient / Study / Series / Instance) into a
de-identified copy, driven by [DICOM PS3.15 Annex E](https://dicom.nema.org/medical/dicom/current/output/chtml/part15/chapter_E.html),
with the six explicit controls the request names:

| # | Control | PS3.15 mapping |
|---|---|---|
| 1 | Re-define Patient Name and Patient ID | `D` action with a user-supplied dummy |
| 2 | Remove/replace patient characteristics everywhere | inverse of *Retain Patient Characteristics Option* |
| 3 | Consistently replace Study/Series/SOP Instance UIDs | `U` action + a job-wide UID map |
| 4 | Change dates, optionally retaining relative dates | *Retain Longitudinal Temporal Information — Modified Dates Option* |
| 5 | Remove private attributes | inverse of *Retain Safe Private Option* |
| 6 | Adapt other basic attributes | the Basic Application Level Confidentiality Profile (`X`/`Z`/`D`) |

plus a custom rule language for add/modify/delete with sequence descent (§6),
which runs **after** the profile so the user can always override it.

### 1.2 Non-goals (must be stated in UI, docs and conformance statement)

- **Pixel data is not cleaned.** *Clean Pixel Data*, *Clean Recognizable Visual
  Features* and *Clean Graphics* are out of scope (*Clean Recognizable Visual
  Features* has since been retired in part by plan-57, defacing), and burned-in annotations
  survive. The tool does not detect them either: an automatic
  `BurnedInAnnotation` warning was considered and dropped, so knowing whether a
  series carries burned-in identity is the operator's job. Say so in the docs
  (§14) rather than implying the tool checks.
- **Clean Structured Content** is out of scope: SR content items and encapsulated
  documents are treated as ordinary attributes (removed/kept per the table), not
  parsed for free-text PHI. The one exception: Content Sequence's `D` keeps the
  tree (the table applied inside) instead of emptying it, which would leave a
  KOS referencing nothing, and a content item's unlisted TextValue gets the
  `UT` dummy.
- **Not a certified de-identifier.** The output must be reviewed before release.
  The tool reduces work, it does not discharge responsibility.
- **Nothing is ever pushed back to a remote archive.** A local folder is the one
  exception: it can have its files replaced in place, but only as an explicit,
  confirmed choice — no destination is ever pre-selected (§9.3).
- **One patient per job.** The scope is always a single patient's data — batch
  processing of several patients is out of scope, which keeps the replacement
  identity and the date offset single-valued.

---

## 2. Where the code lives

`tools/check-layering.sh` forbids `dicom_object::open_file` in `src/ui`, and
`model/` today has no DICOM dependency at all. The engine parses and rewrites
datasets, so it belongs in `dicomhelper/` — "DICOM file/diff/SOP-class
utilities" — next to `private_attributes.rs`, which it reuses.

| New file | Layer | Contents |
|---|---|---|
| `src/dicomhelper/deident/mod.rs` | dicomhelper | `Deidentifier` — the per-job engine and its `apply()` entry point |
| `src/dicomhelper/deident/config.rs` | dicomhelper | `DeidConfig` + presets, serde-serializable |
| `src/dicomhelper/deident/profile.rs` | dicomhelper | PS3.15 Table E.1-1 loader/matcher (`Action`, `TagPattern`) |
| `src/dicomhelper/deident/part15_e1.csv` | data | generated table, `include_str!`-ed |
| `src/dicomhelper/deident/uids.rs` | dicomhelper | job-wide `UidMapper` |
| `src/dicomhelper/deident/dates.rs` | dicomhelper | date/time policy |
| `src/dicomhelper/deident/private.rs` | dicomhelper | private-block removal, safe-private list |
| `src/dicomhelper/deident/rules.rs` | dicomhelper | the `(gggg,eeee)->(gggg,eeee):n` rule language |
| `src/dicomhelper/deident/report.rs` | dicomhelper | per-instance `DeidReport` (what changed) |
| `src/app/anonymize_worker.rs` | app | drives fetch → anonymize → write, sends `AnonMsg` |
| `src/ui/anonymize_tab.rs` | ui | the tab: settings, scope tree, progress, report |
| `src/app/tree_actions/anonymize_actions.rs` | app | opens the tab from the tree action |
| `tools/extract_deident_table.py` | tools | generator for `part15_e1.csv` (sibling of `extract_sop_class_map.py`) |

Touched: [`ui/tree_view.rs`](../ui/tree_view.rs) (menu entries +
`TreeAction::Anonymize`), [`app/tree_actions/mod.rs`](../app/tree_actions/mod.rs)
(dispatch), [`app/types.rs`](../app/types.rs) (`TabContent::Anonymize`),
[`app/tabs/tab_content_view.rs`](../app/tabs/tab_content_view.rs) (render),
[`backend/zip_writer.rs`](../backend/zip_writer.rs) (drop the stale `DeidMode`
seam), `doc/*`.

**Why the table is embedded, not loaded from disk.** `private_attributes.csv`
and `sop_class_map.json` are read from the working directory and silently
degrade when missing. An anonymizer that silently degrades is a safety hazard,
so `part15_e1.csv` is `include_str!`-ed at compile time and validated by a test.

---

## 3. The profile table

### 3.1 Generator

`tools/extract_deident_table.py` fetches `part15/chapter_E.html` and emits a CSV
with one row per Table E.1-1 entry:

```
tag;keyword;basic;rtn_dev_id;rtn_inst_id;rtn_pat_chars;rtn_long_full;rtn_long_modif;rtn_uids;clean_desc
(0010,0010);PatientName;Z;;;;;;;
(0020,000D);StudyInstanceUID;U;;;;;;K;
(0008,0080);InstitutionName;X;;K;;;;;
```

An empty option cell means the option does not change the basic action. The
generator is run by hand when the standard is revised; the CSV is checked in, and
the tests pin the rows the engine depends on.

### 3.2 Actions

| Code | Meaning | Engine behaviour |
|---|---|---|
| `X` | remove | `remove_element` |
| `Z` | zero length | replace value with empty, keep tag and VR |
| `D` | dummy | replace with a generated non-empty value valid for the VR |
| `U` | new UID | map through `UidMapper` (§4) |
| `C` | clean | out of scope for the clean-* options; treated as `X` |
| `K` | keep | leave untouched |

Table E.1-1 also carries compound entries (`X/Z`, `X/D`, `X/Z/D`, `Z/D`,
`X/Z/U*`) meaning "the more strict of the alternatives that keeps the object
valid". The IOD type of an attribute is not available from `dicom-rs`'s
dictionary, so the engine resolves them deterministically to the **least
destructive alternative that still de-identifies**, which is what keeps Type 1
attributes present:

```
Z/D → D    X/Z → Z    X/D → D    X/Z/D → D    X/Z/U* → U
```

Documented in the module header and covered by a test, so the choice is visible
rather than incidental.

### 3.3 Repeating groups

Table E.1-1 contains masked entries — `(60xx,4000)` Overlay Comments,
`(50xx,xxxx)` Curve Data. The loader parses those into

```rust
struct TagPattern { group: u16, group_mask: u16, element: u16, element_mask: u16 }
```

and the matcher tries exact tags first, masked patterns second. A plain tag is
just a pattern with `0xFFFF` masks, so lookup stays one code path.

---

## 4. Consistent UID replacement

The hard requirement is that references survive: an RTSTRUCT's
`ReferencedSOPInstanceUID`, a REG's `FrameOfReferenceUID`, a KOS's evidence
sequence must all land on the same new UIDs as the objects they point at.

**`UidMapper`** is one `Arc<Mutex<HashMap<String, String>>>` shared by every
instance in a job (`Arc` because the worker anonymizes in parallel, sized by
`retrieve_parallelism()` as in plan-32 §4).

**Which values are mapped.** Every element with VR `UI`, at any sequence depth,
except:

1. values under the DICOM-defined root `1.2.840.10008.` (SOP Class UIDs,
   transfer syntaxes, coding schemes, well-known instances) — never mapped, and
2. an explicit deny list: `(0008,0016)` SOP Class UID, `(0002,0002)`,
   `(0002,0010)`, `(0002,0012)`, `(0004,1510)`.

Rule 1 alone is nearly sufficient; rule 2 protects private SOP class UIDs, which
do not sit under the DICOM root.

**How a new UID is derived.** Deterministically from a job seed:

```
new = "2.25." + u128_from(sha256(seed || "\0" || original))
```

`2.25.` is the UUID-derived root of PS3.5 §B.2, which needs no registration;
`sha2` is already a dependency. Deterministic derivation buys two things a random
generator cannot: anonymizing a follow-up study months later with the same seed
yields the same UIDs (so the two link up), and a job is reproducible. The seed
defaults to a fresh random value per job and can be typed in or saved with a
profile.

Collision handling: the map is checked before insert; a collision (never observed
in practice at 128 bits) re-derives with a counter suffix.

**`UidMode::Retain`** short-circuits the mapper to identity, for the PS3.15
*Retain UIDs Option*.

**Optional mapping export.** "Save UID map…" writes `original,new` CSV. This is
re-identification material: the button carries a warning and is off the main
path.

---

## 5. Dates

`DateMode` in the config:

| Mode | Behaviour | PS3.15 |
|---|---|---|
| `Remove` | dates/times follow the table (`Z`/`X`) | Basic profile |
| `ShiftFixed { days }` | every `DA`/`DT` value shifted by the same offset; `TM` untouched | *Retain Longitudinal Temporal Information — Modified Dates* |
| `ShiftToAnchor { anchor }` | offset chosen so the **earliest StudyDate in the scope** lands on `anchor` | same option, friendlier input |
| `ShiftRandom { max_days }` | one offset for the whole job, drawn from `sha256(seed ‖ patient_id)` within ±`max_days` | same option |
| `Keep` | dates untouched | *Retain Longitudinal Temporal Information — Full Dates* |

A job covers one patient (§1.2), so a single offset applies to everything in it
and every study of that patient keeps its distance from every other.

Any shift mode retains relative timing exactly, which is the "retain relative
dates" requirement. `chrono` (already a dependency) does the arithmetic; values
that do not parse are logged at `warn!` and left as-is rather than corrupting the
object — the lenient-parse convention from CLAUDE.md.

`ShiftToAnchor` needs the scope's earliest study date, which the tab already has
from the hierarchy query, so it is resolved to a concrete `days` offset before
the worker starts and is a `ShiftFixed` from then on.

**Patient birth date** is handled separately from the general policy, because it
is the one date whose precision matters most: `Remove` (default, Basic profile
`Z`), `YearOnly` (`YYYY0101`), or `Keep`. `PatientAge` (0010,1010) follows the
*patient characteristics* switch, not this one.

---

## 6. The rule language

The syntax carried over from the user's existing tool:

```
(gggg,eeee)->(gggg,eee1):n->(gggg,eee2)
(gggg,eeee):n->(gggg,eee1)->(gggg,eee2)
```

### 6.1 Grammar

```
rule    := delete | assign
delete  := "-" path
assign  := path "=" value
path    := ( seq "->" )* leaf
seq     := "(" hex4 "," hex4 ")" [ ":" index ]   # a sequence being descended into
leaf    := "(" hex4 "," hex4 ")"                 # the attribute acted on — never indexed
index   := digits | "*"
value   := text                      # "\" separates VM components, as in DICOM
```

- Every step **before** a `->` names a sequence and is descended into. The
  **last** step always names the attribute to add / modify / delete and therefore
  never carries an index.
- `:n` is the **1-based item index of the step it is written on** — not of the
  step that follows it. The two example paths above differ:
  `(gggg,eeee)->(gggg,eee1):n->(gggg,eee2)` walks *every* item of `(gggg,eeee)`
  and, inside each, item `n` of `(gggg,eee1)`;
  `(gggg,eeee):n->(gggg,eee1)->(gggg,eee2)` walks item `n` of `(gggg,eeee)` and
  then *every* item of `(gggg,eee1)`. Both end at `(gggg,eee2)`.
- An omitted index (or `:*`) means **every item** of that sequence — the existing
  tool's "adding/modifying/deleting the attribute in all sequence items". Indices
  compose: a path with no index anywhere is the full cartesian walk of all items
  at every level.
- An index on the final step is a **parse error**, not a reinterpretation:
  `(0008,1115)->(0008,1140):2` is rejected with "an index may only appear on a
  step that is descended into with `->`". Silently guessing what the author meant
  is exactly the failure mode an anonymizer must not have.
- `path =` with an empty value sets a zero-length value (`Z`), which is distinct
  from `-path` (remove the attribute, `X`).

### 6.2 Values

VR comes from the standard dictionary
([`dicom_attribute_lookup.rs`](../dicom_attribute_lookup.rs)), so the user writes
text and the engine encodes it. A small, closed macro set:

| Macro | Expands to |
|---|---|
| `${uid}` | a UID from the job's `UidMapper`, keyed by the attribute's current value (so the same source value maps identically everywhere) |
| `${today}` | job start date, `YYYYMMDD` |
| `${patient_id}` / `${patient_name}` | the replacement identity from §7 |
| `${keep}` | leave the current value (useful to create the attribute only when absent) |

### 6.3 Creation semantics

- A leaf that does not exist is **created** by an assign rule, in every item the
  path resolves to.
- A missing intermediate sequence is created — with one item — only when its step
  carries an explicit `:1`. With no index or `:*` there are no items to walk, and
  with `:n` (n > 1) there is no defined way to materialize n items, so both are a
  no-op and are reported rather than guessed at.
- Rules run last, after every profile action, so a rule always wins.

### 6.4 Editing

A multi-line text box in the tab, one rule per line, `#` comments. Parsing is
live: bad lines are marked with their line number and the run button is disabled
while any line fails to parse. Rules are stored with the profile.

---

## 7. Configuration surface

```rust
pub struct DeidConfig {
    pub preset: Preset,                       // Basic | Research | Pseudonymize | Custom
    // 1 — identity
    pub patient_name: ReplaceMode,            // Remove | Fixed(String)
    pub patient_id:   ReplaceMode,
    pub other_ids: bool,                      // AccessionNumber, StudyID, OtherPatientIDs…
    // 2 — characteristics
    pub retain_patient_characteristics: bool, // sex, age, weight, size, ethnicity, …
    pub birth_date: BirthDateMode,            // Remove | YearOnly | Keep
    // 3 — UIDs
    pub uids: UidMode,                        // Remap { seed: Option<String> } | Retain
    // 4 — dates
    pub dates: DateMode,
    // 5 — private
    pub private: PrivateMode,                 // RemoveAll | RetainSafe | Retain
    // 6 — the rest
    pub retain_device_identity: bool,
    pub retain_institution_identity: bool,
    pub clean_descriptors: bool,
    // custom
    pub rules: Vec<String>,
}
```

One patient per job (§1.2), so `Fixed` is a single replacement identity for the
whole run and there is no per-patient numbering to keep. The tab pre-fills the
fields with `ANONYMOUS` / a `ANON`-prefixed id derived from the UID seed, so the
common case is one click. A multi-patient batch mode would add a numbering
policy here and nothing else — the engine is already identity-agnostic.

**Presets** (the "quick settings" of the request):

| Preset | Effect |
|---|---|
| **Full de-identification** | Basic Profile, everything on: identity replaced, characteristics removed, UIDs remapped, dates removed, private removed |
| **Research** | Basic + Retain Longitudinal (Modified Dates) + Retain Patient Characteristics + Retain Device Identity |
| **Pseudonymize only** | new Patient Name/ID + UID remap, everything else kept. Labelled *not a PS3.15 profile* in the UI |
| **Custom** | whatever the user set; selecting a preset then editing switches to Custom |

Named profiles persist to `config_dir()/deident_profiles.json`, following the
`ExtractPresets` pattern in [`model/extract_data.rs`](../model/extract_data.rs):
`DeidProfiles` in [`deident/config.rs`](../dicomhelper/deident/config.rs) loads
once per tab and rewrites the whole file on save, so with two tabs open the last
save wins — acceptable for a short, hand-edited list.

The saved config includes the **UID seed**, which is the point of a named
profile: the same seed maps the same original UIDs to the same new ones, so a
follow-up study anonymized months later links up with this one. It is also
linkage material at rest — with the file *and* the source archive the mapping
can be recomputed — so the save row offers *Save the UID seed* as a per-profile
choice and the picker marks seeded profiles with a key.

---

## 8. Per-object pipeline

Order matters; this is the contract the tests pin.

1. **Snapshot** the original SOP Instance UID, patient identity and study date.
2. **Private attributes** — remove every odd-group element (excluding groups
   `0001`, `0003`, `0005`, `0007`, `FFFF`) recursively, including the Private
   Creator elements of removed blocks. `RetainSafe` keeps blocks on the Table
   E.3-1 safe list, matched by creator + block offset via the existing block
   logic in [`private_attributes.rs`](../dicomhelper/private_attributes.rs).
3. **Profile actions** — walk the dataset depth-first; for each element look up
   the action for the active option columns and apply `X`/`Z`/`D`/`U`/`K`.
   Sequences are descended into before the parent's own action is considered.
4. **UID sweep** — map every remaining VR-`UI` value not excluded by §4. This
   catches UID attributes the table does not list (private ones are already gone,
   but also newer standard attributes when the CSV lags the standard).
5. **Dates** — apply `DateMode` to the `DA`/`DT` values that survived step 3.
6. **Identity overrides** — Patient Name / Patient ID / other IDs / birth date.
7. **Custom rules** — §6, in file order.
8. **Provenance stamp** — `(0012,0062) PatientIdentityRemoved = YES`,
   `(0012,0063) DeidentificationMethod` = a human-readable summary of the active
   settings, and `(0012,0064) DeidentificationMethodCodeSequence` with the codes
   of what was actually applied (`113100` Basic Application Confidentiality
   Profile, `113107` Retain Longitudinal Modified Dates, `113108` Retain Patient
   Characteristics, `113109` Retain Device Identity, `113110` Retain UIDs,
   `113111` Retain Safe Private) from scheme `DCM`. `(0400,0561)` Original
   Attributes Sequence is **removed**, never written — it would carry the
   original values straight back in.

   **The stamp is a conformance claim, so it is only made when it is true.**
   Most retain switches map onto a CID 7050 option code, so a run using them
   still implements the Basic Profile *with options* and may say so. Two
   settings have no code to cover them and are therefore deviations
   ([`DeidConfig::profile_deviations`](../dicomhelper/deident/config.rs)):

   | Setting | Why no option covers it |
   |---|---|
   | *Retain all private attributes* | PS3.15 defines only *Retain Safe Private* (`113111`), for the Table E.3.10-1 blocks; the profile requires removing the rest |
   | *Keep the patient birth date* | `(0010,0030)` is `Z` in Table E.1-1 with no `K` under Retain Patient Characteristics — unlike PatientSex and PatientAge, which have one |

   With either in effect `method_codes()` returns **empty** and the stamp
   changes: no `(0012,0064)` at all — and any sequence the source already
   carried is *removed*, so an earlier de-identifier's claim cannot stand for
   work this run did not do — a plain-text `(0012,0063)` naming what was kept,
   and `(0012,0062) = NO`. The patient name and id were replaced either way, but
   with every private attribute or the real birth date still present the engine
   cannot assert the identity is gone, and a consumer trusting a false `YES` is
   worse off than one that sees `NO` and looks. The **Pseudonymize** preset
   turns on both, so it is exactly this case; the tab warns before the run
   rather than letting it surface in the data.

   This is the rule already applied to `113105` Clean Descriptors, which the
   engine never claims because it removes descriptors rather than cleaning
   them — now applied in the other direction too.
9. **File meta** — `media_storage_sop_instance_uid` set to the new SOP Instance
   UID, `source_application_entity_title` cleared, private information
   `(0002,0100)`/`(0002,0102)` dropped. `FileMetaTable` exposes public fields via
   `meta_mut()`, so this is direct.
10. **Report** — a `DeidReport` listing per-tag `(tag, action, before_len,
    after_len)`. Values are **not** recorded — the report must not become a PHI
    leak.

    The worker folds each instance's report into one `RunReport`
    ([`deident/report.rs`](../dicomhelper/deident/report.rs)), aggregated to one
    row per `(tag, action)` with instance and occurrence counts and the deepest
    nesting seen. A per-instance dump would be 500 near-identical rows per tag
    for a CT series and says less; aggregating also means the report carries **no
    UID mapping at all**, so it stops being linkage material. An original SOP
    Instance UID appears only for an instance that *failed*, which the operator
    needs in order to act on it. The tab offers it as Markdown after a run: the
    audience is a person — a data controller, or the operator checking that a
    rule fired — and the attribute table is a plain pipe table, so a spreadsheet
    import is a paste away. It also states the CID 7050 codes the written
    objects themselves claim, taken from `Deidentifier::method_codes` rather
    than re-derived from the config, so the report and the data cannot drift.

Step 3 changes content, so a new SOP Instance UID is mandatory unless *Retain
UIDs* is on; the UI marks Retain UIDs as advanced and explains that the copy then
shares identity with the original.

---

## 9. The tab and the worker

### 9.1 Shared scope fetching (small refactor first)

[`app/create_zip_worker.rs`](../app/create_zip_worker.rs) already does exactly
what the anonymizer needs — stream the hierarchy below a scope and pull every
instance into a temp folder with a `retrieve_parallelism()`-sized pool — but its
message type `ZipMsg` and the seeds live in
[`ui/create_zip_tab.rs`](../ui/create_zip_tab.rs).

**Phase 0** moves the egui-free types to `src/backend/scope_fetch.rs`
(`ScopeFetchMsg`, `SeriesSeed`, `InstanceSeed`, `ScopeSpec`) — the same argument
`backend/trans_move.rs` makes for itself — renames the worker to
`app::scope_fetch_worker`, and points *Create Zip* at it with no behaviour
change. The anonymizer is then the second consumer instead of the second copy.

The tri-state checkbox tree in `create_zip_tab.rs` (nodes, `Tri`, `tri_checkbox`,
`show_tree`) moves to `src/ui/scope_tree.rs` and serves both tabs.
[`ui/delete_tab.rs`](../ui/delete_tab.rs) keeps its own tree — its nodes carry a
`shared` flag and no availability state — and is called out as a follow-up rather
than forced into the shared type.

### 9.2 Tab layout

```
Anonymize — Patient X [ID] ▸ scope label
[ Profile: (Full de-identification ▾) ] [Save as…] [Delete]      ⚠ warnings
─ Settings ───────────────────────────────────────────────────────
 Identity     Patient Name  (○ Remove ● Replace with [ANONYMOUS      ])
              Patient ID    (○ Remove ● Replace with [ANON001        ])
              ☑ Replace Accession Number / Study ID / other IDs
 Patient      ☐ Retain patient characteristics (sex, age, size, weight, …)
              Birth date (● Remove ○ Year only ○ Keep)
 UIDs         ● Replace consistently   seed [__________] (blank = random)
              ○ Retain UIDs  ⚠ the copy keeps the original identity
 Dates        ○ Remove ● Shift by [ -3650 ] days ○ Shift to anchor [2000-01-01]
              ○ Shift randomly (max ± [ 365 ] d) ○ Keep
 Private      ● Remove all ○ Retain safe private ○ Retain all
 Other        ☐ Retain device identity  ☐ Retain institution identity
              ☑ Clean descriptors
 Rules        [ multi-line editor, live parse errors ]
─ Output ─────────────────────────────────────────────────────────
 (nothing pre-selected — see §9.3)
 (folder source)     ○ Replace the originals  ○ Another folder…  ○ Zip archive…
 (connection source) ○ Download to folder…    ○ Zip archive…
─ Scope ──────────────────────────────────────────────────────────
 [tri-state tree, instances brighten as they are retrieved]
[ 🕶 Anonymize ]   progress / report
```

**Dropped: the diff-viewer preview.** Earlier drafts had a *Preview one
instance…* button opening the existing diff viewer on the original and the
anonymized copy. It is not built. The equivalent check is to run to a folder or
zip and open the result, which costs a step but needs no new code path.

### 9.3 Output destinations — derived from the source

The offered destinations depend on what the browser tab is connected to, which
`classify_address` ([`backend/address.rs:16`](../backend/address.rs#L16)) already
tells us:

| Source | Destinations |
|---|---|
| **Folder** (`AddressKind::FileSystem`) | replace the originals · another folder · zip |
| **Connection** (DIMSE / DICOMweb / FHIR) | download to a folder · zip |

**No destination is pre-selected**, and the run button stays disabled until one
is chosen. One of them destroys the source data, and a default that can do that
by accident is not a default worth having; making the choice explicit costs one
click per run and is the same control for both source kinds.

**Replace the originals** overwrites the files the job read. This is what most
people mean by de-identifying a folder — the alternative, dropping anonymized
copies beside the originals, leaves the same patient in the tree twice, once
identified and once not, which is its own hazard: the wrong one gets sent. It
carries four conditions:

- **An explicit confirmation** naming the folder and the file count, because the
  originals cannot be recovered and §1.2 says the output must be reviewed before
  release — which is impossible once the input is gone.
- **The full scope only.** The scope tree can prune a selection; replacing a
  *subset* in place leaves originals carrying PHI next to anonymized objects
  referencing UIDs that no longer exist. Pruning and replacing are mutually
  exclusive: the tree's checkboxes are disabled for this destination.
- **A forced re-index.** The scan keys on path + mtime, so
  `filesystem_cache.db` self-heals on the next scan — but until then it still
  holds the original `patient_name`, `patient_id` and `patient_birth_date`
  ([`db/schema.rs:84`](../backend/filesystem/db/schema.rs#L84)) in
  `%APPDATA%`, and "that folder is anonymized" would be false at rest. The
  worker forces the rescan before it reports done.
- **Write-temp-then-rename**, so a crash cannot leave a truncated file where a
  valid one was.

With new UIDs, "replace" means writing `<new-sop-uid>.dcm` and deleting the file
it came from — a rename — because a file named after a UID it no longer contains
is wrong. With *Retain UIDs* the name is unchanged and it is a true overwrite;
the two are **compatible**, unlike the copies-alongside design this replaced.

`store_instance_object` ([`filesystem/backend_impl.rs:447`](../backend/filesystem/backend_impl.rs#L447))
always writes `<sop-uid>.dcm` into the archive root and cannot target an
original path, so replacement needs its own write path in the filesystem
backend rather than reusing it.

**Another folder** writes `StudyDir/SeriesDir/<new-sop-uid>.dcm` under the
chosen root, with the directory names built from the **anonymized** values — a
folder tree named after the original patient would defeat the tool. When the
target is the tab's own archive root, this is the copies-alongside case and is
refused: use *replace* or pick a different folder.

**Never to a connection.** A remote source offers no push-back destination at
all. Sending an anonymized set *elsewhere* (a research node) is a different
feature and stays in phase 6.

### 9.4 Worker

`app::anonymize_worker` mirrors `create_zip_worker`'s shape: a pool of
`retrieve_parallelism()` threads consuming retrieved files, each running
`Deidentifier::apply` and then either handing the object to
the filesystem backend's in-place write (replace) or writing it to the output folder as
`StudyDir/SeriesDir/<new-sop-uid>.dcm` — directory names built from the
**anonymized** values, since a folder tree named after the original patient would
defeat the tool. One patient per job, so there is no patient level in the layout.
Messages: `Progress { done, total }`, `InstanceDone { old_sop, new_sop, changed }`,
`InstanceError`, `Done(report)`.

For zip output the worker anonymizes into the temp folder and hands the files to
`backend::zip_writer::run_zip` verbatim. The dormant `DeidMode` enum in
[`zip_writer.rs`](../backend/zip_writer.rs) is deleted — the seam is filled by a
pipeline stage, not by a per-file hook.

### 9.5 Tree action

`TreeAction::Anonymize { pi, si: Option, ri: Option, ii: Option }`, added to all
four context menus next to *Create Zip file…*, dispatched in `tree_actions/mod.rs`
to `handle_anonymize` in the new `tree_actions/anonymize_actions.rs` — which is
[`zip_actions.rs`](../app/tree_actions/zip_actions.rs) with a different tab type.

---

## 10. Tests

All machine-independent, on synthetic in-memory objects — no fixture paths, per
the workflow rule in CLAUDE.md.

| # | Test | Asserts |
|---|---|---|
| 1 | `table_parses` | row count in range, no unparsed action codes |
| 2 | `table_anchors` | PatientName=Z, PatientID=Z, StudyInstanceUID=U, InstitutionName=X, PatientSex retained under *Retain Patient Characteristics* |
| 3 | `compound_actions` | `X/Z`→Z, `Z/D`→D, `X/Z/U*`→U |
| 4 | `masked_patterns` | `(6000,4000)` and `(6012,4000)` both match `(60xx,4000)` |
| 5 | `nested_recursion` | an `X` attribute inside two levels of sequence is removed |
| 6 | `uid_consistency` | the same source UID in two objects maps to the same new UID; a `ReferencedSOPInstanceUID` inside a sequence follows its target |
| 7 | `uid_exclusions` | `1.2.840.10008.*` values and `(0008,0016)` untouched |
| 8 | `uid_determinism` | same seed ⇒ same output; different seed ⇒ different |
| 9 | `date_shift_keeps_deltas` | two studies 30 days apart stay 30 days apart; `TM` untouched; an unparsable date survives with a warning |
| 10 | `birth_date_year_only` | `19740312` → `19740101` |
| 11 | `private_removed` | odd-group elements and their creators gone, including nested; `RetainSafe` keeps a listed block |
| 12 | `rule_parser` | every grammar form of §6.1; `:n` binds to its own step (the two §6 example paths resolve to different targets in a two-level fixture); an index on the leaf is rejected; `:*`, comments; each malformed form rejected with a line number |
| 13 | `rule_precedence` | a rule setting `(0010,0010)` overrides the profile's `Z` |
| 14 | `rule_creates_missing` | leaf creation, one-item sequence creation, `:*` on a missing sequence is a reported no-op |
| 15 | `provenance_stamp` | `(0012,0062)=YES`, method code sequence matches the enabled options, `(0400,0561)` absent |
| 15a | `unclaimable_settings_claim_nothing`, `each_deviation_voids_the_claim`, `stale_claim_is_removed_not_left_standing`, `covered_options_still_claim_the_profile` | a run that does not implement the profile writes no `(0012,0064)`, removes a stale one, stamps `NO`, and names what it kept; runs using real options still claim `YES` + their codes |
| 16 | `meta_follows_sop_uid` | `media_storage_sop_instance_uid` equals the new `(0008,0018)`; source AET cleared |
| 17 | `roundtrip` | write + re-read a de-identified object; nothing lost, no PHI tag survives from a PHI-rich fixture built in code |
| 18 | `report_has_no_values` | the report struct carries tags and lengths only |

`cargo build`, `cargo clippy --all-targets`, `cargo test`, then the manual GUI
checklist (§13).

---

## 11. Phasing

| Phase | Deliverable | Reviewable on its own |
|---|---|---|
| 0 | `backend/scope_fetch.rs` + `app/scope_fetch_worker.rs` + `ui/scope_tree.rs`; *Create Zip* migrated, behaviour unchanged | yes — pure refactor |
| 1 | Generator + `part15_e1.csv` + `profile.rs` + engine core (steps 3, 8, 9 of §8) + tests 1–5, 15–18 | yes — headless |
| 2 | `uids.rs`, `dates.rs`, `private.rs`, identity overrides + tests 6–11 | yes — headless |
| 3 | `rules.rs` + tests 12–14 | yes — headless |
| 4 | `TabContent::Anonymize`, tab, worker, tree action, the three destinations of §9.3 — **implemented** | first GUI-visible phase |
| 5 | Saved profiles and run-report export — **implemented**. *Preview via the diff viewer* and *burned-in / SR warnings* were **cancelled**, not deferred | |
| 6 | *Optional:* send an anonymized set to a **different** connection (reuse the Trans-Move destination picker and `store_shard`); multi-patient batch scope; Table E.3-1 safe-private list; `C` clean-descriptors beyond plain removal | |

Phases 1–3 are the engine and are fully testable without any UI, which is where
the correctness risk sits.

---

## 11.1 Deviations in phase 4 (as built)

1. **The scope-open path is shared, not copied.** Seeding the tree and starting
   the fetch is `DicomBrowserApp::prepare_scope_fetch`
   ([`tree_actions/scope_open.rs`](../app/tree_actions/scope_open.rs)); *Create
   Zip* was migrated onto it in the same change, so `zip_actions.rs` went from
   203 lines to 44 and the two tabs cannot drift apart.
2. **Folder and zip output use the shared store layout**, not a hand-built
   `StudyDir/SeriesDir`: `relative_dirs(StoreLayout::PatientStudySeries, …)`
   from [`dicomhelper/store_layout.rs`](../dicomhelper/store_layout.rs), which
   plan-34 introduced after this plan was written. An anonymized folder
   therefore looks like every other export. The parts are filled from the
   *anonymized* identity (`Deidentifier::replacement_identity`), and the study
   and series descriptors are deliberately left empty so the folder names fall
   back to the (already replaced) UIDs rather than leaking a description the
   object no longer carries.
3. **The anonymize pass is single-threaded.** Retrieval already ran in parallel;
   what is left is parsing and rewriting the same files, and the *replace* path
   deletes as it goes, which is far easier to reason about in order.
4. **The zip destination stages into a temp folder** and hands the files to the
   existing `run_zip`, so both file destinations produce byte-identical trees.
5. **`AnonymizeRequest` carries the temp-folder guard.** The worker reads the
   retrieved copies, so closing the tab mid-job must not delete them underneath
   it — the guard travels with the request rather than being held only by the
   tab.

---

## 12. Settled decisions

No open questions — these were resolved while the plan was written and are
recorded here so the reasoning is not re-litigated during implementation.

| Decision | Where |
|---|---|
| `:n` binds to the step it is written on, never to the step that follows; the leaf step is never indexed (an index there is a parse error); an omitted index means every item | §6.1 |
| Destinations follow the source: replace / other folder / zip for a folder, download / zip for a connection; never a push back to a remote archive | §9.3 |
| **No destination is pre-selected**; the run button is disabled until one is chosen, because one of them destroys the source data | §9.3 |
| *Replace the originals* overwrites the files the job read — the copies-alongside design was dropped, because leaving the same patient in the tree twice (identified and not) is its own hazard | §9.3 |
| Replacing requires the **full scope**, a confirmation, a forced re-index (the SQLite cache holds patient name/id/birth date until rescanned) and write-temp-then-rename | §9.3 |
| Replacing and *Retain UIDs* are **compatible**; with new UIDs a replace is a write-and-delete rename, since a file named after a UID it no longer contains is wrong | §9.3 |
| One patient per job; batch scope is a phase-6 addition that only needs a numbering policy | §1.2, §7 |
| Compound table actions resolve to the least destructive alternative that still de-identifies (`X/Z`→Z, `Z/D`→D, `X/Z/U*`→U) | §3.2 |
| The Table E.1-1 CSV is compiled in, not read from the working directory | §2 |
| A saved profile keeps the UID seed by choice: the save row offers *Save the UID seed*, and seeded profiles are marked with a key — it is what links a follow-up study to an earlier run, and linkage material at rest | §7 |
| The run report is **aggregated**, one row per `(tag, action)`, and therefore carries no UID map; only failed instances are named | §8 |
| The run report is Markdown, not CSV — its audience is a person, and its table pastes into a spreadsheet anyway | §8 |
| A conformance claim is stamped only when it is true: retaining all private attributes or the real birth date has no PS3.15 option, so those runs write no `(0012,0064)`, remove any stale one, and stamp `(0012,0062) = NO` | §8 |

---

## 13. Manual GUI checklist (phase 4+)

1. Right-click a patient / study / series / instance → **Anonymize…** opens a tab
   at each level; the scope tree fills in and instances brighten as they arrive.
2. Preset *Full de-identification* → run to a folder → open the output as a
   filesystem connection: Patient Name/ID replaced, UIDs changed, dates gone,
   private tags gone, `(0012,0062)` present in the attribute viewer.
3. Switch to *Research* → run again: dates shifted by a constant, patient sex and
   age retained, UIDs still changed.
4. Set Dates → *Shift to anchor* with a date; run over two studies of one patient
   and confirm the interval between their StudyDates is unchanged.
5. Enter a rule `(0008,1030)=Anonymized Study` and one `-(0008,0080)`; the output
   shows both applied over the profile.
6. Enter a malformed rule; the run button disables and the offending line is
   marked.
6a. **Saved profiles**: configure settings and rules, *Save as…* a name; the
   combo lists it under *Saved profiles*; reopen the tab (or open a second one)
   and pick it — every setting and every rule line comes back. Editing any
   setting drops the profile name from the combo. *Delete* removes it.
6b. **Seeded profiles**: with a UID seed set, *Save as…* offers *Save the UID
   seed*; a profile saved with one is marked 🔑 in the list, and two runs from
   it map the same original UIDs to the same new ones. Saved with the box
   cleared, the profile has no 🔑 and each run draws a fresh seed.
7. **No destination chosen**: the Anonymize button is disabled and says why.
8. **Folder source, replace**: run on a full study of a folder connection. The
   confirmation names the folder and the file count. Afterwards the tree
   refreshes on its own and shows exactly one patient, anonymized; the file
   count is unchanged and no original file remains. Re-opening the folder in a
   new tab shows no original patient name — including straight after, with the
   SQLite cache still warm.
9. **Folder source, replace, pruned selection**: the scope checkboxes are
   disabled for this destination, so a subset cannot be replaced.
10. **Folder source, replace with Retain UIDs**: allowed, file names unchanged.
11. **Connection source** (DIMSE or DICOMweb): only *Download to folder* and
    *Zip* are offered — no replace. Download a full study: the folder tree
    carries no original patient name, the file count matches the selection, and
    re-opening that folder as a filesystem connection shows the anonymized
    patient.
12. Run to a **zip**: the archive opens and its contents match the download run.
13. Anonymize an RT set (CT + RTSTRUCT + RTPLAN + RTDOSE) in one job, open the
    output as a filesystem connection, and open the MPR viewer with structures —
    the references still resolve, which is the real proof of §4.
14. Close the tab mid-run: the worker stops and the temp folder is removed.
15. **Honest claims**: with the *Pseudonymize* preset (or any settings that
    retain all private attributes or the birth date) the tab warns before the
    run, and an output object shows `(0012,0062) = NO`, no `(0012,0064)`, and a
    `(0012,0063)` naming what was retained. With *Full* or *Research* it shows
    `YES` and the expected CID 7050 codes.
16. **Run report**: after a job, *Save run report…* writes a Markdown file whose
    attribute table matches what was done (PatientName zeroed in every instance,
    UID attributes remapped), whose options section lists the CID 7050 codes,
    and which contains no attribute values. A job with a failing instance lists
    it under *Failures*; a clean job has no *Notes* or *Failures* heading.

---

## 14. Documentation to update

- `doc/tools.md` — a new **Anonymizer** section (settings, rule syntax, limits).
- `doc/context_menus.md` — the *Anonymize…* entry at all four levels.
- `doc/index.md` — the "What You Can Do" list.
- `doc/dcs/01_overview.md` §1.6 — replace "Not implemented" with the supported
  profile and options, and the explicit list of unsupported clean-* options.
- `doc/dcs/08_security.md` §8.4.4 — the same, in conformance-statement form.
- `doc/menus.md` line 34 and the header of
  [`app/workspace_export.rs`](../app/workspace_export.rs) keep their "workspaces
  are not de-identified" statement — that stays true; add a pointer to the new
  tool.
- `CHANGELOG.md`.
