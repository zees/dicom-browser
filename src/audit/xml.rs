//! DICOM PS3.15 A.5 audit message XML (plan-70 Â§1 `xml.rs`).
//!
//! Hand-written: the schema is small and fixed. Element order follows the
//! schema's sequences (A.5.1.1). A.5.2: "Audit Messages shall not contain
//! empty elements and shall not contain attributes with a value of the empty
//! string" â€” the writer drops empty attributes and optional empty elements.

use base64::Engine as _;
use chrono::{DateTime, SecondsFormat, Utc};

use super::event::{
    AlertSubject, AuditEvent, Code, Direction, ID_NODE_ID, ID_PATIENT_NUMBER, ID_SOP_CLASS_UID,
    ID_STUDY_UID, ID_URI, MEDIA_URI, PatientRef, Peer, QUERY_TRANSFER_SYNTAX, QueryRecord,
    ROLE_APPLICATION, ROLE_APPLICATION_LAUNCHER, ROLE_DESTINATION, ROLE_DESTINATION_MEDIA,
    ROLE_SOURCE, StudyRef,
};

/// The local application's name: ActiveParticipant UserID and syslog
/// APP-NAME.
pub const APP_NAME: &str = "dicom_browser";

/// Who and where: the parts of a message that do not depend on the event.
#[derive(Debug, Clone)]
pub struct Context {
    /// AuditSourceIdentification/@AuditSourceID.
    pub source_id: String,
    /// AuditSourceIdentification/@AuditEnterpriseSiteID.
    pub site_id: Option<String>,
    /// The OS account: the person behind every action (plan-70 decision 9).
    pub user: String,
    /// This machine's name.
    pub host: String,
    pub pid: u32,
}

/// The message for `event`, which happened at `at`.
pub fn to_xml(event: &AuditEvent, ctx: &Context, at: DateTime<Utc>) -> String {
    let mut w = Writer::default();
    w.raw(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    w.open("AuditMessage", &[]);

    let outcome = event.outcome().code().to_string();
    w.open(
        "EventIdentification",
        &[
            ("EventActionCode", event.action().code()),
            ("EventDateTime", &timestamp(at)),
            ("EventOutcomeIndicator", &outcome),
        ],
    );
    w.code("EventID", event.event_id());
    if let Some(event_type) = event.event_type() {
        w.code("EventTypeCode", event_type);
    }
    if let AuditEvent::ApplicationActivity {
        note: Some(note), ..
    } = event
    {
        w.text_element("EventOutcomeDescription", note);
    }
    w.close("EventIdentification");

    // The application, and the person running it. Application Activity
    // gives them roles (A.5.3.1); a Security Alert lists them as the
    // reporting process and person (A.5.3.11), which have no role code. In
    // the data events the application is the source or destination process
    // and the person is the requestor, without a role.
    let (app_role, user_role) = match event {
        AuditEvent::ApplicationActivity { .. } => {
            (Some(ROLE_APPLICATION), Some(ROLE_APPLICATION_LAUNCHER))
        }
        AuditEvent::SecurityAlert { .. } => (None, None),
        AuditEvent::InstancesTransferred {
            direction: Direction::Received,
            ..
        } => (Some(ROLE_DESTINATION), None),
        AuditEvent::Query { .. }
        | AuditEvent::Export { .. }
        | AuditEvent::InstancesTransferred { .. } => (Some(ROLE_SOURCE), None),
    };
    let pid = ctx.pid.to_string();
    w.participant(
        &[
            ("UserID", APP_NAME),
            ("AlternativeUserID", &pid),
            ("UserIsRequestor", "false"),
            ("NetworkAccessPointID", &ctx.host),
            // 1 = machine name (A.5.1.1 NetworkAccessPointTypeCode).
            ("NetworkAccessPointTypeCode", "1"),
        ],
        app_role,
    );
    w.participant(
        &[("UserID", &ctx.user), ("UserIsRequestor", "true")],
        user_role,
    );
    match event {
        // A.5.3.10: the responding process.
        AuditEvent::Query { peer, .. } => w.peer(peer, ROLE_DESTINATION),
        // A.5.3.7: the other end of the transfer.
        AuditEvent::InstancesTransferred {
            direction, peer, ..
        } => w.peer(
            peer,
            match direction {
                Direction::Received => ROLE_SOURCE,
                Direction::Sent => ROLE_DESTINATION,
            },
        ),
        // A.5.3.4: the media written to. A local file or folder is named by
        // its `file:` URI; no network access point, so MediaType is required.
        AuditEvent::Export { destination, .. } => {
            w.open(
                "ActiveParticipant",
                &[("UserID", destination), ("UserIsRequestor", "false")],
            );
            w.code("RoleIDCode", ROLE_DESTINATION_MEDIA);
            w.open("MediaIdentifier", &[]);
            w.code("MediaType", MEDIA_URI);
            w.close("MediaIdentifier");
            w.close("ActiveParticipant");
        }
        AuditEvent::ApplicationActivity { .. } | AuditEvent::SecurityAlert { .. } => {}
    }

    w.open(
        "AuditSourceIdentification",
        &[
            (
                "AuditEnterpriseSiteID",
                ctx.site_id.as_deref().unwrap_or(""),
            ),
            ("AuditSourceID", &ctx.source_id),
        ],
    );
    // A.5.1.2.1: 1 = End-user interface. A desktop viewer, not a server tier.
    w.empty(
        "AuditSourceTypeCode",
        &[("csd-code", "1"), ("originalText", "End-user interface")],
    );
    w.close("AuditSourceIdentification");

    match event {
        AuditEvent::Query { query, .. } => w.query(query),
        AuditEvent::InstancesTransferred {
            patient, studies, ..
        } => {
            for study in studies {
                w.study(study, false);
            }
            w.patient(patient);
        }
        AuditEvent::Export {
            patients,
            studies,
            anonymized,
            ..
        } => {
            for study in studies {
                w.study(study, *anonymized);
            }
            for patient in patients {
                w.patient(patient);
            }
        }
        AuditEvent::ApplicationActivity { .. } | AuditEvent::SecurityAlert { .. } => {}
    }

    if let AuditEvent::SecurityAlert {
        subject,
        description,
        ..
    } = event
    {
        let (id, id_type) = match subject {
            AlertSubject::Node(id) => (id, ID_NODE_ID),
            AlertSubject::Uri(id) => (id, ID_URI),
        };
        // A.5.3.11: 2 = System Object; role 13 = Security Resource.
        w.object_start(id, "2", "13", id_type);
        if !description.is_empty() {
            w.detail("Alert Description", description.as_bytes());
        }
        w.close("ParticipantObjectIdentification");
    }

    w.close("AuditMessage");
    w.out
}

/// `xsd:dateTime` in UTC with millisecond precision and the `Z` suffix
/// (A.5.2.5: the time zone shall be included).
pub fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Default)]
struct Writer {
    out: String,
}

