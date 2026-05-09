# MPR Viewer

The Multi-Planar Reconstruction (MPR) viewer renders a 3-D CT (or other volumetric) series in three orthogonal planes simultaneously. It opens automatically when you choose **View Series** from a series context menu or when RT data (structure sets, dose, registrations) is loaded.

---

## Layout Overview

```
┌──────────────────────────┬────────────────┬──────────────────┐
│                          │                │                  │
│       Axial (XY)         │  Coronal (XZ)  │   Info Sidebar   │
│       top-left           │  top-right     │                  │
│                          │                │                  │
├──────────────────────────┤                │                  │
│                          │                │                  │
│      Sagittal (YZ)       │                │                  │
│      bottom-left         │                │                  │
│                          │                │                  │
└──────────────────────────┴────────────────┴──────────────────┘
                                             │  Info Content   │
                                             └─────────────────┘
```

The three viewports share a common 3-D cursor. Moving the cursor in any viewport instantly updates the slice position shown in the other two. The info panel on the right adapts its content based on what data is loaded.

---

## Viewports

### Axial — top-left

Displays slices along the XY plane (looking down the Z / superior–inferior axis). Scrolling advances or retreats through slices in the Z direction.

### Coronal — top-right

Displays slices along the XZ plane (looking along the Y / anterior–posterior axis). Scrolling advances or retreats through slices in the Y direction.

### Sagittal — bottom-left

Displays slices along the YZ plane (looking along the X / left–right axis). Scrolling advances or retreats through slices in the X direction.

---

## Mouse Interaction

All interactions are performed while the mouse cursor hovers over the viewport you want to affect.

| Gesture | Effect |
|---|---|
| **Scroll wheel** | Step the out-of-plane slice index forward (scroll up) or backward (scroll down). The other two viewports pan automatically so the crosshair remains aligned. |
| **Left-button drag** | Pan the in-plane image. The crosshair stays fixed at the centre; the image moves under it. The other two viewports update their slice index so the world position under the crosshair is consistent. |
| **Ctrl + scroll wheel** | Zoom in or out. The zoom multiplier ranges from 0.1× to 20× and is applied uniformly to all three viewports. |
| **Right-button drag** | Adjust window/level: horizontal movement changes the **Window Width** (contrast); vertical movement changes the **Window Center** (brightness). |
| **Double-click** | Place a user-defined **point marker** at the clicked location. The marker records the X, Y, Z coordinates (mm) and the Hounsfield Unit at that position. |

---

## Crosshair

A crosshair is drawn at the centre of each viewport. It is purely a display element — it does not move; instead the image world pans so that the cursor position in 3-D space always coincides with the crosshair. The current position is displayed in the **Center** section of the info sidebar as editable X, Y, Z values in millimetres.

---

## Window / Level

The current **Window Center (WC)** and **Window Width (WW)** are shown as numeric labels overlaid on each viewport. They can be adjusted interactively by right-button drag (see above). When a registration overlay is loaded, separate W/L controls for the primary and secondary volumes appear in the **Overlay** info pane.

---

## Volume Build

When a series is first opened, frames are decoded and assembled into a 3-D volume in a background thread. During this process:

- A placeholder image (a single raw axial frame) is displayed in each viewport so the data is immediately visible.
- A progress indicator `(slices_done / total_slices)` appears on the viewer.
- The full MPR becomes available incrementally as slices are decoded.

---

## Info Sidebar

The right side of the MPR viewer is divided into two columns:

- **Sidebar** (narrow, left) — always visible; shows patient summary, cursor coordinates, and buttons to switch between info panes.
- **Content area** (wide, right) — shows the selected info pane.

### Patient Summary

Shown at the top of the sidebar at all times:

| Field | Source |
|---|---|
| Name | Patient's Name (0010,0010), formatted |
| ID | Patient ID (0010,0020) |
| DOB | Patient's Birth Date (0010,0030), formatted as DD.MM.YYYY |
| Sex | Patient's Sex (0010,0040) |

If no patient metadata was loaded the section shows *"No patient metadata loaded"*.

### Center (Cursor Coordinates)

Shown below the patient summary. Displays the current 3-D cursor position as editable drag-value controls:

| Field | Description |
|---|---|
| X | Left–right position in millimetres |
| Y | Anterior–posterior position in millimetres |
| Z | Superior–inferior position in millimetres |

Dragging any value moves the cursor to the new position, updating all three viewports.

### Info Pane Selector

Below the cursor section, a column of buttons switches between the available info panes. Only panes relevant to the currently loaded data are shown. The active pane is highlighted in blue.

---

## Info Panes

### ROIs Pane

**When shown:** one or more RT Structure Sets have been loaded (structures are visible).

**Button label:** `ROIs (N)` where N is the number of loaded ROI structures.

Displays:

- A scrollable table of all Region of Interest (ROI) structures with one row per ROI:

| Column | Description |
|---|---|
| Colour swatch | Filled square in the ROI's assigned colour. Click to open a colour picker. |
| Visibility checkbox | Show or hide this ROI's contours in all viewports. |
| Name | ROI name from the structure set. |
| Type | Interpreted structure type (e.g. ORGAN, GTV, PTV, EXTERNAL) or *n/a* if not specified. |
| Volume | ROI volume in cm³. Shown as *deferred* for large hidden ROIs (calculated only when made visible), or *–* if not yet computed. |

- A progress bar at the bottom shows the status of the structure slice cache build, which runs in the background.

