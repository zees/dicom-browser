# MPR Viewer

The Multi-Planar Reconstruction (MPR) viewer renders a 3-D CT (or other volumetric) series in three orthogonal planes simultaneously. It opens automatically when you choose **View Series** from an image series' context menu (other modalities offer their own view entry) or when RT data (structure sets, dose, registrations) is loaded.

---

## Layout Overview

```
┌──────────────────────────┬────────────────┐
│                          │                │
│    Transversal (XY)      │  Coronal (XZ)  │
│       top-left           │  top-right     │
│                          │                │
├──────────────────────────┼────────────────┤
│                          │                │
│      Sagittal (YZ)       │   Info Pane    │
│      bottom-left         │  bottom-right  │
│                          │                │
└──────────────────────────┴────────────────┘
```

The names above are the ones a head-first-supine transversal scan produces. Each viewport is in fact labelled from the **patient orientation of the data** — see [Plane labels](#plane-labels).

Three of the four quadrants show the orthogonal MPR views; the fourth (bottom-right) shows the active **View pane** (3D, MLC, DVH, or Overlay). A separate **Info sidebar** on the far right holds the patient summary, cursor coordinates, and the pane-selector buttons.

The three viewports share a common 3-D cursor. Moving the cursor in any viewport instantly updates the slice position shown in the other two.

---

## Viewports

### Top-left — the acquisition plane

Displays the slices as they were acquired (the XY plane of the volume; for an ordinary CT, transversal). Scrolling advances or retreats through the stack.

### Top-right — reformat along the image rows

Displays the XZ plane of the volume (for an ordinary CT, coronal).

### Bottom-left — reformat along the image columns

Displays the YZ plane of the volume (for an ordinary CT, sagittal).

### Plane labels

The name in each viewport's top-left corner is derived from the DICOM Image Orientation (Patient) of the series — the same source as the R/L/A/P/S/I edge letters and the patient figure in the bottom-right corner, so the three can never contradict each other.

- A **sagittally acquired** series is therefore labelled *Sagittal* in the top-left viewport, with the other two reading *Transversal* and *Coronal*. The viewports keep their positions; only the names follow the data.
- A plane that does not lie in a cardinal patient plane — a **tilted gantry**, for instance — is labelled with the nearest plane and the tilt, e.g. `Transversal (20° oblique)`, shortened to `Tra 20°` in a narrow viewport. Beyond 30° both contributing planes are named: `Oblique (Coronal/Sagittal, 45°)`. A gantry tilt typically tips two of the three views and leaves the third exact.
- **Hover the label** for the full detail: the tilt to one decimal, which volume axis the viewport reformats along, and the slice normal in patient (LPS) coordinates.
- If the series carries no orientation, the label falls back to the volume's own axis name and the edge letters and patient figure are not drawn at all.

---

## Mouse Interaction

All interactions are performed while the mouse cursor hovers over the viewport you want to affect.

| Gesture | Effect |
|---|---|
| **Scroll wheel** | Step the out-of-plane slice index forward (scroll up) or backward (scroll down). The other two viewports pan automatically so the crosshair remains aligned. |
| **Left-button drag** | Pan the in-plane image. The crosshair stays fixed at the centre; the image moves under it. The other two viewports update their slice index so the world position under the crosshair is consistent. |
| **Ctrl + scroll wheel** | Zoom in or out. The zoom multiplier ranges from 0.1× to 20× and is applied uniformly to all three viewports. |
| **Right-button drag** | Adjust window/level: horizontal movement changes the **Window Width** (contrast); vertical movement changes the **Window Center** (brightness). |
| **Click / double-click** | Place or build a measurement, depending on the active tool in the **Geometry** pane (Point / Distance / Angle — see below). With the default **Point** tool, double-click places a point marker. |
| **Right-button double-click** | Turn the **value tooltip** on or off for this viewer (see below). |

---

## Value Tooltip

A small readout that follows the mouse cursor inside the MPR viewports and reports what the data holds at the voxel under it:

| Line | Content |
|---|---|
| Coordinate | The voxel centre in patient (LPS) millimetres, as `(x, y, z) mm` |
| Value | `HU: …` for a CT volume, `Value: …` for any other modality — other modalities store raw values, not Hounsfield units |
| Dose | `Dose: … Gy`, sampled (tri-linearly) from the visible dose overlay — omitted when no dose is shown, or when the point lies outside the dose grid |

It appears only in the viewport holding the cursor and only while the cursor is over the image itself; off the slice there is nothing to report. It is drawn above-left of the cursor, while the ROI hover tooltip sits below-right, so hovering a structure shows both without either covering the other.

Two ways to switch it on:

- **File → Settings → Image → Value tooltip** sets the default for viewers opened afterwards, and is applied to already-open MPR viewers when you press **Apply**.
- A **right-button double-click** inside any viewport toggles it for that viewer only, and does not change the saved default. (A right-button *drag* still adjusts window/level — the toggle needs a double-click without movement.)

---

## Crosshair

A crosshair is drawn at the centre of each viewport. It is purely a display element — it does not move; instead the image world pans so that the cursor position in 3-D space always coincides with the crosshair. The current position is displayed in the **Center** section of the info sidebar as editable X, Y, Z values in millimetres.

---

## Window / Level

Window/level is adjusted interactively by right-button drag in any viewport (horizontal = Window Width, vertical = Window Center), applied to all three views. When a registration overlay is loaded, separate **WC** / **WW** drag controls for the primary and secondary volumes appear in the **Overlay** pane, where a radio button per row selects which of the two the right-button drag adjusts.

---

## Volume Build

When a series is first opened, frames are decoded and assembled into a 3-D volume in a background thread. During this process:

- A placeholder image (a single raw frame in the acquisition plane) is displayed in each viewport so the data is immediately visible.
- A progress indicator `(slices_done / total_slices)` appears on the viewer.
- The full MPR becomes available incrementally as slices are decoded.

### Missing slices

Slices are placed by their `ImagePositionPatient`, not by how many arrived. If a series is missing an instance, the gap stays a gap: the images around it keep their true patient position, and the coronal and sagittal views show a blank band where nothing was acquired rather than silently closing up and shifting everything above the hole. A banner at the top of the viewer reports how many slices are missing.

The blank band is honest, but it can be distracting on an otherwise usable series. **File → Settings → Image → Missing slices** will fill a gap that is *exactly one slice wide* with a copy of the slice below it. Wider gaps are never filled — repeating one image across a larger hole would invent anatomy that was never scanned. The setting is off by default and is read when a volume is built, so it applies to series opened afterwards, not to ones already on screen.

A filled slice carries a neighbour's pixels but is not an instance, so the eye button (open this slice's native instance in an Attribute Viewer tab) is absent on it, just as it is on a blank one.

