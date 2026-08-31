//! Data model for the Series Overview — one card per series of a patient, with
//! a thumbnail taken from the middle of the series.
//!
//! See `src/doc/plan-31-series-overview.md`.
//!
//! **Rows are addressed by `series_instance_uid`, never by index.** The view
//! sorts and filters them, so an index into `rows` is not a stable identity;
//! every side-map (texture cache, in-flight set, cache writes) keys on the UID.

use std::sync::Arc;

/// A decoded thumbnail, ready to be uploaded as a texture.
///
/// RGBA rather than PNG: whoever produced this — the renderer, or a decode of
/// a cached PNG — did so on a worker thread, so the UI thread never decodes an
/// image while laying out a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbImage {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// Where a row's thumbnail currently stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbState {
    /// A modality with no renderable pixel data (RTSTRUCT, RTPLAN, SR, …).
    /// Renders as a modality glyph and is never fetched.
    NotApplicable,
    /// Not requested yet — waiting for the viewport to come near it.
    Pending,
    /// A worker is fetching and decoding this one.
    Loading,
    Ready(Arc<ThumbImage>),
    /// Retrieval or decode failed; the message is shown on hover.
    Failed(String),
}

impl ThumbState {
    /// Whether this row still wants work done on it.
    pub fn is_outstanding(&self) -> bool {
        matches!(self, ThumbState::Pending | ThumbState::Loading)
    }

    /// Whether this row will ever need a fetch (used for the progress total).
    pub fn counts_toward_progress(&self) -> bool {
        !matches!(self, ThumbState::NotApplicable)
    }
}

/// One series in the overview.
#[derive(Debug, Clone)]
pub struct SeriesPreviewRow {
    /// The identity of this row. Every side-map keys on it.
    pub series_instance_uid: String,
    pub study_instance_uid: String,
    pub study_description: String,
    pub modality: String,
    pub series_number: String,
    pub series_description: String,
    /// Raw DICOM DA (0008,0021).
    pub series_date: String,
    /// Raw DICOM TM (0008,0031).
    pub series_time: String,
    /// Raw DICOM DA (0008,0020) of the owning study — the sort fallback.
    pub study_date: String,
    /// Instance count, once known. `None` until the instance query runs (or
    /// forever, for a backend that reports none).
    pub instance_count: Option<usize>,
    /// SOP Instance UID the thumbnail was taken from, for the tooltip.
    pub thumb_sop_uid: String,
    pub thumb: ThumbState,
}

impl SeriesPreviewRow {
    /// Descending sort key: newest first.
    ///
    /// Series date/time is the real answer; a series that carries none falls
    /// back to its study's date. Anything unparseable sorts last rather than
    /// pretending to be the epoch — a malformed date must not float to the top
    /// of a "latest first" list.
    pub fn sort_key(&self) -> (u32, u32) {
        let date = parse_da(&self.series_date).or_else(|| parse_da(&self.study_date));
        match date {
            Some(d) => (d, parse_tm(&self.series_time).unwrap_or(0)),
            None => (0, 0),
        }
    }

    /// Free-text match over the fields a user would search: modality, number,
    /// description and study description. Case-insensitive substring.
    pub fn matches_filter(&self, needle_lower: &str) -> bool {
        if needle_lower.is_empty() {
            return true;
        }
        [
            &self.modality,
            &self.series_number,
            &self.series_description,
            &self.study_description,
        ]
        .iter()
        .any(|f| f.to_lowercase().contains(needle_lower))
    }
}

/// `YYYYMMDD` → a sortable integer. Rejects anything else.
fn parse_da(raw: &str) -> Option<u32> {
    let d = raw.trim();
    (d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()))
        .then(|| d.parse::<u32>().ok())
        .flatten()
        .filter(|v| *v > 0)
}

/// `HHMMSS.FFFFFF` → seconds since midnight. Partial values are accepted; the
/// fractional part is dropped.
fn parse_tm(raw: &str) -> Option<u32> {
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

/// Sort rows newest-first, in place.
///
/// Ties break on study UID then series number so the order is stable across
/// reloads — the same patient must not shuffle its cards between openings.
pub fn sort_newest_first(rows: &mut [SeriesPreviewRow]) {
    rows.sort_by(|a, b| {
        b.sort_key()
            .cmp(&a.sort_key())
            .then_with(|| a.study_instance_uid.cmp(&b.study_instance_uid))
            .then_with(|| {
                let (na, nb) = (
                    a.series_number.parse::<i64>().unwrap_or(i64::MAX),
                    b.series_number.parse::<i64>().unwrap_or(i64::MAX),
                );
                na.cmp(&nb)
            })
            .then_with(|| a.series_instance_uid.cmp(&b.series_instance_uid))
    });
}

/// How far the overview has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesOverviewPhase {
    /// Series-level queries in flight; cached rows may already be showing.
    QueryingSeries,
    /// The series list is complete; thumbnails may still be arriving.
    Ready,
    /// The scope produced nothing, or every query failed.
    Failed,
}

