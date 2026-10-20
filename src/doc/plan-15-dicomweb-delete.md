# Plan 15 — Delete for the DICOMweb backend (tree context menu)

## Context

The tree context menu already has a complete **Delete** pipeline, but only for the
filesystem backend:

- Menu entries in [tree_view.rs](../ui/tree_view.rs) (gated on `has_ref_backend`)
  → `TreeAction::DeleteScope` / `DeleteTree`
- [tree_actions.rs](../app/tree_actions.rs) `handle_delete_scope` /
  `open_delete_tab` → enumeration worker → `TaskResult::DeleteSetReady`
- Confirmation tab with tri-state checkbox tree
  ([delete_tab.rs](../ui/delete_tab.rs)) → `TabAction::StartDelete`
- [delete_worker.rs](../app/delete_worker.rs) →
  `DeleteCapable::delete_instances` ([delete.rs](../backend/delete.rs)) →
  `TaskResult::DeleteDone` → `refresh_from_backend()`

**Goal:** offer the same Delete command on DICOMweb connections. The DELETE verb
is not part of PS3.18, but the DICOM Gateway implements it as a documented
extension (`dicom-gateway/doc/openapi.yaml`):

- `DELETE {base}/studies/{s}`, `…/series/{r}`, `…/instances/{i}` (no patient level)
- `200` + `{"deleted": n}` on success, `404` when nothing matched,
  `405` when deletion is disabled (`[archive] allow_delete`) or unsupported
- Capability is **not** advertised via OPTIONS — a 405 at execution time is the
  only signal.

**User-confirmed decisions:**

1. **Highest-level cover:** reuse the confirmation tab; if the checked set covers
   a whole study send one study-level DELETE, a whole series → series-level,
   otherwise per-instance. Fewest requests, and compatible with archives that
   only support study-level delete (dcm4chee-arc).
2. **Always available** for DICOMweb connections — no per-connection opt-in; the
   confirmation tab is the safety gate, unsupported servers surface the 405.
3. **Delete tree stays filesystem-only** (needs the local reference index).
   DIMSE and FHIR get no delete.

## Changes

### 1. Trait generalization — [delete.rs](../backend/delete.rs)

- `DeleteScope` variants carry the full UID path (DICOMweb needs parents for
  URLs; filesystem ignores them; `handle_delete_scope` has them at hand):
  `Patient(String)`, `Study { study_uid }`, `Series { study_uid, series_uid }`,
  `Instance { study_uid, series_uid, sop_uid }`.
- New `CoverLevel` enum (`Study | Series | Instance`): the highest level a
  cover may be claimed at, derived from the originating scope
  (Patient/Study → `Study`, Series → `Series`, Instance → `Instance`,
  Delete-tree → `Instance`, irrelevant for filesystem). Without it, an
  instance-scope enumeration where "all" = 1 instance would wrongly claim a
  series cover.
- `delete_instances` signature becomes
  `fn delete_instances(&self, checked: &[DeleteTarget], all: &[DeleteTarget], max_cover: CoverLevel, on_progress: …) -> Result<DeleteReport, BackendError>`
  — `checked` replaces the bare SOP-UID list (DICOMweb needs study/series UIDs
  per instance), `all` is the full enumerated set for cover computation.
  Filesystem uses `checked[i].sop_instance_uid` and ignores the rest.
- New trait method `fn removal_notice(&self) -> &'static str` for the tab
  wording: filesystem "moved to the Recycle Bin" vs DICOMweb "permanently
  deleted from the archive" (hardcoded today at
  [delete_tab.rs:388](../ui/delete_tab.rs) and `:432`).
- Update the module doc — it currently states DICOMweb cannot delete.

### 2. `impl DeleteCapable for DicomwebBackend` — [dicomweb/mod.rs](../backend/dicomweb/mod.rs)

- `collect_scope` reuses the backend's own QIDO methods and maps
  `Series`/`Instance` model types to `DeleteTarget` (`file_path: ""`,
  `shared: false`):
  - Instance: `query_instances(study, series)`, filter by SOP UID
  - Series: `query_instances(study, series)`
  - Study: `query_series(study)` + `query_instances` per series
  - Patient: `query_studies(StudyQuery { patient_id, .. })`, then per study as above
- `collect_reference_closure`: `Err` ("not supported") — never reachable since
  Delete tree stays gated on `has_ref_backend`.
