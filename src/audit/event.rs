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

// ParticipantObjectIDTypeCode: CID 404 and A.5.1.2.4.
pub const ID_NODE_ID: Code = dcm("110182", "Node ID");
pub const ID_URI: Code = rfc3881("12", "URI");

/// EventOutcomeIndicator (A.5.2). A success and a failure are never mixed in
/// one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Success,
    #[expect(dead_code, reason = "transfer events, plan-70 step 3")]
    MinorFailure,
    SeriousFailure,
    #[expect(dead_code, reason = "transfer events, plan-70 step 3")]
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
#[expect(
    dead_code,
    reason = "C/R/U/D are for transfer, export and delete events, plan-70 step 3"
)]
pub enum Action {
    Create,
    Read,
    Update,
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

#[derive(Debug, Clone, PartialEq)]
pub enum AuditEvent {
    /// Application Activity (A.5.3.1): start or orderly stop. `note` goes to
    /// EventOutcomeDescription (the settings page's test message says so).
    ApplicationActivity { start: bool, note: Option<String> },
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
            Self::SecurityAlert { .. } => EV_SECURITY_ALERT,
        }
    }

    pub fn event_type(&self) -> Code {
        match self {
            Self::ApplicationActivity { start: true, .. } => ET_APPLICATION_START,
            Self::ApplicationActivity { start: false, .. } => ET_APPLICATION_STOP,
            Self::SecurityAlert { kind, .. } => kind.code(),
        }
    }

    pub fn action(&self) -> Action {
        // "Shall be: E Execute" for both (A.5.3.1, A.5.3.11).
        Action::Execute
    }

    pub fn outcome(&self) -> Outcome {
        match self {
            Self::ApplicationActivity { .. } => Outcome::Success,
            Self::SecurityAlert { outcome, .. } => *outcome,
        }
    }

    /// One line for the diagnostic log; never patient data.
    pub fn summary(&self) -> String {
        format!(
            "{} / {} (outcome {})",
            self.event_id().meaning,
            self.event_type().meaning,
            self.outcome().code()
        )
    }
}