/// State of one browser tab's Series Overview.
#[derive(Debug, Clone)]
pub struct SeriesOverviewState {
    /// Sorted newest-first. Display filters never reorder or remove entries
    /// here — they are applied when drawing.
    pub rows: Vec<SeriesPreviewRow>,
    pub phase: SeriesOverviewPhase,
    /// Human-readable scope, shown in the panel header.
    pub scope_label: String,
    /// Index into *this tab's* patients for the patient that owns these rows.
    pub pi: usize,
    /// Bumped per open; results carrying an older generation are dropped.
    pub generation: u64,
    /// Free-text filter (display only).
    pub filter: String,
    /// Hide modalities that carry no pixel data (display only). On by default:
    /// the overview answers "what imaging does this patient have?", and the RT
    /// and document objects are what the RT Bundles tab is for.
    pub image_only: bool,
    /// Group cards under a heading per study (display only).
    pub group_by_study: bool,
    /// User asked the thumbnail queue to stop.
    pub paused: bool,
    /// Set when every query failed, for the empty-state message.
    pub error: Option<String>,
}

impl SeriesOverviewState {
    pub fn new(pi: usize, scope_label: String, generation: u64) -> Self {
        Self {
            rows: Vec::new(),
            phase: SeriesOverviewPhase::QueryingSeries,
            scope_label,
            pi,
            generation,
            filter: String::new(),
            image_only: true,
            group_by_study: false,
            paused: false,
            error: None,
        }
    }

    /// (done, total) thumbnails, counting only rows that can have one.
    pub fn progress(&self) -> (usize, usize) {
        let total = self
            .rows
            .iter()
            .filter(|r| r.thumb.counts_toward_progress())
            .count();
        let outstanding = self
            .rows
            .iter()
            .filter(|r| r.thumb.is_outstanding())
            .count();
        (total - outstanding, total)
    }

    /// Position of a row by its UID — the only sanctioned way to address one.
    pub fn index_of(&self, series_uid: &str) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| r.series_instance_uid == series_uid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(series_date: &str, series_time: &str, study_date: &str, num: &str) -> SeriesPreviewRow {
        SeriesPreviewRow {
            series_instance_uid: format!("S{num}"),
            study_instance_uid: "ST1".to_owned(),
            study_description: String::new(),
            modality: "CT".to_owned(),
            series_number: num.to_owned(),
            series_description: String::new(),
            series_date: series_date.to_owned(),
            series_time: series_time.to_owned(),
            study_date: study_date.to_owned(),
            instance_count: None,
            thumb_sop_uid: String::new(),
            thumb: ThumbState::Pending,
        }
    }

    #[test]
    fn newest_series_sorts_first() {
        let mut rows = vec![
            row("20260310", "080000", "", "1"),
            row("20260312", "090000", "", "2"),
            row("20260312", "081400", "", "3"),
        ];
        sort_newest_first(&mut rows);
        let order: Vec<&str> = rows.iter().map(|r| r.series_number.as_str()).collect();
        assert_eq!(order, ["2", "3", "1"]);
    }

    #[test]
    fn a_series_without_a_date_falls_back_to_its_study() {
        let r = row("", "", "20260312", "1");
        assert_eq!(r.sort_key(), (20260312, 0));
    }

    #[test]
    fn undated_rows_sort_last_not_first() {
        let mut rows = vec![
            row("", "", "", "1"),
            row("20200101", "", "", "2"),
            row("garbage", "", "", "3"),
        ];
        sort_newest_first(&mut rows);
        assert_eq!(rows[0].series_number, "2");
        // The two unparseable ones keep a deterministic order behind it.
        assert_eq!(rows[1].sort_key(), (0, 0));
        assert_eq!(rows[2].sort_key(), (0, 0));
    }

    #[test]
    fn same_timestamp_breaks_ties_stably_by_series_number() {
        let mut rows = vec![
            row("20260312", "080000", "", "10"),
            row("20260312", "080000", "", "2"),
        ];
        sort_newest_first(&mut rows);
        assert_eq!(rows[0].series_number, "2", "numeric, not lexical, order");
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
    fn progress_ignores_rows_that_can_never_have_a_thumbnail() {
        let mut st = SeriesOverviewState::new(0, "P".to_owned(), 1);
        let mut a = row("20260312", "", "", "1");
        a.thumb = ThumbState::NotApplicable;
        let mut b = row("20260312", "", "", "2");
        b.thumb = ThumbState::Ready(Arc::new(ThumbImage {
            rgba: vec![0; 4],
            w: 1,
            h: 1,
        }));
        let c = row("20260312", "", "", "3"); // Pending
        st.rows = vec![a, b, c];
        assert_eq!(st.progress(), (1, 2));
    }

    #[test]
    fn filter_matches_modality_and_description_case_insensitively() {
        let mut r = row("20260312", "", "", "1");
        r.series_description = "Thorax nativ".to_owned();
        assert!(r.matches_filter("thorax"));
        assert!(r.matches_filter("ct"));
        assert!(!r.matches_filter("mr"));
        assert!(r.matches_filter(""));
    }
}
