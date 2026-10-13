# 8 Security

## 8.1 Introduction

The DICOM Browser supports encrypted transport for all network connections using TLS. DICOM-TLS (PS3.15) is supported for DIMSE connections; HTTPS is supported for DICOMweb connections. Both use the `rustls` library (memory-safe Rust, no OpenSSL). Mutual TLS (client certificate authentication) is supported per connection for DIMSE, DICOMweb and FHIR. The transient C-MOVE SCP and the FHIR webhook listener accept plain connections only (8.3).

Optional JWT Bearer token authentication can be configured per-connection: for DIMSE via User Identity Negotiation (PS3.7 D.3.3.7), and for DICOMweb via HTTP `Authorization: Bearer` headers.

## 8.2 External Network Requirements

- The browser and its peers must be reachable over TCP/IP.
- For DICOM-TLS: the server's certificate must be trusted by the browser's certificate store (OS trust store plus the user-managed `trusted_certs.pem` bundle).
- For DICOM-TLS with mutual authentication: the client certificate and its private key must be available to the browser as PEM files, and the issuing CA must be trusted by the peer.
- For HTTPS: standard PKI trust chains apply; custom CA certificates can be added via the in-application trust workflow.
- No time synchronization (NTP) requirement is enforced by the browser.

## 8.3 TCP Port Configuration

By default, the browser listens only on a loopback port used to hand files to an already running instance (Windows only; ephemeral port on 127.0.0.1, protected by a random token). Two listeners on all interfaces (`0.0.0.0`) are opened only when the corresponding feature is in use:

| Interface | Bound to | Port | When open | Configurable |
|-----------|----------|------|-----------|--------------|
| Transient C-MOVE SCP (DICOM, plain TCP) | `0.0.0.0` | `move_port`, else derived from `move_aet` (`RET<port>`), else 11112 | While a DIMSE connection with `retrieve_method = "c_move"` is open | Yes (`move_port`, `move_aet`) |
| FHIR rest-hook listener (HTTP, plain) | `0.0.0.0` | `webhook_bind_port` (default 9090) | While at least one FHIR subscription is monitored | Yes (`webhook_bind_port`) |
| Single-instance IPC (Windows) | `127.0.0.1` | ephemeral | Always | No |
| All outbound connections | — | Peer's port | — | Via address field |

Neither network listener uses TLS or authenticates the caller. They should only be reachable from the peers that need them (the PACS that performs the C-MOVE, and the FHIR server that sends notifications).

## 8.4 DICOM Security Profiles Support

### 8.4.1 Secure Use and User Identity Profiles

When a `jwt_token` is configured for a DIMSE connection, the browser includes a User Identity sub-item with `IdentityType = 5 (JWT)` in the A-ASSOCIATE-RQ for every outbound association. The token is stored in plain text in `connections.toml` (8.7.3). When no token is configured, no User Identity sub-item is sent.

The transient C-MOVE SCP does not perform User Identity validation on inbound associations.

### 8.4.2 Secure Transport Connection Profiles

The browser supports the following PS3.15 Annex B profiles for DIMSE connections:

| Profile | Support |
|---------|---------|
| Basic TLS Secure Transport Connection Profile | Yes |
| TLS 1.3 Secure Transport Connection Profile | Yes |
| AES TLS Secure Transport Connection Profile | Yes (via TLS 1.2 cipher negotiation) |

**TLS implementation:** `rustls` library.

**Protocol versions:** TLS 1.2 and TLS 1.3 are both offered; the server selects.

**Cipher suites:** Delegated to `rustls` defaults; known-weak suites (RC4, 3DES, NULL cipher, anonymous cipher) are not offered.

**Certificate verification:** Server certificates are verified against the OS native trust store combined with the user-managed PEM bundle (`~/.config/dicom_browser/trusted_certs.pem`). Certificates can be imported via the in-application trust workflow, which fetches the server's certificate chain, shows the leaf certificate's details, and adds it to the PEM bundle on user confirmation.

