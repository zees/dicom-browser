//! Human-readable decoding of statuses, rejections, aborts and UIDs, so the UI
//! only renders strings.

use dicom_core::dictionary::UidDictionary as _;
use dicom_dictionary_std::StandardSopClassDictionary;
use dicom_encoding::TransferSyntaxIndex as _;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;

use crate::model::{DimseOp, HttpResponse, Operation, WebService, header};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatusCategory {
    Success,
    Pending,
    Cancel,
    Warning,
    Failure,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusInfo {
    pub category: StatusCategory,
    pub text: String,
}

/// Status codes per PS3.7 Annex C and the service-specific tables of PS3.4.
/// `op` is the request or response the status belongs to; some codes mean
/// different things per service.
pub fn describe_status(op: DimseOp, code: u16) -> StatusInfo {
    use StatusCategory::*;
    let req = op.request();
    let sub_ops = matches!(req, DimseOp::CMoveRq | DimseOp::CGetRq);
    let (category, text): (StatusCategory, &str) = match code {
        0x0000 => (Success, "Success"),
        0xFF00 => (Pending, "Pending"),
        0xFF01 => (Pending, "Pending: optional keys not supported"),
        0xFE00 => (Cancel, "Canceled"),
        0x0001 => (Warning, "Requested optional attributes not supported"),
        0x0107 => (Warning, "Attribute list error"),
        0x0116 => (Warning, "Attribute value out of range"),
        0xB000 if sub_ops => (
            Warning,
            "Sub-operations complete: one or more failures or warnings",
        ),
        0xB000 => (Warning, "Coercion of data elements"),
        0xB006 => (Warning, "Elements discarded"),
        0xB007 => (Warning, "Data set does not match SOP class"),
        0xB001..=0xBFFF => (Warning, "Warning"),
        0x0105 => (Failure, "No such attribute"),
        0x0106 => (Failure, "Invalid attribute value"),
        0x0110 => (Failure, "Processing failure"),
        0x0111 => (Failure, "Duplicate SOP instance"),
        0x0112 => (Failure, "No such SOP instance"),
        0x0113 => (Failure, "No such event type"),
        0x0114 => (Failure, "No such argument"),
        0x0115 => (Failure, "Invalid argument value"),
        0x0117 => (Failure, "Invalid object instance"),
        0x0118 => (Failure, "No such SOP class"),
        0x0119 => (Failure, "Class-instance conflict"),
        0x0120 => (Failure, "Missing attribute"),
        0x0121 => (Failure, "Missing attribute value"),
        0x0122 => (Failure, "Refused: SOP class not supported"),
        0x0123 => (Failure, "No such action"),
        0x0124 => (Failure, "Refused: not authorized"),
        0x0210 => (Failure, "Duplicate invocation"),
        0x0211 => (Failure, "Unrecognized operation"),
        0x0212 => (Failure, "Mistyped argument"),
        0x0213 => (Failure, "Resource limitation"),
        0xA701 if sub_ops => (
            Failure,
            "Refused: out of resources, unable to calculate number of matches",
        ),
        0xA702 if sub_ops => (
            Failure,
            "Refused: out of resources, unable to perform sub-operations",
        ),
        0xA700..=0xA7FF => (Failure, "Refused: out of resources"),
        0xA801 => (Failure, "Refused: move destination unknown"),
        0xA900 if req != DimseOp::CStoreRq => {
            (Failure, "Error: identifier does not match SOP class")
        }
        0xA900..=0xA9FF => (Failure, "Error: data set does not match SOP class"),
        0xC000..=0xCFFF => (Failure, "Error: cannot understand / unable to process"),
        _ => (Failure, "Failure (unknown status code)"),
    };
    StatusInfo {
        category,
        text: format!("{text} ({code:04X}H)"),
    }
}

/// An HTTP status with its DICOMweb meaning (PS3.18 §8.5 and the
/// per-service status tables).
pub fn describe_http_status(service: WebService, code: u16) -> StatusInfo {
    use StatusCategory::*;
    let stow = service == WebService::Stow;
    let qido = service.is_qido();
    let (category, text): (StatusCategory, &str) = match code {
        100 => (Pending, "Continue"),
        101 => (Success, "Switching protocols (no longer HTTP/1.1)"),
        102 | 103 => (Pending, "Interim response"),
        200 => (Success, "OK"),
        201 => (Success, "Created"),
        202 if stow => (
            Warning,
            "Accepted: some instances failed or stored with warnings",
        ),
        202 => (Success, "Accepted"),
        204 if qido => (Success, "No content: no matches"),
        204 => (Success, "No content"),
        206 if qido => (Warning, "Partial content: more matches than returned"),
        206 => (Success, "Partial content"),
        c if (200..300).contains(&c) => (Success, "Success"),
        301 | 302 | 303 | 307 | 308 => (Warning, "Redirect (see Location)"),
        304 => (Success, "Not modified"),
        c if (300..400).contains(&c) => (Warning, "Redirect"),
        400 if qido => (Failure, "Bad request: invalid query parameters"),
        400 => (Failure, "Bad request: invalid path, parameters or payload"),
        401 => (Failure, "Unauthorized: credentials missing or not accepted"),
        403 => (Failure, "Forbidden: not allowed for these credentials"),
        404 => (
            Failure,
            "Not found: no such resource, or no DICOMweb service at this path",
        ),
        405 => (Failure, "Method not allowed on this resource"),
        406 => (
            Failure,
            "Not acceptable: none of the Accept media types can be returned",
        ),
        409 if stow => (Failure, "Conflict: no instance was stored"),
        409 => (Failure, "Conflict"),
        410 => (Failure, "Gone: the resource was removed"),
        413 if qido => (Failure, "Payload too large: the query matches too much"),
        413 => (Failure, "Payload too large"),
        414 => (Failure, "URI too long"),
        415 => (Failure, "Unsupported media type (Content-Type)"),
        429 => (Failure, "Too many requests"),
        c if (400..500).contains(&c) => (Failure, "Client error"),
        500 => (Failure, "Internal server error"),
        501 => (Failure, "Not implemented: the server lacks this service"),
        502 => (Failure, "Bad gateway"),
        503 => (Failure, "Service unavailable: busy or down"),
        504 => (Failure, "Gateway timeout"),
        c if (500..600).contains(&c) => (Failure, "Server error"),
        _ => (Failure, "Unknown status code"),
    };
    StatusInfo {
        category,
        text: format!("{code} {text}"),
    }
}

/// An HTTP response's status, downgraded to a warning when a 2xx carries
/// a `Warning` header (PS3.18 §8.4.3) or a STOW-RS failure.
pub fn describe_http_response(r: &HttpResponse) -> StatusInfo {
    let mut info = describe_http_status(r.service, r.status);
    let warned = header(&r.headers, "warning").is_some()
        || r.stow.as_ref().is_some_and(|s| !s.failed.is_empty());
    if info.category == StatusCategory::Success && warned && (200..300).contains(&r.status) {
        info.category = StatusCategory::Warning;
        info.text += " (with warnings)";
    }
    info
}

/// Headers whose values are credentials: masked unless the user reveals
/// them, never exported (plan-65 R4).
pub fn is_credential_header(name: &str) -> bool {
    [
        "authorization",
        "proxy-authorization",
        "cookie",
        "set-cookie",
    ]
    .iter()
    .any(|h| name.eq_ignore_ascii_case(h))
}

/// The status of an operation's final response.
pub fn describe_operation_status(op: Operation, code: u16) -> StatusInfo {
    match op {
        Operation::Dimse(op) => describe_status(op, code),
        Operation::Http(service) => describe_http_status(service, code),
    }
}

/// A-ASSOCIATE-RJ per PS3.8 Table 9-21.
pub fn describe_reject(result: u8, source: u8, reason: u8) -> String {
    let result = match result {
        1 => "permanent",
        2 => "transient",
        _ => "unknown result",
    };
    let (source_text, reason_text) = match (source, reason) {
        (1, 1) => ("service user", "no reason given"),
        (1, 2) => ("service user", "application context name not supported"),
        (1, 3) => ("service user", "calling AE title not recognized"),
        (1, 7) => ("service user", "called AE title not recognized"),
        (1, _) => ("service user", "reserved reason"),
        (2, 1) => ("service provider (ACSE)", "no reason given"),
        (2, 2) => ("service provider (ACSE)", "protocol version not supported"),
        (2, _) => ("service provider (ACSE)", "reserved reason"),
        (3, 1) => ("service provider (presentation)", "temporary congestion"),
        (3, 2) => ("service provider (presentation)", "local limit exceeded"),
        (3, _) => ("service provider (presentation)", "reserved reason"),
        _ => ("unknown source", "unknown reason"),
    };
    format!(
        "Rejected ({result}) by {source_text}: {reason_text} [source {source}, reason {reason}]"
    )
}

/// A-ABORT per PS3.8 Table 9-26.
pub fn describe_abort(source: u8, reason: u8) -> String {
    match source {
        0 => format!("Aborted by service user [source 0, reason {reason}]"),
        2 => {
            let r = match reason {
                0 => "reason not specified",
                1 => "unrecognized PDU",
                2 => "unexpected PDU",
                4 => "unrecognized PDU parameter",
                5 => "unexpected PDU parameter",
                6 => "invalid PDU parameter value",
                _ => "reserved reason",
            };
            format!("Aborted by service provider: {r} [source 2, reason {reason}]")
        }
        _ => format!("Aborted (reserved source) [source {source}, reason {reason}]"),
    }
}

/// Presentation context result, PS3.8 Table 9-18.
pub fn pc_result_name(result: u8) -> &'static str {
    match result {
        0 => "accepted",
        1 => "user rejection",
        2 => "no reason (provider rejection)",
        3 => "abstract syntax not supported",
        4 => "transfer syntaxes not supported",
        _ => "unknown result",
    }
}

