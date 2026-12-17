# IHE Integration Statement — DICOM Browser

| | |
|---|---|
| Product | DICOM Browser (desktop DICOM query/retrieve browser and RT viewer) |
| Version | 26.12.1 |
| Vendor | *to be completed by the publisher* |
| Date | 2026-12-17 |
| Reference | IHE IT Infrastructure Technical Framework, Volume 1, revision 20.0, chapter 9 (ATNA) |

This statement covers the product's behaviour with **ATNA mode** switched on
(Settings → ATNA / Audit; `[atna] enabled = true`, see the DICOM Conformance
Statement, 6.6). With ATNA mode off, the product makes no ATNA claim.

## 1 Profiles, actors and options

| Integration profile | Actor | Options |
|---|---|---|
| Audit Trail and Node Authentication (ATNA) | Secure Application | STX: TLS 1.2 Floor using BCP195; ATX: TLS Syslog; ATX: UDP Syslog |

The product is claimed as a **Secure Application**, not a Secure Node: it
controls the security of its own network actors and files, not of the
workstation's operating system.

Not claimed: Radiology Audit Trail, FQDN Validation of Server Certificate,
STX: No Secure Transport, STX: S/MIME, STX: WS-Security, and the RESTful ATNA
(FHIR AuditEvent) supplement.

## 2 Authenticate Node [ITI-19]

In ATNA mode every network connection that can carry patient data must be
mutual TLS. A connection that does not qualify is refused before anything is
sent; the message names the setting that causes it
("Refused by ATNA mode (Settings → ATNA / Audit): …").

| Connection | Required in ATNA mode |
|---|---|
| DIMSE (C-ECHO, C-FIND, C-GET, C-STORE) | DICOM TLS (`use_tls` or a `dimses://` address) and a client certificate |
| DICOMweb (QIDO-RS, WADO-RS, STOW-RS), FHIR | An `https://` URL and a client certificate; every HTTP client is built HTTPS-only, so a redirect to plain HTTP is not followed |
| C-MOVE retrieval (inbound C-STORE to the transient C-MOVE SCP) | DICOM TLS with a client certificate from the archive. Plain associations are refused. The SCP presents the connection's own certificate as its server certificate, so that certificate must also be valid for server authentication |
| FHIR rest-hook listener | Not opened: it cannot authenticate the FHIR server |
| Audit Record Repository | Syslog over TLS with a client certificate, or UDP (see 3) |

- **TLS.** `rustls`, TLS 1.2 and 1.3; nothing below TLS 1.2 is offered. The
  cipher suites are the `rustls` defaults: ECDHE key exchange with AEAD
  ciphers, as BCP195 (RFC 9325) recommends.
- **Server certificates** are verified against the operating system's trust
  store and the user-managed pinned certificates. A pinned certificate
  replaces the chain check, but not the validity period: an expired or
  not-yet-valid certificate is refused even when pinned.
- **Client identity.** PEM files (certificate chain and unencrypted key) per
  connection, and one for the audit link. The Windows certificate store is
  not supported.
- **Client certificates** presented to the C-MOVE SCP are verified like
  server certificates: they must chain to the operating system's trust
  store or a pinned CA certificate, or be pinned themselves, and be within
  their validity period.
- A certificate failure on an outbound connection, and an inbound
  association the C-MOVE SCP refuses, are audited as a Security Alert (Node
  Authentication), at most once per peer per minute.

## 3 Record Audit Event [ITI-20]

- **Format.** DICOM PS3.15 A.5 audit messages (XML), one per event.
- **ATX: TLS Syslog.** RFC 5424 messages over TLS (RFC 5425) with
  octet-counting framing, default port 6514, mutually authenticated.
- **ATX: UDP Syslog.** RFC 5424 messages over UDP (RFC 5426), default port 514.
  Unprotected; a repository may truncate messages larger than the path MTU.
  The settings page labels it as such.
- **Syslog header.** PRI `<85>` (facility 10, severity 5), or `<84>` for an
  event whose outcome is a failure. HOSTNAME is the workstation name,
  APP-NAME `dicom_browser`, PROCID the process ID, MSGID `IHE+RFC-3881`
  (configurable). No STRUCTURED-DATA, no UTF-8 BOM.
- **Audit source.** AuditSourceID defaults to the workstation name and is
  configurable, as is AuditEnterpriseSiteID. AuditSourceTypeCode is 1
  (end-user interface). The active participant is the operating-system
  account: the application has no login of its own.
- **Store and forward.** Every message is written to a local SQLite queue
  (`audit_queue.db`) before it is sent and deleted only once sent. Delivery
  is at least once: a batch whose link fails is sent again. While the
  repository is unreachable, up to 100 000 messages (configurable) are kept;
  beyond that the oldest are dropped, and the drop is reported in the trail
  itself (Audit Recording Stopped, serious failure) once the repository is
  reachable again. The status bar shows the backlog.