**Client certificates:** Supported per connection (mutual TLS). When `tls_client_cert` is configured, the browser presents that certificate chain whenever the peer sends a TLS CertificateRequest. The certificate chain is read from a PEM file (leaf first); the private key is read from `tls_client_key`, or from the certificate file itself when that setting is absent. Only unencrypted PKCS#8, PKCS#1 and SEC1 keys are accepted — encrypted keys and PKCS#12 (`.pfx`/`.p12`) archives must be converted to PEM first. The configuration stores file paths only; no key material is written to `connections.toml`.

### 8.4.3 Media Storage Security Profiles

Not implemented.

### 8.4.4 Attribute Confidentiality Profiles

The anonymizer implements the **Basic Application Level Confidentiality Profile** (PS3.15 Annex E) with the options listed in 1.6. It processes each instance in this order:

1. **Private attributes:** removed, or kept only for the safe private blocks of Table E.3.10-1 (*Retain Safe Private*).
2. **Profile actions:** the Table E.1-1 actions (`X`, `Z`, `D`, `U`, `K`, and the option columns) are applied recursively, sequences included.
3. **UIDs:** every remaining UID is replaced with `2.25.` + a hash of the original and a seed, unless *Retain UIDs* is selected. The seed is random per job, or entered by the user so that repeated jobs map UIDs the same way. The mapping is consistent within a job, so references between the de-identified objects (e.g. an RT Structure Set and its images) stay intact.
4. **Dates:** DA/DT values follow the profile table (removed or emptied), are kept (*Retain Longitudinal Full Dates*), or are all shifted by one offset for the whole job (*Modified Dates*). The offset is either fixed, chosen so the earliest Study Date lands on a given date, or random within a bound. TM values are not shifted.
5. **Identity:** Patient's Name, Patient ID, Birth Date and Other Patient IDs are replaced as configured, and user-defined rules are applied.
6. **Defacing** (*Clean Recognizable Visual Features*, when configured): a cut plane and a dental block, positioned by the operator in patient coordinates per frame of reference (or carried over rigid Spatial Registrations in the job), remove the face. Single-frame images with Image Position, Image Orientation and Pixel Spacing have their stored pixels in the removed region set to air and are written in Explicit VR Little Endian; RT Structure Set contours are cut with a polygon difference; Segmentation frames have the removed voxels cleared. Images without plane geometry must be left out or explicitly written unmasked; enhanced multi-frame images are refused. Defaced images and Segmentations get Recognizable Visual Features (0028,0302) = `NO`; defaced objects add code `113102` when the Basic Profile is claimed. *Retain UIDs* is not allowed with defacing.
7. **Provenance:** Patient Identity Removed (0012,0062), De-identification Method (0012,0063) and De-identification Method Code Sequence (0012,0064) are written (9.1.4). Original Attributes Sequence (0400,0561) is removed.
8. **File meta:** the file meta group is updated to the new SOP Instance UID. Source Application Entity Title and the private information fields are removed.

If the chosen settings deviate from the Basic Profile in a way no option covers (e.g. keeping all private attributes or the real birth date), Patient Identity Removed is set to `NO`. The code sequence is then omitted, and the method text names what was kept.

**Not supported:** removal of burned-in annotations (*Clean Pixel Data*), *Clean Graphics*, *Clean Structured Content* and *Clean Descriptors*. *Clean Recognizable Visual Features* covers the face only (not ears or other features), and whether it is gone is the operator's judgement of the preview. Structured content is treated as ordinary attributes. The output is not certified and must be reviewed before release.

### 8.4.5 Digital Signature Profiles

Not implemented.

### 8.4.6 Additional DICOM Security Profiles

Not implemented. In particular, the Audit Trail Message Format Profile and the Audit Trail Message Transmission Profiles (syslog) are not supported (see 6.6).

## 8.5 User Identity Negotiation Support