---

## Info Sidebar

The far-right sidebar is always visible and contains:

- **Patient** summary (top).
- **Loaded Instances** (when RT/registration objects are attached) — collapsed by default.
- **Center** (cursor coordinates) — collapsed by default.
- **View Panes** and **Info Panes** selector buttons.

Click the header of **Loaded Instances** or **Center** to unfold it; each remembers its state for the rest of the session.

### Patient Summary

| Field | Source |
|---|---|
| Name | Patient's Name (0010,0010), formatted |
| ID | Patient ID (0010,0020) |
| DOB | Patient's Birth Date (0010,0030), formatted as DD.MM.YYYY |
| Sex | Patient's Sex (0010,0040) |
| Plan / Series | The loaded RT plan label + date (or the series description + date when no plan is loaded) |

If no patient metadata was loaded the section shows *"No patient metadata loaded."*

### Loaded Instances

Shown when structures, dose, registrations, or a plan have been attached to the viewer. Each row lists the instance label (type + number/name) and the last 8 characters of its SOP Instance UID, with a **View** button that jumps to that instance in the browser tree.

### Center (Cursor Coordinates)

Displays the current 3-D cursor position as editable drag-value controls:

| Field | Description |
|---|---|
| X | Left–right position in millimetres |
| Y | Anterior–posterior position in millimetres |
| Z | Superior–inferior position in millimetres |

