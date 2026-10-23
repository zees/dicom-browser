# Menus

The menu bar appears at the very top of the main window and contains the menus **File**, **Workspaces**, **View**, **Actions**, **Tools**, **FHIR**, and **Help**.

---

## File Menu

| Item | Action |
|---|---|
| **Open File…** | Opens a file picker. Select a single DICOM file to load it immediately into the browser and open its attributes in the Viewer panel. |
| **Open Folder…** | Opens a folder picker. All DICOM files found recursively in the selected folder are scanned and loaded into the browser. A progress indicator shows the scan status. |
| **Open Recent…** | Opens the Recent Items dialog listing previously opened local files. A filter field narrows the list. Click an entry to reopen it. |
| **Settings…** | Opens the [Settings dialog](main_window.md#settings-dialog) — log level and log folder, query behaviour, image display, Series Overview previews, contours, the [3D pane](mpr_viewer.md#3d-pane) and text colours. Most changes apply immediately to open viewers; the log level takes effect on the next launch. |
| **Exit** | Closes the application. |

---

## Workspaces Menu

A **workspace** is a saved session: which archives were connected, which Viewer tabs were open, and each viewer's settings. It comes in two forms — a *recipe*, which re-fetches its data from the original archives on load, and a *self-contained archive*, which carries the DICOM with it.

| Item | Action |
|---|---|
| **Save Workspace…** | Prompts for a name and description, then writes a `.json` recipe into the workspaces folder. Small and fast, but it only loads while the archives it references are reachable. |
| **Load Workspace…** | Opens a file picker accepting both `.json` and `.dwz`. Once the file is read you are asked whether to **Replace** the current session or **Merge** the workspace into it. |
| **Recent Workspaces** | Submenu of the most recently saved or loaded workspaces; hovering an entry shows its full path. |
| **Export Self-contained Workspace (.dwz)…** | Bundles the recipe together with every DICOM instance the session loaded into one `.dwz` archive. It re-opens with no archive connected at all. |

To export a **single patient** instead of the whole session, right-click that patient's tab in the Viewer and choose *Export this Patient (.dwz)…* — see [Patient Tabs](main_window.md#patient-tabs).

Notes on `.dwz` export:

- **Nothing is de-identified.** The DICOM is copied verbatim and the recipe itself stores patient name, ID, birth date and sex, so the archive is fully identifiable.
- What gets bundled is what the session actually *loaded* — referenced image series, SEG source images, KOS references and registration secondaries included. Studies you browsed and closed may be in a whole-session export too.
- A patient-scoped export leaves out anything that belongs to no single patient (a diff across two patients, a tab whose object had not arrived yet). Those are listed in the export's completion window rather than silently dropped.
- FHIR resource tabs cannot be rebuilt from DICOM files and are reported as skipped when a bundle is loaded.

---

## View Menu

The View menu controls which of the three main panels are visible. Each item is a toggle; a panel can be re-shown by selecting the same item again.

| Item | Panel toggled |
|---|---|
| **Browser** | Left panel — the patient/study/series/instance tree |
| **Structure View** | Centre panel — the tabbed Attributes / RT Bundles view |
| **Viewer** | Right panel — the tabbed attribute, MPR, SR, and diff viewers |

Hiding a panel gives more horizontal space to the remaining ones. Hiding the Browser also hides the address bar.

---

## Tools Menu

| Item | Action |
|---|---|
| **Lookup Attribute…** | Opens the [Attribute Lookup dialog](tools.md#attribute-lookup) to search the registered DICOM attribute dictionary by name or tag fragment. Works offline; no connection required. |
| **Phantom Definition → Generate Phantom...** | Opens the [phantom form](tools.md#generate-phantom): a synthetic head CT, optionally with [brain metastases](tools.md#brain-metastases), previewed in an MPR tab and exported as DICOM. |
| **Phantom Definition → Load Recipe...** | Loads a saved [phantom recipe](tools.md#generate-phantom), with its export settings, into the phantom form (opening it if needed). |
| **Phantom Definition → Save Recipe...** | Saves the phantom form's recipe (phantom, CT rendering and export settings) as JSON. Disabled while no phantom form is open. |
| **DICOM Trace → Open Capture File…** | Opens a `.pcap` / `.pcapng` capture in a [trace tab](dicom_trace.md#opening-a-capture-file) that decodes its DIMSE and DICOMweb traffic. Always available. |
| **DICOM Trace → Live Capture…** | Opens a [live trace tab](dicom_trace.md#live-capture) that captures on a network interface. Needs libpcap (Linux) or Npcap (Windows); disabled with an explanation when neither is installed — see [requirements](dicom_trace.md#requirements-for-live-capture). |

---

## FHIR Menu

| Item | Action |
|---|---|
| **FHIR Subscriptions…** | Opens the [FHIR Subscriptions dialog](tools.md#fhir-subscriptions) to subscribe to Patient / ImagingStudy resources on a FHIR server and retrieve updates. |
| **FHIR Notifications**  | Opens the FHIR Notifications viewer. |

---

## Help Menu

| Item | Action |
|---|---|
| **About** | Opens a small dialog showing the application name, version number, and the disclaimer that DICOM Browser is not a medical device. |
