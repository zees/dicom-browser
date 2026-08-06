# Plan 23 — Mutual TLS (client certificate) for DIMSE, DICOMweb and FHIR

Status: **implemented** (✅, 2026-08-03; awaiting manual GUI verification).

Two deviations from the plan as originally written:

1. `EchoState::CertPrompt` now boxes its `Connection` — the two new
   `DimseConfig` fields pushed the enum past clippy's `large_enum_variant`
   threshold.
2. **DICOMweb and FHIR were pulled in rather than deferred** (see §8 below).
   The plan listed them as a follow-up on the theory that HTTPS mTLS was a
   separate concern; it isn't. Client-certificate authentication is a TLS-layer
   mechanism, identical whether the payload is HTTP or DIMSE PDUs, and an
   HTTPS server can request a certificate exactly as an SCP can. Leaving the
   HTTP backends unable to answer a `CertificateRequest` would have been an
   arbitrary gap.

## Context — current state

Outgoing DIMSE-over-TLS works, but the client never presents an identity:

- [verifier.rs](../backend/tls/verifier.rs) `build_pinned_client_config()` builds the
  rustls `ClientConfig` used by every TLS DIMSE association (and, via
  `build_rustls_client_config_owned`, by the DICOMweb/FHIR reqwest client). It ends
  with `.with_no_client_auth()` — this is the gap.
- [assoc.rs](../backend/dimse/assoc.rs) `establish_dimse_assoc()` passes the config to
  `dicom-ul`'s `ClientAssociationOptions::tls_config(Arc<ClientConfig>)` and
  `establish_with_tls()`. Because dicom-ul takes the *whole* rustls config, client
  auth needs **no dicom-ul changes** — rustls presents the certificate automatically
  when the server sends a CertificateRequest, if the config carries one.
- [connections.rs](../config/connections.rs) `DimseConfig` has `use_tls` and
  `tls_server_name`, but no client-identity fields.
- Server-cert trust (pinning + system roots, `trusted_certs.pem`) is a separate,
  already-working mechanism and stays untouched.

Against a server that *requires* peer certificates (dcm4chee-arc with client-auth
enabled, dcmtk `storescp +tls … --require-peer-cert`, PS3.15 BCP 195 Secure Transport
profiles as commonly deployed), the handshake currently fails with a fatal alert —
`certificate required` (TLS 1.3) or `handshake failure` / `bad certificate` (TLS 1.2)
— surfaced only as a generic association error.

**Platform note:** everything below is pure-Rust rustls (aws-lc-rs provider already in
use), file-path based PEM. Identical behaviour on Windows and Linux; no OpenSSL, no OS
keystore dependency.

## Decisions (defaults chosen, flag if you disagree)

1. **Per-connection identity, stored as file paths.** Two new `DimseConfig` fields:
   `tls_client_cert: Option<String>` (PEM certificate chain, leaf first) and
   `tls_client_key: Option<String>` (PEM private key; may be omitted when the key is
   in the cert file — combined PEM). `connections.toml` stores only paths, never key
   material, consistent with the `trusted_certs.pem` approach.
2. **Formats: PEM with unencrypted key** (PKCS#8, PKCS#1/RSA, SEC1/EC — exactly
   what `rustls_pemfile::private_key` parses). Encrypted keys and PKCS#12 (`.pfx`,
   the form Windows admins usually hand out) are rejected with an error that names the
   `openssl pkcs12 -in id.pfx -nodes -out id.pem` conversion. **PKCS#12 import was
   subsequently dropped, not deferred** — see [plan 24](plan-24-windows-cert-store.md):
   Windows clients read their identity from the certificate store instead, and Linux
   clients enrolled in the same PKI hold PEM already.
3. **DIMSE only in v1.** The builder change makes DICOMweb/FHIR mTLS nearly free
   (reqwest consumes the same config), but UI + config wiring for those backends is a
   follow-up.
4. **No global fallback identity.** Only per-connection; a global default can be added
   later if several connections share one cert.

## Changes

### 1. New module — `src/backend/tls/identity.rs`

