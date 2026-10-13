# Plan 57 — RT bundle metadata via instance-level query

## Goal

Today the RT bundle sweep learns how plans, structure sets and doses link up
by **retrieving** each new RT object up to a stop tag (`extract.rs`,
`TAG_STOP_*`). That works on every archive. On some archives it is expensive:

- **C-MOVE** gets every object in full: every contour payload and every dose
  grid, beam doses included. The stop tag bounds only the parsing.
- **C-GET / WADO-RS** stop the transfer at the stop tag. Each object still
  costs one association or HTTP request, plus an abort, so a plan with 30 beam
  doses costs 30 round trips. The server may also read each whole file before
  it notices the abort.

An archive that returns sequence attributes at IMAGE level (C-FIND return
keys / QIDO-RS `includefield`) can give us the same information in the
per-series instance query that **Phase A already runs**:

- RTDOSE → Referenced RT Plan Sequence
- RTPLAN → Referenced Structure Set Sequence
- RTSTRUCT → Referenced Frame of Reference Sequence → … → Contour Image
  Sequence

For those archives, Phases 1/2 retrieve nothing. For archives that cannot
answer, the current retrieve path stays as the fallback, **decided per
instance**.

## Evaluation

### What the bundle needs, and whether a query can supply it

Every field `extract.rs` reads, with the key that would carry it:

| Info | Field | Source attribute | Depth |
|---|---|---|---|
| Plan | label/name/date/time | (300A,0002/3/6/7) | top, already requested |
| Plan | `num_tx_beams` (was `num_beams`) | distinct Referenced Beam Numbers in Fraction Group Seq (300A,0070) › Referenced Beam Seq (300C,0004) › (300C,0006) | 2 |
| Plan | `referenced_rtstruct_uid` | (300C,0060) › (0008,1155) | 1 |
| ~~Plan~~ | ~~`referenced_images`~~ | moved to bundle load time (§7), not read by the sweep any more | — |
| Struct | label/date/time | (3006,0002/8/9) | top, already requested |
| Struct | `num_rois` | count of (3006,0020) items | seq |
| Struct | `referenced_images` | (3006,0010) › (3006,0012) › (3006,0014) › (3006,0016) › (0008,1150/1155), plus study/series UIDs on the way | **4** |
| Dose | comment/type/summation | (3004,0006/4/A) | top, already requested |
| Dose | `referenced_plan_uid` | (300C,0002) › (0008,1155) | 1 |
| Dose | `referenced_beam_number` | (300C,0002) › (300C,0022) › (300C,0004) › (300C,0006) | 3 |
| Dose | `referenced_rtstruct_uid` | (300C,0060) › (0008,1155), else Plan Overview (300C,0116) › (300C,0060) › (0008,1155) | 1–2 |
| Dose | `frame_of_reference_uid` | (0020,0052) | top |
| Dose | `extent_mm` | IPP, IOP, Rows, Columns, Pixel Spacing, Number of Frames, Grid Frame Offset Vector | top |

**The plan no longer needs Beam Sequence (300A,00B0) / Ion Beam Sequence
(300A,03A2).** For a VMAT plan these are hundreds of KB of control points.
Before this plan they gave two things:

- **The beam count.** It is now counted from the fraction groups, as the
  distinct Referenced Beam Numbers across all of them (not the sum of Number of
  Beams (300A,0080), which double-counts a beam shared by two fraction groups).
  Fraction groups reference only the beams that are delivered, so setup beams
  drop out and the overview says "n Tx beams". The RT Fraction Scheme Module is
  User Optional in the RT Plan IOD, so a plan without Fraction Group Sequence
  has an *unknown* count (`None`). The overview then shows no count. It never
  shows 0.
- **The DRR references** (Referenced Reference Image Sequence (300C,0042) per
  beam). Nothing in the overview needs them now that the "n RT images" line is
  dropped. They are read from the full plan, which the viewer retrieves anyway
  when the bundle is opened (§7). Setup-beam DRRs stay included, since the full
  plan has every beam.

So the plan's query answer is small, and the gateway (below) caches it like any
other element. All the fields can be expressed as return keys. Sequence keys are sent as a
sequence with **one item that holds the nested return keys** (PS3.4 C.2.2.1.3).
That form is well defined. A zero-length sequence key ("give me everything") is
not, and we avoid it.

### Where the gain is real, and where it is not

- **C-MOVE archives**: the biggest gain. The sweep stops pulling every dose
  grid. Only the card previews then need full objects: one anchor dose and one
  structure set per bundle, in the background preview pass.
