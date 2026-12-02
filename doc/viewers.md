# Viewers

Specialised viewers for particular object types. The [MPR Viewer](mpr_viewer.md) (image series, RT structures/dose/registration, 3D, MLC) is documented separately.

---

## Structured Report Viewer

Opens automatically when you open a **Structured Report (SR)** instance — by double-clicking it in the tree, opening an SR file locally, or via **View Structured Report** from the tab menu. It presents the SR content as a readable, textual report rather than a raw attribute tree.

**What it shows:**

- The report **title** (from the root concept name).
- A header with the patient (name, ID, birth date, sex), the study (date,
  description, accession number), the content date and, for a verified
  report, who verified it and when — each only when the SR carries it.
- Status flags — **Completion** and **Verification**.
- A hierarchical, collapsible view of the report content:
  - CONTAINER nodes become sections you can expand/collapse.
  - TEXT nodes render as paragraphs.
  - CODE / NUM / DATE / TIME / UIDREF nodes render as labelled values.
  - IMAGE / COMPOSITE / WAVEFORM nodes show their referenced SOP UIDs.
  - Concept modifiers are shown indented.

**Export — Save as…:** the **Save as…** button writes the report as a **PDF** or a **Markdown** file; pick the type in the save dialog (the file name's extension decides). The default name is the report title. Both carry the same content — the header, the status flags, the heading hierarchy and the nested content (long texts as quotes with their line breaks). The PDF is A4 with the report title and the patient in every page's footer. It is set in an embedded Helvetica-compatible font covering Western European text; other characters (Greek, Cyrillic, CJK, …) print as `?` — use Markdown for those reports. A message next to the button says where the file went, or why it could not be written.

> To inspect the underlying DICOM attributes of an SR instead of the rendered report, use **View DICOM attributes** from the instance context menu.

---

## PDF Preview

Opens when you open an **Encapsulated PDF** instance (treatment summaries, physics QA reports, scanned referrals, consent forms, usually modality `DOC`): by double-clicking it in the tree, double-clicking a `DOC` series (its first PDF is shown), **Preview PDF** from the instance context menu or an attribute tab's menu, or by opening such a file locally (File → Open, drag & drop, command line). The PDF is recognised by its SOP class, whatever the modality says.

The preview is meant to tell the right document from the wrong one. It is not a full PDF reader: there is no zoom, text selection or printing. Use the system PDF viewer for those.

**What it shows:**

- The document title (from *Document Title*), its type (concept name) and the page count.
- A **Burned-in annotation: YES** badge when the instance declares that the content identifies the patient.
- A ⚠ marker when something about the document looks wrong (a MIME type other than `application/pdf`, a missing `%PDF-` header, a length attribute that doesn't match). Hover over it for the details.
- The pages, scaled to the width of the panel, in one vertical scroll. The indicator on the right shows the page at the top of the view. Pages render in the background, so a dense scan may stay a white placeholder for a moment. After you resize the window, the pages render again at the new width.

**Buttons:**

- **Open in PDF viewer** opens the document in the application your system uses for PDFs. Double-clicking a page does the same.
- **Save PDF…** writes the document to a file you choose, named after its title.

**Find (Ctrl+F):** with the pointer over the preview, **Ctrl+F** opens a search bar under the header. Type to search all pages at once. Case is ignored, and a phrase also matches where it wraps onto the next line. Every match is highlighted in yellow and the current one in orange. The view scrolls to the current match if it isn't already on screen. The first match shown is the one on or after the page you are looking at.

- **Enter** / **F3** or **▶** goes to the next match; **Shift+Enter** / **Shift+F3** or **◀** goes to the previous one. The counter shows `n / total`.
- **Esc** or **✕** closes the bar. The search text is kept for the next **Ctrl+F**.
- Only text stored in the PDF can be found. A scanned document without an OCR text layer shows *No searchable text*. An OCR layer (invisible text over the scan) is searched.
- Highlights are placed from the font's nominal size, so they can sit a little high or low on unusual fonts.

If the preview can't show the document (it is password-protected, damaged, or not a PDF at all), the tab says so. **Open in PDF viewer** is still available, and your PDF viewer can ask for a password.

**Temporary copies.** **Open in PDF viewer** writes the document to a folder named `dicom-browser-pdf-…` in your system's temporary directory, under the document title. On Linux and macOS only your user account can read that folder. Closing the preview tab leaves the file in place, so a document open in your PDF viewer stays open. The folder is deleted when the app exits. If the app crashes instead, the next start deletes any such folder that is more than a day old. The copies contain patient data, so if you copy one somewhere else, it is yours to look after.

> To inspect the instance's DICOM attributes, use **View DICOM attributes** from the tab menu or the instance context menu.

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

### Beam dynamics

**Dynamics…** on the control-point row opens a graph of what the beam does
*between* its control points, plotted against the gantry angle they carry. Up to
four panels share that one axis:

- **Meterset per segment** — how much beam is delivered from one control point to
  the next. This is the *difference* of the cumulative meterset weight, not the
  cumulative value.
- **Meterset per degree** — the same figure divided by the segment's rotation.
  This is the quantity a VMAT plan actually fixes: on the machine both the dose
  rate and the gantry speed are free, and what the plan pins down is their ratio.
  Where MU/° peaks, the delivery must either raise the dose rate or slow the
  gantry.
- **Fastest leaf** — every leaf position compared with its position at the
  previous control point, in mm per degree, reporting the leaf that moves
  fastest. A stacked dual-layer MLC gets one curve per layer, in the same colours
  the aperture legend uses.
- **Gantry speed** — the rotation per segment, or degrees per second under an
  assumed dose rate (see below).

Every value belongs to the interval *between* two control points, so each is
drawn as a step spanning that interval rather than as a line through the control
points. Hovering reads out the segment under the cursor — angles, meterset, and
the fastest leaf of each layer by number and bank; clicking selects that
segment's control point, so the aperture canvas follows the graph. The white
line marks the control point currently selected.

The x axis is the gantry angle, *unwrapped* so that an arc crossing 0/360°
stays continuous, with the tick labels showing the angle the plan writes. The
beam always reads left to right in plan order, so a counter-clockwise arc has a
descending axis. A beam whose gantry never moves has no angle axis: it is
indexed by control point instead, and the leaf panel switches to mm per segment.

**The dose rate is an assumption.** A plan carries no time, so nothing in it
gives a speed in seconds. Set a maximum dose rate — 600 MU/min is conventional
for a flattened beam, FFF beams run far higher — and the graph derives the
segment's shortest possible duration from it, and from that the gantry speed in
°/s, leaf speed in mm/s, and the beam's minimum on-time. Read those as *bounds*:
they are the fastest an axis would have to move if the segment ran at full dose
rate. Where that exceeds what a machine can do, the delivery must slow down —
which is what the panel is for. The dashed 6 °/s line is a nominal
one-rotation-per-minute limit, not a commissioned value for any machine. Plans
without `BeamMeterset` carry no MU at all, so the per-second mode is unavailable
for them.

Warnings appear under the panels whenever a number means something narrower than
its axis says: the meterset weighting had to fall back, the unit is relative
rather than MU, segments hold the gantry still (every per-degree value is
undefined there and the curves break), leaf positions could not be compared, or
the gantry reverses so the plot retraces part of its axis.