### 8.5.1 Association Initiation

When `jwt_token` is configured for a DIMSE connection, the browser includes a User Identity Request sub-item (`IdentityType = 5, JWT`) in every A-ASSOCIATE-RQ, with *Positive-response-requested* = 0; a server response is neither requested nor checked. When no token is configured, no User Identity sub-item is included.

### 8.5.2 Association Acceptance

The transient C-MOVE SCP does not examine User Identity sub-items in inbound A-ASSOCIATE-RQ PDUs.

## 8.6 Web Services Security Features

- HTTPS (TLS 1.2/1.3 via `rustls`) is supported for all DICOMweb connections.
- HTTP Bearer token authentication is supported per-connection. When `jwt_token` is configured, all DICOMweb requests include an `Authorization: Bearer <token>` header.
- Certificate trust for HTTPS uses the same combined OS + user-managed PEM bundle as DIMSE-TLS.
- Client certificates (mutual TLS) are supported per connection for DICOMweb and FHIR. When `tls_client_cert` is configured, the certificate is presented whenever the server sends a TLS CertificateRequest; it is never sent to a server that does not ask for one. The PEM format restrictions listed in 8.4.2 apply equally here.
- A client configured with a certificate follows redirects only within the host of the request it came from. A cross-host redirect is not followed, so neither the client certificate nor the bearer token is presented to a host the original request did not name.
- A FHIR connection's credentials — bearer token and client certificate — are reused for the DICOMweb endpoint discovered through `ImagingStudy.endpoint`, and for FHIR subscription and webhook requests.
- The FHIR rest-hook listener (8.3) accepts notifications over plain HTTP without authentication. The resource carried in a notification is shown in the updates panel as delivered, without being checked against the server. Anyone who can reach the port can therefore post notifications that will be displayed. Retrieving images still goes to the configured server with the connection's own credentials.
- CORS headers are not required; the browser is a desktop application.

## 8.7 Other Security Features

### 8.7.1 Media Storage Security

Not applicable (media services not implemented).

### 8.7.2 Network Security

No AE title or IP allowlisting. The browser connects only to explicitly configured peers. The transient C-MOVE SCP and the FHIR webhook listener accept connections from any remote address (8.3).

No firewall rules are configured by the browser; port access control is the responsibility of the operating system and network infrastructure.

### 8.7.3 Data at Rest

The browser keeps the following data in the configuration directory. The directory is not encrypted, and access control is left to the operating system account:

| File | Content | Contains PHI |
|------|---------|--------------|
| `connections.toml` | Connection settings, **including JWT tokens in plain text**. Client-certificate settings are file paths only | Credentials |
| `filesystem_cache.db` | Metadata index of local folders | Yes |
| `archive_tree.db` | Remembered patient/study trees of remote archives, so a reconnect can paint at once. Controlled per connection (`archive_cache`, 6.1) and globally (`archive_tree_cache`). With `probe_state_only` or `off`, no patient data is stored | Yes (unless disabled) |
| `series_preview.db` | Series thumbnails (derived from pixel data) and series metadata | Yes |
| `rt_bundle_cache.db` | Header attributes of RT Plan, RT Structure Set and RT Dose objects | Yes |
| `recent_items.db`, `workspaces/` | Recently opened items and saved workspaces (UIDs, labels) | Yes |
| `logs/` | Operation logs with peer addresses and UIDs; at `debug`/`trace` level also attribute values | Possibly |
| `trusted_certs.pem` | Trusted server certificates | No |

Retrieved instances are not otherwise written to disk, except for temporary folders used for exports, which are cleaned up afterwards. Files are only kept permanently where the user asks for them (Trans-Move, Download, ZIP, anonymizer).

### 8.7.4 Other Security Features

The browser logs all outbound association events, DIMSE commands, and HTTP requests with the peer address and relevant UIDs at the configured log level. Deletion (5.3.4.1, and deleting local files) always requires explicit confirmation in the UI.
