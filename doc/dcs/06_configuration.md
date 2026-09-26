# 6 Configuration

## 6.1 General Configuration Parameters

The browser stores connection history in `connections.toml` and application settings in `settings.toml` in the platform configuration directory (`~/.config/dicom_browser/` on Linux, `%APPDATA%\dicom_browser\` on Windows). Configuration is managed through the graphical user interface.

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Log level | `log_level` | string | `"info"` | `"error"`, `"warn"`, `"info"`, `"debug"`, `"trace"` (in `settings.toml`) |

## 6.2 Configuration of DIMSE Services

DIMSE connections are stored as entries in the `connections` array in `connections.toml` with `type = "dimse"`.

### 6.2.1 Verification Service Configuration

Uses the same association parameters as all DIMSE services (see 6.2.7).

### 6.2.5 Storage Service Configuration

Uses the same association parameters as all DIMSE services (see 6.2.7). No separate storage-specific settings.

### 6.2.7 Query/Retrieve Service Configuration

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Remote address | `address` | string | — | `AET@host:port` or `dimses://AET@host:port` |
| Connection name | `name` | string | — | Optional human-readable label |
| Calling AE title | `calling_ae_title` | string | `"DICOM_BROWSER"` | AE title used for outbound associations |
| Retrieve method | `retrieve_method` | string | `"c_get"` | `"c_get"` or `"c_move"` |
| Retrieve mode | `retrieve_mode` | string | `"series_get"` | `"series_get"` (series level where a whole series is needed) or `"parallel_instance_get"` (instance level, in parallel). Applies to C-GET and C-MOVE despite the names; see 5.2.7.3 and 5.2.7.5 |
| C-MOVE AE title | `move_aet` | string | (calling AET) | Local AE title advertised to SCP as C-MOVE destination |
| C-MOVE port | `move_port` | integer | (derived from AET) | Local TCP port for the transient C-MOVE SCP listener |
| Connection timeout | `connection_timeout_secs` | integer | `10` | TCP connect and association establishment timeout |
| Response timeout | `response_timeout_secs` | integer | `0` | Read timeout for DIMSE responses (0 = no timeout) |
| Max PDU length | `max_pdu_length` | integer | `65536` | Maximum PDU receive size in bytes |
| Transfer PDU length | `transfer_pdu_length` | integer | `0` | Max PDU size for retrieval associations (0 = use `max_pdu_length`) |
| Max associations | `max_associations` | integer | `10` | Max concurrent outbound associations (default 100 per UI display, stored as 10) |
| C-STORE batch size | `cstore_chunk_size` | integer | `25` | Max C-STORE operations sent per association in Trans-Move direct sends |
| JWT token | `jwt_token` | string | — | Bearer token for User Identity Negotiation |
| Use TLS | `use_tls` | bool | `false` | Enable DICOM-TLS on outbound associations |
| TLS server name | `tls_server_name` | string | — | SNI hostname for DICOM-TLS (derived from address host when absent) |
| Client certificate | `tls_client_cert` | string | — | Path to a PEM certificate chain (leaf first) presented for mutual TLS |
| Client key | `tls_client_key` | string | — | Path to the PEM private key for `tls_client_cert` (absent = key is in the certificate file) |

Client certificates are stored as file paths; no key material is written to `connections.toml`. Only unencrypted PKCS#8, PKCS#1 and SEC1 keys are accepted. Convert a PKCS#12 archive with `openssl pkcs12 -in id.pfx -nodes -out id.pem` and an encrypted key with `openssl pkcs8 -topk8 -nocrypt -in key.pem -out key-nocrypt.pem`.

## 6.3 Configuration of DICOM Web Services

DICOMWeb connections are stored as entries in the `connections` array in `connections.toml` with `type = "dicom_web"`.

| Parameter | Config Key | Type | Default | Description |
|-----------|------------|------|---------|-------------|
| Base URL | `address` | string | — | Base URL of the DICOMWeb server (e.g. `https://pacs.example.org/wado`) |
| Connection name | `name` | string | — | Optional human-readable label |
| JWT token | `jwt_token` | string | — | Bearer token for `Authorization: Bearer` header |
| Client certificate | `tls_client_cert` | string | — | Path to a PEM certificate chain (leaf first) presented for mutual TLS |
| Client key | `tls_client_key` | string | — | Path to the PEM private key for `tls_client_cert` (absent = key is in the certificate file) |
| Instance encoding | `instance_encoding` | `part10` \| `json` | `part10` | How instances travel on WADO-RS retrieve and STOW-RS store: Part-10 (`application/dicom`) or DICOM JSON metadata + bulk data. `part10` is not written to the file. |

The same two client-certificate keys are accepted for FHIR connections, and follow the same rules as for DIMSE (see 6.2): paths only, unencrypted PEM keys only. A client certificate is presented only when the server requests one, so configuring it is harmless against servers that do not.

TLS configuration (certificate trust) is managed globally via the in-application certificate trust workflow, which stores trusted PEM certificates in `~/.config/dicom_browser/trusted_certs.pem`.

## 6.4 Configuration of Media Storage Service

Not implemented.

## 6.5 Configuration of Real-Time Video Service

Not implemented.

## 6.6 Configuration of Audit Trail – Syslog

Not implemented. Logging is performed to a file in `~/.config/dicom_browser/logs/` and to stdout via the `simplelog` / `log` framework. Log entries include timestamps, log level, operation name, peer address, and relevant UIDs.