- `delete_instances`:
  1. Compute covers as a **pure free function**
     (`fn plan_delete_requests(checked, all, max_cover) -> Vec<DeleteRequestUrl>`)
     for unit-testability: fully-checked study (if `max_cover == Study`) → one
     study URL; fully-checked series (if ≥ Series) → series URL; rest →
     instance URLs.
  2. Issue `self.client.delete(url)` per planned request with a longer
     per-request timeout (`RequestBuilder::timeout`, e.g. 300 s — server-side
     study deletion can exceed the default 30 s client timeout).
  3. Map responses: `200`/`404` → covered SOPs into `DeleteReport::deleted`
     (404 = already gone, same as filesystem's missing-file case); `405` →
     `failed` with "deletion disabled or unsupported by the server"; other →
     `failed` with status + `reqwest_error_chain`-style detail.
  4. `on_progress(instances_processed, checked.len())` after each request.

### 3. Wiring & UI

- [navigation.rs:71-82](../app/navigation.rs): build the DICOMweb backend as a
  concrete `Arc<DicomwebBackend>`, set
  `self.delete_backend = Some(clone as Arc<dyn DeleteCapable>)` like the
  filesystem arm.
- [shell/mod.rs:936](../app/shell/mod.rs): new `has_delete_backend =
  self.delete_backend.is_some()` passed into `show_tree`;
  [tree_view.rs](../ui/tree_view.rs): the four "Delete" buttons gate on
  `has_delete_backend`; "Delete tree" (instance level) keeps `has_ref_backend`.
- [tree_actions.rs](../app/tree_actions.rs): `handle_delete_scope` fills the new
  scope variants with parent UIDs; fix the status text "Delete is only available
  for filesystem backends."; `open_delete_tab` passes
  `delete_backend.removal_notice()` into `DeleteTab::new`.
- [delete_tab.rs](../ui/delete_tab.rs): keep the original `Vec<DeleteTarget>`
  from `set_targets`; `collect_checked` returns checked `DeleteTarget`s (filter
  by checked SOP UIDs); `TabAction::StartDelete` carries
  `{ tab_idx, checked, all, max_cover }`; notice strings come from the
  constructor parameter.
- [delete_worker.rs](../app/delete_worker.rs) /
  [shell/mod.rs:365](../app/shell/mod.rs): pass the new parameters through.

## Out of scope

- Patient-level DELETE endpoint (doesn't exist; patient scope emits one
  study-level DELETE per study).
- Capability probing / hiding the menu per server (no discovery mechanism).
- DIMSE and FHIR delete; "Delete tree" for DICOMweb.

## Verification

- `cargo build`, `cargo clippy --all-targets`, `cargo test`.
- Unit tests for `plan_delete_requests`: full-study cover, partial study →
  series covers + instance remainder, instance scope never claims series cover,
  series scope never claims study cover.
- Manual GUI checklist against a local dicom-gateway with
  `[archive] allow_delete = true` (filesystem fixtures via `/find-test-data`):
  1. DICOMweb connection: Delete appears on patient/study/series/instance;
     **no** Delete tree entry.
  2. Delete one instance → tab lists 1 target, confirm → instance gone after
     tree refresh; gateway log shows instance-level DELETE.
  3. Delete a series, all checked → gateway log shows **one** series-level
     DELETE.
  4. Delete a study, uncheck one series → series-level DELETEs for the checked
     series only, no study-level request.
  5. `allow_delete = false` → failure with the 405 message shown in the tab.
  6. Filesystem regression: Delete + Delete tree still work, Recycle-Bin
     wording unchanged.

## Amendment (2026-07-31) — patient scope no longer re-queries the patient

Shipped as planned, but the patient scope (§1 `Patient(String)`, §2 last bullet)
turned out to be unsound against a real archive: `collect_scope` asked the server
for the patient's studies with a QIDO `PatientID` query, which

- **returned nothing** on a DICOM Gateway whenever the ID (or name) contains an
  underscore — exact single-value matching there answers `PatientID=MC_EXAMPLE_02`
  with 0 results while `PatientID=MC?EXAMPLE?02` and `…_02*` both match. The
  Delete tab then showed the patient row with no studies under it and nothing to
  select (server-side bug, but the client should not depend on that matching);
- could equally return a **superset** on a looser matcher — studies the user never
  saw, silently added to a patient-level delete;
- degenerated into an unfiltered whole-archive query when the patient ID is empty
  (the tree groups such patients by name).

A patient node on a remote backend is a client-side grouping of study results, so
it has no server-side identity to re-find. `DeleteScope::Patient` therefore now
carries `{ patient_id, study_uids }`, filled from the tree in
`handle_delete_scope`; the DICOMweb backend enumerates those study UIDs directly
(the Study-scope path, which is UID-keyed and unaffected), and the filesystem
backend still keys on `patient_id` against its own index. Delete-set enumeration
errors are no longer swallowed into an empty tree: `TaskResult::DeleteSetReady`
carries a `Result` and the tab shows the failure, or "nothing to delete" for a
genuinely empty scope. The tab is addressed by a monotonic `delete_id` rather
than its index, which shifts if a tab closes while the enumeration runs.
