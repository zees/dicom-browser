//! DICOM PS3.15 A.5 audit message XML (plan-70 §1 `xml.rs`).
//!
//! Hand-written: the schema is small and fixed. Element order follows the
//! schema's sequences (A.5.1.1). A.5.2: "Audit Messages shall not contain
//! empty elements and shall not contain attributes with a value of the empty
//! string" — the writer drops empty attributes and optional empty elements.

use base64::Engine as _;
use chrono::{DateTime, SecondsFormat, Utc};

use super::event::{
    AlertSubject, AuditEvent, Code, ID_NODE_ID, ID_URI, ROLE_APPLICATION, ROLE_APPLICATION_LAUNCHER,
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
    w.code("EventTypeCode", event.event_type());
    if let AuditEvent::ApplicationActivity {
        note: Some(note), ..
    } = event
    {
        w.text_element("EventOutcomeDescription", note);
    }
    w.close("EventIdentification");

    // The application, and the person running it. Application Activity
    // gives them roles (A.5.3.1); a Security Alert lists them as the
    // reporting process and person (A.5.3.11), which have no role code.
    let (app_role, user_role) = match event {
        AuditEvent::ApplicationActivity { .. } => {
            (Some(ROLE_APPLICATION), Some(ROLE_APPLICATION_LAUNCHER))
        }
        AuditEvent::SecurityAlert { .. } => (None, None),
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
        w.open(
            "ParticipantObjectIdentification",
            &[
                ("ParticipantObjectID", id),
                ("ParticipantObjectTypeCode", "2"),
                ("ParticipantObjectTypeCodeRole", "13"),
            ],
        );
        w.code("ParticipantObjectIDTypeCode", id_type);
        // The schema types ValuePair/@value as base64Binary.
        if !description.is_empty() {
            let value = base64::engine::general_purpose::STANDARD.encode(description);
            w.empty(
                "ParticipantObjectDetail",
                &[("type", "Alert Description"), ("value", &value)],
            );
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
            "certificate expired \u{1}— \"x\" & 'y'",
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
            "certificate expired \u{1}— \"x\" & 'y'",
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
        c.user = "Müller^Hans <\"&'>\t\n\u{7}\u{FFFF}李".to_owned();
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
        assert_eq!(user.attribute("UserID"), Some("Müller^Hans <\"&'>\t\n李"));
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

    #[test]
    fn empty_note_writes_no_element() {
        let event = AuditEvent::ApplicationActivity {
            start: true,
            note: Some("  ".to_owned()),
        };
        assert!(!to_xml(&event, &ctx(), at()).contains("EventOutcomeDescription"));
    }
}
