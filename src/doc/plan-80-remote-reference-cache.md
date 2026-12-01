# Plan 80 — References for remote archives (reference cache)

## Goal

A folder connection shows, below each instance, what it references and what
references it (`show_instance_references` in `ui/tree_view.rs`), backed by the
`instance_references` table of `filesystem_cache.db`. A DIMSE or DICOMweb
connection shows nothing there: C-FIND and QIDO do not return references, and
retrieving everything to find them is not an option.

Show references on remote connections too, **without a bulk retrieval**, by
remembering every reference the app comes across anyway, and by offering an
explicit, cheap *Index references* action for a patient or study:

- **Passive collection.** Instances the session retrieves anyway (viewer,
  Plan Overview / RT sweep, KOS, download, zip, trans-move, …) have their
  references extracted and stored. So do the reference fields the RT sweep
  already reads off plans, doses, structure sets and KOS, even when it
  resolved them by query and never retrieved anything.
- **Explicit indexing.** References live on the *referring* instance, and those
  are almost always non-image objects (RTSTRUCT, RTPLAN, RTDOSE, REG, SEG,
  KO/SR/PR, RT records, RTIMAGE). A series-level query already tells modality,
  so indexing a patient fetches only those series, header-bounded, never the
  CT/MR stacks. On DICOMweb that is WADO-RS `/metadata`: no pixel data at all.
- **Honest completeness.** A partial list must never look authoritative. The
  tree says whether it shows what was seen so far or a complete index.

Out of scope: anything that *acts* on references for a remote connection:
Delete tree, Select with references (plan-78 Phase 3), the anonymizer's
incoming-reference check (plan-56), FileLocator/Reveal. They stay filesystem-only
(§4.1). "Retrieve everything" is deliberately not a mode: §5 reaches the same
references at a small fraction of the transfer.

## 1. What exists

| Piece | Where | Use here |
|---|---|---|
| Reference extractors (RTSTRUCT, RTPLAN, RTDOSE incl. Plan Overview, RTIMAGE, REG, SR/KO content tree, General/Common Instance Reference) | `backend/filesystem/parser/refs.rs`, dispatch in `parser/mod.rs` `parse_dicom_file` | Take a `DefaultDicomObject`, so they work on objects from any backend. Need to move (§2) |
| Per-modality read depth (stop tags) | `parse_dicom_file` (`TAG_STOP_DEFAULT`, `_RTPLAN`, `_RTDOSE`, `_RTREF`) | Same depths bound the header reads of §5 |
| One decorator in front of every tab's retrievals | `backend/recording_backend.rs` `RecordingBackend` | The passive hook (§3.2); sees cache hits of `CachingBackend` too |
| RT sweep infos with references | `model/rt_bundle.rs`: `RtPlanInfo.referenced_rtstruct_uid`, `RtDoseInfo.referenced_plan_uid/_rtstruct_uid`, `RtStructInfo.referenced_images`, `KosInfo.refs` | Second passive source (§3.3); covers the query-resolved path (plan-57), which never retrieves |
| Reference display interface | `backend/references.rs` `ReferenceQueryable`, `BrowserTab.reference_backend`, `tree_load.rs` `load_references` | Display needs only `references_from/_to` + `study_series_for_sop` (§4) |
| App-level cache conventions | `sqlite_cache` (`open_cache_db`, `archive_key`), `rt_bundle_cache`, `instance_cache`, `archive_tree_cache` | Layout, generations, best-effort failure, maintenance/Clear in `ui/settings_dialog.rs` |
| Background yielding | `backend/activity.rs` (`ArchiveActivity`, background-thread marker) | The indexing worker of §5 yields to foreground retrievals |
| Header-only DICOMweb read | `dicomweb/wado.rs` `fetch_instance_json` (used when the stop tag bounds the transfer) | Makes §5 nearly free on DICOMweb |
| Instance-level query with extra return keys | `DicomBackend::query_instances_with_keys`, plan-57 verdicts in `rt_bundle_cache/query_caps.rs` | Optional query-only probe (§7, Phase 4) |

### Why a gating change is needed

