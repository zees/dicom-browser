# Context Menus

Right-clicking any node in the Browser tree opens a context menu whose entries depend on the level of the node and the type of object it represents.

---

## Patient Level

Right-click a **👤 Patient** row.

| Entry | Action |
|---|---|
| **Reload patient** | Asks the archive about this patient again and merges what changed into the tree in place, keeping your expansion, your selection and every series you have already loaded. See [Reloading One Patient](main_window.md#reloading-one-patient). Greyed out while the whole tab is loading, while this patient is already reloading, and for a patient with no Patient ID. |
| **Search…** | Opens the Search panel scoped to this patient. Lets you run a C-FIND query or attribute search within the patient's data. |
| **View RT Data** | Opens the **RT Bundles** tab in the Structure View panel and loads all RT bundles (plans, structure sets, dose) associated with this patient. |
| **Series Overview** | Opens the **Series** tab in the Structure View panel with a thumbnail card for every series of this patient, newest first. See [Series Tab](main_window.md#series-tab). |
| **Trans-Move…** | Opens the Send / Trans-Move dialog scoped to the entire patient. All studies, series, and instances belonging to this patient can be transferred to a destination (see [note below](#the-send--trans-move-dialog)). |
| **Download…** | Asks for a folder and copies every file belonging to this patient into it (see [note below](#download)). |
| **Create Zip file…** | Opens a [Create ZIP tab](tools.md#zip-archives) preselecting all of this patient's studies, series, and instances for packaging into a `.zip` archive. |

---

## Study Level

Right-click a **📋 Study** row.

| Entry | Action |
|---|---|
| **Reload study** | The same as **Reload patient**, narrowed to this one study: its row, its series list, and the instances of the series that were loaded. |
| **Search…** | Opens the Search panel scoped to this study. |
| **View RT Data** | Opens the **RT Bundles** tab and loads RT bundles for this study only. |
| **Series Overview** | Opens the **Series** tab with a thumbnail card for each series of this study only. |
| **Trans-Move…** | Opens the Send / Trans-Move dialog scoped to this study. |
| **Download…** | Asks for a folder and copies this study's files into it (see [note below](#download)). |
| **Create DicomLocator** | Generates a shareable `dicom://` URI that encodes the Study Instance UID. The URI is copied to the clipboard and can be used to navigate directly to this study in another session. |
| **Extract Data…** | Opens an [Extract Data tab](tools.md#data-extraction) for this study, letting you pull selected attributes from every instance into a table and export it as CSV. |
| **Create Zip file…** | Opens a [Create ZIP tab](tools.md#zip-archives) preselecting this study's series and instances. |

---

## Series Level

Right-click a **🗂 Series** row.

The first entry depends on the series' modality: a series is only offered the
viewer that can actually show it, and a series with no viewer (SR, PR, …) gets no
view entry at all.

| Entry | When shown | Action |
|---|---|---|
| **View Series** | Image modalities (CT, MR, PT, US, DX, RTIMAGE, …) and series whose modality the server did not report | Opens the MPR viewer in the Viewer panel and loads all instances in this series as a 3-D volume. |
| **View Segmentation** | SEG | Opens the MPR viewer with all segments of the series over their source images. |
| **View RT Structure Set** | RTSTRUCT | Opens the MPR viewer with the contour structures over the referenced image set. |
| **View Dose** | RTDOSE | Opens the MPR viewer with the dose grid as the primary volume (no CT background — for that, open the dose from its [RT bundle](viewers.md)). |
| **View Registration** | REG | Opens the MPR viewer and overlays the registration-transformed secondary volume. |
| **View** | KO | Composites the objects referenced by the Key Object Selection into one MPR tab: images, SEG and RTSTRUCT structures, and RT Doses and dose Parametric Maps as dose washes (DVH cutout maps are skipped). Structures and doses in another frame of reference are placed through the referenced registrations, or not shown (with a banner saying so) when no registration reaches them. |
| **View MLC Leaves**, **View Dose References** | RTPLAN | Open the [MLC viewer](viewers.md#mlc-viewer) / [Dose Reference viewer](viewers.md#dose-reference-viewer) for the plan. |

The modality-specific entries above address a *single* instance. When the series
holds several, the entry becomes a submenu listing them; while the series has not
been expanded yet its instances are unknown and the entry is greyed out — expand
the series once and it becomes available.

| Entry | Action |
|---|---|
| **Search…** | Opens the Search panel scoped to this series. |
| **Trans-Move…** | Opens the Send / Trans-Move dialog scoped to this series. |
| **Download…** | Asks for a folder and copies this series' files into it (see [note below](#download)). |
| **Create DicomLocator** | Generates a shareable `dicom://` URI encoding the Series Instance UID and copies it to the clipboard. |
| **Extract Data…** | Opens an [Extract Data tab](tools.md#data-extraction) for this series. |
| **Create Zip file…** | Opens a [Create ZIP tab](tools.md#zip-archives) preselecting this series' instances. |

---

## Instance Level

Right-click a **🖼 Instance** row. The available entries depend on the SOP class of the instance.

### Modality-specific entries

These entries appear only when the instance belongs to the corresponding SOP class:

| Entry | When shown | Action |
|---|---|---|
| **View Registration** | Spatial Registration Storage (1.2.840.10008.5.1.4.1.1.66.1) | Opens the MPR viewer and overlays the registration-transformed secondary volume on the primary CT. |
| **View RT Structure Set** | RT Structure Set Storage | Opens the MPR viewer and renders the RT contour structures as colour overlays. |
| **View Dose** | RT Dose Storage | Opens the MPR viewer with this dose grid as the primary volume. |
| **View MLC Leaves** | RT Plan Storage | Opens the [MLC viewer](viewers.md#mlc-viewer) tab for the treatment plan associated with this instance. |
| **View Dose References** | RT Plan Storage | Opens the [Dose Reference viewer](viewers.md#dose-reference-viewer) listing the plan's dose reference points/prescriptions and per-beam dose contributions. |
| **Preview PDF** | Encapsulated PDF Storage (1.2.840.10008.5.1.4.1.1.104.1) | Opens the [PDF preview](viewers.md#pdf-preview) tab. Same as double-clicking the instance. |
| **Open in PDF viewer** | Encapsulated PDF Storage | Fetches the instance and opens the document in your system PDF viewer, without opening a tab. |
| **View DICOM attributes** | Structured Report Storage (SR), Encapsulated PDF Storage | Opens the attribute viewer for this instance, showing the raw DICOM tree rather than the SR or PDF rendering. |

### General entries (always present)

| Entry | Action |
|---|---|
| **Search…** | Opens the Search panel scoped to this instance. Searches the full attribute set of the instance. |
| **Trans-Move…** | Opens the Send / Trans-Move dialog for this single instance. |
| **Download…** | Asks for a folder and copies this single file into it (see [note below](#download)). |
| **Set as Diff File A** | Marks this instance as the baseline for a subsequent DICOM diff. The entry is replaced by a visual indicator once set. |
| **Compare with Diff File A** | Opens the Diff Viewer comparing this instance against the previously marked File A. Available only after File A has been set. |
| **Diff against open file ▸** | Submenu listing all currently open attribute viewer tabs. Selecting one immediately opens a Diff Viewer comparing this instance with the chosen open file. |
| **Create DicomLocator** | Generates a shareable `dicom://` URI encoding the SOP Instance UID and copies it to the clipboard. |
| **Create FileLocator** | *(Filesystem backend only)* Copies the `file://` path of the on-disk DICOM file to the clipboard. |
| **Create Zip file…** | Opens a [Create ZIP tab](tools.md#zip-archives) preselecting this single instance. |

---

## Notes

- **Search…** always opens the Search panel; the default scope is pre-set to the level from which it was invoked, but can be changed inside the panel.
- **Create DicomLocator** and **Create FileLocator** entries are not shown for patient-level nodes because patient UIDs are not part of the DICOM unique identifier scheme.
- **Download…** is available at every level and copies everything subordinate to the chosen node into a folder you pick. See [the note below](#download).
- **Create Zip file…** is available at every level and preselects everything subordinate to the chosen node; you can refine the selection before packaging. See [Tools → ZIP archives](tools.md#zip-archives).
- The diff entries (**Set as Diff File A**, **Compare with Diff File A**, **Diff against open file**) work across backends — you can diff a local file against an instance retrieved from a PACS.

### The Send / Trans-Move Dialog

**Trans-Move…** is available at every level and opens a dialog titled **Send**. The transfer includes all objects subordinate to the selected node (e.g. patient-level moves all studies; study-level moves all series in that study). It supports two transport modes:

- **Direct** — the browser retrieves each object and stores it to a target address you type (`AET@host:port`, `http://…`, or a folder path).
- **Server Push** — the source server delivers directly to a saved [Send Destination](main_window.md#connection-settings-dialog): a DIMSE destination uses **C-MOVE**, a DICOMweb destination uses **SEND-RS (STOW-RS)**.

Because it can address DIMSE, DICOMweb, and the filesystem on both ends, the dialog moves data between any pair of backends. See [Main Window → Send / Trans-Move Dialog](main_window.md#send--trans-move-dialog) for full details.

### Download

**Download…** is available at every level and on every backend. It asks for a folder and then copies the selected patient, study, series or instance into it — the plain "give me these files on disk" export, without the archive step of **Create Zip file…** or the changes or de-identification of **[Modify / Anonymize…](tools.md#modify--anonymize)**.

The transfer starts as soon as you pick the folder; there is no second dialog to fill in. Progress, the per-file log, the error count and **Cancel** appear in a window titled **Download**, which also offers an **Open folder** button for the destination.

- **Folder structure.** Files are written as `<patient>/<study>/<series>/<sop-uid>.dcm` by default. The layout is set once in [Settings → Downloads](main_window.md#settings-dialog) and applies to every download. It is used even when the folder you download into also happens to be a saved file system connection — a connection's own **Store layout** applies to *sending* into that connection, not to downloads.
- **Repeating a download is safe.** Each file is named after its SOP Instance UID, so downloading the same data twice overwrites in place rather than creating duplicates. A download interrupted by **Cancel** keeps the files already written; running it again completes the set.
- **The destination is not added to the browser.** It is a plain folder on disk, not a new connection — open it as a file system connection if you want to browse the result.
- The selection does not have to be expanded in the tree first: a patient whose studies have never been opened downloads in full.
