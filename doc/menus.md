# Menus

The menu bar appears at the very top of the main window and contains four menus: **File**, **View**, **Tools**, and **Help**.

---

## File Menu

| Item | Action |
|---|---|
| **Open File…** | Opens a file picker. Select a single DICOM file to load it immediately into the browser and open its attributes in the Viewer panel. |
| **Open Folder…** | Opens a folder picker. All DICOM files found recursively in the selected folder are scanned and loaded into the browser. A progress indicator shows the scan status. |
| **Open Recent…** | Opens the Recent Items dialog listing previously opened local files. A filter field narrows the list. Click an entry to reopen it. |
| **Settings…** | Opens the Settings dialog. Currently exposes the log level selector. Changes take effect on the next application launch. |
| **Exit** | Closes the application. |

---

## View Menu

The View menu controls which of the three main panels are visible. Each item is a toggle; a panel can be re-shown by selecting the same item again.

| Item | Panel toggled |
|---|---|
| **Browser** | Left panel — the patient/study/series/instance tree |
| **Structure View** | Centre panel — the DICOM attribute tree and RT data view |
| **Viewer** | Right panel — the tabbed attribute, MPR, SR, and diff viewers |

Hiding a panel gives more horizontal space to the remaining ones. Hiding the Browser also hides the address bar.

---

## Tools Menu

| Item | Action |
|---|---|
| **Lookup Attribute…** | Opens the [Attribute Lookup dialog](tools.md#attribute-lookup) to search the registered DICOM attribute dictionary by name or tag fragment. Works offline; no connection required. |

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