`reference_backend.is_some()` (`has_ref_backend`) gates far more than the
reference display: Delete tree, Create FileLocator, Reveal, Select with
references, the anonymizer's reference check, and whether instance rows can be
expanded at all (`tree_view.rs` ~2109). Plugging a cache-backed
`ReferenceQueryable` into that slot would switch all of them on over partial
data. §4 splits display from authority.

## 2. Shared extractor — `dicomhelper::refs` (refactor, no behaviour change)

Per CLAUDE.md, DICOM-level parsers belong in `dicomhelper`. Move:

- the extractors of `parser/refs.rs` (with their tests), and
- the modality dispatch block of `parse_dicom_file` (the `references.push(…)`
  chain and the `is_known` fallback) as

```rust
pub struct RefGroup { pub sequence_tag: String, pub sequence_name: String, pub refs: Vec<RefTarget> }
pub struct RefTarget { pub sop_uid: String, pub sop_class_uid: String, pub study_uid: String, pub series_uid: String }

/// Every reference `obj` carries, grouped by the sequence that holds it.
pub fn extract_references(obj: &DefaultDicomObject, modality: &str) -> Vec<RefGroup>;
/// How deep a header read must go for `extract_references` to be complete.
pub fn reference_read_depth(modality: &str) -> Tag;
```

`RefTuple` becomes `RefTarget` (named fields instead of a 4-tuple). The
filesystem parser keeps its two-step read (default depth, deeper only for
RTPLAN/RTDOSE/RTIMAGE) but asks `reference_read_depth` for the second stop
tag, so the two can never drift. Existing filesystem tests must pass
unchanged.

## 3. The reference cache — `src/reference_cache/` (new)

Same shape as `rt_bundle_cache`: `mod.rs`, `schema.rs`, `read.rs`, `write.rs`,
`maintenance.rs`, `tests.rs`; `config::cache_dir()/reference_cache.db`; every
operation best-effort (`warn!`, never fails a retrieval or a tree expansion).

Not in `filesystem_cache.db`: there, a row means "the file is on disk", and
delete/closure logic depends on that (same reasoning as `archive_tree_cache`'s
module docs). The filesystem backend keeps its own index as the authority and
does not write here.

### 3.1 Schema

**Edges are facts about immutable objects; locations are facts about one
archive.** A SOP instance's content never changes, so its outgoing references
are true wherever the instance lives: edges are stored once, not per archive.
*Where* an instance lives, and whether it exists at all, is archive-specific,
so locations are keyed by `archive_key` like every other app cache.

```sql
-- One row per referring instance whose references were extracted.
ref_source (
  from_sop_uid   TEXT PRIMARY KEY,
  from_class_uid TEXT NOT NULL,
  modality       TEXT NOT NULL,
  outgoing       TEXT NOT NULL,   -- 'complete' | 'partial'
  origin         TEXT NOT NULL,   -- 'retrieve' | 'rt_sweep' | 'index'
  ref_gen        INTEGER NOT NULL,
  extracted_at   INTEGER NOT NULL
);
ref_edge (
  from_sop_uid TEXT NOT NULL, to_sop_uid TEXT NOT NULL,
  to_class_uid TEXT NOT NULL DEFAULT '',
  to_study_uid TEXT NOT NULL DEFAULT '', to_series_uid TEXT NOT NULL DEFAULT '',
  sequence_tag TEXT NOT NULL, sequence_name TEXT NOT NULL,
  PRIMARY KEY (from_sop_uid, to_sop_uid, sequence_tag)
);  -- + index on to_sop_uid
-- Where an instance was seen on an archive (query answer or retrieval).
ref_location (
  archive_key TEXT NOT NULL, sop_uid TEXT NOT NULL,
  study_uid TEXT NOT NULL, series_uid TEXT NOT NULL,
  sop_class_uid TEXT NOT NULL DEFAULT '', modality TEXT NOT NULL DEFAULT '',
  last_seen_at INTEGER NOT NULL,
  PRIMARY KEY (archive_key, sop_uid)
);  -- + index on (archive_key, series_uid)
-- Completeness of explicit indexing (§5).
ref_indexed_series (
  archive_key TEXT NOT NULL, study_uid TEXT NOT NULL, series_uid TEXT NOT NULL,
  instance_count INTEGER NOT NULL,   -- NumberOfSeriesRelatedInstances when indexed
  ref_gen INTEGER NOT NULL, indexed_at INTEGER NOT NULL,
  PRIMARY KEY (archive_key, series_uid)
);
ref_indexed_patient (
  archive_key TEXT NOT NULL, patient_id TEXT NOT NULL,
  carrier_series INTEGER NOT NULL, ref_gen INTEGER NOT NULL, indexed_at INTEGER NOT NULL,
  PRIMARY KEY (archive_key, patient_id)
);
```

