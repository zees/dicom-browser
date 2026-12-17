# Plan 70 — IHE ATNA: audit trail and node authentication

Status: **in progress** (proposed 2026-10-27; updated 2026-12-16: OTLP audit
transport, decision 11, building on [plan 86](plan-86-tracing-otlp.md)).
Steps 1 and 2 are implemented (2026-12-16). Step 3 is implemented together
with plan 86 step 2 (2026-12-17), apart from the events listed as still
open. Steps 4 to 7 are implemented (2026-12-17). Still open: the events
listed under step 3 (Study Deleted, attribute edits, viewing). See
*Implementation notes* at the end.

## Goal

Claim the IHE ITI **ATNA** profile as a **Secure Application**:

- **ITI-19 Authenticate Node**: every connection that carries PHI, in either
  direction, is mutually authenticated TLS.
- **ITI-20 Record Audit Event**: security- and PHI-relevant events are sent as
  DICOM PS3.15 Annex A.5 audit messages to an Audit Record Repository (ARR)
  over TLS syslog (RFC 5424 + RFC 5425).
- **Consistent Time** (ITI-1), which ATNA requires as a grouped profile, is
  delegated to the operating system's NTP client and stated as such.

**Not Secure Node.** Secure Node also covers the host: local user
authentication, access control, protecting stored data. The configuration
directory is unencrypted and access control is left to the OS account
([08_security.md](../../doc/dcs/08_security.md) §8.7.3). A desktop application
cannot claim that on its own, and the Secure Application actor exists for
exactly this case.

## Context — current state

What is already in place (plan 23, plan 24):

- Outbound TLS 1.2/1.3 via rustls for DIMSE ([assoc.rs](../backend/dimse/assoc.rs)),
  DICOMweb and FHIR ([http.rs](../backend/dicomweb/http.rs)). The default suites
  are AEAD + ECDHE only, which fits the BCP195 "STX: TLS 1.2 floor" that ITI-19
  now references.
- Per-connection client identity, so mutual TLS works on the outbound side
  ([identity.rs](../backend/tls/identity.rs), plus the Windows store from plan 24).
- Trust is a combination of the OS roots and pinned certificates
  ([verifier.rs](../backend/tls/verifier.rs), [store.rs](../backend/tls/store.rs)).
- The OS user and the host name are already read for the de-identification report
  ([os_identity.rs](../os_identity.rs): `operator_name`, `workstation_name`).

What is missing:

1. **No audit trail.** Logging goes to `simplelog` text files only
   ([06_configuration.md](../../doc/dcs/06_configuration.md) §6.6,
   [08_security.md](../../doc/dcs/08_security.md) §8.4.6).
   [Plan 86](plan-86-tracing-otlp.md) moves diagnostics to `tracing`, with
   optional OTLP export. Diagnostics are still not an audit trail
   (decision 11).
2. **Plain connections are allowed.** `use_tls` is a per-connection choice, and
   a client certificate is optional.
3. **The incoming listeners are plain and accept anyone.** These are the
   transient C-MOVE SCP ([dimse/mod.rs](../backend/dimse/mod.rs) `DimseBackend::new`,
   [cmove.rs](../backend/dimse/cmove.rs) `run_shared_cmove_scp`) and the FHIR
   rest-hook listener ([fhir/updates/server.rs](../backend/fhir/updates/server.rs),
   `tiny_http`).
4. **Pinned certificates skip every check.** `PinnedThenWebPkiVerifier` accepts a
   pinned chain "with no further checks", so it does not check expiry either.

## Decisions (defaults chosen, flag if you disagree)

1. **One switch: ATNA mode** (`AppSettings.atna.enabled`). When it is off, the
   application behaves exactly as today. When it is on:
   - audit messages are sent;
   - connections without TLS or without a client identity are refused at connect
     time, with an error that names the setting;
   - the C-MOVE SCP accepts only mutual-TLS associations;
   - the FHIR webhook listener is not opened.

   Splitting audit from enforcement is possible later. For now, one switch keeps
   the claim simple: "ATNA mode on" is the configuration the Integration
   Statement describes.
2. **Audit format: DICOM PS3.15 A.5 XML**, not FHIR AuditEvent. Every ARR on the
   market accepts it. The RESTful ATNA FHIR feed is a follow-up.
3. **Transport: TLS syslog (RFC 5425), port 6514 by default.** UDP (RFC 5426) is
   offered for ARRs that only listen on UDP and is labelled as unprotected. The
   TLS client reuses `build_rustls_client_config_owned` with the identity set in
   the audit settings, so the ARR link is authenticated the same way as every
   other node. A third transport, **OTLP**, is for sites that run an
   OpenTelemetry collector (decision 11). It is a site option, not an ITI-20
   transport.
4. **Store and forward.** Every message is written to a SQLite queue
   (`audit_queue.db` in the config directory) **before** any send is attempted.
   A sender thread drains the queue and deletes a row only after the write
   succeeded. The queue survives an unreachable ARR and a restart. It is bounded
   (default 100 000 messages). When it is full, the oldest rows are dropped, the
   UI shows a persistent banner, and an *Audit Recording Stopped* alert is
   queued once the ARR is reachable again.
5. **One message per study per transfer, not per instance.** Retrieves are
   aggregated per (peer, direction, study) and flushed after 5 s with no new
   activity, or at 1 000 instances. Each message's study object lists its SOP
   classes and instance counts, as A.5.3 intends. This keeps messages well below
   ARR size limits and keeps a 2 000-slice CT from becoming 2 000 syslog lines.
6. **Network transfers only, below the instance cache.** The audit decorator sits
   inside `build_backend`, under `CachingBackend`. An instance served from the
   local cache was not transferred and is not reported as *Instances
   Transferred*.
