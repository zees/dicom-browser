# Plan 30 — Viewport labels that read the data

Status: **implemented** (2026-08-15; awaiting manual GUI verification).

The MPR viewports carry three orientation cues: the mannequin badge, the four anatomical
edge letters (R/L/A/P/S/I), and the name in the top-left corner. The first two are derived
from the DICOM Image Orientation (Patient) through `ViewBasis::for_plane`
([orientation_figure.rs](../ui/mpr_viewer/orientation_figure.rs)); the third was a
positional constant:

```rust
const LABELS: [&str; 3] = ["Axial", "Coronal", "Sagittal"];
```

So the name was the one cue that could not be wrong about the data, because it never
looked at it. On a sagittal acquisition the badge in the top-left viewport correctly showed
the patient seen from the side while the corner said "Axial".

## Why the constant was wrong

`Plane::{Axial, Coronal, Sagittal}` ([types.rs](../ui/mpr_viewer/types.rs)) does not name an
anatomical plane. It names a **voxel-grid axis**:

| Variant | Fixed axis | Is anatomically … |
|---|---|---|
| `Plane::Axial` | slice normal = `col_dir × row_dir` | the acquisition plane |
| `Plane::Coronal` | `row_dir` | a reformat across the image rows |
| `Plane::Sagittal` | `col_dir` | a reformat across the image columns |

Those coincide with anatomy only for a head-first-supine transversal acquisition. Two cases
where they do not:

- **Sagittal acquisition** (`col_dir = (0,1,0)`, `row_dir = (0,0,−1)`, so
  `normal = (−1,0,0)`): the native plane is anatomically **sagittal**, grid-`Coronal` is
  **transversal** and grid-`Sagittal` is **coronal**. All three names were wrong at once.
- **Tilted gantry**, tilt θ about x (`row_dir = (0, cos θ, −sin θ)`): grid-`Sagittal` is
  *exactly* sagittal, while grid-`Axial` and grid-`Coronal` are each θ off. Obliquity is
  **per viewport**, not a per-series flag — which is why a single "Tilted" marker like
  `classify_pixel_planes` in the attribute editor would not have been enough.

Left lateral decubitus is a third: it swaps which reformat is coronal and which sagittal
while leaving the native plane transversal.

## The rule

One function, next to the edge letters in
[viewport_render/labels.rs](../ui/mpr_viewer/viewport_render/labels.rs), reading the same
basis they do — so the name, the letters and the mannequin cannot drift apart. An
orientation bug moves all three together instead of letting one contradict the others.

Take `ViewBasis::for_plane(plane, iop).forward()` — the into-the-screen direction, which is
± the plane's out-of-plane axis. Its dominant LPS component names the nearest cardinal
plane (|z| → Transversal, |y| → Coronal, |x| → Sagittal) and `θ = acos(max |component|)` is
the tilt away from it. Ties break in the fixed order Transversal, Coronal, Sagittal, so the
name is deterministic on an exactly-diagonal plane.

The plane perpendicular to the patient's long axis is called **transversal** in the UI, not
"axial": it is what this viewer's users say, and DICOM's own term is `TRANSVERSE`. "Axial"
stays in the code, where `Plane::Axial` is a grid-axis identity that persisted workspace
keys and several caches key off — which is exactly the display/identity split this plan is
built on. The other two places the old word reached the screen went with it: the attribute
editor's "Pixel Planes" column and the contour capture-range help in the settings dialog.

| θ | Corner label | Compact |
|---|---|---|
| < 1° | `Transversal` | `Tra` |
| 1°–30° | `Transversal (12° oblique)` | `Tra 12°` |
| > 30° | `Oblique (Transversal/Sagittal, 38°)` | `Obl Tra/Sag` |

θ can never exceed 54.7° (the fully diagonal plane), so the second axis in the strongly
oblique form is always meaningful.

The < 1° band exists only to absorb float noise in the direction cosines: a real 3° gantry
tilt is annotated rather than rounded away. The compact form is chosen by measuring the
laid-out text against the viewport width, so a maximized viewport shows the long form and a
quarter-height one still fits.

**Unknown IOP keeps today's behaviour.** With no orientation the grid name is all there is,
and it is shown unadorned — same argument as the badge and the letters, which are simply
not drawn in that case: a cue that is read pre-attentively and trusted must not guess.

Hovering the label gives the full story in a tooltip: the anatomical name and tilt, which
grid axis the viewport reformats along, and the slice normal in LPS.

## Display-only

`Plane` is unchanged. The variant **is** the grid-axis identity: `viewports[i].plane`,
`PaneDirtyFlags`, `MaximizedQuadrant`, the workspace keys in
[workspace_state.rs](../ui/mpr_viewer/workspace_state.rs), the structure-mask and DVH caches,
and the eye button pinned to `vp_idx == 0` (the native plane) all key off it. Renaming the
variants or reordering the array would be the same class of bug as reordering `structures`.
Only the string changes.

The variants keep their anatomical spelling — a rename to grid-axis names would touch ~40
call sites and the persisted workspace keys would have to stay put anyway. A doc comment on
`Plane` carries the warning instead.

## Changes

| Piece | Where | LOC |
|---|---|---|
| `AnatomicalPlane`, `PlaneOrientation`, `plane_title` | `viewport_render/labels.rs` | ~110 |
| Title text + rect, from the new `PlaneTitle` | `viewport_render/cells.rs` | ~25 |
| Per-viewport title, label tooltip | `viewport_render/mod.rs` | ~20 |
| Same names on the building placeholder | `viewport_render/mod.rs` | ~10 |
| Tests | `viewport_render/labels.rs` | ~120 |

The tooltip is a `Sense::hover()` region interacted **after** the viewport's own
`click_and_drag` response, so it layers above without claiming the drag — the same
ordering trick the maximize button uses.

## Tests

The invariant that ties the name to the letters: **a viewport's plane is named for the
anatomical axis that has no edge letter.** `orientation_labels_for_plane` puts the two
in-plane axes on the four edges; the third is the out-of-plane one, and that is what the
title names. So for every IOP in the table (HFS, FFS, HFP, FFP, decubitus, sagittal
acquisition, 20° tilted gantry) and every plane, the named axis' letters must be absent
from the edges and the other two axes' letters present. Title and letters now fail
together rather than contradicting each other.

Plus: the sagittal acquisition relabels all three viewports and pins which is which; the
tilted gantry tilts exactly two of the three and leaves the sagittal reformat at 0°; the
cardinal orientations produce no tilt annotation at all (the "changed nothing for ordinary
data" pin); a 45° in-plane rotation produces the strongly-oblique form; unknown IOP returns
the grid name.

## Follow-up, deliberately not in this change

**Reordering the quadrants so the transversal view is always top-left.** After this change
a sagittal acquisition reads Sagittal / Transversal / Coronal across the three viewports,
an unfamiliar arrangement even though every label is now true. Making the *positions*
follow anatomy needs a slot → viewport permutation threaded through the rect assignment,
`MaximizedQuadrant`, the workspace round-trip and the eye button, and it moves the native
(only actually acquired) plane around between studies — the one viewport whose position is
currently a fixed fact. It should be its own plan, probably behind a setting, and it must
stay a permutation of *rects*: `viewports[i]` keeps its index identity, exactly as the
labels here stay display-only.

Two smaller ones:

- The **info pane and 3D pane** name no planes today. If they grow a plane read-out, it
  must come from `plane_title`, not a fourth constant.
- `Plane`'s variant names still read as anatomy in the source. If the confusion recurs
  during maintenance, rename to grid-axis names in one pass — keeping the workspace key
  strings as they are, since those are persisted.
