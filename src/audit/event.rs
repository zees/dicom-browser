//! The audit events this application emits (plan-70 §5), typed, and the code
//! values they carry.
//!
//! Every code was checked against DICOM PS3.15 A.5 and PS3.16 CID 400–405
//! (current edition, read 2026-12-16), not copied from the plan.

/// A coded value (PS3.15 A.5.1.1 `CodedValueType`). `originalText` is
/// required by the schema, so every code carries its meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Code {
    pub code: &'static str,
    pub system: &'static str,
    pub meaning: &'static str,
}

const fn dcm(code: &'static str, meaning: &'static str) -> Code {
    Code {
        code,
        system: "DCM",
        meaning,
    }
}

/// The numeric ParticipantObjectIDTypeCode values of PS3.15 A.5.1.2.4 come
/// from RFC 3881, not from a DICOM context group; the standard gives no
/// coding scheme name for them, and `RFC-3881` is the name ARRs expect.
const fn rfc3881(code: &'static str, meaning: &'static str) -> Code {
    Code {
        code,
        system: "RFC-3881",
        meaning,
    }
}

// EventID (CID 400).
pub const EV_APPLICATION_ACTIVITY: Code = dcm("110100", "Application Activity");
pub const EV_INSTANCES_TRANSFERRED: Code = dcm("110104", "DICOM Instances Transferred");
pub const EV_EXPORT: Code = dcm("110106", "Export");
pub const EV_QUERY: Code = dcm("110112", "Query");
pub const EV_SECURITY_ALERT: Code = dcm("110113", "Security Alert");

// EventTypeCode: A.5.3.1 for Application Activity, CID 403 for Security Alert.
pub const ET_APPLICATION_START: Code = dcm("110120", "Application Start");
pub const ET_APPLICATION_STOP: Code = dcm("110121", "Application Stop");
pub const ET_NODE_AUTHENTICATION: Code = dcm("110126", "Node Authentication");
pub const ET_NETWORK_CONFIGURATION: Code = dcm("110128", "Network Configuration");
pub const ET_SECURITY_CONFIGURATION: Code = dcm("110129", "Security Configuration");
pub const ET_AUDIT_RECORDING_STOPPED: Code = dcm("110133", "Audit Recording Stopped");
pub const ET_AUDIT_RECORDING_STARTED: Code = dcm("110134", "Audit Recording Started");

// RoleIDCode (CID 402).
pub const ROLE_APPLICATION: Code = dcm("110150", "Application");
pub const ROLE_APPLICATION_LAUNCHER: Code = dcm("110151", "Application Launcher");
pub const ROLE_DESTINATION: Code = dcm("110152", "Destination Role ID");
pub const ROLE_SOURCE: Code = dcm("110153", "Source Role ID");
pub const ROLE_DESTINATION_MEDIA: Code = dcm("110154", "Destination Media");

// ParticipantObjectIDTypeCode: CID 404 and A.5.1.2.4.
pub const ID_STUDY_UID: Code = dcm("110180", "Study Instance UID");
pub const ID_SOP_CLASS_UID: Code = dcm("110181", "SOP Class UID");
pub const ID_NODE_ID: Code = dcm("110182", "Node ID");
pub const ID_PATIENT_NUMBER: Code = rfc3881("2", "Patient Number");
pub const ID_URI: Code = rfc3881("12", "URI");

// MediaType (CID 405).
pub const MEDIA_URI: Code = dcm("110037", "URI");

/// The transfer syntax a C-FIND identifier is recorded in
/// (ParticipantObjectQuery of a Query message): Explicit VR Little Endian.
pub const QUERY_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.1";

/// EventOutcomeIndicator (A.5.2). A success and a failure are never mixed in
/// one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    /// Part of the work failed (some instances of a transfer).
    MinorFailure,
    /// The work failed.
    SeriousFailure,
    #[expect(dead_code, reason = "no event of this application is that grave")]
    MajorFailure,
}

impl Outcome {
    pub fn code(self) -> u8 {
        match self {
            Self::Success => 0,
            Self::MinorFailure => 4,
            Self::SeriousFailure => 8,
            Self::MajorFailure => 12,
        }
    }
}

/// EventActionCode (A.5.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Create,
    Read,
    #[expect(dead_code, reason = "attribute editing events, plan-70 §5")]
    Update,
    #[expect(dead_code, reason = "delete events, plan-70 §5")]
    Delete,
    Execute,
}