Only UIDs, classes, modality, sequence names and a patient ID go in: the same
kind of data `filesystem_cache.db` already holds locally.

**`REF_GEN`** (like `RT_SCAN_GEN`): bump when `dicomhelper::refs` changes what
it extracts. A `complete` source of another generation counts as `partial`
(its edges are still true, just possibly not all), and indexing rows of
another generation count as missing.

**Write rules.**
- A `complete` extraction *replaces* the source's edges (the object is
  immutable, and this is everything it says). A `partial` one only *adds*
  edges and never downgrades a `complete` source of the current generation.
- `outgoing = 'complete'` only when the object was read at least to
  `reference_read_depth(modality)` (a full object, or a bounded read whose stop
  tag is past it). Anything shallower, and every RT-sweep-derived row, is
  `partial`.

### 3.2 Passive source 1: `RecordingBackend`

Add an optional `ReferenceHarvest` handle (archive key + cache sender) to
`RecordingBackend`, installed by `build_recording_backend` for DIMSE and
DICOMweb connections only.

- **Retrievals** (`record_object`, `record_outcome`, `get_instance_object_until`,
  `get_series_objects_with_total`): run `extract_references` on the object,
  decide `complete`/`partial` from the stop tag as above, file a location row.
  Path-only retrievals (`record_path`) re-open the file to
  `reference_read_depth` only for non-image SOP classes (the file is local by
  then, `record_path` already does a header read).
- **Query answers** (`query_instances`, `query_instances_with_keys`): file
  location rows only. Free, and it makes "available here" and navigation
  work for referenced instances the user never opened.

Extraction runs on the calling worker thread (cheap: header sequences only).
Writes go over a bounded channel to one writer thread that batches them in a
transaction (`instance_cache` has the same pattern). A full channel drops the
batch with a `debug!`: best-effort, and a CT series must never stall on it.

### 3.3 Passive source 2: the RT sweep

The Plan Overview often resolves plans/doses/structure sets by query (plan-57)
or reads them header-bounded, so `RecordingBackend` either never sees them or
sees them too shallow. But the sweep already extracts exactly the links that
matter for RT. Where `rt_bundle_worker` files its infos into
`rt_bundle_cache`, also file them here as `origin = 'rt_sweep'`, `partial`:

| Info | Edges |
|---|---|
| `RtPlanInfo` | plan → `referenced_rtstruct_uid` |
| `RtDoseInfo` | dose → `referenced_plan_uid`, dose → `referenced_rtstruct_uid` |
| `RtStructInfo` | struct → each `referenced_images` (with study/series) |
| `KosInfo` | KOS → each `refs` (with study/series when known) |

Plus location rows for every info (they carry study/series/class). The
conversion is a pure function (`reference_cache::edges_from_rt_infos`), unit
tested. The `rt_bundle_cache` itself is untouched; neither cache reads the
other.

### 3.4 Maintenance

- Retention by `last_seen_at` / `extracted_at`, default 90 days, max 365
  (it is patient-related data; no "forever", as plan-50 §7 argued). Orphaned
  edges (no location on any archive and past retention) are swept with their
  source.
- Settings → caches: stats (sources, edges, archives), *Clear for this
  archive*, *Clear all*.
- A successful delete through this app (plan-15 DICOMweb delete, DIMSE where
  supported) removes the deleted instances' location rows.

## 4. Display path

### 4.1 Split display from authority

```rust
/// What the tree needs to *show* references.
pub trait ReferenceView: Send + Sync {
    fn references_from(&self, sop_uid: &str) -> Result<RefListing, BackendError>;
    fn references_to(&self, sop_uid: &str) -> Result<RefListing, BackendError>;
    fn study_series_for_sop(&self, sop_uid: &str) -> Result<Option<(String, String)>, BackendError>;
}
/// An authoritative index: also safe to act on (closure, delete, anonymize).
pub trait ReferenceQueryable: ReferenceView { fn outgoing_closure(…); }
```

