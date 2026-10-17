# Plan 64 — The de-identification report as an Encapsulated PDF instance

Status: **implemented** (R1–R4).

---

## 1. Problem

A Strict run (plan-33, `Preset::Strict`) renders its run report to a PDF
(`RunReport::to_pdf`, `deident/report_pdf.rs`). `place_strict_report` in
`app/anonymize_worker.rs` writes it as a loose file,
`deidentification-report_YYYYMMDD-HHMMSS.pdf`, into the output folder or as
one more zip entry. If the output cannot take it, it goes to
`config_dir()/deidentification-reports/`.

A loose file does not survive the trip the data usually takes next. That trip
is a C-STORE to a research PACS, an import into a TPS, or a DICOMweb upload,
and all of them carry DICOM instances only, so the report is left behind on
the workstation. The evidence of how the data was handled gets separated from
the data.

Goal: also write the report as an **Encapsulated PDF instance** (SOP Class
`1.2.840.10008.5.1.4.1.1.104.1`, Modality `DOC`) that belongs to the
de-identified patient and study. Then it travels wherever the instances
travel, and the browser can open it with the plan-63 viewer.

Non-goals: a structured (SR) version of the report, signing the instance
(Digital Signatures), or changing what the report says.

## 2. Decisions

| # | Decision | Why |
|---|---|---|
| 1 | Write **one instance per de-identified study** in the output. Each one goes in its own new series in that study. The PDF bytes are identical in all of them | A run can span several studies, and archives, TPSs and study-level C-MOVEs work per study. One instance in "the first" study would get lost when the studies are split up later. The cost is a few hundred KB each |
| 2 | **Keep the loose PDF** as well, with the same placement and fallback as today | It can be read without a DICOM viewer, and it is what the operator sees in the folder. The DICOM copy is extra, not a replacement |
| 3 | The patient and study attributes are **copied from a written, de-identified instance** of that study, never from the originals and never re-derived from the config | They have already been through the engine, so they cannot leak PHI and cannot disagree with the data (same name/ID, the remapped StudyInstanceUID, the shifted StudyDate) |
| 4 | Scope v1: **Strict runs only**, because only they produce a PDF today | A later option (§8) can extend it to other de-identify runs |
| 5 | Failing to write the DICOM copy is **not fatal** to the run. It is reported next to `saved_pdf` | The loose PDF already guarantees that the evidence exists |
| 6 | The embedded copy **omits the Destination line** | The destination folder or zip name is chosen by the operator and may well contain the patient's name (`Mueller_anon.zip`). Inside the dataset, the destination is self-evident anyway. The loose PDF keeps the line |

## 3. The instance (PS3.3 A.45.1 Encapsulated PDF IOD)

Built in memory as an `InMemDicomObject`, written Explicit VR Little Endian.

| Module | Attribute | Value |
|---|---|---|
| Patient | PatientName, PatientID, PatientBirthDate, PatientSex, + any other Patient-module attribute present | copied from the study's header (§4) |
| General Study | StudyInstanceUID, StudyDate, StudyTime, StudyID, AccessionNumber, ReferringPhysicianName, StudyDescription | copied (type-2 attributes present but empty when the source has none) |
| Encapsulated Document Series | Modality `DOC`; SeriesInstanceUID new; SeriesNumber `9901`; SeriesDescription `De-identification report` | new |
| General Equipment | Manufacturer `dicom-browser`; SoftwareVersions crate version | |
| SC Equipment | ConversionType `WSD` | "workstation", which is what this is |
| Encapsulated Document | InstanceNumber `1`; ContentDate/Time and AcquisitionDateTime = the run's finish time; BurnedInAnnotation `NO`; RecognizableVisualFeatures `NO`; DocumentTitle `De-identification run report`; ConceptNameCodeSequence empty (type 2, so no code is made up); MIMETypeOfEncapsulatedDocument `application/pdf`; EncapsulatedDocument = the PDF (`OB`, padded to even length with one `0x00`); EncapsulatedDocumentLength = unpadded length | |
| Encapsulated Document (C.24.2), references | ReferencedImageSequence (0008,1140): one item (ReferencedSOPClassUID, ReferencedSOPInstanceUID) per **image** instance of the study the run wrote. ReferencedInstanceSequence (0008,114A): the same for every **other** instance (RT Structure Set, RT Plan, SR, …). Never one instance in both. Written (de-identified) UIDs only; a sequence with nothing to reference is left out. Purpose of Reference Code Sequence (Type 3 in both) and Relative URI Reference Within Encapsulated Document (1C; the PDF references nothing by URI) are not written | an image is an instance with Pixel Data, Float Pixel Data or Double Float Pixel Data, decided on the written object rather than from a SOP class list |
| SOP Common | SOPClassUID `…104.1`; SOPInstanceUID new; SpecificCharacterSet copied from the header (default `ISO_IR 192` if absent); InstanceCreationDate/Time | |
| Patient identity | PatientIdentityRemoved, DeidentificationMethod, DeidentificationMethodCodeSequence | copied from the header |

Notes:

