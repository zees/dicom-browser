# Plan 50 — Local instance cache for slow archives

> **Status: implemented** (2026-10-01), phases 1–5, except the free-disk
> guard of §4.6 (needs a free-space query std does not have; left out rather
> than adding a crate). Store: `src/instance_cache/`; decorator:
> `src/backend/caching_backend.rs`.

> *For a slow archive or a slow link, keep the SOP instances this workstation
> has already retrieved on local disk, and serve the next retrieval from there.
> Bounded by a size in GB and a retention time measured from last access.
> Off unless the user switches it on, both globally and for the connection.*

Builds on [plan 32](plan-32-harmonized-retrieval.md) (the batch retrieval
paths every worker goes through), the `RecordingBackend` decorator
([recording_backend.rs](../backend/recording_backend.rs)), and the shared cache
plumbing of [plan 37](plan-37-rt-bundle-cache.md) / [plan 46](plan-46-archive-tree-cache.md)
([sqlite_cache.rs](../sqlite_cache.rs): `archive_key`, `open_cache_db`,
soft-fail policy). Its switch and deletion rules follow plan 46 §6–§8.

---

## 1. Problem

Every time a series, RT bundle, SEG or dose is opened from a DIMSE or DICOMweb
archive, all of its instances are transferred again, even if the same
workstation loaded the same series an hour earlier. On a fast LAN that is fine.
On a remote PACS over VPN, a cloud DICOMweb endpoint, or an archive that serves
C-MOVE slowly, reopening a 500-slice CT or a large RTDOSE is the dominant wait in
the app. None of the existing caches helps:

| Cache | Holds | Saves |
| --- | --- | --- |
| `preview_cache` (plan 31) | series thumbnails | the overview's preview fetches |
| `rt_bundle_cache` (plan 37) | extracted RT metadata | RT *discovery*, not RT *loading* |
| `archive_tree_cache` (plan 46) | the patient/study list | the top-level query |
| filesystem `filesystem_cache.db` | the index of a local folder | nothing for remote archives |

Nothing stores **instances**. That is what this plan adds.

## 2. What already exists — do not rebuild it

