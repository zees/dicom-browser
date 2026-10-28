# Plan 69 — MADO imaging study manifests (Imaging Document Consumer)

Status: **proposed** (2026-10-27). Based on the IHE RAD supplement
"Manifest-based Access to DICOM Objects (MADO)", Rev. 1.2 Trial
Implementation (2026-08-20), and the implementation guide at
`https://profiles.ihe.net/RAD/MADO/1.0.0/`. The counterpart on the server
side is dicom-gateway plan 42 (Content Creator + MHD Document Responder in
archive mode); the end-to-end checks below assume it.

MADO publishes a small *imaging study manifest* per study, in a DICOM KOS
format and a FHIR format. It lists, per series and instance, what a consumer
needs to choose what to fetch (modality, region, series number and
description, instance count, instance number, number of frames, key image
titles) and, per series, where to fetch it from (a WADO-RS base URL and a
Retrieve Location UID). Retrieval is WADO-RS Retrieve [RAD-107]. Finding and
fetching the manifests is left to a document sharing profile; for FHIR that
is MHD: Find Document References [ITI-67] and Retrieve Document [ITI-68].

This plan makes the browser a MADO **Imaging Document Consumer**, grouped
with an MHD Document Consumer.

| Phase | Delivers | Depends on |
|---|---|---|
| 1 | FHIR endpoint resolution that works with MADO (and with gateway plan 42 step 2) | — |
| 2 | `ImagingManifest` model + parsers for both formats | — |
| 3 | `ManifestBackend`: browse and retrieve a manifest; "Open manifest…"; KOS routing | 1, 2 |
| 4 | MHD discovery on a FHIR connection: badge, open, MHD study list | 3 |
| 5 | Key images from the manifest | 3 |
| 6 | Manifest check (optional) | 2 |

---

## 1. Current state

- [fhir/mod.rs](../backend/fhir/mod.rs) builds the tree from `ImagingStudy`
  and retrieves through a `DicomwebBackend` for the study's endpoint.
- [fhir/cache.rs](../backend/fhir/cache.rs) `resolve_dicomweb_endpoint`
  reads **only `ImagingStudy.endpoint`** (study level), and only resolves
  `Endpoint` resources that came back through
  `_include=ImagingStudy:endpoint`. A raw http(s) URL in `reference` is
  accepted as a fallback; so is the first http(s) Endpoint of any type.
  `endpoint_cache` and `dicomweb_for_study` are keyed by study UID.
- [kos_worker.rs](../app/kos_worker.rs) treats every KOS as a set of objects
  to composite into one MPR tab (`load_kos_into_mpr`, called from
  [viewer_open.rs](../app/tree_actions/viewer_open.rs)). It reads the
  evidence sequence (0040,A375) but not the document title or TID 1600.
- Nothing searches `DocumentReference`.

### 1.1 What breaks today

1. **MADO FHIR manifest:** the WADO Endpoint is on every *series*; the
   study carries at most the Web Viewer Endpoint. The study-level resolver
   finds no `dicom-wado-rs` Endpoint and takes the viewer URL through the
   http fallback as the DICOMweb base. Every retrieve fails.
2. **Gateway plan 42 step 2:** the gateway's `ImagingStudy.endpoint` becomes
   `Endpoint/wado` (a valid R4 reference, no longer a raw URL). The gateway
   has no `_include` support, the probe in
   [fhir/client.rs](../backend/fhir/client.rs) then turns `_include` off, the
   Endpoint is never in the include map, and the browser reports "no usable
   DICOMweb endpoint" for every study on the gateway.
3. **MADO KOS manifest** opened from the tree: one study's worth of series
   is pushed into a single MPR tab.

---

## 2. Phase 1 — Endpoint resolution

In `fhir/cache.rs`:

- **Read the referenced Endpoint when it was not included.** A relative
  reference `Endpoint/{id}` that is not in the include map is fetched with
  `GET {base}/Endpoint/{id}` (same client and auth) and cached by reference
  for the life of the backend. Contained (`#id`) references are looked up in
  `ImagingStudy.contained`.
- **Resolve per series first.** `series[].endpoint` wins over
  `ImagingStudy.endpoint`. `endpoint_cache` becomes
  `HashMap<(study_uid, Option<series_uid>), String>`; a series without its
  own endpoint falls back to the study entry. `dicomweb_for_study` becomes
  `dicomweb_for(study_uid, series_uid)`, and `retrieve` groups its
  `RetrieveRef`s by resolved URL, not by study (the existing
  "group by study" in `mod.rs` regroups by URL; the per-URL
  `dicomweb_cache` stays as is).
