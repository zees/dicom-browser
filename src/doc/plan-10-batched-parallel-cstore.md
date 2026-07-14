# Plan 10 — Batched, parallel C-STORE for trans-move (send)

Status: **implemented** (✅, 2026-07-14). Backend + app-worker change. No public
trait break; adds `store_shard` / `store_parallelism` / `store_chunk_size` to
`DicomBackend` (all with defaults) and reworks the Direct-mode send worker into
the shard engine described below. Decisions taken on the open questions in §11:

1. RT ordering is **always on** (no setting).
2. `dicom-ul` **does** expose the A-ASSOCIATE-RJ result structurally
   (`Error::Rejected { association_rj.result }`), so §6.1/§6.2 are implemented
   structurally in `assoc.rs` (`EstablishClass` + `classify_rejection` /
   `classify_connect_io`); the retrieve-side string heuristic moved to
   `backend::is_retryable_transfer_error`.
3. Backend-source retrieval is **just-in-time** per instance while the store
   association is open (no pipelining), with the pre-existing retry ladder.
4. Chunk size default **25** (`cstore_chunk_size`, Expert settings).
5. `SeriesStart` is emitted **per phase** (label = series label, or
   "<phase> — N series" plus one log line per series); the dialog renders it
   unchanged as the current progress group.

Today every instance sent to a DIMSE target opens its **own** association, sends a
single C-STORE, and aborts. This plan replaces that with a **shard-per-association**
model: many C-STOREs per association (batching) run across a bounded pool of
concurrent associations (parallelism), with a **defined send order for RT objects**
and **backpressure handling** when the target stops accepting associations.

See also `plan-08-layering-assessment.md` (`backend/` owns IO/networking),
`plan-06-send-rs-client.md` (the other push transport), and the receive-side
precedent in [dimse/cget.rs](../backend/dimse/cget.rs) which already offers
`SeriesGet` (one association per series) vs `ParallelInstanceGet` (one per
instance, parallel).

The batched-association mechanics are a **port from the DICOM Gateway project**
(`dicom-gateway`, formerly `dicom-broker`) — see §2.1 for exactly what is ported
versus what is net-new here.

---

## 1. Problem — current behaviour