- `pub struct ClientIdentity { cert_chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static> }`
- `pub fn load_client_identity(cert_path: &str, key_path: Option<&str>) -> Result<ClientIdentity, String>`
  - Read cert file, parse all certs via `rustls_pemfile::certs` (chain order as in
    file, leaf first). Empty → error naming the path.
  - Key from `key_path` if set, else from the cert file (combined PEM), via
    `rustls_pemfile::private_key`. `None` → error; detect `ENCRYPTED PRIVATE KEY` /
    `Proc-Type: 4,ENCRYPTED` markers and emit the "encrypted keys unsupported,
    convert with openssl" message; detect PKCS#12 magic (`0x30 0x82` + not
    PEM/absent `-----BEGIN`) → ".pfx/.p12 not supported, convert to PEM".
  - `debug!` the loaded identity subject (reuse
    [diagnostics.rs](../backend/tls/diagnostics.rs) `parse_cert_info` on the leaf).
- Optional helper `pub fn describe_client_identity(cert_path) -> Result<CertInfo, String>`
  for the settings dialog (subject + expiry shown next to the picker).
- Export from [tls/mod.rs](../backend/tls/mod.rs).

### 2. Builder — [verifier.rs](../backend/tls/verifier.rs)

- `build_pinned_client_config(identity: Option<ClientIdentity>)`:
  replace the unconditional `.with_no_client_auth()` with
  `.with_client_auth_cert(identity.cert_chain, identity.key)` when present
  (maps its `rustls::Error` — bad key/cert mismatch — into the `String` error).
- Public signatures become `build_rustls_client_config(identity: Option<ClientIdentity>)`
  and `build_rustls_client_config_owned(identity: Option<ClientIdentity>)`.
  Existing callers ([dicomweb/http.rs](../backend/dicomweb/http.rs)) pass `None`.

### 3. Config — [connections.rs](../config/connections.rs)

- `DimseConfig`: add the two fields with
  `#[serde(default, skip_serializing_if = "Option::is_none")]` (old TOML files load
  unchanged); extend `Default` and the derive-based `PartialEq` picks them up
  automatically.

### 4. Association — [assoc.rs](../backend/dimse/assoc.rs)