- **Never take a viewer as a WADO base.** The http fallback only accepts an
  Endpoint without a `connectionType`; an Endpoint whose `connectionType`
  is anything but `dicom-wado-rs` (e.g. `dicom-wado-uri`, a viewer) is not a
  WADO-RS base. An
  Endpoint matching the MADO Web Viewer profile (by `meta.profile` or its
  connection type from `MadoEndpointConnectionTypes`; exact code: open
  decision 1) is stored separately as the study's **viewer URL**.
- **Retrieve Location UID.** Read the `MadoRetrieveLocationUIDExtension`
  from the Endpoint. If the Endpoint has no `address` (the IG's "WADO with no
  address" example), look the UID up in the retrieve-location table
  (below). Note the IG example carries the value as `valueString`
  `"oid:…"`; strip an `oid:` / `urn:oid:` prefix.

Retrieve-location table, in `connections.toml` (global, not per
connection, since a manifest can point anywhere):

```toml
[[retrieve_location]]
uid        = "1.2.3.4.5"          # Retrieve Location UID (0040,E011)
connection = "Gateway archive"    # name of a DICOMweb connection
```

`config/connections.rs` gets the type; the settings dialog a small table.
The table is consulted only when a manifest has no usable URL, or when its
URL fails (supplement X.4.1.7 suggests the UID as the stable alternative).

UI: when a study has a viewer URL, the study context menu offers
**Open in web viewer** (opens the system browser; no auth is passed).

Tests (JSON fixtures in the module, no network beyond the existing local
mock server in `fhir/mod.rs` tests):

- series-level WADO Endpoint + study-level viewer Endpoint → series resolve
  to the WADO address, the viewer is recorded, never used for WADO;
- `Endpoint/wado` without `_include` → one `GET Endpoint/wado`, resolved,
  cached (second study does not fetch again);
- two series on two endpoints → `retrieve` issues two DICOMweb batches;
- Endpoint without address + table entry → the mapped connection's URL;
- old style raw URL in `reference` still works.

## 3. Phase 2 — `ImagingManifest`

New module `src/backend/manifest/` (it needs dicom-rs and serde_json, so it
lives with the backends, not in `model/`):

```rust
pub struct ImagingManifest {
    pub format: ManifestFormat,            // Kos | Fhir
    pub manifest_id: String,               // KOS SOP Instance UID / Bundle.identifier
    pub patient: ManifestPatient,          // name, id, issuer, birth date, sex
    pub study: ManifestStudy,              // uid, date/time, description, accession (+issuer),
                                           // modalities, regions, procedure codes, series count
    pub series: Vec<ManifestSeries>,
    pub viewer_url: Option<String>,
    pub warnings: Vec<String>,             // lenient-parse findings, shown in phase 6
}
pub struct ManifestSeries {
    pub uid: String, pub modality: String, pub number: Option<String>,
    pub description: Option<String>, pub date_time: Option<String>,
    pub region: Option<Coded>, pub instance_count: Option<u32>,
    pub source: RetrieveSource,            // { url: Option<String>, location_uid: Option<String> }
    pub instances: Vec<ManifestInstance>,
}
pub struct ManifestInstance {
    pub sop_uid: String, pub sop_class_uid: String,
    pub number: Option<String>, pub frames: Option<u32>,
    pub kos_title: Option<Coded>, pub kos_description: Option<String>,
}
```

- `from_fhir_bundle(&Value)`: `document` Bundle; Patient,
  `MadoImagingStudy`, Endpoints and ServiceRequests resolved through the
  Bundle's `fullUrl`s (`urn:uuid:`). Reuses `fhir/json.rs` helpers
  (`series_modality`, `imaging_study_uid`, …), made `pub(crate)` where
  needed. Extensions read: Number of Frames, Anatomical Region, Retrieve
  Location UID, KOS Document Title.
- `from_kos(&DefaultDicomObject)`: document title (0040,A043) at the root
  must be (131560, DCM) *Manifest with Description* — full MADO — or
  (113030, DCM) *Manifest* — XDS-I.b: evidence only, no TID 1600 data
  (the `ManifestSeries` fields stay `None`, a warning is recorded). Series
  and SOP references and per-series (0008,1190) / (0040,E011) from A375
  (Hierarchical Series Reference Macro; also accept them at study level).
  Selection data from the TID 1600 Image Library: one Image Library Group per
  series (matched by the (112002) Series Instance UID item, not by
  position), one TID 1601 entry per instance with (121140) Number of Frames,
  (113609) Instance Number, TID 1609 (121144) Document Title and (113012)
  Key Object Description.
- `is_manifest_kos(&DefaultDicomObject) -> Option<ManifestKind>` for routing
  (phase 3); cheap, reads only (0008,0016) and (0040,A043).
- Lenient as everywhere: missing or bad items are a `warn!` and a
  `warnings` entry, never an error, except no Study UID or no series.
- No ordering is taken from the manifest (supplement 6.X.2.9 note): series
  sort by Series Number, instances by Instance Number, as the tree already
  does.

Tests: synthetic Bundle and KOS built in the test (the KOS with
`InMemDicomObject`, the way `kos_worker` tests build theirs) — CT study,
multi-frame instance, study with a key-image KOS, an XDS-I.b 113030 manifest,
a manifest with two sources. Opt-in real files via `MADO_TEST_FILE` (KOS or
Bundle JSON), no-op when unset.

## 4. Phase 3 — `ManifestBackend`

`src/backend/manifest/backend.rs`, a `DicomBackend` over one or more
`ImagingManifest`s:

- `query_studies`: one patient/study per manifest (all local, no network);
  `query_series` / `query_instances`: from the manifest. Series and
  instances carry the manifest's attributes; study modalities and counts
  come from the manifest, so the tree shows a missing or extra instance
  right after the first retrieve (see below).
- `retrieve`: group `RetrieveRef`s by the series' `RetrieveSource`, resolve
  each to a `DicomwebBackend` (URL directly; else the retrieve-location
  table), cached per URL. Credentials: the connection the manifest came from
  (phase 4) or the table's connection; a manifest opened from a file uses
  the table only, or no auth.
- Retrieve granularity is **series** or **instance** (MADO only guarantees
  study, series and instance resources; no metadata, no frames). The
  existing DICOMweb retrieve already does series/instance.
- **Count mismatch:** the supplement requires tolerating more or fewer
  instances than listed. Instances returned but not in the manifest are
  added to the series (logged at `info`); instances listed but not returned
  stay in the tree marked unavailable. The volume path already handles
  missing slices (`slice_lattice`); nothing there changes.
- Read-only: no edit, delete, send; the capability flags say so.

Opening a manifest:

- **File → Open manifest…** and drag-and-drop accept a Part 10 KOS or a
  Bundle JSON. It opens a browser tab whose backend is a `ManifestBackend`
  (the same way the filesystem backend opens a folder). Several dropped
  manifests share one tab.
- **KOS routing:** in `viewer_open.rs`, before `load_kos_into_mpr`, the
  worker reads the KOS and checks `is_manifest_kos`. A manifest is not
  loaded into MPR: it opens a `ManifestBackend` tab (the evidence UIDs
  resolve against the *current* connection if the manifest has no usable
  source). A one-study, few-object KOS still goes to MPR as today. The check
  needs the KOS dataset, which `load_kos_into_mpr` already retrieves first,
  so it moves to the start of the worker and answers with a new
  `TaskResult::ManifestOpened { tab_id, manifest }` that replaces the
  pending MPR tab (`remove_tab` by `TabId`).

Tests: `ManifestBackend` on a synthetic manifest whose source is the local
mock DICOMweb server — series retrieve, instance retrieve, one extra and one
missing instance; KOS routing decision for 131560, 113030 and an ordinary
KOS.

## 5. Phase 4 — MHD discovery on a FHIR connection

In `fhir/client.rs`, the existing CapabilityStatement probe also records:

- `mhd_supported`: `DocumentReference` is a resource with search params
  `format` and (`related` or `patient`), or `instantiates` contains the MHD
  Document Responder or the MADO Document Responder canonical (open
  decision 1 for the exact URLs).

When `mhd_supported`:

- **Badge.** After a study page is shown, one ITI-67 query per page:
  `DocumentReference?status=current&format=urn:ihe:rad:MADO:fhir-manifest:2026&related:identifier=urn:dicom:uid|<uid1>,urn:dicom:uid|<uid2>,…`
  (chunked to stay under URL limits). Studies with a hit get a manifest
  badge in the tree. If the server rejects `related:identifier`, fall back
  to `patient=` per distinct patient on the page and match
  `context.related` locally. Filtering by `format` keeps one envelope per
  study (gateway plan 42 lists one per format and version).
- **Open manifest** (study context menu): ITI-68 —
  `content[0].attachment.url`, choose the attachment by `content.format`
  (FHIR Bundle preferred, KOS Binary as `application/dicom` second). `410`
  means superseded: rerun the search and open the current one, with a status
  message. The result opens a `ManifestBackend` tab that uses this
  connection's auth.
- **MHD study list** (connection option, off by default):
  `study_source = "imaging_study" | "mhd"` in `FhirConfig`. With `mhd`,
  `query_studies` runs `DocumentReference?patient…&format=…` mapped from the
  `StudyQuery` (patient name/id → `patient.identifier` or a Patient search
  first; dates → `period`; modality → `event`), and builds patients and
  studies from the envelopes (`context.event`, `context.period`,
  `context.related`, `subject`). `query_series` fetches the manifest and
  delegates to an internal `ManifestBackend`. This is the mode that works in
  an MHD/XDS affinity domain with no ImagingStudy search.
- `status=superseded` envelopes are not listed. `relatesTo transforms`
  pairs (the same version in both formats) are shown once.

Subscriptions (`fhir/updates`) stay on ImagingStudy; a manifest badge is
refreshed when the study's ImagingStudy changes.

Tests: against the mock server — capability with and without
`DocumentReference`; badge query shape and chunking; `410` → re-search →
open; `study_source = "mhd"` builds the study list from envelopes.

## 6. Phase 5 — Key images

From `ManifestInstance.kos_title` (TID 1609 / KOS Document Title extension):
the series node of a KO series shows the titles (e.g. *Of Interest*,
*For Teaching*) and descriptions without retrieving anything. **Show key
images** on such an entry retrieves only that KOS, then only the images it
flags, and opens them in the existing KOS/MPR path.

## 7. Phase 6 — Manifest check (optional)

A "Manifest" info view (read-only, `ui/`) listing the parsed manifest and
`warnings`, plus explicit checks of the requirements a consumer can see:

- KOS: (0008,0201) Timezone Offset From UTC present; Referenced Request item
  with accession, issuer and placer order number; Issuer of Patient ID and
  qualifiers present; (0040,E011) on every series; (131565) series count and
  (131564) per-series instance counts equal the A375 evidence.
- FHIR: an Endpoint on every series; a Composition first; Number of Frames on
  multi-frame SOP classes.
- Optionally **Compare with source**: run QIDO on the series' endpoint and
  diff the instance lists.

Useful for testing gateway plan 42; not needed for consumption.

---

## Not in this plan

- XDS.b / XDS-I.b SOAP discovery; XCA / XC-WADO cross-community addressing.
- ATNA audit and CT grouping (needed to claim the actor formally).
- Rendered Instances (thumbnails through `/rendered`).
- A look-up service for Retrieve Location UIDs other than the local table
  (e.g. mCSD).
- Producing manifests in the browser.

## Open decisions

1. **IG details.** Exact canonicals of the MHD/MADO Document Responder
   capability statements and of the Web Viewer Endpoint's
   `connectionType` code; where the KOS Document Title and Number of Frames
   extensions sit. Check the StructureDefinitions before phase 1/4 code.
2. **Retrieve-location table scope.** Global (proposed) or per FHIR
   connection?
3. **KOS routing threshold.** Route only by title (131560/113030), as
   proposed, or also route a large non-manifest KOS (many series) to a
   browse tab?
4. **Auth for a file-opened manifest.** Only via the table's connection
   (proposed), or offer to pick a connection when the first retrieve gets
   `401`?

## Verification

- `cargo build`, `cargo clippy --workspace --all-targets`,
  `cargo test --workspace`.
- Manual, against a gateway with plan 42 (archive mode, `[fhir.mado]
  enabled`, formats `fhir` and `kos`):
  1. FHIR connection to the gateway: studies open and retrieve as before
     (phase 1, `Endpoint/wado` without `_include`).
  2. Studies with a manifest show the badge; **Open manifest** opens a
     manifest tab; the series list matches the study; retrieving one series
     fetches only that series (check the gateway's request log or
     dicom-trace).
  3. C-STORE one more instance into the study; re-open the old manifest
     tab's study: `410` → the current manifest opens with the new count.
  4. Save the KOS Binary and the Bundle to disk; **File → Open manifest…**
     with each, with the retrieve-location table pointing at the gateway's
     DICOMweb connection: same tree, retrieve works.
  5. A study with a key-image KOS: the manifest tab shows the KOS title;
     **Show key images** loads only the flagged images.
  6. Open an ordinary RT KOS from the tree: still composited into MPR.
  7. `study_source = "mhd"`: the study list is built from the envelopes;
     search by patient ID and modality.
