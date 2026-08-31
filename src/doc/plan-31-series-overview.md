# Plan 31 — Series Overview (thumbnail tab in the Structure View)

## Goal

A third Structure View tab that answers *"what imaging does this patient have?"* at a
glance: one card per series showing **modality, series description, series date/time,
instance count and a thumbnail** taken from the middle of the series, sorted newest
first.

Where "View RT Data" answers *what treatment objects exist and how do they belong
together*, this answers *what does this patient's imaging look like* — the two are
complementary, and both are patient/study-scoped structural views, so the Structure
View panel is the right home.

## Decisions (agreed up front)

| Question | Decision |
|---|---|
| Trigger | Context-menu action **"Series Overview"** on Patient **and** Study nodes, mirroring "View RT Data". Never fires on a bare selection click. |
| Which series | **All** series. Non-image modalities (RTSTRUCT/RTPLAN/RTDOSE/SR/KO/REG/SEG/PR) get a modality-glyph placeholder and cost no retrieval. |
| Layout | **Reflowing card grid** — thumbnail on top, metadata below; wraps to the panel width, collapses to one column in a narrow drawer. |
| Fetch policy | **Viewport-first, automatic, bounded pool.** Metadata rows paint immediately; thumbnails are fetched for rows near the viewport, newest first, with a Stop button. |

---

## Evaluation of the proposal

### The separate database is the right call — with one correction

A dedicated cache is justified, but it must cache **only the thumbnail**, not the
series list.

- Series metadata (modality, description, date/time, instance count) is *cheap*: one
  series-level C-FIND / QIDO / SQLite query per study, which the RT bundle worker
  already does (`rt_bundle_worker.rs:400-411`). Caching it creates a staleness problem
  for no real gain.
- The thumbnail is *expensive*: it needs an instance-level query plus a full instance
  retrieval plus pixel decode. That is the thing worth persisting forever.

So on every open the overview **re-queries series metadata** (authoritative, fast) and
**joins cached thumbnails onto it** (persistent, slow to produce). This makes the
"quick query through all studies to see whether there are new series" you asked about
fall out of the design for free: the query *is* the refresh, and any series it returns
that the cache has no thumbnail for is simply a row with a pending thumbnail.

The cached metadata columns are still written — but only so cached rows can be painted
*instantly* on open, before the series query returns (and to keep the view usable when
the archive is unreachable). They are overwritten by the live query the moment it
lands. This is a display optimisation, never a source of truth.

### The cache is backend-independent — explicitly not `filesystem_cache.db`

`filesystem_cache.db` is the **filesystem backend's own index**: it exists only for
that backend, is rebuilt by scans, and lives and dies with folder roots. It plays no
part in this feature.

The preview cache is a **new, app-level store that every backend shares** — DIMSE,
DICOMweb, FHIR and filesystem alike. It sits above the `DicomBackend` trait, not
inside any implementation of it: the worker asks whatever `Arc<dyn DicomBackend>` the
browser tab holds for a series list and one instance, and files the resulting
thumbnail under an `archive_key` that identifies *which* connection it came from. A
filesystem connection is just one more `archive_key` among others, with no special
path through the code.

Separate file, separate module, separate schema version, no dependency in either
direction between the two databases.

### Cost model per backend

**Exactly one instance is retrieved per series** — never the whole series. The
sequence per series is: instance-level query (which also yields the true instance
count) → pick the middle SOP Instance UID → retrieve that single instance →
decode one frame. Every backend already supports single-instance retrieval at
IMAGE level; on DIMSE this is `do_cmove_instance` / the C-GET equivalent, both of
which send `QueryRetrieveLevel = IMAGE` with a `SOPInstanceUID` key
(`backend/dimse/cmove.rs:35`), so the PACS transfers one object.

| Backend | Instance list | One instance | Notes |
|---|---|---|---|
| Filesystem | free (SQLite index) | file read + one-frame decode | Fastest path. |
| DICOMweb | QIDO, fast | one WADO-RS instance (later: `/rendered`) | Fast. |
| DIMSE / C-GET | C-FIND per series | one C-GET, one object | Fast; association reuse is the backend's business. |
| DIMSE / C-MOVE | C-FIND per series | one IMAGE-level C-MOVE, one object | Fine per series; the cost is *association setup*, not payload. |

