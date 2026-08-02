# Viewers

Specialised viewers for particular object types. The [MPR Viewer](mpr_viewer.md) (image series, RT structures/dose/registration, 3D, BEV) is documented separately.

---

## Structured Report Viewer

Opens automatically when you open a **Structured Report (SR)** instance — by double-clicking it in the tree, opening an SR file locally, or via **View Structured Report** from the tab menu. It presents the SR content as a readable, textual report rather than a raw attribute tree.

**What it shows:**

- The report **title** (from the root concept name).
- Status flags — **Completion** and **Verification**.
- A hierarchical, collapsible view of the report content:
  - CONTAINER nodes become sections you can expand/collapse.
  - TEXT nodes render as paragraphs.
  - CODE / NUM / DATE / TIME / UIDREF nodes render as labelled values.
  - IMAGE / COMPOSITE / WAVEFORM nodes show their referenced SOP UIDs.
  - Concept modifiers are shown indented.

**Export — Save as Markdown:** the **Save as Markdown** button writes the report to a `.md` file (default name `sr_report.md`), preserving the heading hierarchy, status flags, and nested content as Markdown headings, lists, and block quotes.

> To inspect the underlying DICOM attributes of an SR instead of the rendered report, use **View DICOM attributes** from the instance context menu.

---

## Dose Reference Viewer

Opened from **View Dose References** — available on an **RT Plan** instance's context menu, or from the tab menu of an open RT Plan. It opens a **Dose Ref** tab summarising the plan's dose reference objects.

**What it shows:**

- The plan label and the number of dose references found.
- For each dose reference:
  - A heading *"Dose Reference {number} — {description}"*.
  - Metadata tags: reference type, structure type, dose value purpose, and dose value interpretation.
  - The referenced ROI number and/or reference point coordinates, when present.
  - Prescription information (target prescription / minimum / maximum dose, delivery maximum, calculated dose) where available.
  - A breakdown of **per-beam dose contributions** — beam number and name, fraction group, number of fractions, beam dose per fraction, and total dose — so you can see how each beam contributes to the reference dose.

The tab carries the plan's identity: its label names the tab, and hovering it shows the plan date/time and the SOP Instance UID.

---

## MLC Viewer

Opened from **View MLC Leaves** — available on an **RT Plan** instance's context menu, or from the tab menu of an open RT Plan. It opens as a viewer tab; a plan already open is focused rather than opened twice. Unlike the in-viewer [MLC pane](mpr_viewer.md#mlc-pane), this is a dedicated view for inspecting multi-leaf-collimator apertures in detail.

**Layout (two panes):**

- **Left** — the selected control point's header details and an MLC aperture canvas (jaws + leaf pairs).
- **Right**, top to bottom:
  - a beam overview table (number, name, technique, gantry start/stop); click a beam to select it;
  - leaf-position tables for Bank A and Bank B;
  - the jaw-position table.

  The boundary between the beam table and the leaf table is a **draggable splitter** — pull it down for a long beam list, up for more leaf rows.

The tab carries the plan's identity: its label names the tab, and hovering it shows the plan date/time and the SOP Instance UID.

**Controls:** select the beam and step through its control points; a zoom control enlarges the aperture, and a collimator-rotation option applies the collimator angle to the drawing.

### Fluence map

Tick **Fluence** to draw a fluence map underneath the aperture. It shows, for each
point in the isocentre plane, how much meterset passed through the collimator
opening — computed from the leaf and jaw positions together with the
per-control-point cumulative meterset weights.

**This is not a dose calculation.** There is no patient, no scatter, no depth, no
beam divergence past the isocentre plane, and the open field is assumed flat. For
an arc the map is *integrated*: every gantry angle summed onto one plane, which is
useful for seeing where a beam spent its MU but is not a deliverable field.

Next to the checkbox the strip shows the active accumulation mode, the peak value
and the equivalent open area. **Options…** opens a small window with the rest:

- **Integrate over** — *Whole beam*, *Up to CP*, or *This CP*. In *Up to CP*,
  scrolling the control point animates the fluence filling in.
- **Colour map** defaults to Viridis, which is perceptually uniform — gradients
  can be compared by eye, unlike Jet.
- **Grid** sets the sampling pitch (1.0 or 0.5 mm).
- **Auto-scale colours** scales to the map on screen instead of to the whole beam.
  Off by default so that stepping through control points does not make the colour
  scale jump. *This CP* always auto-scales, since one segment carries only a small
  fraction of the beam. The colour bar always shows the actual scale.
- **Leaf transmission** models leakage through closed leaves. The figure used is a
  typical one, not a commissioned value for any particular machine.

Values are in MU where the plan supplies `BeamMeterset`, and otherwise in
fractions of the beam — the colour bar names the unit. Hovering reads out the
value under the cursor. A warning line appears below the controls whenever the
weighting had to fall back (no cumulative meterset weights in the plan), the unit
is relative rather than MU, or the collimator angle varies across the integrated
control points.
