//! Layout model of the Series Overview's timeline view (plan-71): the
//! patient's studies on a vertical time axis, with the RT bundles as markers.
//!
//! Pure data in, layout out — no egui. The scale is decided from the data
//! itself: a handful of studies from the last few weeks get a roomy axis with
//! their series spelled out, dozens of quarterly follow-ups over years a dense
//! one, and a long quiet stretch is cut short by an axis break rather than
//! costing screens of nothing.
//!
//! **Everything here is display-only.** Events hold indices into
//! `SeriesOverviewState::rows` built from the frame's `shown` list, and markers
//! indices into `RtBundleState::bundles`; neither model is reordered.
//!
//! An item stands for one moment, so time does not run alongside it: it runs
//! only in the free space *between* items, proportionally to the days there.
//! A tall expanded study therefore never has other dates painted beside it,
//! and every gap gets room in proportion to its length.

use chrono::{Datelike, Duration, NaiveDate};

use crate::model::{RtBundle, SeriesPreviewRow};

// ---------------------------------------------------------------------------
// Dates
// ---------------------------------------------------------------------------

fn epoch() -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).expect("valid date")
}

/// A sortable `YYYYMMDD` integer (see `overview_view::sort_key`) as days since
/// 1970-01-01. `None` for a calendar date that does not exist (`20260231`).
pub fn day_number(yyyymmdd: u32) -> Option<i32> {
    let date = NaiveDate::from_ymd_opt(
        (yyyymmdd / 10_000) as i32,
        yyyymmdd / 100 % 100,
        yyyymmdd % 100,
    )?;
    i32::try_from((date - epoch()).num_days()).ok()
}

pub fn date_of(day: i32) -> NaiveDate {
    epoch() + Duration::days(day as i64)
}

/// `12.03.2026`, the format `format_dicom_datetime` prints a date in.
pub fn format_day(day: i32) -> String {
    date_of(day).format("%d.%m.%Y").to_string()
}

/// A `(date, time)` sort key as `(day, secs)`, or `None` when undated.
fn when(key: (u32, u32)) -> Option<(i32, u32)> {
    (key != (0, 0))
        .then(|| day_number(key.0))
        .flatten()
        .map(|d| (d, key.1))
}

/// The length of a gap in words a reader takes in at a glance: `5 d`, `6 wk`,
/// `3 mo`, `4.5 y`.
pub fn format_gap(days: i32) -> String {
    let days = days.abs();
    if days < 14 {
        format!("{days} d")
    } else if days < 63 {
        format!("{} wk", (days as f32 / 7.0).round() as i32)
    } else if days < 730 {
        format!("{} mo", (days as f32 / 30.44).round() as i32)
    } else {
        let years = days as f32 / 365.25;
        let tenths = (years * 10.0).round() as i32;
        if tenths % 10 == 0 {
            format!("{} y", tenths / 10)
        } else {
            format!("{years:.1} y")
        }
    }
}

// ---------------------------------------------------------------------------
// Events and markers
// ---------------------------------------------------------------------------

/// One study on the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineEvent {
    /// The identity of the event — never its position.
    pub study_uid: String,
    /// `(day, secs)` of the study's earliest dated series; `None` when no
    /// series (nor the study) carries a usable date.
    pub when: Option<(i32, u32)>,
    /// Indices into `SeriesOverviewState::rows`, in display order.
    pub rows: Vec<usize>,
}

