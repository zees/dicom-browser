//! Display options shared by the two overview panels — the Series Overview and
//! the RT Bundles panel.
//!
//! Both panels answer the same question ("what does this patient have?") over
//! different objects, so they share one set of controls: a free-text filter, a
//! sort key with a direction, and a choice between the card grid and the
//! detailed list. Keeping the options in one type is what keeps the two panels
//! from drifting apart.
//!
//! **These are display-only.** Neither panel may reorder or remove entries from
//! its model: `SeriesOverviewState::rows` is addressed by series UID and
//! `RtBundleState::bundles` by index (the collapsing headers' persistent ids),
//! so sorting and filtering happen on a vector of *indices* built each frame.
//!
//! The date helpers live here too, so "sort by date" means the same thing on
//! both sides: a DICOM `DA`/`TM` pair, with anything unparseable sorting last
//! in *both* directions rather than pretending to be the epoch.

use serde::{Deserialize, Serialize};

/// What the panels sort by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverviewSort {
    /// Series description / bundle label, case-insensitive.
    Name,
    /// Series date+time / plan (or structure set) date+time.
    #[default]
    Date,
}

impl OverviewSort {
    pub const ALL: [OverviewSort; 2] = [OverviewSort::Date, OverviewSort::Name];

    pub fn label(self) -> &'static str {
        match self {
            OverviewSort::Name => "Name",
            OverviewSort::Date => "Date",
        }
    }
}

/// How the entries are laid out.
///
/// Serialised into `settings.toml` as the Series Overview's default view, so
/// the variant names are a file format: rename only with a serde alias.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OverviewViewMode {
    /// Reflowing grid of cards.
    #[default]
    Grid,
    /// Full-width rows with the details spelled out.
    List,
    /// Series joined by Spatial Registrations, as a tree per connected group
    /// (plan-44). Only the Series Overview offers it.
    Registrations,
    /// Studies on a vertical time axis, newest on top, with the RT bundles as
    /// markers (plan-71). Only the Series Overview offers it.
    Timeline,
}

impl OverviewViewMode {
    /// Every view, in menu order — what the Series Overview offers.
    pub const ALL: [OverviewViewMode; 4] = [
        OverviewViewMode::Grid,
        OverviewViewMode::List,
        OverviewViewMode::Registrations,
        OverviewViewMode::Timeline,
    ];
    /// The views both panels offer; the rest are the Series Overview's alone.
    pub const SHARED: [OverviewViewMode; 2] = [OverviewViewMode::Grid, OverviewViewMode::List];

    pub fn label(self) -> &'static str {
        match self {
            OverviewViewMode::Grid => "Grid",
            OverviewViewMode::List => "Details List",
            OverviewViewMode::Registrations => "Registrations",
            OverviewViewMode::Timeline => "Timeline",
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            OverviewViewMode::Grid => "A grid of cards",
            OverviewViewMode::List => "One full-width row per entry with the details spelled out",
            OverviewViewMode::Registrations => {
                "Series linked by Spatial Registration, one tree per group with the newest \
                 series at the root"
            }
            OverviewViewMode::Timeline => {
                "Studies on a time axis, newest on top, with RT plans as markers"
            }
        }
    }

    /// Whether the view lists entries that can be grouped under a heading per
    /// study. The registration trees span studies and the timeline already has
    /// one entry per study, so neither groups.
    pub fn can_group_by_study(self) -> bool {
        matches!(self, OverviewViewMode::Grid | OverviewViewMode::List)
    }
}

/// The display state both overview panels carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewViewOptions {
    /// Free-text filter (case-insensitive substring over the entry's text).
    pub filter: String,
    pub sort: OverviewSort,
    /// Descending — newest first for `Date`, Z→A for `Name`. Newest-first is
    /// the default the Series Overview has always had.
    pub descending: bool,
    pub view: OverviewViewMode,
}

impl Default for OverviewViewOptions {
    fn default() -> Self {
        Self {
            filter: String::new(),
            sort: OverviewSort::default(),
            descending: true,
            view: OverviewViewMode::default(),
        }
    }
}

impl OverviewViewOptions {
    /// The filter, lowercased once per frame for the match helpers.
    pub fn needle(&self) -> String {
        self.filter.to_lowercase()
    }

