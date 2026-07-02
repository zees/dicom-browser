# Main Window

## Overall Layout

The main window is divided into five areas stacked vertically:

```
┌──────────────────────────────────────────────────────────┐
│  Top Panel  (address bar)                                │
├──────────────────────────────────────────────────────────┤
│  Browser   │  Structure View  │  Viewer                  │
│  (left)    │  (centre)        │  (right)                 │
│            │                  │                          │
│            │                  │                          │
├──────────────────────────────────────────────────────────┤
│  Status Bar                                              │
└──────────────────────────────────────────────────────────┘
```

All three central panels can be shown or hidden independently via the **View** menu.

---

## Top Panel — Address Bar

The address bar is displayed above the three panels whenever the Browser is visible. It provides all connection controls in a single horizontal strip.

| Element | Description |
|---|---|
| **Server / Path:** label | Section title |
| 🔒 / 🔓 | TLS indicator — hover to see protocol (DIMSE or DICOMweb) and whether TLS is enabled |
| 🪪 | Shown when JWT authentication is configured for the current address |
| History dropdown | Dropdown listing up to 20 previously used connections; shows the last 40 characters of long addresses |
| ⚙ button | Opens the **Connection Settings** dialog |
| Address field | Free-text entry — accepts `AET@host:port`, `dimse://…`, `dimses://…`, `http://…`, `https://…`, or an absolute filesystem path; press **Enter** to confirm |
| Search field | Optional patient name / patient ID filter applied when connecting |
| 🔍 Connect button | Initiates the connection or filesystem scan |

### Supported Address Formats

| Format | Example | Protocol |
|---|---|---|
| DIMSE (plain) | `STORE@pacs.hospital.org:11112` | DICOM DIMSE |
| DIMSE with scheme | `dimse://STORE@pacs.hospital.org:11112` | DICOM DIMSE |
| DIMSE with TLS | `dimses://STORE@pacs.hospital.org:11113` | DICOM DIMSE over TLS |
| DICOMweb | `http://server/wado/rs` | DICOMweb (WADO-RS / QIDO-RS) |
| DICOMweb TLS | `https://server/wado/rs` | DICOMweb over TLS |
| Local folder | `/home/user/dcm_files` | Filesystem |

---

## Browser Panel (left)

The Browser displays a four-level hierarchy loaded from the active backend.

### Tree Structure

```
👤 Patient Name [Patient ID]
 └─ 📋 Study Date – Study Description (Accession Number)
     └─ 🗂 [Modality] Series Number – Series Description (N img)
         └─ 🖼 Instance #N […last-8-chars-of-UID]
             └─ ▸ References  (expandable)
```

### Interaction

| Action | Effect |
|---|---|
| Click ▸ / ▾ arrow | Expand or collapse a node |
| Single-click | Select the node |
| Double-click patient / study / series | Toggle expand/collapse |
| Double-click instance | Open attribute viewer in the Viewer panel |
| Right-click any node | Open the context menu for that level |
| Scroll while hovering | Scroll the tree |

### Loading Indicators

A small animated spinner appears next to a study or series node while its children are being fetched from the backend. The browser fetches lazily — series are loaded when a study is first expanded, and instances when a series is first expanded.

### Search Highlights

When a search is active, matching nodes are marked with a gold dot (●). The tree automatically scrolls to the selected instance after navigation.

### Reference Expansion

Instances fetched from a filesystem backend expose a **References** child node. Expanding it shows two sections:

- **↗ Referencing** — UIDs this instance references (links to other objects). Available instances are shown in green; missing ones in gray. Double-click an available entry to navigate to it.
- **↙ Referenced by** — UIDs of other instances that reference this one.

---

## Structure View Panel (centre)

The centre panel displays structured information about the currently selected node. It has two display modes that switch automatically based on context.

### Query Attributes Mode (default)

Shows the DICOM attribute tree for the selected instance or query result:

- A filter field at the top lets you search by tag or keyword.
- Attributes are shown in a scrollable table with Tag, Name, VR, VM, and Value columns.
- Sequence attributes can be expanded to reveal nested items.
- Double-click a row to open the **Attribute Detail** dialog with the full, untruncated value. For pixel-data tags this renders the image with window/level controls.

### RT Data Mode

Activated by **View RT Data** from a patient or study context menu. Groups RT objects into _bundles_ (one bundle per treatment plan):

- Each bundle shows whether a Plan, Structure Set, and Dose instance were found (✓ / missing).
- Each component has a **View** button to open it in the appropriate viewer.
- A **Back** button returns to the attribute tree.

---

## Viewer Panel (right)

The right panel hosts one or more viewer tabs. Tabs are added as instances or series are opened and can be closed with the ✕ button on each tab.

### Tab Types

| Tab | Opened by |
|---|---|
| **Attribute Viewer** | Double-clicking an instance; *View DICOM attributes* context menu |
| **MPR Viewer** | *View Series* context menu; loading an RT dose/structure set |
| **Structured Report** | Double-clicking an SR instance |
| **Diff Viewer** | *Compare with Diff File A* / *Diff against open file* |

### Tab Menu (…)

Each tab has a small **…** button that reveals per-tab actions relevant to the instance type currently displayed:

- View Registration
- View Structured Report
- Set as Diff File A
- Compare with Diff File A
- Diff against open file (submenu listing all other open tabs)
- Trans-Move

### Attribute Detail Dialog

Double-clicking any attribute row in the attribute viewer opens a dialog showing:

- The full tag value, untruncated.
- For pixel-data tags: a rendered image with **Prev Frame** / **Next Frame** navigation (for multi-frame objects), a frame counter, and window center / window width controls.

### Diff Viewer

Side-by-side comparison of two DICOM instances. Differences are colour-coded:

| Colour | Meaning |
|---|---|
| Red | Attribute value differs |
| Green | Difference is expected (same attribute tag but intentionally different) |
| Gray | Attribute present in one file but absent in the other |

Sequence attributes can be expanded to see the differing nested items.

---

## Status Bar (bottom)

The status bar spans the full width at the bottom of the window.

| Position | Content |
|---|---|
| Left | Current status message — e.g. *Ready*, *Connecting…*, *Retrieving…* |
| Right | Active backend name — e.g. *Filesystem Backend*, *DIMSE Backend*, *DICOMweb Backend* |

---

## Dialogs

### Settings Dialog

Opened from **File → Settings…**. Controls application-level settings such as the log level. Changes take effect on the next launch.

### Connection Settings Dialog

Opened with the ⚙ button in the address bar. Allows detailed configuration per connection type:

- **DIMSE** — called AE Title, host, port, TLS toggle, JWT token
- **DICOMweb** — base URL, TLS, JWT token
- Connection history management (remove entries)

### Recent Items Dialog

Opened from **File → Open Recent…**. Lists recently opened local files with a search filter. Click an entry to reopen it.

### Trans-Move Dialog

Transfer or move DICOM objects to a destination AE. Operates at the scope from which it was launched (patient, study, series, or instance). Shows a progress indicator during transfer.

### TLS Certificate Trust Prompt

Appears automatically when the backend encounters an untrusted TLS certificate. Displays certificate diagnostics and asks whether to accept or reject the certificate for this session.
