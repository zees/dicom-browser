# Tools

This page covers the utility features for looking up DICOM definitions, subscribing to FHIR resources, extracting attribute values, packaging archives, and viewing embedded XML.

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

---

## XML Data View

Some DICOM attributes carry embedded XML (for example structured content in text VRs such as ST/LT/UT, or XML wrapped in binary VRs such as OB/OW). The browser detects well-formed XML automatically and lets you expand it as a nested tree in the [attribute viewer](main_window.md#query-attributes-mode-default) — the same way a DICOM sequence expands. Element and attribute names appear as child rows with their values, and you can fold/unfold elements individually. No special action is required; the decoded XML simply becomes expandable wherever it is present, including within the [Diff Viewer](main_window.md#diff-viewer).