    /// Order two entries by the active key and direction.
    ///
    /// `name` is compared case-insensitively; `date` is the `(date, time)` pair
    /// from [`sort_key`]. Undated entries — key `(0, 0)` — are forced to the end
    /// whichever way the arrow points: "oldest first" is about real dates, and a
    /// row whose date could not be parsed is not the oldest, it is unknown.
    pub fn compare(&self, a: (&str, (u32, u32)), b: (&str, (u32, u32))) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match self.sort {
            OverviewSort::Name => {
                let ord = a.0.to_lowercase().cmp(&b.0.to_lowercase());
                if self.descending { ord.reverse() } else { ord }
            }
            OverviewSort::Date => {
                let (ka, kb) = (a.1, b.1);
                match (ka == (0, 0), kb == (0, 0)) {
                    (true, true) => Ordering::Equal,
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => {
                        let ord = ka.cmp(&kb);
                        if self.descending { ord.reverse() } else { ord }
                    }
                }
            }
        }
    }
}

/// A sortable `(date, time)` key from a DICOM `DA`/`TM` pair.
///
/// `(0, 0)` means "no usable date"; callers must sort those last rather than
/// first. A `DA` that will not parse falls back to `fallback_date` (a study
/// date, say) before giving up.
pub fn sort_key(date: &str, time: &str, fallback_date: &str) -> (u32, u32) {
    match parse_da(date).or_else(|| parse_da(fallback_date)) {
        Some(d) => (d, parse_tm(time).unwrap_or(0)),
        None => (0, 0),
    }
}

/// `YYYYMMDD` → a sortable integer. Rejects anything else.
pub fn parse_da(raw: &str) -> Option<u32> {
    let d = raw.trim();
    (d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()))
        .then(|| d.parse::<u32>().ok())
        .flatten()
        .filter(|v| *v > 0)
}

/// `HHMMSS.FFFFFF` → seconds since midnight. Partial values are accepted; the
/// fractional part is dropped.
pub fn parse_tm(raw: &str) -> Option<u32> {
    let t: String = raw
        .trim()
        .chars()
        .take_while(|c| *c != '.')
        .filter(|c| c.is_ascii_digit())
        .collect();
    if t.len() < 2 {
        return None;
    }
    let n = |a: usize, b: usize| t.get(a..b).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    Some(n(0, 2) * 3600 + n(2, 4) * 60 + n(4, 6))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    fn opts(sort: OverviewSort, descending: bool) -> OverviewViewOptions {
        OverviewViewOptions {
            sort,
            descending,
            ..Default::default()
        }
    }

    #[test]
    fn partial_times_parse_without_panicking() {
        assert_eq!(parse_tm("08"), Some(8 * 3600));
        assert_eq!(parse_tm("0814"), Some(8 * 3600 + 14 * 60));
        assert_eq!(parse_tm("081432.55"), Some(8 * 3600 + 14 * 60 + 32));
        assert_eq!(parse_tm(""), None);
        assert_eq!(parse_tm("x"), None);
    }

    #[test]
    fn malformed_dates_are_rejected_rather_than_guessed() {
        assert_eq!(parse_da("2026031"), None);
        assert_eq!(parse_da("2026-03-12"), None);
        assert_eq!(parse_da("00000000"), None);
        assert_eq!(parse_da("20260312"), Some(20260312));
    }

    #[test]
    fn a_missing_date_falls_back_before_giving_up() {
        assert_eq!(sort_key("", "", "20260312"), (20260312, 0));
        assert_eq!(sort_key("20260101", "0800", "20260312"), (20260101, 28800));
        assert_eq!(sort_key("", "", ""), (0, 0));
    }

    #[test]
    fn name_sorting_is_case_insensitive_and_reversible() {
        let asc = opts(OverviewSort::Name, false);
        assert_eq!(
            asc.compare(("apple", (0, 0)), ("Banana", (0, 0))),
            Ordering::Less
        );
        let desc = opts(OverviewSort::Name, true);
        assert_eq!(
            desc.compare(("apple", (0, 0)), ("Banana", (0, 0))),
            Ordering::Greater
        );
    }

    #[test]
    fn undated_entries_sort_last_in_both_directions() {
        for descending in [true, false] {
            let o = opts(OverviewSort::Date, descending);
            assert_eq!(
                o.compare(("a", (0, 0)), ("b", (20200101, 0))),
                Ordering::Greater,
                "descending={descending}"
            );
            assert_eq!(
                o.compare(("a", (20200101, 0)), ("b", (0, 0))),
                Ordering::Less,
                "descending={descending}"
            );
        }
    }

    #[test]
    fn date_direction_flips() {
        let older = (20200101, 0);
        let newer = (20260312, 0);
        assert_eq!(
            opts(OverviewSort::Date, true).compare(("a", newer), ("b", older)),
            Ordering::Less,
            "newest first when descending"
        );
        assert_eq!(
            opts(OverviewSort::Date, false).compare(("a", newer), ("b", older)),
            Ordering::Greater
        );
    }
}