- **C-GET / DICOMweb**: one association or HTTP request per object goes away,
  but few bytes are saved. The gain is latency and server load, and it is
  largest on scopes with many beam doses.
- **Filesystem**: a local header read is already cheap. Out of scope; the
  index already parses references (`filesystem/parser/refs.rs`) if this is
  ever wanted.
- **FHIR**: no instance-level query. It keeps the fallback.

### Archive support is the main uncertainty

IMAGE-level sequence return keys are **optional keys**, and archives vary a lot:

- Many DB-backed SCPs only return what they index. Unsupported keys come back
  omitted or zero-length.
- Some (e.g. dcm4chee-arc) return attributes per a configurable attribute
  filter, so support may be a site configuration step.
- Some read the stored file to answer, which is slow but complete.
- Some reject an identifier with unknown or sequence keys outright (A900 /
  Cxxx), or answer QIDO with HTTP 400 for an `includefield` they do not know.
- Some return a sequence but **truncate it**: only the first item, an item
  count limit, or the nested levels dropped.

The last case is the dangerous one. `RtStructInfo::referenced_images` is
cached and drives the viewer's image load directly
(`rtstruct_worker::load_from_cached_references`). A truncated Contour Image
Sequence would load a volume with slices missing, and the result would persist
in `rt_bundle_cache`. **We cannot tell an attribute the archive did not return
from an attribute absent in the object** just by looking at one response. So
the design needs (a) a per-instance completeness check and (b) a one-off
per-archive verification against a real header read.

### Reference counterpart: dicom-gateway plan 37

The archive backend of `dicom-gateway` (plan 37, branch `instance-leve-find`,
`src/archive/extended.rs`, `src/dicomweb/server/qido/params.rs`) answers
exactly these queries. Its behaviour, which this plan relies on and should be
tested against:

- **Extra keys need a scope.** Keys without a column ("extended keys") are only
  answered when the query names one SeriesInstanceUID or SOPInstanceUID. The
  sweep always names both Study and Series UID.
- **Refused, never ignored.** Anything it cannot answer (no scope, bulk data, a
  value on a binary VR) is refused: C-FIND `0xC000` with an Error Comment
  (0000,0902), or QIDO-RS 400 with the message as body. It never silently
  drops a key.
- **Absent keys come back empty, at every level.** A key the instance lacks is
  returned empty: a zero-length value, or an empty sequence. Inside sequence
  items, every requested nested key is present too, empty where the item lacks
  it. So "present" in §2 really does mean "answered".
- **Sequences are cut down, not truncated.** A sequence key with an item
  returns every item, cut down to the item's keys. An empty sequence key
  returns the element whole.
- **Dotted paths share their prefix.** Dotted `includefield` paths with a
  common prefix are merged into one item tree
  (`includefield=30060010.30060012.0020000D&includefield=30060010.30060012.30060014.0020000E`
  builds one nested item).
- **The size cap only limits caching.** Elements are cached per instance up to
  64 KB. A larger one is still answered, but is read from the file on
  **every** query. The sweep no longer asks for Beam Sequence, so the only
  candidate is a very large structure set's Referenced Frame of Reference
  Sequence (roughly 600+ referenced images). That is one more reason §3 sends
  the extended keys only for series that hold instances to resolve.
- **Unreadable files are left out.** An instance whose file cannot be read is
  left out of an extended answer, while the plain query still lists it. The
  sweep takes `live` from the plain query (§3), so such an instance still goes
  down the retrieve path and ends up in `failed`, as today.

### A latent bug this exposes

`do_cfind_stream_cancellable` (`dimse/cfind.rs:151-155`) treats a C-FIND
**failure** status as "done" and returns `Ok`. A rejected query is then
indistinguishable from "this series has no instances". For an enriched query
that a strict SCP rejects, `diff_scope` would treat the series as queried and
empty, and report every cached row in it as gone. The enriched query must
surface the failure status as `Err`. That fix is worth making for all C-FIND
callers anyway.

## Design

### 1. Backend: an opt-in enriched instance query (`backend/mod.rs`)

```rust
/// IMAGE-level query returning each instance's identifier as a data set,
/// with `keys` (a template: top-level and nested return keys) requested on
/// top of the usual ones. `Ok(None)`: this backend cannot ask. A rejected
/// query is `Err`, never an empty `Ok`.
fn query_instances_with_keys(
    &self, study: &str, series: &str, modality: &str, keys: &InMemDicomObject,
) -> Result<Option<Vec<(Instance, InMemDicomObject)>>, BackendError> { Ok(None) }
```

