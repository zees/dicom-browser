# Plan 24 — Windows certificate store as a client-identity source

Status: **planned** (not started).

## Context

[Plan 23](plan-23-dimse-mutual-tls.md) gave DIMSE, DICOMweb and FHIR mutual TLS with
the identity read from PEM files, configured as paths in `connections.toml`. That
works, but it fits the target deployment badly.

Client certificates in this setting come from a **central PKI with a fixed
expiration**, auto-enrolled into the Windows certificate store (`CurrentUser\My`).
Two problems follow:

1. **The key may not be extractable at all.** Certificate templates control
   exportability ("Allow private key to be exported"), and it is commonly left off
   — by default on several templates and by deliberate hardening. When it is off,
   no PEM can be produced from that certificate, and the feature from plan 23
   simply cannot be used. This is independent of smart cards; a plain software key
   in the store is just as locked.
2. **Renewal.** Even where the key *is* exportable, every renewal cycle means
   someone re-exports the certificate on every workstation. It is per-machine,
   recurring, and fails silently — the user just starts seeing handshake errors.

Reading the identity from the store solves both: the key never has to leave the OS,
and if the identity is matched by **subject + issuer rather than thumbprint**,
auto-enrolment replaces the certificate in place and the application follows it
across renewal with no user or admin action.

**User decisions:**

1. **Build it, and accept the platform asymmetry.** Clinical deployments are
   overwhelmingly Windows; Linux is the ~1% case and its users are far better
   equipped to manage PEM files. The asymmetry is a disadvantage for Linux, not for
   the solution. It also costs the Linux build nothing — the new dependencies are
   `[target.'cfg(windows)'.dependencies]`, so a Linux compile never sees them.
2. **PKCS#12 import is dropped, not deferred.** It was the cheap alternative while
   file-based identity was the only mechanism. With the store path on Windows, and
   with Linux clients enrolling via CSR/certmonger and holding PEM already, `.pfx`
   import has no remaining constituency. Revisit only if it turns out Linux boxes
   are actually provisioned by an admin handing over a `.pfx`.

Note that the exportability question above is *not* a gate on this work. It was,
while key access was the only justification; now that renewal ergonomics is an
independent reason, this is worth building either way.

## How it works

Two separable pieces, easy to conflate:

- **Selecting** a certificate: `CryptUIDlgSelectCertificateFromStore` (the standard
  Windows "Select a Certificate" dialog), exposed through the `windows` crate. It is
  a blocking modal Win32 dialog — but so is `rfd::FileDialog::pick_file()`, which the
  settings dialog already calls straight from an egui closure. No new class of problem.
- **Using** it: because the key may be non-exportable, signing must be delegated to
  the OS. rustls supports this without any `dangerous()` escape hatch:
  `ClientConfig::with_client_cert_resolver(Arc<dyn ResolvesClientCert>)`, where the
  resolver returns a `CertifiedKey` holding an `Arc<dyn SigningKey>` — an interface,
  not raw key bytes. `rustls-cng` implements that trait over CNG (`NCryptSignHash`).

Server-certificate verification is **untouched**: the pinned-then-webpki verifier in
[verifier.rs](../backend/tls/verifier.rs) keeps working exactly as it does. Only the
source of the client's signature changes.

## Step 0 — verify the external assumption

Confirm `rustls-cng` works against **rustls 0.23** with the **aws-lc-rs** provider we
use. The whole approach rests on this one dependency. If it does not fit, the
fallback is to implement `SigningKey`/`Signer` directly over `NCryptSignHash` via
`windows-rs` — more work, but bounded and well-understood. Settle this before
writing anything else.

## Changes

### 1. Config — [connections.rs](../config/connections.rs)

Add **one** optional field per connection type, alongside the existing
`tls_client_cert` / `tls_client_key`:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub tls_client_store: Option<WindowsStoreIdentity>,

pub struct WindowsStoreIdentity {
    pub subject: String,
    pub issuer: String,
    #[serde(default)]
    pub location: StoreLocation, // CurrentUser (default) | LocalMachine
}
```

**Precedence:** `tls_client_store` wins when set; otherwise the PEM path is used.
Documented, and made obvious in the UI by showing one or the other.

This is deliberately *additive* rather than an enum over identity sources. An enum
would be tidier in the abstract, but it forces a migration of a config file users
already have, and TOML tagging (`#[serde(untagged)]` or an explicit tag) is the
fragile part of serde. Additive means zero migration and zero rollback hazard. The
cost is a documented precedence rule, which is cheap.