/// Group the shown rows by study.
///
/// An event is dated by its **earliest** series — the visit started then —
/// using the row's own sort key, which already falls back to the study date.
/// Dated events come newest first (ties break on study UID, so the order is
/// stable); undated ones follow in the order they first appear, never placed
/// at the epoch.
pub fn build_events(rows: &[SeriesPreviewRow], shown: &[usize]) -> Vec<TimelineEvent> {
    let mut events: Vec<TimelineEvent> = Vec::new();
    for &i in shown {
        let row = &rows[i];
        let at = when(row.sort_key());
        match events
            .iter_mut()
            .find(|e| e.study_uid == row.study_instance_uid)
        {
            Some(ev) => {
                ev.rows.push(i);
                ev.when = match (ev.when, at) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
            None => events.push(TimelineEvent {
                study_uid: row.study_instance_uid.clone(),
                when: at,
                rows: vec![i],
            }),
        }
    }
    // Stable sort: undated events keep their order of first appearance.
    events.sort_by(|a, b| match (a.when, b.when) {
        (Some(x), Some(y)) => y.cmp(&x).then_with(|| a.study_uid.cmp(&b.study_uid)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    events
}

/// One RT bundle on the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineMarker {
    /// Index into `RtBundleState::bundles` (which is index-addressed).
    pub bundle_idx: usize,
    pub day: i32,
    pub secs: u32,
}

/// The dated bundles matching `needle`, newest first, and how many matching
/// ones have no date (a dose-only bundle: RTDOSE carries none of its own).
pub fn build_markers(bundles: &[RtBundle], needle_lower: &str) -> (Vec<TimelineMarker>, usize) {
    let mut markers = Vec::new();
    let mut undated = 0;
    for (bundle_idx, b) in bundles.iter().enumerate() {
        if !b.matches_filter(needle_lower) {
            continue;
        }
        match when(b.sort_key()) {
            Some((day, secs)) => markers.push(TimelineMarker {
                bundle_idx,
                day,
                secs,
            }),
            None => undated += 1,
        }
    }
    markers.sort_by(|a, b| {
        (b.day, b.secs)
            .cmp(&(a.day, a.secs))
            .then(a.bundle_idx.cmp(&b.bundle_idx))
    });
    (markers, undated)
}

/// What an item on the axis is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// Index into the dated events.
    Event(usize),
    /// Index into the markers.
    Marker(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineItem {
    pub kind: ItemKind,
    pub day: i32,
    pub secs: u32,
}

/// Events (dated ones only) and markers interleaved in display order: newest
/// on top when `newest_first`, oldest on top otherwise. On an exact tie the
/// study comes before the bundle.
pub fn merge_items(
    events: &[TimelineEvent],
    markers: &[TimelineMarker],
    newest_first: bool,
) -> Vec<TimelineItem> {
    let mut items: Vec<TimelineItem> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            e.when.map(|(day, secs)| TimelineItem {
                kind: ItemKind::Event(i),
                day,
                secs,
            })
        })
        .chain(markers.iter().enumerate().map(|(i, m)| TimelineItem {
            kind: ItemKind::Marker(i),
            day: m.day,
            secs: m.secs,
        }))
        .collect();
    let rank = |k: ItemKind| match k {
        ItemKind::Event(i) => (0, i),
        ItemKind::Marker(i) => (1, i),
    };
    items.sort_by(|a, b| {
        (b.day, b.secs)
            .cmp(&(a.day, a.secs))
            .then_with(|| rank(a.kind).cmp(&rank(b.kind)))
    });
    if !newest_first {
        items.reverse();
    }
    items
}

// ---------------------------------------------------------------------------
// The scale decision
// ---------------------------------------------------------------------------

/// How much each event shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Density {
    /// Few studies or a short span: every event expanded to its series rows.
    Detailed,
    /// A header plus a strip of thumbnails per event.
    Normal,
    /// One line per event.
    Compact,
}

impl Density {
    pub fn label(self) -> &'static str {
        match self {
            Density::Detailed => "Detailed",
            Density::Normal => "Normal",
            Density::Compact => "Compact",
        }
    }
}

/// The user's choice of density; `Auto` lets the data decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimelineScale {
    #[default]
    Auto,
    Fixed(Density),
}

impl TimelineScale {
    pub const ALL: [TimelineScale; 4] = [
        TimelineScale::Auto,
        TimelineScale::Fixed(Density::Detailed),
        TimelineScale::Fixed(Density::Normal),
        TimelineScale::Fixed(Density::Compact),
    ];

    pub fn label(self) -> &'static str {
        match self {
            TimelineScale::Auto => "Auto",
            TimelineScale::Fixed(d) => d.label(),
        }
    }
}

const DAYS_PER_YEAR: i32 = 365;

fn span(days: &[i32]) -> i32 {
    match (days.iter().min(), days.iter().max()) {
        (Some(lo), Some(hi)) => hi - lo,
        _ => 0,
    }
}

