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
| Search field | Optional patient name / patient ID filter applied when connecting (hint: *Search for Patient Name or ID…*) |
| 🔍 Connect button | Initiates the connection or filesystem scan |

### Supported Address Formats

| Format | Example | Protocol |
|---|---|---|
| DIMSE (plain) | `STORE@pacs.hospital.org:11112` | DICOM DIMSE |
| DIMSE with scheme | `dimse://STORE@pacs.hospital.org:11112` | DICOM DIMSE |
| DIMSE with TLS | `dimses://STORE@pacs.hospital.org:11113` | DICOM DIMSE over TLS |
| DICOMweb | `http://server/dicomweb` | DICOMweb (QIDO-RS / WADO-RS / STOW-RS) |
| DICOMweb TLS | `https://server/dicomweb` | DICOMweb over TLS |
| FHIR | `https://server/fhir` | FHIR (Patient / ImagingStudy — see below) |
| Local folder | `/home/user/dcm_files` or `C:\Users\me\DICOM` | Filesystem |
| Network share | `\\server\share\dicom` | Filesystem (Windows UNC) |

> **FHIR vs. DICOMweb:** FHIR and DICOMweb both use `http://` / `https://` URLs. The address bar defaults to DICOMweb for HTTP addresses; to browse a FHIR server, add the connection with its **Type** set to *FHIR* in the [Connection Settings dialog](#connection-settings-dialog). A FHIR connection browses **Patient** and **ImagingStudy** resources and automatically follows each study's referenced DICOMweb endpoint to retrieve pixel data.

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
| **F5** | Reload the smallest scope around the selection — the selected patient, or the selected study when a study, series or instance is selected |
| **Ctrl+F5** | Reload the whole tab, the same as the **⟳** button |

### Split View

The Tree View can show two trees at once, each on its own connection — for example a local folder beside a PACS.

- Open it with **View → Split Tree View**, the **◫** button at the left end of the browser tab strip, or **Ctrl+Shift+D**. The browser tab after the current one moves to the new pane; with only one tab open, the new pane starts with the connection picker. Choose **Split orientation** in the View menu to place the panes **side by side** or **stacked**, and drag the line between them to resize them.
- Each browser tab shows an icon for its backend: 🖧 DIMSE, 🌐 DICOMweb, 🔥 FHIR, 🗁 file system.
- Each pane has its own tab strip and **+** button. Right-click a browser tab and choose **Move to right pane** / **Move to left pane** (**Move to bottom pane** / **Move to top pane** when stacked) to move it to the other pane. If the view isn't split yet, **Move to right pane (split view)** splits it. A pane's last tab can't be closed or moved away.
- One pane is *focused* and shown with an outline. Click into a pane to focus it, or press **F6** to switch. The address bar, the **Actions** menu, **Ctrl+1…9** (which count the focused pane's tabs) and the Structure View drawer all follow the focused pane. Keyboard shortcuts in a tree (arrows, Enter, F5, Ctrl+F, F3) act on the pane under the mouse pointer.
- Closing the split (same menu entry, button or shortcut) moves the second pane's tabs (right, or bottom when stacked) back into the first one. Nothing is disconnected.
- The split, its layout and which tabs are in which pane are restored the next time the application starts.

#### Copying by drag and drop

While the view is split, drag a patient, study, series or instance from one pane and drop it anywhere on the other pane to **copy** it there, whatever the two connections are (folder, DIMSE or DICOMweb). The data keeps its own patient, study and series: it lands in the other archive under its own identity, not under the row you happen to drop it on. Nothing is ever deleted from the source.

- If the instance you drag is one of your Ctrl/Shift-click picks, all the picks are copied.
- **Hold Shift when you drop** an instance (or the picks) to copy everything it references as well, as **Select with references…** collects it: a dose brings its plan, the plan its structure set, the structure set its images. You can press or release Shift during the drag; the label shows *+ references* while it is held. The confirmation first collects the references, then shows how many instances and series will be copied and warns about references that are not available locally or belong to another patient; **Complete image series** decides whether a referenced image brings its whole series along. This works from a folder connection only, and only for instances and picks, not for patients, studies or series. A drop with references always asks, even into a folder where you turned the question off.
- While you drag, a label follows the pointer. The pane under it is outlined: in the accent colour when it accepts the drop, in red when it doesn't, with the reason on the label. A pane refuses when it is blank or not connected, shows the same archive as the source, is a folder inside the source folder (or the other way round), is a FHIR connection, or is a temporary extract of a zip file, and while another transfer is running.
- On release, a small popup asks you to confirm: **Copy** (or Enter) starts it, **Cancel**, Esc or a click elsewhere drops it. For a folder target you can tick **Don't ask again for folder targets**; turn the question back on under **Settings → Downloads → Drag and drop**. A remote archive always asks.
- Press **Esc** while dragging to cancel the drag.
- The copy runs in the Copy window, with the same progress and log as Send. Closing that window cancels the transfer. One transfer runs at a time: Send, Download and further drops are refused until it is done.
- A series or study that is still loading in the tree is copied whole: the archive is asked for its full list, not just the part shown so far.
- Afterwards the target tree catches up by itself: a watched folder through its folder watcher, a DICOMweb server with a change feed through its feed, and any other archive is asked about the studies just copied. A folder that is not watched shows the **●** marker instead; press **⟳** to see the copies.

#### Importing files from Explorer / Finder

Files, folders and `.zip` archives dropped on the window normally **open** (a file in its viewer, two files in a comparison, a folder or zip in a new tree tab). When the focused tree tab — or, in the split view, the other pane's tab — is connected to an archive or folder that can receive DICOM, the drop asks first:

- While you drag over the window, it says what a drop will do: *Drop to open*, or *Drop to open or import into ‹tab›*. The window can't tell which pane the pointer is over, so the import goes to the **focused** tab; pick the other pane's tab in the dialog.
- The dialog scans what you dropped in the background and shows what it found: *412 DICOM instances · 2 patients · 3 studies · 9 series · 17 other files skipped*. More than one patient is shown in the warning colour — check it before sending to a PACS. A zip is extracted first (*Extracting…*).
- **Open** (or **Enter**) does what the drop did before; its label says which (*Open in new tree tab*, *Open in viewer*, *Compare*). A drop the old rules can't open (three files, a folder and a file) has Open disabled.
- **Import** (or **Alt+I**) copies the instances into the tab chosen under **Import into**, once the scan has finished. It runs in the Copy window like a pane-to-pane drop and the target tree catches up the same way. Into a folder, the files are filed by that folder's own layout. Nothing dropped is moved or changed.
- A tab is offered but greyed, with the reason, when it can't take the import: not connected, FHIR, a temporary zip extract, a folder that already contains what you dropped (*Already in this folder*), a folder inside what you dropped, or while another transfer runs.
- **Cancel** or **Esc** closes the dialog and stops the scan. Dropping again replaces the dialog.
- Packet captures and MetaImage files are never imported: dropped alone they open as before, without asking. Non-DICOM files and `DICOMDIR` are skipped; an instance dropped twice is copied once.
- The same import without dragging: **File → Import Files into This Tab…** or **File → Import Folder into This Tab…**.

### Loading Indicators

A small animated spinner appears next to a study or series node while its children are being fetched from the backend. The browser fetches lazily — series are loaded when a study is first expanded, and instances when a series is first expanded. A spinner on a **patient** row means that patient is being reloaded (see below).

### Reloading One Patient

**Reload patient** (in the patient's context menu, its **kebab** button and the **Actions** menu, or **F5**) asks the archive about that one patient again and merges the answer into the tree in place. Studies that appeared are added, studies that are gone are removed, and everything else — your expanded nodes, your selection, and every series and instance list you have already loaded — is kept. **Reload study** does the same for a single study.

What gets re-read is bounded by what you already have open: the patient's study list always, and the series (and instances) only of the studies that are currently loaded. A collapsed study stays collapsed and is fetched when you expand it, as usual.

The status line reports what changed — *"Patient Doe, John: 1 study added, 1 study removed."* or *"Patient Doe, John is up to date."* If the query fails, **nothing is removed**: only an answer from the archive is evidence that something is gone.

On a **file system** connection the reload reconciles just that patient's folders rather than re-walking the whole root. If the index cannot narrow the folder down — a flat layout, for instance — the tree is refreshed from the index without a rescan, and the status line says so; press **⟳** to rescan the folder.

**⟳** is unchanged: it still means "re-ask the archive for everything", and it resets the tree.

### Remembered Archive Views

Reopening a remote archive shows its **last known patient and study list straight away**, marked *Cached view from 14:02 — updating…* above the tree, while the archive is asked for a current one in the background. You can browse, expand and open things in that list immediately; when the answer arrives the tree is reconciled in place, so your expanded nodes, your selection and anything you have already loaded are kept, and the marker disappears.

Only the **patient and study levels** are remembered. Expanding a study always asks the archive for its series, and every retrieval, open, send, delete and export goes to the archive as usual — nothing is ever opened out of the stored list. If a study has been removed since the list was read, expanding it comes back empty and says so.

Where the archive can answer *what changed* more cheaply than *list everything* — currently a DICOMweb server that offers a change feed — the update asks only that, and re-queries just the patients it names; the status line says what was checked. Where it cannot, which is most servers, the full query simply runs behind the list you are already reading. Either way a full query runs at least once every 24 hours (configurable), because no archive reports its changes perfectly.

**⟳** always means "ask for everything again": it uses nothing stored and is shortened by nothing stored. Press it whenever something looks wrong.

If a connection is set not to query on connect, the empty panel offers a **Show last known view** button, which paints the stored list without querying anything.

The list is kept on this computer, in `archive_tree.db` beside the other caches (`%APPDATA%\dicom_browser` on Windows, `~/.config/dicom_browser` on Linux), and it holds patient names, IDs, birth dates and study descriptions. Turn it off for a whole workstation under **Settings → Preview → Remembered archive views**, or for one archive with that connection's **Remember this archive** setting. Turning either off **deletes** what is already stored, it does not merely stop adding to it.

### Cached Images

For a slow archive — a remote PACS over VPN, a cloud DICOMweb endpoint, an archive that serves C-MOVE slowly — the browser can keep the images it has retrieved on this computer, so reopening a series, an RT bundle, a SEG or a dose comes from local disk instead of being transferred again. It is **off unless you switch it on twice**: once for the workstation under **Settings → Preview → Image cache**, and once for each archive with that connection's **Cache retrieved images on this computer** setting. File system connections are never cached; their data is already local.

What exists is always asked of the archive: opening a series still queries its instance list, and only the images it names are taken from the cache, the rest are retrieved as usual (a series that is mostly missing on a C-MOVE series-mode archive is moved whole, once). The log says how many instances of a series came from the cache. Only complete objects are stored — a header read never is — and a stored file that no longer reads is dropped and retrieved again. An instance opened in an attribute tab is stored exactly as the archive sent it (see [Hex Pane](#hex-pane)); images stored by earlier versions were re-encoded and are kept until they age out.

**Where and how much.** The cache lives in `%LOCALAPPDATA%\dicom_browser\cache` on Windows (deliberately not the roaming `%APPDATA%`) and in `~/.cache/dicom_browser` (or `$XDG_CACHE_HOME/dicom_browser`) on Linux; Settings can point it at another folder, for example a data drive. Changing the location does not move the cache: what is stored at the old location is deleted when you apply. The cache is bounded by a **size limit** (default 20 GB; whole series are dropped, least recently used first) and a **retention** (default 30 days, at most 365) counted from the last time an image was opened, not from when it was downloaded. Series opened in the last 15 minutes are never dropped. Files are named by a hash, so no patient or UID appears in a file name.

**What is deleted when.** *Clear image cache* in Settings deletes everything; switching the workstation setting off deletes everything; switching one connection's setting off, or deleting or re-addressing the connection, deletes that archive's share. Deleting instances through the browser removes them from the cache too, and so does a change-feed mark or a patient reload that finds a study changed. An archive that replaces an image under the same UID without any of these is not noticed: the old image is served until it ages out — use *Clear image cache* if that happens.

**Patient data at rest.** This stores complete images of remote patients on this computer, and the browser does not encrypt them. Where that is required, use the operating system's disk encryption (BitLocker, FileVault, LUKS). The cache is shared by every connection to the same archive and is not tied to the credentials used: a connection with narrower rights can be served an image that a wider one cached. Opening a series is still limited by what that connection's own instance query returns, but objects opened directly by UID (references, workspace restore) are not checked again. That is acceptable on a single-user workstation; do not enable the cache where several users with different rights share one.

### Change Marks

An amber **✚** next to a patient, study or series means that node differs from what you last saw: the server's change feed reported something there, or a reload found it. The mark is drawn on the deepest node that changed and on every node above it, so a collapsed patient still shows that something below it moved. Hovering a patient's mark explains that the patient can be reloaded to bring it up to date.

Expanding a marked node clears its mark, and clears the patient's once nothing below it is marked any more.

### Search Highlights

When a search is active, matching nodes are marked with a gold dot (●). The tree automatically scrolls to the selected instance after navigation.

### Reference Expansion

Instances fetched from a filesystem backend expose a **References** child node. Expanding it shows two sections:

- **↗ Referencing** — UIDs this instance references (links to other objects). Available instances are shown in green; missing ones in gray. Double-click an available entry to navigate to it.
- **↙ Referenced by** — UIDs of other instances that reference this one.

---

## Structure View Panel (centre)

The centre panel displays structured information about the currently selected node. Its contents are split across tabs shown in a strip at the top of the panel; the tabs share the panel's space, so switching between them keeps the other tab's contents intact.

- **Attributes** — always present; shows the DICOM attributes of the selected tree node.
- **RT Bundles** — appears once **View RT Data** has been run in this browser tab. Its ✕ closes the tab and discards the loaded bundles.
- **Series** — appears once **Series Overview** has been run in this browser tab. Its ✕ closes the tab, stops any thumbnail fetching and discards the overview.

Each browser tab has its own Structure View tabs, so RT bundles and series overviews loaded from one archive stay with that archive's tab.

### Attributes Tab (default)

Shows the DICOM attribute tree for the selected instance or query result:

- A filter field at the top lets you search by tag or keyword. Matching text is highlighted in the results.
- Attributes are shown in a scrollable table with Tag, Name, VR, VM, and Value columns.
- Sequence attributes can be expanded to reveal nested items.
- **Embedded XML** — attributes that contain well-formed XML (e.g. text VRs such as ST/LT/UT, or binary VRs such as OB/OW) are detected automatically and can be expanded as a nested tree, just like a sequence. See [Tools → XML Data View](tools.md#xml-data-view).
- Double-click a row to open the **Attribute Detail** dialog with the full, untruncated value. For pixel-data tags this renders the image with window/level controls.
- Right-click a row for value actions such as copying the value, or **Lookup SOP Class** — which opens the matching Information Object Definition in the DICOM standard for an instance's SOP Class UID. See [Tools → SOP Class Lookup](tools.md#sop-class-lookup).

### RT Bundles Tab

Opened by **View RT Data** from a patient or study context menu. Groups RT objects into _bundles_ (one bundle per treatment plan). The panel is laid out like the [Series tab](#series-tab) and carries the same controls:

- The header names the **patient and patient ID**, with the scope — *All studies*, or the study the bundles were loaded from — beneath it. **↻** rescans the scope, re-reading every RT object instead of trusting the cache.
- **Filter** narrows by bundle label, plan label or name, structure set label, or dose comment / type / summation type. **Sort** by *Date* or *Name*, and the **↓ / ↑** button flips the direction. A bundle's date is its RT Plan Date, falling back to its Structure Set Date; a bundle with neither (a dose-only bundle, since RTDOSE carries no date) sorts last either way.
- The **view** drop-down in the panel's header switches between **Grid** and **Details List**. **Grid** shows one card per bundle, each with a rendered **preview**: the dose slice through the grid's maximum — not the geometric middle, which is often air — in the same wash palette the MPR viewer uses, with the structure set's ROI outlines drawn over it in their own display colours. A bundle with a structure set but no dose gets the outlines alone. A translucent strip along the bottom carries a ✓ when Plan, Structure Set and Dose are all present, plus a **P / S / D** badge per component (dimmed when missing, `D×3` when the bundle carries several doses). Below the image are the plan label, then the **RT Plan Name** (300A,0003) with the number of treatment beams — the planning system's own name for the plan, shown when it differs from the label the card is titled with — then the date and the ROI / dose counts. *n Tx beams* counts the beams the plan's fraction groups deliver, so setup beams are left out; a plan without fraction groups shows no count.
- **How the bundles are found.** For each series with new RT objects, the archive is first asked, in one more instance query, which plan, structure set and dose belong together. What it answers completely is used without retrieving the object at all; the first answer of each kind is checked once against a real read of that object, and an archive whose answers do not match is not asked again. Everything else is retrieved as before — on a C-MOVE archive the whole object, elsewhere only its header. The connection's **RT metadata** setting switches the query off. The log line *N resolved by query, M by retrieve* says which way a run went.
- Previews are drawn from the dose grid and contours. Where the sweep already received them (a C-MOVE retrieve transfers the whole object) they are rendered on the way past; otherwise each card's anchor dose and structure set are fetched in the background after the bundles are shown, pausing while a viewer loads from the same archive. The same background pass reads every plan and structure set whose contents the ☰ tree does not have yet (*Fetching previews and details…*). Previews are cached with the scan metadata. A bundle whose preview could not be rendered (a compressed dose grid, say) falls back to the status box with the badges in it. **↻ Rescan** re-renders them, and also has the archive's query answers checked again.
- **Details List** is the stacked view: each bundle is a collapsible row with a **View** button on its header, and unfolds into a tree:
  - **Dose** — always shown at once: summation type, dose type and comment, then the grid size (columns × rows × frames), its spacing and the dose units. A bundle with several doses lists them under **Doses (n)**, plan doses first; ● marks the one loaded first when the bundle is viewed, and a note says whether several plan doses are disjoint tiles (summed) or overlap (chosen in the viewer). Beam doses are named by their beam once the plan's contents are in.
  - **Plan** — label, name and date; unfolds into **Dose References** (number, type, description, prescription or maximum dose, and the ROI it names — click the ROI to jump to it under Structures; ⚠ marks an ROI number the structure set does not define) and **Beams** (gantry angle, or start → stop and direction for an arc, collimator, couch, control points, meterset and energy; setup beams are greyed). The header adds the planned fractions and beam count.
  - **Structures** — label, ROI count and date; unfolds into the ROIs with their display colour, number, name and interpreted type, ordered body outline → targets → organs → others, each target marked with the dose reference that prescribes to it. More than 30 ROIs are grouped into *Targets*, *Organs* and *Other*.
  - The Plan and Structures branches unfold once their contents have been read. These are collected with the previews in the background (see above), so on a first open the branches stay greyed with a spinner until they arrive; afterwards they come from the cache. A branch that stays greyed could not be read — **↻** tries again.
  - Each branch's **⋮** offers **View** and **Open attributes** for that object.
- In grid view, **double-click a card** to open the bundle, and **⋮ in the card's lower-right corner** (or right-click the card) for View plus **Open attributes** of each component.
- **Clinical baselines.** Some planning systems export a plan's result without the standard RT objects: the plan itself is private, the dose is a **Parametric Map** (modality `RT`, values in Gy), the structures are **segmentations** (SEG), and a **Key Object Selection** (*ClinicalBaselines*, title *Clinical Baseline*) ties them together with the registrations and image sets. Each such KOS that references a dose map becomes a bundle marked **Baseline**, titled with the document title and its date (*Clinical Baseline 2026-05-12 10:48*). It never gets a ✓ — the plan cannot be shown — and its card carries **KO / SEG / D** badges instead of P / S / D.
  - Only the newest version of a baseline is listed; a baseline whose plan dose differs (an earlier treatment) is a bundle of its own. If the same treatment is also exported as RT Plan / Structure Set / RT Dose, that forms its own bundle beside the baseline; the two are never mixed.
  - The tree shows the dose maps (*RTPLAN_DOSE*, and the doses of earlier treatments a retreatment references), how many small *DVH dose volumes* the planning system made for its own DVHs (not used — the viewer computes DVHs from the plan dose), the segmentations, the image sets, and a greyed *Plan* line.
  - **View** opens the image set that shares the dose's frame of reference (the planning CT) with the dose over it; without one, the dose itself is the image. Segmentations and doses in another frame of reference (an MR, say) are moved onto it through the baseline's registrations. Anything no registration reaches is **not shown** — a banner names it — rather than drawn in the wrong place; in the dose selection such a dose is greyed out. The other image sets are offered as alternate backgrounds, as for any KOS.
  - Key Object Selections are only read when the patient has a dose Parametric Map, so archives without baselines are queried exactly as before.
- Switch to the **Attributes** tab to read attributes without losing the bundles; close the tab with ✕ to discard them.

### Series Tab

Opened by **Series Overview** from a patient or study context menu. Shows every series in that scope as a card — thumbnail, modality and series number, description, date and time, and instance count — sorted **newest first**. The header names the **patient and patient ID**, with the scope — *All studies*, or the study the overview was opened on — beneath it.

- The thumbnail comes from the **middle instance** of the series (and the middle frame of a multi-frame instance), so it shows representative anatomy rather than the first slice.
- Series that carry no pixel data — RTSTRUCT, RTPLAN, RTDOSE, SR, KOS, REG, SEG, presentation states — are hidden by the **Images only** default. With it switched off they are listed with their **modality as a glyph** instead of an image, and are never retrieved.
- **Double-click a card** to open the series. An image stack opens in the **MPR viewer**; every other modality is routed to its own viewer by the same dispatcher the tree uses. A single click selects the series in the browser tree.
- **⋮ in the card's lower-right corner** (or right-click the card) opens the same menu as right-clicking the series in the tree — View, Search, Trans-Move, Create DicomLocator, Extract Data, Create Zip file, Delete.
- Opening the overview loads each study's series into the browser tree as it queries them, so these actions work on studies you never expanded.
- The header shows progress (`42 / 310 thumbnails`) while thumbnails are being built, with a **Stop** button; **Resume** picks up where it left off. Stopping only halts thumbnail fetching — the series list keeps loading.
- **Images only** is on by default, so the overview shows imaging; switch it off to list RT objects and documents alongside. **Filter** narrows by modality or description; **Group by study** adds a heading per study — its description and date — instead of one flat list; it is offered in the Grid and Details List views only.
- **Sort** by *Date* (series date and time, falling back to the study's) or *Name* (series description, falling back to the modality); the **↓ / ↑** button flips the direction. Series whose date cannot be read sort last in both directions rather than pretending to be the oldest.
- The **view** drop-down in the panel's header switches between **Grid**, **Details List**, **Registrations** and **Timeline** (the RT Bundles panel offers the first two). The view a patient opens in is set under **Settings → Series Overview**. **Grid** is the card view above; **Details List** puts one series per full-width row — a small preview, then modality, number and instance count, the description, and the date — which stays readable when the panel is narrow. Double-click, single click and the ⋮ menu work the same in both.
- Hovering a card shows the full description, the instance the preview came from, and the Series Instance UID.
- **Registrations** shows how the series are related by Spatial Registration (REG) objects. Every group of registered series is drawn as an indented tree with its **newest series at the root**, so a chain, a star and a circle all read top-down. Each link carries a chip: **REG** for a rigid registration, **DEF** for a deformable one (drawn with a dashed line), or `2×` when several registrations relate the same pair. The arrow points from the series that is transformed to the one that defines the registered frame of reference — ↑ means the lower series was registered onto the one above. The sides are named as in IHE-RO: for a rigid registration (MMRO-III) the arrow runs from the **secondary** to the **primary** image set, for a deformable one (DRRO) from the **source** to the **registered** image; the hover text names each side this way. A link that would close a circle is listed under its row as *↺ also* instead of being drawn across the tree. Hover a chip for the registrations behind it; click it to open one in the Registration viewer. Series without any registration follow as cards under **Not registered**. A group is shown whole whenever any of its series matches the filter.
- The REG objects are retrieved in the background once the series list is complete, and cached with the thumbnails, so they are read only once. When a registration names only a Frame of Reference for one side (no images), it is linked to every image series in that frame, which costs one instance header per image series. Registrations relating more than two image sets, or whose primary and secondary (deformable: registered and source) sides cannot be told apart, are not linked; the header counts them as *registration problems*, with the reasons on hover.
- **Timeline** puts the patient's studies on a vertical time axis, **newest on top** (the ↓ / ↑ button puts the oldest on top instead; the timeline is always by date, whatever the sort key). Each study is one entry: its date, modalities, description and series count. Click the entry to list its series as ☰ rows (with their ⋮ menu), or click again to fold them away. The RT bundles from the right half appear as orange ◆ markers at their plan date (or structure set date; a baseline at its KOS date). Click one to select its bundle: the bundle is outlined in the RT Bundles panel and scrolled into view. Double-click a marker to open the bundle. Clicking a bundle card selects it in the same way, and its marker is outlined too. Bundles that carry neither date (dose only) are counted under **Undated**, together with any study without a date.
- The combo in the header sets how much each study shows: **Detailed** (every study expanded to its series), **Normal** (a strip of thumbnails per study) or **Compact** (one line per study); the density a patient opens with is set under **Settings → Series Overview**. The axis is not to scale: entries are evenly spaced whatever the time between them, every entry shows its date, and the labels between entries (`6 wk`, `3 mo`) show the interval; the axis itself marks only the turn of the year. A pause much longer than the usual rhythm is marked by a break in the axis, labelled *… 4 y without data*. Once you have scrolled down, the year at the top of the view stays visible in the top-left corner.

Thumbnails are cached on disk and shared by every connection to the same archive, so opening the same patient again is immediate. The cache is refreshed automatically: the series list is re-queried every time the overview is opened, new series appear with fresh thumbnails, and a series that has grown since its thumbnail was made is rebuilt. Cache size and thumbnail size are configurable under **Settings → Preview**, which also has a **Clear preview cache** button.

---

## Viewer Panel (right)

The right panel hosts one or more viewer tabs. Tabs are added as instances or series are opened and can be closed with the ✕ button on each tab.

### Patient Tabs

Viewer tabs are grouped by patient: the strip above the viewer tabs has one tab per patient whose objects are open, so opening a second patient's series never mixes it into the first patient's tabs.

- The tab is labelled with the **patient name**; hovering it shows **ID**, **DOB** and **Sex**.
- Selecting a patient tab shows that patient's viewer tabs and returns to the one you last had open there.
- The ✕ on a patient tab closes **all** viewer tabs of that patient. *Close all other tabs* in a viewer tab's menu is likewise limited to the patient on screen.
- Right-clicking a patient tab offers *Close all tabs of this patient* and *Export this Patient (.dwz)…*, which bundles that patient's tabs plus every DICOM file they need into a self-contained archive (see [Workspaces](menus.md#workspaces-menu)). Not offered on **Misc.**, which is not one patient.
- **Misc.** is the trailing tab for everything that belongs to no single patient — most importantly a diff between instances of two *different* patients, plus the FHIR notifications view. An object opened before its patient is known (a deep link, a restored workspace) appears here and moves to its patient tab once it has loaded.
- The ✕ at the right-hand end of the patient strip hides the whole Viewer panel (re-show it from **View → Viewer**). With nothing open at all, the strip is the plain **Viewer** title tab.
- **Ctrl+Tab** / **Ctrl+Shift+Tab** cycle the viewer tabs of the patient on screen.

### Tab Types

| Tab | Opened by |
|---|---|
| **Attribute Viewer** | Double-clicking an instance; *View DICOM attributes* context menu |
| **MPR Viewer** | *View Series* on an image series (or the modality's own view entry — *View Segmentation*, *View RT Structure Set*, *View Dose*, …); loading an RT dose/structure set |
| **Structured Report** | Double-clicking an SR instance ([details](viewers.md#structured-report-viewer)) |
| **Dose Reference** | *View Dose References* on an RT Plan ([details](viewers.md#dose-reference-viewer)) |
| **Diff Viewer** | *Compare with Diff File A* / *Diff against open file* |
| **Extract Data** | *Extract Data…* on a study or series ([details](tools.md#data-extraction)) |
| **Create ZIP** | *Create Zip file…* on any tree node ([details](tools.md#zip-archives)) |
| **MLC Viewer** | *View MLC Leaves* on an RT Plan ([details](viewers.md#mlc-viewer)) |
| **DICOM Trace** | *Tools → DICOM Trace*, or opening a `.pcap` / `.pcapng` file; filed under **Misc.** ([details](dicom_trace.md)) |

### Tab Labels

A tab is named after whatever identifies its object to a human, which depends on the SOP Class. Hovering the tab shows the rest: an information line (where the object has one) above the SOP Instance UID — or, for a file opened directly from disk, the file name.

| Object | Tab label | Tooltip (1st line) |
|---|---|---|
| Images | Modality + Instance Number, e.g. *CT #42* | Series Description |
| RT Structure Set | Structure Set Label | Structure Set date/time |
| RT Plan | RT Plan Label | RT Plan date/time |
| RT Dose | Dose Comment, else Series Description | Dose Type |
| Spatial Registration | Content Label | Content Description, Content date/time |
| Segmentation | Segment Label of the first segment | Content date/time |
| Structured Report / KOS | Report title | Content date/time |

While an instance is still being retrieved the tab shows its modality; the descriptive label appears once the object has arrived. An object that lacks its identifying attribute falls back to modality plus the tail of its SOP Instance UID (e.g. *RTSTRUCT …98765432*), which keeps sibling tabs apart.

### Tab Menu (…)

Attribute and Structured Report tabs have a small **…** button that reveals per-tab actions relevant to the instance type currently displayed. Modality-specific entries appear only when applicable:

- View Registration *(Spatial Registration)*
- View Structured Report *(SR)*
- View MLC Leaves *(RT Plan)*
- View Dose References *(RT Plan)*
- Set as Diff File A
- Compare with Diff File A
- Diff against open file (submenu listing all other open tabs — including other patients', which is how a **Misc.** diff is made; entries are then suffixed with their patient)
- Trans-Move

### Attribute Detail Dialog

Double-clicking any attribute row in the attribute viewer opens a dialog showing:

- The full tag value, untruncated.
- For pixel-data tags: a rendered image with **Prev Frame** / **Next Frame** navigation (for multi-frame objects), a frame counter, and window center / window width controls.
- A **Hex** tab: the element's bytes exactly as stored — tag, VR, length and value, nothing decoded — with its file offset, the encoding and the length field. Header bytes are coloured as in the hex pane below; nested item and delimiter headers inside a sequence are coloured too. It works for every instance view that has the instance's bytes (see below), remote instances included.

### Hex Pane

The **🔢 Hex** button at the end of the search bar of an instance view opens a pane below the attribute tree showing the **whole instance** byte by byte: offset, 16 bytes in hex, and their ASCII. It is off by default, per tab, and can be resized by dragging its top edge. While it is open, an RT Plan's Beam Overview and an RT Structure Set's ROI Overview are hidden; closing the pane brings them back.

Where the bytes came from (file path or connection, transfer syntax, size), any warnings and the colour legend are shown in an info panel on the pane's right. The **☰** button at the right end of the selection line folds it away and back; it is open by default.

- **Tree → hex.** Selecting a row selects that element's bytes and scrolls to its first byte; selecting several rows selects from the first element's start to the last element's end.
- **Hex → tree.** Clicking a byte selects the row of the element it belongs to, expanding the sequences above it. The byte selection stays as clicked. Bytes of the file meta group, the preamble and `DICM` have no tree row.
- **Selecting bytes.** Drag over the hex or the ASCII column (shift+click extends); the selection is marked in both. *Copy hex* / *Copy ASCII* or Ctrl+C copy it (up to 1 MiB), as hex or as text depending on the column it was made in. Ctrl+C belongs to whichever was clicked last, the tree or a hex view.
- **Colours.** Tag, VR, reserved bytes and length of each element header; the preamble, `DICM`, sequence item headers, item and sequence delimiters, and fragment headers of encapsulated pixel data (the Basic Offset Table's included) each have their own colour; value bytes are uncoloured. A file whose structure cannot be read from some offset on is shown whole, with the offset and the reason; bytes after it are not coloured.

**Where the bytes come from** (shown in the pane's header line):

| Source | Bytes shown |
|---|---|
| Folder connection, local file | The file on disk. It is read only once the pane (or a detail *Hex* tab) is opened, and only the parts scrolled to; a 1 GB multi-frame costs a few MB of memory. |
| DICOMweb (Part-10) | The response body as received (a gateway's multipart wrapper removed). |
| DIMSE C-GET / C-MOVE | The data set exactly as received. DIMSE carries no file meta group, so the preamble and meta group in front of it are built locally — the header line says so. |
| Image cache, *as received* | The bytes the archive sent, as stored. |
| Image cache, *re-encoded* | Images cached by an earlier version, which stored a re-encoding of the parsed object: the bytes may differ from what the archive sent. They age out normally. |
| DICOMweb (DICOM JSON) | None: the instance never arrived as DICOM bytes. The *Hex* button is disabled. |

**Large values of remote instances** are not kept whole: every value larger than 1 MiB (typically Pixel Data) keeps only its first 64 KiB and the rest is shown as one row, *… 48.2 MB of (7FE0,0010) not kept*. Every header and every offset — also after the cut — is exact. Copying a selection that spans a cut copies only the kept bytes. Open the instance from the image cache (second open with the cache on) to see it whole.

**Unsaved edits** are not in the bytes: the pane then says that it shows the file on disk. Saving reloads the pane with the bytes just written. Trace views and the diff viewer have no hex pane.

### Editing Attributes

Editing is meant for testing and correcting data, by someone who knows the standard. It writes exactly what you enter and nothing else.

**What can be edited.** Only instances opened from a **folder connection** (filesystem backend). Instances from DIMSE, DICOMweb or FHIR archives, files dropped onto the window, and tabs restored from a workspace are read-only; the viewer says why. Open the folder as a connection and reopen the instance from its tree to edit it.

**Edit mode.** Click **✏ Edit** in the attribute tab's header. Edits stay in memory until saved; the header shows **Undo** / **Redo** (Ctrl+Z / Ctrl+Y), the number of pending changes, **Save** (Ctrl+S), **Save As…** and **Revert**. Values with pending edits are tinted orange. In edit mode, double-clicking a value opens the edit panel instead of the detail dialog.

Right-click a row for the edit entries:

| Row | Entries |
|---|---|
| Attribute | Edit value…, Insert attribute here…, Add sequence here…, Empty value, Delete attribute; for binary values also Export value… and Replace value from file… |
| Sequence | Add empty item, Insert attribute here…, Add sequence here…, Delete sequence |
| Sequence item | Insert attribute in this item…, Add sequence in this item…, Insert item before/after ▸ (copy with values · copy with values stripped · empty item), Move item up/down, Delete item |

A stripped copy keeps every attribute with an empty value, and each nested sequence keeps one stripped item as a template of its shape.

**The edit panel** shows the tag, VR and value. Multiple values are separated by `\`. Numeric VRs (US, FL, AT, …) are stored as numbers, not text. Binary values up to 64 KiB can be edited in **Dec** or **Hex**; OB/UN values that hold an XML/JSON/YAML document can be edited as **Text**, and must still parse as a document. A value that cannot be encoded at all (letters in a US, text the data set's character set cannot represent) blocks *Apply*. Everything else — a malformed date, an over-long string, a lowercase CS, a private tag without its Private Creator — is shown as a warning and saved as entered.

**What is never changed for you.** No UID is generated or propagated. The file meta group (0002) is written exactly as read, even after you edit SOP Instance UID. No Private Creator, character set or MIME type is added or adjusted. Files are never moved or renamed.

**Larger binary values** (Pixel Data, Encapsulated Document, anything over 64 KiB) are exported to a file and replaced from one. *Export value…* works in read-only tabs too; encapsulated Pixel Data is exported one file per fragment. Replacing native Pixel Data with a file of the wrong size gives a warning and is accepted. Replacing encapsulated (compressed) Pixel Data is not supported.

**Saving.** *Save* overwrites the file the instance came from; *Save As…* writes a new file and leaves the original untouched — the tab then edits the copy. With **Settings → General → Review changes before the attribute editor writes a file** (on by default) a list of the changes is shown first. If the file changed on disk since it was opened, you choose between overwriting it, reloading it (discarding your edits) and cancelling. Closing a tab or the application with unsaved edits asks first.

After a save, every browser tree showing that folder is updated (an instance whose Patient ID or Study/Series Instance UID was edited moves to its new place), cached RT bundle and thumbnail data for the affected studies is dropped, and other open tabs that show the changed data say so — reopen them to see the change.

**Same SOP Instance UID twice.** A *Save As* into the same folder without changing SOP Instance UID leaves two files with one UID. The tree shows one entry for them: the most recently written file. The save review warns about this.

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
| Right | **Audit** badge, only while [ATNA mode](#atna--audit) is on or audit messages are still waiting: grey when all is well, orange (*Audit: n queued*) while messages wait for an unreachable repository, red (*Audit: n dropped*) once any were dropped because the queue was full. Its tooltip names the repository state |

---

## Dialogs

### Settings Dialog

Opened from **File → Settings…**. Application-level settings, grouped in tabs along the left edge: **General** (log level and log folder, splash screen, tab bar position, FHIR webhook port), **Downloads** (download store layout), **Query** (query check-in interval, C-FIND character set), **Image** (interpolation, orientation figure, cursor readout, missing-slice filling), **Preview** (Series Overview thumbnails and caching, remembered archive views, and the [image cache](#cached-images)), **Series Overview** (the view and timeline density a patient's Series Overview opens with), **Contour**, **Dose**, **3D** (surface smoothing and the bone surfaces — see [3D Pane](mpr_viewer.md#3d-pane)), **Text Colors**, **ATNA / Audit** (below) and **Telemetry** (optional export of the log and operation traces to an OpenTelemetry collector). Most changes apply immediately to open viewers; the log level and Telemetry take effect on the next launch.

**Store layout (Downloads).** On the **Downloads** tab, sets the folder structure the tree's [**Download…**](context_menus.md#download) action writes: *Patient / Study / Series folders* (default), *Patient folder*, or *Flat (all files in root)* — the same three choices a file system connection offers, using the same naming. It applies to every download, including one into a folder that is also a saved connection; a connection's own **Store layout** (below) governs data *sent* into that connection, not downloads.

#### ATNA / Audit

For sites that run an IHE ATNA audit trail. With **ATNA mode** ticked, the browser records who queried, retrieved, stored or exported which patient's data, and sends these audit messages to the site's Audit Record Repository. It also connects only to archives over mutually authenticated TLS:

- a DIMSE connection needs *DIMSE over TLS* and a client certificate. With C-MOVE, the archive must also push its instances over TLS with a client certificate of its own; the browser's listener presents this connection's certificate to it, so that certificate must be valid for server authentication too;
- a DICOMweb or FHIR connection needs an `https://` address and a client certificate;
- FHIR subscriptions are not monitored (the webhook listener stays closed).

A connection that does not qualify is refused with a message saying why; the [Connection Settings dialog](#connection-settings-dialog) shows the same message above its edit form. Folders are not affected.

The page holds:

- **Transport:** *Syslog over TLS* (the usual choice), *Syslog over UDP* (unprotected, for repositories that only listen on UDP), or *OTLP/HTTP to a collector* (for sites whose OpenTelemetry collector forwards the messages; not an IHE transport).
- **Repository host** and **Port** for syslog, or the **Collector endpoint** (an `https://` URL) for OTLP.
- **Client certificate** and **key**: the identity presented to the repository, as for connections.
- **Audit source ID**, **Enterprise site ID**, **Syslog MSGID** and **Queue limit**; the defaults suit most repositories.

Problems with the settings are listed in orange under the fields while ATNA mode is on. **Test** sends one test message with the settings as entered, applied or not, and reports the result. The line at the bottom shows the audit trail as it runs now: whether ATNA mode is on, whether the repository is reachable, and how many messages are queued.

Messages are kept in `audit_queue.db` in the configuration folder until the repository has them, so an outage loses nothing; the file names patients. If the repository stays unreachable until the queue limit is reached, the oldest messages are dropped, the status bar badge turns red, and the drop is reported to the repository once it is back. Switching ATNA mode on or off, and changing these settings while it is on, is itself recorded. The full list of recorded events is in the [IHE Integration Statement](ihe-integration-statement.md).

### Connection Settings Dialog

Opened with the ⚙ button in the address bar. Three tabs down the left edge, laid out like the Settings dialog: **Connections** (the saved-connection list and its add/edit form), **Push Destinations**, and **TLS certificates**.

**Per-connection fields** (Connections tab):

| Field | Applies to | Description |
|---|---|---|
| **Type** | all | *DIMSE*, *DICOMWeb*, *FHIR*, or *File System* |
| **Name (optional)** | all | Custom display label for the connection |
| **Address** | all | Server address or path (hint text varies by type) |
| **Remember this archive** | DIMSE / DICOMWeb / FHIR | What this connection may keep between sessions: *Show last view, then update* (default), *Update faster, but store nothing*, or *Always query in full*. See below. |
| **Image cache** | DIMSE / DICOMWeb / FHIR | *Cache retrieved images on this computer*: keep this archive's retrieved images locally so they open without being downloaded again. Off by default, and only available while the image cache is enabled in Settings. Switching it off deletes this archive's cached images. See [Cached Images](#cached-images). |
| **Store layout** | File System | Folder structure used when data is *stored into* this folder: *Patient / Study / Series folders* (default), *Patient folder*, or *Flat (all files in root)*. See below. |
| **Watch folder** | File System | Notice changes made to the folder by other programs while it is open in a tab: *Watch for changes* (default), *Poll* with an interval, or *Off*. See below. |
| **RT metadata** | DIMSE / DICOMWeb | How the [RT Bundles tab](#rt-bundles-tab) learns which RT objects belong together: *Ask by query, retrieve where needed* (default) or *Always retrieve*, the behaviour of earlier versions. Below it, what the archive's answers were found to be for plans, structure sets and doses (*verified*, *not supported* or *not yet checked*); **Re-check** forgets that, so the next RT Bundles overview checks again. |
| **Instance encoding** | DICOMWeb | How images and other objects are transferred when retrieving and sending: *Binary (application/dicom)* (default) or *JSON + bulk data (application/dicom+json)*. Shown for send-only targets too. See below. |
| **JWT token (optional)** | DIMSE / DICOMWeb / FHIR | Bearer token sent as `Authorization: Bearer …` (and via DIMSE User Identity for DIMSE) |
| **Retrieve method** | DIMSE | *C-GET (default)* or *C-MOVE*. C-MOVE reveals **Local Move AET** and an optional **Local Move port** for the local receiver. |
| **Retrieve mode** | DIMSE | *Series C-GET (default)* or *Parallel instance C-GET*; with C-MOVE, *Series C-MOVE (default)* or *Parallel instance C-MOVE*. With *Series C-MOVE*, a whole series (opened, exported, or all referenced by a structure set) is one series-level request, while a single object such as an RT Dose is fetched on its own, never with its series. *Parallel instance* fetches everything image by image, up to **max associations** at once. |
| **DIMSE over TLS** | DIMSE | Enables TLS; reveals an optional **TLS server name** for certificate validation and the client-certificate fields below |
| **Client certificate (optional)** | DIMSE / DICOMweb / FHIR | Path to a PEM certificate chain (leaf first) presented when the server asks for one (mutual TLS), with a **Browse…** picker and **✖** to clear. The subject and expiry date of the selected certificate are shown beneath the field, or an error if it cannot be read. |
| **Client key (optional)** | DIMSE / DICOMweb / FHIR | Path to the PEM private key. Leave empty when the key is in the certificate file (combined PEM). Encrypted keys and `.pfx`/`.p12` archives are not supported — convert them with `openssl` first. |
| **Expert settings** | DIMSE | Collapsible: calling AE title, connect/response timeouts, max PDU length, transfer PDU length, max associations |

**Store layout (File System).** When the browser writes into a folder connection — a
**Send** in Direct mode, for example — the default layout files each instance as
`<patient-id>_<patient-name>/<study-date>_<study-description>_<id>/<modality>_<series-description>_<id>/<sop-uid>.dcm`,
the same structure the **Create Zip file…** export produces. A component with no
usable text falls back to the corresponding UID, and each one is shortened to 64
characters so the path stays within the Windows limit.

The short `_<id>` on the study and series folders is derived from that object's
UID. It is what keeps two studies recorded on the same date with the same
description — or two series with the same modality and description — in separate
folders instead of merged into one. It is stable, so re-sending the same data
lands in the folder it is already in. The patient folder carries no such suffix
unless its Patient ID contains characters that are illegal in a folder name.

The setting affects **newly stored files only**. Files already in the folder are
left exactly where they are and are still found when reading, because folders are
scanned recursively and the index records each file's own full path — so a folder
may freely hold both flat and nested files. Choose *Flat* to keep everything
directly in the root.

**Remember this archive (remote connections).** Governs whether this archive's patient and study list is kept on this computer between sessions — see [Remembered Archive Views](#remembered-archive-views) for what that does.

- *Show last view, then update* (default) — the full behaviour: the stored list appears at once and is brought up to date behind you.
- *Update faster, but store nothing* — no patient data is written to disk at all. Connecting is a full query, exactly as with *Always query in full*: with nothing stored there is no list to show first. What this adds is that the archive's change feed resumes where the last session left off, so a change made while the browser was closed still marks its patient. It is for a site that forbids patient data at rest, not a middle ground for speed.
- *Always query in full* — remember nothing; every connect queries the archive completely, as before this feature existed.

Switching a connection away from *Show last view, then update* **deletes** that archive's stored list immediately. A file system connection has no such setting: its own folder index already serves the same purpose.

**Instance encoding (DICOMWeb).** Searching always uses JSON; this setting only
governs how whole objects travel. *Binary* transfers each object as the DICOM file
the archive stores, and works with most servers. *JSON + bulk data* transfers an
object's attributes as JSON and its pixel data (and other large binary values)
separately — for servers or gateways that do not serve or accept
`application/dicom`. It also makes loading just an object's header cheap: an RT
Dose's grid description arrives without its pixel data.

The browser never switches encoding by itself. If the server refuses the selected
one, the transfer fails with an error that says so; change the setting and try
again. The **Capabilities** dialog warns when the server lists media types for
retrieve or store and the selected one is not among them.

Objects retrieved as JSON are rebuilt, so they are equivalent to what the archive
stores but not byte-identical:

- Decimal and integer strings may be re-formatted (`1.50` becomes `1.5`) — same
  value, different text. The DICOM diff view shows these.
- Private attributes the server only knows as `UN` arrive as raw bytes.
- The file meta information (implementation class UID, transfer syntax) is the
  browser's, not the archive's; files saved with *Download to folder* are valid
  but not byte-identical to the stored ones.

**Watch folder (File System).** While a folder connection is open in a tab, the
browser can notice files that other programs add, change or remove and bring both
its index and the tree up to date, without a full re-scan and without collapsing
what you have open: patients and studies appear and disappear in place, and your
expanded nodes, your selection and any series you have already loaded are kept.
If an update cannot be applied, an amber dot appears next to the **⟳** button
instead — press it to reload.

*Watch for changes* uses the operating system's own notification mechanism, which
costs almost nothing. It has one important limitation: on Linux and macOS the
kernel only reports activity on the local machine, so writes made by **another
computer** to a network share are never seen. Use *Poll* for those — it re-reads
the folder tree on a timer instead, which always works but does the full walk
every interval, so keep the interval high on a large archive. *Off* disables
watching entirely; the **⟳** button still works.

**Per-connection actions:** **🔔 Echo** (test connectivity — C-ECHO for DIMSE, capability/metadata fetch for DICOMweb/FHIR, path check for filesystem; result shown as ✓ / ✗ / ⚠), **✏ Edit**, **🗑 Delete**.

**📋 Query Capabilities** *(DICOMweb)* — reports the server's HTTP status, supported services (QIDO-RS / WADO-RS / STOW-RS / SEND-RS), MIME types, and QIDO-RS query parameters.

**Push Destinations** tab — the saved push targets used by the Send dialog's Server Push mode:

- **AET** entries — a DIMSE AE Title (for C-MOVE server push). Add with **+ AE Title**.
- **URL** entries — a DICOMweb URL (for SEND-RS server push). Add with **+ DICOMweb URL**.

**TLS certificates** tab — the global trust store shared by every TLS connection: shows the trusted-CA bundle location and certificate count, with **Import PEM/CRT** to add certificates and **Clear local trust store** to reset.

### Recent Items Dialog

Opened from **File → Open Recent…**. Lists recently opened local files with a search filter. Click an entry to reopen it.

### Send / Trans-Move Dialog

Opened from **Trans-Move…** at any tree level (the window is titled **Send**). Transfers the objects subordinate to the launch scope (patient, study, series, or instance) to a destination. It offers two transport modes:

| Mode | Description |
|---|---|
| **Direct** | The browser retrieves each object from the source and stores it to the target. Enter a **Target address** (`AET@host:port`, `http://…`, or a folder path) with history dropdown and a detected-protocol badge. Series- and instance-level progress bars are shown during transfer. |
| **Server Push** | The source server delivers directly to a saved [Send Destination](#connection-settings-dialog). Pick a **Destination** from the dropdown (or add one inline with **+ AET** / **+ URL**). A DIMSE destination uses **C-MOVE**; a DICOMweb destination uses **SEND-RS (STOW-RS)**. Progress is reported in the log as completed / failed / warning / remaining counters. |

A scrollable, colour-coded log (green = success, red = error) records every operation. **Send** starts the transfer; **Cancel** stops an in-progress one.

### FHIR Subscriptions Dialog

Opened from **Tools → FHIR Subscriptions…**. Subscribe to **Patient** or **ImagingStudy** resources on a FHIR server and retrieve updates when those resources change. See [Tools → FHIR Subscriptions](tools.md#fhir-subscriptions).

### Attribute Lookup Dialog

Opened from **Tools → Lookup Attribute…**. Searches the registered DICOM attribute dictionary by keyword or tag fragment and lists matching Name / Tag / VR entries. See [Tools → Attribute Lookup](tools.md#attribute-lookup).

### TLS Certificate Trust Prompt

Appears automatically when the backend encounters an untrusted TLS certificate. Displays certificate diagnostics and asks whether to accept or reject the certificate for this session.