So the per-series payload is trivial everywhere. What remains is **per-series
round-trip overhead**: on a C-MOVE connection each series costs one outbound
association for the C-MOVE-RQ plus one inbound C-STORE — and the C-STORE listener
is already a persistent shared SCP (`run_shared_cmove_scp`), so it is not re-bound
per request. Call it a few hundred milliseconds per series; irrelevant for 20
series, noticeable at 500.

That is the only reason the queue is viewport-first: not because any single fetch is
expensive, but because 500 of them in a row are, and the user only ever looks at
about twelve cards at a time. It is a scheduling decision, not a bandwidth one.

**Pool sizing needs no per-backend special-casing.** `DimseBackend` already
self-throttles through `acquire_assoc_permit()` against the connection's configured
`max_associations` (`config/connections.rs:227`), so a uniform worker pool (default
4, overridable in Settings) simply blocks on that semaphore for DIMSE and runs free
for the others. Respecting an existing mechanism rather than duplicating it.

### Where the PNG lives: BLOB in the index, not a file per thumbnail

The thumbnail is a locally stored PNG either way — the only question is whether each
one is its own file on disk or a BLOB column in the index. An index is needed
regardless, because a thumbnail is only usable together with the facts that validate
it (`instance_count`, `thumb_gen`) and the metadata that lets a cached row paint
before the live query returns. A file-per-thumbnail layout would have to encode those
in the filename (`<archive_hash>/<series_hash>-<count>-<gen>.png`) and recover them by
scanning directories.

BLOB wins here on four concrete points:

- **Size.** Thumbnails are 5–15 KB. SQLite reads blobs below roughly 100 KB *faster*
  than the filesystem does, and without per-file cluster slack — 10 000 thumbnails as
  4 KB-cluster files waste more space than the images occupy.
- **Atomicity.** Four worker threads writing concurrently get transactions for free. A
  file layout needs write-temp-then-rename in every path or a killed process leaves
  truncated PNGs that later decode to garbage.
- **Pruning.** LRU eviction against a size cap is one `DELETE … ORDER BY last_used_at`.
  On files it is a full directory walk with a `stat()` per entry.
- **Operations.** "Clear preview cache" is deleting one file; the cache is one
  artefact to inspect, back up or delete, and it cannot half-exist.

The trade-off is real but points the other way only at larger thumbnails: at 512 px
(~100 KB+) files become the better store. The `preview_cache` API is therefore defined
in terms of *get/put a thumbnail for `(archive_key, series_uid)`* with the storage
kept internal, so this can be revisited without touching the worker or the UI.

### What can go wrong (and the mitigations in this plan)

1. **A growing series.** A study still being acquired gets more instances after the
   thumbnail is cached, so "the middle" moves. → Cache the instance count the thumb was
   built from; a live count that differs invalidates the thumb.
2. **Thumbnail renderer changes.** → `thumb_gen` column; bumping the constant
   invalidates every stored thumbnail without touching the schema.
3. **Unbounded cache growth.** → `last_used_at` + prune-on-open against a size cap
   (default 512 MB), plus a "Clear preview cache" button in Settings.
4. **UID reuse across archives** (anonymisers do reuse SeriesInstanceUIDs). → Key by
   `(archive_key, series_instance_uid)`, not by UID alone. No cross-archive sharing in
   v1.
5. **GPU texture pressure.** 128² RGBA ≈ 64 KB each; 500 series ≈ 32 MB. → Bounded LRU
   of `TextureHandle`s (cap 300), keyed by series UID, dropped on scroll-out.
6. **Decoding a 600-frame multi-frame object to get one frame.** → Use
   `dicom_pixeldata::PixelDecoder::decode_pixel_data_frame(idx)` (present in 0.10), not
   `decode_pixel_data()`.
7. **Index-identity trap** (see CLAUDE.md). → *Every* side-map in this feature is keyed
   by `series_instance_uid`, never by row index. Sorting and filtering are then free
   and cannot desynchronise anything.

---

## Data model

New `src/model/series_overview.rs`:

```rust
pub struct SeriesOverviewState {
    pub rows: Vec<SeriesPreviewRow>,   // sorted newest-first for display
    pub phase: SeriesOverviewPhase,    // QueryingSeries | Ready
    pub scope_label: String,           // "Patient X" / "Study: Thorax 12.03.2026"
    pub pi: usize,                     // patient index in *this tab's* patients
    pub thumbs_done: usize,
    pub thumbs_total: usize,           // image-modality rows only
    pub filter: String,                // free-text filter over modality+description
    pub image_only: bool,              // header toggle
}

pub struct SeriesPreviewRow {
    pub series_instance_uid: String,   // the identity key for every side-map
    pub study_instance_uid: String,
    pub study_description: String,
    pub modality: String,
    pub series_number: String,
    pub series_description: String,
    pub series_date: String,           // raw DA
    pub series_time: String,           // raw TM
    pub instance_count: Option<usize>,
    pub thumb: ThumbState,
}

pub enum ThumbState {
    /// Non-image modality — render the modality glyph, never fetch.
    NotApplicable,
    /// Waiting in the queue / not yet requested.
    Pending,
    Loading,
    /// PNG bytes, decoded to a texture lazily by the UI.
    Ready(Arc<ThumbImage>),           // { png: Vec<u8> or rgba, w, h }
    Failed(String),
}
```

Sort key: `(series_date, series_time)` → fall back to `(study_date, "")` → missing
sorts last. Descending. Parse leniently (`YYYYMMDD`, `HHMMSS.FFFFFF`), per the
conventions in CLAUDE.md — a malformed date warns and sorts last, never panics.

---

## The preview cache

New module `src/preview_cache/` (crate-root sibling of `workspace/`, because it is
cross-backend and app-level, not part of any one backend), structured like
`backend/filesystem/db/`: `mod.rs`, `schema.rs`, `read.rs`, `write.rs`, `maintenance.rs`.

File: `config_dir().join("series_preview.db")`.

```sql
CREATE TABLE IF NOT EXISTS series_preview (
    archive_key          TEXT NOT NULL,
    series_instance_uid  TEXT NOT NULL,
    study_instance_uid   TEXT NOT NULL,
    patient_id           TEXT NOT NULL,
    modality             TEXT NOT NULL,
    series_number        TEXT NOT NULL,
    series_description   TEXT NOT NULL,
    series_date          TEXT NOT NULL,
    series_time          TEXT NOT NULL,
    study_date           TEXT NOT NULL,
    study_description    TEXT NOT NULL,
    instance_count       INTEGER NOT NULL DEFAULT -1, -- count the thumb was built from
    thumb_sop_uid        TEXT NOT NULL DEFAULT '',
    thumb_frame          INTEGER NOT NULL DEFAULT 0,
    thumb_w              INTEGER NOT NULL DEFAULT 0,
    thumb_h              INTEGER NOT NULL DEFAULT 0,
    thumb_png            BLOB,                        -- NULL when state != 'ok'
    thumb_state          TEXT NOT NULL,               -- ok | none | error
    thumb_error          TEXT NOT NULL DEFAULT '',
    thumb_gen            INTEGER NOT NULL,            -- renderer generation
    built_at             INTEGER NOT NULL,
    last_used_at         INTEGER NOT NULL,
    PRIMARY KEY (archive_key, series_instance_uid)
);
CREATE INDEX IF NOT EXISTS idx_preview_patient
    ON series_preview(archive_key, patient_id);
```

**`archive_key`** — a stable identity for a connection, derived from
`Connection`: `"dimse:<address>|<called_ae>"`, `"web:<address>"`, `"fhir:<address>"`,
`"fs:<canonicalised root>"`. Address normalisation (lowercase host, strip trailing
slash) matters: two spellings of the same server must not split the cache.

**Freshness rule** (`read.rs`): a cached thumbnail is usable when
`thumb_gen == CURRENT_THUMB_GEN` **and** (`instance_count < 0` or the live count from
the series query matches). Otherwise the row is refetched.

**Concurrency**: same pattern as the filesystem DB — WAL, `busy_timeout=5000`, open a
connection per operation, batch writes from the worker in a transaction. Failures are
non-fatal: a broken cache degrades to "fetch everything", it never blocks the view.

