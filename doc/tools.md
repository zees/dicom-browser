# Tools

This page covers the utility features for looking up DICOM definitions, subscribing to FHIR resources, extracting attribute values, packaging archives, modifying and anonymizing data, generating synthetic phantoms, and viewing embedded XML.

Tracing DICOM network traffic (DIMSE and DICOMweb) has its own page: [DICOM Trace](dicom_trace.md).

---

## Attribute Lookup

Opened from **Tools → Lookup Attribute…** (window title *Lookup DICOM Attribute*). An offline search of the registered DICOM attribute dictionary — no connection required.

- **Search field:** *Search by name or tag fragment (min. 3 characters)* — accepts a keyword or a tag, e.g. `Patient`, `0010`, or `(0010,0010)`.
- **Results table:** columns **Name**, **Tag**, and **VR**. Hover the VR to see its full definition (e.g. *Application Entity — Up to 16 characters…*).
- A count line reads *"N attribute(s) found:"*, or *"No attributes found."* when there is no match.

Use it to confirm a tag's keyword, group/element number, or value representation while inspecting data.

---

## SOP Class Lookup

Available from the right-click menu on a row in the attribute viewer, as **Lookup SOP Class** (enabled when the instance has a SOP Class UID).

It resolves the instance's SOP Class UID to its definition in the DICOM standard and opens the matching Information Object Definition (PS3.3) in your web browser. If the UID is not recognised, it opens the standard's UID registry (PS3.6) instead.

---

## FHIR Subscriptions

Opened from **Tools → FHIR Subscriptions…**. Lets you subscribe to resources on a FHIR server and retrieve updates when those resources change.

- **Resources:** subscribe to **Patient** and/or **ImagingStudy** resources on a configured FHIR server.
- **Updates list:** incoming updates are shown in a table (timestamp, method, resource type, resource id, and a short summary).
- **Details:** select an update to see its detail — for an ImagingStudy this includes the series list and patient information — so you can then retrieve the study through the FHIR/DICOMweb backend.

