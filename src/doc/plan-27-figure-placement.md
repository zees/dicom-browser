# Plan 27 — Where on the patient the isocenter is

Status: **proposed** (2026-08-04). Not implemented.

Follow-on to [plan-26](plan-26-mlc-room-view.md), which put a schematic treatment room in
the MLC pane. The room draws the machine from real numbers — gantry angle, table angle,
SAD — and the patient from one placeholder: the isocenter sits at the mannequin's own
origin, roughly the pelvis, whatever the plan treats. A brain plan is drawn with the beam
entering the hip.

This plan slides the **table top and the patient on it** along the couch's long axis so
that the treated region sits at the isocenter, and guesses that region from the words the
plan already carries.

## Feasibility

Yes. Most of the guess can be made from strings already in memory where the badge is
drawn ([mlc_pane.rs](../ui/mpr_viewer/info_pane/mlc_pane.rs)); the best source needs a
handful of lines in the plan worker.

### The site the plan states outright

The RT Plan can say the site directly, at root level. Three tags, all optional:

| Tag | Name | Notes |
|---|---|---|
| `(3010,0077)` | Treatment Site, LO 1 | Current — but it belongs to the *second-generation* RT objects (RT Physician Intent / RT Prescription). Vendors do write it into classic RTPLAN objects; read it wherever it turns up |
| `(3010,0078)` | Treatment Site Code Sequence, SQ 1 | The coded form: `CodeValue` / `CodingSchemeDesignator` / `CodeMeaning`, normally a SNOMED body structure |
| `(300A,000B)` | Treatment Sites, LO 1-n | **Retired**, but it was the RT General Plan module's own field for exactly this and older TPS output still carries it. Retired data is still data |

Worth reading `(300A,0009)` Treatment Protocols and `(300A,0004)` RT Plan Description at
the same time — same tier, same one-line cost, and a protocol name often carries the site
(`Prostate 60/20`).

None of these is parsed today. Adding them is ~15 lines in
[rtplan_worker.rs](../app/rtplan_worker.rs) plus a `site: PlanSite` field on `RtPlan`,
following the file's existing `prim_str`/`sequence_items` pattern. The parse must log at
`debug!` what it found — including "nothing" — because whether the local TPS writes any of
this is the one thing that decides how much the rest of this plan has to do.

**A code beats every keyword.** When the code sequence is present with a scheme of `SCT`
or the retired `SRT`, a small table of body-structure codes decides the region outright,
with no vocabulary involved. The table should be built from codes verified against the
standard (and against what the local plans actually carry) at implementation time, not
transcribed from memory — a wrong code value is a silent misclassification. When the code
is unknown, its `CodeMeaning` falls through to the keyword path below, where it does well:
it is a controlled vocabulary, so it tokenises cleanly.

### The strings already in memory

