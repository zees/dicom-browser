//! Date ranges relative to *now* (plan-83 §5.3). A key with a preset keeps
//! the preset; the concrete range is worked out when the query runs, so a
//! "last 7 days" query stays relative.

use chrono::{Datelike, Duration, NaiveDate};
use dicom_core::{DataElement, Tag, VR};
use dicom_object::InMemDicomObject;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DatePreset {
    Today,
    Yesterday,
    /// The last 7 days, today included.
    Last7Days,
    Last30Days,
    Last365Days,
    ThisMonth,
    ThisYear,
}

impl DatePreset {
    pub const ALL: [DatePreset; 7] = [
        DatePreset::Today,
        DatePreset::Yesterday,
        DatePreset::Last7Days,
        DatePreset::Last30Days,
        DatePreset::Last365Days,
        DatePreset::ThisMonth,
        DatePreset::ThisYear,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DatePreset::Today => "Today",
            DatePreset::Yesterday => "Yesterday",
            DatePreset::Last7Days => "Last 7 days",
            DatePreset::Last30Days => "Last 30 days",
            DatePreset::Last365Days => "Last 365 days",
            DatePreset::ThisMonth => "This month",
            DatePreset::ThisYear => "This year",
        }
    }

    /// The stable name a stored query uses (plan-83 §7.1).
    pub fn key(self) -> &'static str {
        match self {
            DatePreset::Today => "today",
            DatePreset::Yesterday => "yesterday",
            DatePreset::Last7Days => "last_7_days",
            DatePreset::Last30Days => "last_30_days",
            DatePreset::Last365Days => "last_365_days",
            DatePreset::ThisMonth => "this_month",
            DatePreset::ThisYear => "this_year",
        }
    }

    pub fn from_key(key: &str) -> Option<DatePreset> {
        DatePreset::ALL.into_iter().find(|p| p.key() == key)
    }

    /// The first and last day the preset covers on `today`.
    pub fn days(self, today: NaiveDate) -> (NaiveDate, NaiveDate) {
        let back = |n: i64| today - Duration::days(n);
        match self {
            DatePreset::Today => (today, today),
            DatePreset::Yesterday => (back(1), back(1)),
            DatePreset::Last7Days => (back(6), today),
            DatePreset::Last30Days => (back(29), today),
            DatePreset::Last365Days => (back(364), today),
            DatePreset::ThisMonth => (today.with_day(1).unwrap_or(today), today),
            DatePreset::ThisYear => (today.with_ordinal(1).unwrap_or(today), today),
        }
    }

    /// The DA value for `today`: one date, or a `from-to` range.
    pub fn resolve(self, today: NaiveDate) -> String {
        let (from, to) = self.days(today);
        let da = |d: NaiveDate| d.format("%Y%m%d").to_string();
        if from == to {
            da(from)
        } else {
            format!("{}-{}", da(from), da(to))
        }
    }
}

/// `identifier` with each preset key set to its range on `today`. A key the
/// identifier no longer holds is left out, and a non-date VR the user gave
/// the key is kept (the value is written as text either way).
pub fn resolve_presets(
    identifier: &InMemDicomObject,
    presets: &[(Tag, DatePreset)],
    today: NaiveDate,
) -> InMemDicomObject {
    let mut out = identifier.clone();
    for &(tag, preset) in presets {
        let Some(vr) = identifier
            .get(tag)
            .map(|e| e.vr())
            .filter(|vr| *vr != VR::SQ)
        else {
            continue;
        };
        out.put(DataElement::new(tag, vr, preset.resolve(today)));
    }
    out
}

/// A DA/TM/DT value from range ends: `from`, `from-`, `-to` or `from-to`.
/// Both ends equal (or only one given as single) compose to one value.
pub fn compose_range(from: &str, to: &str, single: bool) -> String {
    let (from, to) = (from.trim(), to.trim());
    if single {
        return from.to_owned();
    }
    format!("{from}-{to}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_dictionary_std::tags;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn presets_resolve_against_today() {
        let today = day(2024, 3, 5);
        assert_eq!(DatePreset::Today.resolve(today), "20240305");
        assert_eq!(DatePreset::Yesterday.resolve(today), "20240304");
        assert_eq!(DatePreset::Last7Days.resolve(today), "20240228-20240305");
        assert_eq!(DatePreset::Last30Days.resolve(today), "20240205-20240305");
        assert_eq!(DatePreset::ThisMonth.resolve(today), "20240301-20240305");
        assert_eq!(DatePreset::ThisYear.resolve(today), "20240101-20240305");
        assert_eq!(DatePreset::ThisMonth.resolve(day(2024, 3, 1)), "20240301");
    }

    #[test]
    fn preset_keys_round_trip() {
        for p in DatePreset::ALL {
            assert_eq!(DatePreset::from_key(p.key()), Some(p));
        }
        assert_eq!(DatePreset::from_key("next_week"), None);
    }

    #[test]
    fn resolving_sets_only_keys_still_present() {
        let id =
            InMemDicomObject::from_element_iter([DataElement::new(tags::STUDY_DATE, VR::DA, "")]);
        let out = resolve_presets(
            &id,
            &[
                (tags::STUDY_DATE, DatePreset::Today),
                (tags::SERIES_DATE, DatePreset::Today),
            ],
            day(2024, 3, 5),
        );
        let e = out.get(tags::STUDY_DATE).unwrap();
        assert_eq!(e.vr(), VR::DA);
        assert_eq!(e.to_str().unwrap(), "20240305");
        assert!(out.get(tags::SERIES_DATE).is_none());
    }

    #[test]
    fn ranges_compose_in_every_form() {
        assert_eq!(compose_range("20240101", "", true), "20240101");
        assert_eq!(compose_range("20240101", "", false), "20240101-");
        assert_eq!(compose_range("", "20240101", false), "-20240101");
        assert_eq!(
            compose_range("20240101", "20240131", false),
            "20240101-20240131"
        );
    }
}