**Pruning** (`maintenance.rs`, run once per app start, off the UI thread): drop rows
with `thumb_gen != CURRENT_THUMB_GEN`, then delete by ascending `last_used_at` until
under the size cap; `VACUUM` only when it actually deleted something.

---

## Thumbnail production

`src/app/series_overview/thumb.rs`:

1. `query_instances(study_uid, series_uid, modality)` — one metadata query returning
   the SOP Instance UIDs. This is also the **authoritative instance count** (the
   series-level `NumberOfSeriesRelatedInstances` is only a server hint and is often
   absent), so it feeds both the card's count and the cache-invalidation check.
   Pick the middle entry ordered by `InstanceNumber`, falling back to returned order.
   For a multi-frame object, the middle frame.
2. Retrieve **that one instance** with `get_instance_object(study, series, sop, class)`
   — never `get_series_objects`. (DICOMweb may take the `/rendered` fast path later —
   see "Deferred".)
3. `decode_pixel_data_frame(mid)`, apply rescale slope/intercept, window from
   (0028,1050/1051) or `model::compute_auto_window`, honour MONOCHROME1 inversion —
   the same rules `series_worker::decode_instance` applies, extracted into a shared
   helper rather than duplicated (it is the one piece of this feature that must not
   drift from the series viewer).
4. Box-downsample to a 128 px longest side, preserving aspect (pixel aspect from
   PixelSpacing where present).
5. Encode PNG (`image` crate, already a dependency), store, and send to the UI.

`CURRENT_THUMB_GEN` lives next to this code; bump it whenever steps 3–5 change.

---

## Worker

`src/app/series_overview/worker.rs` (module dir: `mod.rs`, `worker.rs`, `thumb.rs`).

Phase A — **metadata** (single thread, one shot):
- `query_series(study_uid)` for every study in scope; build rows; sort newest-first.
- Send `TaskResult::SeriesOverviewRows { browser_id, generation, rows }`.

Phase B — **thumbnails** (pool, long-lived until cancelled):
- A shared work queue of series UIDs, ordered by a *priority* the UI republishes as it
  scrolls: visible rows first, then a lookahead band, then the rest.
- Uniform pool size (default 4, Settings-overridable). No per-backend tuning: DIMSE
  self-throttles on `acquire_assoc_permit()` / `max_associations`, and the filesystem
  backend has no association limit to respect.
- Each completed thumb: write to cache, send
  `TaskResult::SeriesOverviewThumb { browser_id, generation, series_uid, result }`.
- `QueryCancel` (`backend/cancel.rs`) stops the pool; `generation` (bumped per open,
  like `query_generation`) makes late results from a superseded scope get dropped.

Both phases carry `browser_id`, exactly as the RT bundle worker does, so a late result
lands on the tab that asked rather than the active one.

