# Plan 46 — Persisted archive tree, refreshed by delta

> **Status: phases 1–2 implemented** (2026-09-21). Phases 3–5 — the
> filesystem directory-pruned rescan, the DIMSE census and the long tail —
> are not built. See "Implementation notes" at the end.

> *Reopening a large archive paints the last known patient/study tree
> immediately, clearly marked as a cached view, and then brings it up to date in
> the background — reconciling into the tree rather than rebuilding it. Where an
> archive can answer something cheaper than "list everything" (a directory
> timestamp, a patient-level count, a `_lastUpdated` search, a change feed) the
> update is proportional to what changed; where it cannot — the common case —
> it is today's full query, run behind a tree the user can already browse.*

Builds on [plan 35](plan-35-folder-watch.md) (`tree_update.rs` — in-place tree
mutation with positional re-keying; `WatchableRoot::sync_paths` /
`refresh_studies`), [plan 41](plan-41-archive-change-feed.md) (the `ChangeFeed`
capability, `ChangedScope`, and its poller) and
[plan 45](plan-45-streaming-patient-query.md) (painting a tree before the query
finishes, and `reconcile_patients`). It reuses the cache plumbing of
[plan 37](plan-37-rt-bundle-cache.md) (`sqlite_cache.rs`, `archive_key`).

---

## 1. Problem

Opening a slow or large archive costs the full top-level query before anything
is usable. Plan 45 removed the blank screen — patients now appear as the query
produces them — but it did not remove the *work*: every connect still asks the
archive for its entire study list, and on a PACS with tens of thousands of
studies that is minutes of C-FIND for a tree that is, in practice, nearly
identical to the one the same user saw an hour ago.

Two things are wrong with that:

1. **Nothing is remembered.** For a remote archive the tree is rebuilt from zero
   every session. The filesystem backend is the only one that avoids this — its
   SQLite index holds the previous scan and is emitted as a warm snapshot before
   `WalkDir` starts (`filesystem/scan.rs:163`).
2. **The whole archive is re-asked to learn about a handful of changes.** Every
   backend re-enumerates everything on connect, and each of them has a cheaper
   question available that we do not ask:
   - DICOMweb *served by the gateway* can say exactly what changed since a
     cursor (plan 41), and even there the cursor is deliberately not persisted
     (plan 41 §2, "Out"), so it is re-established from `None` every connect and
     the knowledge is thrown away. That feed is a gateway extension, though —
     Orthanc, dcm4chee and the cloud services do not serve one, and plan 41 §4
     already treats its absence as the ordinary case.
   - FHIR has `_lastUpdated`, a standard server-side modification timestamp, and
     we never send it.
   - DIMSE has no feed, but a **patient-level** C-FIND returns one row per
     patient instead of one per study, and the related-study counts on those
     rows say which patients changed.
   - The filesystem backend re-walks and re-`stat`s **every file** under the
     root on every connect (`scan.rs:176-195`), when directory timestamps
     already say which subtrees can be skipped.

The user's framing is the right one: on connect, an *outdated* patient/study
view is acceptable — it is where browsing starts — as long as it is visibly
marked as outdated and an update is visibly in progress.

## 2. What already exists — do not rebuild it

| Piece | Where | What it gives us |
| --- | --- | --- |
| Tree painted while a query runs | plan 45, `browser_body.rs` | No UI work needed to show a tree before the result arrives. |
| `reconcile_patients` | `tree_update.rs:348` | Merge a complete result into an existing tree: inserts what is new at its sorted position, removes what is gone, **keeps expansion, selection and loaded series**. |
| `merge_patients` / `apply_study_refresh` | `tree_update.rs` | Additive merge by `(patient_id, study_uid)`; per-study refresh from a delta. |
| **`reconcile_scopes`** | `tree_update.rs:395` (plan 47) | Reconcile *inside named scopes only*. Built by plan 47 to this plan's §4.5 specification, so every probe below already has its downstream. |
| **The patient-scoped reload worker** | plan 47 §4.3, `PatientReloaded` | "Re-ask about this patient and merge the answer" — the verb every `Scoped` probe outcome needs, already written and already identity-addressed. |
| `ChangedScope` | `backend/watch.rs` | The vocabulary a delta is expressed in, already shared by the watcher and the feed. |
| `WatchableRoot::refresh_studies` | `backend/watch.rs` | Node content for exactly the studies a delta named, read from the index **without scanning**. |
| Identity-addressed async results | plan 45 §3.1, `StudyKey` | A series/instance load started in the painted tree survives the tree moving underneath it. |
| `partial_applied_at` | `browser_tab.rs:171` | The flag that makes `on_patients_loaded` reconcile instead of rebuild. |
| `archive_key`, `open_cache_db`, `soft_fail` | `sqlite_cache.rs` | Archive identity and the "a broken cache degrades to no cache" policy. |
| `forget_archive` on connection delete/re-address | `navigation.rs:430` | The hook a third cache must join. |

The new work is therefore: **a store**, **a paint step**, **a delta probe per
backend**, and the wiring that makes the existing reconcile run at the end of it.

## 3. Scope

**In**

- A per-archive snapshot of the tree's top two levels (patients + studies),
  persisted in a new SQLite cache — for the **remote** backends.
- Painting a snapshot into a tab at connect, marked as cached and stale.
- A **`DeltaProbe`** step with an implementation for each of the four backends
  (§4.4), and a shared scoped reconcile downstream of all of them.
- A background full sweep as the always-available fallback, ending in
  `reconcile_patients` rather than a rebuild.
- A **per-connection opt-out** (§6) beside `query_on_connect` and `watch`,
  defaulted so existing `connections.toml` files keep working, plus the global
  master switch, a size bound, a "clear" button, a "Full rescan / full re-query"
  action, and eviction that joins the existing `forget_archive` path.

**Out (deliberately)**

- **Caching the series and instance levels.** See §4.1 — the cache is
  navigational only.
- A *snapshot* for the filesystem backend. Its index already is one and already
  paints from it through the same seam (§4.3); a second copy could only
  contradict it. The filesystem backend is **in** scope for the delta probe
  (§4.4.4), which is the half it is missing. §4.7 explains why its index is not
  generalised to the other backends instead.
- Caching search-filtered queries. The snapshot is the *unfiltered* top-level
  query, and nothing else.
- Any client-side diffing of full query results to synthesise a change feed.
  Plan 41 ruled that out and it stays ruled out: every probe below asks the
  server a *smaller* question, it does not re-ask the big one and diff it.

## 4. Design

### 4.1 What is cached — and the invariant that keeps it safe

> **The cached tree is navigational only. No retrieval, open, send, delete or
> export is ever performed against cached node data.**

Patients and studies are *labels you click through*. Series and instances are
*things you act on*: a stale series list produces a retrieve that fails, or —
worse — one that silently fetches an object that is no longer the current one.
So the snapshot stores exactly what the top-level query returns and nothing
deeper:

- Patient: `patient_id`, `patient_name`, `birth_date`, `sex`, `attributes`.
- Study: `study_instance_uid`, `study_date`, `study_description`,
  `accession_number`, `attributes`.
- Every study is restored with `load_state = NotLoaded` and `series: []`, so
  expanding a study in a cached tree issues the same live `query_series` it
  issues today. That is the boundary, and it is a structural one — there is
  nothing to remember to check.

Patients are keyed by `patient_id` alone, matching the grouping every query
performs (`group_into_patients`, `filesystem/parser/group.rs:77`), so a restored
snapshot cannot produce a grouping a fresh query would not.

Attributes are stored as a JSON array of `[tag, name, value]` triples, built in
the cache module. The model types in `backend/model.rs` stay serde-free; the
columns that matter stay typed, as in plan 37's schema.

### 4.2 Storage

New module `src/archive_tree_cache/`, new file `archive_tree.db` in
`config_dir()`, shaped like `preview_cache` and `rt_bundle_cache` and sharing
`sqlite_cache.rs`:

```sql
CREATE TABLE archive_snapshot (
    archive_key   TEXT PRIMARY KEY,
    snapshot_gen  INTEGER NOT NULL,  -- SNAPSHOT_GEN const; bumped on format change
    fetched_at    INTEGER NOT NULL,  -- unix secs; when the sweep completed
    complete      INTEGER NOT NULL,  -- 0 = the query was stopped or failed partway
    probe_state   TEXT,              -- JSON: per-backend resume token, see §4.4
    last_used_at  INTEGER NOT NULL,  -- LRU axis
    patient_count INTEGER NOT NULL,
    study_count   INTEGER NOT NULL
);

CREATE TABLE archive_patient (
    archive_key  TEXT NOT NULL,
    patient_id   TEXT NOT NULL,
    patient_name TEXT NOT NULL,
    birth_date   TEXT NOT NULL,
    sex          TEXT NOT NULL,
    study_count  INTEGER NOT NULL,   -- as the archive reported it; see §4.4.3
    attributes   TEXT NOT NULL,
    PRIMARY KEY (archive_key, patient_id)
);

CREATE TABLE archive_study (
    archive_key       TEXT NOT NULL,
    patient_id        TEXT NOT NULL,
    study_uid         TEXT NOT NULL,
    study_date        TEXT NOT NULL,
    study_description TEXT NOT NULL,
    accession_number  TEXT NOT NULL,
    attributes        TEXT NOT NULL,
    PRIMARY KEY (archive_key, study_uid)
);
CREATE INDEX idx_archive_study_patient ON archive_study(archive_key, patient_id);
```

`probe_state` is one small JSON object per archive, whose shape is the probe's
business and not the cache's: `{"feed_cursor": 4711}` for DICOMweb,
`{"last_updated": "2026-09-20T08:14:03Z"}` for FHIR,
`{"patient_counts": true}` for DIMSE capability memory. Keeping it opaque means
adding a probe does not migrate the schema.

A snapshot is written and replaced **whole**, in one transaction, at the end of
a successful sweep. Nothing incremental is written: a half-updated snapshot is
the one state that would let the cache assert something no query ever said.

API, mirroring the other two caches (every operation best-effort, `soft_fail` on
error, never surfaced as a blocking error):

```rust
pub struct ArchiveTreeCache { db_path: PathBuf }

impl ArchiveTreeCache {
    pub fn open_default() -> Self;
    pub fn load(&self, archive_key: &str) -> Option<CachedTree>;   // + bumps last_used_at
    pub fn store(&self, archive_key: &str, patients: &[Patient], complete: bool, probe: &ProbeState);
    pub fn set_probe_state(&self, archive_key: &str, probe: &ProbeState);
    pub fn forget_archive(&self, archive_key: &str);
    pub fn clear(&self);
    pub fn stats(&self) -> TreeCacheStats;
    pub fn prune(&self, max_bytes: u64, max_age_days: u64);
}

pub struct CachedTree {
    pub patients: Vec<Patient>,   // studies NotLoaded, series empty
    pub fetched_at: SystemTime,
    pub complete: bool,
    pub probe: ProbeState,
}
```

### 4.3 Paint — through the seam that already exists

The obvious implementation is to seed `tab.patients` directly in
`refresh_tab_from_backend` and add a flag saying the tree was pre-painted. Do
not: plan 45 already built exactly this pathway, and the filesystem backend
already uses it. `StudyQueryObserver::partial` carries "patients known so far",
its contract is explicitly *additive and allowed to repeat*, and
`partial_applied_at` already makes `on_patients_loaded` reconcile rather than
rebuild.

So the snapshot is emitted as a partial, from a thin decorator around the
backend in the query worker:

```rust
// navigation.rs, in the spawned query thread
let mut forwarder = QueryForwarder { tx, browser_id, query_gen };
if let Some(cached) = cache.load(&archive_key) {
    forwarder.partial(cached.patients);      // paints, exactly as a backend's own partial does
}
let result = backend.query_studies_cancellable(&query, &cancel, &mut forwarder);
if let Ok(patients) = &result {
    cache.store(&archive_key, patients, complete, &probe);
}
```

Everything else falls out:

- **No `warm_starts()` capability, and no special case for the filesystem.**
  If both the cache and the backend emit a snapshot, the UI merges two partials
  by identity — which the observer contract already permits, and which
  `merge_patients` already does. Duplication is harmless *by construction*
  rather than by a flag someone has to remember to set.
- **No `seeded_from_cache` field and no change to the reconcile condition.**
  `partial_applied_at` is already set by the first partial, so the final result
  already reconciles.
- **No new UI path.** The tree already renders under the progress row while
  partials arrive; a snapshot is just an unusually early one.
- The generation guard, the search-term exclusion and the ordering are the same
  rules partials already follow, so there is one set of them rather than two.

What remains genuinely new in this step is the *source* of that first partial
and the write-back — which is the cache, and nothing else.

### 4.4 The delta probe

**Assume there is no change feed.** It is the gateway's extension, and every
other DICOMweb server — and every DIMSE one — has nothing of the kind. A plan
that leans on it would deliver nothing to most connections. So the design point
is the opposite: *`Unknown` is a first-class, expected answer*, and the value in
that case comes entirely from §4.3 — the tree is painted from the snapshot and
the sweep runs behind it, which is the thing that was actually asked for. The
probes below decide how much *better* than that a given archive can do.

With that said, most backends can answer *some* question cheaper than "list your
entire contents". They differ in what that question is and in what it can and
cannot detect, so the abstraction is deliberately thin: a probe returns **where**
to look, in the `ChangedScope` vocabulary plan 41 already defined, or admits it
cannot tell.