7. **Viewing is not audited by default.** *DICOM Instances Accessed* when a
   viewer tab opens is behind `atna.audit_viewing` (default off). The RAD
   transactions this application implements do not require it, and some sites
   want it anyway.
8. **The audit names the original patient, including for de-identification.**
   The de-identification run report deliberately names no original UID (8.4.4.11).
   The audit message is a different channel: it goes to a protected repository
   whose purpose is to record whose data was accessed. The *Export* event for an
   anonymizer run therefore carries the **source** Patient ID and Study UIDs. Its
   ParticipantObjectDetail says that the output was de-identified.
9. **The user is the OS account.** `operator_name()` is the UserID, with
   `UserIsRequestor = true`. The application has no login of its own, so no
   *User Authentication* events are produced (Secure Application does not
   require them).
10. **Pinned certificates still have to be valid at the current time.** The
    trust-list model (a pinned certificate in place of a CA) stays, because
    ITI-19 allows directly configured peer certificates. A pinned leaf that is
    expired or not yet valid is rejected in every mode, not only in ATNA mode.
    This is a correctness fix, not just a matter of policy.
11. **OpenTelemetry is a transport for audit, not its pipeline.** Plan 86 makes
    `tracing` the bus for diagnostics, with OTLP export as a settings switch.
    Audit events do **not** travel on that bus, and do not go through the OTel
    SDK's processors, for four reasons:
    - **Durability.** The SDK's batch processors are best-effort by design:
      bounded in-memory queues, records dropped on overflow, records lost on a
      crash. The Rust SDK has no disk buffering. Decision 4 needs the opposite.
    - **Filtering.** A log level, an `EnvFilter` or a sampler set for
      diagnostics must never be able to drop an audit event. On a shared bus,
      that guarantee would depend on configuration rather than on code
      structure.
    - **Typing.** The A.5 XML needs typed participants. Flattening them into
      OTel attributes and rebuilding them in an exporter loses that typing.
    - **State.** Per-study aggregation (decision 5) and flushing *Application
      Stop* in `on_exit` are stateful and order-sensitive, and belong in
      `src/audit/`.

    The path stays `audit::emit` → SQLite queue → sender thread. OTLP is one of
    the sender's transports (`Tls | Udp | Otlp`):
    - **Request.** The sender builds the `ExportLogsServiceRequest` itself
      (`opentelemetry-proto` prost types, which becomes a normal dependency)
      and POSTs it to `{endpoint}/v1/logs` through plan 86's
      `otlp::http_client`.
    - **Acknowledgement.** Rows are acknowledged only on a 2xx response that
      reports no `partial_success.rejected_log_records`. Otherwise the batch
      stays queued and is retried with the same backoff as syslog. Using the
      SDK exporter would hide exactly this signal.
    - **Record.** One log record per queued message:
      - the body is the A.5 XML string, exactly what syslog would carry;
      - `event_name = dicom.audit`, and the scope is `dicom_browser.audit`;
      - the timestamp is EventDateTime;
      - severity is INFO for outcome 0, WARN for 4, ERROR for 8 and 12;
      - attributes: `dicom.audit.event_id`, `.event_type`, `.action`,
        `.outcome` and `.source_id`, plus the syslog header fields (APP-NAME,
        MSGID, PROCID, PRI). With those fields, a collector's syslog exporter
        can frame the message toward an ARR without parsing the XML. Check the
        attribute names that exporter reads in the collector-contrib docs
        while implementing.
      - The resource is plan 86's (decision 8).
    - **Correlation.** When plan 86's OTLP span layer is active, `emit` records
      the current span's trace and span IDs in the queue row (nullable
      columns). The OTLP record carries them in its native `trace_id` and
      `span_id` fields, so an audit entry links to the diagnostic trace of the
      same retrieve. The syslog transports ignore them, because A.5 has no
      field for them and none is invented.
    - **Conformance.** OTLP is not an ITI-20 transport. With it, the
      application does not send ITI-20 itself: the site's collector acts as an
      audit forwarder that IHE does not specify. The Integration Statement
      claims the syslog options only and lists OTLP as a site-specific
      alternative.
    - **PHI.** Audit messages name patients (decision 8), so in ATNA mode the
      OTLP transport requires `https://` (plan 86's `otlp_endpoint_policy`
      with loopback `http` **not** allowed) **and** a client identity, the same
      as every other node (§3).

## Changes

### 1. New module `src/audit/`

UI-independent. It must not depend on egui; it uses dicom-rs only for reading
attributes off objects.

- `event.rs` holds the typed `AuditEvent`, one variant per event this
  application emits (table in §5), with an `EventOutcome` (0 / 4 / 8 / 12) and
  typed participants: `User`, `LocalApp { aet, pid }`,
  `Peer { host, aet, role }`, `Patient { id, name }`,
  `Study { uid, sop_classes: Vec<(String, usize)> }`,
  `Query { sop_class, payload: Vec<u8> }` and `Media { kind, id }`.
- `xml.rs` contains `fn to_xml(&AuditEvent, &AuditSource) -> String`. It is a
  hand-written writer with a single escaping function, because the schema is
  small and fixed and a serializer dependency would not pay for itself. Code
  values (EventID, EventTypeCode, RoleIDCode, ParticipantObjectIDTypeCode) are
  `const`s with the PS3.15 A.5.3 / PS3.16 CID 400–405 meaning in a comment.
  Each one is checked against the current standard while implementing; none is
  copied from this plan. EventDateTime is UTC with the `Z` suffix and millisecond
  precision. NetworkAccessPointID is the peer host as configured, with TypeCode 1
  (machine name) or 2 (IP address) depending on the form.
