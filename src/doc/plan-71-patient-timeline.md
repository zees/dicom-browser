# Plan 71 — Patient timeline in the Series Overview

## Goal

A fourth Series Overview layout, **📅 Timeline**, next to ▦ Grid / ☰ List /
🔗 Registrations. It shows the patient's data sets on a vertical time axis with
the newest on top. After the series query, it looks at what the patient actually
has and picks the scale itself. A patient with two or three studies from the
last few weeks gets a roomy day/week axis with the series spelled out. A
patient with dozens of follow-ups every three months over several years gets a
dense month/year axis, where long quiet stretches are compressed so they don't
leave empty screen.

## Decisions (agreed with the user)

| Question | Decision |
|---|---|
| Unit on the axis | One **event per study**. Collapsed, it shows a header and a strip of its series thumbnails. Expanded, it shows the ☰ list rows. |
| Registration links | **Not drawn.** This is a pure chronology; 🔗 stays the place for REG structure. |
| RT objects | **Markers** on the same axis, one per dated RT bundle (plan date, else structure set date). |
| Placement | A **4th view mode of the Series Overview** half. It reuses the rows, thumbnails, filter, row menus and thumbnail queue. |

## Design

### Model: `src/model/timeline.rs` (pure, unit-tested)

No egui. Input is plain data, output is a layout in abstract units that the UI
scales to pixels.

```rust
pub struct TimelineEvent {
    pub study_uid: String,          // identity: never an index
    pub day: i32,                   // days since 1970-01-01 (chrono NaiveDate)
    pub secs: u32,                  // earliest time of day, for same-day order
    pub series: Vec<usize>,         // indices into SeriesOverviewState::rows, display order
}
pub struct TimelineMarker {         // an RT bundle
    pub bundle_idx: usize,          // RtBundleState::bundles is index-addressed
    pub day: i32,
    pub secs: u32,
    pub label: String,
}
pub enum TickUnit { Day, Week, Month, Quarter, Year }
pub enum Density { Detailed, Normal, Compact }
pub enum TimelineScale { Auto, Detailed, Normal, Compact } // user override
pub struct TimelinePlan {
    pub density: Density,
    pub tick: TickUnit,
    pub segments: Vec<AxisSegment>, // piecewise-linear axis, see below
}
pub enum AxisSegment {
    Linear { from_day: i32, to_day: i32 },
    Break  { from_day: i32, to_day: i32 }, // drawn as "⋯ 14 months"
}
```

- `build_events(rows, shown) -> (Vec<TimelineEvent>, Vec<usize> /*undated*/)`:
  groups the already filtered and sorted `shown` rows by study. The event date
  is the **earliest** dated series of the study (`SeriesPreviewRow::sort_key`,
  which already falls back to the study date). A study without any parseable
  date goes to the **Undated** list, drawn at the bottom. It is never placed at
  the epoch, the same rule `overview_view::compare` follows.
- `build_markers(bundles, needle) -> (Vec<TimelineMarker>, usize /*undated*/)`:
  reuses `RtBundle::sort_key` and `matches_filter`. Dose-only bundles are
  undated (RTDOSE has no date). They are counted, not placed.
- `plan_scale(events, markers, override) -> TimelinePlan`: the scale decision
  (next section).

### The scale decision

Run once per frame over the event days (cheap: O(n) after a sort). These are
the inputs:

- `n` = number of events, and `span` = newest − oldest day.
- `typical_gap` = the median of the gaps between consecutive event days, which
  ignores same-day pairs. The median, not the mean, so one multi-year pause
  does not set the scale.

**Density** (unless the user overrides it):

| Condition | Density | Event drawn as | Expanded by default |
|---|---|---|---|
| `n ≤ 4` **or** `span ≤ 60 d` | Detailed | header + full ☰ rows | yes |
| `n ≤ 20` and `span ≤ 3 y` | Normal | header + thumbnail strip (≤ 8, "+k") | no |
| otherwise | Compact | one line: date · modality chips · study description · series count | no |

**Tick unit** from `span`: ≤ 3 wk → Day, ≤ 4 mo → Week, ≤ 2 y → Month,
≤ 6 y → Quarter, else Year. Year boundaries are always drawn as a band label
("2024"), and the label stays visible at the top of the viewport while you
scroll through that year.

**Placement.** The axis is time-proportional, with two corrections:

1. `px_per_day` is chosen so that `typical_gap` maps to about 1.5× a collapsed
   event's height for the density, clamped to [0.5, 40] px/day.
2. **Push down:** events never overlap. Each event's y is
   `max(proportional_y, prev_bottom + gap)`, so a burst of studies in one week
   becomes a tight stack instead of overprinting.
3. **Break:** a gap longer than `max(6 × typical_gap, 180 d)` becomes an
   `AxisSegment::Break`. It is drawn with a fixed height, a zig-zag in the axis
   and a "⋯ 14 months" label, so a five-year pause before a recurrence does not
   cost five screens of nothing.

Between two consecutive events, a small interval label on the axis
("6 wk", "3 mo") states the gap explicitly. This is what makes a follow-up
rhythm readable at a glance, whatever the scale.