Dragging any value moves the cursor to the new position, updating all three viewports.

### Pane Selector

Below the cursor section, buttons switch between the available panes. Only panes relevant to the currently loaded data are shown; the active pane's button is highlighted. There are two groups:

- **View Panes** (mutually exclusive) render in the bottom-right quadrant: **3D**, **MLC**, **DVH**, **Overlay**. When **3D** or **MLC** is selected, a tinted box outlined in blue opens directly under the buttons with that pane's own sidebar controls — **Display Options** for 3D, **Beam Details** for MLC.
- **Info Panes** (independent of the View pane, below a heavier divider) render inside the sidebar: **ROIs**, **Dose**, **Geometry**. At most one is open; clicking the open one's button closes it again.

The **3D**, **DVH**, and **MLC** View panes have a **⛶** button (top-right) to maximise the pane over all four viewports; **⊟** restores the four-quadrant layout.

---

## View Panes

### 3D Pane

**Button:** `3D` — **when shown:** a volume is loaded.

A 3-D surface rendering built from the loaded image volume:

- A translucent skin iso-surface (the body envelope) and, where one exists, an opaque bone surface inside it. Toggle either with **Show skin iso-surface** / **Show bone iso-surface**; visible RT structure meshes are rendered so internal structures show through.
- Patient orientation labels (L/R/A/P/S/I) and coloured axis lines at the viewport edges.
- RT Plan beams can be overlaid: **Display treatment beams** (red) and **Display setup beams** (blue) draw lines from source to isocenter (arc paths when the gantry rotates). Hover a beam line for a tooltip with beam name, gantry/couch angles, and SAD.
- **Show isodose surfaces** — translucent dose shells, one per colour stop of the dose wash and in that stop's colour, so the 3D levels and the 2D wash always mean the same thing. The checkbox appears only when a dose wash is displayed. **Hover it** to open a tooltip with a slider and an entry field for the transparency (5–100 %, default 35 %) — move the pointer into the tooltip to use them. Cooler (outer) levels are drawn more transparent than hotter ones so the high-dose region stays visible through them; the slider scales all of them together. Levels below the wash's lower display threshold, and any level above the maximum in the dose grid, have no surface and are skipped. Changing a stop's Gy value re-builds the affected shell; changing only its colour recolours without a rebuild.

**Interaction:** left-drag orbits the camera; **Ctrl + scroll** zooms. While surfaces are being extracted, the pane shows *"Building 3D surfaces from the image volume…"*. Isodose shells are meshed in the background the first time they are switched on, and again whenever the displayed dose or its levels change.

#### How the surfaces are found

What "skin" and "bone" mean depends on the modality, because only CT has a calibrated scale.

| Modality | Envelope | Bone |
|---|---|---|
| **CT** | Fixed −300 HU threshold | Fixed +250 HU threshold |
| **MR** | Cleaned mask (see below) | Only when the experimental estimate is switched on |
| Everything else (PET, RT Dose, unlabelled) | Intensity level found by an automatic histogram split | None |

On **MR** the envelope is not a threshold of the images but of a *mask* built from them: the histogram split separates body from air, small detached pieces (noise, ghosting, parts of the coil) are dropped, and pockets of dark that the outside air cannot reach — sinuses, the oral cavity, the ventricles — are filled in. Only then is a surface extracted. This is why an MR head shows one clean closed envelope rather than a tangle of surfaces nested inside each other. A series that is missing instances is handled deliberately: a blank slice cuts the body in two, and both halves are kept.