- `syslog.rs` covers RFC 5424 framing: PRI `<85>` (facility 10, severity 5, per
  ITI TF-2 §3.20.6), HOSTNAME = `workstation_name()`,
  APP-NAME = `dicom_browser`, PROCID = the process ID, no UTF-8 BOM (see
  *Implementation notes*), and RFC 5425 octet-counting (`LEN SP MSG`). MSGID is
  `IHE+RFC-3881` by default and can be configured, because the current ITI text
  and some older ARRs disagree on the value. Check the current TF-2 edition
  before choosing the default.
- `queue.rs` is the SQLite store and forward from decision 4: `push(xml)`,
  `peek_batch(n)`, `ack(ids)`, a cap, and a `dropped` counter. Each row also
  stores the event ID, type, action and outcome as columns, plus the optional
  trace and span IDs (decision 11). The OTLP transport needs them as
  attributes, and re-parsing its own XML would be silly.
- `sender.rs` runs one background thread over a `Transport` enum
  (`Tls | Udp | Otlp`). It reconnects or retries with backoff (1 s up to 60 s)
  and never blocks the UI thread. It reports `Connected` / `Backlog(n)` /
  `Failing(reason)` to the UI through a shared status value.
  - `Tls` keeps one long-lived connection.
  - `Udp` sends one datagram per message.
  - `Otlp` POSTs batches of up to 100 rows (decision 11).
- `otlp.rs` maps a queued row to an OTLP log record and builds the
  `ExportLogsServiceRequest` (decision 11). The HTTP client and the endpoint
  policy come from plan 86's `logging::otlp`.
- `mod.rs` provides the global sink `audit::emit(AuditEvent)`. It works like the
  `ArchiveActivity` registry: a `OnceLock` set up at startup from `AppSettings`
  and a no-op while ATNA mode is off. Call sites in the workers and the wire
  layer therefore need no new plumbing. `emit` serialises and pushes to the
  queue, which is a single local SQLite insert and cheap enough for the worker
  thread that calls it.

### 2. Settings: [settings.rs](../config/settings.rs)

A new `[atna]` table in `settings.toml`. It uses `#[serde(default)]`, so old
files load unchanged.

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `false` | ATNA mode (decision 1) |
| `arr_host`, `arr_port` | —, `6514` | Audit Record Repository |
| `transport` | `tls` | `tls`, `udp` or `otlp` (decision 11) |
| `otlp_endpoint` | — | Collector base URL for `transport = "otlp"`, independent of plan 86's `[telemetry]` endpoint (audit may go to a different collector than diagnostics) |
| `tls_client_cert`, `tls_client_key` | — | Identity toward the ARR (the same PEM rules as plan 23; the Windows store as in plan 24) |
| `audit_source_id` | `workstation_name()` | AuditSourceIdentification `AuditSourceID` |
| `enterprise_site_id` | — | `AuditEnterpriseSiteID` |
| `msgid` | `IHE+RFC-3881` | syslog MSGID |
| `audit_viewing` | `false` | decision 7 |
| `queue_cap` | `100000` | decision 4 |

The UI is a new *ATNA / Audit* page in the settings dialog. It holds the fields
above, a **Test** button that sends one *Application Activity* test message and
shows the TLS result through the existing certificate diagnostics, and a status
line showing connected / backlog / failing.

### 3. Node authentication (ITI-19)

- **Outbound gate.** One check, `fn atna_connection_policy(&Connection) -> Result<(), String>`
  in [connections.rs](../config/connections.rs), is called from `build_backend`
  and `echo_connection`. With ATNA on, it refuses:
  - DIMSE without `use_tls`;
  - an `http://` DICOMweb or FHIR URL;
  - any connection without a client identity.

  The connection settings dialog shows the same check inline, so an operator
  sees why a connection will not open before trying it. Filesystem connections
  are not network nodes and pass.
- **The audit link itself.**
  - With ATNA on, the `otlp` audit transport is refused unless its endpoint is
    `https://` (loopback `http` is not allowed here, unlike in plan 86's
    diagnostics export) and an audit identity is set.
  - With ATNA on, `udp` remains allowed but is labelled as unprotected, as in
    decision 3.
  - Plan 86's diagnostics export is **not** gated by ATNA mode. It carries no
    audit content, and its own policy already requires TLS.
- **Expiry check on pinned certificates** (decision 10): in
  `PinnedThenWebPkiVerifier::verify_server_cert`, parse the pinned leaf's
  validity, which `parse_cert_info` already extracts, and compare it with `now`.
  A failure goes through the existing certificate prompt, labelled as expired.
- **C-MOVE SCP over TLS.**
  - The SCP presents the identity of the connection that owns it (`tls_client_cert`)
    as its server certificate, since one site certificate is normally issued for
    both roles. It verifies the moving SCU's certificate with a rustls
    `WebPkiClientVerifier` built over the same roots plus the pinned set.
  - With ATNA on, client authentication is **required**. With ATNA off and
    `use_tls` set, TLS is offered and a client certificate is optional.
  - Before starting, check the server side of `dicom-ul` 0.10 `sync-tls`
    (`ServerAssociationOptions` with a rustls `ServerConfig`). If it is missing,
    wrap the accepted `TcpStream` in `rustls::StreamOwned` and hand that to
    `establish`. If `establish` takes only a `TcpStream`, that is a dicom-ul
    change and blocks this step: C-MOVE stays unavailable in ATNA mode and the
    plan ships with C-GET / WADO only.
  - A rejected handshake is audited as a *Security Alert / Node Authentication*
    event (§5).
- **FHIR webhook.** It is not opened in ATNA mode. `tiny_http`'s rustls support
  presents a server certificate but cannot verify a client certificate, so the
  FHIR server would stay unauthenticated. Subscriptions fall back to whatever the
  updates panel does without a listener; check that this degrades cleanly
  rather than surfacing errors.

### 4. Audit decorator: `src/backend/auditing_backend.rs`