Because of the push-down and the breaks, the drawn axis is honest **only
locally**. Ticks are therefore drawn per `Linear` segment and are never
interpolated across a break. A pushed-down event gets a short leader line from
its true date on the axis to its card.

### State: `SeriesOverviewState` (display-only additions)

- `timeline_scale: TimelineScale` (default `Auto`).
- `timeline_expanded: HashMap<String /*study uid*/, bool>` holds only the
  user's explicit toggles. Absent means "density default", so an Auto
  re-scale does not fight the user's choices.

`rows` is neither reordered nor filtered. Events hold row indices that are built
from `shown` each frame (the same contract `visible_rows` already keeps).

### UI: `src/ui/series_overview/timeline.rs`

- `show_timeline_view(ui, state, shown, markers, sink)`, called from the same
  branch in `show_series_overview` as `registrations::show_registration_view`.
- **Axis column** on the left (about 70 px): date ticks, year bands, interval
  labels, breaks and RT marker diamonds (◆, in the RT Bundles accent colour).
  Hovering a marker shows the bundle tooltip; double-clicking it raises the
  bundle's `view_action` (make it `pub(crate)` in `rt_bundle_viewer.rs`). Its
  menu is the bundle menu, if the `pending`/`images` arguments can be passed
  cheaply. Otherwise v1 offers only Open.
- **Event cards** to the right, with a collapsing header:
  `▸ 2026-03-12 · CT, MR · Thorax follow-up · 5 series`. Expanded cards use
  `show_list_row` per series, so click, double-click and ⋮ behave exactly as in
  ☰. Collapsed Normal cards draw mini thumbnails with the existing card texture
  path and **insert their UIDs into `sink.visible`**, so the thumbnail queue
  prioritises what is on screen. Compact lines request no thumbnails.
- **Header row** (`show_header`): when the timeline is active, a small scale
  combo `Auto · Detailed · Normal · Compact` is shown. In Auto it reads
  "Auto (Normal, months)", so the decision is visible. "Group by study" is
  disabled (the timeline already groups by study), and so is a Name sort: the
  hover text says the timeline is always by date. The direction arrow is
  honoured: ascending puts the oldest on top.
- The **filter** and **Images only** apply as usual. An event whose series are
  all filtered out disappears, and markers are filtered with
  `RtBundle::matches_filter`.
- A footer reads "Undated: k studies, m RT bundles", with the undated studies
  listed as Compact lines.

### Plumbing the RT markers

The markers come from the *other* half (`PatientOverviewTab::rt_bundles`).
`show_patient_overview` builds `Vec<TimelineMarker>` from `tab.rt_bundles`
before the split is drawn (disjoint field borrow) and passes
`rt_markers: &[TimelineMarker]` plus `rt_bundles: Option<&RtBundleState>` in a
new `SeriesOverviewPanel` field. If the RT query is still running, the axis
simply gains its markers when it lands. Nothing waits for it.

### Touch points

| File | Change |
|---|---|
| `src/model/overview_view.rs` | `OverviewViewMode::Timeline` |
| `src/model/timeline.rs` (new) + `model/mod.rs` | events, markers, `plan_scale` |
| `src/model/series_overview.rs` | `timeline_scale`, `timeline_expanded` |
| `src/ui/overview_common.rs` | 📅 button in `show_panel_header` (Series only, like 🔗) |
| `src/ui/series_overview.rs` | dispatch, header controls, `Timeline` arm in `show_entries` |
| `src/ui/series_overview/timeline.rs` (new) | drawing |
| `src/ui/rt_bundle_viewer.rs` | `Timeline` in its view-mode match (falls back to grid); expose `view_action` |
| `src/ui/patient_overview.rs` | build markers, pass to the panel |

No worker, backend or cache changes: everything needed (series date and time,
study date, RT plan and structure set dates) is already queried.

## Tests (model, machine-independent)

- `build_events`: series of one study merge; the earliest date wins; series
  without dates fall back to the study date; fully undated studies go to the
  undated list.
- `plan_scale`:
  - 3 studies within 4 weeks → Detailed, Day/Week ticks, no break.
  - 24 studies quarterly over 6 years → Compact, Quarter/Year ticks.
  - 5 studies quarterly + a 4-year pause → one `Break`, with the rest linear.
  - Same-day studies → push-down, not overlap; the order is stable by time,
    then study UID.
  - An override beats Auto.
- `build_markers`: dose-only bundles are counted as undated; the filter
  applies.

## Manual test checklist (user)

1. A patient with 2–3 recent studies: Detailed, expanded rows, day/week ticks.
2. A long follow-up patient: Compact or Normal, year bands, interval labels and
   a break across a long pause.
3. A patient with RT plans: diamonds at the plan dates, the tooltip, and a
   double-click opens the bundle.
4. Filter, Images only and the direction arrow behave as in the other layouts.
   Thumbnails fill in for the visible Normal cards.
5. The scale override combo works, and collapse/expand toggles survive
   re-scaling.

## Implementation notes (deviations from the design above)

