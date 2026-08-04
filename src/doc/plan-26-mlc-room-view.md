# Plan 26 — Room's-eye linac model in the MLC pane

Status: **implemented** (2026-08-04; awaiting manual GUI verification).

Follow-on to [plan-25](plan-25-orientation-figure.md), which put a patient-orientation
mannequin in the MPR viewports, the 3D pane and the MLC pane. This replaces the MLC
pane's badge — and only that one — with a schematic treatment room.

Visual proposal + working prototype (drive the gantry and table angles, compare
viewpoints): <https://claude.ai/code/artifact/71a4fb5b-ffbc-4eae-a490-edb6130dd96c>

> **Revisions.** The first draft drew the gantry as a ring; a linac is not a ring, so the
> ring is gone, the head moved out to the source-axis distance where the ring used to be,
> and the machine is now an L as wide as the couch. The widget also moved from the patient
> frame to the **room** frame: the machine is fixed and a table kick turns the couch. Both
> changes moved the recommended viewpoint. **Settled 2026-08-03: the camera is Room ¾ and
> the badge is 160 px** — both fixed constants, not settings.

## Context

The plan-25 badge answers *"which way is the patient facing"*. That is the right
question in an MPR viewport, where the patient is the subject. The MLC pane's subject is
the delivery — gantry angle, table angle, where the source is relative to the body — and
there the mannequin is close to useless: it is drawn **from the source**, so the machine
is precisely what it cannot show. It also reshapes on every control point, which reads as
the patient moving rather than the gantry.

The room view steps outside the patient frame entirely: stand in the room, watch the
machine turn, and let the couch move when the plan says it moves.

## Design — the camera is bolted to the room

Everything else in this viewer works in patient LPS, where a table kick reads as the
gantry's orbit plane tilting around a patient who never moves. That is correct, and it is
the wrong frame here: it makes the gantry wander off its own axis, and the same gantry
angle lands somewhere different on screen for every table angle.

The widget therefore works in the **room** frame. The rotation axis is fixed, the stand
never moves, gantry 0 is always straight up, and a table kick turns the couch and the
patient on it — exactly as it does in the room. The two frames are the same rigid scene:
rotating the room-frame model by `+t` about the vertical through the isocenter reproduces
the patient-frame one (verified to < 1e-9 over all gantry/table pairs).

**Invariant — the table angle is applied exactly once.** It goes into the patient/couch
transform, `R_y(−t)` about the isocenter, and the machine is then built with
`beam_direction(g, 0)`. Feeding it to both produces a scene rotated twice that looks
almost right, which is the worst kind of wrong. Same shape as the MPR viewer's "the
`materialize_*` functions do the origin shift exactly once".

