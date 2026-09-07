# Plan 37 — RT Bundle cache (persisted RT discovery across sessions)

## Goal

"View RT Data" should open **instantly** on a scope it has seen before, and then spend
network/disk work only on RT objects that are genuinely **new since the last scan** —
including the awkward cases: a new RTPLAN for an RTSTRUCT that was already known, a
plan that shows up for a bundle that previously held only RTSTRUCT + RTDOSE, a new
RTDOSE for an existing plan, or an instance that has since been deleted.

This is the RT-side counterpart of plan-31's preview cache, and it reuses that plan's
central idea: **cache only the expensive part, re-query the cheap part on every open.**

---

## Why this is worth more than the thumbnail cache

`rt_bundle_worker` does two very different kinds of work per open:

| Step | Cost | Cacheable? |
|---|---|---|
| `query_series` per study | one C-FIND/QIDO/SQLite query | no — this *is* the freshness check |
| `query_instances` per RT series | one C-FIND/QIDO/SQLite query | no — same |
| `get_instance_object(s)` per RTPLAN / RTSTRUCT / RTDOSE | **retrieval of a whole SOP instance** | **yes — this is the whole point** |

The retrieval step is bounded by a stop tag (`TAG_STOP_RTSTRUCT`, `TAG_STOP_RTPLAN`,
`TAG_STOP_RTDOSE`), but that bound is a **parsing** bound, not a **transfer** bound.
`DicomBackend::get_instance_object_until`'s own doc says so
([backend/mod.rs:219-246](../backend/mod.rs#L219-L246)): the default implementation
ignores `stop_tag` because DIMSE C-GET/C-MOVE always transfers the entire object. So on
the backend that matters most:

- an RTSTRUCT with a few hundred ROIs moves its **whole contour payload** over the wire
  so that we can read `(3006,0002)`, `(3006,0008)`, `(3006,0009)` and count
  `(3006,0020)` items — four scalars;
- an RTDOSE moves its **whole dose grid** so that we can read the summation type, two
  reference sequences and the geometry tags for `dose_extent_mm`.

For a patient with a handful of plans and per-beam doses this is hundreds of megabytes
transferred, every single open, to produce a few kilobytes of metadata. That is the
thing worth persisting forever.

---

## The one design correction to the brief

> "cache/store the bundle information (Study/Series/Instance UIDs for each of the
> included RTPLAN, RTSTRUCT, RTDOSE instances?)"

Storing the UIDs alone would not help: we would still have to retrieve every object to
recover the labels, ROI counts, beam counts, reference links and dose extents. So the
cache stores the **fully extracted per-instance info** — exactly the `RtPlanInfo`,
`RtStructInfo` and `RtDoseInfo` values the worker builds today, UIDs included.

And it stores those **instead of** the assembled `RtBundle` list, not in addition to it.
This is the key decision:

> **Cache the ingredients, never the grouping.**
> Bundle assembly (plan → its RTSTRUCT, dose → its plan or RTSTRUCT, orphan → standalone
> bundle, plus `compute_label`) is a *pure, cheap function* of the three info sets. Re-run
> it from scratch on every open over `cached ∪ newly-fetched`.

Everything the brief worries about then falls out for free, with no incremental
bundle-patching logic:

| Change in the archive | Why re-assembly gets it right |
|---|---|
| New RTPLAN referencing a **known** RTSTRUCT | The plan is fetched (it is new); the RTSTRUCT is a cache hit; assembly claims the RTSTRUCT for the plan's bundle, so no duplicate standalone-RTSTRUCT bundle is produced. |
| Bundle had **only** RTSTRUCT + RTDOSE, a plan appears | Assembly builds the plan bundle first and marks the RTSTRUCT as `rtstruct_claimed_by_plan`; the dose then matches onto that bundle by plan UID (or, failing that, by RTSTRUCT UID). One bundle, not two. |
| New RTDOSE for an existing plan | Only the dose is fetched; it matches the plan's bundle by `referenced_plan_uid`. |
| RTPLAN **deleted** from the archive | Its UID is absent from the live query, so it drops out of the working set; assembly then yields a standalone RTSTRUCT bundle and re-homes the dose. Patching an existing bundle list could not do this correctly. |
| RTSTRUCT replaced by a new one, plans re-pointed | Both the new RTSTRUCT and the re-saved plans are new UIDs → fetched; the old ones vanish from the live set → dropped from the working set. |

Any scheme that stored assembled bundles would need bespoke merge logic for each row of
that table, and the "deleted plan" row is where it would quietly go wrong.

---

## Binding: to the archive, not to the SOP UID — and not to the connection record

The same patient can exist in several archives in genuinely different states: the PACS
holds plan + structure set + three doses, a research node holds only the structure set,
a filesystem export holds a re-anonymised copy of one plan. So a cached row is a
statement about **one archive**, never about a SOP Instance UID in the abstract, and it
is keyed `(archive_key, sop_uid)` throughout.

Three separate things break if the cache is global by SOP UID:

1. **Unretrievable bundles.** Phase 0 paints from the cache before any query runs. A
   global cache would paint, on the research node, a bundle listing a plan and doses that
   node cannot deliver — and every "View RT Plan" / "View RT Dose" click on it would
   fail. A cached row is also a *retrieval address* (`study_uid`, `series_uid`,
   `sop_class_uid`), and those coordinates are only meaningful inside the archive they
   were read from.
2. **Cross-archive cache wiping.** The diff treats "in the cache, absent from the live
   query" as gone. Opening the scope on the partial archive would therefore delete the
   rows the complete archive had filled in, and the next open of the PACS would be a
   full cold scan again. Each archive would keep destroying the other's cache.
3. **UID reuse.** Anonymisers reuse SOP Instance UIDs across datasets — the reason
   `preview_cache::archive_key` exists at all. Same UID, different content, different
   archive.

**Archive identity, not connection identity.** `archive_key` is derived from the
normalised address ([preview_cache/mod.rs:100-125](../preview_cache/mod.rs#L100-L125)),
so two saved connections aimed at the same PACS — one with a JWT, one without, or one
using C-GET and the other C-MOVE — share a cache. That is deliberate: retrieval method
and credentials change *how* an object is fetched and *whether* it is visible, never
what its Structure Set Label or ROI count is. Keying on the connection record instead
would split the cache for no gain and orphan it whenever a connection is renamed. For
DIMSE the called AE title is part of the address (`AET@host:port`), so two AE roots on
one host stay separate, which is what we want.

**Where credentials do intrude**, they affect *visibility*, not content: a narrower
token may see fewer instances of a study that is otherwise visible. That is exactly the
same failure shape as (2), one level down, and it is why the stale rule is a soft
`last_seen_at` rather than an immediate `DELETE` — a row the current session cannot see
is excluded from this run's bundles but survives for the session that can. Only `prune`
(age-based) and an explicit Rescan actually delete.

---

## Decisions

| Question | Decision | Why |
|---|---|---|
| What is cached | Per-SOP-instance extracted info (`RtPlanInfo` / `RtStructInfo` / `RtDoseInfo`) | The only expensive thing; everything else is derived or re-queried. |
| Assembled bundles cached | **No** | Pure function of the infos; re-deriving is free and always correct. |
| Cache identity | `(archive_key, sop_instance_uid)` | Bound to the archive, never global by SOP UID — see *Binding* above. |
| Archive vs. connection record | Keyed by `archive_key` (normalised address), **not** by connection name or config identity | Two saved connections pointing at the same PACS describe the same content and should share; renaming a connection must not orphan its cache. |
| Storage | New SQLite file `rt_bundle_cache.db` in `config_dir()`, new module `src/rt_bundle_cache/` | Mirrors `preview_cache`; different row lifecycle (tiny rows, no blobs, no size-driven LRU). |
| Shared plumbing | Extract `archive_key`, `now_secs`, `soft_fail`, `open_cache_db` into `src/sqlite_cache.rs`; both caches use it | Prevents two copies of the WAL/busy-timeout/soft-fail boilerplate drifting apart. |
| Freshness check | Always re-query `query_series` + `query_instances` for the scope; diff against cached UIDs | The query *is* the refresh, exactly as in plan-31. |
| Stale rows | A cached SOP UID absent from the live set is dropped from **this run's** working set and has its `last_seen_at` left behind; `prune` deletes rows unseen for N days | Immediate deletion lets a narrow or partially-visible view of an archive wipe rows another session legitimately holds. See *Binding* above. |
| Bounding growth | `prune` at startup: other `scan_gen`, then rows unseen for 30 days, then LRU beyond ~66k rows per table | Rows are tiny and blob-free, so age is the meaningful axis, not bytes. |
| A connection is deleted or re-addressed | Its archive's rows are dropped **at once**, in this cache *and* the preview cache | See *Lifecycle* below. |
| Failed retrievals | Cached as an `error` row, **not** auto-retried; a manual **Rescan** clears the scope | A failing heavy retrieval is as expensive as a succeeding one. |
| In-place edits under the same SOP UID | Not detected; covered by **Rescan** | Rare, and cheap to recover from. See *Risks*. |
| Generation | `RT_SCAN_GEN` const, bumped when extraction changes | Same mechanism as `THUMB_GEN`. |

---

## Schema

`src/rt_bundle_cache/schema.rs` — three tables, one per info type, so every column is
typed and non-nullable-by-default rather than a union table of mostly-NULL columns.
All three share the same five identity columns plus the bookkeeping trio.

```sql
-- shared prefix on all three tables:
--   archive_key TEXT NOT NULL
--   sop_uid     TEXT NOT NULL      -- SOP Instance UID (primary key with archive_key)
--   study_uid   TEXT NOT NULL
--   series_uid  TEXT NOT NULL
--   sop_class_uid TEXT NOT NULL
--   state       TEXT NOT NULL      -- 'ok' | 'error'
--   fetch_error TEXT NOT NULL DEFAULT ''
--   scan_gen    INTEGER NOT NULL
--   built_at    INTEGER NOT NULL
--   last_used_at INTEGER NOT NULL   -- LRU: this scope was opened
--   last_seen_at INTEGER NOT NULL   -- the live query still listed this SOP UID

CREATE TABLE IF NOT EXISTS rt_plan (
    <shared prefix>,
    plan_label   TEXT NOT NULL DEFAULT '',
    plan_name    TEXT NOT NULL DEFAULT '',
    plan_date    TEXT NOT NULL DEFAULT '',
    plan_time    TEXT NOT NULL DEFAULT '',
    num_beams    INTEGER NOT NULL DEFAULT 0,
    ref_rtstruct_uid TEXT NOT NULL DEFAULT '',   -- '' == None
    PRIMARY KEY (archive_key, sop_uid)
);

CREATE TABLE IF NOT EXISTS rt_struct (
    <shared prefix>,
    ss_label TEXT NOT NULL DEFAULT '',
    ss_date  TEXT NOT NULL DEFAULT '',
    ss_time  TEXT NOT NULL DEFAULT '',
    num_rois INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (archive_key, sop_uid)
);

CREATE TABLE IF NOT EXISTS rt_dose (
    <shared prefix>,
    dose_comment        TEXT NOT NULL DEFAULT '',
    dose_type           TEXT NOT NULL DEFAULT '',
    dose_summation_type TEXT NOT NULL DEFAULT '',
    ref_plan_uid        TEXT NOT NULL DEFAULT '',   -- '' == None
    ref_rtstruct_uid    TEXT NOT NULL DEFAULT '',   -- '' == None
    ref_beam_number     INTEGER,                    -- NULL == None
    frame_of_reference_uid TEXT NOT NULL DEFAULT '',
    -- extent_mm: all six NULL together == None
    ext_min_x REAL, ext_min_y REAL, ext_min_z REAL,
    ext_max_x REAL, ext_max_y REAL, ext_max_z REAL,
    PRIMARY KEY (archive_key, sop_uid)
);

CREATE INDEX IF NOT EXISTS idx_rt_plan_study   ON rt_plan(archive_key, study_uid);
CREATE INDEX IF NOT EXISTS idx_rt_struct_study ON rt_struct(archive_key, study_uid);
CREATE INDEX IF NOT EXISTS idx_rt_dose_study   ON rt_dose(archive_key, study_uid);
```

`Option<String>` maps to `''`, `Option<i32>` to `NULL`, and `extent_mm` to six REALs
that are NULL as a group — the same "explicit typed columns, no serde" style the preview
cache uses.

### Public API

```rust
// src/rt_bundle_cache/mod.rs
pub const RT_SCAN_GEN: i64 = 1;

/// A retrieval that failed, remembered so it is not paid for again. The series
/// UID is kept because the diff needs it: a cached row is only treated as
/// absent when the query over *its* series actually succeeded.
pub struct FailedScan {
    pub series_uid: String,
    pub message: String,
}

/// Everything cached for one scope, plus the failures we must not retry.
#[derive(Debug, Default, Clone)]
pub struct CachedRtScope {
    pub plans:   HashMap<String, RtPlanInfo>,    // by SOP UID
    pub structs: HashMap<String, RtStructInfo>,
    pub doses:   HashMap<String, RtDoseInfo>,
    pub failed:  HashMap<String, FailedScan>,
}

impl CachedRtScope {
    /// This SOP UID has been scanned before — successfully or not.
    pub fn knows(&self, sop_uid: &str) -> bool;
    /// Which series a cached row belongs to, whatever its state.
    pub fn series_of(&self, sop_uid: &str) -> Option<&str>;
    pub fn all_uids(&self) -> Vec<String>;
}

impl RtBundleCache {
    pub fn open_default() -> Self;
    /// All rows for these studies in this archive. Rows from another
    /// `scan_gen` are filtered out on read, never deleted here.
    pub fn scope_rows(&self, archive_key: &str, study_uids: &[String]) -> CachedRtScope;
    pub fn put_plans(&self, archive_key: &str, infos: &[RtPlanInfo]);
    pub fn put_structs(&self, archive_key: &str, infos: &[RtStructInfo]);
    pub fn put_doses(&self, archive_key: &str, infos: &[RtDoseInfo]);
    pub fn put_failure(&self, archive_key: &str, kind: RtKind, item: &RetrieveRef, msg: &str);
    /// Refresh `last_seen_at` for the SOP UIDs the live query confirmed, and
    /// `last_used_at` for the whole scope. Rows *not* listed are left alone —
    /// they are excluded from this run's bundles but not deleted.
    pub fn mark_seen(&self, archive_key: &str, sop_uids: &[String]);
    pub fn forget_studies(&self, archive_key: &str, study_uids: &[String]); // Rescan
    /// Drop every row for one archive — a connection was deleted or re-addressed.
    pub fn forget_archive(&self, archive_key: &str);
    pub fn stats(&self) -> RtCacheStats;
    /// Deletes rows of another `scan_gen`, rows unseen for `max_unseen_days`
    /// (default 30), and — beyond `max_rows` — the least recently used.
    pub fn prune(&self, max_rows: u64, max_unseen_days: u64);
    pub fn clear(&self);
}
```

Every operation is **best-effort and logged, never fatal** — a broken cache degrades to
today's behaviour ("fetch everything, keep nothing"), exactly like `preview_cache`.

---

## Worker flow

`run_rt_bundle_worker` gains an `archive_key`, a `RtBundleCache`, a `generation` and an
`ignore_cache` flag, and becomes:

```
Phase 0 — instant paint (new)
  cached = cache.scope_rows(archive_key, study_uids)      // one SQLite read
  bundles = assemble_bundles(cached.plans, cached.structs, cached.doses)
  → TaskResult::RtBundlesCached { browser_id, generation, bundles }

Phase A — freshness sweep (cheap, always runs)
  for each study: query_series
  for each RTPLAN/RTSTRUCT/RTDOSE series: query_instances
  → live: RtInstanceLookup (SOP UID → study/series/sop_class/modality)

Diff (pure function, unit-tested) — `ScopeDiff { usable, fetch, unseen }`
  usable = live ∩ known          → reuse, no retrieval
                                   (`known` includes cached *failures*, so a
                                    heavy retrieval that failed is not repaid)
                                 + cached rows whose series query FAILED, held
                                   over rather than reported gone
  fetch  = live − known          → retrieve headers, sorted for determinism
  unseen = cached − live         → dropped from this run's working set only
                                   (no DELETE; `last_seen_at` stops advancing)

Phase 1 — retrieve new RTPLANs, then the RTSTRUCTs in `new`
  cache.put_plans / put_structs  (and put_failure for the ones that fail)
  bundles = assemble_bundles(all plans, all structs, doses known so far)
  → TaskResult::RtBundlesPhase1 { browser_id, generation, bundles }

Phase 2 — retrieve new RTDOSEs
  cache.put_doses / put_failure
  bundles = assemble_bundles(all plans, all structs, all doses)
  → TaskResult::RtBundlesPhase2 { browser_id, generation, bundles }

cache.mark_seen(archive_key, live_uids)   // LRU + liveness
```

Notes on the restructuring this implies:

- **The instance-query sweep moves up front.** Today RTDOSE instances are queried at the
  start of Phase 2 ([rt_bundle_worker.rs:601-611](../app/rt_bundle_worker.rs#L601-L611));
  the diff needs the full live UID set before deciding what to fetch, so all three
  modalities are queried in Phase A. On a cold cache this delays Phase 1 by one C-FIND
  per RTDOSE series — small, and offset by Phase 0 no longer leaving the panel blank.
  The *retrieval* order stays as it is: plans and structures first, doses second.
- **When `new` is empty, Phases 1 and 2 collapse.** Nothing is retrieved; the worker
  sends Phase1 and Phase2 back-to-back from the cached infos. This is the fast path the
  feature exists for: one series query plus one instance query per RT series, and no
  object transfer at all.
- **`assemble_bundles` is extracted, not rewritten.** The logic in
  [rt_bundle_worker.rs:549-743](../app/rt_bundle_worker.rs#L549-L743) moves verbatim
  into a pure function in `src/model/rt_bundle.rs`:

  ```rust
  pub fn assemble_bundles(
      plans:      &[RtPlanInfo],   // in a stable order
      structs:    &HashMap<String, RtStructInfo>,
      doses:      &[RtDoseInfo],   // in a stable order
      struct_uids: &[String],      // every structure set in scope, display order
  ) -> Vec<RtBundle>
  ```

  `struct_uids` is separate from `structs` because claiming and resolving are
  different questions: a structure set a plan references but whose fetch failed
  has a UID and no info, and must still count as claimed so it cannot reappear
  as a duplicate standalone bundle.

  One behavioural change is forced by the move: today the orphan-dose path can *lazily
  fetch* a missing RTSTRUCT (`fetch_rtstruct`, line 729). A pure function cannot fetch.
  Instead the worker resolves that up front — after the diff it knows which RTSTRUCT
  UIDs any plan or dose references, so they are all in `new` or `hit` before assembly
  runs. `fetch_rtstruct` and the lazy `or_else` fallbacks disappear.
- **Ordering must stay deterministic.** `assemble_bundles` sorts nothing; it consumes
  `plans` and `doses` in the order given, and the worker builds those orders from the
  live lookup (sorted by SOP UID, then the existing "restore submission order" step for
  batch results). Without this, a cached open and a cold open would list bundles in
  different orders. The current `HashMap` iteration order already makes this
  nondeterministic across runs — worth fixing here.

### Message and state changes

- `TaskResult::RtBundlesCached { browser_id, update }` — new; mirrors
  `SeriesOverviewRows { replace: true }`. All three phases carry one
  `RtBundleUpdate { generation, bundles, failed }` rather than widening each message.
- `generation: u64` on every RT bundle message, with a `rt_bundle_generation` counter on
  `BrowserTab`. The cache makes this necessary: the instant Phase 0 paint of a *new* run
  can otherwise be overwritten by a slow Phase 2 from a *previous* run on the same
  `browser_id`.
- `RtBundleState` gains `si: Option<usize>` (so Rescan can replay the exact scope),
  `generation: u64`, `from_cache: bool` (so the panel can show a quiet "cached —
  checking for new data…" line while Phase A runs) and `failed_scans`.
- `TreeAction::ViewRtData { pi, si }` gains `ignore_cache: bool` — three call sites
  ([tree_view.rs:586](../ui/tree_view.rs#L586),
  [tree_view.rs:657](../ui/tree_view.rs#L657) pass `false`; a new **↻ Rescan** button in
  the RT Bundles panel header passes `true`, and the handler calls
  `cache.forget_studies(...)` before starting the worker).

---

## Lifecycle: what bounds the database

Three mechanisms, in increasing order of bluntness. Only the last is user-visible.

1. **`prune` at startup** (off the UI thread, alongside the preview cache's):
   rows of a superseded `RT_SCAN_GEN`, then rows no live query has confirmed for 30
   days, then — beyond ~66k rows per table — the least recently used. So the file is
   bounded without anyone doing anything.
2. **`forget_archive`, on a connection being deleted or re-addressed.** The 30-day
   sweep would get there eventually, but that is the wrong answer to the wrong
   question: deleting a saved connection is an explicit *"I am done with this
   archive"*, and these rows hold plan labels, structure-set labels, dose comments and
   UIDs. They should go with it.

   The same hook clears the **preview cache**, where it matters more: those rows hold
   patient ids and *rendered patient pixels*, and that cache has no age sweep at all —
   its only bound is the 512 MB LRU cap, so a removed connection's thumbnails could sit
   there indefinitely.

   Two details keep this from over-reaching:
   - an `archive_key` another saved connection still points at is **kept** — two
     connections may aim at the same server;
   - editing a connection evicts only when the edit changes its `archive_key`. Renaming
     it, or changing its JWT or retrieve method, does not.

   Nothing here is unrecoverable: an archive still reachable ad hoc from the address bar
   simply opens cold once.
3. **Settings ▸ Preview ▸ Clear RT scan cache**, and the panel's ↻ Rescan for one scope.

**Deliberately not done: an orphan sweep** that deletes every `archive_key` matching no
saved connection. The address bar connects to any address typed into it without saving
anything (`resolve_address`), so that sweep would permanently un-cache every archive the
user reaches ad hoc.

---

## Edge cases

| Case | Handling |
|---|---|
| Scope widened (study scan first, then patient scan) | Per-instance rows, so the already-scanned study is all hits and the new studies are all misses. No "was this scope complete?" bookkeeping needed. |
| Study in scope holds no RT objects | Live set is empty for it, cached set is empty for it — nothing to do. No row means "not seen", and no row is also the correct steady state. |
| Retrieval failed last time | The `error` row makes the UID a hit, so it is not retried; the bundle simply lacks that object. Rescan is the escape hatch, and the failure message is surfaced in the panel's tooltip. |
| Backend unreachable on open | Phase 0 still paints the cached bundles; Phase A fails and `RtBundlesError` sets `RtBundlePhase::Error` while the cached bundles stay on screen (today the panel would be empty). |
| Two RT scans racing on one tab | `generation` guards; the older run's results are dropped by the task handler. |
| Same SOP UID in two archives | Different `archive_key`, different row — the archives never see each other's cache. |
| Same patient, one archive complete and one partial | Each archive's rows are independent; the partial one's bundles describe only what it can actually retrieve, and opening it does not degrade the complete one's cache. |
| Same archive reached through two saved connections | One shared `archive_key`, so the second connection opens warm. Correct: the objects are the same objects. |
| A narrower credential sees fewer instances | Those UIDs are simply missing from this run's bundles. `last_seen_at` stops advancing but the rows survive, so the wider session still opens warm. |
| `query_instances` fails for one series | That series contributes nothing to the live set, so its cached instances look stale. Harmless now that stale is soft, but the run must still not *report* them as absent — track which series were successfully queried and diff only within those, so a transient C-FIND failure does not make bundles flicker away and back. |

---

## Implementation steps

1. **`src/sqlite_cache.rs`** — move `open_db` (parameterised by an init closure),
   `now_secs`, `soft_fail` and `archive_key` out of `preview_cache::schema`/`mod`;
   re-point `preview_cache` at them. No behaviour change; `cargo test` must stay green.
2. **`src/model/rt_bundle.rs`** — add `assemble_bundles` as a pure function, moved from
   the worker, plus the scenario tests below. Worker calls it; behaviour unchanged.
3. **`src/rt_bundle_cache/`** — `mod.rs`, `schema.rs`, `read.rs`, `write.rs`,
   `maintenance.rs`, following the `preview_cache` layout. Round-trip tests.
4. **Diff helper** — `fn diff_scope(live: &RtInstanceLookup, cached: &CachedRtScope,
   queried_series: &HashSet<String>) -> ScopeDiff { usable, fetch, unseen }`, pure and
   unit-tested, including the failed-instance-query guard. `unseen` never drives a
   delete — only this run's working set.
5. **Worker rewiring** — Phase 0, the up-front instance sweep, the diff, cache writes,
   deterministic ordering, and removal of `fetch_rtstruct`'s lazy fallbacks.
6. **Messages and state** — `RtBundlesCached`, `generation`, `RtBundleState::{si,
   from_cache}`, `ViewRtData::ignore_cache`, task-handler arms.
7. **UI** — "cached — checking for new data…" hint, ↻ Rescan button, failed-object
   tooltip in the RT Bundles panel.
8. **Maintenance** — extend the startup prune thread in `app/mod.rs` to prune both
   caches; add an "RT scan cache: N object(s) / X MB" line and a "Clear RT scan cache"
   button to the Settings ▸ Preview section next to the thumbnail cache controls.

### Where it landed

| Piece | File |
|---|---|
| Shared cache plumbing, `archive_key` | `src/sqlite_cache.rs` |
| The cache | `src/rt_bundle_cache/{mod,schema,read,write,maintenance,tests}.rs` |
| Pure assembly + its scenario tests | `src/model/rt_bundle.rs` |
| Header extraction (tags, `*_info` builders) | `src/app/rt_bundle_worker/extract.rs` |
| The diff + its tests | `src/app/rt_bundle_worker/diff.rs` |
| The four phases | `src/app/rt_bundle_worker/mod.rs` |
| Starting a run / Rescan | `src/app/tree_actions/rt_bundles.rs` |
| Eviction on connection delete/re-address | `DicomBrowserApp::forget_cached_archives`, `src/app/navigation.rs` |
| Phase handling, generation guard | `src/app/task_handler/rt.rs` |

Two behaviours changed with the refactor, both deliberate:

- **RTSTRUCTs are fetched in one batch.** The old code batched the plan-referenced ones
  and fell back to a serial `fetch_rtstruct` per standalone one. Every structure set was
  fetched either way, so this is the same work through the backend's concurrency policy
  instead of one association each. `fetch_rtstruct` is gone.
- **A structure set whose fetch failed no longer produces an empty bundle.** It used to
  yield a bundle with no plan, no structure set and no doses, labelled "Unknown Bundle".
  Only resolved structure sets are standalone-bundle candidates now; the failure is
  reported in the panel header instead.

Steps 1–4 are behaviour-preserving refactors that can land and be verified on their own;
5–8 are the feature.

---

## Testing

Machine-independent unit tests only (per the repo's workflow rule):

- `rt_bundle_cache`: round-trip for each of the three info types, including
  `extent_mm: None`, `referenced_beam_number: None`, `''`-vs-`None` UID mapping; scoping
  by `archive_key` and by `study_uid`; `scan_gen` filtering on read; `forget_studies`.
- **Archive isolation**: the same SOP UID written under two `archive_key`s yields two
  independent rows, and `scope_rows` for one never returns the other's; a scope opened
  on archive B with a narrower instance list leaves archive A's rows byte-identical.
- `forget_archive` (both caches): drops one archive's rows, failures included, and
  leaves every other archive's untouched.
- `diff_scope`: usable/fetch/unseen partitioning; failed retrievals count as known and
  are not refetched; a series whose instance query failed contributes **no** unseen
  entries; the output lists are sorted.
- `assemble_bundles` — one test per row of the table in *The one design correction*:
  1. plan + known struct → single bundle, no duplicate standalone struct bundle;
  2. struct + dose bundle, then a plan appears → still one bundle, dose attached;
  3. new dose for existing plan → appended to that plan's bundle;
  4. plan removed → standalone struct bundle, dose re-homed by RTSTRUCT UID;
  5. dose referencing neither a known plan nor a known struct → orphan bundle;
  6. two plans referencing the same RTSTRUCT → two bundles sharing the struct info.
- Determinism: assembling the same infos twice yields identical order and labels.

Manual GUI checklist (the user verifies; use the `find-test-data` skill to pick a
patient with RTPLAN + RTSTRUCT + RTDOSE):

1. First "View RT Data" on the patient — note the time to the complete list.
2. Close and reopen — bundles must appear **immediately**, identical in content and
   order, with the "checking for new data" hint appearing briefly and no visible
   retrieval delay.
3. Send/copy one additional RTPLAN referencing an existing RTSTRUCT into the archive,
   reopen — a new bundle appears, the existing ones are unchanged, and only the new plan
   is fetched (check the log).
4. Delete a plan from the archive, reopen — its bundle disappears and its RTSTRUCT/dose
   re-home rather than vanishing.
5. **Two archives, same patient**: open RT Data on a PACS connection with the full set,
   then on a filesystem connection holding only the RTSTRUCT. The second must show only
   the structure-set bundle, and returning to the first must still open warm and
   complete — no cold rescan, nothing lost.
6. Disconnect the archive and reopen — cached bundles still paint, with an error banner.
7. ↻ Rescan — everything is re-fetched.
8. Settings ▸ Preview — the RT cache row shows a plausible size; "Clear RT cache" makes
   the next open a full scan again.

---

## Risks

- **In-place modification under an unchanged SOP Instance UID.** A DICOM instance's
  content is supposed to be immutable for a given SOP UID, but an anonymiser or an
  editing tool can violate that, and this app has both an anonymize tab and a filesystem
  backend whose files can be replaced underneath it. The cache would then serve stale
  labels. Mitigation: Rescan, plus `RT_SCAN_GEN`. Deliberately *not* mitigated by
  hashing or re-fetching, which would defeat the purpose. Worth revisiting only if the
  folder-watch path ([app/folder_watch.rs](../app/folder_watch.rs)) is later extended to
  invalidate cache rows for changed files, which would close the filesystem half of this
  hole cheaply.
- **Cache poisoning by a partial scan.** If `assemble_bundles` runs before every
  referenced RTSTRUCT is resolved, a bundle could be written out with a missing structure
  set — but nothing about the *cache* is wrong there, only that frame's rendering, and
  Phase 2 corrects it. Bundles are never cached, which is what makes this harmless.
- **Refactor blast radius in step 2.** `assemble_bundles` carries the dose→bundle
  matching precedence (plan UID, then RTSTRUCT UID, then orphan) and the
  `rtstruct_claimed_by_plan` set, which is the subtlest part of the current worker. The
  scenario tests above exist mainly to pin that behaviour down *before* the cache is
  wired in.

---

## Addendum: card previews (built on top of this plan)

The RT Bundles panel draws a rendered preview per bundle rather than a glyph box. The
whole feature rests on the observation this plan opens with, taken one step further.

**The pixels are already paid for.** The stop tags bound *parsing*, not *transfer*:
DIMSE's `get_instance_object_until` accepts and ignores `stop_tag` because C-GET always
sends the whole instance, and the DICOMweb backend says the same about WADO-RS
(`src/backend/dicomweb/mod.rs`) — it holds the complete bytes and only bounds the parse.
So a dose grid and a contour payload have crossed the wire by the time `extract` takes
its scalars out of them, and were being dropped. The preview renderer turns them into a
128 px PNG on the way past: **no preview costs a retrieval**, only the milliseconds to
colourise one slice. The filesystem backend is the exception — it genuinely could stop
early on a local file, and now reads to the end of the pixel data instead. That is a
local disk read, and it is the price of previews working on every backend.

Consequently the stop tags widened: `TAG_STOP_RTDOSE` to `(7FE0,0011)` (through Pixel
Data) and `TAG_STOP_RTSTRUCT` to `(3006,0080)` (through ROI Contour Sequence).

**Rendering happens inside the sweep, and only there.** Because this cache exists, a
second open retrieves nothing at all — so a preview generated any later would trigger a
fresh full fetch that discovery already paid for once. `app/rt_bundle_worker/preview.rs`
renders in the `retrieve` callback while the object is in hand, and the PNG goes into the
cache beside the ingredients.

| Piece | Where |
|---|---|
| Renderer (dose wash, outlines, slice geometry) | `src/app/rt_bundle_worker/preview.rs` |
| `rt_preview` table, `PreviewBlob`, `RT_PREVIEW_GEN` | `src/rt_bundle_cache/` |
| Render hooks, outline hand-off between phases | `src/app/rt_bundle_worker/mod.rs` |
| Card drawing, badge strip, texture cache | `src/ui/rt_bundle_viewer.rs` |

Decisions worth keeping:

- **The slice is the one through the dose maximum**, not the geometric middle. The middle
  frame of a dose grid is frequently air or build-up; the maximum is where the plan is
  aimed. Finding it is a scan of bytes already in memory (~20 ms for a 24 MB grid).
- **Dose values are averaged, then colourised.** Downsampling the colours instead would
  blend across palette bands and invent values that belong to no isodose.
- **The palette is `model::default_dose_stops`** — the same wash the MPR viewer paints,
  so a preview is recognisably the plan the user will see when they open it.
- **Outlines are sweep-scoped, never cached.** Phase 1 extracts decimated contours into
  `WorkingSet::outlines`; Phase 2's doses draw from them. The rendered PNG is what is
  worth storing. The consequence is a real (small) gap: a dose that appears when its
  structure set is already cached — and so is never re-parsed — renders without outlines
  until a ↻ Rescan. Caching the geometry to close that would cost far more than the PNG
  it would save.
- **`rt_preview` is outside `TABLES`.** That array is zipped with three column lists in
  `read::scope_rows`; the preview table is the only blob, has its own generation and its
  own row cap (`DEFAULT_MAX_PREVIEWS`), and its rows have no staleness of their own —
  they live and die with the object they were rendered from. It is created with
  `IF NOT EXISTS` like every other table, so an existing cache gains it with no migration.