- **There are no leader lines, and time runs only between entries.** An entry
  stands for one moment, so its height is not time: each gap is
  `Δdays × px_per_day` measured from the upper entry's *bottom* to the next
  entry's top (at least `gap`), and ticks are interpolated in that free space
  only. The first version measured top to top and only kept entries from
  overlapping. A study expanded to 15 series then had the weeks to the next
  study (e.g. Monday ticks for all of September) painted beside its own rows,
  and the next study sat just 6 px below it.
- **Scale target:** a typical gap leaves about **one** collapsed event's height
  of free space (top to top about 2×), room for the interval label and ticks.
- **Entries draw with `item_spacing.y = 0`, clipped to their slot.** egui's
  default 3 px item spacing after the header and every row made an expanded
  study 3·n + 1 px taller than `shape_height`, so a long one overlapped the
  entry below it.
- **Break rule:** a gap becomes a break when it is at least 60 days and at
  least 4× the median of the *other* gaps between studies (or there is no
  other gap), **and** it would leave more than max(3 × reference height,
  120 px) of empty space. The axis scale comes from the median of the gaps
  that do *not* stand out.

  The first version used 6 × the median of all gaps. With only a few studies
  (e.g. 2018, 2022, 2023) the long pause dominates that median, so it was
  never cut. It also dragged the scale down to the 0.5 px/day floor, which
  turned 3.8 years into about 700 px of empty axis. Measuring each gap
  against the *others* fixes that. The 60-day floor keeps 2–3 studies within
  a month, where "the other gaps" are just one or two numbers, on a plain
  axis.
- **Only New Year is ticked; there is no tick unit.** Day, week, month and
  quarter ticks labelled nothing but empty axis: every entry shows its own date,
  and every gap is labelled with its length. Weekly ticks 17.08. … 05.10.
  between two studies seven weeks apart were pure noise. `TickUnit`/`tick_unit`
  are gone, and the Auto label shows only the density. The scale still comes
  from the studies' span, and from the markers' span only when there are no
  dated studies.
- **Markers are entries in the card column** (a single coloured line: kind ·
  label · date), each with a ◆ on the axis. They are not labels squeezed into
  the axis column. Their menu offers only "Open" (double-click). The full
  bundle menu stays in the RT Bundles panel.
- **Name sort is ignored** by the timeline, which is always ordered by date;
  the direction arrow still applies. The shared sort control is not disabled
  because the RT half still uses it, so the scale combo's tooltip explains
  this instead.
- **The mini thumbnails** in a collapsed strip support click and double-click
  but have no ⋮ menu. A "+k" slot expands the study.
- **`TimelineScale` is `Auto | Fixed(Density)`.**
- **A marker and its bundle are selected together.** Clicking a marker sets
  `RtBundleState::highlight` (by `RtBundle::key`: the plan's SOP UID, else
  the structure set's, else the first dose's) and a one-shot
  `scroll_to_highlight`. The RT half outlines that card or row and scrolls to
  it. Clicking a card selects it too, and its marker is outlined. Rows are
  not a way to select, because a click area over the header would cover the
  View button. `SeriesOverviewAction::SelectRtBundle` is handled inside
  `ui::patient_overview` and never reaches the app.
- **Folding a study yourself always goes down to the header line.** The density
  only sets how an untouched study starts: Detailed starts with rows, Normal
  with the strip, Compact with the line. Folding from rows back to the strip
  kept the thumbnails and most of the height, so the click barely seemed to do
  anything.

## Bridges to the 🔗 view (added later)

The two layouts answer different questions — 🔗 *what is aligned to what*,
📅 *when* — and merging them would do both worse. DICOM carries no attribute
for what a registration *means*: a same-session CT–MR fusion and a follow-up
aligned to its baseline have the same kind of matrix. The one observable hint
is the time between the two image sets, so both views now state it and leave
the reading to the user.

- **Time on every registration edge.** In 🔗 the chip on a connector carries
  the distance between the two series' dates under it ("same day", "4 mo",
  from `model::timeline::days_apart`), a cross link appends it to its line,
  and the chip tooltip spells it out ("Series dates 4 mo apart").
- **🔗 chip on a timeline study.** A study that takes part in a registration
  wears `🔗 n` (distinct REGs) at the right end of its header. The header and
  chip tooltips list each registered pair as `own → other · REG · 4 mo`
  (`model::partners_of`; a same-study pair is listed once). Clicking the chip
  switches the layout to 🔗, outlines the study's registered series there
  (`registration_highlight`, by UID) and scrolls to the first one. The
  highlight is cleared as soon as another layout is shown.

## Not in scope

- Registration arcs on the timeline (🔗 covers them; the chip above is the
  bridge). Worth revisiting only if the chip and the gap labels still leave
  you switching between 🔗 and 📅 to answer one question.
- Times relative to an anchor ("RT + 3 mo"). The interval labels cover the
  common case; an anchor can be added later.
- A horizontal timeline, or one spanning both halves of the tab.
- Zooming the axis with the mouse wheel. The scale override is the v1 control.