**One association per instance.** [`do_cstore_object`](../backend/dimse/cstore.rs#L109)
calls `establish_dimse_assoc` at the top and `assoc.abort()` at the bottom, once per
object. There is no association reuse anywhere. A 300-slice CT series =
300 A-ASSOCIATE-RQ/AC → C-STORE → A-ABORT cycles.

**Two send paths, one of them fully serial.**

| Source | Worker | Concurrency |
|---|---|---|
| Backend | [`run_backend_trans_move`](../app/trans_move_worker.rs#L152) | 8-thread pool **per series**, with a hard barrier between series |
| Local files | [`run_local_send`](../app/trans_move_worker.rs#L302) | **none** — a plain `for` loop, one instance at a time |

**Extra friction for a whole-patient send:**

- The per-series barrier means RT singletons (RTStruct/RTPlan/RTDose), which usually
  sit last in the spec, are processed dead-last, each on a 1-thread pool
  (`workers = 8.min(1) = 1`).
- Association setup is paid ~1150× for a typical RT patient (see §3).
- **No send ordering.** Nothing guarantees images arrive before the RT objects that
  reference them. Fine for lazy-reference SCPs, wrong for SCPs that validate
  references on ingest.
- **No backpressure.** A store-side `establish` failure is a hard error
  ([`do_cstore_object`](../backend/dimse/cstore.rs#L122) → `BackendError`). If the
  target refuses because its association limit is momentarily exhausted, that
  instance is lost, not retried. (The ad-hoc `contains("association")` retry at
  [trans_move_worker.rs:132](../app/trans_move_worker.rs#L132) is on the **retrieve**
  side only.)

---

## 2. Goals

1. **Batch** — reuse one association for many C-STOREs (amortize handshake cost).
2. **Parallelise** — run up to `max_associations` associations at once, sharing work
   across a single queue instead of an 8-thread-per-series pool with barriers.
3. **Order RT objects** — images first, then **RTStruct → RTPlan → RTDose**.
4. **Handle backpressure** — a transient "too many associations" rejection
   **reschedules** the shard instead of erroring it.
5. **Unify the two paths** — local-files send uses the same engine as backend send.
6. **One coherent concurrency limit** — drive the pool from `max_associations`; stop
   stacking an app-layer pool on top of the backend semaphore.

Non-goals: changing the retrieve side, C-MOVE Push, or SEND-RS Push; changing the
public `DicomBackend` trait shape beyond adding one method.

---

## 2.1 Provenance — ported vs new

The batched-association mechanics are a **port from the DICOM Gateway project**
(`dicom-gateway`, formerly `dicom-broker`), whose SCU already does multi-SOP-class
association negotiation and a per-instance C-STORE loop. The gateway links below
assume that repo is checked out as a **sibling directory** of this one
(`../../../dicom-gateway/`); adjust the base if your layout differs.

| Piece | Source | Where |
|---|---|---|
| Batched C-STORE (many C-STOREs over one association, per-instance `message_id`) | **Port** — [`execute_cstore`](../../../dicom-gateway/src/dimse/scu/cstore.rs) | §4.4 |
| Multi-PC association negotiation from `&[(abstract_syntax, transfer_syntax)]` | **Port** — [`establish_association_cstore`](../../../dicom-gateway/src/dimse/scu/client.rs) | §4.1, §7 |
| Per-instance PC lookup by SOP class | **Port** — [`find_pc_for_abstract_syntax`](../../../dicom-gateway/src/dimse/scu/cstore.rs) | §4.4 |
| Concurrency cap via a counting semaphore | **Already here** — `max_associations` ([mod.rs](../backend/dimse/mod.rs#L131)); the gateway uses a tokio `Semaphore` the same way ([send/handlers.rs](../../../dicom-gateway/src/dicomweb/server/send/handlers.rs)) | §6, §8 |
| Parallelism across associations (sharding one push) | **New** — the gateway pushes each transaction over a *single* association | §4.3 |
| RT send ordering | **New** — the gateway streams in retrieve order, no ordering | §5 |
| Reschedule on transient A-ASSOCIATE-RJ | **New / optional** — the gateway has no reactive reschedule (semaphore admission only) | §6 |

The gateway batches but does **not** parallelise within a single push and does
**not** order objects — those two, plus the optional reactive reschedule, are the
genuinely new work in this plan. Everything else is lift-and-adapt.

---

## 3. Worked example — an RT patient (one study)

| Series | SOP Class | ~Inst | Shards @ chunk 50 |
|---|---|---|---|
| CT | CT Image Storage (`…1.1.2`) | 300 | 6 |
| MR T1 | MR Image Storage (`…1.1.4`) | 200 | 4 |
| MR T2 | MR Image Storage | 200 | 4 |
| PET | PET Image Storage (`…1.1.128`) | 250 | 5 |
| RTStruct | RT Structure Set Storage (`…1.1.481.3`) | 1 | 1 |
| RTPlan | RT Plan Storage (`…1.1.481.5`) | 1 | 1 |
| RTDose | RT Dose Storage (`…1.1.481.2`) | 1–3 | 1 |
| **Total** | | ~1153 | **~22 associations** |

Today: **1153 associations**, series-sequential, RT objects last and single-threaded.
After: **~22 associations**, ≤ `max_associations` (10) at a time, RT objects ordered.
≈ **52× fewer** association setups.

The 128-presentation-context limit never bites: each shard carries **one** SOP class,
so each association negotiates **one** presentation context.

---

## 4. Design

### 4.1 The unit of work — a *shard*

```
Shard {
    study_uid:     String,
    series_uid:    String,
    sop_class_uid: String,   // homogeneous within a shard
    transfer_syntax: String, // the TS to propose/negotiate for this shard
    instances:     Vec<InstanceRef>,   // ≤ chunk_size entries
    order_rank:    u8,       // 0 = image, 1 = RTStruct, 2 = RTPlan, 3 = RTDose
}
```

`InstanceRef` abstracts *how the object is obtained* so one engine serves both
sources:

- **Local files**: `InstanceRef::Path(PathBuf)` → `dicom_open_file`.
- **Backend**: `InstanceRef::Remote { sop_uid, sop_class_uid }` → the shard worker
  calls `source.get_instance_object(...)` just-in-time before each C-STORE.

### 4.2 Building shards

For each study → series → instances in the spec:

1. Classify the series by **SOP class UID** of its instances into an `order_rank`
   (see §5). Classify by SOP class UID, not modality — it is unambiguous and already
   present on `TransMoveInstance.sop_class_uid`. (Existing modality helpers
   `is_rtstruct` / `is_rtplan` / `is_rtdose` in [backend/mod.rs](../backend/mod.rs)
   are the modality-based equivalents.)
2. Split the series' instances into contiguous chunks of `chunk_size` → one shard
   each. A 1-instance RT series yields exactly one shard.
3. Determine the shard's transfer syntax from the series (normally homogeneous; see
   §7 for the mixed-TS caveat).

### 4.3 Ordered phases + parallel pool

Group shards by `order_rank` into **four phases** and run them in order with a
**barrier between phases**:

| Phase | rank | Contents | Parallelism |
|---|---|---|---|
| 1 | 0 | All image shards (CT/MR/PET/…) | full — pool of `max_associations` |
| 2 | 1 | RTStruct shards | usually 1 shard (serial) |
| 3 | 2 | RTPlan shards | usually 1 shard |
| 4 | 3 | RTDose shards | usually 1 shard |

Within a phase, all shards go on **one queue** drained by a worker pool of size
`max_associations` (work-stealing: a worker that finishes a small shard grabs the
next). The barrier between phases is what enforces the RT ordering in §5.

Ordering applies **across the whole send** (all images of all studies before any RT
object). Per-study pipelining is a possible later optimisation but is not worth the
complexity here — a whole-patient send is the target case and global phases are the
safe default for cross-referenced RT data.

### 4.4 The shard worker (one association, many C-STOREs)

**Port from `dicom-gateway`.** This is the gateway's proven pattern, adapted: its
[`establish_association_cstore`](../../../dicom-gateway/src/dimse/scu/client.rs)
negotiates the presentation contexts, [`find_pc_for_abstract_syntax`](../../../dicom-gateway/src/dimse/scu/cstore.rs)
picks the `pc_id` per instance, and [`execute_cstore`](../../../dicom-gateway/src/dimse/scu/cstore.rs)
sends one C-STORE-RQ (with a caller-supplied `message_id`) and awaits the RSP on the
already-open association. The loop, per-instance `message_id`, and graceful teardown
all come straight from there; the only new part is that we drive it from a shard.

New backend method (mirrors `do_cstore_object` but loops):

```rust
// in impl DimseBackend
pub(super) fn do_cstore_shard(
    &self,
    sop_class_uid: &str,
    proposed_ts: &[&str],
    objects: &mut dyn Iterator<Item = Result<DefaultDicomObject, BackendError>>,
    on_result: &mut dyn FnMut(StoreOutcome),   // per-instance progress
) -> Result<(), BackendError>;
```

Body:

1. `acquire_assoc_permit()` (the existing semaphore — see §8).
2. `establish_dimse_assoc` negotiating **one** presentation context for
   `sop_class_uid` with `proposed_ts`. A plain establish failure is a hard error;
   only if the optional reschedule (§6.1) is in scope, classify **transient**
   rejections and return a typed `Retryable` error *without* consuming the instances.
3. For each object from the iterator, with an **incrementing `msg_id`** (today it is
   hard-coded to `1` at [cstore.rs:156](../backend/dimse/cstore.rs#L156)):
   send command PDV → `send_dataset_chunks` → `receive_cstore_rsp` → report
   `StoreOutcome` for that instance.
4. `assoc.release()` (graceful A-RELEASE), **not** `abort()`, at end of shard.

The existing helpers [`send_dataset_chunks`](../backend/dimse/cstore.rs#L197) and
[`receive_cstore_rsp`](../backend/dimse/cstore.rs#L243) are reused unchanged.

---

## 5. RT send order (explicit requirement)

**New work** — the gateway streams instances in retrieve order with no ordering
guarantee, so the phasing below is layered on top of the ported batching engine, not
inherited from it.

RT objects form a reference chain:

```
RTDose ──references──▶ RTPlan ──references──▶ RTStruct ──references──▶ image series
```

So the safe ingest order is the reverse of the reference direction. The send order
is therefore, strictly:

1. **All image series** (CT, MR, PET, …) — rank 0
2. **RT Structure Set** — rank 1
3. **RT Plan** — rank 2
4. **RT Dose** — rank 3

Enforced by the phase barriers in §4.3: a phase's shards must **all** report a
terminal C-STORE-RSP before the next phase starts. RTDose that spans several
instances (per-beam doses) is still a single rank-3 phase.

Classification by SOP class UID:

| Rank | SOP Class UID | Object |
|---|---|---|
| 1 | `1.2.840.10008.5.1.4.1.1.481.3` | RT Structure Set Storage |
| 2 | `1.2.840.10008.5.1.4.1.1.481.5` | RT Plan Storage |
| 2 | `1.2.840.10008.5.1.4.1.1.481.8` | RT Ion Plan Storage |
| 3 | `1.2.840.10008.5.1.4.1.1.481.2` | RT Dose Storage |
| 0 | anything else | image / other |

> Decision point: enforce ordering **always**, or make it a setting? Default =
> always (correctness for validating SCPs; the cost is only that RT objects can't
> overlap images, which is negligible — a handful of tiny objects). A "send
> unordered (faster)" toggle can be added later if a target is known to lazy-resolve.

---

## 6. Association backpressure

### 6.0 Baseline — cap concurrency, don't oversubscribe (no new logic)

The primary mechanism is **admission control**, and it already exists. The DICOM
Gateway bounds outbound associations with a tokio `Semaphore` acquired before every
association ([send/handlers.rs](../../../dicom-gateway/src/dicomweb/server/send/handlers.rs));
this repo has the equivalent in the `max_associations` counting semaphore
([`acquire_assoc_permit`](../backend/dimse/mod.rs#L131)). Sizing the shard pool to
`max_associations` (§8) means we never *initiate* more associations than configured,
so a cooperative target is never refused in the first place. **This baseline needs no
new backpressure code** — it falls out of §8.

> Correction to earlier drafts of this plan: the gateway does **not** reactively
> reschedule a C-STORE when the target sends A-ASSOCIATE-RJ. Outbound failures are
> counted as `failed` and the instance fails. The only A-ASSOCIATE-RJ handling in the
> gateway is the *inbound* SCP refusing connections when it is full
> ([scp/run.rs](../../../dicom-gateway/src/dimse/scp/run.rs) — "Max associations
> reached, sending A-ASSOCIATE-RJ"). So the reschedule policy below is **net-new,
> optional** work, not a port.

### 6.1 (Optional, new) — when the baseline is not enough

Reactive reschedule matters only when the target's *real* limit is **below**
`max_associations` — e.g. the PACS is shared with other clients, so it refuses us even
though we're within our own cap. There the semaphore alone can't prevent a refusal,
and without reschedule those instances fail. Implement §6.2–§6.3 only if that case is
in scope.

### 6.2 Classify the establish failure

A-ASSOCIATE-RJ carries a *result* and *reason* (PS3.8 §9.3.4):

| Result | Reason (source = provider-presentation) | Treat as |
|---|---|---|
| 2 rejected-**transient** | 1 temporary-congestion | **retryable** |
| 2 rejected-**transient** | 2 local-limit-exceeded | **retryable** |
| 1 rejected-**permanent** | any | hard error |

Also treat as retryable: TCP connection refused / reset / timeout during establish
(the target may be at capacity below the socket layer).

> Implementation note / open question: confirm whether `dicom-ul`'s establish error
> exposes the RJ *result* and *reason* structurally. If it does → match on them. If
> it only yields a string → a heuristic (`too large` already has precedent at
> [assoc.rs:154](../backend/dimse/assoc.rs#L154)) classifies transient vs permanent.
> Add a `classify_establish_error(&e) -> EstablishClass` helper in `assoc.rs` and
> **reuse it** to replace the ad-hoc `contains("association")` retrieve-side check at
> [trans_move_worker.rs:132](../app/trans_move_worker.rs#L132).

### 6.3 Reschedule policy

- On a **retryable** establish failure, the worker returns the shard to the queue
  (or retries in place) with **exponential backoff** (reuse the existing backoff
  ladder shape from [`transfer_instance_from_backend`](../app/trans_move_worker.rs#L111)),
  capped at N attempts (e.g. 15, matching the current ladder).
- The instances in the shard are **not** counted as done or errored while retrying —
  progress shows them still pending.
- Only after the backoff ladder is exhausted does the shard's instances become
  errors.
- Cancellation (`cancel` flag) short-circuits the backoff, as it already does on the
  retrieve side.

> Optional enhancement (flag as future): **adaptive concurrency** — on repeated
> transient rejections, lower the effective pool size (the target's real limit is
> below `max_associations`), and raise it again after a quiet period. Baseline plan
> = fixed pool + per-shard backoff, which already converges because a rejected worker
> backs off and frees wall-clock for the others.

---

## 7. Presentation context & transfer syntax

- **One PC per shard** — the shard's SOP class, proposing the series' actual transfer
  syntax so no transcoding is needed (unlike today's per-instance path, which
  re-encodes to whatever the acceptor picks). Optionally also propose Implicit VR LE
  as a fallback.
- The shard worker re-encodes each object to the **accepted** TS (same code as
  [cstore.rs:145-154](../backend/dimse/cstore.rs#L145)), which is a no-op when the
  accepted TS equals the stored TS.
- **Mixed-TS series** (rare): if a series' instances don't share a TS, either (a)
  propose the distinct TS set in the PC and re-encode per instance, or (b) sub-shard
  by TS so each shard stays homogeneous. Same compressed-pixel transcoding limits as
  today — no regression.

---

## 8. Concurrency limit — one, not two

Today: an 8-thread app pool **and** the backend's `max_associations=10` semaphore are
stacked. After:

- The **store engine's pool size = `max_associations`** of the *target* backend.
- Each shard worker still calls `acquire_assoc_permit()` so the semaphore remains the
  single source of truth and stays correct if other operations (queries) run
  concurrently on the same backend.
- Backend-source retrieval keeps taking permits on the **source** backend's own
  semaphore, independently.
- The target SCP must actually accept `max_associations` concurrent associations;
  §6 backpressure is what makes an over-optimistic `max_associations` self-correct
  instead of erroring.

---

## 9. Code changes

| File | Change |
|---|---|
| [backend/dimse/cstore.rs](../backend/dimse/cstore.rs) | Add `do_cstore_shard` (loop of C-STOREs on one association, incrementing `msg_id`, `release()` at end). **Port** the loop + per-instance `message_id` + PC lookup from `dicom-gateway`'s [`execute_cstore`](../../../dicom-gateway/src/dimse/scu/cstore.rs) / [`find_pc_for_abstract_syntax`](../../../dicom-gateway/src/dimse/scu/cstore.rs). Keep `do_cstore_object` for single-object callers. |
| [backend/dimse/assoc.rs](../backend/dimse/assoc.rs) | Multi-PC negotiation from `&[(sop_class, ts)]` — adapt from gateway [`establish_association_cstore`](../../../dicom-gateway/src/dimse/scu/client.rs). **Only if §6.1 in scope:** add `classify_establish_error` → transient/permanent (new; no gateway equivalent). |
| [backend/dimse/mod.rs](../backend/dimse/mod.rs) | Expose a `store_shard`-style entry on the trait or a DIMSE-specific capability; wire `do_cstore_shard`. |
| [backend/mod.rs](../backend/mod.rs) | New optional method e.g. `store_shard(sop_class, ts, objects, on_result)` with a default that falls back to per-instance `store_instance_object` for non-DIMSE backends. |
| [app/trans_move_worker.rs](../app/trans_move_worker.rs) | Replace `run_backend_trans_move` + `run_local_send` internals with a shared **shard engine**: build shards → group into ordered phases → drain each phase with a pool of `max_associations`, reporting the same `TransMoveUpdate` messages. |
| [backend/trans_move.rs](../backend/trans_move.rs) | Add `Shard` / `InstanceRef` types (egui-free, shared like the rest of this module). |
| [config.rs](../config.rs) | Add `cstore_chunk_size` (default ~25–50) to `DimseConfig`; `#[serde(default)]`. |
| [ui/connection_settings_dialog.rs](../ui/connection_settings_dialog.rs) | Optional: expose chunk size under Expert settings, next to `max_associations`. |
| [doc/dcs/05_2_dimse_services.md](../../doc/dcs/05_2_dimse_services.md) | Document batched C-STORE + send ordering + backpressure. |

Progress reporting (`SeriesStart` / `InstanceDone` / `Done` in
[backend/trans_move.rs](../backend/trans_move.rs)) is preserved: the shard engine
emits `InstanceDone` per C-STORE-RSP. `SeriesStart` semantics may shift from
"per series" to "per phase/series group"; confirm the dialog still renders sensibly
(see [ui/trans_move_dialog.rs](../ui/trans_move_dialog.rs)).

---

## 10. Testing

- **Unit** — shard builder: given a spec, assert chunk boundaries, `order_rank`
  assignment by SOP class UID, and phase grouping (images before RTStruct before
  RTPlan before RTDose).
- **Unit** — `classify_establish_error`: transient vs permanent mapping.
- **Integration** — against a test SCP (the repo's C-MOVE SCP scaffolding /
  [dimse/echo.rs](../backend/dimse/echo.rs) patterns): send a multi-series + RT
  study; assert (a) association count ≈ shard count, (b) RT objects arrive after
  images, (c) `msg_id` increments within an association.
- **Backpressure** — SCP configured to reject transiently for the first K
  associations; assert shards are retried and ultimately succeed, not errored.
- Windows note: two filesystem tests fail on Windows independent of this change
  (see the standing memory) — not a regression signal here.

---

## 11. Open questions / decisions

1. **RT ordering always-on vs setting** — plan defaults to always-on (§5). Confirm.
2. **`dicom-ul` RJ introspection** — does establish surface result/reason? Drives
   whether §6.1 is structural or heuristic.
3. **Backend-source retrieve/store coupling** — the shard worker retrieves each
   instance just-in-time while holding the store association open. Acceptable
   (retrieves are fast; still far better than per-instance store associations), or
   should retrieve be pipelined ahead into a bounded buffer? Baseline = just-in-time;
   pipelining is a later optimisation. Note the memory cost of buffering (≈ chunk ×
   `max_associations` × instance size) if pipelining is chosen.
4. **Chunk size default** — 25 vs 50. Bigger amortises more on high-latency links;
   smaller load-balances big series across more workers. Propose 25 as default.
5. **`SeriesStart` progress semantics** under phase grouping — verify dialog UX.