`AuditingBackend` is a `DicomBackend` decorator. It follows the
`RecordingBackend` pattern: every method is delegated verbatim, and the
retrieve and store paths observe their results.

- It is installed in [backend/mod.rs](../backend/mod.rs) `build_backend` around
  the DIMSE, DICOMweb and FHIR backends, not around the filesystem one. Every
  path that builds a backend therefore inherits it: browser tabs (through
  `build_recording_backend`, under the cache, decision 6), Trans-Move, Download,
  the trace worker's re-send, and the background RT bundle and dose fetches. The
  background fetches still move PHI over the network and are audited like any
  other transfer.
- **Retrieve** (`get_instance*`, `get_series_objects*`, `get_instance_files`)
  feeds the aggregator from decision 5 with *DICOM Instances Transferred*,
  action `C`, with the peer in the Source role and the local application in the
  Destination role. Patient and study come from the returned objects through
  `PatientAttrs::from_object`. For `get_instance_files`, they come from the same
  stop-tag read `RecordingBackend` already performs; factor that read out rather
  than copying it.
- **Store** (`store_instance*`, `store_shard`, Send-RS through
  `as_send_rs_capable`) emits *DICOM Instances Transferred*, action `R`, with the
  local application as Source and the peer as Destination. A failed store is
  reported with outcome 4 or 8 instead of being dropped.
- The aggregator is shared per backend and flushes on `Drop`, so closing a tab
  does not lose a pending message.

**Queries** are audited at the wire layer, not in the decorator. The exact
identifier sent only exists there, and queries also run through paths that never
touch `DicomBackend` (`DeltaProbe`, `ChangeFeed`). The query events are emitted
at these points:

- DIMSE: the C-FIND identifier dataset, encoded Explicit VR LE and base64'd into
  `ParticipantObjectQuery`, with ParticipantObjectID = the FIND SOP Class UID,
  from [cfind.rs](../backend/dimse/cfind.rs);
- QIDO-RS: the request URL with its query string, from
  [qido.rs](../backend/dicomweb/qido.rs);
- FHIR searches, from [fhir/client.rs](../backend/fhir/client.rs).

Background tree refreshes and delta probes query just as much as a user does,
so they are audited the same way. A sweep of hundreds of studies is still a
single query each time.

### 5. Events and where they come from

| Event (PS3.15 A.5.3) | Trigger | Emitted in |
|---|---|---|
| Application Activity: Start / Stop | Process start, orderly exit | [main.rs](../main.rs) before `run_native`; eframe `on_exit` in `shell/` (a crash produces no Stop, and ARRs expect that) |
| Query | C-FIND, QIDO-RS, FHIR search | wire layer (§4) |
| DICOM Instances Transferred | Retrieve, store, Send-RS, Trans-Move | `AuditingBackend` |
| Export | Download to a folder, ZIP, `.dwz` workspace export, anonymizer output | the workers: `download_*`, [zip_writer.rs](../backend/zip_writer.rs) caller, [workspace_export.rs](../app/workspace_export.rs), [anonymize_worker.rs](../app/anonymize_worker.rs); Destination Media = folder or archive name, with decision 8 for the anonymizer |
| DICOM Study Deleted / Instances Accessed (D) | Delete on an archive or local files | [delete_worker.rs](../app/delete_worker.rs) after the outcome is known: a whole study → Study Deleted, otherwise Instances Accessed with action D |
| DICOM Instances Accessed (U) | Attribute editing, bulk modify (plans 55 and 56) | the `EditableStore` call sites |
| DICOM Instances Accessed (R) | A viewer tab opens a series | `push_tab` call sites, only with `audit_viewing` (decision 7) |
| Security Alert: Node Authentication | Outbound TLS failure with a certificate cause; inbound mutual-TLS rejection | `establish_dimse_assoc`, `build_http_client` error paths (use `looks_like_certificate_error`); the C-MOVE SCP |
| Security Alert: Security Configuration | Certificate pinned or the pin list cleared; ATNA settings changed | [store.rs](../backend/tls/store.rs) `import_pem_file` / `clear_trusted_certs` callers in [tls_prompt.rs](../app/tls_prompt.rs); settings apply |
| Security Alert: Network Configuration | Connection added, changed or removed | `connections.toml` save ([config/mod.rs](../config/mod.rs)) |
| Security Alert: Audit Recording Started / Stopped | ATNA mode toggled; queue overflow (decision 4) | settings apply; `queue.rs` |

Not emitted, with the reason:

- *Begin Transferring DICOM Instances*: optional, and meant for the sending side
  of a transfer.
- *Import*: the filesystem backend reads files in place, so nothing is imported
  into another system.
- *User Authentication*: the application has no login (decision 9).
- *Audit Log Used*: the application never reads the ARR.

### 6. Documentation

- [08_security.md](../../doc/dcs/08_security.md):
  - §8.4.6 states the Audit Trail Message Format and Transmission profiles as
    supported.
  - §8.3 / §8.6 describe the listener behaviour in ATNA mode.
  - §8.7.3 gets a row for `audit_queue.db` (contains PHI) and one for
    `settings.toml` (no credentials).
  - §8.2 states the NTP requirement.
- [06_configuration.md](../../doc/dcs/06_configuration.md) §6.6 documents the
  `[atna]` table.
- **New `doc/ihe-integration-statement.md`:**
  - the ATNA actor claimed (Secure Application);
  - the options (STX: TLS 1.2 floor using BCP195, STX: TLS 1.3 floor using
    BCP195, Syslog TLS, Syslog UDP);
  - the event table from §5;
  - the known limitation: the legacy `TLS_RSA_WITH_AES_128_CBC_SHA` suite is not
    offered, because rustls does not implement it, so ATNA peers that only offer
    that suite cannot connect;
  - the OTLP transport as a site-specific alternative, outside the claimed
    options (decision 11), with an example collector pipeline: an OTLP
    receiver, then a syslog exporter over TLS toward the ARR.