`RefListing { refs: Vec<InstanceReference>, completeness: Completeness }`, with
`Completeness::{Authoritative, Complete { as_of }, Partial { indexed, of }}`.
The filesystem impl always says `Authoritative`.

`BrowserTab` gains `reference_view: Option<Arc<dyn ReferenceView>>`, set for
every connection (`RecordedBackend.reference_view`): the filesystem backend
itself for folders, a `CachedReferenceView { archive_key, cache }` for DIMSE and
DICOMweb. `reference_backend` keeps its meaning and its single writer
(`navigation.rs`, `workspace_restore.rs`).

| Consumer | Uses |
|---|---|
| Instance row expandable, `load_references`, `show_instance_references` | `reference_view` |
| `NavigateToSop` slow path (`remote_open.rs`), KOS content-tree resolution (`kos_refs.rs`) | `reference_view`: navigation runs live queries afterwards (the `archive_tree_cache` rule: cached data is navigational only) |
| Delete tree, FileLocator, Reveal, Select with references, anonymizer ref check | `reference_backend`, unchanged |

### 4.2 `CachedReferenceView`

- `references_from(sop)`: edges of the source; `available` = the target has a
  location on *this* archive; `modality` from the location, else from the SOP
  class (as today). Completeness: `Complete` if the source is `complete` at the
  current generation, else `Partial`; no source row at all → empty `Partial`
  ("not seen yet"), which is different from "no references".
- `references_to(sop)`: every edge pointing at `sop`, referrer study/series
  from its location on this archive (the same "repurposed `to_study`" contract
  the filesystem impl has, see `tree_view.rs` ~2349). A referrer known only
  from another archive is listed, not available, hover "seen on another
  archive". Completeness: `Complete { as_of }` only if the instance's patient
  has a current `ref_indexed_patient` row, else `Partial`.
- `study_series_for_sop`: the location on this archive.

### 4.3 Tree

`show_instance_references` keeps its layout and adds one weak line per
direction when the listing is not `Authoritative`:

- *"from instances seen so far: index this patient for a complete list"*
  (Partial), or *"indexed 3 days ago"* (Complete).
- Hover wording `"(not available locally)"` becomes "(not seen on this
  archive)" for remote listings.
- A `TaskResult` that indexing (§5) finishes clears `instance_refs` for the
  affected browser tab, so open nodes reload.

Study/series rows are not annotated in this plan (§8 O3).

## 5. Explicit indexing — *Index references*

Context menu on a **patient** (primary) and a **study** row of a DIMSE/DICOMweb
connection; also in the tree's *Actions* menu.

The patient is the right unit: incoming references cross studies (a REG to
another study, a plan referencing a structure set elsewhere), so only a
patient-wide run can mark incoming lists complete. A study run marks its own
series indexed (outgoing complete) and leaves the patient `Partial`.

**Worker** (`app/reference_index_worker.rs`, runs as background work, so
`ArchiveActivity` makes it yield to foreground retrievals):

1. Live `query_series` for every study of the patient (the tree's studies,
   re-queried, never the cached tree).
2. Pick **carrier series**: modality in RTSTRUCT, RTPLAN, RTDOSE, RTRECORD,
   RTIMAGE, REG, SEG, KO, SR, PR, or any series whose instances' SOP classes
   are outside image storage (`backend::is_image_storage`). Skip a series with
   a current `ref_indexed_series` row whose `instance_count` still equals the
   fresh `NumberOfSeriesRelatedInstances` (immutable objects: nothing new to
   read).
3. `query_instances` per carrier series (files locations), then
   `get_instance_objects(items, Some(reference_read_depth(modality)))`, the
   batch path, so retrieve mode and parallelism apply. DICOMweb: header-only
   `/metadata`. DIMSE: the full object crosses the wire, parsing is bounded.
4. File each object as `origin = 'index'`, `complete`, then the
   `ref_indexed_series` row, finally `ref_indexed_patient` (carrier series
   count) when the whole patient succeeded. A cancelled or partly failed run
   writes series rows only for what finished.
