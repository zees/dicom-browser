# 6 Configuration

## 6.1 General Configuration Parameters

The browser stores connections in `connections.toml` and application settings in `settings.toml`, both in the platform configuration directory (`~/.config/dicom_browser/` on Linux, `%APPDATA%\dicom_browser\` on Windows). Configuration is managed through the graphical user interface.

Global settings (in `settings.toml`) that affect DICOM behaviour:

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Log level | `log_level` | string | `"info"` | `"error"`, `"warn"`, `"info"`, `"debug"`, `"trace"` |
| C-FIND character set | `cfind_charset` | string | ISO_IR 192 | Specific Character Set declared in C-FIND identifiers: ISO_IR 192, 100, 101, 144, or none (see 1.7) |
| Query check-in | `query_checkin_secs` | integer | `10` | How long a query may run before the UI asks whether to keep waiting. A query is never cancelled without the user's consent. `0` never asks |
| Archive tree cache | `archive_tree_cache` | bool | `true` | Site-wide switch for remembering remote archive trees (8.7.3). Turning it off deletes what is stored |
| Archive tree cache size / age | `archive_tree_cache_mb`, `archive_tree_max_age_hours` | integer | `256`, `24` | Size cap, and the time after which a remembered tree is fully re-queried |
| FHIR webhook port | `webhook_bind_port` | integer | `9090` | Local port of the FHIR rest-hook listener (8.3) |
| Download layout | `download_store_layout` | string | `patient_study_series` | Folder layout for the tree's "Download…" action |

Optional export of diagnostics (log records and spans) to an OpenTelemetry collector, in the `[telemetry]` table of `settings.toml` (Settings → Telemetry). Like the log level, a change takes effect at the next start. It carries diagnostics only, never audit messages (see 8.7.4):

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Collector | `otlp_endpoint` | string | — | Base URL of an OTLP/HTTP (protobuf) receiver, e.g. `https://otel.site.example:4318`. Records go to `/v1/logs` and `/v1/traces` under it. Must be `https://`; plain `http://` is accepted only for `localhost`. Unset: nothing is exported |
| Export log records / spans | `export_logs`, `export_traces` | bool | `true`, `true` | Which signals are sent |
| Level | `level` | string | `"info"` | Level for the application's own records; dicom-rs at Warn and other libraries at Error, as in the log file |
| Client certificate / key | `tls_client_cert`, `tls_client_key` | string | — | PEM files for mutual TLS toward the collector, as for connections |
| HTTP headers | `headers` | table | — | Extra headers on every export request (e.g. a tenant or API key). Stored in plain text |

Connection settings common to DIMSE, DICOMweb, FHIR and file system connections:

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Connection name | `name` | string | — | Optional human-readable label |
| Query on connect | `query_on_connect` | bool | `true` | Run a study query as soon as a tab connects |
| Default query | `default_query` | string | — | Patient name/ID pre-filled into the first query |
| Send-only | `send_only` | bool | `false` | A Trans-Move destination only; not offered for browsing (DIMSE, DICOMweb, file system) |
| Archive cache | `archive_cache` | string | `remember_and_update` | `remember_and_update`, `probe_state_only` (no patient data on disk), or `off` (DIMSE, DICOMweb, FHIR; see 8.7.3) |

## 6.2 Configuration of DIMSE Services

DIMSE connections are stored as entries in the `connections` array in `connections.toml` with `type = "dimse"`. All DIMSE services share the association parameters below; there are no service-specific settings.

### 6.2.1 Verification Service Configuration

Uses the common DIMSE parameters (6.2.7).

### 6.2.2 Modality Worklist Service Configuration

Not applicable.

### 6.2.3 Modality Performed Procedure Step Service Configuration

Not applicable.

### 6.2.4 Unified Procedure Step Service Configuration

Not applicable.

### 6.2.5 Storage Service Configuration

Uses the common DIMSE parameters (6.2.7). `cstore_chunk_size` and `max_associations` control Trans-Move batching (5.2.5.1).

### 6.2.6 Storage Commitment Service Configuration

Not applicable.

### 6.2.7 Query/Retrieve Service Configuration

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Remote address | `address` | string | — | `AET@host:port` or `dimses://AET@host:port` |
| Calling AE title | `calling_ae_title` | string | `"DICOM_BROWSER"` | AE title used for outbound associations |
| Retrieve method | `retrieve_method` | string | `"c_get"` | `"c_get"` or `"c_move"` |
| Retrieve mode | `retrieve_mode` | string | `"series_get"` | `"series_get"` (series level where a whole series is needed) or `"parallel_instance_get"` (instance level, in parallel). Applies to C-GET and C-MOVE despite the names; see 5.2.7.3 and 5.2.7.5 |
| C-MOVE AE title | `move_aet` | string | (calling AET) | Local AE title sent as Move Destination and used by the transient SCP |
| C-MOVE port | `move_port` | integer | (derived) | Local TCP port of the transient C-MOVE SCP. If unset, `<port>` from a C-MOVE AE title of the form `RET<port>`, else `11112` |
| Connection timeout | `connection_timeout_secs` | integer | `10` | TCP connect, association establishment, and write timeout |
| Response timeout | `response_timeout_secs` | integer | `0` | Read timeout for DIMSE responses (0 = no timeout) |
| Max PDU length | `max_pdu_length` | integer | `262144` | Maximum PDU receive size in bytes |
| Transfer PDU length | `transfer_pdu_length` | integer | `0` | Max PDU receive size for C-GET/C-MOVE associations and the transient SCP (0 = use `max_pdu_length`) |
| Max associations | `max_associations` | integer | `10` | Max concurrent outbound associations per connection |
| C-STORE batch size | `cstore_chunk_size` | integer | `25` | Max C-STORE operations per association in Trans-Move direct sends |
| JWT token | `jwt_token` | string | — | Token for User Identity Negotiation |
| Use TLS | `use_tls` | bool | `false` | Enable DICOM-TLS on outbound associations (also implied by a `dimses://` address). With a client certificate, the transient C-MOVE SCP also accepts DICOM-TLS, presenting that certificate (8.3) |
| TLS server name | `tls_server_name` | string | — | SNI hostname for DICOM-TLS (derived from address host when absent) |
| Client certificate | `tls_client_cert` | string | — | Path to a PEM certificate chain (leaf first) presented for mutual TLS |
| Client key | `tls_client_key` | string | — | Path to the PEM private key for `tls_client_cert` (absent = key is in the certificate file) |

Client certificates are stored as file paths; no key material is written to `connections.toml`. Only unencrypted PKCS#8, PKCS#1 and SEC1 keys are accepted. Convert a PKCS#12 archive with `openssl pkcs12 -in id.pfx -nodes -out id.pem` and an encrypted key with `openssl pkcs8 -topk8 -nocrypt -in key.pem -out key-nocrypt.pem`.

The destination AE title of a C-MOVE Push (5.2.7.5.1) is entered for each transfer, not stored.

## 6.3 Configuration of DICOM Web Services

DICOMweb connections are stored as entries in the `connections` array in `connections.toml` with `type = "dicom_web"`.

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Base URL | `address` | string | — | Base URL of the DICOMweb server (e.g. `https://pacs.example.org/wado`) |
| JWT token | `jwt_token` | string | — | Bearer token for `Authorization: Bearer` header |
| Client certificate | `tls_client_cert` | string | — | Path to a PEM certificate chain (leaf first) presented for mutual TLS |
| Client key | `tls_client_key` | string | — | Path to the PEM private key for `tls_client_cert` (absent = key is in the certificate file) |
| Instance encoding | `instance_encoding` | `part10` \| `json` | `part10` | How instances travel on WADO-RS retrieve and STOW-RS store: Part-10 (`application/dicom`) or DICOM JSON metadata + bulk data. `part10` is not written to the file. |
| Change poll interval | `change_poll_secs` | integer | `30` | Seconds between change-feed polls (5.3.4.2). `0` disables polling. Has no effect unless the server advertises a feed |

FHIR connections (`type = "fhir"`) accept `address`, `jwt_token`, `tls_client_cert` and `tls_client_key` with the same meaning. They also accept `webhook_callback_url`, the URL the FHIR server should call for rest-hook notifications (default `http://localhost:{webhook_bind_port}`). The credentials are reused for the DICOMweb endpoint the FHIR server names (8.6).

The client-certificate keys follow the same rules as for DIMSE (6.2): paths only, and unencrypted PEM keys only. A client certificate is presented only when the server requests one, so configuring it is harmless against servers that do not.

Certificate trust is managed globally through the in-application certificate trust workflow, which stores trusted PEM certificates in `trusted_certs.pem` in the configuration directory.

The destination URL of a SEND-RS Push (5.3.2.5) is entered for each transfer, not stored.

## 6.4 Configuration of Media Storage Service

Not applicable (no Media Storage Application Profile, see 1.4). File system connections (`type = "file_system"`) have two settings:

- `store_layout`: `flat`, `patient`, or `patient_study_series` (default). The folder layout in which received instances are written.
- `watch`: `off`, `native` (default), or polling. Whether to track changes made to the folder by other programs.

## 6.5 Configuration of Real-Time Video Service

Not implemented.

## 6.6 Configuration of Audit Trail – Syslog

The audit trail (IHE ATNA, see 8.4.6 and the IHE Integration Statement) is configured in the `[atna]` table of `settings.toml` (Settings → ATNA / Audit). Changes apply when the dialog is applied, without a restart. While ATNA mode is on, every change is itself audited (Security Configuration), and switching the mode on or off is audited as Audit Recording Started or Stopped.

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| ATNA mode | `enabled` | bool | `false` | Record an audit trail, and admit only mutually authenticated TLS connections (8.4.2). Off: no audit message is written |
| Transport | `transport` | string | `"tls"` | `"tls"` (syslog over TLS, RFC 5425), `"udp"` (syslog over UDP, RFC 5426, unprotected) or `"otlp"` (OTLP/HTTP to an OpenTelemetry collector; not an IHE transport, see the Integration Statement) |
| Repository host / port | `arr_host`, `arr_port` | string, integer | —, `6514` | Audit Record Repository for the syslog transports. The page proposes 6514 for TLS and 514 for UDP |
| Collector endpoint | `otlp_endpoint` | string | — | Base URL of the collector for `"otlp"`; records go to `/v1/logs` under it. Must be `https://`, even for `localhost`. Independent of `[telemetry]` (6.1) |
| Client certificate / key | `tls_client_cert`, `tls_client_key` | string | — | PEM identity presented to the repository or collector, with the same rules as for connections (6.2.7). Required for `"tls"` and `"otlp"` |
| Audit source ID | `audit_source_id` | string | workstation name | AuditSourceIdentification/@AuditSourceID |
| Enterprise site ID | `enterprise_site_id` | string | — | AuditSourceIdentification/@AuditEnterpriseSiteID |
| Syslog MSGID | `msgid` | string | `"IHE+RFC-3881"` | MSGID of every syslog message, as ITI TF-2 prescribes; configurable for repositories that expect another value |
| Queue limit | `queue_cap` | integer | `100000` | Messages kept while the repository is unreachable. Beyond it the oldest are dropped, and the drop is reported in the trail once the repository is reachable |
| Audit viewing | `audit_viewing` | bool | `false` | Reserved: viewing is not audited yet |

Messages wait in `audit_queue.db` in the configuration directory until the repository has them (8.7.3). The settings page has a **Test** button that sends one Application Activity message with the settings as entered, without going through the queue, and shows the state of the running audit trail. The status bar shows an *Audit* badge while ATNA mode is on: grey when all is well, orange while messages wait for an unreachable repository, red once any were dropped.

The application log is separate from the audit trail. It is written to a file in the `logs/` folder of the configuration directory through the `tracing` framework (debug builds also echo warnings to stderr). The `RUST_LOG` environment variable, when set, replaces the configured log level with a per-target filter (e.g. `RUST_LOG=dicom_ul=debug`). Log entries include timestamps, log level, operation name, peer address, and relevant UIDs. They are not in the PS3.15 audit message format, are never sent to the audit repository, and are not filtered into or out of the audit trail by the log level. With a collector configured (6.1, `[telemetry]`), the same records and the operation spans are also exported over OTLP/HTTP; the export is best-effort and drops records when the collector cannot keep up.