**Config files roam.** A profile configured on Windows may be opened on Linux. On
non-Windows, a present `tls_client_store` is ignored with a single `warn!` and the
PEM path (if any) is used instead. It must never be silently dropped on save — the
field round-trips regardless of platform.

### 2. Identity plumbing — [identity.rs](../backend/tls/identity.rs), [verifier.rs](../backend/tls/verifier.rs)

`ClientIdentity` currently holds a cert chain plus a `PrivateKeyDer`. It becomes a
two-variant enum:

```rust
pub enum ClientIdentity {
    Pem { cert_chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static> },
    #[cfg(windows)]
    Resolver(Arc<dyn ResolvesClientCert>),
}
```

and `build_pinned_client_config` matches: `Pem` → `.with_client_auth_cert(...)` as
today, `Resolver` → `.with_client_cert_resolver(...)`.

Because plan 23 funnelled both DIMSE ([assoc.rs](../backend/dimse/assoc.rs)) and the
HTTP backends ([http.rs](../backend/dicomweb/http.rs)) through that single builder,
this is one change at one chokepoint — the abstraction is already in the right place.

Rejected alternative: unify on a resolver for both variants (PEM would build a
`CertifiedKey` via `any_supported_type`). Cleaner in principle, but it rewrites the
working PEM path for no user-visible gain.

### 3. Store access — `src/backend/tls/windows_store.rs` (`#[cfg(windows)]`)

- `resolve(identity: &WindowsStoreIdentity) -> Result<Arc<dyn ResolvesClientCert>, String>`
  - Open the store (`CurrentUser\My` / `LocalMachine\My`).
  - Filter candidates by subject **and** issuer.
  - Among the matches, take the one with the latest `not_after` that is currently
    valid. **This is the renewal-following behaviour** — the whole point of the plan.
  - Build the chain: leaf plus any intermediates resolvable from the CA/Root stores,
    so servers needing the full chain get it.
  - Wrap the key handle in `CngSigningKey`.
  - Distinguish the failure modes in the error text: no match at all, matches but all
    expired, match without an accessible private key.
- `pick() -> Option<WindowsStoreIdentity>` — the picker dialog, returning the chosen
  certificate's subject and issuer (not its thumbprint).
- `describe(identity) -> Result<CertInfo, String>` — mirrors `describe_client_identity`
  so the settings dialog can show which certificate currently matches and when it
  expires.

### 4. UI — [connection_settings_dialog.rs](../ui/connection_settings_dialog.rs)

- Windows: a **Select from Windows store…** button next to the existing **Browse…**,
  on the same rows added in plan 23. Choosing one clears the other; the ✖ clears both.
- When a store identity is configured, show the matched certificate's subject and
  expiry, plus a short note that it follows renewal automatically.
- Reuse the existing path-keyed cache so the store is not queried every frame.
- Non-Windows: if `tls_client_store` is set, show it greyed with "configured on
  Windows; this machine uses the certificate file" — visible, not silently ignored.

### 5. Expiry warning (both identity sources, both platforms)

Cheap and directly aimed at the failure mode a fixed-lifetime PKI creates:

- The dialog already parses and displays `not_after`. Style it as a warning within 30
  days of expiry and as an error once expired.
- Add an "expired" case to `dimse_client_cert_hint` and its HTTP equivalent, so a
  rejected handshake says the certificate expired rather than the generic "server
  rejected the client certificate".

Worth doing for the PEM path too, so it is carried here rather than split out.

### 6. Documentation

- [06_configuration.md](../../doc/dcs/06_configuration.md): the new key, its shape,
  and the precedence rule.
- [08_security.md](../../doc/dcs/08_security.md) §8.4.2: client-certificate sources;
  state explicitly that with a store identity the private key never leaves the OS and
  may be non-exportable.
- [main_window.md](../../doc/main_window.md): the new button and the renewal note.
- Document the Windows/Linux asymmetry plainly in both places rather than burying it.

## Out of scope

