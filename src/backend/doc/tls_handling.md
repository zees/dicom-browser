# TLS Handling in DICOM Browser

This document summarizes the TLS model used by this application and the implementation status.

## Scope

The browser supports two remote transport stacks:

- DICOMWeb over HTTPS via reqwest.
- DIMSE over TLS via dicom-ul + rustls.

Both stacks now share one app-local trust model and one diagnostics approach for certificate issues.

## Trust Model

### Sources of trust

At runtime, TLS trust roots are built from:

1. Native system certificates (via rustls-native-certs).
2. App-local extra certificates from trusted_certs.pem in the app config directory.

This keeps behavior portable and avoids requiring system-level certificate installation.

### Persistent storage

- File: trusted_certs.pem
- Location: <config_dir>/trusted_certs.pem
- Multiple PEM certificates can be appended.

## Runtime TLS Integration

### DICOMWeb (HTTPS)

- HTTP clients are created with timeout + app-local additional root certs.
- If a server chain is not trusted, request errors are surfaced as normal backend errors.

### DIMSE (TLS)

- DIMSE uses dicom-ul with sync-tls feature enabled.
- Association setup chooses plain or TLS depending on config/address.
- TLS path uses rustls client config built from system + app-local roots.

## Certificate Diagnostics Flow

A dedicated diagnostics flow is available for certificate verification failures.

### Trigger

When an error looks certificate-related (e.g. unknown issuer/self-signed/invalid peer certificate), diagnostics are attempted.

### Diagnostic collection

For diagnostics only, a temporary rustls verifier collects server certificates without enforcing verification.

Important: this mode is used only to inspect server certificates and present decision data to the user.

### Extracted metadata

From the collected leaf certificate, the app extracts:

- Subject
- Issuer
- NotBefore / NotAfter
- SAN values (DNS/IP/URI/EMAIL where available)
- SHA-256 fingerprint
- Self-signed indication (Subject == Issuer)

### User decision

The UI presents a certificate trust dialog with warning text and certificate details.

Actions:

- Trust & reconnect: leaf certificate is appended to trusted_certs.pem and connection is retried.
- Cancel: no trust is persisted.

## What Was Implemented So Far

1. Shared TLS utilities moved into backend module:
   - src/backend/tls.rs
2. Unified trust-store helpers:
   - count, import PEM, import DER, clear
3. Unified certificate diagnostics helpers:
   - detect likely certificate errors
   - collect certificate from HTTPS endpoint
   - collect certificate from DIMSE endpoint
   - parse certificate info and fingerprint
4. DICOMWeb wired to shared trust roots.
5. DIMSE wired to TLS associations with shared trust roots.
6. Connection settings Echo flow wired to diagnostics + trust-and-retry.
7. App-wide backend error handling wired so normal connect/query failures can open the same trust dialog.

## Operational Notes

- The trust store currently appends certificates and does not deduplicate by fingerprint.
- The current trust action stores the collected leaf certificate.
- This implementation is designed for portability and hackathon usability, not for enterprise PKI lifecycle management.

## Next Improvements (Optional)

- Deduplicate trusted_certs.pem by fingerprint.
- Offer chain element selection (leaf vs intermediate) in dialog.
- Add per-connection trust pinning policy if needed.