New `TaskResult` variants in `src/app/types.rs`, handled in a new
`src/app/task_handler/series_overview.rs` (or an arm in `rt.rs`'s sibling `misc.rs`).

---

## UI

`src/ui/series_overview.rs`:

- Header: scope label, `42 / 310 thumbnails`, a Stop/Resume button, a text filter, an
  "Images only" toggle, and "Group by study" (off by default — flat, newest first).
- Body: `egui::ScrollArea` + a manual reflow — measure `available_width()`, card width
  ~148 px, `floor(w / card_w).max(1)` columns. Only rows in the visible band build
  textures; the visible range is written back into the worker's priority queue each
  frame (cheap: a `Mutex<Vec<String>>` or an `ArcSwap`-style replace).
- Card: thumbnail (or modality glyph for `NotApplicable`, spinner for `Loading`, a
  muted ⚠ with hover text for `Failed`), then `MODALITY · #number`, description
  (elided), `dd.MM.yyyy HH:mm`, instance count. Hover shows the full description and
  the series UID.
- Click a card → select that series in the tree and open its viewer. Reuse
  `PendingNavigation::Remote { study_uid, series_uid, .. }` +
  `try_progress_pending_navigation` (`app/navigation.rs:491`) so this works even for
  studies whose series were never expanded in the tree. Double-click / context menu
  reuses the existing per-series tree actions.
- Texture LRU keyed by series UID, cap 300, evicted furthest-from-viewport first.

Wiring, per the extension recipe in `src/ui/doc/three-panel-architecture.md`:

1. `StructureViewContent::SeriesOverview` variant (`ui/structure_view.rs`).
2. Match arm dispatching to `ui::series_overview::show_series_overview`.
3. Tab "Series" in `app/tabs/structure_tab_strip.rs`, present while
   `BrowserTab::series_overview_state.is_some()`, closable (✕ drops the state, cancels
   the worker, frees the textures).
4. `TreeAction::ViewSeriesOverview { pi, si: Option<usize> }`, emitted from
   `patient_menu` and `study_menu` in `ui/tree_view.rs`.
5. Handling in `app/tree_actions/mod.rs` alongside `ViewRtData`: collect study UIDs,
   set `structure_view_content`, `show_structure_view = true`, spawn the worker.

State lives on `BrowserTab` (`series_overview_state: Option<SeriesOverviewState>`),
for the same reason `rt_bundle_state` does: `pi` indexes *that tab's* patients and the
rows resolve against *that tab's* backend.

---

## Settings

New entries in `config/settings.rs` (with defaults):

- `series_preview_enabled: bool = true` — off means the tab shows metadata only.
- `series_preview_thumb_px: u32 = 128`.
- `series_preview_cache_mb: u64 = 512`.
- `series_preview_parallel: Option<usize> = None` — override the per-backend default.
- Settings dialog: a "Series Preview" group with the above plus **Clear preview cache**
  (shows current size on disk).

---

## Implementation phases

Each phase builds, clippies and tests clean on its own.

1. **Cache module** — `src/preview_cache/` with schema, get/put, prune; unit tests
   against a `:memory:` / tempfile DB (round-trip, gen invalidation, count
   invalidation, prune order). No UI. *Machine-independent, fully testable.*
2. **Thumbnail renderer** — extract the shared window/rescale helper out of
   `series_worker::decode_instance`, add `thumb.rs`; unit-test the downsampler and
   windowing on a synthetic frame. *No DICOM fixture needed.*
3. **Model + worker Phase A** — rows, sorting, `TaskResult` variants, tree action, tab
   strip entry, and a metadata-only grid (placeholders for every card). First
   end-to-end GUI milestone; already useful.
4. **Worker Phase B** — pool, cache join, streaming thumbs, progress, Stop.
5. **Viewport-first priority + texture LRU** — the scaling work.
6. **Settings, prune-on-start, Clear cache, docs** — update
   `src/ui/doc/three-panel-architecture.md` (variant table + extension list) and
   `doc/` user documentation.

Phases 1–2 are pure logic and carry the unit tests; 3–6 are verified manually per
`.claude/skills/verify`.

## Manual test checklist (phases 3+)

- Filesystem archive, patient with mixed CT/MR/RTSTRUCT/RTPLAN/SR: cards appear at
  once, thumbnails fill in newest-first, RT rows show glyphs and never spin.
- Second open of the same patient: thumbnails appear instantly from cache; header
  reports 0 pending.
- Same patient, study scope: only that study's series.
- Add a new series to the folder, rescan, reopen: the new series appears with a fresh
  thumbnail, the others are not refetched.
- A series that grew since caching: its thumbnail is rebuilt (check the log line).
- Patient with >200 series: scrolling fast keeps the UI responsive; Stop halts the
  queue; closing the tab cancels it (no repaint storm, no late rows).
- DIMSE C-MOVE connection: sequential fetch, visible cards first, Stop works.
- Multi-frame US/XA series: thumbnail is the middle frame, not frame 0.
- MONOCHROME1 series (e.g. CR): thumbnail is not inverted.
- Colour US series: thumbnail is in colour.
- Click a card of a study never expanded in the tree: the series opens in the viewer.
- Two browser tabs on different archives: overviews are independent; a slow result
  from tab A never lands in tab B.
- Settings → Clear preview cache: size drops, next open refetches.

## Deferred (explicitly out of scope for v1)

- DICOMweb `/rendered` and `/thumbnail` fast paths (big win, but needs per-server
  capability probing and a fallback).
- Cross-archive thumbnail sharing by series UID alone.
- Multiple thumbnails per series (a mini scrub strip).
- Patient-level overview across *all* patients in the tab.
- Pre-warming the cache in the background after a filesystem scan.

---

## As built

Implemented across `src/preview_cache/`, `src/model/series_overview.rs`,
`src/app/series_overview/`, `src/app/frame_decode.rs`, `src/ui/series_overview.rs`
and the wiring listed under "UI". Where the build diverged from the plan above:

- **The shared frame decoder went to `src/app/frame_decode.rs`, not `model`.**
  `src/model/` carries no DICOM dependency at all, and adding `dicom-pixeldata`
  to it to host the shared helper would have broken that. It sits in the app
  layer beside `series_worker`, which is its other caller.
- **`ThumbState::Ready` carries RGBA, not PNG.** The UI thread never decodes an
  image: the renderer hands over the pixels it already has, and a cached PNG is
  decoded on the worker thread that read it.
- **Stop does not cancel the run.** The Stop button appears as soon as the first
  rows arrive, which can be while the metadata sweep is still going — and that
  sweep is what the user actually came for. Stop closes the thumbnail queue
  (`pause_series_overview_thumbs`); only closing or re-scoping the tab cancels
  (`stop_series_overview`). A worker already inside a retrieval finishes it
  rather than throwing the work away.
- **Resume rebuilds the queue from the rows, not from the old queue.** The rows
  are the source of truth for what is still outstanding, so `ThumbQueue` needed
  no "give me back the remainder" API and a resumed run cannot refetch anything
  already loaded.
- **Pools carry a `pool_id` as well as a `generation`.** Stop followed by Resume
  leaves an old pool draining while a new one runs on the *same* generation; the
  completion message has to distinguish them or the old pool's "done" clears the
  new pool's queue handle and the UI shows Resume while work is in flight.
- **No virtualisation.** Cards are laid out normally and `ui.is_rect_visible`
  gates everything expensive — texture upload, text layout, and membership of
  the visible set the queue prioritises on. This keeps one code path for the
  flat and grouped layouts; `show_rows` would have needed a uniform row height
  that the study headings break.
- **Uniform pool size, no per-backend table.** As argued above: `DimseBackend`
  already limits itself to `max_associations`.
- **`prune` estimates from average row size** rather than re-measuring the file
  between eviction batches, because SQLite only returns space to the filesystem
  on `VACUUM`. It also drops 10% below the cap so a start does not immediately
  re-prune.

### Follow-up round

- **"Images only" defaults on.** The overview answers "what imaging does this
  patient have?"; RT objects and documents are the RT Bundles tab's subject.
- **Cards carry the tree's series menu.** A ⋮ button in the lower-right corner
  and a right-click on the card both open `ui::tree_view::series_menu` through
  the same `wire_row_menu` helper the tree rows use — the same body, not a
  reimplementation of it, so the two cannot drift.
- **Double-click opens the series**, via `TreeAction::ViewSeries`, which routes
  an image stack into the MPR viewer and every other modality to its own viewer.
  Single click selects the series in the tree.
- **The overview fills the browser tree.** Both of the above address a series by
  `(pi, si, ri)`, which for a study the user never expanded does not exist. The
  metadata sweep already holds exactly the `Series` list the tree's lazy loader
  would fetch, so it hands it over (`fill_tree_series`) instead of leaving a
  second query to be made later. It resolves the study by UID rather than
  trusting an index across a thread hop, and skips any study that is already
  loaded or has a real load in flight — overwriting those would duplicate
  entries or race the streaming loader.

### Follow-up: study metadata

The "Group by study" heading read `(study)` because nothing ever filled
`study_description` in: the series-level query does not return it, and the
worker only ever held study *UIDs*. The same gap left `store()` writing blank
metadata beside every cached thumbnail, so a card painted from the cache before
its live query returned had no description, number or date either.

Fixed at the source rather than at the heading: the scope passed to the worker
is now `Vec<StudyScope>` (uid + description + date, taken from the browser tree,
which already holds them from the study-level query), and a `SeriesMeta` rides
along on each `QueueItem` so the cache write records what the card actually
shows. The heading itself now drops whichever of description/date is absent
instead of leaving a dangling separator, names the case where a study has
neither, and carries the UID on its tooltip.

Not built, still deferred: the DICOMweb `/rendered` fast path, cross-archive
thumbnail sharing, multiple thumbnails per series, an all-patients overview, and
pre-warming after a filesystem scan.