| Source | Where | Notes |
|---|---|---|
| Plan label | `viewer.rt_plan.label` | RTPlanLabel, falling back to RTPlanName ([rtplan_worker.rs:205](../app/rtplan_worker.rs#L205)) |
| Beam name / description | `rt_plan.beams[].name`, `.description` | often the site (`Brain LAO`, `Prostate ARC1`) |
| Dose reference descriptions | `rt_plan.dose_ref_points[].description` | usually the target's name |
| ROI names **and their type** | `viewer.structures[].name`, `.interpreted_type` | `PTV`/`CTV`/`GTV` vs `ORGAN` is the strongest signal in the list |
| Series description | `viewer.series_description` | `CT Kopf`, `Planungs-CT Becken` |

The one genuinely authoritative *image* tag, **BodyPartExamined (0018,0015)** on the CT
series, is not parsed either, and on planning CTs it is empty or wrong often enough that
it cannot be the only input. It belongs in the source list, not in place of it — worth
adding later, with the keyword guess as the fallback.

## The three positions

`BodyRegion::{Head, Torso, Pelvis}`, each a landmark on the mannequin's own axis. The
shift is `−landmark_z`, so the landmark lands on the isocenter:

| Region | Landmark | z (figure units) | Shift | Reads as |
|---|---|---|---|---|
| Head | `HEAD_CENTER` | +0.85 | −0.85 | couch retracted, head in the beam |
| Torso | torso mid, `(0.645 + 0.020)/2` | +0.33 | −0.33 | lower thorax / upper abdomen |
| Pelvis | figure origin | 0.0 | 0 | **exactly today's picture** |

The landmarks are read out of the plan-25 geometry, not restated as constants, so a
reshaped mannequin moves them with it.

**The table top moves; the base does not.** The pedestal is bolted to the floor and the
top slides over it — that is what a longitudinal couch position *is*, and it is also what
keeps the couch from appearing to float away from its base. `patient_parts()` splits into
a shifted group (figure + slab) and an unshifted one (pedestal).

The shift goes in **before** the table rotation, in the patient's own frame. The plan-26
invariant — the table angle is applied exactly once, in `rot_vertical` about the isocenter
— is untouched, and the frame-equivalence test keeps holding because both of its branches
build from the same `patient_parts()`.

## The framing problem, and the room window

Shifting the body by 0.85 units grows the cylinder it sweeps under a table kick from a
radius of 1.06 to about 1.9. Feed that to `fit_envelope` and the machine shrinks to
roughly 60 % — a head plan and a pelvis plan would draw the same linac at two different
sizes, which is the failure plan-26 introduced the fixed envelope to avoid.

The fix is to keep the envelope exactly as it is and **clip the body to it**: a fixed
window along the couch axis, the couch's present extent, with everything beyond the foot
edge clamped onto it. The couch and the patient's legs then run out of the picture, which
is what a room photograph looks like anyway. Concretely, clamping every point's couch-axis
coordinate to the window is exact for the couch slab (a box) and bulges an already
schematic mannequin by at most a millimetre of badge at the cut.

Rejected alternatives: growing the envelope (machine size varies per plan — no); dropping
whole parts outside the window (a foot vanishing while the shin stays reads as an
amputation).

## Guessing the region

One vocabulary, several sources, different weights, in `body_region.rs` — pure, no egui,
all of it testable:

```rust
pub(super) enum BodyRegion { Head, Torso, Pelvis }
pub(super) fn classify(sources: &Sources) -> Option<BodyRegion>;
```

0. **A known treatment-site code decides it**, before any of the following runs.
1. **Tokenise**, don't substring-match. Uppercase, split on everything that is not a
   letter, drop digits: `PTV_Brain60` → `PTV`, `BRAIN`. Substring matching is how `EAR`
   matches `HEART` and `HIP` matches `WHIPPLE`; token equality (plus a short list of
   two-word phrases like `BRAIN STEM`, `CAUDA EQUINA`) does not.
2. **Score by source class, not by count.** Each class contributes to a region *at most
   once*, so a pelvis structure set full of abdominal OARs (`Bowel`, `Kidney`, `Aorta`)
   cannot outvote its one `PTV_Prostate`:

   | Class | Weight |
   |---|---|
   | Treatment Site / Treatment Sites / unmatched code's `CodeMeaning` | 6 |
   | ROI with `interpreted_type` PTV/CTV/GTV (or a name starting with one) | 4 |
   | Plan label, description, protocols, beam names/descriptions, dose reference descriptions | 3 |
   | Other ROI names | 1 |
   | Series description | 1 |

   The top weight is not deference to the tag's rank in the standard — it is that a field
   whose whole purpose is to name the treated site, when someone bothered to fill it in,
   is worth more than a name that happens to contain a site word.
3. **Highest total wins.** A tie, or no hit at all, returns `None` → the pelvis placement,
   so an unclassified plan looks exactly as it does today.

Vocabulary, from your lists plus the obvious neighbours — and in German as well as
English, since the labels in this data are frequently German:

- **Head** — brain, cerebrum, cerebellum, brainstem, chiasm, optic, eye, lens, retina,
  orbit, cochlea, ear, parotid, pituitary, hypophysis, skull, scalp, glioma, GBM, mets
  (only with a head word), hirn, kopf, auge, linse, schädel
- **Torso** — lung, pulmo, heart, cor, liver, hepar, pancreas, kidney, renal, stomach,
  gastric, oesophagus, esophagus, aorta, mediastinum, breast, mamma, rib, diaphragm,
  lunge, herz, leber, niere, magen, speiseröhre, brust
- **Pelvis** — prostate, bladder, rectum, urethra, seminal, hip, femur, femoral, uterus,
  cervix uteri, ovary, anal, sigmoid, coccyx, sacrum, prostata, blase, rektum, hüfte,
  gebärmutter

**Deliberately in no list:** `SPINE`, `CORD`, `SPINALCORD`, `NODE`, `LN`, `PTV`, `CTV`,
`GTV`, `BODY`, `EXTERNAL`, `SKIN`, `MARKER`. They span the whole body or say nothing about
the site; a word that is ambiguous should abstain, not vote. `CERVICAL SPINE` and
`LUMBAR SPINE` as phrases can be added if the abstention proves too cautious in practice.

## Changes

| Piece | Where | LOC |
|---|---|---|
| Parse the treatment-site tags into a `PlanSite` on `RtPlan` | `rtplan_worker.rs`, `model/rt_plan.rs` | ~25 |
| `BodyRegion`, tokeniser, keyword table, code table, `classify` | `body_region.rs` (new) | ~130 |
| Landmark shift + room-window clamp; pedestal split out | `linac_room.rs` | ~30 |
| Gather the sources, pass the region to `draw` | `mlc_pane.rs` | ~15 |
| Tests | `body_region.rs`, `linac_room.rs` | ~100 |

Cost per frame is a few dozen short strings tokenised — well under the beam-plane texture
it sits on. If it ever shows up, memoise it next to `bev_state.active_beam`.

Tests: `HEART` does not score as `EAR`; a prostate plan whose structure set carries a
dozen abdominal OARs still classifies as Pelvis; a plan with nothing recognisable returns
`None` and renders identically to today (a pin worth having — it is the "changed nothing
for most plans" guarantee); the landmark for each region projects onto the isocenter
cross; the fit envelope, and therefore the machine's size on screen, is identical for all
three regions; plan-26's frame-equivalence and table-angle tests still pass with a shift
applied.

## Risks

- **A guess drawn as confidently as a measurement.** The room already says "schematic",
  but a body region is the first thing in this widget that is *inferred* rather than read.
  The mitigation is the abstention rule above — and that being wrong costs a picture, not
  a number: the pane's angle read-out and the beam-plane image stay the authority.
- **Free text is free.** Sites are abbreviated (`Pros`, `Mamma re`), coded (`H&N`), typo'd
  and localised. The table will need to grow from real labels; it should live in one place
  and be trivial to extend, which is why it is its own module.
- **The good tags may simply not be there.** `(300A,000B)` is retired and `(3010,0077)`
  properly belongs to the second-generation RT objects, so a classic RTPLAN from an older
  TPS may carry neither. The keyword tiers stay the workhorse and the coded path is a
  bonus — which is also why the parse logs what it found, so the question can be answered
  from the log of any plan rather than guessed at here.
- **Three positions is a coarse quantisation.** Head-and-neck lands on Head, a lower-limb
  plan on nothing. Both are honest at this resolution; the alternative is a continuous
  placement, which needs a real superior-inferior coordinate the plan does not carry.
- **The couch runs out of frame.** Intended, but it does mean the foot end of the table is
  no longer a thing you can point at. Nothing in the widget ever depended on it.

## Open decision

**Should an unclassified plan look like today's pelvis placement, or a neutral mid-torso
one?** Recommended: today's, so the change is invisible for every plan it cannot classify.