- User documentation for the settings page and the banner.

## Implementation notes (steps 1 and 2, 2026-12-16)

The code values and element order were checked against the current PS3.15
A.5 / PS3.16 CID 400–405. The syslog values were checked against ITI TF-2
rev. 20.2 §3.20.4.1.2. These corrections apply to the plan text above:

- **No UTF-8 BOM.** ITI calls it "discouraged, but acceptable".
- **MSGID stays `IHE+RFC-3881`.** ITI still prescribes it, "retained for
  backward compatibility".
- **PRI is `<85>`, or `<84>` for a failed outcome.** ITI allows severity 4
  for warnings.
- **Schema details the writer follows:**
  - `originalText` is required on every coded value.
  - `ParticipantObjectDetail/@value` is base64, so the Security Alert's
    "Alert Description" is base64 text.
  - `SOPClass`, `ParticipantObjectContainsStudy` and `Anonymized` are
    children of `ParticipantObjectDescription` (this matters in step 3).
  - `MediaType` sits inside `MediaIdentifier`.
  - Export uses action `R`, and CID 405 Email is 110157.
  - DICOM Instances Transferred states its action from the receiver's
    perspective: a sender that cannot know uses `R`. This corrects §4's "R
    for store" reasoning; the value stays the same.
- **AuditSourceTypeCode is 1 (End-user interface).**
- **Patient and URI ID types.** The numeric ParticipantObjectIDTypeCodes (2
  Patient Number, 12 URI) have no coding scheme in PS3.15. They are written
  with `codeSystemName="RFC-3881"`.
- **TLS 1.3 client-certificate rejection.** The server judges the client
  certificate after the client's side of the handshake has completed. The
  sender therefore listens briefly for an alert or a close:
  - after the handshake (400 ms);
  - after each batch, before acknowledging it (100 ms).

  Without this, a rejected sender would write, acknowledge and lose
  messages. Delivery is at-least-once: a batch whose link fails afterwards
  is sent again.
- **Moved to step 3:**
  - **Export.** A download is a Trans-Move into a filesystem *backend*: its
    files are written by `store_instance*` calls, not by a worker that knows
    it is exporting. It gets the same decorator as `AuditingBackend`, in an
    export mode for filesystem targets. The ZIP, `.dwz` and anonymizer call
    sites come with it.
  - **Node Authentication for HTTPS.** DICOMweb and FHIR certificate failures
    surface at about 15 request sites, not one. They are audited when step 3
    instruments the HTTP wire layer. DIMSE has a single chokepoint
    (`establish_dimse_assoc_for`) and is audited now.
- **Not in the UI yet:** `audit_viewing`. The setting exists but stays off
  until the viewing event is implemented.
- **The `rt2seg` CLI is not audited.** It exits before the GUI starts the
  audit trail. Its STOW-RS sends belong to step 3's transfer events.
- **The audit identity is PEM-only.** The Windows store identity (plan 24)
  is not implemented for any connection yet.
- **Where things are:**
  - the module: `src/audit/` (`event`, `xml`, `syslog`, `queue`, `sender`,
    `mod`);
  - the settings: `src/config/atna.rs`;
  - the settings page: `src/ui/settings_dialog/atna.rs`;
  - the status bar badge: `app/shell/frame.rs`;
  - Application Start and Stop: around `run_native` in `main.rs` (after it
    returns, not in an `on_exit`).

  The Security Alerts are emitted from these chokepoints:
  - trusted certificate pins and clears: `backend/tls/store.rs`;
  - connection list changes: `Config::save`;
  - ATNA mode switched and audit settings changed: `audit::reconfigure`;
  - queue overflow: the sender.

## Implementation notes (step 3, 2026-12-17)

Code values were checked against PS3.15 A.5.3.4 (Export), A.5.3.7 (Instances
Transferred) and A.5.3.10 (Query), and against CID 402/404/405.

- **Query (110112).** It is audited at the wire, after the answer:
  - C-FIND in `cfind.rs`: the streamed find and `raw_find_with_grace`. The
    object's ID is the SOP class. `ParticipantObjectQuery` holds the
    identifier, encoded in Explicit VR Little Endian, which is the
    TransferSyntax detail. The encoding happens only when audit is on.
  - QIDO-RS (`qido.rs`), the raw query (`raw_query.rs`) and FHIR searches
    (`fhir/client.rs`, only when there are query parameters). PS3.15 Note 2
    allows non-DICOM queries: the object's ID is the URL without its query
    string, and `ParticipantObjectQuery` is the full URL. These have no
    TransferSyntax detail.
  - **Not audited:** the DICOMweb changes feed (`changes.rs`) and FHIR paging
    (`get_json_url`). They are follow-ups of a query that was already
    audited.
  - Roles: this application is the Source (110153), the archive is the
    Destination (110152).
- **Instances Transferred (110104).**
  - `AuditingBackend` (`backend/auditing_backend.rs`) wraps every backend
    in `build_backend`. Retrieves are reported as received (action C), stores
    as sent (action R).
  - When ATNA mode is off, it reads no headers and reports nothing.
  - Patient, study and SOP class come from the object in hand. For file
    paths, they come from a header read that stops at Series Instance UID.
  - A shard store (`store_shard`) matches each outcome to its instance by
    InstanceNumber, in order. On a fatal error, the remaining handed-over
    instances are reported as failed.
  - A cache hit is not a transfer: `CachingBackend` sits outside the
    decorator.
- **Aggregation differs from §4.** There is one global aggregator
  (`audit/transfers.rs`), not a `Drop` per backend:
  - It groups by direction, peer and patient. A message is sent after 5 s
    idle, or every 1000 instances.
  - A background thread flushes it, and `main.rs` flushes it again at exit,
    before Application Stop.
  - Outcome: Success; Minor failure when some instances failed; Serious
    failure when none succeeded. The SOPClass counts include only the
    instances that were transferred.
