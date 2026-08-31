# Context Menus

Right-clicking any node in the Browser tree opens a context menu whose entries depend on the level of the node and the type of object it represents.

---

## Patient Level

Right-click a **👤 Patient** row.

| Entry | Action |
|---|---|
| **Search…** | Opens the Search panel scoped to this patient. Lets you run a C-FIND query or attribute search within the patient's data. |
| **View RT Data** | Opens the **RT Bundles** tab in the Structure View panel and loads all RT bundles (plans, structure sets, dose) associated with this patient. |
| **Series Overview** | Opens the **Series** tab in the Structure View panel with a thumbnail card for every series of this patient, newest first. See [Series Tab](main_window.md#series-tab). |
| **Trans-Move…** | Opens the Send / Trans-Move dialog scoped to the entire patient. All studies, series, and instances belonging to this patient can be transferred to a destination (see [note below](#the-send--trans-move-dialog)). |
| **Create Zip file…** | Opens a [Create ZIP tab](tools.md#zip-archives) preselecting all of this patient's studies, series, and instances for packaging into a `.zip` archive. |

---

## Study Level

Right-click a **📋 Study** row.

| Entry | Action |
|---|---|
| **Search…** | Opens the Search panel scoped to this study. |
| **View RT Data** | Opens the **RT Bundles** tab and loads RT bundles for this study only. |
| **Series Overview** | Opens the **Series** tab with a thumbnail card for each series of this study only. |
| **Trans-Move…** | Opens the Send / Trans-Move dialog scoped to this study. |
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
| **View** | KO | Composites the objects referenced by the Key Object Selection into one MPR tab. |
| **View MLC Leaves**, **View Dose References** | RTPLAN | Open the [MLC viewer](viewers.md#mlc-viewer) / [Dose Reference viewer](viewers.md#dose-reference-viewer) for the plan. |

The modality-specific entries above address a *single* instance. When the series
holds several, the entry becomes a submenu listing them; while the series has not
been expanded yet its instances are unknown and the entry is greyed out — expand
the series once and it becomes available.

| Entry | Action |
|---|---|
| **Search…** | Opens the Search panel scoped to this series. |
| **Trans-Move…** | Opens the Send / Trans-Move dialog scoped to this series. |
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
| **View DICOM attributes** | Structured Report Storage (SR) | Opens the attribute viewer for this instance, showing the raw DICOM tree rather than the SR-specific rendering. |

### General entries (always present)

| Entry | Action |
|---|---|
| **Search…** | Opens the Search panel scoped to this instance. Searches the full attribute set of the instance. |
| **Trans-Move…** | Opens the Send / Trans-Move dialog for this single instance. |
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
- **Create Zip file…** is available at every level and preselects everything subordinate to the chosen node; you can refine the selection before packaging. See [Tools → ZIP archives](tools.md#zip-archives).
- The diff entries (**Set as Diff File A**, **Compare with Diff File A**, **Diff against open file**) work across backends — you can diff a local file against an instance retrieved from a PACS.

### The Send / Trans-Move Dialog

**Trans-Move…** is available at every level and opens a dialog titled **Send**. The transfer includes all objects subordinate to the selected node (e.g. patient-level moves all studies; study-level moves all series in that study). It supports two transport modes:

- **Direct** — the browser retrieves each object and stores it to a target address you type (`AET@host:port`, `http://…`, or a folder path).
- **Server Push** — the source server delivers directly to a saved [Send Destination](main_window.md#connection-settings-dialog): a DIMSE destination uses **C-MOVE**, a DICOMweb destination uses **SEND-RS (STOW-RS)**.

Because it can address DIMSE, DICOMweb, and the filesystem on both ends, the dialog moves data between any pair of backends. See [Main Window → Send / Trans-Move Dialog](main_window.md#send--trans-move-dialog) for full details.