- **DIMSE**: merge `keys` into the existing `query_instances` identifier and
  return the decoded identifiers. It needs a cfind variant that returns `Err` on
  a failure status (see above).
- **DICOMweb**: turn the template into `includefield` values by walking it,
  one dotted path per leaf (`300C0002.300C0022.300C0004.300C0006`). Paths,
  not top-level tags: a bare top-level tag returns the whole element, and for a
  structure set's (3006,0010) that is far more than the leaves we read. Treat an empty sequence in
  the JSON (`{"vr":"SQ"}` or `"Value": []`) as present. Convert each
  QIDO JSON data set to `InMemDicomObject` with the existing
  `json_instance::retrieve` machinery (`prepare_metadata` + `dicom_json::from_value`),
  which already smooths over server quirks.
- **`caching_backend`, `recording_backend`**: forward the call.
- **Filesystem, FHIR**: keep the default `None`.

The template has the same shape as a C-FIND identifier, so DIMSE uses it
as-is, and it is the one place that says what the sweep asks for.

### 2. Keys and extraction (`app/rt_bundle_worker/extract.rs`)

- Add `query_keys(kind) -> InMemDicomObject` next to the tag constants. The
  module that reads an attribute is also the one that asks for it.
- Generalise `plan_info` / `rtstruct_info` / `dose_info` and
  `rtstruct_worker::parse_referenced_images` from `&DefaultDicomObject` to
  `&InMemDicomObject`. `FileDicomObject` derefs to it, so existing call sites
  do not change. **The same builders then run on a C-FIND identifier and on a
  retrieved header**, so the two paths cannot drift.
- Add `query_answer_complete(kind, &InMemDicomObject) -> bool`. It checks that
  every key the template asked for is **present** in the identifier (an empty
  value is fine: that means "supported, absent in this object"), and that every
  returned sequence item carries the nested leaf keys asked for (no
  half-populated items). Anything else is incomplete.

- `plan_info` changes, for both paths at once:
  - `num_beams: usize` becomes `num_tx_beams: Option<usize>`, counted from the
    fraction groups (see Evaluation).
  - `referenced_images` and `plan_image_refs` leave the sweep (§7).
  - The retrieve path keeps `TAG_STOP_RTPLAN`. Fraction Group Sequence
    (300A,0070) sorts before Beam Sequence, but Referenced Structure Set
    Sequence (300C,0060) sorts after it, so the stop tag cannot move up.

`RT_SCAN_GEN` goes to 5 ("plan rows count treatment beams from the fraction
groups and carry no image references"). Old plan rows are ignored and
re-derived on the next open. The `ref_images` column of `rt_plan` is no longer
written. It can stay, or be dropped by the schema code.

Otherwise the cached infos are the same values, built by the same functions on
both paths.

### 3. Sweep (`app/rt_bundle_worker/mod.rs`)

Phase A runs as today: a plain `query_instances` per RT series gives `live`,
and `diff_scope` gives `fetch`. The plain query stays the freshness check, so
re-opening an unchanged scope costs exactly what it does now. Then, a new step
between Phase A and Phase 1:

1. For each series that holds at least one instance in `fetch`, and whose kind
   is allowed (verdict not `Unsupported` (§4), setting not `off` (§5)), call
   `query_instances_with_keys` **once per series**. That is one extra round
   trip for each changed series only. A fully cached series is never asked
   again, which matters on an archive that reads large elements from the file
   on every query (see the gateway notes above).
   - `Ok(Some(_))`: keep each identifier, by SOP Instance UID. Instances not
     in `fetch` are ignored.
   - `Err`: `warn!` with the archive's message (the C-FIND Error Comment
     (0000,0902), or the HTTP body), and fall back for **this series only**.
     The refusal may be about this one series (a scope rule, a key it cannot
     answer for this SOP class), so it says nothing about the next. A run on
     an archive that refuses every query pays one failed query per changed
     series, and the verdict (§4) then stops it for later runs.
   - `Ok(None)`: the backend cannot ask; skip the step for the rest of the
     run.
2. Partition `fetch` into instances whose identifier is
   `query_answer_complete` (**resolved**: build the info with the shared
   builders, `put_*` it to the cache, add it to the working set) and the
   remaining instances (**fallback**: Phases 1/2 as today).

With nothing left to retrieve, Phases 1/2 send one progress update and are
skipped. Bundles appear right after Phase A.

Phase 3 currently runs only when `header_only`. It must also run when
**anything was resolved by query**: those objects have no contours or grid in
hand, so their cards need the background pass. On C-MOVE this replaces
"retrieve every dose in full during the sweep" with "retrieve one anchor dose
per bundle in the background". Check that `TransferMeter::with_abort` is
honoured on the C-MOVE path. If it is not, the pass still yields between
objects, just not mid-object.

