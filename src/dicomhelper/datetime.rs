//! Display formatting for DICOM date/time attributes.

/// Format a DICOM DA/TM pair as `DD.MM.YYYY HH:MM:SS` for display. Either half
/// may be absent or malformed: whatever is unusable is dropped rather than
/// guessed at, so an object with only a date still shows its date.
pub fn format_dicom_datetime(date: &str, time: &str) -> String {
    let d = date.trim();
    let date_txt = if d.len() == 8 && d.chars().all(|c| c.is_ascii_digit()) {
        format!("{}.{}.{}", &d[6..8], &d[4..6], &d[0..4])
    } else {
        String::new()
    };

    // TM is `HHMMSS.FFFFFF` with everything after the hours optional; the
    // fractional seconds are noise here and are dropped.
    let t: String = time
        .trim()
        .chars()
        .take_while(|c| *c != '.')
        .filter(|c| c.is_ascii_digit())
        .collect();
    let time_txt = match t.len() {
        0 | 1 => String::new(),
        2 | 3 => format!("{}:00", &t[0..2]),
        4 | 5 => format!("{}:{}", &t[0..2], &t[2..4]),
        _ => format!("{}:{}:{}", &t[0..2], &t[2..4], &t[4..6]),
    };

    match (date_txt.is_empty(), time_txt.is_empty()) {
        (true, true) => String::new(),
        (false, true) => date_txt,
        (true, false) => time_txt,
        (false, false) => format!("{date_txt} {time_txt}"),
    }
}

#[cfg(test)]
mod tests {
    use super::format_dicom_datetime;

    #[test]
    fn a_full_da_tm_pair_reads_as_a_local_timestamp() {
        assert_eq!(
            format_dicom_datetime("20240503", "142233.000000"),
            "03.05.2024 14:22:33"
        );
    }

    #[test]
    fn half_a_timestamp_still_shows_the_half_that_parsed() {
        assert_eq!(format_dicom_datetime("20240503", ""), "03.05.2024");
        assert_eq!(format_dicom_datetime("", "1422"), "14:22");
        assert_eq!(format_dicom_datetime("2024", "x"), "");
    }

    #[test]
    fn a_truncated_tm_is_padded_rather_than_dropped() {
        assert_eq!(format_dicom_datetime("", "14"), "14:00");
        assert_eq!(format_dicom_datetime("", "1422"), "14:22");
    }
}
