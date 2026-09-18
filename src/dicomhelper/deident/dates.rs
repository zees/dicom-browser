//! Date and time policy (plan-33 §5).
//!
//! Any shift mode retains relative timing *exactly* — one offset applies to the
//! whole job, so every study of the patient keeps its distance from every
//! other. That is the "retain relative dates" requirement, and it is what the
//! PS3.15 *Retain Longitudinal Temporal Information — Modified Dates* option
//! asks for.
//!
//! `TM` values are never touched: a time of day carries no longitudinal
//! information on its own, and shifting it would break acquisition ordering
//! within a series for no privacy gain. `DT` values keep their time and offset
//! and have only the date part moved.
//!
//! Values that do not parse are logged at `warn!` and left exactly as they
//! are — the lenient-parse convention. Corrupting an unreadable date would
//! turn a cosmetic problem into a data-loss one.

use chrono::{Duration, NaiveDate};
use sha2::{Digest, Sha256};

use super::config::DateMode;

/// A resolved date policy: a concrete offset in days, or "leave them alone".
///
/// `DateMode::ShiftToAnchor` is resolved against the scope's earliest study
/// date before the worker starts, and `ShiftRandom` is drawn once per job, so
/// by the time the engine runs there is only ever a single number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatePolicy {
    /// Dates keep whatever the profile did to them (removed or zeroed).
    Profile,
    /// Shift every `DA`/`DT` by this many days.
    Shift(i64),
    /// Leave dates exactly as they are.
    Keep,
}

impl DatePolicy {
    /// Resolve a [`DateMode`] into the policy the engine runs.
    ///
    /// `earliest_study_date` is the earliest `StudyDate` in the job's scope,
    /// which `ShiftToAnchor` needs; `patient_id` and `seed` seed `ShiftRandom`.
    /// A `ShiftToAnchor` with no usable study date degrades to `Profile` with a
    /// warning rather than silently shifting by zero — a zero shift would look
    /// like it worked while leaving every date intact.
    pub fn resolve(
        mode: DateMode,
        earliest_study_date: Option<&str>,
        seed: &str,
        patient_id: &str,
    ) -> Self {
        match mode {
            DateMode::Remove => Self::Profile,
            DateMode::Keep => Self::Keep,
            DateMode::ShiftFixed { days } => Self::Shift(days),
            DateMode::ShiftRandom { max_days } => {
                Self::Shift(random_offset(seed, patient_id, max_days))
            }
            DateMode::ShiftToAnchor { anchor } => {
                let anchor_text = String::from_utf8_lossy(&anchor).into_owned();
                let Some(anchor_date) = parse_da(&anchor_text) else {
                    log::warn!("de-identification: anchor {anchor_text:?} is not a valid date");
                    return Self::Profile;
                };
                let Some(earliest) = earliest_study_date.and_then(parse_da) else {
                    log::warn!(
                        "de-identification: no usable StudyDate in the scope, \
                         cannot anchor dates"
                    );
                    return Self::Profile;
                };
                Self::Shift((anchor_date - earliest).num_days())
            }
        }
    }

    /// True when the engine must leave date attributes for this stage to move,
    /// rather than letting the profile zero them.
    pub fn retains_dates(self) -> bool {
        matches!(self, Self::Shift(_) | Self::Keep)
    }
}

