# Plan 68 — Extra return keys at every query level

Status: **proposed.** Split out of plan-67 (it was that plan's phase 4,
"extra instance-level return keys").

The browser asks each archive a fixed set of return keys per level. Users want
to see and search attributes outside that set: a study's *Referring
Physician's Name*, a series' *Manufacturer* or *Protocol Name*, an instance's
*RT Plan Label* or *Acquisition Date*. Plan-67 §6 only covered the instance
level. But many useful attributes live at the study or series level, and
asking for them there costs one query per study or series, not one per
instance. This plan covers all four levels.

| Phase | Delivers | Depends on |
|---|---|---|
| 1 | Per-connection key lists per level, edited in the connection settings | — |
| 2 | DIMSE and DICOMweb ask for the keys; the answers reach the model | 1 |
| 3 | Stale data: cache snapshots and trees loaded before a key change | 2 |
| 4 | Search, Query Attributes, and the selection tab show the keys | 2 |
| 5 | "Not returned by archive" vs. a real empty value | 2 |

---

## 1. Current state

### 1.1 What each level asks for

| Level | Call | Return keys |
|---|---|---|
| Patient | (part of the STUDY query, Study Root) | fixed: name, ID, birth date, sex |
| Study | `query_studies*` | fixed |
| Series | `query_series` / `query_series_stream` | fixed (DICOMweb: plus `includefield` SeriesDate/Time) |
| Instance | `query_instances` | fixed, plus per-modality optional keys |
| Instance | `query_instances_with_keys` (plan-57) | fixed + a caller template; DIMSE: only when `rt_metadata_query` is not `Off`; filesystem/FHIR: `Ok(None)` |

Whatever the archive returns lands in `Patient/Study/Series/Instance.attributes`.
The *Query Attributes* panel shows these attributes, and search matches against
them (`app/search.rs`).

### 1.2 Caching

- `CachingBackend` passes every query straight through (it caches files, not
  answers). Nothing changes there.
- The **archive tree cache** (`archive_tree_cache/`, plan-46) stores patient
  and study rows with their `attributes` JSON and paints a tree from the last
  snapshot before the live query answers. A snapshot written before the key
  list changed has no extra attributes.

### 1.3 Search

Search loads every series list and instance list in its scope that isn't
loaded yet, then matches over what is in the model. It never re-queries data
that is already loaded.

---

## 2. Decisions

**D1. Keys per connection and per level.** Archives differ in which optional
keys they support and at which level they index them. Each connection gets
four lists: patient, study, series, instance. The user chooses the level. Many
attributes can't be assigned a level from the dictionary: *Manufacturer* is
an equipment attribute, and archives index it per series or per instance.

**D2. The keys go into the normal queries.** The keys are added to every
query at that level: the top-level query, the series list, the instance
list, and search and scope fetches. There is no separate "query with extra
keys" pass. The model then always holds them, and search, Query Attributes
and the selection tab need no extra plumbing. The cost is a few more bytes
per answer, and the user controls the list.

**D3. Patient keys go in the STUDY-level query.** The app queries Study Root.
Patient-level keys are requested in the STUDY identifier, as name and ID are
today. They are merged into `Patient.attributes` from the first answer per
patient.

**D4. Return keys only.** Matching (server-side filtering on these keys) is
out of scope. If it's added later, results must be re-checked on the client,
because archives may ignore filters they don't support.

**D5. Instance keys no longer need the RT setting.** The template mechanism
of `query_instances_with_keys` is reused for the keys. The gate becomes "RT
setting on, *or* a non-empty instance key list". With D2, though, the
instance keys mostly travel in plain `query_instances`, so the gate only
matters for plan-57's RT path.

---

## 3. Phase 1 — Configuration

- `Connection` (`config/connections.rs`) gets `extra_keys: ExtraKeys { patient,
  study, series, instance: Vec<Tag> }`, serialised as tag strings
  (`"0008,0070"`), default empty. Old `connections.toml` files load unchanged.
- Connection settings: one list per level, with add, remove and reorder. Add
  opens `AttributeLookupDialog` in picker mode (`picker_id`).
- Validation:
  - refuse the identifier/UID keys the level already sends;
  - refuse PixelData and other bulk tags;
  - warn on a tag that the standard places at a deeper level than the one
    chosen (PS3.4 C.6 key tables): allowed, but flagged.
- Sequences: v1 takes **top-level tags only**. Nested paths (plan-57
  templates) are a follow-up.
- Only DIMSE and DICOMweb connections show the editor. Filesystem and FHIR
  show a note (§8).

### Tests
- Round-trip of `ExtraKeys` through TOML, including an old file without it.
- Validation: refused UID key, refused bulk tag, warning for a deeper-level tag.

---

## 4. Phase 2 — Asking for the keys

### 4.1 DIMSE (`backend/dimse/`)
Each identifier builder (study, series, `instance_identifier`) appends the
level's keys as empty elements of their dictionary VR. A key already in the
fixed set is skipped, so a user key can't duplicate a fixed one. The answer
parsers keep every returned element in `attributes`. Check that they don't
filter to a known list today; if they do, they must stop for extra tags.