- **PKCS#12 import** — dropped (see decision 2), not deferred.
- **macOS Keychain** — not a target platform, and not buildable or testable by the
  current maintainer. Recorded here because it is *structurally feasible* and this
  plan's design does not foreclose it:

  - Same shape as Windows. A Keychain certificate-plus-key pair is a `SecIdentity`;
    `SecKeyCreateSignature` signs without exposing key material, exactly as
    `NCryptSignHash` does. The `security-framework` crate provides mature bindings and
    is already an indirect dependency (`rustls-native-certs` uses it on macOS). It
    would slot in as a third module behind the same
    `ClientIdentity::Resolver` variant from §2 — no new abstraction.
  - **The real gap:** no mature `rustls-cng` equivalent for the Security framework is
    known to exist (verify before relying on this). Expect to hand-write the
    `SigningKey`/`Signer` adapter over `SecKey`, mapping rustls `SignatureScheme` to
    `SecKeyAlgorithm` (`ECDSA_NISTP256_SHA256` → `…ECDSASignatureMessageX962SHA256`,
    `RSA_PSS_SHA256` → the PSS message variant, etc. — the `Message` variants hash for
    you, which is what rustls wants). Bounded, roughly a couple hundred lines, but it
    is the whole reason macOS costs more than Windows.
  - **Picker:** `SFChooseIdentityPanel` exists but is Objective-C and AppKit-bound. The
    in-app egui list noted under Risks is the better route here, not a fallback.
  - **Keychain ACL prompts** are the macOS-specific trap: using a private key prompts
    the user, and the "Always Allow" grant is bound to the application's code
    signature, so an unsigned or changed binary re-prompts. This makes the
    per-connection `ClientConfig` caching a *prerequisite*, not an optimization, and
    argues for proper code signing (needed for notarization regardless).
  - The rationale transfers: MDM (Jamf/Intune) with a SCEP profile deploys and
    silently renews certificates into the Keychain, so the renewal-follows-
    automatically argument that justifies this plan holds identically.

  Not worth writing speculatively — this is code that fails in ways only a real
  machine reveals (ACL behaviour, algorithm negotiation against live servers). It
  wants a Mac in CI or a contributor who runs one.
- **Smart cards / TPM keys with a PIN policy.** The same CNG path is expected to
  work, but this plan neither designs for nor tests it. If prompting turns out to be
  per-signature, the per-connection `ClientConfig` caching noted in plan 23 §4 becomes
  a prerequisite rather than an optimization — ten concurrent C-STORE associations
  would otherwise mean ten PIN prompts. Non-issue for the software keys targeted here.
- Enrolment itself. The application consumes certificates; it never requests them.

## Testing

The valuable seam is machine-independent. Certificate *selection* is a pure function
over candidate metadata, so it is testable on any platform:

- **Unit, cross-platform**: given a candidate list of (subject, issuer, not_before,
  not_after), pick the newest currently-valid match. Cases: exact match; several
  matches → newest `not_after` wins; all expired → error naming expiry; not-yet-valid
  excluded; issuer differs → no match. Same pattern as `redirect_stays_on_host` in
  plan 23 §8.
- **Unit, cross-platform**: config precedence (store beats PEM) and round-trip of
  `tls_client_store` through TOML on a non-Windows build.
- **`#[cfg(windows)]` + `#[ignore]`**: end-to-end against a certificate placed in the
  store by the test's documented setup (`New-SelfSignedCertificate`), following the
  established opt-in pattern.
- **Manual acceptance — the one that proves the rationale**: with a store identity
  configured and working, issue a *second* certificate with the same subject and
  issuer and a later expiry, and confirm the application starts using it with no
  reconfiguration. If that does not work, the plan has not delivered its main benefit.
- **Manual**: the picker dialog; a Windows-configured profile opened on Linux.

## Risks

- **`rustls-cng` / rustls 0.23 compatibility** — retired by step 0, before other work.
- **`CryptUIDlgSelectCertificateFromStore` is a legacy API.** Still shipped and
  exposed by `windows-rs`, but if it proves awkward the fallback is cheap: we can
  already enumerate the store, so the picker becomes an in-app egui list. Arguably
  nicer anyway — it stays theme-consistent and avoids a modal that blocks the render
  loop.
- **Subject/issuer matching is looser than a thumbprint.** Two certificates with the
  same subject and issuer are treated as the same identity, which is exactly what
  makes renewal transparent, and exactly what makes it wrong if a site deliberately
  issues distinct concurrent certificates with identical names. Surfacing the matched
  certificate's expiry in the dialog is what makes this visible.