/// One offset for the whole job, drawn deterministically so that re-running a
/// job — or anonymizing a follow-up study — reproduces it.
fn random_offset(seed: &str, patient_id: &str, max_days: i64) -> i64 {
    let span = max_days.abs();
    if span == 0 {
        return 0;
    }
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update([0u8]);
    hasher.update(patient_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let raw = u64::from_be_bytes(bytes);
    // Map into [-span, span]; the modulus is one wider than the span on each
    // side so both endpoints are reachable.
    let width = (span as u64) * 2 + 1;
    (raw % width) as i64 - span
}

/// Parse a `DA` value: `YYYYMMDD`, or the retired ACR-NEMA `YYYY.MM.DD`.
pub fn parse_da(value: &str) -> Option<NaiveDate> {
    let text = value.trim();
    NaiveDate::parse_from_str(text, "%Y%m%d")
        .or_else(|_| NaiveDate::parse_from_str(text, "%Y.%m.%d"))
        .ok()
}

/// Shift a `DA` value, or return `None` when it does not parse.
pub fn shift_da(value: &str, days: i64) -> Option<String> {
    let date = parse_da(value)?;
    let shifted = date.checked_add_signed(Duration::days(days))?;
    Some(shifted.format("%Y%m%d").to_string())
}

/// Shift the date half of a `DT` value, keeping the time, the fraction and the
/// UTC offset exactly as they were.
///
/// `DT` is `YYYY[MM[DD[HH[MM[SS[.FFFFFF]]]]]][&ZZXX]`. Only a value with a full
/// `YYYYMMDD` date can be shifted by a number of days; anything shorter names a
/// month or a year, where "shift by n days" has no defined meaning.
pub fn shift_dt(value: &str, days: i64) -> Option<String> {
    let text = value.trim();
    let digits = text.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits < 8 {
        return None;
    }
    let shifted = shift_da(&text[..8], days)?;
    Some(format!("{shifted}{}", &text[8..]))
}

/// Apply `days` to one element value, which may be multi-valued (`\`-separated
/// as in DICOM). Components that do not parse are kept verbatim and reported.
///
/// Returns `None` when nothing in the value could be shifted, so the caller can
/// leave the element untouched rather than rewriting it identically.
pub fn shift_value(value: &str, days: i64, is_datetime: bool) -> Option<String> {
    let mut changed = false;
    let out: Vec<String> = value
        .split('\\')
        .map(|component| {
            if component.trim().is_empty() {
                return component.to_owned();
            }
            let shifted = if is_datetime {
                shift_dt(component, days)
            } else {
                shift_da(component, days)
            };
            match shifted {
                Some(new) => {
                    changed = true;
                    new
                }
                None => {
                    log::warn!(
                        "de-identification: {} value {component:?} does not parse, left as is",
                        if is_datetime { "DT" } else { "DA" }
                    );
                    component.to_owned()
                }
            }
        })
        .collect();
    changed.then(|| out.join("\\"))
}

/// `YYYYMMDD` → `YYYY0101`, for [`super::config::BirthDateMode::YearOnly`].
pub fn year_only(value: &str) -> Option<String> {
    let text = value.trim();
    if text.len() < 4 || !text[..4].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("{}0101", &text[..4]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifts_a_plain_date() {
        assert_eq!(shift_da("20240115", 10).as_deref(), Some("20240125"));
        assert_eq!(shift_da("20240115", -30).as_deref(), Some("20231216"));
        assert_eq!(shift_da("20240115", 0).as_deref(), Some("20240115"));
        // Leap day arithmetic is chrono's problem, not ours.
        assert_eq!(shift_da("20240228", 1).as_deref(), Some("20240229"));
        assert_eq!(shift_da("20230228", 1).as_deref(), Some("20230301"));
        // Retired ACR-NEMA punctuation is accepted on the way in and
        // normalized on the way out.
        assert_eq!(shift_da("2024.01.15", 1).as_deref(), Some("20240116"));
    }

    #[test]
    fn rejects_unparsable_dates() {
        assert_eq!(shift_da("", 1), None);
        assert_eq!(shift_da("notadate", 1), None);
        assert_eq!(shift_da("20241399", 1), None);
        assert_eq!(shift_da("2024", 1), None);
    }

    #[test]
    fn datetime_keeps_time_and_offset() {
        assert_eq!(
            shift_dt("20240115101530.123456+0100", 10).as_deref(),
            Some("20240125101530.123456+0100")
        );
        assert_eq!(
            shift_dt("20240115101530", -1).as_deref(),
            Some("20240114101530")
        );
        assert_eq!(shift_dt("20240115", 1).as_deref(), Some("20240116"));
        // Year- and month-precision DT values cannot be shifted by days.
        assert_eq!(shift_dt("2024", 1), None);
        assert_eq!(shift_dt("202401", 1), None);
    }

    #[test]
    fn multi_valued_shifts_each_component() {
        assert_eq!(
            shift_value("20240115\\20240215", 10, false).as_deref(),
            Some("20240125\\20240225")
        );
        // A bad component survives verbatim next to a good one.
        assert_eq!(
            shift_value("20240115\\rubbish", 10, false).as_deref(),
            Some("20240125\\rubbish")
        );
        // Nothing parsable at all: the caller leaves the element alone.
        assert_eq!(shift_value("rubbish", 10, false), None);
        assert_eq!(shift_value("", 10, false), None);
    }

    #[test]
    fn year_only_truncates() {
        assert_eq!(year_only("19740312").as_deref(), Some("19740101"));
        assert_eq!(year_only("1974").as_deref(), Some("19740101"));
        assert_eq!(year_only("bad"), None);
        assert_eq!(year_only(""), None);
    }

    #[test]
    fn anchor_resolves_against_the_earliest_study() {
        let policy = DatePolicy::resolve(
            DateMode::ShiftToAnchor {
                anchor: *b"20000101",
            },
            Some("20240115"),
            "seed",
            "PAT1",
        );
        // 2024-01-15 must land on 2000-01-01.
        let DatePolicy::Shift(days) = policy else {
            panic!("expected a shift, got {policy:?}");
        };
        assert_eq!(shift_da("20240115", days).as_deref(), Some("20000101"));
    }

    /// A missing study date must not look like a successful zero-day shift.
    #[test]
    fn anchor_without_a_study_date_falls_back_to_the_profile() {
        let policy = DatePolicy::resolve(
            DateMode::ShiftToAnchor {
                anchor: *b"20000101",
            },
            None,
            "seed",
            "PAT1",
        );
        assert_eq!(policy, DatePolicy::Profile);

        let bad_anchor = DatePolicy::resolve(
            DateMode::ShiftToAnchor {
                anchor: *b"99999999",
            },
            Some("20240115"),
            "seed",
            "PAT1",
        );
        assert_eq!(bad_anchor, DatePolicy::Profile);
    }

    #[test]
    fn random_offset_is_deterministic_and_bounded() {
        for max in [1i64, 7, 365, 3650] {
            for patient in ["PAT1", "PAT2", ""] {
                let a = random_offset("seed", patient, max);
                let b = random_offset("seed", patient, max);
                assert_eq!(a, b, "not deterministic for {patient} ± {max}");
                assert!(a.abs() <= max, "offset {a} out of ± {max}");
            }
        }
        // The seed and the patient both move the offset.
        assert_ne!(
            random_offset("seed-a", "PAT1", 3650),
            random_offset("seed-b", "PAT1", 3650)
        );
        assert_eq!(random_offset("seed", "PAT1", 0), 0);
    }

    #[test]
    fn modes_map_to_policies() {
        let r = |m| DatePolicy::resolve(m, Some("20240115"), "seed", "PAT1");
        assert_eq!(r(DateMode::Remove), DatePolicy::Profile);
        assert_eq!(r(DateMode::Keep), DatePolicy::Keep);
        assert_eq!(
            r(DateMode::ShiftFixed { days: -30 }),
            DatePolicy::Shift(-30)
        );
        assert!(r(DateMode::ShiftRandom { max_days: 10 }).retains_dates());
        assert!(!DatePolicy::Profile.retains_dates());
    }
}
