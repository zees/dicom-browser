# DICOM Browser — User Manual

DICOM Browser is a desktop application for navigating, inspecting, and visualising DICOM data from local filesystems, DIMSE servers, DICOMweb endpoints, and FHIR servers.

> **Disclaimer:** This software is not a medical device and must not be used for clinical decision-making.

---

## Contents

| Document | Description |
|---|---|
| [Main Window](main_window.md) | Layout, panels, address bar, tabs, dialogs, status bar |
| [Menus](menus.md) | File, View, Tools, and Help menu entries |
| [Context Menus](context_menus.md) | Right-click actions at every tree level |
| [Tools](tools.md) | Attribute lookup, FHIR subscriptions, data extraction, ZIP archives, modify / anonymize, phantoms, XML data, RTSTRUCT → SEG on the command line |
| [DICOM Trace](dicom_trace.md) | Decoding DIMSE and DICOMweb traffic from capture files or live capture; setup on Linux, Windows and macOS |
| [Viewers](viewers.md) | Structured Report, Dose Reference, and MLC viewers |
| [MPR Viewer](mpr_viewer.md) | Multi-planar reconstruction viewer in full detail |
| [MetaImage Manifest](metaimage_manifest.md) | The JSON file that gives `.mha` / `.mhd` files their patients, studies and DICOM attributes |
| [IHE Integration Statement](ihe-integration-statement.md) | The ATNA claim (Secure Application): node authentication, the audit trail and its events, known limitations |

---

## Quick Start

1. Launch the application.
2. Type a server address or folder path into the address bar and press **Enter** or click **🔍 Connect**. Examples:
   - `AET@host:port` or `dimses://AET@host:port` — DICOM DIMSE (plain / TLS)
   - `https://server/dicomweb` — DICOMweb (QIDO-RS / WADO-RS / STOW-RS)
   - `https://server/fhir` — FHIR (Patient / ImagingStudy)
   - `/path/to/folder` — local filesystem
3. Expand the tree on the left to navigate patients → studies → series → instances.
4. Double-click an instance to open its DICOM attributes.
5. Right-click an image series and choose **View Series** to open the MPR viewer.
   Other modalities offer their own view entry instead (see
   [Context Menus](context_menus.md#series-level)).

---

## What You Can Do

- **Query & retrieve** from DIMSE, DICOMweb, FHIR, and the local filesystem, and **Trans-Move / Send** objects between any of them (direct transfer, C-MOVE, or STOW-RS server push).
- **Inspect attributes** with search, embedded-XML decoding, a DICOM attribute registry lookup, and SOP-class standard lookup.
- **Compare** two instances side by side in the Diff Viewer.
- **Visualise** image series in the MPR viewer with RT structure, dose, DVH, registration, 3D, MLC overlays, and distance/angle measurement tools.
- **View RT specifics** — Structure Sets, Dose References, and MLC leaf positions — and read Structured Reports (exportable as Markdown).
- **Package & share** — create ZIP archives from any tree level, drop a ZIP onto the window to browse it, extract selected attributes to CSV, and generate `dicom://` / `file://` locators.
- **Subscribe** to Patient / ImagingStudy resources on a FHIR server and retrieve updates.
- **Debug connections** — decode DIMSE associations and plain-HTTP DICOMweb traffic between any two systems from a pcap/pcapng file or a live capture, with negotiation, statuses and the transferred instances ([DICOM Trace](dicom_trace.md)).