- **One seam for all retrievals.** Every worker talks to `Arc<dyn DicomBackend>`,
  and every tab's backend is already wrapped at one site,
  `build_recording_backend` ([recording_backend.rs:544](../backend/recording_backend.rs#L544)),
  used by navigation and workspace restore. A decorator applied there reaches
  every worker, and no worker has to change.
- **Scratch-path contract.** `get_instance` / `get_instance_files` already tell
  callers whether a returned path is a throwaway copy (`is_scratch_retrieval`)
  or a backend-owned file that must be left alone. A cached file is simply the
  second kind.
- **Archive identity.** `sqlite_cache::archive_key` is the right scope. It
  handles anonymisers reusing UIDs across archives, and it keeps two connection
  records aimed at the same server on one cache.
- **Forgetting hooks.** `forget_archive` is called when a connection is deleted
  or re-addressed ([navigation.rs:557](../app/navigation.rs#L557)), and
  `forget_studies` when a scope is known to have changed
  ([series_overview.rs:376](../app/tree_actions/series_overview.rs#L376)). The
  new cache takes part in both.
- **Settings pattern.** A size slider, stats line and *Clear* button, as the
  preview cache already has in [settings_dialog.rs](../ui/settings_dialog.rs).
  A master switch plus a per-connection refinement, as plan 46 §6 has.

## 3. Scope

**In (v1)**

- DIMSE and DICOMweb connections. FHIR only in so far as it retrieves instances
  through the same trait methods (it inherits the decorator for free).
- Full SOP instances, keyed by `(archive_key, SOP Instance UID)`.
- Global switch, size limit (GB), retention (days since last access), cache
  location; per-connection opt-in; stats and *Clear*.
- Eviction by size (LRU, whole series) and by retention.
- Invalidation on delete, on change-feed marks, on patient reload, on
  connection removal and when caching is switched off.

**Out (v1)**

- Filesystem connections. The data is already local. They never get the
  decorator.
- Caching query results (C-FIND/QIDO). The live query stays the freshness
  check (§4.5); plan 46 covers the tree.
- Offline browsing. Plan 46 plus this cache is most of an offline mode, and
  nothing here should prevent it, but it is a separate plan.
- Prefetching ("cache this patient now") and pinning ("never evict"). Both are
  natural v2 follow-ups on the same store.
- Encryption at rest. It is the operating system's job (BitLocker / LUKS) and
  is stated as such in the documentation (§7).
- `local_series_paths` served from the cache (would let trans-move open cached
  files directly). Possible later; v1 returns `None` as today.

## 4. Design

### 4.1 The cache unit and the invariant that keeps it safe

The unit is **one complete SOP instance**, stored as the Part-10 file the
archive delivered.

> **Invariant: only complete objects are ever written.** An object obtained
> with a `stop_tag` is never stored, on any backend.

This matters because DICOMweb and the filesystem backend bound the *transfer*
at the stop tag (`stop_tag_bounds_transfer`). An RTDOSE retrieved "up to Pixel
Data" for the RT bundle sweep is a header, and must never later be handed out as
the dose. The converse is safe: a complete cached object can answer a
header-only request by parsing it up to the stop tag.

The second assumption is DICOM's own: **content under a SOP Instance UID does
not change within one archive.** Where an archive breaks that (a correction
that keeps the UID, a patient merge), §4.5 lists how the entry gets dropped.

### 4.2 Storage

**Location.** A new `config::cache_dir()`, separate from `config_dir()`:

| OS | Default |
| --- | --- |
| Linux | `$XDG_CACHE_HOME/dicom_browser` or `~/.cache/dicom_browser` |
| Windows | `%LOCALAPPDATA%\dicom_browser\cache` |

Not `%APPDATA%`: that is the *roaming* profile, and a multi-GB cache there gets
synced by roaming-profile setups. The user can override the location in
Settings (`instance_cache_dir`), for example to put it on a data drive.
Changing the location does not move the old cache; the old one is deleted
after a confirmation.

**Layout.**

```
<cache_dir>/instances/
  instance_cache.db              index (SQLite, via sqlite_cache::open_cache_db)
  blobs/ab/cd/<sha256>.dcm       one file per instance
  tmp/                           in-progress writes
```

The blob name is `sha256(archive_key + "\0" + sop_uid)` (`sha2` is already a
dependency), sharded by its first two bytes. UIDs never appear in file names,
which avoids path-length and character problems and does not put identifiers in
directory listings.

**Index schema.**

```sql
CREATE TABLE IF NOT EXISTS instance (
    archive_key    TEXT    NOT NULL,
    sop_uid        TEXT    NOT NULL,
    study_uid      TEXT    NOT NULL,
    series_uid     TEXT    NOT NULL,
    sop_class_uid  TEXT    NOT NULL,
    blob           TEXT    NOT NULL,   -- relative path under blobs/
    bytes          INTEGER NOT NULL,
    stored_at      INTEGER NOT NULL,   -- unix seconds
    last_access    INTEGER NOT NULL,   -- unix seconds
    gen            INTEGER NOT NULL,   -- INSTANCE_CACHE_GEN
    PRIMARY KEY (archive_key, sop_uid)
);
CREATE INDEX IF NOT EXISTS instance_series
    ON instance(archive_key, series_uid);
CREATE INDEX IF NOT EXISTS instance_study
    ON instance(archive_key, study_uid);
CREATE INDEX IF NOT EXISTS instance_access
    ON instance(last_access);
```

Pixel data is never stored in SQLite; the database only indexes files.
`last_access` updates are batched (at most once per series per minute) so a
cache hit does not turn into one write transaction per slice.

**Write protocol.** Write to `tmp/<uuid>.dcm`, `fsync`, rename into `blobs/`,
then insert the row. A crash leaves at worst an orphan file, never a row
pointing at a half-written file. §4.6's startup reconcile removes orphans.

Writes go through **one background writer thread** with a bounded channel. The
retrieval callback only enqueues the object. If the queue is full, the write is
dropped with a `debug!`: the cache is best effort, and the first load must never
wait on it.

### 4.3 The decorator — `CachingBackend`

New module `src/instance_cache/` (`mod.rs`, `schema.rs`, `read.rs`,
`write.rs`, `maintenance.rs`, `tests.rs`, following the layout of the other
caches), plus `src/backend/caching_backend.rs` for the decorator.

**Position.** `build_recording_backend` becomes:

```
RecordingBackend( CachingBackend( raw backend ) )   // cache enabled
RecordingBackend( raw backend )                     // cache disabled (default)
```

The cache sits **inside** the recorder, so cached instances are still recorded
and workspace export (`.dwz`) still sees everything the session loaded.
When caching is off, the decorator is not installed at all: the default costs
nothing and behaves exactly as today.

`trans_move.rs:278` builds a *target* backend with `build_backend` directly.
That stays uncached: it is a store target, not a retrieval source.

**Method table.**

| Trait method | Hit | Miss |
| --- | --- | --- |
| `get_instance_object` | parse cached file | delegate; enqueue write |
| `get_instance_object_until(stop)` | parse cached file up to `stop` | delegate; **no write** (§4.1) |
| `get_instance_objects(_metered)`, `stop_tag = None` | hits delivered first, from a small local pool | misses delegated as **one** batch (keeps the backend's parallelism); each enqueued on arrival |
| `get_instance_objects(_metered)`, `stop_tag = Some` | as above, parsed up to the stop tag | delegated; no write |
| `get_instance` | return the cached path (backend-owned, not scratch) | delegate; copy the scratch file into the cache; return the scratch path as today |
| `get_instance_files` | as `get_instance`, per item | misses delegated as one batch |
| `get_series_objects_with_total` | see below | see below |
| everything else | delegate verbatim | — |

Indices in `RetrieveOutcome` refer to the caller's `items`. When the misses go
to the inner backend as a sub-batch, the decorator maps the indices back. That
is the one piece of real bookkeeping in the decorator, and it gets its own test.

The metered variant forwards the meter for the misses. Hits do not feed it:
they are local, and the progress bar still advances per delivered instance.

**Series retrieval.** DIMSE overrides `get_series_objects_with_total` to move a
whole series in one request (C-GET series mode, C-MOVE), so the decorator must
not break that into instance requests when nothing is cached:

1. `query_instances` on the inner backend. This is the live freshness check
   (§4.5) and gives the count for `on_total`.
2. Split the list into hits and misses against the index.
3. **All hits:** serve from disk. No transfer.
   **No hits:** delegate to the inner `get_series_objects_with_total`
   unchanged, writing each arriving object.
   **Some hits:** serve the hits; then, if the inner backend
   `prefers_series_batches()` and more than half are missing, delegate the
   whole series and drop the arrivals already delivered. Otherwise fetch just
   the misses with `get_instance_objects`.
4. If step 1 fails (an archive without IMAGE-level C-FIND, see
   `skips_image_level_move`), skip the cache read and delegate the series call
   as-is, still writing through. The cache must never make a series fail to
   load when it loaded before.

`on_total` is called once, as the trait requires.

### 4.4 Foreground activity accounting

`RecordingBackend` counts every retrieval as foreground activity on the archive
(`ArchiveActivity`), and background work yields to it. With the decorator
inside the recorder, a pure cache hit is also counted. The effect is a short,
unnecessary pause of background work while cached data is read from disk.

v1 accepts this. A read of a few hundred MB from local disk takes seconds, and
the pause is harmless. If it proves noticeable, the decorator can report "served
entirely from cache" and the recorder can skip the guard; that change is
contained in the two wrappers.

### 4.5 Freshness and invalidation

Queries are never cached, so **what exists** always comes from the archive.
The cache only answers **what an instance contains**. An instance the archive
no longer lists is never requested, so a stale row costs disk space, not
correctness, and eviction removes it in time.

An entry is dropped when:

| Event | Scope dropped | Hook |
| --- | --- | --- |
| The app deletes instances on the archive (`DeleteCapable::delete_instances`) | those SOP UIDs | after a successful delete |
| A change-feed mark (plan 41) arrives for a study | that study | beside the preview cache's `forget_studies` |
| Patient/study reload (plan 47) reports `updated` / `removed` | those studies | same |
| Connection deleted or re-addressed | whole archive | `forget_archive` at [navigation.rs:557](../app/navigation.rs#L557) |
| Per-connection switch turned off | whole archive | beside `apply_archive_cache_modes` |
| Global switch turned off, or *Clear* | everything | Settings |
| A cached file fails to parse | that instance | on read; the request falls through to the archive |
| `INSTANCE_CACHE_GEN` mismatch | that row | on read, as `THUMB_GEN` / `RT_SCAN_GEN` |

**Different credentials.** The cache is keyed by archive, not by token (plan 46
§9.6). A session with narrower rights could therefore be served an instance
that a wider session cached. Series retrieval always runs a live
`query_instances` first, so what that session sees is still limited by its own
query. Direct requests by UID (references, workspace restore) are not checked
this way. For a single-user workstation that is acceptable; document it.

### 4.6 Bounds — size and retention

**Retention** is measured from **last access**, not from download. Every entry
whose `last_access` is older than `instance_cache_retention_days` is deleted.
Allowed range 1–365 days, default 30. There is no "keep forever": the cache
holds patient data (§7).

**Size.** When the total `bytes` exceeds `instance_cache_gb`, evict down to 90%
of the limit, least-recently-used first, **one whole series at a time** (ordered
by the series' newest `last_access`). Partial series are of little use: with
C-MOVE series mode, one missing instance means moving the whole series again
anyway (§4.3).

**Free disk guard.** Stop writing when less than
`max(5 GB, 5% of the volume)` is free on the cache volume, and evict down to
that margin. That needs the free space of a path, which std does not provide;
use a small crate (`fs4::available_space`) or leave it for phase 3.

**Grace window.** Entries accessed in the last 15 minutes are never evicted.
`get_instance` / `get_instance_files` hand out cache paths, and a caller that
is just about to open one must not find it gone.

**When eviction runs:**

- at startup, on a background thread (`is_background_thread` set), together
  with the reconcile: delete orphan blobs without a row, and rows whose blob is
  missing;
- after the writer thread pushes the total over the limit;
- when the user lowers the limit or the retention in Settings.

Eviction deletes files first, then rows, in one transaction per series.

## 5. Settings

### 5.1 Global (`AppSettings`, settings.toml)

```rust
/// Master switch for the local instance cache (plan-50). Off by default.
/// Turning it off deletes what is stored.
#[serde(default)]
pub instance_cache: bool,
/// Size limit of the instance cache, in GB.
#[serde(default = "default_instance_cache_gb")]      // 20
pub instance_cache_gb: u32,
/// Entries not accessed for this many days are deleted.
#[serde(default = "default_instance_cache_retention_days")] // 30
pub instance_cache_retention_days: u32,
/// Cache location; `None` = `config::cache_dir()`.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub instance_cache_dir: Option<String>,
```

Settings dialog, in the cache section next to the preview cache:

> **Cache retrieved images locally** ☐
> Size limit `[ 20 ] GB` · Keep for `[ 30 ] days after last use`
> Location `/home/…/.cache/dicom_browser` `[Change…]`
> *In use: 7.4 GB, 31 series, 4 archives* `[Clear]`
>
> *Hover:* "Images retrieved from remote archives are kept on this computer so
> they open without being downloaded again. This stores patient data locally.
> Only connections where caching is also enabled are cached."

### 5.2 Per connection (`connections.toml`)

A new field on `DimseConfig`, `DicomWebConfig` and `FhirConfig`:

```rust
/// Keep retrieved instances of this archive in the local instance cache
/// (plan-50). Opt-in; effective only while the global switch is on.
#[serde(default, skip_serializing_if = "std::ops::Not::not")]
pub instance_cache: bool,
```

A bool rather than an enum: there is no useful middle state. Existing connection
files parse unchanged and stay uncached.

Connection settings dialog: one checkbox beside plan 46's *Remember this
archive* row, shown for the remote kinds:

> **Cache retrieved images on this computer** ☐
> *Disabled note when the global switch is off:* "Enable the image cache in
> Settings first."

### 5.3 Precedence

| Global | Per connection | Result |
| --- | --- | --- |
| off (default) | anything | no decorator, nothing stored |
| on | off (default) | no decorator for that connection |
| on | on | cached |

Both switches are **opt-in**. The one place that reads them is
`build_recording_backend`. A connection that is not cached gets no decorator,
so every existing code path is untouched.

**Switching off deletes.** Turning the per-connection switch off calls
`forget_archive` for that archive; turning the global switch off clears the
whole store. That runs off the UI thread and is shown in the status line, as
`apply_archive_cache_modes` already does. Tabs that are already open keep their
decorator until reconnect. Their writes after the switch-off are discarded by
checking the switch in the writer thread.

## 6. Relation to the other caches

`rt_bundle_cache` still saves the RT *discovery* sweep (metadata only). With
this cache enabled, the *loading* of those RT objects afterwards comes from
disk too. The two are independent and must stay so: plan 37's cache is useful
with the instance cache off, and must not start reading from it.

`preview_cache` builds thumbnails from retrieved instances. When the instance
cache is on, the preview fetch goes through the decorator and is served from
it; no change is needed on the preview side.

## 7. PHI on local disk

This is the first store that holds **complete images** of remote patients on
the workstation, not just identifiers or thumbnails. Accordingly:

- Off by default, **twice**: the global switch and the per-connection switch.
  A site that forbids local PHI never enables it; one that allows it for a
  research node but not the clinical PACS enables only that connection.
- Retention is mandatory and bounded (max 365 days) and measured from last use.
- Switching off, at either level, deletes; *Clear* deletes; deleting a
  connection deletes its share.
- File names are hashes, not UIDs.
- The user documentation (`doc/`) names the location, says that the cache is
  not encrypted by the app, and points to OS disk encryption.

## 8. What could go wrong

1. **A truncated object served as complete.** Prevented by §4.1: no stop-tag
   result is ever written. Needs an explicit test with a fake backend that
   honours `stop_tag`.
2. **A series that loaded before now fails.** The series path falls back to
   the plain inner call whenever the cache step fails (§4.3 step 4). Any cache
   error (unreadable DB, unwritable directory) turns the decorator into a pure
   pass-through via `soft_fail`, with a `warn!`.
3. **Batch index mix-up.** Misses delegated as a sub-batch must report
   `RetrieveOutcome.index` in the caller's numbering. Covered by a test that
   mixes hits and misses in one batch.
4. **Evicting a file in use.** Covered by the 15-minute grace window (§4.6).
   On Linux an already open file stays readable after unlink anyway.
5. **Duplicates on partial series.** When a whole series is delegated despite
   some hits (§4.3 step 3), already delivered instances must be dropped, or the
   volume builder receives the same slice twice.
6. **Slower first load.** Writing must not block the retrieval callback. The
   bounded writer queue drops writes instead of stalling (§4.2).
7. **Archive rewrites an instance under the same UID.** Caught only by a
   change-feed mark, a reload or a delete (§4.5); otherwise the old version is
   served until evicted. Document it; *Clear* is the manual recovery.

## 9. Phases

1. **Store.** `config::cache_dir()`, `instance_cache` module (schema, read,
   write with the writer thread, stats, clear, `forget_archive`,
   `forget_studies`, `forget_instances`), startup reconcile. Unit tests only.
2. **Decorator.** `CachingBackend` with the method table of §4.3, including the
   series path and the index mapping; installed in `build_recording_backend`
   behind both switches. Settings fields plus both dialog rows.
3. **Bounds.** Size eviction (whole series, LRU, 90% target), retention, grace
   window, free-disk guard.
4. **Invalidation hooks.** Delete, change-feed marks, reload outcomes,
   connection removal, switch-off.
5. **Documentation** in `doc/` (what is stored, where, how to clear it, the
   credentials caveat).

Phases 1–2 already make the feature usable for testing; 3 must land before it
is announced, since without it the cache grows without limit.

## 10. Testing (machine-independent)

All with a fake `DicomBackend` that counts retrieval calls and returns
synthetic objects, and a `tempfile` cache directory:

- second `get_instance_object` for the same UID does not reach the inner backend;
- a `stop_tag` retrieval is not written; a later full retrieval still goes to
  the inner backend;
- a header request is served from a complete cached object;
- mixed batch: hits and misses delivered with correct `index` values, misses
  requested from the inner backend as one batch;
- series path: all-hit, no-hit (inner series method called, not per-instance),
  partial with `prefers_series_batches` true/false, and `query_instances`
  failing → plain delegation;
- no duplicate deliveries when a whole series is delegated despite hits;
- the same SOP UID under two `archive_key`s stays separate;
- size eviction removes whole series, LRU first, down to 90%; grace window
  respected;
- retention removes entries by `last_access`, not by `stored_at`;
- `forget_archive` / `forget_studies` scoped correctly;
- reconcile deletes orphan blobs and rows without blobs;
- a corrupt blob falls through to the inner backend and is removed;
- with either switch off, `build_recording_backend` installs no decorator.

## 11. Manual test checklist

1. Fresh config: caching is off globally and on every connection; nothing is
   created under the cache directory when a series is opened.
2. Enable globally but not on the connection: still nothing cached.
3. Enable both. Open a CT series from a DIMSE archive, close the tab, open it
   again: the second open is visibly faster, the log shows cache hits, and the
   Settings stats count the series.
4. Same for a DICOMweb archive, and for an RT bundle (plan, structures, dose).
5. Workspace export after a cached open: the `.dwz` still contains all
   instances.
6. Download-to-folder of a cached series: the files arrive, and the cache files
   are still present afterwards (copied, not moved).
7. Lower the size limit below current usage: whole series disappear from the
   stats, least recently used first.
8. Set retention to 1 day, change the system clock or wait: old entries are
   removed at the next start.
9. Turn the connection switch off: that archive's share is deleted, others stay.
   Turn the global switch off: the store is empty.
10. Delete an instance through the app on a cached series: reopening the series
    retrieves the remaining instances correctly and does not show the deleted one.
11. Kill the app during a first load; restart: no errors, orphan files are
    gone, the series opens.
12. On Windows: the cache is under `%LOCALAPPDATA%`, not `%APPDATA%`.