### 4. Per-archive verification (`rt_bundle_cache/`)

This handles truncated or flattened sequences that still look complete.

- New table `rt_query_caps(archive_key, kind, verdict, scan_gen, checked_at)`,
  with `verdict ∈ {Verified, Unsupported}`. A missing row means unknown.
- **Unknown**: the first time a run resolves an instance of that kind by
  query, it also header-retrieves **one** of them (preferring the one with the
  most sequence items, e.g. the structure set with the most contour images) and
  compares the two infos for equality.
  - Equal: record `Verified`.
  - Different: record `Unsupported`, `warn!` the differing fields, and send
    every instance of that kind in this run down the fallback path.
  - Until the verdict is in, only that one instance's data may be cached; the
    others wait for it. The check runs before the partition in step 2, so in
    practice the comparison is the first retrieve of the stage.
- **Refused everywhere**: when every enriched query of a kind in a run was
  refused (`Err`), record `Unsupported` too, so later runs do not pay the
  failed queries again. A run with some refusals and some answers records
  nothing from the refusals.
- **Rescan** (`ignore_cache`) and an `RT_SCAN_GEN` mismatch clear the verdict,
  so an archive reconfiguration or upgrade gets re-checked.
- Cost: at most one header retrieval per kind per archive, ever.

`Verified` does not stop the per-instance completeness check. It only rules out
truncation that would otherwise pass.

### 5. Setting (`config/connections.rs`, connection settings dialog)

Per connection: `rt_metadata_query = "auto" | "off"`, default `auto`.

- `off` restores today's behaviour exactly. It is the escape hatch for an
  archive whose answers pass verification but are still wrong in a case the
  sample missed.
- The dialog shows the stored verdict per kind (verified / not supported /
  not yet checked) and a "Re-check" button that clears it.

### 6. Logging

One `info!` per run: `N resolved by query, M by retrieve (K incomplete
answers), verdicts plan=… struct=… dose=…`. This is how a user diagnoses why
an archive is still slow.

### 7. Plan → RT Image references at load time (revises plan-53)

The sweep keeps **listing** RT Image series in Phase A (`RtImageLocations`:
SOP UID → study, series, SOP class). Only the plan side moves:

- **Overview**: `rt_images_line` and the "n RT images" row line go
  (`ui/rt_bundle_viewer.rs`). `assemble_bundles` no longer fills
  `RtBundle::rt_images`. The field and `located_plan_images` move out of
  assembly.
- **Bundle state**: `RtBundleUpdate` carries the scope's `RtImageLocations`
  (an `Arc`, sent with each update), and the patient's bundle state keeps it.
- **View**: `TreeAction::ViewRtPlan` / `ViewRtDose` carry that
  `Arc<RtImageLocations>` instead of `rt_images: Vec<BundleRtImage>`. The tab
  keeps it until the plan arrives.
- **Plan load**: `rtplan_worker::load_rtplan_into_mpr` already retrieves the
  full plan (`get_instance_object`). It also runs `plan_image_refs` on it. That
  function moves out of `extract.rs` next to the RT plan parser and is unit
  tested there as before. It sends the refs along with `TaskResult::RtPlanReady`.
- **Resolve**: `on_rt_plan_ready` (`task_handler/rt.rs`) runs
  `located_plan_images(refs, locations)` and calls `set_rt_image_refs`, so the
  MLC pane gets exactly the list it gets today, only after the plan has loaded
  rather than at once. The pane loads RT Images only on request anyway, so
  nothing visible changes there.
- A plan opened outside a bundle has no locations and gets no RT Images, as
  today.

The beam count changes in the UI: "n Tx beams" (or no count when unknown) in
the bundle row, the card, and the detail line (`rt_bundle_viewer.rs`, the
three `num_beams` sites).

## Risks

- **False "complete" answers** (truncated or reshaped sequences) are cached and
  drive image loading. Mitigated by §2's leaf-key check, §4's verification
  against a real read, the `off` switch, and Rescan. What remains: an archive
  that truncates only above some item count that the verification sample did
  not reach. Picking the largest structure set as the sample addresses that
  case.
- **Strict SCPs rejecting the enriched identifier.** Handled by `Err` →
  plain-query fallback, which needs the C-FIND failure-status fix.