/// User identity type, PS3.7 Table D.3-14.
pub fn user_identity_kind_name(kind: u8) -> &'static str {
    match kind {
        1 => "username",
        2 => "username and passcode",
        3 => "Kerberos service ticket",
        4 => "SAML assertion",
        5 => "JSON web token",
        _ => "unknown",
    }
}

/// The name of a SOP class, transfer syntax or the application context.
pub fn uid_name(uid: &str) -> Option<&'static str> {
    let uid = uid.trim_end_matches(['\0', ' ']);
    if uid == "1.2.840.10008.3.1.1.1" {
        return Some("DICOM Application Context");
    }
    if let Some(entry) = StandardSopClassDictionary.by_uid(uid) {
        return Some(entry.name);
    }
    TransferSyntaxRegistry.get(uid).map(|ts| ts.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        let s = describe_status(DimseOp::CStoreRsp, 0x0000);
        assert_eq!(s.category, StatusCategory::Success);
        assert_eq!(s.text, "Success (0000H)");
        assert_eq!(
            describe_status(DimseOp::CFindRsp, 0xFF00).category,
            StatusCategory::Pending
        );
        assert_eq!(
            describe_status(DimseOp::CFindRsp, 0xFE00).category,
            StatusCategory::Cancel
        );
        assert!(
            describe_status(DimseOp::CMoveRsp, 0xB000)
                .text
                .contains("Sub-operations")
        );
        assert!(
            describe_status(DimseOp::CStoreRsp, 0xB000)
                .text
                .contains("Coercion")
        );
        assert!(
            describe_status(DimseOp::CMoveRsp, 0xA801)
                .text
                .contains("destination unknown")
        );
        assert!(
            describe_status(DimseOp::CStoreRsp, 0xA7FF)
                .text
                .contains("out of resources")
        );
        assert!(
            describe_status(DimseOp::CFindRsp, 0xA900)
                .text
                .contains("identifier")
        );
        assert_eq!(
            describe_status(DimseOp::CStoreRsp, 0xC123).category,
            StatusCategory::Failure
        );
        assert_eq!(
            describe_status(DimseOp::NActionRsp, 0x0122).category,
            StatusCategory::Failure
        );
    }

    #[test]
    fn rejects_and_aborts() {
        assert_eq!(
            describe_reject(1, 1, 3),
            "Rejected (permanent) by service user: calling AE title not recognized [source 1, reason 3]"
        );
        assert!(describe_reject(2, 3, 1).contains("transient"));
        assert!(describe_reject(2, 3, 1).contains("temporary congestion"));
        assert!(describe_abort(2, 2).contains("unexpected PDU"));
        assert!(describe_abort(0, 0).contains("service user"));
    }

    #[test]
    fn names() {
        assert_eq!(
            uid_name("1.2.840.10008.1.1"),
            Some("Verification SOP Class")
        );
        assert_eq!(
            uid_name("1.2.840.10008.1.2\0"),
            Some("Implicit VR Little Endian")
        );
        assert_eq!(uid_name("1.2.3.4"), None);
        assert_eq!(pc_result_name(3), "abstract syntax not supported");
    }

    #[test]
    fn http_statuses() {
        use crate::model::QueryLevel;
        let qido = WebService::Qido(QueryLevel::Studies);
        assert_eq!(
            describe_http_status(qido, 204).text,
            "204 No content: no matches"
        );
        assert_eq!(
            describe_http_status(WebService::Stow, 202).category,
            StatusCategory::Warning
        );
        assert_eq!(
            describe_http_status(WebService::Stow, 409).category,
            StatusCategory::Failure
        );
        assert_eq!(
            describe_http_status(WebService::Other, 100).category,
            StatusCategory::Pending
        );
        assert!(
            describe_http_status(qido, 413)
                .text
                .contains("matches too much")
        );
        assert!(is_credential_header("Authorization"));
        assert!(!is_credential_header("Accept"));
    }
}