- **Time.** EventDateTime is UTC with millisecond precision, from the
  workstation clock. The product relies on the operating system to keep it
  synchronised (IHE Consistent Time); it does not check.

## 4 Audited events

| Event (PS3.15 A.5.3) | EventID / EventTypeCode | When |
|---|---|---|
| Application Activity | 110100 / 110120 Application Start, 110121 Application Stop | Start and orderly exit. A crash produces no Stop |
| Query | 110112 | Each C-FIND, QIDO-RS query and FHIR search, after the answer. A C-FIND identifier is recorded encoded in Explicit VR Little Endian; an HTTP query as its URL |
| DICOM Instances Transferred | 110104 | Instances retrieved (C-GET, WADO-RS) or stored (C-STORE, STOW-RS). One message per patient, peer and direction, sent after 5 s without a further instance or every 1 000 instances |
| Export | 110106 | Instances written to a local folder (Download, Trans-Move into a folder), a ZIP archive or workspace archive, or de-identified copies written by the anonymizer (which names the source patient, Anonymized = true) |
| Security Alert | 110113 / 110126 Node Authentication | Outbound TLS failure with a certificate cause (DIMSE, DICOMweb, FHIR); an inbound association refused by the C-MOVE SCP |
| | 110113 / 110129 Security Configuration | A trusted certificate pinned, or the pins cleared; audit settings changed |
| | 110113 / 110128 Network Configuration | A connection added, changed or removed |
| | 110113 / 110134 Audit Recording Started, 110133 Audit Recording Stopped | ATNA mode switched on or off; queue overflow (see 3) |

Not audited:

- **DICOM Study Deleted, and DICOM Instances Accessed** (deleting, editing or
  viewing instances): not yet implemented.
- **Begin Transferring DICOM Instances:** optional.
- **Import:** local folders are read in place; nothing is imported into
  another system.
- **User Authentication:** the application has no login.
- **Audit Log Used:** the application never reads the repository.
- A transfer in which no instance passes through this application (Send-RS,
  a C-MOVE from one archive to a third node) and the follow-up requests of
  an already audited query (DICOMweb change feed, FHIR paging).

## 5 Known limitations

- **Legacy cipher suite.** `TLS_RSA_WITH_AES_128_CBC_SHA` is not offered,
  because `rustls` does not implement it. An ATNA peer that offers only that
  suite cannot connect.
- **No Windows certificate store** for client identities (2).
- **Deletions, edits and viewing** are not audited yet (4).

## 6 Site-specific alternative: OTLP transport (not ATX)

For sites that run an OpenTelemetry collector, the audit messages can instead
be sent over OTLP/HTTP (`[atna] transport = "otlp"`, `otlp_endpoint`). This is
**not** an ITI-20 transport and is outside the options claimed in 1: the
product does not send ITI-20 itself, and the site's collector acts as an audit
forwarder that IHE does not specify. Store and forward, the queue limit and
the overflow alert apply as in 3.

- **Transport.** `https://` only, with a client certificate; records go to
  `{otlp_endpoint}/v1/logs`. A batch is removed from the queue only when the
  collector answers 2xx and rejects no record.
- **Record.** One log record per audit message. Its body is the A.5 XML,
  unchanged. Attributes: `dicom.audit.event_id`, `.event_type`, `.action`,
  `.outcome`, `.source_id`, and the syslog header fields as `appname`,
  `hostname`, `proc_id`, `msg_id`, `priority` and `version`. Severity INFO,
  WARN or ERROR for outcome 0, 4, or 8 and 12.

An example collector pipeline (collector-contrib distribution) that forwards
the records to an ARR over syslog TLS. The syslog exporter takes the message
text from a `message` attribute, which the transform processor fills from the
body. Use a receiver (or a collector) of its own for audit, so the optional
diagnostics export never reaches the ARR:

```yaml
receivers:
  otlp/audit:
    protocols:
      http:
        endpoint: 0.0.0.0:4318
        tls:
          cert_file: /etc/otelcol/collector.pem
          key_file: /etc/otelcol/collector-key.pem
          client_ca_file: /etc/otelcol/site-ca.pem   # require client certificates

processors:
  transform/audit-message:
    log_statements:
      - context: log
        statements:
          - set(attributes["message"], body)

exporters:
  syslog/arr:
    endpoint: arr.site.example
    port: 6514
    network: tcp
    protocol: rfc5424
    enable_octet_counting: true   # RFC 5425 framing
    tls:
      ca_file: /etc/otelcol/site-ca.pem
      cert_file: /etc/otelcol/collector.pem
      key_file: /etc/otelcol/collector-key.pem

service:
  pipelines:
    logs/audit:
      receivers: [otlp/audit]
      processors: [transform/audit-message]
      exporters: [syslog/arr]
```

The ARR then authenticates the collector, not the workstation; the messages
still name the workstation (HOSTNAME, AuditSourceID).