impl Writer {
    fn raw(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn start(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.out.push('<');
        self.out.push_str(name);
        for (key, value) in attrs {
            if value.is_empty() {
                continue;
            }
            self.out.push(' ');
            self.out.push_str(key);
            self.out.push_str("=\"");
            escape_into(&mut self.out, value, true);
            self.out.push('"');
        }
    }

    fn open(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.start(name, attrs);
        self.out.push('>');
    }

    fn empty(&mut self, name: &str, attrs: &[(&str, &str)]) {
        self.start(name, attrs);
        self.out.push_str("/>");
    }

    fn close(&mut self, name: &str) {
        self.out.push_str("</");
        self.out.push_str(name);
        self.out.push('>');
    }

    fn text_element(&mut self, name: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        self.open(name, &[]);
        escape_into(&mut self.out, text, false);
        self.close(name);
    }

    fn code(&mut self, name: &str, code: Code) {
        self.empty(
            name,
            &[
                ("csd-code", code.code),
                ("codeSystemName", code.system),
                ("originalText", code.meaning),
            ],
        );
    }

    fn participant(&mut self, attrs: &[(&str, &str)], role: Option<Code>) {
        match role {
            Some(role) => {
                self.open("ActiveParticipant", attrs);
                self.code("RoleIDCode", role);
                self.close("ActiveParticipant");
            }
            None => self.empty("ActiveParticipant", attrs),
        }
    }

    /// A remote process, at the host it was reached on.
    fn peer(&mut self, peer: &Peer, role: Code) {
        self.participant(
            &[
                ("UserID", &peer.id),
                ("UserIsRequestor", "false"),
                ("NetworkAccessPointID", &peer.host),
                (
                    "NetworkAccessPointTypeCode",
                    if peer.host.is_empty() {
                        ""
                    } else {
                        access_point_type(&peer.host)
                    },
                ),
            ],
            Some(role),
        );
    }

    /// A.5.3.10: the SOP Class queried and the query; or, for an HTTP
    /// query, its URL ("the query in the format of the protocol used",
    /// Note 2: non-DICOM queries may be recorded).
    fn query(&mut self, query: &QueryRecord) {
        let (id, id_type, payload, transfer_syntax) = match query {
            QueryRecord::Dimse {
                sop_class,
                identifier,
            } => (
                sop_class.as_str(),
                ID_SOP_CLASS_UID,
                identifier.as_slice(),
                Some(QUERY_TRANSFER_SYNTAX),
            ),
            QueryRecord::Http { url } => (url_without_query(url), ID_URI, url.as_bytes(), None),
        };
        self.object_start(id, "2", "3", id_type);
        self.text_element("ParticipantObjectQuery", &b64(payload));
        if let Some(ts) = transfer_syntax {
            self.detail("TransferSyntax", ts.as_bytes());
        }
        self.close("ParticipantObjectIdentification");
    }

    /// A study: System Object (2), role Report (3), by Study Instance UID,
    /// with its instance count per SOP class. The schema needs a name or a
    /// query; the trail knows neither for a transfer, so the name repeats the
    /// UID rather than leaving the element out.
    fn study(&mut self, study: &StudyRef, anonymized: bool) {
        self.object_start(&study.uid, "2", "3", ID_STUDY_UID);
        self.text_element("ParticipantObjectName", &study.uid);
        if !study.sop_classes.is_empty() || anonymized {
            self.open("ParticipantObjectDescription", &[]);
            for (uid, count) in &study.sop_classes {
                self.empty(
                    "SOPClass",
                    &[("UID", uid), ("NumberOfInstances", &count.to_string())],
                );
            }
            if anonymized {
                self.open("Anonymized", &[]);
                self.raw("true");
                self.close("Anonymized");
            }
            self.close("ParticipantObjectDescription");
        }
        self.close("ParticipantObjectIdentification");
    }

    /// A patient: Person (1), role Patient (1), by Patient Number. Both the
    /// ID and the name are required; a missing one is written as
    /// [`UNKNOWN`] rather than as an empty attribute or element.
    fn patient(&mut self, patient: &PatientRef) {
        let or_unknown = |s: &str| {
            let s = s.trim();
            if s.is_empty() {
                UNKNOWN.to_owned()
            } else {
                s.to_owned()
            }
        };
        self.object_start(&or_unknown(&patient.id), "1", "1", ID_PATIENT_NUMBER);
        self.text_element("ParticipantObjectName", &or_unknown(&patient.name));
        self.close("ParticipantObjectIdentification");
    }

    fn object_start(&mut self, id: &str, type_code: &str, role: &str, id_type: Code) {
        self.open(
            "ParticipantObjectIdentification",
            &[
                ("ParticipantObjectID", id),
                ("ParticipantObjectTypeCode", type_code),
                ("ParticipantObjectTypeCodeRole", role),
            ],
        );
        self.code("ParticipantObjectIDTypeCode", id_type);
    }

    /// ValuePair: the schema types `value` as base64Binary.
    fn detail(&mut self, kind: &str, value: &[u8]) {
        self.empty(
            "ParticipantObjectDetail",
            &[("type", kind), ("value", &b64(value))],
        );
    }
}

/// Stands in for a patient ID or name the instances did not carry.
const UNKNOWN: &str = "UNKNOWN";

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A.5.1.1 NetworkAccessPointTypeCode: 2 for an IP address, 1 for a machine
/// name.
fn access_point_type(host: &str) -> &'static str {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<std::net::IpAddr>().is_ok() {
        "2"
    } else {
        "1"
    }
}