- **New UIDs** are random `2.25.` UUIDs, as `phantom_export` makes them. They
  are not derived from the run's `UidMapper`, because there is no original
  UID to map and a seeded remap would give the same report UID on every
  re-run of the same scope.
- **BurnedInAnnotation `NO` is a claim, and plan-63 shows it as a badge.** It
  is true only because the report names no patient. Today the report carries
  tags, action counts, option codes, failure *reasons* (`failure_reason`, no
  UIDs), the profile name, the operator's OS user and workstation (staff, not
  the patient), and the destination name, which §2.6 drops. A test pins this
  (§6, test 4) so a future report field cannot quietly make the claim false.
- **Copying the identity-removed attributes** is honest. Every identifying
  attribute of the new instance came from an object that makes the same
  claim, and the report body adds none.
- **Dates.** The content date is the real run time, not shifted, and the PDF
  body prints it anyway. It is not a patient date, and it reveals nothing
  about the shift. If a date-shifted study now has a ContentDate that comes
  before its StudyDate, that looks odd but is correct.

## 4. Capturing the study headers

`anonymize_one` already holds the rewritten `obj` before `write_atomic`. It
returns one more field in `Outcome`:

```rust
/// The de-identified Patient/Study/identity attributes of this instance,
/// keyed by its (new) StudyInstanceUID. Taken after `engine.apply`.
study_header: Option<(String, InMemDicomObject)>,
```

The worker keeps the first header per new StudyInstanceUID, in the order the
studies first appear:

```rust
let mut study_headers: indexmap::IndexMap<String, InMemDicomObject> // or Vec + HashSet
```

Only instances that were actually **written** contribute, so a study whose
instances all failed gets no report instance. That is right, because the
study is not in the output. The header holds only the attributes from §3,
picked by a `const STUDY_HEADER_TAGS: &[Tag]` list. It is a few dozen
elements per study, not the whole object.

## 5. Code layout

**`src/dicomhelper/deident/report_dicom.rs`** (new, pure, unit-tested; no
worker or UI types):

```rust
pub const STUDY_HEADER_TAGS: &[Tag] = &[ /* §3 copied attributes */ ];

/// The attributes of `obj` that a report instance copies.
pub fn study_header(obj: &InMemDicomObject) -> InMemDicomObject;

pub struct ReportInstance<'a> {
    pub pdf: &'a [u8],
    pub header: &'a InMemDicomObject,
    pub finished: chrono::DateTime<chrono::Local>,
}

/// The Encapsulated PDF instance, with its file meta.
pub fn build_report_instance(r: &ReportInstance) -> Result<DefaultDicomObject, String>;
```

Follows the conventions: `const TAG_*` per file, lenient (a header with no
PatientName gives an empty type-2 element plus a `warn!`, not an error).

**`deident/report.rs`**: `RunReport::to_pdf_embedded()` renders the same
report with the Destination line left out (a flag on the existing markdown
builder, not a second builder). Add `saved_dicom: Option<Result<String,
String>>` next to `saved_pdf`, so the tab can say where the copies went.

**`app/anonymize_worker.rs`**:

- `strict_report` also returns the embedded PDF bytes and the finish time
  (one `chrono::Local::now()` for both renders).
- New `place_report_instances(run, pdf, finished, &study_headers, root,
  zip_entries)`: for each study, `build_report_instance`, then work out the
  path with the same `OUTPUT_LAYOUT` the instances use, so the file lands in
  `Patient/Study/DOC_<series>/<sop>.dcm` next to its study. Then
  `write_atomic` it, and push a `ZipEntry` when zipping. This runs right
  after `place_strict_report` and before the zip is built, so it ends up in
  the archive. `output_relative_path` takes an `AnonymizeItem`; split out the
  part that only needs `(header obj, modality, new series/sop UID)` so both
  callers share it instead of copying the layout logic.
- On a zip failure, the existing fallback saves the loose PDF only. The DICOM
  copies are staged files and are removed with the stage, which is fine
  because the loose PDF is the evidence (decision 5).

**`ui/anonymize_tab.rs`** (`show_report`): one more status line under
"Report saved as PDF", e.g. *"Report stored as DICOM in 2 studies"*, or a red
line with the error.

**Run counters.** `instances_written` is not incremented for report
instances. The report is rendered before they exist and counts the scope's
instances. The tab line names them separately.

## 6. Tests

In `report_dicom.rs`:

1. `builds_a_valid_encapsulated_pdf`: round-trip through `write_atomic` and
   `open_file`. Check SOP class, Modality `DOC`, MIME type, that
   `EncapsulatedDocumentLength` equals the PDF length, that an odd-length PDF
   gets padded to even length, and that the meta's MediaStorage UIDs equal
   the data set's.
2. `copies_identity_from_the_header`: name, ID, the remapped StudyInstanceUID,
   the shifted StudyDate and PatientIdentityRemoved come from the header. Use
   a header that holds only de-identified values.
3. `header_takes_only_listed_tags`: `study_header` of a full CT object
   contains no tag outside `STUDY_HEADER_TAGS` (no pixel data, no
   InstitutionName, …).