impl Action {
    pub fn code(self) -> &'static str {
        match self {
            Self::Create => "C",
            Self::Read => "R",
            Self::Update => "U",
            Self::Delete => "D",
            Self::Execute => "E",
        }
    }
}

/// The Security Alert types this application reports (CID 403 subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    /// A TLS peer could not be authenticated, or rejected us.
    NodeAuthentication,
    /// A saved connection was added, changed or removed.
    NetworkConfiguration,
    /// The trusted-certificate list or the audit settings changed.
    SecurityConfiguration,
    AuditRecordingStarted,
    AuditRecordingStopped,
}

impl AlertKind {
    pub fn code(self) -> Code {
        match self {
            Self::NodeAuthentication => ET_NODE_AUTHENTICATION,
            Self::NetworkConfiguration => ET_NETWORK_CONFIGURATION,
            Self::SecurityConfiguration => ET_SECURITY_CONFIGURATION,
            Self::AuditRecordingStarted => ET_AUDIT_RECORDING_STARTED,
            Self::AuditRecordingStopped => ET_AUDIT_RECORDING_STOPPED,
        }
    }
}

/// What a Security Alert is about (A.5.3.11 "Alert Subject"): a network node,
/// or a resource named by URI (a configuration file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertSubject {
    /// `host:port` of a peer.
    Node(String),
    Uri(String),
}

impl AlertSubject {
    /// The configuration file `name` in the config directory, as a URI.
    pub fn config_file(name: &str) -> Self {
        Self::Uri(file_uri(&crate::config::config_dir().join(name)))
    }
}

/// `file:` URI of a local path, slashes forward. Not percent-encoded: the
/// value is an identifier for a human reading the audit record.
pub fn file_uri(path: &std::path::Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    if p.starts_with('/') {
        format!("file://{p}")
    } else {
        format!("file:///{p}")
    }
}

/// A remote node: its name for the trail (`AET@host:port`, or a base URL)
/// and the host it was reached at.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Peer {
    pub id: String,
    pub host: String,
}

impl Peer {
    /// A DIMSE peer from its connection address (`AET@host:port`, an
    /// optional `dimse://` / `dimses://` prefix).
    pub fn dimse(address: &str) -> Self {
        let id = address
            .strip_prefix("dimse://")
            .or_else(|| address.strip_prefix("dimses://"))
            .unwrap_or(address)
            .trim();
        let host_port = id.split_once('@').map_or(id, |(_, hp)| hp);
        Self {
            id: id.to_owned(),
            host: strip_port(host_port).to_owned(),
        }
    }

    /// An HTTP peer (DICOMweb, FHIR) from its base URL.
    pub fn http(base_url: &str) -> Self {
        let host = reqwest::Url::parse(base_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        Self {
            id: base_url.trim_end_matches('/').to_owned(),
            host,
        }
    }
}

/// `host` of `host:port`, `[v6]:port` or a bare host.
fn strip_port(host_port: &str) -> &str {
    if let Some(rest) = host_port.strip_prefix('[') {
        return rest.split_once(']').map_or(rest, |(h, _)| h);
    }
    match host_port.rsplit_once(':') {
        // A second colon means a bare IPv6 address, not a port.
        Some((host, _)) if !host.contains(':') => host,
        _ => host_port,
    }
}

/// A patient, as the instances name them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PatientRef {
    pub id: String,
    pub name: String,
}

/// A study and the instances of it the event covers, counted per SOP class
/// (A.5.3: one SOPClass element per class, with NumberOfInstances).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudyRef {
    pub uid: String,
    pub sop_classes: Vec<(String, usize)>,
}

/// What a Query message records (A.5.3.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryRecord {
    /// A C-FIND: the FIND SOP Class and the identifier, encoded in
    /// [`QUERY_TRANSFER_SYNTAX`].
    Dimse {
        sop_class: String,
        identifier: Vec<u8>,
    },
    /// A QIDO-RS or FHIR search: the request URL, query string included
    /// ("the query in the format of the protocol used").
    Http { url: String },
}