- **Query cost.** An archive that answers from the files (the gateway, for any
  element over its 64 KB cache cap) reads every file of the series for an
  enriched query. That is still far cheaper than the retrieves it replaces,
  and §3 limits it to changed series. Still, a series that has one new dose
  among 30 cached ones makes the archive read all 30 headers. Narrowing the
  query to the new SOP Instance UIDs would avoid that, but the gateway's scope
  rule accepts a single SOP Instance UID only (no list). Accept the cost:
  it is a disk read on the archive, not a transfer.
- **QIDO `includefield` with dotted paths** is interpreted inconsistently
  across servers. The gateway merges paths with a common prefix; others may
  not, or may reject dotted paths outright (400 → per-series fallback, then
  `Unsupported`).

## Steps

1. Make C-FIND surface failure statuses as `Err` (all callers; check that the
   tree query and other callers cope), with a test.
2. Generalise the `extract.rs` builders and `parse_referenced_images` to
   `&InMemDicomObject`. No behaviour change.
3. Plan changes, independent of the query path (§2, §7):
   - fraction-group beam count;
   - `RT_SCAN_GEN` 5;
   - the "Tx beams" label;
   - drop the "n RT images" line;
   - DRR refs resolved from the loaded plan.

   Tests:
   - the count is distinct across two fraction groups that share a beam;
   - no Fraction Group Sequence gives `None`;
   - `on_rt_plan_ready` with locations gives the same `BundleRtImage` list
     that assembly gave before.

   This step can ship on its own.
4. Add `query_keys(kind)` and `query_answer_complete`. Tests:
   - **Perfect-SCP test**: build a full synthetic object per kind, filter it
     through the template (keep only the requested keys and nesting), and
     assert that the builders give equal infos on both. This catches a
     template that forgets an attribute the builder reads.
   - **Truncating-SCP test**: drop the nested leaves or later items and assert
     that the answer is incomplete, or fails verification.
5. Add the trait method, DIMSE + DICOMweb implementations, and forwarding in
   the wrappers. Unit-test template → includefield (one dotted path per leaf)
   and QIDO JSON (nested sequences, empty `{"vr":"SQ"}` and `"Value": []`) →
   object. Unit-test that a C-FIND `0xC000` with an Error Comment becomes an
   `Err` carrying the comment.
6. Add the verdict table and verification logic, with a mock-backend test:
   equal → Verified; truncated → Unsupported and every instance falls back.
7. Sweep integration: resolved/fallback partition, and the Phase 3 condition.
8. Add the connection setting, dialog status, and run summary log.
9. Update the module docs (`rt_bundle_worker/mod.rs` header, `rt_bundle_cache`
   header), the user docs in `doc/`, and add a note to plan-53 that the
   plan → image references are resolved at load time (§7).

## Manual test checklist

0. **Step 3 alone, before any query work**, on any archive. The overview shows
   "n Tx beams" (a plan with setup beams shows fewer than before) and no
   "n RT images" line. Open a bundle whose plan references DRRs, setup-field
   DRRs included. The MLC pane in ROI mode shows the same images as before.
1. **dicom-gateway archive backend** (plan 37), over both DICOMweb and DIMSE,
   with a VMAT plan. Same expectations as item 2 below. The gateway caches
   every key the sweep asks for (no element over 64 KB). Re-open without
   changes: the gateway's log shows no file reads for the RT series (no
   enriched query was sent).
2. **Another DICOMweb server that returns nested sequences** (configure it if
   needed).
   Open a patient with a plan, structure set and beam/plan doses after a
   Rescan. The log shows the instances resolved by query and one verification
   retrieve per kind. The bundles are identical to `off` (same grouping,
   labels, Tx beam counts, dose list). The cards fill in from the
   preview pass.
3. On the same archive, **View** a bundle. The structure set's images load
   completely (no blank slices), and the dose overlays correctly.
4. **DIMSE C-MOVE archive with support**. The sweep finishes without moving the
   dose grids. The log shows only anchor doses retrieved, in the preview pass.
5. **Archive without support** (or one that rejects the keys). The bundles
   appear as before, the verdict shows "not supported", and the next open
   makes no enriched query.
6. **Setting `off`**. The behaviour matches today's (log: everything by
   retrieve).
7. **Rescan** clears the verdict; the next open verifies again.
8. **Re-open** without changes: everything comes from the cache and nothing is
   retrieved, as today.

## Open questions

- Which archives other than dicom-gateway matter (dcm4chee-arc, Orthanc, a
  vendor PACS, a TPS archive)? That decides how much the fallback and the
  verdicts get exercised in practice.
- Is the one-off verification retrieve (§4) wanted, or is the per-instance
  completeness check enough for trusted archives? I recommend keeping it: the
  failure mode it guards against (a partial image list driving the volume load)
  is silent and gets cached.