/// The density the data asks for. `days` are the dated events' days.
pub fn auto_density(days: &[i32]) -> Density {
    let (n, span) = (days.len(), span(days));
    if n <= 4 || span <= 60 {
        Density::Detailed
    } else if n <= 20 && span <= 3 * DAYS_PER_YEAR + 1 {
        Density::Normal
    } else {
        Density::Compact
    }
}

pub fn resolve_density(scale: TimelineScale, days: &[i32]) -> Density {
    match scale {
        TimelineScale::Auto => auto_density(days),
        TimelineScale::Fixed(d) => d,
    }
}

/// Spacing of the axis ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickUnit {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl TickUnit {
    pub fn label(self) -> &'static str {
        match self {
            TickUnit::Day => "days",
            TickUnit::Week => "weeks",
            TickUnit::Month => "months",
            TickUnit::Quarter => "quarters",
            TickUnit::Year => "years",
        }
    }
}

pub fn tick_unit(days: &[i32]) -> TickUnit {
    match span(days) {
        s if s <= 21 => TickUnit::Day,
        s if s <= 122 => TickUnit::Week,
        s if s <= 2 * DAYS_PER_YEAR + 1 => TickUnit::Month,
        s if s <= 6 * DAYS_PER_YEAR + 2 => TickUnit::Quarter,
        _ => TickUnit::Year,
    }
}

/// One axis tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    pub day: i32,
    pub label: String,
    /// 1 January: labelled with the year and drawn heavier, whatever the unit.
    pub year_start: bool,
}

/// The ticks of `unit` on `lo..=hi` (days), ascending. 1 January is always a
/// tick, labelled with the year.
pub fn ticks(lo: i32, hi: i32, unit: TickUnit) -> Vec<Tick> {
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let mut out = Vec::new();
    let mut push = |date: NaiveDate| {
        let day = (date - epoch()).num_days() as i32;
        if day < lo || day > hi {
            return;
        }
        let year_start = date.month() == 1 && date.day() == 1;
        let label = if year_start {
            date.year().to_string()
        } else {
            match unit {
                TickUnit::Day | TickUnit::Week => date.format("%d.%m.").to_string(),
                _ => date.format("%b").to_string(),
            }
        };
        if out.last().is_none_or(|t: &Tick| t.day != day) {
            out.push(Tick {
                day,
                label,
                year_start,
            });
        }
    };
    let (start, end) = (date_of(lo), date_of(hi));
    match unit {
        TickUnit::Day | TickUnit::Week => {
            let mut d = start;
            while d <= end {
                let on_grid = unit == TickUnit::Day || d.weekday() == chrono::Weekday::Mon;
                if on_grid || (d.month() == 1 && d.day() == 1) {
                    push(d);
                }
                d += Duration::days(1);
            }
        }
        TickUnit::Month | TickUnit::Quarter | TickUnit::Year => {
            let step = match unit {
                TickUnit::Month => 1,
                TickUnit::Quarter => 3,
                _ => 12,
            };
            let (mut y, mut m) = (start.year(), 1);
            while let Some(d) = NaiveDate::from_ymd_opt(y, m, 1) {
                if d > end {
                    break;
                }
                push(d);
                m += step;
                if m > 12 {
                    m -= 12;
                    y += 1;
                }
            }
        }
    }
    out
}

/// The non-zero gaps between consecutive distinct days, ascending.
fn gaps_between(days: &[i32]) -> Vec<i32> {
    let mut d: Vec<i32> = days.to_vec();
    d.sort_unstable();
    d.dedup();
    let mut gaps: Vec<i32> = d.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_unstable();
    gaps
}

/// Median of sorted values; `None` when empty.
fn median(sorted: &[i32]) -> Option<f32> {
    let mid = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        n if n.is_multiple_of(2) => Some((sorted[mid - 1] + sorted[mid]) as f32 / 2.0),
        _ => Some(sorted[mid] as f32),
    }
}