/// The URL up to its query string: the query object's ID. The whole URL is
/// its ParticipantObjectQuery.
fn url_without_query(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

/// The one escaping function. Characters XML 1.0 does not allow at all
/// (C0 controls other than tab, LF, CR; U+FFFE, U+FFFF) are dropped: a
/// patient name with a stray control byte must not make the message
/// unparsable. In attributes, tab, LF and CR are written as character
/// references so attribute-value normalisation does not turn them into
/// spaces.
fn escape_into(out: &mut String, s: &str, attribute: bool) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\'' if attribute => out.push_str("&apos;"),
            '\t' if attribute => out.push_str("&#9;"),
            '\n' if attribute => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' | '\n' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::event::{AlertKind, Outcome};
    use super::*;
    use chrono::TimeZone;

    fn ctx() -> Context {
        Context {
            source_id: "WS-01".to_owned(),
            site_id: Some("Clinic & Co".to_owned()),
            user: r"DOMAIN\alice".to_owned(),
            host: "ws-01.example".to_owned(),
            pid: 4242,
        }
    }

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 16, 9, 30, 5).unwrap() + chrono::Duration::milliseconds(7)
    }

    fn parse(xml: &str) -> roxmltree::Document<'_> {
        roxmltree::Document::parse(xml).unwrap_or_else(|e| panic!("{e}\n{xml}"))
    }

    /// Child element names in document order.
    fn children<'a>(node: roxmltree::Node<'a, 'a>) -> Vec<&'a str> {
        node.children()
            .filter(|n| n.is_element())
            .map(|n| n.tag_name().name())
            .collect()
    }

    #[test]
    fn application_start_golden() {
        let event = AuditEvent::ApplicationActivity {
            start: true,
            note: None,
        };
        let xml = to_xml(&event, &ctx(), at());
        assert_eq!(
            xml,
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><AuditMessage>"#,
                r#"<EventIdentification EventActionCode="E" EventDateTime="2026-12-16T09:30:05.007Z" EventOutcomeIndicator="0">"#,
                r#"<EventID csd-code="110100" codeSystemName="DCM" originalText="Application Activity"/>"#,
                r#"<EventTypeCode csd-code="110120" codeSystemName="DCM" originalText="Application Start"/>"#,
                r#"</EventIdentification>"#,
                r#"<ActiveParticipant UserID="dicom_browser" AlternativeUserID="4242" UserIsRequestor="false" NetworkAccessPointID="ws-01.example" NetworkAccessPointTypeCode="1">"#,
                r#"<RoleIDCode csd-code="110150" codeSystemName="DCM" originalText="Application"/></ActiveParticipant>"#,
                r#"<ActiveParticipant UserID="DOMAIN\alice" UserIsRequestor="true">"#,
                r#"<RoleIDCode csd-code="110151" codeSystemName="DCM" originalText="Application Launcher"/></ActiveParticipant>"#,
                r#"<AuditSourceIdentification AuditEnterpriseSiteID="Clinic &amp; Co" AuditSourceID="WS-01">"#,
                r#"<AuditSourceTypeCode csd-code="1" originalText="End-user interface"/>"#,
                r#"</AuditSourceIdentification></AuditMessage>"#,
            )
        );
        parse(&xml);
    }

    #[test]
    fn application_stop_with_note() {
        let event = AuditEvent::ApplicationActivity {
            start: false,
            note: Some("Test <from> settings".to_owned()),
        };
        let xml = to_xml(&event, &ctx(), at());
        let doc = parse(&xml);
        let ev = doc
            .descendants()
            .find(|n| n.has_tag_name("EventTypeCode"))
            .unwrap();
        assert_eq!(ev.attribute("csd-code"), Some("110121"));
        let note = doc
            .descendants()
            .find(|n| n.has_tag_name("EventOutcomeDescription"))
            .unwrap();
        assert_eq!(note.text(), Some("Test <from> settings"));
    }

    #[test]
    fn security_alert_structure_and_description() {
        let event = AuditEvent::security_alert(
            AlertKind::NodeAuthentication,
            Outcome::SeriousFailure,
            AlertSubject::Node("pacs.example:2762".to_owned()),
            "certificate expired \u{1}â€” \"x\" & 'y'",
        );
        let xml = to_xml(&event, &ctx(), at());
        let doc = parse(&xml);
        let root = doc.root_element();
        assert_eq!(
            children(root),
            [
                "EventIdentification",
                "ActiveParticipant",
                "ActiveParticipant",
                "AuditSourceIdentification",
                "ParticipantObjectIdentification"
            ]
        );
        let ev = root.first_element_child().unwrap();
        assert_eq!(ev.attribute("EventOutcomeIndicator"), Some("8"));
        assert_eq!(children(ev), ["EventID", "EventTypeCode"]);
        assert_eq!(
            ev.children()
                .find(|n| n.has_tag_name("EventTypeCode"))
                .and_then(|n| n.attribute("csd-code")),
            Some("110126")
        );
        // Alert participants carry no role code.
        assert!(!xml.contains("RoleIDCode"));
        let obj = root.last_element_child().unwrap();
        assert_eq!(
            obj.attribute("ParticipantObjectID"),
            Some("pacs.example:2762")
        );
        assert_eq!(obj.attribute("ParticipantObjectTypeCode"), Some("2"));
        assert_eq!(
            children(obj),
            ["ParticipantObjectIDTypeCode", "ParticipantObjectDetail"]
        );
        let detail = obj.last_element_child().unwrap();
        assert_eq!(detail.attribute("type"), Some("Alert Description"));
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(detail.attribute("value").unwrap())
            .unwrap();
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            "certificate expired \u{1}â€” \"x\" & 'y'",
            "the description is carried intact, base64 needs no escaping"
        );
    }

    #[test]
    fn uri_subject_uses_the_rfc3881_type_code() {
        let event = AuditEvent::security_alert(
            AlertKind::SecurityConfiguration,
            Outcome::Success,
            AlertSubject::Uri("file:///C:/cfg/trusted_certs.pem".to_owned()),
            "1 certificate pinned",
        );
        let xml = to_xml(&event, &ctx(), at());
        assert!(xml.contains(
            r#"<ParticipantObjectIDTypeCode csd-code="12" codeSystemName="RFC-3881" originalText="URI"/>"#
        ));
        parse(&xml);
    }

    #[test]
    fn escaping_round_trips_and_drops_invalid_characters() {
        let mut c = ctx();
        c.user = "MÃ¼ller^Hans <\"&'>\t\n\u{7}\u{FFFF}æŽ".to_owned();
        c.site_id = None;
        let event = AuditEvent::ApplicationActivity {
            start: true,
            note: Some("a\u{0}b & <c>".to_owned()),
        };
        let xml = to_xml(&event, &c, at());
        let doc = parse(&xml);
        let user = doc
            .descendants()
            .find(|n| n.attribute("UserIsRequestor") == Some("true"))
            .unwrap();
        assert_eq!(user.attribute("UserID"), Some("MÃ¼ller^Hans <\"&'>\t\næŽ"));
        let note = doc
            .descendants()
            .find(|n| n.has_tag_name("EventOutcomeDescription"))
            .unwrap();
        assert_eq!(note.text(), Some("ab & <c>"));
        assert!(
            !xml.contains("AuditEnterpriseSiteID"),
            "no empty-string attributes"
        );
    }

    fn peer() -> Peer {
        Peer {
            id: "PACS@10.0.0.5:11112".to_owned(),
            host: "10.0.0.5".to_owned(),
        }
    }

    /// `(UserID, UserIsRequestor, role code)` of every ActiveParticipant.
    fn participants(doc: &roxmltree::Document<'_>) -> Vec<(String, String, Option<String>)> {
        doc.root_element()
            .children()
            .filter(|n| n.has_tag_name("ActiveParticipant"))
            .map(|n| {
                (
                    n.attribute("UserID").unwrap().to_owned(),
                    n.attribute("UserIsRequestor").unwrap().to_owned(),
                    n.children()
                        .find(|c| c.has_tag_name("RoleIDCode"))
                        .and_then(|c| c.attribute("csd-code"))
                        .map(str::to_owned),
                )
            })
            .collect()
    }

    fn objects<'a>(doc: &'a roxmltree::Document<'a>) -> Vec<roxmltree::Node<'a, 'a>> {
        doc.root_element()
            .children()
            .filter(|n| n.has_tag_name("ParticipantObjectIdentification"))
            .collect()
    }

    fn child<'a>(node: roxmltree::Node<'a, 'a>, name: &str) -> roxmltree::Node<'a, 'a> {
        node.children()
            .find(|c| c.has_tag_name(name))
            .unwrap_or_else(|| panic!("no <{name}>"))
    }

    fn unb64(s: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(s).unwrap()
    }

    #[test]
    fn dimse_query() {
        let event = AuditEvent::Query {
            peer: peer(),
            query: QueryRecord::Dimse {
                sop_class: "1.2.840.10008.5.1.4.1.2.2.1".to_owned(),
                identifier: vec![8, 0, 0x52, 0, 2, 0, 0, 0],
            },
            outcome: Outcome::Success,
        };
        let xml = to_xml(&event, &ctx(), at());
        let doc = parse(&xml);
        let ev = doc.root_element().first_element_child().unwrap();
        assert_eq!(ev.attribute("EventActionCode"), Some("E"));
        assert_eq!(child(ev, "EventID").attribute("csd-code"), Some("110112"));
        assert_eq!(children(ev), ["EventID"], "no EventTypeCode");
        assert_eq!(
            participants(&doc),
            [
                (
                    "dicom_browser".into(),
                    "false".into(),
                    Some("110153".into())
                ),
                (r"DOMAIN\alice".into(), "true".into(), None),
                (
                    "PACS@10.0.0.5:11112".into(),
                    "false".into(),
                    Some("110152".into())
                ),
            ]
        );
        let peer = doc
            .descendants()
            .find(|n| n.attribute("UserID") == Some("PACS@10.0.0.5:11112"))
            .unwrap();
        assert_eq!(peer.attribute("NetworkAccessPointTypeCode"), Some("2"));
        let [query] = objects(&doc)[..] else {
            panic!("one object")
        };
        assert_eq!(
            query.attribute("ParticipantObjectID"),
            Some("1.2.840.10008.5.1.4.1.2.2.1")
        );
        assert_eq!(query.attribute("ParticipantObjectTypeCode"), Some("2"));
        assert_eq!(query.attribute("ParticipantObjectTypeCodeRole"), Some("3"));
        assert_eq!(
            children(query),
            [
                "ParticipantObjectIDTypeCode",
                "ParticipantObjectQuery",
                "ParticipantObjectDetail"
            ]
        );
        assert_eq!(
            child(query, "ParticipantObjectIDTypeCode").attribute("csd-code"),
            Some("110181")
        );
        assert_eq!(
            unb64(child(query, "ParticipantObjectQuery").text().unwrap()),
            [8, 0, 0x52, 0, 2, 0, 0, 0]
        );
        let ts = child(query, "ParticipantObjectDetail");
        assert_eq!(ts.attribute("type"), Some("TransferSyntax"));
        assert_eq!(
            unb64(ts.attribute("value").unwrap()),
            b"1.2.840.10008.1.2.1"
        );
    }

    #[test]
    fn http_query_is_recorded_by_url() {
        let url = "https://pacs.example/dicomweb/studies?PatientID=12%2634&limit=10";
        let event = AuditEvent::Query {
            peer: Peer {
                id: "https://pacs.example/dicomweb".to_owned(),
                host: "pacs.example".to_owned(),
            },
            query: QueryRecord::Http {
                url: url.to_owned(),
            },
            outcome: Outcome::SeriousFailure,
        };
        let xml = to_xml(&event, &ctx(), at());
        let doc = parse(&xml);
        assert!(xml.contains(r#"NetworkAccessPointTypeCode="1""#));
        let [query] = objects(&doc)[..] else {
            panic!("one object")
        };
        assert_eq!(
            query.attribute("ParticipantObjectID"),
            Some("https://pacs.example/dicomweb/studies")
        );
        assert_eq!(
            child(query, "ParticipantObjectIDTypeCode").attribute("csd-code"),
            Some("12")
        );
        assert_eq!(
            unb64(child(query, "ParticipantObjectQuery").text().unwrap()),
            url.as_bytes()
        );
        assert_eq!(
            children(query),
            ["ParticipantObjectIDTypeCode", "ParticipantObjectQuery"],
            "a transfer syntax only for a DICOM data set"
        );
    }

    fn ct_study() -> StudyRef {
        StudyRef {
            uid: "1.2.3.4".to_owned(),
            sop_classes: vec![
                ("1.2.840.10008.5.1.4.1.1.2".to_owned(), 120),
                ("1.2.840.10008.5.1.4.1.1.481.3".to_owned(), 1),
            ],
        }
    }

    #[test]
    fn instances_received_and_sent() {
        let patient = PatientRef {
            id: "P-7".to_owned(),
            name: "MÃ¼ller^Anna".to_owned(),
        };
        let received = AuditEvent::InstancesTransferred {
            direction: Direction::Received,
            peer: peer(),
            patient: patient.clone(),
            studies: vec![ct_study()],
            outcome: Outcome::Success,
        };
        let xml = to_xml(&received, &ctx(), at());
        let doc = parse(&xml);
        let ev = doc.root_element().first_element_child().unwrap();
        assert_eq!(ev.attribute("EventActionCode"), Some("C"));
        assert_eq!(child(ev, "EventID").attribute("csd-code"), Some("110104"));
        let roles: Vec<_> = participants(&doc).into_iter().map(|p| p.2).collect();
        assert_eq!(roles, [Some("110152".into()), None, Some("110153".into())]);

        let [study, patient_obj] = objects(&doc)[..] else {
            panic!("a study and a patient")
        };
        assert_eq!(study.attribute("ParticipantObjectID"), Some("1.2.3.4"));
        assert_eq!(
            children(study),
            [
                "ParticipantObjectIDTypeCode",
                "ParticipantObjectName",
                "ParticipantObjectDescription"
            ]
        );
        let classes: Vec<_> = child(study, "ParticipantObjectDescription")
            .children()
            .filter(|n| n.has_tag_name("SOPClass"))
            .map(|n| {
                (
                    n.attribute("UID").unwrap(),
                    n.attribute("NumberOfInstances").unwrap(),
                )
            })
            .collect();
        assert_eq!(
            classes,
            [
                ("1.2.840.10008.5.1.4.1.1.2", "120"),
                ("1.2.840.10008.5.1.4.1.1.481.3", "1")
            ]
        );
        assert_eq!(patient_obj.attribute("ParticipantObjectID"), Some("P-7"));
        assert_eq!(
            patient_obj.attribute("ParticipantObjectTypeCode"),
            Some("1")
        );
        assert_eq!(
            patient_obj.attribute("ParticipantObjectTypeCodeRole"),
            Some("1")
        );
        assert_eq!(
            child(patient_obj, "ParticipantObjectName").text(),
            Some("MÃ¼ller^Anna")
        );

        let sent = AuditEvent::InstancesTransferred {
            direction: Direction::Sent,
            peer: peer(),
            patient,
            studies: vec![ct_study()],
            outcome: Outcome::MinorFailure,
        };
        let xml = to_xml(&sent, &ctx(), at());
        let doc = parse(&xml);
        let ev = doc.root_element().first_element_child().unwrap();
        assert_eq!(ev.attribute("EventActionCode"), Some("R"));
        assert_eq!(ev.attribute("EventOutcomeIndicator"), Some("4"));
        let roles: Vec<_> = participants(&doc).into_iter().map(|p| p.2).collect();
        assert_eq!(roles, [Some("110153".into()), None, Some("110152".into())]);
    }

    #[test]
    fn export_names_the_media_and_marks_de_identification() {
        let event = AuditEvent::Export {
            destination: "file:///D:/export/case 1".to_owned(),
            patients: vec![PatientRef::default()],
            studies: vec![ct_study()],
            anonymized: true,
            outcome: Outcome::Success,
        };
        let xml = to_xml(&event, &ctx(), at());
        let doc = parse(&xml);
        let ev = doc.root_element().first_element_child().unwrap();
        assert_eq!(ev.attribute("EventActionCode"), Some("R"));
        assert_eq!(child(ev, "EventID").attribute("csd-code"), Some("110106"));
        let media = doc
            .root_element()
            .children()
            .find(|n| n.attribute("UserID") == Some("file:///D:/export/case 1"))
            .unwrap();
        assert_eq!(media.attribute("UserIsRequestor"), Some("false"));
        assert_eq!(children(media), ["RoleIDCode", "MediaIdentifier"]);
        assert_eq!(
            child(media, "RoleIDCode").attribute("csd-code"),
            Some("110154")
        );
        assert_eq!(
            child(child(media, "MediaIdentifier"), "MediaType").attribute("csd-code"),
            Some("110037")
        );
        let [study, patient] = objects(&doc)[..] else {
            panic!("a study and a patient")
        };
        let description = child(study, "ParticipantObjectDescription");
        assert_eq!(
            children(description),
            ["SOPClass", "SOPClass", "Anonymized"]
        );
        assert_eq!(child(description, "Anonymized").text(), Some("true"));
        // No empty attribute or element for an unknown patient.
        assert_eq!(patient.attribute("ParticipantObjectID"), Some("UNKNOWN"));
        assert_eq!(
            child(patient, "ParticipantObjectName").text(),
            Some("UNKNOWN")
        );
    }

    #[test]
    fn empty_note_writes_no_element() {
        let event = AuditEvent::ApplicationActivity {
            start: true,
            note: Some("  ".to_owned()),
        };
        assert!(!to_xml(&event, &ctx(), at()).contains("EventOutcomeDescription"));
    }
}
