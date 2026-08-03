# 8 Security

## 8.1 Introduction

The DICOM Browser supports encrypted transport for all network connections using TLS. DICOM-TLS (PS3.15) is supported for DIMSE connections; HTTPS is supported for DICOMWeb connections. Both use the `rustls` library (memory-safe Rust, no OpenSSL). Mutual TLS (client certificate authentication) is supported per connection for DIMSE, DICOMWeb and FHIR.

Optional JWT Bearer token authentication can be configured per-connection: for DIMSE via User Identity Negotiation (PS3.7 D.3.3.7), and for DICOMWeb via HTTP `Authorization: Bearer` headers.

## 8.2 External Network Requirements

- The browser and its peers must be reachable over TCP/IP.
- For DICOM-TLS: the server's certificate must be trusted by the browser's certificate store (OS trust store plus the user-managed `trusted_certs.pem` bundle).
- For DICOM-TLS with mutual authentication: the client certificate and its private key must be available to the browser as PEM files, and the issuing CA must be trusted by the peer.
- For HTTPS: standard PKI trust chains apply; custom CA certificates can be added via the in-application trust workflow.
- No time synchronization (NTP) requirement is enforced by the browser.

## 8.3 TCP Port Configuration

The browser does not listen on any port by default. The transient C-MOVE SCP listener uses a port derived from the C-MOVE AE title or configured explicitly via `move_port`. All other connections are outbound.

| Interface | Port | Configurable |
|-----------|------|--------------|
| Transient C-MOVE SCP listener | Derived from `move_aet` or `move_port` | Yes (`move_port`) |
| All outbound connections | Peer's port | Via address field |

## 8.4 DICOM Security Profiles Support

### 8.4.1 Secure Use and User Identity Profiles

When a `jwt_token` is configured for a DIMSE connection, the browser includes a User Identity sub-item with `IdentityType = 5 (JWT)` in the A-ASSOCIATE-RQ for every outbound association. When no token is configured, no User Identity sub-item is sent.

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

Not implemented. The DICOM Browser does not de-identify datasets.

### 8.4.5 Digital Signature Profiles

Not implemented.

### 8.4.6 Additional DICOM Security Profiles

Not implemented.

## 8.5 User Identity Negotiation Support

### 8.5.1 Association Initiation

When `jwt_token` is configured for a DIMSE connection, the browser includes a User Identity Request sub-item (`IdentityType = 5, JWT`) in every A-ASSOCIATE-RQ. The positive response field is not validated. When no token is configured, no User Identity sub-item is included.

### 8.5.2 Association Acceptance

The transient C-MOVE SCP does not examine User Identity sub-items in inbound A-ASSOCIATE-RQ PDUs.

## 8.6 Web Services Security Features

- HTTPS (TLS 1.2/1.3 via `rustls`) is supported for all DICOMWeb connections.
- HTTP Bearer token authentication is supported per-connection. When `jwt_token` is configured, all DICOMWeb requests include an `Authorization: Bearer <token>` header.
- Certificate trust for HTTPS uses the same combined OS + user-managed PEM bundle as DIMSE-TLS.
- Client certificates (mutual TLS) are supported per connection for DICOMWeb and FHIR. When `tls_client_cert` is configured, the certificate is presented whenever the server sends a TLS CertificateRequest; it is never sent to a server that does not ask for one. The PEM format restrictions listed in 8.4.2 apply equally here.
- A client configured with a certificate follows redirects only within the host of the request it came from. A cross-host redirect is not followed, so neither the client certificate nor the bearer token is presented to a host the original request did not name.
- A FHIR connection's credentials — bearer token and client certificate — are reused for the DICOMWeb endpoint discovered through `ImagingStudy.endpoint`, and for FHIR subscription and webhook requests.
- CORS headers are not required; the browser is a desktop application.

## 8.7 Other Security Features

### 8.7.1 Media Storage Security

Not applicable (media services not implemented).

### 8.7.2 Network Security

No AE title or IP allowlisting. The browser connects only to explicitly configured peers. The transient C-MOVE SCP accepts connections from any remote address.

No firewall rules are configured by the browser; port access control is the responsibility of the operating system and network infrastructure.

### 8.7.3 Other Security Features

The browser logs all outbound association events, DIMSE commands, and HTTP requests with the peer address and relevant UIDs at the configured log level.
