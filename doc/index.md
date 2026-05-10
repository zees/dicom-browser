# DICOM Browser — User Manual

DICOM Browser is a desktop application for navigating, inspecting, and visualising DICOM data from local filesystems, DIMSE servers, and DICOMweb endpoints.

> **Disclaimer:** This software is not a medical device and must not be used for clinical decision-making.

---

## Contents

| Document | Description |
|---|---|
| [Main Window](main_window.md) | Layout, panels, address bar, status bar |
| [Menus](menus.md) | File, View, and Help menu entries |
| [Context Menus](context_menus.md) | Right-click actions at every tree level |
| [MPR Viewer](mpr_viewer.md) | Multi-planar reconstruction viewer in full detail |

---

## Quick Start

1. Launch the application.
2. Type a server address or folder path into the address bar (e.g. `AET@host:port`, `https://server/wado`, or `/path/to/folder`) and press **Enter** or click **Connect**.
3. Expand the tree on the left to navigate patients → studies → series → instances.
4. Double-click an instance to open its DICOM attributes.
5. Right-click a series and choose **View Series** to open the MPR viewer.