> Requires a FHIR server. Add the server as a connection with **Type = FHIR** in the [Connection Settings dialog](main_window.md#connection-settings-dialog).

---

## Data Extraction

Opened from **Extract Data…** on a **study** or **series** context menu. It opens an **Extract Data** tab that pulls chosen attributes from every instance in scope into a table you can export as CSV.

**Choosing tags:**

- **Search DICOM Tags** (left) — type a name or tag fragment (min. 2 characters), e.g. `PatientName` or `0010`. Results list the attribute name, tag, and VR. Click **+** to add a tag to the selection.
- **Selected Tags** (right) — the tags to extract; remove one with **×**.
- **Presets** — save the current selection under a name with **Save**, reload a preset by clicking its name, or remove it with **×**.

**Running & exporting:**

- **Extract** — runs the extraction (enabled once at least one tag is selected) and fills the results table with one row per file and one column per selected tag.
- Select cells (click, shift-click, or drag) and copy with **Ctrl+C** or the **Copy** context menu.
- **Export CSV…** — saves the table to a CSV file (default name `extract_data.csv`).
- **Clear Results** — empties the table.

---

## ZIP Archives

### Creating a ZIP

Opened from **Create Zip file…** on any tree node (patient, study, series, or instance). It opens a **Create ZIP** tab preselecting everything subordinate to the chosen node.

- **Selection tree** — a hierarchical Patient → Study → Series → Instance tree with tri-state checkboxes. Ticking a parent selects all of its children; individual children can then be re-toggled. Text is bright for instances already retrieved locally and dim for those not yet fetched (a spinner shows while missing instances are queried/retrieved). A counter reports *"Selected: N instance(s)"* (and *"(M ready)"* when not all are available).
- **📦 Zip it…** — opens a save dialog (default name `<PatientID>_<PatientName>.zip`) and writes the archive with a readable folder structure: `PatientID_Name / Date_StudyDesc / Modality_SeriesDesc / <SopInstanceUid>.dcm`.
- Progress is shown while retrieving instances (*Retrieving: X / Y*) and while writing the archive (*Writing archive: X / Y*); a warning is shown if some selected instances could not be retrieved.

### Opening a ZIP (drag & drop)

Drop a `.zip` file that contains DICOM objects onto the application window. The archive is extracted to a temporary folder and the first DICOM file found is opened automatically; the status bar shows *"Extracting …"* while this happens. You can then browse the archive's contents like any filesystem source.

When the focused tree tab can receive DICOM, the drop asks first whether to open the zip or import its contents into that tab (see *Importing files from Explorer / Finder* in the main window documentation).

---

## Modify / Anonymize

Opened from **Modify / Anonymize…** on any tree node (patient, study, series or instance). It changes every instance in the scope at once — to rename a patient, fix a description across a study, add or delete attributes wherever they occur — or de-identifies them. The scope is the same selection tree as *Create ZIP*.

This is a tool for testing and correcting data. It writes what you configure and nothing else.

**Mode** (top of the tab):

- **Modify** (default) — no confidentiality profile, nothing stamped into the data. Only the settings below and the change list change anything. Preset: *Modify only* (everything kept).
- **De-identify (PS3.15)** — the Basic Application Level Confidentiality Profile with the options you choose, stamped into every object (PatientIdentityRemoved, DeidentificationMethod…). Presets: *Full de-identification*, *Strict (locked)*, *Research*, *Pseudonymize only*.

**Strict (locked)** is Full de-identification that cannot be changed. Only the replacement Patient ID can be edited (default `ANON-` plus 8 random hex digits), and it must not contain the original Patient ID. No PS3.15 retain option is used, so sex, age and all other patient characteristics are removed; names, free text and URLs the PS3.15 table does not list are removed as well. Defacing is always on: every head or neck CT, MR or PET series must be defaced or left out, while series of other body regions are written without defacing. A CT, MR or PET series with no Body Part Examined must be defaced or left out, unless you open it with **Define in viewer** and, after checking the views and the 3-D surface, click **Confirm: no face** in the viewer's defacing section. The run report records that confirmation; **Undo** in the coverage table withdraws it. Objects that may carry burned-in text (Burned In Annotation `YES`, or missing on ultrasound, secondary captures, photographs and radiographs) are not written. Nor are encapsulated documents (PDF, CDA, STL…): their content is not examined, so they are left out and counted in the report. Output goes to a folder or zip only. At the end of the run the report is saved automatically as a PDF inside the output folder or zip, with the logged-in user, the workstation name and the start and end time; the tab shows where it went. Its last section maps the run onto the HIPAA Safe Harbor identifiers and the relevant GDPR articles, with this run's counts and what remains for review. It is informative and does not certify compliance. The same report is also stored as DICOM: one Encapsulated PDF instance (Modality `DOC`, series 9901 *De-identification report*) in every study the run wrote, in that study's folder, so it travels with the data on a C-STORE or import. It carries the de-identified patient and study of its study and leaves out the destination name, which may name the patient. A study none of whose instances was written gets none. The tab says how many studies got one and opens the report instance in a PDF preview tab as soon as the run is done; **View report** opens it again. If storing it fails, the PDF file still holds the report. Running Strict again on its own output leaves the old report instance out (it is an encapsulated document) and writes a new one.

Switching the mode loads that mode's default preset and keeps the change list and the rule text.

**Profiles** — the *Profile* combo lists the presets of the current mode and your saved profiles (*(modify)* marks Modify profiles, 🔑 those carrying a UID seed). **Save as…** keeps the current settings under a name; **Delete** removes the selected one.
**Export…** writes the current settings — mode, options, change table and rules — to a `.json` file; if they carry a UID seed you choose whether it goes into the file (it lets anyone with the file and the source data recompute the UID mapping). **Import…** reads such a file, adds it to your saved profiles and loads it; a name already used by a different profile gets *(imported)* appended instead of overwriting it.

**Settings:**

| Setting | Modify | De-identify |
|---|---|---|
| Patient Name / ID | Keep, Remove or Replace with… | Remove or Replace with… |
| Accession Number / Study ID / other IDs | emptied when ticked | replaced when ticked |
| Birth date | Keep, Year only or Remove | Remove, Year only or Keep |
| UIDs | Retain, or replace consistently (seeded) | same |
| Dates | Keep, or shift (fixed, random, to an anchor) | also Remove |
| Private attributes | Retain all, Retain safe, Remove all | same |
| Patient characteristics, device/institution identity, clean descriptors | — | profile options |

**Changes** — a table, one row per change:

- **Where** — empty for the top level, or the sequence to descend into, e.g. `(3006,0020)->`. Every item of the sequence unless written `:n` (item *n*), e.g. `(3006,0039):2->(3006,0040)->`.
- **Attribute** — a keyword (`StudyDescription`) or a tag (`(0008,1030)`, `00081030`); the resolved tag and keyword are shown beside it.
- **VR** — leave empty to use the attribute's own VR, or the dictionary's. Needed for private tags (e.g. `LO`).
- **Action** — *Set* (create or overwrite), *Replace if present*, *Add if absent*, *Empty*, *Delete*.
- **Value** — `\` separates multiple values. Macros: `${uid}`, `${today}`, `${patient_id}`, `${patient_name}`, `${keep}`.

**Advanced: rule text** — the same changes as text, one per line, applied after the table: `path=value`, `path?=value` (replace if present), `path+=value` (add if absent), `-path` (delete), with `[VR]` after the last tag when needed, e.g. `(0071,1001)[LO]=text`.

**Scope warnings** (below patient level): the tab warns when patient attributes change but the patient's other studies would keep their old values, when study attributes change below study level, and when UIDs are replaced while objects outside the scope still reference the old ones. **Check references from outside the scope** (folder connections) lists those objects. **Widen scope to the patient / study** opens a new tab on the wider scope with the same settings.

**👁 Preview first selected instance** runs the settings on one retrieved instance and lists what would change, with values. It writes nothing.

### Defacing

In De-identify mode, **Add defacing…** removes the face from every image of the job: a **cut plane** takes away the front of the head and a **dental block** covers the teeth. Both are positioned in an MPR viewer and applied to each instance's own stored pixels, so every image in the same frame of reference is masked — CT, the PET of a PET/CT, localizers and other orientations alike. RT Structure Set contours and Segmentation masks in that frame are cut the same way (always; an External contour or a skin segment would otherwise rebuild the face in 3-D).

*Positioning (MPR viewer, sidebar section **Defacing**):* tick **Defacing tool**, then **Add plane** / **Add block** — both start from a default position derived from the body outline, which you then adjust. In the views, drag the plane's line to move it, a round handle to tilt it; drag inside the block to move it, an edge to resize it, the knob off its corner to turn it. The sidebar shows the position in patient coordinates and has fields for fine adjustment. **Preview** shows the views and the 3-D surface with the removed region as air, and cuts the displayed structures along with it; the loaded data is not changed.

*Hand-off:* in a viewer opened from the browser, **Anonymize study with defacing…** opens this tab for the series' study with the geometry filled in. In a viewer opened from this tab, the button reads **Use for anonymization**; sending again replaces the geometry for that frame of reference.

*Coverage table* — one row per frame of reference in the selection, built from the instance headers once everything is retrieved:

- **✔ defined** — positioned in a viewer. **Show in viewer** brings that viewer back.
- **✔ via REG** — reached from a defined frame over **rigid** registrations in the scope. **Preview** opens a viewer with the carried geometry, so you can check the registration; **Define here instead** positions it separately.
- **✖ not covered** — **Define in viewer**, **Leave out** (deselects those series), or **Write unmasked** (shown in orange, repeated in the confirmation, no defacing claim).
- **(no geometry)** — images without plane geometry (screenshots, RT Images, colour images): they cannot be masked; leave them out or write them unmasked.
- **(enhanced multi-frame)** — not supported for defacing; leave it out.

The run is blocked while any row is ✖, and defacing cannot be combined with *Retain UIDs*. Masked images are written uncompressed (Explicit VR Little Endian); a lossy source keeps its *Lossy Image Compression* flag. Defaced objects carry Recognizable Visual Features `NO` (images and SEG) and, when the Basic Profile is claimed, the option code `113102`; the run report gets a *Defacing* section.

Not covered by defacing: ears and other features, deformable registrations (such frames must be defined directly), and dose — RT Dose and dose maps stored as Parametric Maps (modality RT) are not changed, so they stay aligned with the images. Whether the face is gone is your judgement of the 3-D preview.

**Output** — no destination is pre-selected:

- **Replace the originals in this folder** (folder connections only; whole scope; confirmed). The originals are moved to the **recycle bin**, so a run can be undone from the operating system. A file whose SOP Instance UID changes is renamed `<new UID>.dcm`; with retained UIDs it keeps its name. Afterwards every tree open on the folder is updated in place, and open tabs showing the changed data say so.
- **Another folder…** / **Download to folder…** — writes `Patient/Study/Series/<SOP UID>.dcm`, with folder names from the written values.
- **Zip archive…**

**Run report** — *Save run report…* after a run. In Modify mode it lists, per attribute, the action, how many instances it affected and up to five *before → after* values. In De-identify mode it records no removed values, only tags, actions and counts, plus the PS3.15 option codes the objects claim and a tree of the written instances as the output identifies them (Patient's Name → Study Instance UID → Series Instance UID → SOP Instance UIDs), each instance with its Modality and SOP Class.

Not covered: burned-in text is never removed (only defacing changes pixel data), and the de-identification is not certified — review the output before releasing it.

---

## Generate Phantom

Opened from **Tools → Phantom Definition → Generate Phantom...**. Builds a synthetic head CT from a seed (clearly marked as synthetic, never patient data), previews it in an MPR tab and exports it as a DICOM CT series, optionally with a Segmentation and an RT Structure Set of its ROIs. **Tools → Phantom Definition → Save Recipe...** / **Load Recipe...** store a phantom as JSON: everything that reproduces it (*Phantom*, *CT rendering*) together with its *Export DICOM* settings. The export settings change only the files written: two recipes that differ only there give the same phantom and the same preview tab.

**Name** (optional, up to 48 characters) labels the phantom: it becomes the viewer tab's title, the default file name for *Save Recipe…* and zip exports, and the Study Description of an export, whose CT, SEG and RT Structure Set series are described as *name*, *name segments* and *name structures*. Without a name these read *Phantom seed N* (Study Description *Phantom head CT*). The name is saved with the recipe but does not change the phantom: renaming keeps the same image and, with *Same UIDs on every export*, the same UIDs. The patient name is set separately in *Export DICOM*.

### Brain metastases

The collapsible **Brain metastases** section puts lesions into the brain, as test data for radiosurgery planning, multi-lesion DVHs and contour import/export.

- **None** (default) — no lesions.
- **Random** — *Count* lesions (up to 100) with diameters between the two *Diameter* values (1–60 mm; default 3–40 mm). Small lesions are more frequent than large ones. About 80 % land in the cerebrum (mostly near the grey–white junction), 15 % in the cerebellum and 5 % in the brainstem, clear of the ventricles, deep grey nuclei and each other. **🎲 Reroll** draws new positions without changing the anatomy; raising the count keeps the lesions already placed. When not all fit, the section says how many were placed.
- **Defined** — a table of lesions, each with a centre (x, y, z in mm), a diameter (1–80 mm), a *Haem.* (haemorrhagic) flag and an oedema margin (*auto* draws one). **Convert to defined** (in Random mode) copies the placed lesions into this table so they can be adjusted; **➕ Add lesion** adds a 10 mm lesion in the left frontal white matter. A lesion reaching outside the brain or overlapping another is kept but reported.
- **Oedema** — scales every lesion's oedema margin; 0 switches oedema off.

Coordinates are patient coordinates (LPS: +x patient left, +y posterior, +z superior; origin between the anterior and posterior commissures). They are written unchanged into the exported CT, so the value readout at the cursor in the viewer shows the same numbers that were typed in.

On the image (non-contrast CT) a lesion is roughly as dense as grey matter, a haemorrhagic one denser; lesions from 20 mm have a darker necrotic core. The oedema is darker than white matter and follows it into the gyri, sparing the cortex.

Each lesion is its own ROI, **GTV1**, **GTV2**, … (in Random mode GTV1 is the largest), plus one **Edema** ROI. The *Brain* ROI contains them. In the RT Structure Set the lesions have the RT ROI Interpreted Type *GTV* and are coded as RT targets (GTV); in the Segmentation they are coded as secondary neoplasms.

---

## XML Data View

Some DICOM attributes carry embedded XML (for example structured content in text VRs such as ST/LT/UT, or XML wrapped in binary VRs such as OB/OW). The browser detects well-formed XML automatically and lets you expand it as a nested tree in the [attribute viewer](main_window.md#query-attributes-mode-default) — the same way a DICOM sequence expands. Element and attribute names appear as child rows with their values, and you can fold/unfold elements individually. No special action is required; the decoded XML simply becomes expandable wherever it is present, including within the [Diff Viewer](main_window.md#diff-viewer).

---

## RTSTRUCT → SEG (command line)

The browser binary also converts an RT Structure Set into a binary DICOM Segmentation, without opening a window:

```text
dicom_browser rt2seg --rtstruct RS.dcm --images <folder|file>... -o SEG.dcm
                     [--roi NAME]... [--tolerance-mm 1.5] [--codes map.toml]
                     [--series-number N] [--ignore-for] [--split] [--report report.json] [-v]
                     [--c-store AET@host:port]... [--stow-rs http://host/dicom-web]...
                     [--calling-aet NAME] [--rle]
dicom_browser rt2seg --help
```

The SEG is written on the grid of the image series the RTSTRUCT references and joins the same study. It has one segment per converted ROI and one frame per segment and image slice. Each segment points back to its ROI through a Definition Source Sequence (0008,1156): the RTSTRUCT's SOP Class and Instance UID and the ROI's number as Referenced ROI Number (3006,0084).

- **Images:** `--images` takes folders (searched recursively) and files. Only images of the referenced series are used; the others are counted as ignored. Only the headers are read.
- **What converts:** ROIs with closed contours (`CLOSED_PLANAR`, `CLOSEDPLANAR_XOR`). All closed contours of an ROI on one slice are combined even-odd, so a ring's hole stays empty. `POINT` and open contours, and ROIs without a closed contour (markers, isocentres), are skipped and listed in the report. `--roi` (name, case-insensitive, or number; repeatable) converts only the ROIs it names.
- **Fill rule:** a pixel is set when its centre lies inside the contours. There is no partial-volume rule, so a structure thinner than a pixel can disappear (the report says so).
- **Contours and slices:** a contour goes on the image it references, or on the nearest image, if it lies within the tolerance (default: half the slice spacing). Otherwise, for example on a missing slice, it is dropped and reported. Contours that are not parallel to the images are skipped.
- **Refused series:** images that differ in size, pixel spacing or orientation, radial series, multi-frame images, and a Frame of Reference other than the RTSTRUCT's. `--ignore-for` converts anyway; the SEG says so in its Content Description and Image Comments.
- **Segment codes:** taken from `--codes` (TOML, by ROI name), else from the browser's TG-263 table, else from the RT ROI Interpreted Type (`EXTERNAL`, `GTV`, `CTV`, `PTV`), else the generic *Tissue*. The report lists every ROI that got the generic codes.

  ```toml
  [roi."Parotid_L"]
  category = ["123037004", "SCT", "Anatomical Structure"]
  type = ["45289007", "SCT", "Parotid gland"]
  modifier = ["7771000", "SCT", "Left"]   # optional
  ```

- **Output:** the SEG is written atomically, with Series Number 900 unless `--series-number` is given. When `-o` names an existing folder, the SEG goes into it as `SEG_<SOP Instance UID>.dcm`. With `--split` every converted ROI becomes its own SEG instance (one segment each). The instances share one new series and are numbered 1, 2, …, and `-o` is a folder (created if missing) that receives `SEG_<nn>_<ROI name>.dcm`. If one file fails to write, the ones already written are removed. The report goes to stdout as text (errors, failed sends and log messages go to stderr), and with `--report` to a JSON file with stable keys (`status`, `exit_code`, `error`, `outputs`, `sent`, `seg_sop_instance_uids`, `rois`, …), also when the conversion fails.
- **Sending:** `--c-store AET@host:port` sends the SEG by C-STORE (Calling AE title `DICOM_BROWSER`, or `--calling-aet`), and `--stow-rs <base URL>` POSTs it to `<base URL>/studies`. Both may be repeated and combined with `-o`, and `-o` is then optional. Files are written first; the instances are then sent in order, one destination after the other. A destination that fails an instance gets no further ones. Instances it already stored stay there, because a send cannot be taken back. The JSON's `sent` lists every instance per destination as `stored`, `failed` (with `error`) or `not_sent`. The command uses no saved connection: no TLS client certificate, no JWT. A server warning (a C-STORE warning status, HTTP 202) counts as stored and shows up only in the log on stderr.
- **RLE Lossless (`--rle`, opt-in):** the SEG is written and sent with transfer syntax 1.2.840.10008.1.2.5 instead of uncompressed. That is one fragment per frame, which PS3.5 §8.2.2 allows for a BINARY SEG. On a CT set with 894 frames the files shrank from 30.7 MB to 2.9 MB. The images' column count must be a multiple of 8; otherwise the command stops before writing anything, and you run it without `--rle`. A C-STORE SCP that refuses an RLE instance gets it uncompressed instead; STOW-RS sends RLE as is. The JSON says `"encoding": "rle"`, and every `sent` entry names the encoding that was stored. Not every DICOM reader decodes 1-bit RLE yet, so test with the receiving system first.
- **Exit codes:** `0` converted, `1` error (nothing written or sent), `2` converted with warnings (dropped contours, skipped ROIs, generic codes, ignored Frame of Reference), `3` converted and written, but not every instance was sent. When there are warnings, the text report ends with a `warnings:` line that counts them by kind (e.g. `warnings: 29 ROIs with generic codes (no mapping)`).

The command runs independently of a browser window that is already open, and it reads no connection settings or caches (`--c-store` and `--stow-rs` take the address as given). On Windows the release build is a GUI program: in PowerShell, pipe its output (`dicom_browser rt2seg … | Out-Default`) so the shell waits for it and sets `$LASTEXITCODE`. Redirecting works as usual: `> report.txt` keeps the text report, `2> log.txt` the errors and log.

> The ROI volume the MPR viewer shows will not exactly equal the SEG's pixel count times the voxel volume. The viewer measures a mesh that interpolates between slices; the SEG follows the per-slice fill.