- **Export (110106).**
  - **Folders.** Every filesystem backend is wrapped in the Media role
    (`AuditingBackend::wrap_folder`), so any store into a folder is an
    Export to the folder's `file://` URI. Reads from a folder are not
    audited.
  - **ZIP and `.dwz`.** `zip_writer::run_zip` reports each file it writes,
    with the ZIP's path as the destination.
  - **The anonymizer** reports its *source* files, with Anonymized=true.
    The destination is the folder root or the ZIP path. Its ZIP call passes
    `audit=false`, so the de-identified copies are not reported again.
    Replacing the originals is not an export.
  - The media participant has role 110154, MediaType 110037 (URI), and
    UserIsRequestor=false.
  - The same 5 s aggregation applies: one message per destination lists
    every patient and study.
- **Schema details:**
  - The study object's `ParticipantObjectName` is the Study Instance UID,
    because the schema needs Name or Query.
  - A missing patient ID or name is written as `UNKNOWN`.
  - `NetworkAccessPointTypeCode` is 2 for an IP address and 1 for a host
    name.
- **Not audited, because no instance passes through this application:**
  Send-RS, and a C-MOVE to a third node.
- **HTTPS Node Authentication.** `dicomweb/http.rs` `SendTraced` replaces
  `.send()` at every DICOMweb and FHIR request site. A certificate failure
  raises the Security Alert through `tls::audit_node_authentication_failure`
  (`backend/tls/audit.rs`), which DIMSE now uses too. It is rate-limited to
  once per peer per 60 s.
- **Still open:** Study Deleted (110105), attribute edits (Instances Accessed,
  action U) and viewing (`audit_viewing`).

## Implementation notes (step 4, 2026-12-17)

- **The policy** is `Connection::atna_violation()` in `config/connections.rs`.
  It is pure: the caller checks ATNA mode. It refuses:
  - DIMSE without TLS (neither the checkbox nor `dimses://`);
  - a DICOMweb or FHIR URL that is not `https://`;
  - a network connection without a client certificate.

  The message names the setting: "Refused by ATNA mode (Settings → ATNA /
  Audit): …". It deviates from §3 in two ways: the function is a method,
  not the free `atna_connection_policy`, and the ATNA check lives in
  `backend/atna_gate.rs`, because `config` must not depend on `audit`.
