//! RFC 5424 framing for ITI-20 (plan-70 §1 `syslog.rs`), and RFC 5425
//! octet counting for the TLS transport.
//!
//! ITI TF-2 rev. 20.2 §3.20.4.1.2: facility 10 (security/authorization);
//! severity 5 for most messages, 4 allowed "if that is appropriate" — used
//! here for failures; STRUCTURED-DATA "is not used"; MSG is the DICOM audit
//! XML; the UTF-8 BOM is "discouraged, but acceptable", so none is written.

use chrono::{DateTime, Utc};

/// Facility 10, security/authorization messages (RFC 5424 §6.2.1).
const FACILITY: u8 = 10;

/// The header fields that do not change between messages.
#[derive(Debug, Clone)]
pub struct Header {
    pub hostname: String,
    pub app_name: String,
    pub procid: String,
    pub msgid: String,
}

/// One RFC 5424 message carrying `xml`. `outcome` is the event's
/// EventOutcomeIndicator: a failure is sent at severity 4 (warning).
pub fn message(header: &Header, xml: &str, at: DateTime<Utc>, outcome: u8) -> Vec<u8> {
    let pri = pri(outcome);
    format!(
        "<{pri}>1 {} {} {} {} {} - {xml}",
        super::xml::timestamp(at),
        field(&header.hostname, 255),
        field(&header.app_name, 48),
        field(&header.procid, 128),
        field(&header.msgid, 32),
    )
    .into_bytes()
}

/// The PRI of a message whose EventOutcomeIndicator is `outcome`: facility
/// 10, severity 5 (notice), or 4 (warning) for a failure.
pub fn pri(outcome: u8) -> u8 {
    let severity = if outcome == 0 { 5 } else { 4 };
    FACILITY * 8 + severity
}

/// RFC 5425 §4.3 octet-counting: `MSG-LEN SP SYSLOG-MSG`, the length in
/// octets, not characters.
pub fn octet_counted(message: &[u8]) -> Vec<u8> {
    let mut out = format!("{} ", message.len()).into_bytes();
    out.extend_from_slice(message);
    out
}

/// A header field: PRINTUSASCII (33–126) only, at most `max` characters,
/// `-` (NILVALUE) when nothing is left (RFC 5424 §6).
fn field(value: &str, max: usize) -> String {
    let s: String = value
        .chars()
        .map(|c| if ('!'..='~').contains(&c) { c } else { '_' })
        .take(max)
        .collect();
    if s.is_empty() { "-".to_owned() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn header() -> Header {
        Header {
            hostname: "ws-01".to_owned(),
            app_name: "dicom_browser".to_owned(),
            procid: "4242".to_owned(),
            msgid: "IHE+RFC-3881".to_owned(),
        }
    }

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 16, 9, 30, 5).unwrap()
    }

    #[test]
    fn header_pri_and_no_bom() {
        let m = message(&header(), "<AuditMessage/>", at(), 0);
        assert_eq!(
            String::from_utf8(m).unwrap(),
            "<85>1 2026-12-16T09:30:05.000Z ws-01 dicom_browser 4242 IHE+RFC-3881 - <AuditMessage/>"
        );
        let failed = message(&header(), "<x/>", at(), 8);
        assert!(failed.starts_with(b"<84>1 "));
    }

    #[test]
    fn header_fields_are_sanitised() {
        let mut h = header();
        h.hostname = "my host".to_owned();
        h.app_name = String::new();
        h.msgid = "ä".repeat(40);
        let m = String::from_utf8(message(&h, "x", at(), 0)).unwrap();
        let parts: Vec<&str> = m.split(' ').collect();
        assert_eq!(parts[2], "my_host");
        assert_eq!(parts[3], "-");
        assert_eq!(parts[5], "_".repeat(32));
    }

    #[test]
    fn octet_count_counts_bytes_not_chars() {
        let msg = "ü李".as_bytes();
        assert_eq!(msg.len(), 5);
        assert_eq!(octet_counted(msg), b"5 \xc3\xbc\xe6\x9d\x8e");
    }
}