### 4.2 DICOMweb (`backend/dicomweb/`)
Each QIDO call adds one `includefield` per key (reuse
`qido::includefield_paths` for the instance template). `includefield=all`
isn't used, because it can be expensive on some servers.

### 4.3 Wiring
The backend gets the key lists from its connection config at construction,
as `rt_metadata_query` already does. Changing the lists rebuilds the backend
on the next connect (the existing path for config changes). No trait change
is needed.

### 4.4 Refusals
An archive may fail a query with an unknown key instead of ignoring it (some
SCPs answer 0xA900 / 0xC000-class). Then:
- the query fails with a message naming the level's extra keys as the likely
  cause;
- no silent retry without them, because that would hide the misconfiguration.

*Open question O1:* should one retry without the extra keys happen
automatically, with a warning in the status bar? That makes the browser
usable at once. The price is a second round trip on every query until the
user fixes the list.

### Tests
- The identifier builders with keys: present once, empty, correct VR; a fixed
  key isn't duplicated.
- QIDO URL building: one `includefield` per key per level.
- Answer parsing keeps an unknown tag in `attributes`.

---

## 5. Phase 3 — Stale data

Data loaded before the key list changed doesn't have the new keys.

- **Archive tree cache:** add the key-set hash to `archive_snapshot` (schema
  bump). A snapshot with a different hash is still painted, since it is only
  a preview, but its rows are marked to be refreshed by the live query, the
  same as rows from an expired snapshot (plan-46).
- **Live tree:** after a key change, the next connect re-queries anyway (new
  backend, §4.3). Nothing extra is needed.
- **Search:** with D2 every loaded node was loaded with the current keys, so
  "search skips loaded series" stays correct. That's the main gain over
  plan-67 §6, where search would have had to re-query every loaded series.

### Tests
- Snapshot written with key set A, read with key set B → marked for refresh.

---

## 6. Phase 4 — Showing the keys

- **Query Attributes** already lists `attributes`. Extra keys get a small
  marker ("extra key"), so users can tell them from the fixed set.
- **Search** matches them with no change. Its match reason (plan-67 §5.1)
  names them.
- **Selection tab / `ScopeTree`:**
  - the seeds (`seed_study`, `seed_series`, `InstanceSeed`) gain `extra:
    Vec<DicomAttribute>`;
  - instance rows get one column per instance key; study and series rows
    show their keys as a dimmed suffix (`Manufacturer = X · Protocol = Y`),
    with the full values on hover;
  - the scope-fetch worker fills them from the answers;
  - `results_tree` and `picked_tree` fill them from the model.
- **Main tree labels:** unchanged in v1. A per-level "show in tree" toggle is a
  follow-up.

### Tests
- `ScopeTree` seeded with extras shows them, and `checked_subset` keeps them.
- `results_tree` copies a series' extra attributes into its row.

---

## 7. Phase 5 — "Not returned" vs. empty

An archive that doesn't support a key either leaves it out or returns it
empty. Neither can be told apart from a real empty value in a single answer.

- Per query (one study list, one series list, one instance list): a key that
  is absent or empty in **every** answer is recorded as *not returned* for
  that list. The record is per parent: on `Study` for its series keys, on
  `Series` for its instance keys, on the browser tab for study and patient
  keys.
- The UI shows "not returned by archive" for that key there, instead of a
  blank cell or a missing row.
- A key that is empty in some answers and filled in others counts as
  returned, and its empties are real.

### Tests
- Every answer empty → not returned; one filled → returned.

---

## 8. Not covered / follow-ups

- **Filesystem backend:** the index has fixed columns
  (`filesystem/db/schema.rs`). Extra keys would need headers read on demand,
  stopping before PixelData, or extra index columns. Separate plan.
- **FHIR:** ImagingStudy has its own fields; not applicable.
- **Nested sequence keys** (plan-57 templates) in the settings editor.
- **Matching keys** (D4), which would also make multi-patient search
  practical (plan-67 O3).
- **Showing extra keys in the main tree's labels.**

---

## 9. Manual test checklist (GUI, user)

1. DIMSE connection: add series key *Manufacturer* (0008,0070) and instance key
   *Acquisition Date* (0008,0022), then reconnect. Query Attributes shows both,
   marked as extra.
2. Search for the manufacturer's name in a patient → the series hit, with the
   reason "Manufacturer = …".
3. *Select instances…* on a study → series rows show the manufacturer;
   instance rows have an *Acquisition Date* column.
4. DICOMweb connection, same keys → same results. The server log shows the
   `includefield` parameters.
5. A key the archive doesn't support → "not returned by archive", not blank.
6. Open a connection whose tree is painted from an older snapshot → the
   rows refresh once the live query answers.
7. An old `connections.toml` without the new field loads, and every query
   behaves as before.