```rust
/// What the cheapest available question told us about an archive since the
/// snapshot was taken.
pub enum DeltaOutcome {
    /// Nothing changed. The snapshot is current and no top-level query runs.
    UpToDate { probe: ProbeState },
    /// These scopes changed; everything else in the snapshot is still valid.
    Scoped { scopes: Vec<ChangedScope>, probe: ProbeState },
    /// Cannot tell — no capability, truncated history, a cursor too old, a
    /// transport error, or a snapshot that was never complete. Sweep.
    Unknown(&'static str),   // reason, for the log and the status line
}

/// A backend capability, handed out by `build_backend` beside `watch` and
/// `changes`. Absent means "always sweep".
pub trait DeltaProbe: Send + Sync {
    fn probe(&self, since: &ProbeState) -> DeltaOutcome;
}
```

Downstream is **identical for all four backends**: resolve each scope to fresh
node content (a targeted query for the remote backends, `refresh_studies` for
the filesystem one), then `reconcile_scopes` (§4.5). `Unknown` runs today's full
sweep — under a painted tree, ending in `reconcile_patients`.

What each backend can honestly do:

| Backend | Probe | Available when | Cost | Detects | Misses |
| --- | --- | --- | --- | --- | --- |
| DICOMweb + gateway | `CHANGES-RS` replay from the stored cursor | the capabilities document advertises it | 1 request | everything the gateway logs, incl. deletes | nothing, unless truncated → `Unknown` |
| DICOMweb + dcm4chee | patient-resource count probe | the capabilities document advertises a `patients` resource | rows ∝ **patients** | as the DIMSE row | as the DIMSE row |
| DICOMweb, other | — | **everything else** — Orthanc, cloud services, unknown servers | — | — | everything → `Unknown`, sweep |
| FHIR | `ImagingStudy?_lastUpdated=gt…` | standard search parameter; assume present | 1 search + paging | new and modified studies | deletes, unless the server serves type-level `_history` |
| DIMSE | Study Root UID census (2 return keys) | **always** — the model already negotiated, no new presentation context | rows ∝ studies, but ~2 attributes each | additions and deletions, exactly | edits that leave the UID in place |
| DIMSE | patient-level C-FIND with related-study counts | Patient Root is negotiated **and** `(0020,1200)` is returned — optional, not to be counted on | rows ∝ **patients**, not studies | studies added to or removed from a patient | a delete and an add cancelling out within one patient; in-place edits |
| Filesystem | directory-timestamp-pruned rescan | always (subject to the mount's timestamps, §6.2) | `stat` ∝ **directories**, not files | creates, deletes, renames | in-place edits of an existing file under an untouched directory |

Three rows are safe to count on across deployments: the filesystem one, the
FHIR one and the DIMSE **census** — the last because it uses the Study Root
model every archive already answers, with no new presentation context. The DIMSE
count probe needs optional Patient Root support. Both DICOMweb capabilities are
advertised ones we read for free from a document we already fetch; where neither
is present — the common case — DICOMweb sweeps, and that is the end of it.

Every "misses" column is covered by the same escape hatch: a full sweep, run
explicitly from ⟳ and on a schedule (§4.6). None of the probes is ever the
*only* thing that runs — they decide how fast the common case is, not whether
the tree can ever become correct.

#### 4.4.1 DICOMweb — one capability, otherwise sweep

**Nothing in the DICOMweb standard answers this question.** QIDO-RS defines
Studies, Series and Instances resources and nothing above them, so there is no
standard analogue of the DIMSE patient-level query (§4.4.3), and nothing in
PS3.18 reports modification times. Neither is the DIMSE census (§4.4.3) portable
here: a QIDO study response is already a fixed baseline attribute set (PS3.18
Table 6.7.1-2) that `includefield` can only extend, so there is no "ask for
less" to exploit.

What is left is read from the **PS3.18 Annex H capabilities document** that
plan 41 §4 already parses on connect (`query_capabilities`,
`dicomweb/mod.rs:411`):

- **`CHANGES-RS` with `level`** (gateway plan 16) → cursor replay, below.
- **A `patients` resource** advertising `NumberOfPatientRelatedStudies` → the
  count probe of §4.4.3 over a different transport. It stays in scope because it
  costs nothing to discover and speaks only DICOM attributes — no vendor
  identifiers, no translation layer. Build it after the DIMSE one, and only when
  a deployment that has it is actually in front of you.
- **Anything else** → `Unknown("no delta capability")`, *without issuing a
  request*, and the connect is a full QIDO sweep under a painted tree.

That last bullet is where **Orthanc, the cloud services, and every archive we do
not recognise** land, and it is deliberate. A vendor's private change log may
well exist, but reading one means translating its internal resource identity
into DICOM UIDs and keeping that mapping somewhere — a per-product adapter
inside the snapshot, for one product. Not worth it: every such archive is
treated as a plain DICOMweb archive, gets the painted tree and the background
sweep, and is no worse off than today.

**Ask the capabilities document; never probe speculatively.** Plan 41 §4's rule
holds without exception here, and a server whose capabilities cannot be read is
`Unknown`, not a candidate for a guessed endpoint.

*Related, but not a delta question:* DICOMweb is also the one backend that emits
no partial results today, because the client does not page QIDO (plan 45 §1).
Adding `limit`/`offset` paging would let the sweep stream into the tree the way
DIMSE and the filesystem already do — a plan-45 improvement that compounds with
this one, since `Unknown` → sweep is the DICOMweb path in essentially every
deployment.

##### The gateway cursor replay

`CHANGES-RS` with `level` is a cursor replay — plan 41's poller already does
this within a session, and the only missing piece is persistence. With a
*complete* snapshot and a stored cursor, `poll_changes(Some(cursor))` once,
then:

- `Batch { scopes: [], truncated: false }` → `UpToDate`. No top-level query runs
  at all; reconnect costs one HTTP round trip regardless of archive size. It is
  the best case in this plan — and it is available only to gateway-backed
  connections, so nothing else in the design may depend on it.
- `Batch { scopes, truncated: false }` → `Scoped`.
- `truncated: true` / `Unsupported` / transport error → `Unknown`. Truncation
  explicitly means "no per-patient claim can be trusted" (`watch.rs`), so it
  must not be mistaken for an empty delta.

The poller also writes its cursor back through `set_probe_state` as it advances,
so a long session does not lose its place on a crash, and its first poll of the
*next* session starts from the stored cursor rather than from `None` — which
also makes plan 41's per-patient markers survive a restart instead of silently
resetting. That last part works even with no snapshot stored, which is what
`ProbeStateOnly` (§6.1) sells.

Deletes are visible here only if the gateway emits delete events (gateway
plan 16); if it does not, they surface at the next full sweep.

#### 4.4.2 FHIR — `_lastUpdated`

`_lastUpdated` is a standard FHIR search parameter on the resource's
server-assigned modification instant — a **true** change timestamp, unlike
`StudyDate`. The probe issues the existing `ImagingStudy` search with one extra
parameter, `_lastUpdated=gt{stored instant}`, and maps every returned study to a
`ChangedScope`. The new probe state is the server's response `Bundle.meta
.lastUpdated`, or the newest `meta.lastUpdated` seen, never the client's clock —
clock skew between workstation and server would otherwise silently skip changes.

The `query_studies_cancellable` FHIR path already builds `common_params`
(`fhir/mod.rs:249`), so this is one more `push`, plus following
`Bundle.link[next]` — which plan 45 §7 records as an outstanding correctness bug
anyway and which this probe must not inherit.

Deletes are not reported by a search. Where the server supports type-level
history, `GET [base]/ImagingStudy/_history?_since=…` does include deletion
entries; probe it once, remember the answer in `probe_state`, and treat its
absence as "deletes wait for the sweep".

#### 4.4.3 DIMSE — a lean census first, a count probe only where it exists

There is no change feed in DIMSE and no portable "modified since" query key, so
the lever is a different one: **ask for less**. Two ways to do that, and the
order between them matters more than either does on its own.

##### What can be relied on

Study Root is the model to build against. IHE RAD requires it of an Image
Manager/Archive, and this app already negotiates it and nothing else
(`pdu.rs:15-17`). Patient Root is an *optional* model: common, but not
something to design a phase around — and the retired Patient/Study Only model
is not a target at all. So the primary DIMSE probe has to work at STUDY level,
and anything patient-level is an opportunistic bonus on top.

##### Primary: the Study Root UID census

Ask the query we already ask, but for two keys instead of twenty:
`StudyInstanceUID` + `PatientID`, at STUDY level, no other return keys. The
response *count* is unchanged — one per study, there is no way around that under
Study Root — but each response carries two attributes instead of a full study
record, which is where the transfer and parse cost of a large C-FIND actually
sits. Then:

- UID in the census, not in the snapshot → new; scope it.
- UID in the snapshot, not in the census → deleted; scope it, and the targeted
  re-query returning nothing removes it.
- UID in both → untouched, and nothing is transferred for it.

Only the scoped studies are then queried in full. On an archive where little
changed, that is one lean census plus a handful of targeted queries, against
today's one fat sweep.

Two properties worth being precise about:

- **It is exact for additions and deletions.** A UID census is a complete
  inventory, so unlike any count-based probe it cannot be fooled by a delete and
  an add cancelling out. It cannot see an *edit* that leaves the UID in place —
  a corrected description, a 1:1 replaced study — which is what the scheduled
  sweep (§4.6) is for.
- **The win is a constant factor, not an order of magnitude.** Row count is
  unchanged, so a server whose C-FIND cost is dominated by the search rather
  than by returning attributes will barely improve. Expect 2–4×, measure before
  believing it, and note that it needs **no new presentation context** — which
  is precisely why it is the primary: it is available on every archive this app
  can already talk to.

##### Opportunistic: the Patient Root count probe

*Where* Patient Root is supported, a PATIENT-level C-FIND returns one row per
patient carrying `NumberOfPatientRelatedStudies (0020,1200)`. An archive with
5 000 patients and 50 000 studies answers that with a tenth of the responses,
which is a real order-of-magnitude saving rather than a constant factor:

- patient present, count unchanged → untouched, no scope;
- count changed, or patient unknown to the snapshot → `ChangedScope::patient(id)`;
- patient in the snapshot, absent from the probe → scope it too.

Two caveats, both handled by capability memory in `probe_state`, and both
reasons this is the *second* thing to build, not the first:

- **Patient Root must be negotiated.** The probe adds
  `PATIENT_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_FIND` as an offered abstract
  syntax. A server that rejects the presentation context → fall to the census,
  remembered so it is not retried every connect.
- **The count attributes are optional** (Type 3 return keys). A server that
  answers with them absent or empty on every row → fall to the census,
  remembered. A server that returns them for *some* rows: treat a missing count
  as "changed", which is correct-but-slower rather than wrong.

And it is the **less exact** of the two: a delete-and-add within one patient
leaves the count identical and the patient unscoped. So where both are
available, the sensible combination is the count probe to narrow *which patients
to census*, not to skip the census — the ladder is "count probe narrows, census
confirms", and either alone is still better than the sweep.

Because neither probe sees in-place edits, the status line must not claim "up to
date" for DIMSE the way it can for a feed. `UpToDate` here renders as "no new or
removed studies", which is precisely what was checked (§5).

The count-probe rules are also what a dcm4chee-style DICOMweb `patients`
resource would be read with (§4.4.1), so write them in a way a second
transport can reuse — but write them for DIMSE first and generalise when that
second transport is actually in front of you.

*Optional, and lower value than either:* a date-windowed study-level C-FIND
(`StudyDate ≥ last sweep − 7 days`). It catches new studies with a recent
`StudyDate`, but `StudyDate` is the study's date, not the archive's insertion
date, so a migration or an import of older exams is invisible to it. The census
supersedes it on every axis except cost; build it only if the census measures
badly on a real archive.

#### 4.4.4 Filesystem — prune the walk by directory timestamps

The filesystem backend already paints instantly, so what it needs is the other
half: not re-`stat`-ing 200 000 files to discover that three changed.
`scan_and_sync` walks every file and compares mtimes (`scan.rs:176-205`). A
directory's mtime changes when an entry is created, deleted or renamed inside it
— which is exactly what "new DICOM files arrived" looks like. So:

- the index gains a `directory(root, path, mtime, entry_count)` table, written
  during each scan;
- the walk consults it before descending: if a directory's mtime **and** entry
  count both match what the last scan recorded, its subtree is skipped whole;
- the resulting touched paths go through the existing `sync_paths` → `apply_sync`
  → `IndexDelta` path (plan 35), and `refresh_studies` produces the node content
  — so this probe reuses the watcher's entire downstream, unchanged.

This is a real trade: an **in-place content edit of an existing file** under an
otherwise untouched directory is missed, because the file's own mtime is never
looked at. In a DICOM archive files are written once, and the in-session case is
covered by the watcher — but "missed" must mean recoverable, so:

- an explicit **Full rescan** in the connection's context menu and in Settings,
  which ignores the directory table for one run;
- the pruned scan is what ⟳ does; a full rescan is what the user does when
  something looks wrong;
- a per-connection switch, because directory mtime granularity is a property of
  the filesystem, not of the app — some SMB/NFS mounts are coarse or lazy.
  Default **on for a local root, off for a network path**, with the reason in the
  tooltip.

`StoreLayout::PatientStudySeries` (plan 34) is now the default layout, so for
folders this app writes, directory pruning maps one-to-one onto tree scopes: an
unchanged patient directory means an unchanged patient, and the probe's answer
is already in tree coordinates.

### 4.5 The scoped merge — already built

Every probe needs removals limited to what it actually re-asked about; using
`reconcile_patients` there would delete the entire rest of the tree. This plan
specified `reconcile_scopes` for that, and **plan 47 built it**
(`tree_update.rs:395`), along with the patient-scoped worker that drives it and
the `added`/`updated`/`removed` reporting on `UpdateOutcome`:

```rust
pub fn reconcile_scopes(
    cursor: &mut TreeCursor<'_>,
    scopes: &[ChangedScope],
    fresh: Vec<Patient>,
) -> UpdateOutcome
```

So a `Scoped` outcome from any probe is not new machinery here — it is plan 47's
reload verb with a different caller, which is precisely what plan 47 §4.8
anticipated ("one verb, three callers": the menu action, the feed, and this
plan's probes). Nothing in §4.4 needs to invent a downstream.

### 4.6 Write-back, and when a full sweep still runs

`on_patients_loaded` stores the snapshot when, and only when, the result is a
complete `Ok` for an unfiltered query that was not stopped:

- `Ok` + not stopped → `store(key, &tab.patients, complete = true, probe)`.
- Stopped by the user, or `Err` → `complete = false`. A partial snapshot is
  still worth painting next time (with a hint saying it is partial), but it can
  never take the `UpToDate` shortcut — a probe against an incomplete snapshot
  returns `Unknown` by construction.
- A search-filtered query writes nothing.
- A `Scoped` refresh updates the affected rows and `fetched_at`; it does not set
  `complete` on a snapshot that did not have it.

Because no probe is exact (§4.4, "Misses"), a full sweep still runs:

- when the user presses ⟳ (that is what ⟳ has always meant);
- when the probe returns `Unknown`;
- when the snapshot is older than a configurable **max age between full sweeps**
  (default 24 h), checked at connect — so an archive that is only ever probed
  still gets re-grounded daily, in the background, under a painted tree.

### 4.7 Why this is not one generic index

The filesystem backend already does, internally, what this plan describes:
persistent store, warm snapshot before the slow phase, delta against the store,
reconcile. The obvious conclusion is to lift that into one mechanism every
backend shares. It is worth writing down why that is the wrong move, because the
resemblance is real and the reasoning is not obvious.

**Two caches, at two granularities, with two claims to authority.**

`filesystem_cache.db` is an **instance-level index of a source we own**. The
scan reconciles it against the disk, so afterwards it is *authoritative*: series
and instance queries are answered from it without touching disk, and
`ReferenceQueryable`, `refresh_studies`, `patient_paths` and deletion all read
it as fact. That is legitimate because the folder is the archive — nothing can
change it without the app being able to see that it changed.

The snapshot in this plan is a **study-level view of a source we do not own**,
and it is deliberately *not* authoritative: §4.1's invariant says every series,
instance and retrieval goes live, always. Generalising "the filesystem's index"
to remote archives would mean caching series and instances for them — which is
exactly the thing §4.1 forbids, because a stale series list does not merely look
wrong, it produces a retrieve that fails or fetches a superseded object.

So the two are not the same cache at different scopes. They are a cache we may
trust and a cache we may not, and the boundary between them is the one safety
property this plan has.

**The delta question does not generalise either — for protocol reasons, not
implementation ones.** What makes "briefly scan for the delta" work on disk is a
cost structure the DICOM query protocols do not have:

| | Filesystem | DIMSE / QIDO | FHIR |
| --- | --- | --- | --- |
| Cheap enumeration, separate from fetching content | yes (`readdir`) | no — a C-FIND/QIDO response *is* the content | no |
| Per-item change token | yes (mtime, size) | **no equivalent exists** | yes (`_lastUpdated`) |

The scan is worth doing because it converts *N* expensive parses into *N* cheap
`stat`s plus *k* parses, where *k* is the change count. Remote archives offer no
such trade: there is no way to ask "which studies changed" without asking for the
studies. The DIMSE census (§4.4.3) is the closest analogue — enumerate UIDs
cheaply, fetch details for what moved — and it is weaker precisely where the
table says so: no change token, so it sees additions and deletions but not
edits. FHIR is the one remote backend with a real change token, which is why it
is also the one remote probe that can be relied on.

**What *is* shared, and already is.** The shape generalises completely, and
after §4.3 and §4.5 nothing in this plan re-implements it:

- warm snapshot → `StudyQueryObserver::partial` (plan 45), now used by the cache
  *and* the filesystem index through one path;
- delta → `ChangedScope` (plan 41), spoken by the watcher, the feed and every
  probe here;
- apply → `reconcile_scopes` / `reconcile_patients` (plans 45 and 47);
- re-ask one scope → plan 47's reload worker.

That is the generic implementation the resemblance is pointing at, and it exists.
What stays per-backend is the one thing that genuinely differs: *what question
this archive can be asked*. A `DeltaProbe` trait with four implementations is
the honest shape for that — not because the app has four ways of doing the same
thing, but because the four protocols answer four different questions.

## 5. UI

Minimal, because the tree already renders during loading.

- **Header**: while refreshing a seeded tab, the existing spinner row reads
  `Cached view from 14:02 — updating…`. Where a probe ran it says what it
  actually checked and found — `up to date` (feed), `no new or removed studies`
  (a census checked the study list, not its contents, §4.4.3),
  `updating N patient(s)…` — and
  where none is available it simply stays `updating…` for the length of the
  sweep, which is the common case and needs no explaining to the user. A
  cached-but-incomplete snapshot says `partial cached view`.
- **Stale marker**: a new `BrowseHint::Cached { age, complete }` drives it. It
  clears when the refresh reconciles. This is a distinct state from the amber
  `folder_changed` dot, which means "something changed that this tree cannot
  show" — here we know exactly what we are doing about it.
- **What the update brought**: after the reconcile, mark added/changed patients
  through the existing `changed_patients` set (plan 41's per-patient marker), so
  the difference the update made is visible rather than a silent reflow.
- **Full refresh**: ⟳ keeps meaning "full sweep now". Add `Full rescan` to the
  filesystem connection's context menu (§4.4.4) and mention in ⟳'s tooltip that
  it ignores the probe.
- **Query-on-connect off**: do not paint automatically — the user asked not to
  query. Offer a `Show last known view` button in the `BrowseHint::Available`
  area, which paints the snapshot without querying and leaves the stale marker up.
- **Settings → Cache**: a third block beside the preview and RT caches — master
  switch, size (default 256 MB), max age between full sweeps, snapshot count and
  size, `Clear cached archive views`, and the path on hover. Per-archive control
  is in the connection settings, not here (§6).

## 6. The per-connection setting

Global Settings carries the master switch (§5), but the real decision is
per archive: a site may cache its research node freely and be forbidden from
caching the clinical PACS, and the filesystem probe's trade-off is a property of
*that mount*, not of the workstation. So the control lives where
`query_on_connect`, `change_poll_secs` and `watch` already live — in the
connection record, in `connections.toml` and in the connection settings dialog.

**It is an opt-out.** Every field below defaults to the full behaviour through
`#[serde(default)]`, so existing connection files keep parsing and gain the
feature without being edited, and switching it off restores exactly what the app
does today.

### 6.1 Remote connections — `archive_cache`

New field on `DimseConfig`, `DicomWebConfig` and `FhirConfig`, in
`config/enums.rs` beside `WatchMode` and `StoreLayout`:

```rust
/// What a connection may remember about its archive between sessions (plan-46).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveCacheMode {
    /// Paint the last known patient/study tree at once, then bring it up to
    /// date with the cheapest delta this backend can answer.
    #[default]
    RememberAndUpdate,
    /// Keep no patient data on disk. The probe's own state — a feed cursor, a
    /// `_lastUpdated` instant, a capability flag — is still persisted, so
    /// change markers survive a restart; connecting is a full query.
    ProbeStateOnly,
    /// Remember nothing at all. Every connect is a full query, as before
    /// plan 46.
    Off,
}

impl ArchiveCacheMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::RememberAndUpdate => "Show last view, then update (recommended)",
            Self::ProbeStateOnly    => "Update faster, but store nothing",
            Self::Off               => "Always query in full",
        }
    }
    pub const ALL: [Self; 3] = [Self::RememberAndUpdate, Self::ProbeStateOnly, Self::Off];
}
```

| Mode | Snapshot on disk | Paint at connect | Refresh | Feed cursor survives restart |
| --- | --- | --- | --- | --- |
| `RememberAndUpdate` (default) | yes | instant | delta probe, sweep on `Unknown` or max-age | yes |
| `ProbeStateOnly` | no | no — spinner, as today | full query | yes |
| `Off` | no | no | full query | no |

`ProbeStateOnly` deserves its honesty note in the hover text: with no snapshot
there is no tree to apply a delta to, so it cannot make *connecting* faster.
What it buys is that plan 41's per-patient change markers resume from where the
last session left off instead of silently resetting, and it does so with nothing
on disk but an integer. It exists for a site that forbids PHI at rest, not as a
middle ground for performance.

**Switching off deletes.** Changing a connection to `ProbeStateOnly` or `Off`
drops that archive's snapshot immediately, through the same `forget_archive`
call the connection-delete path uses (`navigation.rs:430`). A cache that is
switched off must discard what it holds, not merely stop adding to it —
anything else leaves patient data on disk for a user who explicitly said no. The
same applies to the global master switch.

Dialog: one row in `connection_settings_dialog.rs` directly after *Query on
connect*, a `ComboBox` shaped like the existing *Store layout* / *Watch folder*
rows, shown for the three remote kinds:

> **Remember this archive:** `[ Show last view, then update (recommended) ▾ ]`
>
> *Hover:* "Keep this archive's patient and study list on this computer, so
> reopening it shows the last known view at once while it is brought up to date
> in the background. The list is stored locally — turn this off for archives
> whose data may not be kept on this workstation. Series, instances and images
> are never stored by this setting."

### 6.2 Filesystem connections — `fast_rescan`

A filesystem connection keeps no snapshot (§3) — its index already is one — so
`archive_cache` would have nothing to switch. What it has instead is the pruned
walk (§4.4.4), and that switch answers a different question: whether this
*mount's* directory timestamps can be trusted.

```rust
/// Whether a folder rescan may skip subtrees whose directory timestamp and
/// entry count are unchanged since the last scan (plan-46 §4.4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FastRescan {
    /// On for a local root, off for a network path — the same distinction
    /// `WatchMode`'s advice already makes.
    #[default]
    Auto,
    On,
    /// Re-stat every file on every scan. Pre-plan-46 behaviour.
    Off,
}
```

This is a **reliability** switch, not a privacy one, and the plan should not let
the two blur: the `directory` table lives in `filesystem_cache.db` and holds
directory paths, which under `StoreLayout::PatientStudySeries` contain patient
identifiers — but that file already holds full instance records including
patient names, so this adds no new exposure and `archive_cache` does not govern
it. *Full rescan* (§5) remains available regardless of the mode and is the
recovery path when a mount turns out to lie about its timestamps.

Dialog: one row directly after *Watch folder*, which is the setting it is
closest to in kind.

> **Rescan:** `[ Automatic (fast on local folders) ▾ ]`
>
> *Hover:* "A fast rescan skips folders whose timestamp has not changed since
> the last scan, which is what makes reopening a large archive quick. Some
> network shares report folder timestamps unreliably — choose 'Check every file'
> for those, or use Full rescan once if something looks missing."

### 6.3 Precedence

| Global switch | Per-connection | Result |
| --- | --- | --- |
| off | anything | nothing stored, nothing painted; the global block offers the wipe |
| on | `RememberAndUpdate` | full behaviour |
| on | `ProbeStateOnly` / `Off` | as §6.1 |

The global switch is the site-wide "no" and always wins; the per-connection
field is the per-archive refinement. Nothing reads the per-connection value
without the global one, so there is one place to check and it is the backend
build site (`build_backend`), where the probe capability is handed out — a
connection set to `Off` simply gets no `DeltaProbe`, which is a state every
caller already handles.

## 7. Lifecycle and bounds

| Question | Decision |
| --- | --- |
| Identity | `sqlite_cache::archive_key(connection)` — the archive, not the saved connection record. Renaming a connection keeps its snapshot; re-addressing it does not. |
| Bound | Total DB size (default 256 MB) with whole-snapshot LRU eviction by `last_used_at`; plus a hard age cut (snapshots older than 30 days are dropped, never painted). |
| Format changes | `SNAPSHOT_GEN` const, as `THUMB_GEN`/`RT_SCAN_GEN`; a mismatching row is ignored and replaced. `probe_state` is opaque JSON, so a new probe needs no migration. |
| Connection deleted or re-addressed | `forget_archive` at `navigation.rs:430`, alongside the preview and RT caches. The filesystem `directory` table is scoped by root and follows the existing root eviction (`evict_stale_roots`). |
| Caching switched off for a connection, or globally | The snapshot is dropped at once, by the same `forget_archive` (§6.1). Switching a cache off must discard what it holds. |
| Broken/unwritable cache | `soft_fail` — the app behaves exactly as it does today, with a `warn!`. |

Size sanity: ~50 000 studies at roughly 1 KB each (mostly the attributes JSON)
is ~50 MB for a very large PACS, which the 256 MB default comfortably holds.

## 8. PHI on local disk

This writes patient names, IDs, birth dates and study descriptions for **remote**
archives to the workstation's config directory. `recent_items.db` and
`series_preview.db` already hold patient identifiers, so there is precedent and
an existing disclosure, but this is the first store that holds an archive's
*whole patient list*, and the plan should not pretend otherwise:

- The feature is switchable globally and **per connection** (§6), defaulted on
  but opt-out, so a site that forbids local PHI at rest can turn it off for the
  archives that matter without losing the app. `ProbeStateOnly` is the setting
  for exactly that case: no patient rows on disk, but the feed cursor persists,
  so change markers still survive a restart.
- Switching it off **deletes** the snapshot rather than merely stopping new
  writes (§6.1).
- `Clear cached archive views` wipes it; deleting a connection wipes its share.
- The 30-day age cut bounds how long anything lingers.
- Document it in `doc/` next to the other caches, with the file path.

Worth deciding explicitly before phase 1 whether the default is **on** or
**off**. Default-on gives the benefit to everyone who never opens Settings;
default-off is the conservative choice for a clinical deployment. Recommendation:
**on**, with the disclosure in Settings — the alternative is that the feature
effectively does not exist for most users. This is a site-policy call, not an
engineering one.

## 9. What could go wrong

1. **A stale node is acted on.** The user clicks a study the archive no longer
   has. Expanding it issues a live `query_series` that returns nothing, and the
   study must show as empty with a clear message, not panic and not silently
   look loaded. Needs an explicit test.
2. **A probe's "nothing changed" is wrong.** The single most damaging failure in
   this plan, because it is silent. Every probe fails *closed*: truncated feed,
   missing count attributes, rejected presentation context, unreadable directory
   mtime and an incomplete snapshot all produce `Unknown`, never `UpToDate`. The
   scheduled full sweep (§4.6) is the backstop for the cases none of them can
   see at all.
3. **Painting under the wrong generation.** Seeding before `query_generation`
   is bumped would let the previous query's in-flight results land in the seeded
   tree. Order is fixed in §4.3 and worth a comment at the site.
4. **Positional side-arrays.** Seeding goes through
   `TreeViewState::from_patients`; every later change goes through `TreeCursor`.
   No new positional code is introduced — which is the main reason this plan is
   small.
5. **Directory pruning on a lazy filesystem.** Mitigated by the per-connection
   default (local on, network off) and by Full rescan; if it proves unreliable
   in the field, the switch is the whole rollback.
6. **Credentials narrowing visibility.** A session with a narrower token sees
   fewer patients; its sweep would then write a snapshot that "loses" patients
   the wider session cached. Mitigation: the snapshot is keyed by archive, as in
   plan 37, and the cost is bounded — the next wide session rewrites it in full.
   Accept and document; splitting by credentials would fragment the cache for
   little gain.
7. **A snapshot that was never true.** Only complete, non-stopped, unfiltered
   results are stored as `complete`. Everything else is marked partial and can
   never skip a refresh.

## 10. Phases

1. **Store + paint + reconcile.** `src/archive_tree_cache/`, the snapshot
   emitted as the query's first partial and stored on its result (§4.3),
   `BrowseHint::Cached`, the `ArchiveCacheMode` field + dialog row (§6.1) and
   the Settings block, `forget_archive` wiring on both. No new merge code —
   plan 45's partial path and plan 47's `reconcile_scopes` are the downstream.
   Full sweep only, no probes. *This alone
   delivers most of what was asked: the tree is there instantly and the update
   runs behind it.* Ship the opt-out in this phase, not later — a caching
   feature that cannot be turned off should never reach a user.
2. **The probe seam, plus the one capability that is already built.**
   `DeltaProbe`, `DeltaOutcome`, `ProbeState`, `reconcile_scopes`, the
   scheduled-sweep rule, the capabilities read that answers "no delta
   capability" without a request (§4.4.1), and — because plan 41 already did the
   hard part — persisting the gateway cursor. Every other backend returns
   `Unknown`, so the seam and its fallback get exercised on the path every
   connection actually takes.
3. **Filesystem directory pruning** — `directory` table, pruned walk, Full
   rescan action, the `FastRescan` field + dialog row (§6.2). Touches the index,
   not the cache. **First of the new probes, because it is the only one whose
   availability does not depend on what a server implements** — every filesystem
   connection benefits, and the large-folder-on-a-share case is where the
   current cost is most visible.
4. **DIMSE Study Root UID census** — lean two-key C-FIND, diff against the
   snapshot's UID set, targeted full query for what moved. No new presentation
   context, so it works against every archive the app can already talk to.
   Measure the constant factor on a real PACS before and after; if a lean C-FIND
   is not meaningfully cheaper there, this phase is not worth keeping.
   *Then, only if a target deployment actually supports it:* the Patient Root
   count probe as a narrowing step in front of the census (§4.4.3). Optional
   model, optional return keys — treat it as a bonus for the archives that have
   it, never as the DIMSE plan.
5. **The long tail** — dcm4chee's `patients` resource (§4.4.1) and FHIR
   `_lastUpdated` (§4.4.2). Both small; FHIR additionally rides on the
   `Bundle.link[next]` paging fix plan 45 §7 already owes. Last because they
   reach the fewest connections, not because they are hard.

Phases 3–5 are independent; the order is by how many connections each one
actually helps, which is not the same as how exact or how elegant each one is.
Re-order by which archive is hurting the user in front of you.

**Not in any phase:** a per-product adapter for a vendor's private change log.
DICOMweb archives we do not recognise sweep, by design (§4.4.1). If that ever
becomes the bottleneck, the answer is to ask the vendor for the Annex H
advertisement, not to teach this app a second identity model.

## 11. Testing

Unit (machine-independent, per the repo rule):

- Round-trip: `store` then `load` reproduces the patient/study tree exactly,
  with `load_state = NotLoaded` and empty series.
- **Snapshot equals a fresh query.** Seed a tree from a snapshot, reconcile the
  "fresh query" result into it, and assert it equals the tree a rebuild would
  have produced — the same shape as `delta_matches_requery` in `tree_update`,
  which is the test that keeps plan 35 honest.
- `reconcile_scopes`: removes inside a patient-granular scope, inside a
  study-granular scope, and touches nothing outside either.
- Expansion and loaded series survive a reconcile of a seeded tree.
- Probe dispatch, one test each: `UpToDate` → no query issued; `Scoped` → only
  those patients queried; `Unknown` → full sweep. Plus, per backend, that the
  documented failure produces `Unknown` and not `UpToDate` — truncated feed,
  absent `NumberOfPatientRelatedStudies`, rejected Patient Root context,
  incomplete snapshot.
- **A capabilities document with neither `changes` nor a `patients` resource
  yields `Unknown` and issues no further request.** This is the path essentially
  every DICOMweb connection takes, so it is the one that must be pinned;
  plan 41's `a pre-plan-16 capabilities document must still deserialize` test is
  the sibling to extend.
- DIMSE census against the existing mock C-FIND responder: an unchanged UID set
  yields `UpToDate`; an added UID, a removed UID, and a simultaneous
  add-and-remove within one patient each yield the right scopes — that last one
  is what distinguishes the census from a count probe and must be pinned.
- DIMSE count probe (if built): count unchanged, count changed, patient vanished,
  count attribute missing on some rows, Patient Root context rejected → falls to
  the census rather than to the sweep.
- Filesystem pruning: a fixture tree where one leaf directory's mtime is bumped
  → only that subtree is stat-ed and the resulting `IndexDelta` matches what a
  full scan produces. (The "equals a full scan" assertion is the important one.)
- Generation mismatch, age cut, and a corrupt DB file all degrade to "no cache".
- Config: a `connections.toml` written before this plan parses with
  `archive_cache = RememberAndUpdate` and `fast_rescan = Auto`; each mode
  round-trips through serde; `Off` produces no `DeltaProbe` from
  `build_backend`.
- Switching a connection to `Off` drops exactly that archive's rows and leaves
  every other archive's intact.

Manual GUI checklist (the user verifies; see `.claude/skills/verify`):

1. Connect to a large archive, wait for the full query, disconnect, reconnect —
   the tree appears immediately, header says `Cached view from …`.
2. While it updates: expand a study → series load live; open a series → viewer
   works.
3. Add a study to the archive between sessions → after the refresh it is in the
   tree; with the gateway feed, without a full query (check the log line).
4. DIMSE: add a study between sessions → the count probe scopes that patient and
   only that patient is re-queried (log line); timing versus a full ⟳.
5. Filesystem: drop a file into one subfolder of a large root → the pruned scan
   finishes in a fraction of the full one and the tree shows it; then Full
   rescan and confirm the tree is identical.
6. Delete a study between sessions → it disappears after the sweep (and, on the
   feed, after the probe).
7. Stop the query at a check-in, reconnect → `partial cached view`, and a full
   sweep still runs.
8. Search while a cached tree is shown → search behaves as today and nothing is
   written to the cache.
9. Settings → clear the cache → next connect is a cold query again.
10. Connection settings → set *Remember this archive* to **Always query in
    full** → the snapshot for that archive disappears from the Settings stats at
    once, and the next connect behaves exactly as it did before this plan, while
    other connections keep their cached views.
11. Set it to **Update faster, but store nothing** → connect is a full query,
    but a change made while the app was closed still marks the patient.
12. Filesystem → set *Rescan* to **Check every file** → timing matches a full
    scan; back to **Automatic** → fast again, same tree.
13. Delete the connection → its snapshot is gone (check `stats()` in Settings).

---

## Implementation notes (phases 1–2)

What shipped, and where it departs from the text above.

- **The store** is `src/archive_tree_cache/` over `archive_tree.db`, shaped like
  the other two app-level caches (`schema` / `read` / `write` / `maintenance` /
  `tests`) and sharing `sqlite_cache.rs`. The schema is §4.2's, plus a
  `sort_idx` column on both row tables: patients are re-sorted on merge, but a
  study list is kept in arrival order and `merge_patients` *appends* studies it
  has not seen, so a snapshot restored in a different order would reconcile into
  a tree a rebuild would not have produced. That is what
  `a_seeded_tree_reconciles_to_what_a_rebuild_would_produce` pins.
- **`store` takes `Option<&ProbeState>`**, not `&ProbeState` (§4.2). A full
  sweep finishes on the UI thread, which never held the probe state; `None`
  means "keep what is stored", because a sweep is no evidence that a feed cursor
  became invalid, and resetting it would make the next session replay or skip.
- **Paint** goes through `StudyQueryObserver`'s *receiving* end rather than
  through a `QueryForwarder::partial` call (§4.3). `TaskResult::CachedTreeLoaded`
  lands in the same `partial_inbox`, is merged by the same `merge_patients`, and
  sets the same `partial_applied_at` — so the reconcile condition, the
  duplicate-partial tolerance and the absence of a `seeded_from_cache` flag are
  all exactly as §4.3 argued. It is one message rather than a `partial` plus a
  separate hint, because *Show last known view* has no query running and so no
  partial pipeline to ride; the handler merges straight in for that case.
- **⟳ takes no shortcut, and paints nothing.** `refresh_tab_from_backend` is now
  a full sweep (`RefreshKind::FullSweep`) and `connect_tab` is the one caller
  that asks for the cached path. §4.6 only required ⟳ to skip the *probe*;
  skipping the paint as well is the stronger reading of "that is what ⟳ has
  always meant" — the tree is already on screen, and re-showing a stored copy of
  it would be noise at the moment the user is trying to find out what is really
  there.
- **A failed or stopped refresh never downgrades a stored snapshot.** §4.6 says
  `Err` and "stopped" store `complete = false`, which was written for a tree
  that came from the query. Once a snapshot is painted into the tree first, that
  rule would let one dropped connection mark a complete view partial and cost
  every later connect its probe shortcut, on no evidence at all. `may_store`
  refuses that case (and an empty partial tree); `BrowseHint::Cached` is what
  records where the tree came from, so no new field was needed.
- **The opt-out** is `ArchiveCacheMode` on the three remote configs, folded with
  the global switch by `navigation::archive_cache_policy` into
  `ArchiveCachePolicy { snapshot, probe_state }`. `build_backend` hands out no
  `DeltaProbe` for `Off`, as §6.3 requires; the global switch is applied at the
  policy site because `build_backend` is also called by trans-move and the
  workspace loader, neither of which should be reading `settings.toml`.
- **`ProbeStateOnly` drops the rows and keeps the row.** `forget_patients`
  deletes an archive's patients and studies and sets `complete = 0` with zero
  counts, so the surviving snapshot row carries the cursor and nothing else —
  and a probe against it can only answer `Unknown`.
- **Cursor persistence** (§4.4.1) is in `change_poll.rs`: the poller seeds from
  `probe_state(key).feed_cursor` and writes back only on a real advance. With a
  stored cursor the first poll of a session reports real changes instead of
  establishing silently, which is what makes plan-41's markers survive a
  restart.
- **The DICOMweb probe** replays `CHANGES-RS` from the stored cursor, following
  `done: false` up to `MAX_PROBE_PAGES` (20) — a backlog longer than that is
  cheaper to answer with the sweep than to page through on the connect path.
  Every documented failure produces `Unknown`: no advertised feed (checked
  against the capabilities document, with **no request issued**), no stored
  cursor, truncation, transport error.
- **`Scoped` re-queries one patient per distinct patient ID**, not one per
  scope: `reconcile_scopes` is what limits removals to the scope, so a
  study-granular scope still re-asks its patient. An `Err` from any of them
  abandons the whole probe result and sweeps — one unreachable patient must not
  be read as a deletion.
- **`fetched_at` is the last-*sweep* clock, and a delta does not move it.**
  §4.6 says a `Scoped` refresh updates `fetched_at`, but that would let an
  archive whose probe keeps answering postpone its scheduled full sweep for
  ever — which is the one thing §4.6's max-age rule exists to prevent. `store`
  therefore takes a `SnapshotOrigin`: `Sweep` moves the clock, `Delta` refreshes
  the rows and keeps it. An `UpToDate` answer writes no rows at all.
- **§9.1 ("a stale node is acted on")** is answered in two places: an expanded
  study the archive answered with no series now carries a `(no series)` row with
  a hover explaining it may have been removed, and the status line says the same
  thing instead of "Loaded 0 series".
- **Not built:** the filesystem `directory` table and pruned walk (§4.4.4, phase
  3), `FastRescan` (§6.2), the DIMSE census and count probe (§4.4.3, phase 4),
  dcm4chee's `patients` resource and FHIR `_lastUpdated` (§4.4.2, phase 5). All
  four backends other than gateway-backed DICOMweb therefore return
  `Unknown` and sweep, which is the path §4.4 was written around.