The gantry angle still comes from `bev::beam_direction(g, 0)`
([bev.rs:250](../ui/mpr_viewer/bev.rs#L250)) — the same tested function that drives the
beam-plane image beside it, so the two cannot disagree about where the source is. The
couch rotation is a plain rotation about the room vertical, which for a head-first supine
patient is their anterior–posterior axis.

Rendering reuses the plan-25 pipeline unchanged — project onto a `ViewBasis`,
convex-hull each part, sort far-to-near, fill with a lit gradient.

### The gantry is an L, and at gantry 0 it is upside-down

The rotating structure is an **L**: a long member parallel to the rotation axis at the
SAD, and a short radial member closing it onto the axis at the gantry face, where it
turns inside the fixed stand. The head sits at the free end of the long leg, aimed back
at the isocenter.

Both legs are **as wide as the couch** — 0.53 figure units across, the slab's own width —
so the machine reads as one structure spanning the patient rather than a rod parked beside
a table. Each leg runs *past* the other's far face (the long leg overshoots the corner by
the short leg's thickness, and vice versa), so the corner block sits fully inside both.
Two interpenetrating convex parts are normally the one thing painter's-algorithm sorting
cannot handle; here it is safe precisely because the overlap is total and the parts share
a colour, so whichever draws second repaints the same pixels.

That geometry yields the quickest check that a build is right: **at gantry 0 the head is
above the patient, so the long leg is the top stroke and the L reads upside-down.** It
rights itself at gantry 180, when the head swings under the couch. An ordinary-looking L
at gantry 0 means the radial member is on the wrong end. Projected screen positions at the
recommended viewpoint:

| Gantry | Head | Long leg runs to | Short leg drops to |
|---|---|---|---|
| 0° | (0.15, −1.12) | (0.83, −1.58) | (0.83, −0.55) |
| 180° | (0.15, +0.93) | (0.83, +0.48) | (0.83, −0.55) |

(screen y negative = up). At 0° the horizontal stroke is at the top with the vertical
descending from its right end; at 180° the vertical rises instead.

> The coordinates are the prototype's, which put the isocenter in the chest; the
> implementation puts it at the figure's own origin, which shifts every machine part by a
> constant. The *relations* are what hold and what the tests assert — the exact pairs
> would only pin the prototype's isocenter placement.

The head sits at a **true SAD** — 1.176 figure units for a 1000 mm machine against a
1700 mm patient. The implementation should read `source_axis_distance_mm` off the beam
([rt_plan.rs:39](../model/rt_plan.rs#L39)) and fall back to 1000 mm. Nothing about the
distance is fudged; the first draft compressed the ring radius to keep the patient
legible inside it, and that compromise left with the ring. The only schematic quantities
left are ones with no clinical meaning: the arm's cross-section, the stand's size, and
the gantry face's axial offset.

## The model

| Part | Count | Built from | Why |
|---|---|---|---|
| Gantry L | 2 | Oriented boxes as wide as the couch, each overshooting the other so the corner is solid | The whole machine is two boxes. Both convex, so they depth-sort against patient and couch for free — the arm passes behind the body at gantry 180 with no extra code |
| Stand | 1 | Box on the axis, from axis-perpendicular reference vectors | Deliberately *not* built from the beam direction, so it stays still while the gantry sweeps — it is the fixed thing the L turns inside |
| Head + snout | 2 | Oriented boxes at `iso − dir · SAD` | The source, where it actually is. The snout gives the head a front, so the beam direction reads without relying on the cone |
| Couch + patient | 8 + 1 + 16 | Slab split along its length, plus a pedestal — all rotated by `R_y(−t)` about the isocenter | Splitting is not cosmetic: one long slab has a single mean depth and mis-sorts against the arm when the gantry swings underneath. The table angle enters here and nowhere else |
| Beam | 1 | Tapered hull, head face → isocenter | Translucent, drawn in depth order — the one part allowed to show what is behind it |
| Arc track | 0–15 | Thin dashed boxes on the head's path | Optional. Dashed and thin on purpose: a solid ring would put back the thing that made the first draft read as a bore |
| Isocenter | — | Screen-space cross, drawn last | Must stay visible when the arm is in front of it |

## Viewpoint — **settled: Room ¾**

A fixed camera is what makes the widget readable: the machine lands in the same place
every frame. The cost is that one viewpoint serves every beam — and dropping the ring
changed which one wins. A ring wants to be seen down its axis; an L wants the axis
*across* the view, or its long leg points at the camera and the shape collapses. Fixing
the machine in the room helps too: the rotation axis no longer moves with the table, so
both numbers below are constant for every plan instead of drifting.

*Angle clarity* is `|f · n|`, the view direction against the rotation axis: at 1.0 the
head's swing is a circle on screen, at 0.0 a line. *Arm clarity* is its complement — how
much of the long leg survives projection.

| Viewpoint | Screen right / up (table 0) | Angle clarity | Arm clarity |
|---|---|---|---|
| **Room ¾** ← chosen | L / A | 0.70 | 0.71 |
| Foot ¾ (plan-25's) | L / A | 0.90 | 0.43 |
| Side ¾ | S / A | 0.47 | 0.88 |

**Room ¾ is the camera. It is not a parameter and not a setting — one constant:**

```rust
/// Fixed room camera. Chosen once, deliberately: see plan-26. Changing it
/// re-teaches every user's reading of the widget, so it is not a knob.
const ROOM_EYE: [f32; 3] = [0.85, -0.80, -1.15];   // relative to the isocenter
const ROOM_UP:  [f32; 3] = [0.0, -1.0, 0.0];       // room vertical = patient anterior at table 0
```

It keeps the plan-25 handedness at table 0, maps the gantry to a clock (G0 up, G90 right,
G180 down) that now holds at *every* table angle, and gives the L about 70 % of its true
length. Foot ¾ reads the angle better and the machine worse; Side ¾ does the reverse and
turns the frame sideways. The other two are recorded here for the record, not as options
to ship behind a toggle.

`ViewBasis` gains `for_fixed_view(dir, up)` — the same construction as `for_camera` with
an explicit up vector instead of the `+z` world-up lock, which would be degenerate for a
camera looking along the patient axis.

## Changes

| Piece | Where | LOC |
|---|---|---|
| `ViewBasis::for_fixed_view(dir, up)` + the room preset | `orientation_figure.rs` | ~20 |
| Scene builder: gantry L, stand, couch + patient on the table transform, head, beam, arc track | `linac_room.rs` (new) | ~140 |
| Isocenter cross + arc extent from the beam's control points | `linac_room.rs` | ~30 |
| Swap the badge in the MLC pane; mannequin stays everywhere else | `mlc_pane.rs` | ~15 |
| Tests | `linac_room.rs` | ~60 |

Badge box is **160 px** — settled, up from the mannequin's 56 px. The machine spans the
whole box and the patient is only about a third of it, so 128 px was the point where the
head block and the couch stopped separating; 160 px keeps both legible without the widget
starting to compete with the aperture it sits beside.

One consequence to fix at the same time: a 160 px badge plus its 6 px inset eats 166 px of
pane width, so the hide threshold rises with it — **draw nothing below 320 px** of pane
width or height, where the badge would otherwise cover more than half the view. Fixed
size, not a scaled one: a widget that grows and shrinks with the pane makes the same plan
look like two different machines.

Per-frame cost is ~30 hulls of ≤ 8 points, once.

Tests: the head centre equals `beam_direction(g, 0) · SAD`; **the L is upside-down at
gantry 0** — the long leg's screen midpoint sits above the short leg's, and the relation
inverts at gantry 180; the corner overlap is total (each leg's cross-section lies inside
the other's extent); **the table angle rotates the patient and not the beam** — the head
position is invariant under the table angle, and rotating the room-frame scene by `+t`
reproduces the patient-frame one; the arc track ends on the beam's first and last control
point; `for_fixed_view` reproduces `for_camera` given the same direction and `+z` up.

## Open decisions — settled at implementation (2026-08-04)

1. **Arc track — shipped.** The swept range comes from `RtPlanBeam::gantry_trajectory`
   rather than from re-reading `gantry_rotation_direction` here: that function already
   unwraps the sweep and handles the plans that declare `NONE` on the first control point.
   Dashes and gaps are equal, so the track cannot close into a ring, and it is suppressed
   for a static beam and for a beam whose table angle moves (the non-coplanar risk below).
2. **Setting — none, as proposed.** `OrientationMarker::Figure` draws the room in the MLC
   pane and the mannequin everywhere else.
3. **The HFS assumption stands.** The figure is placed head-first supine, not from the
   IOP. Deriving the patient's pose belongs with `beam_direction` itself — it makes the
   same assumption, and splitting it across two places would let the badge and the beam
   plane disagree about which way the patient lies.

Two things the implementation added that the plan did not call for:

- **A fixed fit envelope.** The badge is fitted to the head's full orbit and the patient's
  swept cylinder, not to the scene's own extent. Fitting per frame — what the mannequin
  does, correctly, for a figure that never moves — would rescale the whole picture at
  every control point, which is the same failure as a badge that scales with the pane.
- **The head is a shade off the arm's colour.** At an oblique gantry angle it otherwise
  merges into the leg it hangs on, and the head is the one part that has to be findable.

## Risks

- **Painter's algorithm has limits.** Exact for disjoint convex parts, approximate the
  moment two interpenetrate. Dropping the ring removed the one place that bit (the drum
  swept through the couch pedestal at a kicked table), but the rule stands: keep parts
  disjoint by construction rather than adding a depth buffer.
- **The patient is now the thing that foreshortens.** The room frame removed the old
  failure — an orbit that went edge-on at some table angle — but moved it onto the body:
  at a 90° kick the patient lies across the view and the mannequin is seen end-on. That is
  the honest picture of the room, and the gantry stays perfectly legible.
- **It is schematic and will be read as a machine.** No jaws, no couch translation, no
  collimator rotation, no imaging arms, no real head geometry. The pane's numeric readout
  stays the authority; the widget is a picture of two angles and a distance.
- **Non-coplanar arcs** move the orbit plane during delivery. The widget stays correct
  frame by frame but the arc track would be a lie — draw it only when the table angle is
  constant across the beam.
