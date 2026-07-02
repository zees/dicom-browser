
# TLS Certificate Handling for DIMSE and DICOMWeb

This application implements a unified, app-local trust model and diagnostics flow for both DICOMWeb (HTTPS) and DIMSE (TLS) connections. The same approach is suitable for DICOM brokers or any application with multiple client/server backends.

## 1. Trust Store

- **Location:** `<config_dir>/trusted_certs.pem`
- **Format:** PEM bundle (multiple certificates, append-only)
- **Purpose:** Stores user-trusted server certificates (leaf or chain) for both DIMSE and DICOMWeb.
- **Deduplication:** Not enforced by default (optional improvement: deduplicate by fingerprint).

## 2. Certificate Retrieval and Diagnostics

- On connection failure due to certificate issues (unknown issuer, self-signed, etc.), the app:
  - Initiates a diagnostics flow using a custom `rustls` verifier to collect the presented server certificate chain without enforcing trust.
  - Extracts and displays certificate metadata:
    - Subject, Issuer, Validity (NotBefore/NotAfter)
    - Subject Alternative Names (SANs: DNS/IP/URI/EMAIL)
    - SHA-256 fingerprint
    - Self-signed status

## 3. User Trust Flow

- The user is prompted with a dialog showing certificate details and can:
  - **Trust & reconnect:** The certificate is appended to `trusted_certs.pem` and the connection is retried.
  - **Cancel:** No changes are made.

## 4. Certificate Usage

- **DIMSE (TLS):**
  - Uses `dicom-ul` with `rustls` for TLS.
  - Builds a `rustls` client config with roots from both the system and `trusted_certs.pem`.
  - Performs server name (hostname) verification.
  - Optionally supports client certificate authentication (mutual TLS) if configured.

- **DICOMWeb (HTTPS):**
  - Uses `reqwest` HTTP client.
  - Injects extra root certificates from `trusted_certs.pem` into the HTTP client.
  - Handles certificate errors and triggers the same diagnostics/trust flow as DIMSE.

## 5. Implementation Highlights

- All trust and certificate logic is centralized in `src/backend/tls.rs`.
- Both DIMSE and DICOMWeb backends call shared helpers for:
  - Loading/saving trusted certificates
  - Building TLS client configs
  - Running diagnostics and parsing certificate info
- The UI trust dialog and retry logic are shared across both protocols.

## 6. Mutual TLS (Client Certificate Authentication)

- The client can be configured to present a certificate and private key during the TLS handshake.
- The server must be set up to request and validate client certificates for mutual TLS.

## 7. Reuse in DICOM Broker/Other Backends

- The same trust store, diagnostics, and trust flow can be reused for any client or server backend.
- For a DICOM broker, both inbound (server) and outbound (client) connections should use the same certificate management and diagnostics logic.

---

**References:**

- Trust/certificate logic: `src/backend/tls.rs`  
- DIMSE backend: `src/backend/dimse.rs`  
- DICOMWeb backend: `src/backend/dicomweb.rs`  
- UI/UX: `src/ui/connection_settings_dialog.rs`

---