/// Which way instances went, seen from this application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Direction {
    /// Retrieved from the peer.
    Received,
    /// Stored to the peer.
    Sent,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AuditEvent {
    /// Application Activity (A.5.3.1): start or orderly stop. `note` goes to
    /// EventOutcomeDescription (the settings page's test message says so).
    ApplicationActivity { start: bool, note: Option<String> },
    /// Query (A.5.3.10): this application asked `peer`.
    Query {
        peer: Peer,
        query: QueryRecord,
        outcome: Outcome,
    },
    /// DICOM Instances Transferred (A.5.3.7): one patient's instances of
    /// one or more studies, to or from `peer`.
    InstancesTransferred {
        direction: Direction,
        peer: Peer,
        patient: PatientRef,
        studies: Vec<StudyRef>,
        outcome: Outcome,
    },
    /// Export (A.5.3.4): instances written outside any archive, to the
    /// local file or folder `destination` (a `file:` URI).
    Export {
        destination: String,
        patients: Vec<PatientRef>,
        studies: Vec<StudyRef>,
        /// The written copies were de-identified (plan-70 decision 8: the
        /// message still names the source patient).
        anonymized: bool,
        outcome: Outcome,
    },
    /// Security Alert (A.5.3.11).
    SecurityAlert {
        kind: AlertKind,
        /// Success = an informative alert; a failure grades its severity.
        outcome: Outcome,
        subject: AlertSubject,
        /// Free text, sent as the subject's "Alert Description".
        description: String,
    },
}

impl AuditEvent {
    pub fn security_alert(
        kind: AlertKind,
        outcome: Outcome,
        subject: AlertSubject,
        description: impl Into<String>,
    ) -> Self {
        Self::SecurityAlert {
            kind,
            outcome,
            subject,
            description: description.into(),
        }
    }

    pub fn event_id(&self) -> Code {
        match self {
            Self::ApplicationActivity { .. } => EV_APPLICATION_ACTIVITY,
            Self::Query { .. } => EV_QUERY,
            Self::InstancesTransferred { .. } => EV_INSTANCES_TRANSFERRED,
            Self::Export { .. } => EV_EXPORT,
            Self::SecurityAlert { .. } => EV_SECURITY_ALERT,
        }
    }

    /// EventTypeCode: required for Application Activity and Security Alert,
    /// optional and not used for the others.
    pub fn event_type(&self) -> Option<Code> {
        match self {
            Self::ApplicationActivity { start: true, .. } => Some(ET_APPLICATION_START),
            Self::ApplicationActivity { start: false, .. } => Some(ET_APPLICATION_STOP),
            Self::SecurityAlert { kind, .. } => Some(kind.code()),
            Self::Query { .. } | Self::InstancesTransferred { .. } | Self::Export { .. } => None,
        }
    }

    pub fn action(&self) -> Action {
        match self {
            // A.5.3.7 states the action from the receiver's view: C when it
            // did not hold copies. A retrieve below the instance cache only
            // happens for instances this application does not hold. A sender
            // does not know what the receiver holds: R.
            Self::InstancesTransferred {
                direction: Direction::Received,
                ..
            } => Action::Create,
            Self::InstancesTransferred {
                direction: Direction::Sent,
                ..
            } => Action::Read,
            // "Shall be: R" (A.5.3.4).
            Self::Export { .. } => Action::Read,
            // "Shall be: E" (A.5.3.1, A.5.3.10, A.5.3.11).
            Self::ApplicationActivity { .. } | Self::Query { .. } | Self::SecurityAlert { .. } => {
                Action::Execute
            }
        }
    }

    pub fn outcome(&self) -> Outcome {
        match self {
            Self::ApplicationActivity { .. } => Outcome::Success,
            Self::Query { outcome, .. }
            | Self::InstancesTransferred { outcome, .. }
            | Self::Export { outcome, .. }
            | Self::SecurityAlert { outcome, .. } => *outcome,
        }
    }

    /// One line for the diagnostic log; never patient data.
    pub fn summary(&self) -> String {
        let what = match self.event_type() {
            Some(t) => format!("{} / {}", self.event_id().meaning, t.meaning),
            None => self.event_id().meaning.to_owned(),
        };
        format!("{what} (outcome {})", self.outcome().code())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_are_named_by_address_and_located_by_host() {
        let p = Peer::dimse("dimses://PACS@pacs.example:2762");
        assert_eq!(p.id, "PACS@pacs.example:2762");
        assert_eq!(p.host, "pacs.example");
        assert_eq!(Peer::dimse("PACS@[fe80::1]:104").host, "fe80::1");
        assert_eq!(Peer::dimse("PACS@10.1.2.3").host, "10.1.2.3");
        let h = Peer::http("https://pacs.example:8443/dicomweb/");
        assert_eq!(h.id, "https://pacs.example:8443/dicomweb");
        assert_eq!(h.host, "pacs.example");
    }
}