/// A gap stands out from the patient's rhythm — and may be cut — when it is at
/// least this many times the median of the *other* gaps.
const BREAK_RATIO: f32 = 4.0;
/// No gap shorter than this is ever cut, however tight the rhythm: a few weeks
/// between studies is not a pause. It also keeps two or three studies within a
/// month — where the "other gaps" are one or two numbers — on a plain axis.
const MIN_BREAK_DAYS: i32 = 60;

/// Whether a gap of `days` stands out against `gaps` (sorted).
///
/// It is compared with the median of the gaps *other than itself*. With only a
/// few studies the long pause is itself a large share of the gaps — of two, it
/// is half — and a median that includes it rises with it, so the pause could
/// never stand out. With no other gap to compare with, it stands out.
fn stands_out(gaps: &[i32], days: i32) -> bool {
    if days < MIN_BREAK_DAYS {
        return false;
    }
    let mut others = gaps.to_vec();
    if let Some(at) = others.iter().position(|&g| g == days) {
        others.remove(at);
    }
    median(&others).is_none_or(|m| days as f32 >= BREAK_RATIO * m)
}

/// The patient's rhythm: the median gap between consecutive study days, over
/// the gaps that do not [`stand_out`](stands_out). The median, and without
/// the outliers, so a multi-year pause sets neither the scale nor — when there
/// are only a few studies — the measure it is itself compared with.
pub fn typical_gap(days: &[i32]) -> Option<f32> {
    let gaps = gaps_between(days);
    let regular: Vec<i32> = gaps
        .iter()
        .copied()
        .filter(|&g| !stands_out(&gaps, g))
        .collect();
    median(&regular).or_else(|| median(&gaps))
}

/// Parameters of [`layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutParams {
    pub px_per_day: f32,
    /// Minimum space between two items.
    pub gap: f32,
    /// Height an axis break takes.
    pub break_height: f32,
    /// The gaps between the studies' days, sorted — what a gap is measured
    /// against to decide whether it may be cut…
    pub event_gaps: Vec<i32>,
    /// …and it is only cut when it would also leave more than this much empty
    /// space.
    pub max_empty: f32,
}

pub const MIN_PX_PER_DAY: f32 = 0.5;
pub const MAX_PX_PER_DAY: f32 = 40.0;

impl LayoutParams {
    /// Scale the axis so a typical gap between events leaves about a collapsed
    /// event's height (`ref_height`) of free space under it: enough room for an
    /// interval label and ticks, without stretching a quarterly rhythm across
    /// screens.
    pub fn new(event_days: &[i32], ref_height: f32) -> Self {
        let px_per_day = typical_gap(event_days).map_or(MAX_PX_PER_DAY, |g| {
            (ref_height / g).clamp(MIN_PX_PER_DAY, MAX_PX_PER_DAY)
        });
        Self {
            px_per_day,
            gap: 6.0,
            break_height: 30.0,
            event_gaps: gaps_between(event_days),
            max_empty: (3.0 * ref_height).max(120.0),
        }
    }

    /// Whether a gap of `days` between two neighbouring entries may be cut.
    pub fn may_break(&self, days: i32) -> bool {
        stands_out(&self.event_gaps, days)
    }
}

/// A cut in the axis between `items[after]` and `items[after + 1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisBreak {
    pub after: usize,
    pub top: f32,
    pub bottom: f32,
    pub days: i32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AxisLayout {
    /// Top of each item, from 0.
    pub tops: Vec<f32>,
    pub breaks: Vec<AxisBreak>,
    pub height: f32,
}

impl AxisLayout {
    /// The break between `i` and `i + 1`, if the axis is cut there.
    pub fn break_after(&self, i: usize) -> Option<&AxisBreak> {
        self.breaks.iter().find(|b| b.after == i)
    }
}