- In `establish_dimse_assoc`, TLS branch: when `config.tls_client_cert` is set
  (trimmed, non-empty), `load_client_identity(...)` — failure is a **Permanent**
  `EstablishError` carrying the path and parse error (retrying won't fix a bad file).
  Pass the result into `build_rustls_client_config`.
- Note: identity is loaded per association. Fine for v1 (files are tiny); if the
  parallel C-STORE/C-GET sharding makes this noisy, cache
  `Arc<ClientConfig>` per (connection, mtime) later — do not prematurely build that.

### 5. Diagnostics — [diagnostics.rs](../backend/tls/diagnostics.rs)

- New `pub fn looks_like_client_cert_required(message: &str) -> bool` matching
  `certificate required`, `handshake failure`, `access denied`, `bad certificate`
  (rustls surfaces the peer's fatal alert as `AlertReceived(...)` text).
- In the TLS-failure path of `establish_dimse_assoc`, when this matches **and** no
  client cert is configured, append a hint to the error:
  `" — server may require a client certificate (mutual TLS); configure one in connection settings"`.
  (Mirrors the existing `dimse_tls_mismatch_hint` pattern.)

### 6. UI — [connection_settings_dialog.rs](../ui/connection_settings_dialog.rs)

- Buffer fields `tls_client_cert` / `tls_client_key: String`; init/apply alongside
  `tls_server_name` (empty string ↔ `None`).
- In the DIMSE TLS section (shown when *Use TLS* is checked): two rows
  "Client certificate (PEM)" and "Client key (PEM, optional)" — text field + `Browse…`
  button using the already-present `rfd::FileDialog` (filters `pem`, `crt`, `key`).
- Below the picker, when a cert path is set: call `describe_client_identity` and show
  subject + `not_after` on success, or the load error in the existing warning style.
  Cache the result keyed by path string — do **not** re-read the file every frame
  (immediate mode).
- The existing C-ECHO test button already exercises the full handshake, so it doubles
  as the mTLS test — no new button.

### 7. Documentation — `doc/`

- Extend the connection-settings section of the user docs (TLS subsection): what the
  two fields are, accepted formats, the openssl one-liner for `.pfx` conversion.
- The conformance statement stated outright that mTLS was unsupported, in three
  places: [08_security.md](../../doc/dcs/08_security.md) §8.1, §8.4.2 *Client
  certificates* and §8.6. All corrected.

### 8. HTTP backends — DICOMweb and FHIR

Same mechanism, one layer up: reqwest consumes the very `ClientConfig` built in
step 2 via `use_preconfigured_tls`, so no new TLS code is involved.

- `DicomWebConfig` and `FhirConfig` get the same two path fields, same serde
  defaults.
- New `HttpAuth` in [http.rs](../backend/dicomweb/http.rs) bundles the bearer
  token with the certificate paths, replacing the bare `token: Option<&str>`
  that was threaded through the FHIR subscription helpers, `MonitoredSub` and
  `fhir_state`. They travel together — a server demanding one commonly demands
  the other — and `build_http_client(timeout, &HttpAuth)` needs both.
- `FhirBackend` stores the `HttpAuth` so the DICOMweb backend it spawns for an
  endpoint discovered via `ImagingStudy.endpoint` inherits the credentials, as
  it already did for the token alone.
- **Redirect safeguard** (no DIMSE analogue): a reqwest `Client` presents its
  certificate on every connection it opens, including redirect targets. A DIMSE
  association only ever reaches the host you named. Clients carrying an identity
  therefore get a custom `redirect::Policy` that stops at a cross-host redirect,
  so neither the certificate nor the bearer token reaches a host the request did
  not name. The decision is factored into `redirect_stays_on_host` because
  reqwest's `Attempt` cannot be constructed outside its crate.
- A client-certificate load failure is logged at `error!` and the request
  proceeds without it — `build_http_client` returns a bare `Client`, and a
  `Result` cascade across its twelve call sites is not worth it for a
  misconfiguration the settings dialog already flags as you type.
- The UI fields are unconditional for DICOMweb/FHIR (TLS comes from the URL
  scheme) rather than gated behind a checkbox like DIMSE's.

## Out of scope (explicitly)

- **Incoming C-MOVE store listener** ([cmove.rs](../backend/dimse/cmove.rs)) stays
  plain TCP. TLS there is a *server*-side feature (our own cert + optionally
  verifying the pushing SCP) — separate plan if ever needed.
- Encrypted private keys.
- PKCS#12 import — **dropped**, see decision 2 above and
  [plan 24](plan-24-windows-cert-store.md).
- OS keystores — moved to [plan 24](plan-24-windows-cert-store.md) (Windows CNG).
  macOS Keychain is not planned (not a target platform); its feasibility is assessed
  in that plan's out-of-scope section.
- The cert-diagnostics probe (`fetch_server_certificate`) keeps `with_no_client_auth`
  — it only needs the server chain, which it collects before any post-handshake abort.

## Testing

- **Unit** (machine-independent, in `identity.rs`): add `rcgen` as a dev-dependency
  and generate throwaway identities in the tests — no fixture paths, no keys in the
  repo. Cases: cert+key separate files; combined PEM; key file missing key → error;
  encrypted-key marker → conversion-hint error; garbage file → error. Plus a
  `build_rustls_client_config(Some(identity))` smoke test.
- **E2E `#[ignore]`d** (pattern: `cstore_shard_against_storescp` in
  [cstore.rs](../backend/dimse/cstore.rs)): C-ECHO against
  `storescp +tls key cert +cf ca --require-peer-cert` with an rcgen-generated CA +
  server + client identity written to a temp dir; assert success with identity
  configured and handshake failure without. `#[ignore = "requires dcmtk storescp on PATH"]`.
- **Unit, HTTP side** (in `http.rs`): blank paths/tokens count as absent; an
  unreadable certificate surfaces as `Some(Err(_))`; `HttpAuth::from(&config)`
  carries both kinds of credential; and `redirect_stays_on_host` follows
  same-host redirects (including a differing port or letter case) but refuses a
  different host, a subdomain, and an empty history.
- **Manual (user)**: connection settings round-trip (save, reopen, paths persist)
  for all three connection kinds; C-ECHO test button against an mTLS-requiring
  server; error hint text when the cert field is left empty against that same
  server; Echo/Query Capabilities against an mTLS-requiring DICOMweb server.