**Tips:**
- Toggle all ROIs quickly by hiding and re-showing them individually.
- ROI colours persist for the session but can be changed freely.

---

### Dose Pane

**When shown:** one or more dose overlay volumes have been loaded (e.g. after loading an RT Dose instance associated with the series).

**Button label:** `Dose`

Displays a configurable colour wash table:

| Column | Description |
|---|---|
| Dose value | Editable threshold (Gy) for this colour stop. Drag to adjust. |
| Colour | Colour assigned to this dose level. Click the swatch to open a colour picker. |

Dose stops are listed in reverse order (highest dose at the top). A label shows the maximum dose in the volume. Changes are applied in real time to the colour wash overlay rendered in all viewports.

---

### DVH Pane

**When shown:** both RT structures and a dose overlay are loaded.

**Button label:** `DVH`

> Dose-Volume Histogram content will be added in a future release. The pane is reserved as a placeholder.

---

### Markers Pane

**When shown:** one or more point markers exist (either placed by the user or derived from an RT Plan isocenter).

**Button label:** `Markers (N)` where N is the total number of markers.

Displays a scrollable table with one row per marker:

| Column | Description |
|---|---|
| X, Y, Z | Marker position in millimetres |
| HU | Hounsfield Unit sampled from the CT volume at the marker position |
| Dose | Dose (Gy) sampled from the first visible dose overlay, if present |
| Description | *user-defined* for interactively placed markers; *Isocenter N* for plan-derived isocenters |
| View button | Jump the 3-D cursor to this marker's position |
| × button | Delete the marker (only for user-defined markers; plan isocenters cannot be deleted) |

Double-clicking a row also jumps the cursor to that marker.

**Placing markers:** double-click anywhere in any viewport. The marker is placed at the 3-D world position corresponding to the click location in that plane. The dose value is sampled automatically if a dose overlay is visible.

---

### Overlay Pane

**When shown:** a spatial registration has been loaded and a secondary volume is overlaid on the primary CT.

**Button label:** `Overlay`

Controls the blending of two co-registered volumes:

**Primary image** (blue ■):
- Window Center (WC) — drag to adjust brightness
- Window Width (WW) — drag to adjust contrast (minimum 1.0)

**Secondary image** (amber ■):
- Window Center (WC) — drag to adjust brightness
- Window Width (WW) — drag to adjust contrast

**Blend controls:**
| Control | Description |
|---|---|
| Show primary checkbox | Toggle visibility of the primary volume |
| Blend slider (0.0 – 1.0) | 0.0 = only primary, 1.0 = only secondary |
| Show secondary checkbox | Toggle visibility of the secondary volume |

Adjust the blend slider to smoothly transition between the two images and evaluate registration quality.

---

### MLC Pane

**When shown:** an RT Plan has been loaded (either directly or as part of an RT bundle).

**Button label:** `MLC`

Provides a beam's-eye-view (BEV) rendering and leaf position inspection for the treatment plan.

**Controls:**

| Control | Description |
|---|---|
| Beam selector dropdown | Lists all beams in the plan by name and number. Select a beam to load its geometry. |
| Control point selector | Navigate between the control points of the selected beam. |

**Display:**

- An oblique CT slice at the beam isocenter is rendered in the background, computed from the 3-D volume along the beam axis.
- Jaw boundaries (X and Y) are drawn as rectangular overlays.
- MLC leaf positions are overlaid as coloured bars showing the open/closed state of each leaf pair.
- Zoom and pan controls allow inspection of fine leaf details.

The MLC pane fills the full content area (no scroll wrapper) to maximise the available space for the BEV rendering.

---

### BEV Pane

**When shown:** always available as a fallback.

**Button label:** `BEV`

Displays a beam's-eye-view rendering when RT Plan data is available. When no RT Plan is loaded this pane shows an empty canvas and serves as the default selected pane.

This is the pane that is selected automatically when no other pane is applicable.

---

## Structures Overlay

When an RT Structure Set is loaded (via **View RT Structure Set** context menu or as part of an RT bundle):

- Contours are drawn in their assigned colours on all three MPR viewports.
- Only ROIs whose visibility checkbox is enabled in the **ROIs** pane are rendered.
- Contour rendering is driven by a background cache build; the **ROIs** pane shows a progress bar during the build.
- Large ROIs that are hidden are marked *deferred* — their volume and slice data are computed only when made visible to avoid unnecessary processing.

---

## Dose Overlay

When an RT Dose volume is loaded:

- A colour wash is applied over the CT image in all three viewports.
- The colour stops defined in the **Dose** pane control the wash colours and thresholds.
- The dose value at any point can be sampled by placing a marker (double-click).

---

## Registration Overlay

When a Spatial Registration instance is loaded via **View Registration**:

- A secondary volume (e.g. a planning CT) is warped into the coordinate space of the primary volume.
- Both volumes are rendered simultaneously with adjustable blending via the **Overlay** pane.
- Separate W/L controls for each volume allow independent contrast adjustment.

---

## Keyboard and Modifier Summary

| Modifier / Key | Context | Effect |
|---|---|---|
| Scroll wheel | Hover any viewport | Step through out-of-plane slices |
| Ctrl + scroll wheel | Hover any viewport | Zoom all viewports in / out |
| Left drag | Hover any viewport | Pan image, update cursor |
| Right drag | Hover any viewport | Adjust WC (vertical) and WW (horizontal) |
| Double-click | Hover any viewport | Place point marker |