- **Enforcement** (`backend/atna_gate.rs`):
  - `refusal()` applies the policy and also loads the identity, because an
    HTTP client would carry on without a broken one. `build_backend`
    returns a `RefusedBackend` (every call fails with the reason, no side
    handles, so no probe or change feed reaches the server either).
    `echo_connection` returns the reason as its error.
  - **Wire backstops** for paths that never call `build_backend` (the
    Trans-Move ad-hoc C-MOVE destination, FHIR subscription calls, the FHIR
    server's discovered DICOMweb endpoint):
    - `establish_dimse_assoc_for` refuses with a permanent error;
    - every HTTP client is built `https_only` in ATNA mode, which also
      stops a redirect to plain http.
  - Tabs already connected when ATNA mode is switched on keep their backend
    until they reconnect.
- **The connection dialog** shows the same message above the edit form
  while ATNA mode is on.
- **Pinned certificates** (decision 10, `tls/verifier.rs`): a pin replaces
  the chain-of-trust check, not the validity period. The leaf, and the
  pinned certificate when it is not the leaf, must be valid now, in every
  mode. The rustls `ExpiredContext` and `NotValidYetContext` errors name
  both times, and `looks_like_certificate_error` still matches them, so the
  existing certificate prompt opens. Re-pinning does not help there: the
  server needs a new certificate.
- **The FHIR webhook** stays closed in ATNA mode (`app/fhir_state.rs`):
  - `ensure_listener` refuses, so *Subscribe* reports why in the dialog's
    status;
  - the startup discovery, which reactivates subscriptions, is skipped;
  - switching ATNA mode on in the settings closes a running listener.
- **Audit link policy:** UDP is already labelled as unprotected (step 1). The
  OTLP rule in §3 comes with the OTLP transport (step 6).

## Implementation notes (step 6, 2026-12-17)

- **Shape.** `audit/otlp.rs` builds the `ExportLogsServiceRequest` from queue
  rows and POSTs it. The sender's `Link` gains an `Otlp` variant holding the
  checked configuration and its HTTP client: "connecting" checks the policy
  and loads the identity, and the first request is the real test. Batches
  hold up to 100 rows (syslog keeps 50).
- **Acknowledgement** is all or nothing: a non-2xx, or a 2xx whose
  `partial_success` rejects any record, leaves the whole batch queued and
  backs off as syslog does; the status shows the reason. A 2xx with an
  unreadable body counts as accepted, with a warning: OTLP defines the 2xx
  as the acknowledgement, and refusing it would resend forever. A record
  the collector always rejects therefore blocks the queue until someone
  fixes the collector. That is deliberate: there is no dead-letter, because
  quietly dropping an audit record is worse than a visible stall.
- **Record.** Body, `event_name`, scope, timestamp, severity and the
  `dicom.audit.*` attributes are as decision 11 has them.
  `dicom.audit.event_type` is left out for an event without an
  EventTypeCode. `observed_time_unix_nano` is the send time. The syslog
  header fields use the names the collector-contrib syslog receiver writes
  and its syslog exporter reads: `appname`, `hostname`, `proc_id`, `msg_id`,
  `priority` (the PRI syslog would send, `syslog::pri`) and `version` (1).
  That exporter takes MSG from a `message` attribute, not from the body. A
  collector pipeline therefore needs a transform processor
  (`set(attributes["message"], body)`); the record does not carry the XML
  twice. The names are from the collector-contrib documentation as known
  while implementing; check them against the current syslog exporter README
  in step 7, when writing the example pipeline.
- **Correlation** (`logging::otlp::current_trace_ids`, `None` unless plan
  86's span export is on): `emit` stores the current span's IDs. The
  transfer aggregator sends from its own thread, outside the retrieve's
  span, so each group keeps the trace of its first instance and sends with
  that (`audit::emit_traced`). The settings-change alerts take the current
  span. The overflow alert, sent from the sender thread, has none.
- **Resource.** `logging::otlp::resource_attributes()` is now shared with
  plan 86's export, with one `service.instance.id` per process, so an audit
  record and the diagnostics of the same run carry the same instance.
- **Policy.** `otlp::Exporter::new` always requires `https://` (loopback
  `http` refused) and a client certificate, not only while ATNA mode is on:
  the queue only ever holds messages written in ATNA mode. `problems()`
  reports the same on the settings page. The tests use a plain-http
  collector through `Shared.otlp_loopback_http`, which nothing else sets.
- **Settings.** `transport = "otlp"` and `otlp_endpoint` load in every build.
  `opentelemetry-proto` and `prost` are optional dependencies under the
  `otlp` cargo feature; without it the transport fails with the reason. The
  ATNA page puts *Transport* first and then shows either host and port or
  the collector endpoint. *Test* sends one record through the same exporter.
  `AuditTransport::default_port()` now returns an `Option`.
- **Tests** (`audit/tests.rs`, `otlp_transport`, against a `tiny_http`
  collector):
  - the record mapping: body equal to the syslog XML, attributes, severity
    0/4/8/12, timestamps, trace IDs only where the row has them, resource
    and scope;
  - `partial_success` handling;
  - the https and identity rule;
  - one sender run: kept after a 503, kept after a 200 rejecting a record,
    drained in one request once the collector accepts;
  - the Test path.

## Implementation notes (step 7, 2026-12-17)

- **Options corrected.** ITI TF-1 rev. 20.0 Table 9.2-1 has no TLS 1.3 floor
  option. The Integration Statement claims Secure Application with *STX: TLS
  1.2 Floor using BCP195*, *ATX: TLS Syslog* and *ATX: UDP Syslog*. TF-1
  requires at least one STX option of a Secure Application and leaves the
  choice open.
- **C-MOVE in ATNA mode.** Writing §8.3 showed a gap: a TLS DIMSE connection
  with `retrieve_method = "c_move"` was admitted, and its transient SCP
  accepts plain TCP. `Connection::atna_violation` now refuses it (a
  send-only destination never retrieves and passes), as §3 foresaw for a
  blocked step 5. Step 5 lifted the rule again the same day.
- **Syslog exporter names confirmed.** The collector-contrib syslog exporter
  README lists the attributes the OTLP records carry (`appname`, `hostname`,
  `msg_id`, `priority`, `proc_id`, `version`) and takes MSG from a `message`
  attribute, never from the body. The example pipeline fills it with a
  transform processor and sets `enable_octet_counting` for RFC 5425 framing.
- **Where:** `doc/ihe-integration-statement.md` (new, linked from
  `doc/index.md`), DCS §6.6 (the `[atna]` table, and the log kept apart from
  the audit trail), DCS §8.1–8.7 (ATNA mode, NTP, the listeners, pinned
  expiry, the audit profiles, `audit_queue.db` and `settings.toml` at
  rest), and `doc/main_window.md` (the ATNA / Audit page and the status bar
  badge).
- **Vendor** in the Integration Statement is left for the publisher to fill
  in.

## Implementation notes (step 5, 2026-12-17)

- **The dicom-ul check passed.** dicom-ul 0.10.1 with `sync-tls` (already
  enabled) has `ServerAssociationOptions::tls_config(Arc<ServerConfig>)` and
  `establish_tls(TcpStream)`, returning `ServerAssociation<StreamOwned<…>>`.
  No wrapping and no dicom-ul change were needed. The C-MOVE receive loop is
  now generic over the stream (`serve_cmove_scp_association`,
  `collect_scp_data_pdus`).
- **One port, both kinds.** A TLS connection's listener peeks at the first
  byte of each accepted connection: `0x16` (TLS handshake record) or an
  A-ASSOCIATE-RQ. Outside ATNA mode it serves both, so an archive set up to
  push plain to a TLS connection's move port keeps working; this deviates
  from §3's "TLS when `use_tls`". In ATNA mode a plain association is
  refused. A listener of a connection without TLS refuses TLS associations.
- **Client verification** (`backend/tls/server.rs`,
  `build_rustls_server_config`): `WebPkiClientVerifier` over the system
  roots plus the pinned certificates as anchors, behind the same "pinned
  replaces the chain, not the validity period" rule as the client side
  (decision 10). Two configurations are built per listener, with the client
  certificate optional and required. ATNA mode is read per connection, so
  switching it takes effect at the next association.
- **Server identity** is the connection's client certificate, as §3 says.
  rustls does not check its own certificate's EKU; an archive that does
  needs a certificate with serverAuth. The docs say so. A TLS connection
  without a usable certificate gets a listener that refuses TLS
  associations, with the reason in the log.
- **Audit.** A refused inbound association (plain in ATNA mode, a failed
  handshake, TLS to a listener without TLS) goes through
  `tls::audit_node_authentication_failure`, with the peer IP as the node.
- **The ATNA C-MOVE refusal from step 7 is removed.**
- **Tests** (`dimse/cmove/tls_tests.rs`, test CA via
  `tls::server_config_with`, ATNA switch injected through
  `accept_cmove_scp_connections`):
  - outside ATNA mode: plain, TLS without and with a client certificate;
  - in ATNA mode: plain, no certificate and an untrusted certificate are
    refused, mutual TLS is accepted;
  - a pinned self-signed client certificate is accepted, an expired pinned
    one refused;
  - a listener without TLS refuses TLS;
  - `ScpTls::for_connection`;
  - `#[ignore]`d: dcmtk `storescu +tls` against the listener in ATNA mode
    (§Testing asked for `movescu +tls`; the archive's side of the push is a
    `storescu`). Not run here: dcmtk is not installed on this machine.

## Out of scope (explicitly)

- **Secure Node** (see Goal).
- **A tamper-proof policy.** A user can switch ATNA mode off in their own
  `settings.toml`. Switching it off through the UI is audited (*Audit Recording
  Stopped*), but editing the file is not. A machine-wide, read-only policy file
  (`%ProgramData%\dicom_browser\policy.toml` / `/etc/dicom_browser/`) that pins
  `[atna]` is the natural follow-up when a site requires it.
- **The FHIR AuditEvent feed** (RESTful ATNA, ITI-20 FHIR option).
- **Encrypting the data at rest** (`audit_queue.db`, caches).
- **Webhook over mutual TLS**: this would need an HTTP server other than `tiny_http`.
- **The legacy non-BCP195 cipher suite.**

## Testing

All of the following are machine-independent.

- **`xml.rs`**: one golden test per event type (stable participants, fixed
  clock). Add `quick-xml` as a dev-dependency to check that every message is
  well-formed and that escaping holds. Patient names with `<&"'`, umlauts and
  ideographic PN components must round-trip.
- **`syslog.rs`**: PRI, BOM, octet-count prefix, and a multi-byte message whose
  length is counted in octets, not chars.
- **`queue.rs`** (temp directory):
  - push, peek, ack;
  - restart persistence (reopen the DB);
  - cap overflow drops the oldest rows and counts them;
  - an unacked row is re-sent after a simulated mid-batch connection drop.
- **`sender.rs`**: an in-test rustls TLS server on `127.0.0.1:0` with an
  rcgen CA, a server identity and a client identity (the plan 23 pattern). Cases:
  - messages arrive framed correctly and in order;
  - a server requiring a client certificate rejects a sender without one;
  - the backlog drains after the server comes up late.
- **`otlp.rs` and the OTLP transport:** a `tiny_http` server on
  `127.0.0.1:0` serves `/v1/logs`, and its requests are decoded with
  `opentelemetry-proto`. Check that:
  - the body is the same XML the syslog path would send;
  - the attributes, the severity mapping and the timestamp are right;
  - trace and span IDs appear only when the row has them;
  - rows are acknowledged after a 200;
  - rows stay queued after a 503, and also after a 200 that reports
    `rejected_log_records > 0`;
  - the backlog drains once the server recovers.
- **Bus separation:** with plan 86's filters set to `error`, an emitted audit
  event still reaches the queue. Nothing in `src/audit/` depends on the
  `tracing` subscriber.
- **`AuditingBackend`** (the fake backend from `caching_backend/tests.rs`):
  - 1 200 single-instance retrieves of one study give two messages (decision 5);
  - two studies give two study objects;
  - `Drop` flushes;
  - a cache hit through `CachingBackend` over the decorator emits nothing.
- **`atna_connection_policy`**: the matrix of connection kind × TLS × identity.
- **Pinned expiry**: an rcgen certificate with `not_after` in the past is
  rejected even though it is pinned.
- **C-MOVE SCP over TLS** (only if §3 lands): `#[ignore]`d against dcmtk
  `movescu +tls`, with the same rcgen material.

**Manual (user):**

- **Settings page**: Test button against a TLS syslog ARR. Any `syslog-ng`
  with a `network(transport("tls"))` source and `peer-verify(required-trusted)`
  will do. A Gazelle ATNA simulator is closer to Connectathon.
- **Backlog banner**: stop the ARR, browse, query and retrieve, restart the ARR,
  and check that the backlog drains and Stop/Start appear.
- **ATNA mode**: a plain DIMSE connection is refused with the message naming the
  setting; mutual TLS still works; the webhook is not opened; the C-MOVE SCP
  rejects a non-TLS `movescu`.
- **Export**: run an anonymizer export and check in the ARR that the source
  Patient ID appears there and nowhere in the run report.
- **OTLP transport**: an OTel Collector with an `otlp` receiver (mutual TLS)
  and a syslog exporter over TLS toward the same `syslog-ng` ARR. Check that
  the messages arrive framed like the ones sent directly. With plan 86's span
  export on, an audit record in the collector carries the trace ID of the
  retrieve that caused it.
- **Validation**: send a sample of every event type through the Gazelle EVS
  validator ("DICOM audit messages") before claiming conformance.

## Suggested order

1. `src/audit/` (event, XML, syslog, queue, sender) plus settings and the Test
   button. This is useful on its own and testable end to end.
2. Application Activity, Security Alerts and Export, which are few call sites.
3. `AuditingBackend` and the wire-level query events.
4. The ITI-19 tightening: the outbound gate, the pinned-certificate expiry
   check, and the webhook off in ATNA mode.
5. The C-MOVE SCP over TLS, gated on the dicom-ul check. It is independent of
   steps 6 and 7: a blocked step 5 holds up nothing else.
6. The OTLP transport (decision 11), after plan 86 step 3 has provided
   `otlp::http_client` and `otlp_endpoint_policy`. The syslog transports do
   not depend on plan 86 and can ship before it.
7. Documentation and the Integration Statement.

This order is interleaved with plan 86. See
[plan 86 §6, Cross-plan order](plan-86-tracing-otlp.md#6-cross-plan-order-plans-70-and-86).
In particular, step 3 is best done in the same pass as plan 86 step 2 (spans
on the same wire functions). The queue in step 1 creates its trace and span
columns from the start, even though they stay empty until plan 86 step 3.