4. `embedded_report_names_no_patient`: run a Strict job on test objects whose
   PatientName/ID/destination contain a marker string, then search the
   embedded PDF bytes (the text is uncompressed WinAnsi, see
   `report_pdf.rs`) and the whole report instance for the marker. This test
   keeps `BurnedInAnnotation = NO` true.

In `anonymize_worker.rs`:

5. `report_instances_go_with_each_study`: two studies in one scope, folder
   destination, so two DOC files in two study folders, each with its own
   study's StudyInstanceUID. Zip destination, so both are in the entry list.
6. `failed_study_gets_no_report_instance`: all instances of one study fail,
   so there is no report instance for it.
7. `non_strict_run_writes_no_report_instance`.

The suite stays machine-independent: everything is built from synthetic
objects in a temp dir.

## 7. Steps

| Step | Content |
|---|---|
| R1 | `report_dicom.rs`: `study_header`, `build_report_instance`, tests 1–3 |
| R2 | `RunReport`: embedded render without Destination, `saved_dicom`; test 4 |
| R3 | Worker: capture headers, `place_report_instances`, shared layout helper; tests 5–7 |
| R4 | Tab status line; user docs (`doc/tools.md`, Anonymize section) |

R1–R3 are independent of plan-63. The instances are valid without a viewer.
Once plan-63 lands, they open in-app.

## 8. Later

- **Non-Strict de-identify runs**: a checkbox *Store the run report with the
  data (DICOM)*, off by default. `to_pdf` already works for any run. Not for
  Modify runs, whose report carries values (plan-56 §5).
- **Replace originals** (only possible for non-Strict runs): the report
  instance would be written into the source folder and re-indexed with the
  other rewritten paths (`Rewrite.touched`).
- **Re-running a job on its own output**: covered by §9.
- **A code for ConceptNameCodeSequence**, if a suitable standard code turns
  up. Until then it stays empty rather than using an invented one.

## 9. Finding: what Strict does to an Encapsulated PDF today

Checked against the engine (`deident/mod.rs`, `strict.rs`,
`part15_e1.csv`) and confirmed with a throw-away engine test. The input was
a `…104.1` instance with a PHI name, `BurnedInAnnotation = YES`, a
DocumentTitle and a 44-byte PDF, run through `strict_engine("SUBJ-001")`:

| Attribute | After a Strict run |
|---|---|
| `refused` | `None`, so **the object is written** |
| (0042,0011) EncapsulatedDocument | **empty**: Table E.1-1 says `D`, and `dummy_value` has no dummy for `OB`, so it degrades to `Z` |
| (0042,0015) EncapsulatedDocumentLength | still `44`, now stale |
| (0042,0012) MIMETypeOfEncapsulatedDocument | `application/pdf` |
| (0042,0010) DocumentTitle (`ST`, type 2) | **removed** by `strip_unlisted_text` (non-conformant: type 2 must be present) |
| (0028,0301) BurnedInAnnotation | `YES`, kept. `burned_in_risk` only looks at objects with pixel data |
| (0012,0062) PatientIdentityRemoved | `YES` |

Why none of the checks fire: `burned_in_risk` returns `None` without
PixelData, `face_risk` returns `No` without Rows, and `deface::classify`
gives `NotApplicable`. The run reports success and writes a hollow `DOC`
instance. It claims to be a PDF, holds zero bytes, and still carries the
original length.

This goes against Strict's own rule ("writes nothing it cannot vouch for")
**today, independently of this plan**: any clinical PDF in a Strict scope
(a treatment summary, a consent form) is silently gutted rather than refused.
The other profiles do the same thing, but they don't promise anything more.

Fix (its own small change, ahead of R1). The Strict part is **implemented**:

- **Strict refuses encapsulated documents** (implemented):
  `strict::is_encapsulated_document`, taken into the snapshot and checked in
  `check_strict` next to `burned_in_risk`. It matches when the SOP class is under
  `1.2.840.10008.5.1.4.1.1.104.` or (0042,0011) is present. The refusal
  reason is "an encapsulated document's content cannot be de-identified".
  This is honest, because Strict cannot inspect a PDF, and the run report
  already counts refusals by reason.
- **Non-Strict runs**: refuse an encapsulated document whose content the
  profile would blank (`D`/`Z`/`X` on 0042,0011 with no rule keeping it),
  rather than writing a hollow object. A user who wants to keep the document
  can say so with a custom rule. That decision belongs to plan-33. As the
  minimum, keep (0042,0015) consistent and say so in the report.
- **Tests** (implemented): `strict_refuses_encapsulated_documents` in
  `deident/tests.rs`, and `encapsulated_documents_by_class_or_attribute` in
  `strict.rs`. The Safe Harbor table of the Strict report has a row
  *Encapsulated documents* with the refused count.
- **Later**: read the PDF's text and search it for PHI, instead of refusing
  it outright.

Consequence for this plan: once Strict refuses `…104.*`, re-running Strict
on its own output refuses the old report instance (one failure line in the
new report) and writes a fresh one. That is acceptable and needs no special
case. The alternative, recognizing our own report (Manufacturer
`dicom-browser` plus SeriesDescription) and skipping it with a note, is
nicer but can be spoofed, so it is not worth doing in v1.
