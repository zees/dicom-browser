//! SEND-RS (PS3.18 Annex @ / Table @.1-1) types, response parser, and UID generator.

use serde_json::Value;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default)]
pub enum SendRsStatus {
    #[default]
    Pending,
    Success,
    Warning,
    Failure,
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct SendRsResult {
    pub status: SendRsStatus,
    pub remaining: u16,
    pub completed: u16,
    pub failed: u16,
    pub warning: u16,
    #[allow(dead_code)]
    pub failed_uids: Vec<String>,
    /// Raw HTTP status (200 = terminal, 202 = pending).
    #[allow(dead_code)]
    pub http_status: u16,
    /// Server-requested polling interval from Retry-After header (seconds).
    pub retry_after: Option<u64>,
}

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

pub enum SendRsScope<'a> {
    Studies,
    Series {
        study_uid: &'a str,
    },
    Instances {
        study_uid: &'a str,
        series_uid: &'a str,
    },
}

// ---------------------------------------------------------------------------
// UID generator
// ---------------------------------------------------------------------------

/// Generate a DICOM UID in the 2.25 UUID branch: `2.25.<uuid-as-128bit-decimal>`.
pub fn new_transaction_uid() -> String {
    let n = u128::from_be_bytes(*Uuid::new_v4().as_bytes());
    format!("2.25.{n}")
}

// ---------------------------------------------------------------------------
// Response parser
// ---------------------------------------------------------------------------

/// Parse a SEND-RS response body (Group 0000 DICOM JSON) into a `SendRsResult`.
///
/// Tag mapping (PS3.18 Annex @, Table @.1-1):
///   (0000,0900) CommandStatus — hex u16 determining `status`
///   (0000,1020) Remaining     — present when Pending
///   (0000,1021) Completed
///   (0000,1022) Failed
///   (0000,1023) Warning
///   (0008,0058) Failed SOP Instance UID List — present when failed > 0
pub fn parse_send_result(json: &Value, http_status: u16) -> SendRsResult {
    let status_val = tag_u16(json, "00000900");
    let status = match status_val {
        0xFF00 | 0xFF01 => SendRsStatus::Pending,
        0x0000 => SendRsStatus::Success,
        0xB000 | 0xB006 | 0xB007 => SendRsStatus::Warning,
        _ => SendRsStatus::Failure,
    };

    let failed_uids = tag_string_list(json, "00080058");

    SendRsResult {
        status,
        remaining: tag_u16(json, "00001020"),
        completed: tag_u16(json, "00001021"),
        failed: tag_u16(json, "00001022"),
        warning: tag_u16(json, "00001023"),
        failed_uids,
        http_status,
        retry_after: None, // caller sets this from Retry-After header
    }
}

// ---------------------------------------------------------------------------
// DICOM JSON helpers (tag key is 8 uppercase hex chars, e.g. "00000900")
// ---------------------------------------------------------------------------

fn tag_u16(json: &Value, tag: &str) -> u16 {
    let tag_upper = tag.to_uppercase();
    json.get(&tag_upper)
        .or_else(|| json.get(tag))
        .and_then(|v| v.get("Value"))
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| {
            // DICOM JSON encodes integers as JSON numbers
            if let Some(n) = v.as_u64() {
                return Some(n as u16);
            }
            // Some servers send status as a hex string
            if let Some(s) = v.as_str() {
                return u16::from_str_radix(s.trim_start_matches("0x"), 16).ok();
            }
            None
        })
        .unwrap_or(0)
}

fn tag_string_list(json: &Value, tag: &str) -> Vec<String> {
    let tag_upper = tag.to_uppercase();
    json.get(&tag_upper)
        .or_else(|| json.get(tag))
        .and_then(|v| v.get("Value"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_json(
        status_hex: u64,
        remaining: u64,
        completed: u64,
        failed: u64,
        warning: u64,
    ) -> Value {
        json!({
            "00000900": { "vr": "US", "Value": [status_hex] },
            "00001020": { "vr": "US", "Value": [remaining] },
            "00001021": { "vr": "US", "Value": [completed] },
            "00001022": { "vr": "US", "Value": [failed] },
            "00001023": { "vr": "US", "Value": [warning] },
        })
    }

    #[test]
    fn test_pending() {
        let j = make_json(0xFF00, 10, 5, 0, 0);
        let r = parse_send_result(&j, 202);
        assert_eq!(r.status, SendRsStatus::Pending);
        assert_eq!(r.remaining, 10);
        assert_eq!(r.completed, 5);
        assert_eq!(r.http_status, 202);
    }

    #[test]
    fn test_success() {
        let j = make_json(0x0000, 0, 15, 0, 0);
        let r = parse_send_result(&j, 200);
        assert_eq!(r.status, SendRsStatus::Success);
        assert_eq!(r.completed, 15);
    }

    #[test]
    fn test_warning() {
        let j = make_json(0xB000, 0, 14, 0, 1);
        let r = parse_send_result(&j, 200);
        assert_eq!(r.status, SendRsStatus::Warning);
        assert_eq!(r.warning, 1);
    }

    #[test]
    fn test_failure() {
        let j = json!({
            "00000900": { "vr": "US", "Value": [0xA702u64] },
            "00001020": { "vr": "US", "Value": [0u64] },
            "00001021": { "vr": "US", "Value": [0u64] },
            "00001022": { "vr": "US", "Value": [2u64] },
            "00001023": { "vr": "US", "Value": [0u64] },
            "00080058": { "vr": "UI", "Value": ["1.2.3.4", "5.6.7.8"] },
        });
        let r = parse_send_result(&j, 200);
        assert_eq!(r.status, SendRsStatus::Failure);
        assert_eq!(r.failed, 2);
        assert_eq!(r.failed_uids, vec!["1.2.3.4", "5.6.7.8"]);
    }

    #[test]
    fn test_new_transaction_uid() {
        let uid = new_transaction_uid();
        assert!(uid.starts_with("2.25."), "UID must start with 2.25.: {uid}");
        assert!(
            uid.len() <= 64,
            "UID must be ≤ 64 chars, got {}: {uid}",
            uid.len()
        );
        assert!(
            uid.chars().all(|c| c.is_ascii_digit() || c == '.'),
            "UID must contain only digits and dots: {uid}"
        );
    }
}