5. Progress in the status bar ("Indexing references: 4 / 11 series"),
   cancellable, result `TaskResult::ReferencesIndexed { browser_id, … }`
   addressed by browser tab id.

Known, accepted gap: image series also carry references sometimes (derived
images: Source Image Sequence; secondary captures). They are not indexed:
reading every CT header to find them is the bulk retrieval this plan avoids.
They still arrive passively when such images are retrieved.

Cost note for the confirmation line in the menu hover: DICOMweb ≈ one metadata
request per carrier instance; DIMSE pays the full size of carrier objects
(SEG and RTDOSE can be large). For DIMSE the action opens a one-line
confirmation with the carrier instance count from step 2 before step 3.

## 6. Phases

**Phase 1: shared extractor.** §2 only. Pure refactor; the filesystem suite is
the proof.

**Phase 2: cache + passive collection + display.** §3 (both passive sources),
§4. After this, remote trees show what the session has seen, clearly marked
partial.

**Phase 3: Index references.** §5, with completeness rows and the
`Complete { as_of }` display.

**Phase 4 (optional).**
- DIMSE query-only probe: ask `query_instances_with_keys` for the reference
  sequences of a carrier kind (some archives, e.g. dcm4chee, return sequence
  return keys), verified once per archive against a header read and stored as
  a verdict (the plan-57 mechanism, its own kind in `rt_query_caps` or a
  table here). Verified → step 3 needs no retrieval on that archive.
- DICOMweb auto-index on study expansion, opt-in setting, study scope.

## 7. Tests

Machine-independent, no fixture paths:

- `dicomhelper::refs`: the moved extractor tests; `reference_read_depth` per
  modality matches the depths `parse_dicom_file` used before.
- `reference_cache`: complete replaces / partial adds / partial never
  downgrades complete; a generation bump turns complete into partial; location
  scoping (an instance seen on archive A is not available on B, but its edges
  still show); retention sweep; clear per archive leaves other archives'
  locations and the shared edges they need.
- `edges_from_rt_infos` over hand-built infos.
- `CachedReferenceView`: "not seen yet" vs "no references"; incoming
  completeness flips only with a patient row of the current generation;
  incoming referrer from another archive is listed and not available.
- `RecordingBackend` with a fake inner backend: a full object files a complete
  source, a too-shallow `get_instance_object_until` files a partial one, a
  query answer files locations only, a filesystem connection files nothing.
- Index worker against a fake backend: only carrier series are retrieved,
  with the right stop tag; an unchanged series is skipped on a second run; a
  cancelled run writes no patient row.

### Manual checklist (user)

1. DICOMweb: open a patient with an RT chain, expand an RTDOSE instance before
   anything was opened → "no references seen yet" style partial line.
2. Open the Plan Overview for that patient, expand the dose again → plan and
   structure set listed (partial), double-click the plan → tree navigates.
3. *Index references* on the patient → progress, then the CT slice shows
   "Referenced by: RTSTRUCT" and the dose shows its complete outgoing list,
   "indexed just now".
4. Same on DIMSE: confirmation with instance count first, then the same result.
5. Restart the app, reconnect → references still there, still marked.
6. Folder connection: references, Delete tree, Select with references
   unchanged; no "partial" lines.
7. Remote connection: Delete tree / Select with references / FileLocator still
   not offered.
8. Settings → Clear reference cache for the archive → lists go back to
   partial/empty.

## 8. Open questions

- **O1** Passive collection default on or opt-in? Recommendation: on (UIDs
  only, bounded retention, Clear button), unlike the instance cache, which
  stores whole objects.
- **O2** Could this cache later back plan-78 Phase 3 (Select with references on
  remote)? The walk would read edges here first and retrieve only sources
  missing or `partial`, filling the cache as it goes. But acting on it needs
  the completeness model to be trusted first. Decide after Phase 3.
- **O3** Annotate study/series rows ("3 incoming references from other
  studies")? Needs aggregate queries over `ref_edge` × `ref_location`; cheap,
  but a UI decision.
- **O4** FHIR connections: `ImagingStudy` carries no references; no view for
  now.