/// Place `(day, height)` items, already in display order, down the axis.
///
/// Each item sits `|Δdays| × px_per_day` below the *bottom* of the one before
/// it — time runs only between items — but never closer than `gap`, and a gap
/// that stands out from the rhythm ([`LayoutParams::may_break`]) and would
/// leave more than `max_empty` of nothing becomes a fixed-height break.
pub fn layout(items: &[(i32, f32)], p: &LayoutParams) -> AxisLayout {
    let mut out = AxisLayout::default();
    for (i, &(day, _)) in items.iter().enumerate() {
        let top = if i == 0 {
            0.0
        } else {
            let (prev_day, prev_h) = items[i - 1];
            let prev_bottom = out.tops[i - 1] + prev_h;
            let days = (day - prev_day).abs();
            let empty = days as f32 * p.px_per_day;
            if empty > p.max_empty && p.may_break(days) {
                let bottom = prev_bottom + p.break_height;
                out.breaks.push(AxisBreak {
                    after: i - 1,
                    top: prev_bottom,
                    bottom,
                    days,
                });
                bottom
            } else {
                prev_bottom + empty.max(p.gap)
            }
        };
        out.tops.push(top);
    }
    out.height = match (out.tops.last(), items.last()) {
        (Some(t), Some((_, h))) => t + h,
        _ => 0.0,
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ThumbState;

    fn day(yyyymmdd: u32) -> i32 {
        day_number(yyyymmdd).unwrap()
    }

    fn row(study: &str, series: &str, date: &str, time: &str, study_date: &str) -> SeriesPreviewRow {
        SeriesPreviewRow {
            series_instance_uid: series.to_owned(),
            study_instance_uid: study.to_owned(),
            study_description: String::new(),
            modality: "CT".to_owned(),
            series_number: "1".to_owned(),
            series_description: String::new(),
            series_date: date.to_owned(),
            series_time: time.to_owned(),
            study_date: study_date.to_owned(),
            instance_count: None,
            thumb_sop_uid: String::new(),
            thumb: ThumbState::Pending,
        }
    }

    /// `n` event days, `every` days apart, ending today-ish.
    fn every(n: i32, every: i32) -> Vec<i32> {
        (0..n).map(|i| 20_000 + i * every).collect()
    }

    /// The UI's collapsed heights per density (`ui::series_overview::timeline`).
    fn ref_for(d: Density) -> f32 {
        match d {
            Density::Detailed => 148.0,
            Density::Normal => 78.0,
            Density::Compact => 22.0,
        }
    }

    fn lay(days: &[i32], h: f32) -> AxisLayout {
        let p = LayoutParams::new(days, h);
        let mut sorted = days.to_vec();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        let items: Vec<(i32, f32)> = sorted.iter().map(|&d| (d, h)).collect();
        layout(&items, &p)
    }

    #[test]
    fn day_numbers_round_trip_and_reject_impossible_dates() {
        assert_eq!(day_number(19700101), Some(0));
        assert_eq!(day_number(20260231), None);
        assert_eq!(format_day(day(20260312)), "12.03.2026");
    }

    #[test]
    fn gaps_read_in_the_natural_unit() {
        assert_eq!(format_gap(5), "5 d");
        assert_eq!(format_gap(42), "6 wk");
        assert_eq!(format_gap(91), "3 mo");
        assert_eq!(format_gap(730), "2 y");
        assert_eq!(format_gap(1644), "4.5 y");
    }

    #[test]
    fn series_of_one_study_merge_and_the_earliest_date_wins() {
        let rows = vec![
            row("A", "a2", "20260312", "100000", ""),
            row("A", "a1", "20260312", "080000", ""),
            row("B", "b1", "20250101", "", ""),
        ];
        let ev = build_events(&rows, &[0, 1, 2]);
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0].study_uid, "A");
        assert_eq!(ev[0].rows, vec![0, 1], "display order kept");
        assert_eq!(ev[0].when, Some((day(20260312), 8 * 3600)));
        assert_eq!(ev[1].study_uid, "B");
    }

    #[test]
    fn undated_series_fall_back_to_the_study_and_undated_studies_go_last() {
        let rows = vec![
            row("U", "u1", "", "", ""),
            row("A", "a1", "", "", "20240505"),
        ];
        let ev = build_events(&rows, &[0, 1]);
        assert_eq!(ev[0].study_uid, "A");
        assert_eq!(ev[0].when, Some((day(20240505), 0)));
        assert_eq!(ev[1].study_uid, "U");
        assert_eq!(ev[1].when, None);
    }

    #[test]
    fn a_few_recent_studies_get_the_detailed_scale_without_breaks() {
        let days = vec![day(20261001), day(20261006), day(20261026)];
        assert_eq!(auto_density(&days), Density::Detailed);
        assert_eq!(tick_unit(&days), TickUnit::Week);
        assert!(lay(&days, 146.0).breaks.is_empty());
    }

    #[test]
    fn years_of_quarterly_follow_ups_get_the_compact_scale() {
        let days = every(24, 91);
        assert_eq!(auto_density(&days), Density::Compact);
        assert_eq!(tick_unit(&days), TickUnit::Quarter);
        let l = lay(&days, 22.0);
        assert!(l.breaks.is_empty(), "a steady rhythm is never cut");
        // Proportional: every step is the same.
        let steps: Vec<f32> = l.tops.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(steps.iter().all(|s| (s - steps[0]).abs() < 0.01));
    }

    #[test]
    fn a_long_pause_becomes_one_break() {
        let mut days = every(5, 91);
        days.push(days[0] - 4 * 365);
        let l = lay(&days, 78.0);
        assert_eq!(l.breaks.len(), 1);
        let b = l.breaks[0];
        assert_eq!(b.after, 4, "between the oldest follow-up and the old study");
        assert_eq!(b.days, 4 * 365);
        assert!(l.height < 2000.0, "the pause costs no screens: {}", l.height);
    }

    /// A real history: two planning CTs in 2018, then 3.8 years of nothing
    /// before a dense run of follow-ups (16 studies, images only).
    #[test]
    fn a_retreatment_after_years_gets_a_break() {
        let dates = [
            20240526, 20240416, 20240119, 20240119, 20231201, 20231128, 20230906, 20230905,
            20230622, 20230313, 20230313, 20230210, 20220923, 20220923, 20181212, 20181212,
        ];
        let days: Vec<i32> = dates.iter().map(|&d| day(d)).collect();
        let density = auto_density(&days);
        assert_eq!(density, Density::Compact);
        let l = lay(&days, 22.0);
        assert_eq!(l.breaks.len(), 1, "{l:?}");
        assert_eq!(l.breaks[0].after, 13);
    }

    /// The same pause with only a few studies on screen. The old rule measured
    /// it against a median that the pause itself dominated, so it was never cut
    /// and became ~700 px of empty axis.
    #[test]
    fn a_long_pause_is_cut_even_among_few_studies() {
        for dates in [
            &[20230313, 20220923, 20181212][..],
            &[20240526, 20230313, 20220923, 20181212][..],
            &[20220923, 20181212][..],
        ] {
            let days: Vec<i32> = dates.iter().map(|&d| day(d)).collect();
            let h = ref_for(auto_density(&days));
            let l = lay(&days, h);
            assert_eq!(l.breaks.len(), 1, "{dates:?}: {l:?}");
            assert_eq!(l.breaks[0].days, day(20220923) - day(20181212));
        }
    }

    #[test]
    fn a_steady_rhythm_is_never_cut_at_any_pace() {
        for step in [7, 30, 91, 365, 730] {
            for n in [2, 3, 6, 25] {
                let days = every(n, step);
                let h = ref_for(auto_density(&days));
                assert!(lay(&days, h).breaks.is_empty(), "step {step}, n {n}");
            }
        }
    }

    #[test]
    fn the_pause_does_not_set_the_scale() {
        let days = [day(20230313), day(20220923), day(20181212)];
        assert_eq!(typical_gap(&days), Some(171.0), "the 3.8 y pause is left out");
    }

    #[test]
    fn same_day_items_stack_instead_of_overlapping() {
        let p = LayoutParams::new(&[0, 0, 100], 50.0);
        let l = layout(&[(100, 50.0), (0, 50.0), (0, 50.0)], &p);
        assert!(l.tops[2] >= l.tops[1] + 50.0 + p.gap);
        assert!(l.tops.windows(2).all(|w| w[1] > w[0]));
    }

    /// A study expanded to many series must not eat the gap below it: the
    /// weeks to the next study run after its bottom, not alongside it.
    #[test]
    fn a_tall_entry_does_not_swallow_the_gap_below_it() {
        let days = [day(20261006), day(20250814)];
        let p = LayoutParams::new(&days, 148.0);
        let tall = 22.0 + 15.0 * 62.0;
        let l = layout(&[(days[0], tall), (days[1], 148.0)], &p);
        let free = l.tops[1] - tall;
        let want = (days[0] - days[1]) as f32 * p.px_per_day;
        assert!((free - want).abs() < 0.01, "free {free}, want {want}");

        let days = [day(20261006), day(20260814)];
        let p = LayoutParams::new(&days, 148.0);
        let l = layout(&[(days[0], tall), (days[1], 148.0)], &p);
        assert!(l.breaks.is_empty());
        assert!(l.tops[1] - tall >= 140.0, "room for ticks: {l:?}");
    }

    #[test]
    fn an_override_beats_auto() {
        let days = every(24, 91);
        assert_eq!(
            resolve_density(TimelineScale::Fixed(Density::Detailed), &days),
            Density::Detailed
        );
        assert_eq!(resolve_density(TimelineScale::Auto, &days), Density::Compact);
    }

    #[test]
    fn items_interleave_newest_first_and_flip() {
        let rows = vec![
            row("A", "a1", "20260301", "", ""),
            row("B", "b1", "20250301", "", ""),
        ];
        let ev = build_events(&rows, &[0, 1]);
        let markers = [TimelineMarker {
            bundle_idx: 0,
            day: day(20251001),
            secs: 0,
        }];
        let kinds: Vec<ItemKind> = merge_items(&ev, &markers, true)
            .iter()
            .map(|i| i.kind)
            .collect();
        assert_eq!(
            kinds,
            [ItemKind::Event(0), ItemKind::Marker(0), ItemKind::Event(1)]
        );
        let flipped = merge_items(&ev, &markers, false);
        assert_eq!(flipped[0].kind, ItemKind::Event(1));
    }

    #[test]
    fn markers_skip_dose_only_bundles_and_honour_the_filter() {
        use crate::model::{RtDoseInfo, RtPlanInfo};
        let plan = |label: &str, date: &str| RtBundle {
            label: label.to_owned(),
            plan: Some(RtPlanInfo {
                sop_uid: String::new(),
                study_uid: String::new(),
                series_uid: String::new(),
                sop_class_uid: String::new(),
                plan_label: label.to_owned(),
                plan_name: String::new(),
                num_tx_beams: None,
                referenced_rtstruct_uid: None,
                plan_date: date.to_owned(),
                plan_time: String::new(),
            }),
            structure_set: None,
            doses: Vec::new(),
        };
        let dose_only = RtBundle {
            label: "dose".to_owned(),
            plan: None,
            structure_set: None,
            doses: vec![RtDoseInfo {
                sop_uid: String::new(),
                study_uid: String::new(),
                series_uid: String::new(),
                sop_class_uid: String::new(),
                dose_comment: String::new(),
                dose_type: String::new(),
                dose_summation_type: "PLAN".to_owned(),
                referenced_plan_uid: None,
                referenced_rtstruct_uid: None,
                referenced_beam_number: None,
                frame_of_reference_uid: String::new(),
                extent_mm: None,
            }],
        };
        let bundles = vec![plan("Brain", "20250101"), dose_only, plan("Lung", "20260101")];
        let (m, undated) = build_markers(&bundles, "");
        assert_eq!(undated, 1);
        assert_eq!(
            m.iter().map(|m| m.bundle_idx).collect::<Vec<_>>(),
            [2, 0],
            "newest first"
        );
        let (m, _) = build_markers(&bundles, "lung");
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn ticks_follow_the_unit_and_always_mark_new_year() {
        let t = ticks(day(20251215), day(20260215), TickUnit::Month);
        let labels: Vec<&str> = t.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["2026", "Feb"]);
        assert!(t[0].year_start);

        let t = ticks(day(20251229), day(20260112), TickUnit::Week);
        let labels: Vec<&str> = t.iter().map(|t| t.label.as_str()).collect();
        // Mondays plus 1 January.
        assert_eq!(labels, ["29.12.", "2026", "05.01.", "12.01."]);

        let t = ticks(day(20200301), day(20240301), TickUnit::Year);
        assert_eq!(t.len(), 4);
        assert!(t.iter().all(|t| t.year_start));
    }
}