The MR path also reads the sequence from the series — weighting (T1, T2, PD, FLAIR, STIR), whether fat is suppressed, and which part of the patient was scanned. Nothing about the envelope changes with it; it only informs the bone estimate below. Every decision it makes is written to the log.

#### Settings → 3D

- **Surface smoothing** (*Coarse* / *Medium* / *Smooth*) — how heavily the data is blurred before a surface is extracted. Coarser data (thick slices) benefits from more smoothing; fine detail survives better with less. On MR the smoothing is applied to the body's distance field, so its strength is in millimetres and does not depend on the slice spacing. On CT the bone surface is not blurred at all — blurring thickens bone, fuses neighbouring bones and erases thin plates — and is smoothed as a mesh instead, which leaves it where the data put it. Changing this re-extracts the surfaces of every open volume.
- **Show bone iso-surface** — display only: it hides or reveals a surface that has already been extracted, so it takes effect at once and costs nothing. The same toggle sits in the 3D pane's own controls.
- **Estimate bone surface on MR (experimental)** — off by default. Switching it on re-extracts the surfaces, because on MR the bone mesh is not built at all until it is asked for.

  MR renders cortical bone as a *signal void*: it is dark, exactly like the air around the patient, so it cannot be found by brightness alone. The estimate instead looks for a thin dark layer sandwiched between bright scalp and bright brain, just under the skin. That reasoning holds for the skull cap and nowhere else, so:

  - it is reasonable on near-isotropic head MR (1–1.5 mm slices), where the skull is a clean connected shell;
  - it **degrades badly at 4–5 mm slice spacing**, which is much of routine clinical MR;
  - the **face and skull base come out wrong** — sinuses, the thin bones around the orbit and the teeth all break the shell it is looking for, and the surface simply stops there;
  - it is **never attempted outside the head**. The region comes from Body Part Examined, or from the series description when that tag is empty; a spine, knee or abdomen series is refused and the refusal is logged;
  - on a fat-suppressed series the scalp is dark too, so half the test is dropped and the result is flagged as low confidence in the log.

  It is a plausibility rendering, not a segmentation — judge it against the images, and read the `[3D]` lines in the log (**File → Settings → General → Open Logs Folder**) for the sequence it detected and how much of the volume survived each stage.

### MLC Pane

**Button:** `MLC` — **when shown:** an RT Plan is loaded; also serves as the default fallback View pane.

A beam's-eye view at the beam isocenter plane:

- An oblique CT slice through the beam plane as background, with visible ROI contours overlaid. The plane is drawn in the machine's frame — cranial up, or, for a beam with a table kick, the couch's long axis up — so the leaves lie over the anatomy at the angle the machine delivers them. A non-coplanar beam therefore shows the patient rotated by the table angle, and its plane sweeps from coronal toward axial as the gantry turns.
- Jaw boundaries and MLC leaf positions drawn as an aperture, rotated by the collimator angle. By default only the leaves that *move* during the beam are drawn, faded back from their tips so they do not cover the anatomy; **Full leaves** draws every leaf at its full length as a hard outline, the way the [MLC viewer](viewers.md#mlc-viewer) does.
- **Background — Image / ROIs**: *Image* is the reconstructed slice described above, with the ROIs cut by the isocenter plane. *ROIs* drops the image and draws each visible ROI as the **shadow it casts on the isocenter plane** — its whole extent as the beam sees it, diverging from the source at the plan's source-axis distance, not a cross-section. That is the outline an aperture actually has to cover, so it is the view for judging conformity; a structure that misses the isocenter plane entirely still shows up. The overlay reads `ROI projection` while it is on. Projecting a reconstructed ROI mesh takes a few milliseconds — around twenty for a body-sized one — so it runs on worker threads: after a change of beam or control point the outlines on screen are briefly the *previous* geometry's — the overlay says `(projecting…)` until the new ones land — rather than disappearing and coming back.
- A schematic **treatment room** in the bottom-right corner: the gantry at the current angle, the couch at the current table angle, the beam from the source to the isocenter, and — for an arc — a dashed track of the swept range. The camera is fixed in the room, so gantry 0 is always straight up and gantry 90 always to the right. It is a picture of two angles and a distance; the angle read-out stays the authority. Hidden when the pane is under 320 px, and turned off with *Settings → Orientation marker → Letters only*.
- The couch is positioned so that the **treated region** — head, torso or pelvis — lies at the isocenter; the table top slides while its base stays put, and for a head plan the foot of the table and the patient's legs run out of the frame. That region is *guessed* from the words the plan carries: its Treatment Site, plan label and description, beam names, dose reference descriptions, target ROI names and the series description, in English or German. When nothing recognisable is found the figure is drawn in the neutral pelvis position. The guess only moves a drawing; it changes no number anywhere.
- The figure — here and in the corner badge of the MPR viewports and the 3D pane — follows **PatientSex** (0010,0040): `M` and `F` draw a male or female figure. When the tag says `O` or nothing at all, one of the two is picked at random rather than assumed; the choice stays fixed for that patient for the rest of the session, so the badge does not change under you, and may come out differently the next time the application starts.
- The figure's hands are tinted so its left and right read at a glance, and the nose is blue so its front does. Which hand is red is a convention, not a standard, so it is a setting: *Settings → Image → Figure hand colours* offers red on the patient's **right** (default) or the nautical port/starboard reading, red on the patient's **left**. Only the two colours swap; the figure's shape and everything it says about the patient's orientation stay the same.
- Zoom and pan for close inspection; the pane fills the whole content area.

**Controls** (in the sidebar's **Beam Details** box while MLC is active): a **Beam** dropdown, the **Full leaves** checkbox, a **control-point slider** reading `CP n / total` that scrubs the whole beam (the pane itself also steps one control point per scroll notch), and the *Image* / *ROIs* background switch. The leaf and background settings are saved with a workspace. The current **CP**, **Gantry**, **Collimator** and **Table** angles are written into the overlay at the top-left of the pane itself.

> For a larger, dedicated multi-leaf-collimator inspector with beam and leaf-position tables, use the [MLC viewer](viewers.md#mlc-viewer) tab (**View MLC Leaves**).

### DVH Pane

**Button:** `DVH` — **when shown:** both RT structures **and** a dose overlay are loaded.

A cumulative dose-volume histogram, one curve per structure selected for the DVH:

- X-axis: dose as a percentage of the maximum dose (the header shows `Cumulative DVH — 100 % dose = <max> Gy`); Y-axis: volume percentage. Grid ticks every 10 %.
- Each curve uses its ROI's colour; the hovered structure's curve is thickened and brought to the front.
- Hovering draws a vertical guide and a tooltip with the dose (Gy and %) and each ROI's volume fraction at that dose.
- A legend lists the colour swatch, ROI name, volume (cm³), and max dose (Gy) per structure.
- A **Vol** / **A-Z** toggle sorts the tooltip/legend by volume at the cursor or alphabetically.

Select which structures appear by ticking their **DVH** column in the **ROIs** pane. Messages guide you when no dose overlay is visible or no structures are selected; *"Computing DVH curves…"* is shown while curves are built.

### Overlay Pane

**Button:** `Overlay` — **when shown:** a Spatial Registration has been loaded and the secondary image set is overlaid on the primary image set. It becomes the active pane as soon as the secondary image set has loaded, unless you have already picked a pane other than 3D.

The data sets are named as in the IHE-RO **MMRO-III** profile (Multimodality Image Registration for Radiation Oncology):

- **Primary image set** (blue ■) — shares the Frame of Reference of the Spatial Registration object (identity matrix) and so establishes the **Registered Frame of Reference**. It need not be a CT.
- **Secondary image set** (amber ■) — its matrix transforms it into the Registered Frame of Reference, where it is resampled for display.

Each image set has a row with **WC** (brightness) and **WW** (contrast, min 1.0) drag controls. The radio button at the start of each row selects which image set the viewport **right-button drag** windows — the primary (default) or the secondary. The choice and the secondary window are saved with a workspace.

**Blend controls:**

| Control | Description |
|---|---|
| Show primary checkbox | Toggle visibility of the primary image set |
| Blend slider (0.0 – 1.0) | 0.0 = only primary, 1.0 = only secondary |
| Show secondary checkbox | Toggle visibility of the secondary image set |

Adjust the blend slider to smoothly transition between the two image sets and evaluate registration quality.

**Editing the registration:** **✏ Edit** turns on edit mode, in which a viewport **left-button drag** moves the secondary image set while the primary stays fixed — a drag starting inside the dashed circle shifts it, one starting outside rotates it about the axis through the crosshair, perpendicular to the viewport. The Spatial Registration object itself is never changed. **↺ Reset** discards the edit; **⇄ Original** switches the display between the registration as loaded and the edited one while keeping the edit, and the label beside it reads *original* or *edited* accordingly. Edit mode, the edit itself and the original/edited choice are saved with a workspace.

**Secondary → Registered Frame of Reference:** read-only values from the secondary image set's matrix — the one in the Spatial Registration object, or, while an edit is shown, that matrix with the edit applied:

| Row | Description |
|---|---|
| Shift mm | Translation along patient x, y, z (LPS: +x left, +y posterior, +z superior) |
| Rot ° | Rotation about the patient x, y, z axes, applied in the order x, then y, then z (`R = Rz·Ry·Rx`) |

The rotations are about axes through the patient-coordinate origin, not the image centre, so a pure rotation of the image can still show a non-zero shift. At a rotation of ±90° about y, the x and z rotations cannot be separated; the z rotation then shows 0 and the x value holds the rest.

---

## Info Panes

### ROIs Pane

**Button:** `ROIs (N)` — **when shown:** one or more RT Structure Sets have been loaded (N = number of ROIs).

A scrollable table with one row per Region of Interest:

| Column | Description |
|---|---|
| Colour swatch | Filled square in the ROI's assigned colour. Click to open a colour picker. |
| Visibility checkbox | Show or hide this ROI's contours in all viewports. |
| DVH checkbox | Include this ROI in the [DVH pane](#dvh-pane). |
| Name | ROI name from the structure set. |
| Type | Interpreted structure type (e.g. ORGAN, GTV, PTV, EXTERNAL) or *n/a*. |
| Volume | ROI volume in cm³. Shown as *deferred* for large hidden ROIs (computed only when made visible), or *–* if not yet computed. |

A progress bar at the bottom shows the status of the structure slice-cache build, which runs in the background.

### Dose Pane

**Button:** `Dose` — **when shown:** one or more dose overlay volumes have been loaded.

A configurable colour-wash table:

| Column | Description |
|---|---|
| Dose value | Editable threshold (Gy) for this colour stop. Drag to adjust. |
| Colour | Colour assigned to this dose level. Click the swatch to open a colour picker. |

Dose stops are listed in reverse order (highest dose at the top). A label shows the maximum dose in the volume. Changes apply in real time to the colour wash rendered in all viewports.

### Geometry Pane (Markers & Measurements)

**Button:** `Geometry` — always available.

Provides the measurement tools and lists placed markers and measurements.

Markers are drawn in the viewports on the slice they lie on: user-placed points as a red circle, plan isocenters as a yellow ✕, and RT Plan dose reference points as a green ✚ with a ring. Plan-derived markers appear automatically when an RT Plan is loaded and cannot be edited or deleted.

**Tool selector:**

| Tool | Usage |
|---|---|
| **Point** | Double-click in a viewport to place a point marker (records X, Y, Z in mm and the HU at that location). |
| **Distance** | Click two points in a viewport; the connecting line is labelled with the distance in mm. A dashed rubber-band previews the line before the second click. |
| **Angle** | Click three points — first arm, vertex, second arm; the angle in degrees is labelled at the vertex. |

**Markers table** — one row per point marker:

| Column | Description |
|---|---|
| X, Y, Z | Marker position in millimetres |
| HU | Hounsfield Unit sampled from the CT volume |
| Dose | Dose (Gy) sampled from the first visible dose overlay, if present |
| Description | *user-defined* for placed markers; *Isocenter N* for plan-derived isocenters; *Dose ref N: description* for RT Plan dose references of structure type COORDINATES |
| View button | Jump the 3-D cursor to this marker's position (double-clicking the row does the same) |
| × button | Delete the marker (user-defined markers only; plan isocenters and dose reference points cannot be deleted) |

In the compact sidebar the same markers are collapsible entries: the description on the header line with a **View** button, and — when unfolded — the coordinates, then the HU and dose values. Dose reference points show two dose figures there: the value sampled from the dose overlay (hover: *Measured*) and the plan's accumulated dose at that reference (hover: *Calculated*), the same number the [Dose Reference viewer](viewers.md#dose-reference-viewer) reports.

**Measurements table** — one row per distance or angle, showing its type, value (mm or °), and a delete button. *"No measurements placed."* is shown when nothing has been added.

---

## Overlays Summary

### Structures Overlay

When an RT Structure Set is loaded (via **View RT Structure Set** or as part of an RT bundle):

- Contours are drawn in their assigned colours on all three MPR viewports.
- Only ROIs whose visibility checkbox is enabled in the **ROIs** pane are rendered.
- Rendering is driven by a background cache build; the **ROIs** pane shows a progress bar during the build.
- Large hidden ROIs are marked *deferred* — their volume and slice data are computed only when made visible.
- Nested contours of one ROI on one slice are shown as **holes**: the closed contours on a slice are combined by exclusive or (even-odd), whether the structure set flags them `CLOSEDPLANAR_XOR` or not. A ring on every slice is a pipe, a contour inside the hole is an island again, and keyhole contours are shown the same way. Holes carry through to the coronal/sagittal views, the 3-D pane, the ROI volume, the DVH and the BEV. Open and point contours (`OPEN_PLANAR`, `OPEN_NONPLANAR`, `POINT`) are drawn as lines but never fill or cut an area. An exact duplicate of a contour on the same slice is ignored, since under exclusive or it would cancel the original out; the log names the ROI.

### Dose Overlay

When an RT Dose volume is loaded:

- A colour wash is applied over the CT image in all three viewports.
- The colour stops defined in the **Dose** pane control the wash colours and thresholds.
- The dose value at any point can be sampled by placing a marker.

### Registration Overlay

When a Spatial Registration instance is loaded via **View Registration**:

- The secondary image set is transformed into the Registered Frame of Reference established by the primary image set (IHE-RO MMRO-III wording) and resampled onto it.
- Both image sets are rendered simultaneously with adjustable blending via the **Overlay** pane.
- Separate WC/WW controls for each image set allow independent contrast adjustment.

---

## Keyboard and Modifier Summary

| Modifier / Key | Context | Effect |
|---|---|---|
| Scroll wheel | Hover any viewport | Step through out-of-plane slices |
| Ctrl + scroll wheel | Hover any viewport | Zoom all viewports in / out |
| Left drag | Hover any viewport | Pan image, update cursor |
| Right drag | Hover any viewport | Adjust WC (vertical) and WW (horizontal) |
| Right double-click | Hover any viewport | Toggle the value tooltip (coordinate / HU / dose) for this viewer |
| Click / double-click | Hover any viewport | Place a marker or build a distance/angle measurement (per active Geometry tool) |
| Left drag | 3D pane | Orbit the camera |
| Ctrl + scroll wheel | 3D pane | Zoom the 3D camera |
