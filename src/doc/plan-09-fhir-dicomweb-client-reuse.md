# Plan 09 — Reuse a single DICOMweb backend for FHIR retrieval

Status: **implemented** (✅, §3 including the §5.1 unit test; §6 follow-up not done). Backend-layer fix, no UI or public-API surface change.

The FHIR backend does not retrieve pixel data itself — it delegates every
retrieval to a DICOMweb endpoint discovered via `ImagingStudy.endpoint`. Today it
constructs a **throwaway `DicomwebBackend` on every retrieval call**, which rebuilds
the whole HTTP/TLS client each time. This plan makes it build the client **once per
endpoint** and reuse it, matching the lifecycle of a direct DICOMweb connection.

See also `plan-07-plugin-backends.md` (backend trait) and
`plan-08-layering-assessment.md` (`backend/` owns IO/networking).

---

## 1. Problem

A direct **DICOMweb** connection is created once and its `reqwest::Client` is reused
for every query and retrieval. A **FHIR** connection builds a brand-new
`DicomwebBackend` — and therefore a brand-new HTTP client — on *every* retrieval,
so retrieval through FHIR is markedly slower than through DICOMweb even when both
ultimately hit the same WADO-RS server.

Evidence — every FHIR retrieval entry point opens with a fresh construction:

| Entry point | File:line | First line |
|---|---|---|
| `get_instance_object` | [fhir/mod.rs:848](../backend/fhir/mod.rs#L848) | `let backend = self.dicomweb_for_study(...)?;` |
| `get_instance_object_until` | [fhir/mod.rs:865](../backend/fhir/mod.rs#L865) | `let backend = self.dicomweb_for_study(...)?;` |
| `get_series_objects` | [fhir/mod.rs:881](../backend/fhir/mod.rs#L881) | `let backend = self.dicomweb_for_study(...)?;` |

[`dicomweb_for_study`](../backend/fhir/mod.rs#L346-L374) resolves the endpoint URL
(cached in `endpoint_cache`) and then unconditionally calls
`DicomwebBackend::new(...)` — a new backend **every call**.

---

## 2. Root cause

`DicomwebBackend::new` ([dicomweb/mod.rs:70](../backend/dicomweb/mod.rs#L70)) calls
`build_http_client`, which calls `tls::build_rustls_client_config_owned()`. That
path is expensive and is paid on **every** FHIR retrieval:

- **`rustls_native_certs::load_native_certs()`** ([tls.rs:159](../backend/tls.rs#L159))
  enumerates the **entire OS root certificate store** — slow on Windows.
- Builds a `WebPkiServerVerifier` over all those roots ([tls.rs:167](../backend/tls.rs#L167)).
- The resulting client starts with an **empty connection pool**, so the next
  WADO-RS GET pays a full TCP connect + TLS handshake with **no keep-alive reuse**.

By contrast, a direct `DicomwebBackend` pays this once at connect; retrievals reuse
`self.client` and its **warm** pooled connections (parallel series retrieval clones
`self.client` at [dicomweb/mod.rs:512](../backend/dicomweb/mod.rs#L512), sharing the
same warm pool).

| Cost | Direct DICOMweb | FHIR-delegated (today) |
|---|---|---|
| OS root store load | once, at connect | **every retrieval** |
| rustls verifier build | once | **every retrieval** |
| TCP + TLS handshake | reused (keep-alive) | **cold pool, full handshake each time** |
| Endpoint-resolution GET | n/a | once per study (already cached) |

The endpoint-resolution FHIR round-trip and the `FhirBackend`'s own long-lived
`self.client` (used for FHIR queries) are **not** the recurring drag — the recurring
drag is rebuilding the DICOMweb HTTP/TLS client on every retrieval.

---

## 3. Fix — cache the `DicomwebBackend` by resolved endpoint URL

Give `FhirBackend` a cache of constructed DICOMweb backends keyed by **resolved
endpoint URL** (not by StudyInstanceUID — several studies commonly share one
endpoint, so keying by URL yields one warm client per endpoint and maximises
connection reuse). `dicomweb_for_study` returns the cached instance, building it
only on first use of each endpoint.

### 3.1 Add the cache field

`FhirBackend` ([fhir/mod.rs:36-48](../backend/fhir/mod.rs#L36-L48)):

```rust
use std::sync::Arc;

pub struct FhirBackend {
    // ... existing fields ...
    /// Resolved DICOMweb base URL per StudyInstanceUID.
    endpoint_cache: Mutex<HashMap<String, String>>,
    /// One reusable DICOMweb backend per resolved endpoint URL, so the HTTP/TLS
    /// client (and its warm connection pool) is built once per endpoint instead
    /// of once per retrieval.
    dicomweb_cache: Mutex<HashMap<String, Arc<DicomwebBackend>>>,
    // ...
}
```

Initialise `dicomweb_cache: Mutex::new(HashMap::new())` in
[`FhirBackend::new`](../backend/fhir/mod.rs#L51-L61).

### 3.2 Return a cached `Arc<DicomwebBackend>`

Change [`dicomweb_for_study`](../backend/fhir/mod.rs#L346-L374) to resolve the URL
(as today), then look up / populate `dicomweb_cache` by that URL:

```rust
fn dicomweb_for_study(
    &self,
    study_instance_uid: &str,
) -> Result<Arc<DicomwebBackend>, BackendError> {
    // ...resolve `url` exactly as today (endpoint_cache → refresh_study_cache)...

    let mut cache = self.dicomweb_cache.lock().expect("dicomweb cache poisoned");
    if let Some(backend) = cache.get(&url) {
        return Ok(Arc::clone(backend));
    }
    let backend = Arc::new(DicomwebBackend::new(DicomWebConfig {
        name: None,
        address: url.clone(),
        jwt_token: self.jwt_token.clone(),
        query_on_connect: true,
    }));
    cache.insert(url, Arc::clone(&backend));
    Ok(backend)
}
```

The three call sites need no change: `Arc<DicomwebBackend>` derefs to
`DicomwebBackend`, so `backend.get_instance_object(...)` etc. still compile.

> Keep the lock held only around the map get/insert. `DicomwebBackend::new` is now
> called at most once per endpoint, so doing it under the lock is acceptable; if we
> want to avoid holding the lock across the (one-time) client build, use an
> `entry`-with-`get_or_insert` on a second pass or a double-checked pattern. Not
> required for correctness.

### 3.3 That's the whole functional change

`DicomwebBackend` is already `Send + Sync` (`base_url: String`, `client: Client`),
and `DicomBackend: Send + Sync` ([backend/mod.rs:290](../backend/mod.rs#L290)), so an
`Arc<DicomwebBackend>` is safe to share across the worker threads that
`get_series_objects` spawns. No change to `DicomwebBackend` itself.

---

## 4. Cache lifecycle / invalidation

- **Keying:** by endpoint URL string, so studies sharing an endpoint share one warm
  client. `endpoint_cache` (StudyInstanceUID → URL) stays as the resolver;
  `dicomweb_cache` (URL → backend) is the new reuse layer.
- **Token/config:** `jwt_token` is fixed for the life of a `FhirBackend`, so a cached
  backend never goes stale w.r.t. auth. A new connection = a new `FhirBackend` = a
  fresh cache, so config edits are already picked up.
- **Growth:** bounded by the number of distinct DICOMweb endpoints a FHIR server
  advertises (typically one, or a small handful). No eviction needed.
- **Failure:** if `refresh_study_cache` can't resolve an endpoint, behaviour is
  unchanged — the same `no usable DICOMweb endpoint` error
  ([fhir/mod.rs:363-365](../backend/fhir/mod.rs#L363-L365)).

---

## 5. Verification

1. **Unit-ish:** call `dicomweb_for_study` twice for the same study (and for two
   studies sharing an endpoint) and assert the returned `Arc`s point at the same
   allocation (`Arc::ptr_eq`), proving one client is reused.
2. **Manual / `verify` skill:** connect a FHIR source, retrieve one instance, then
   retrieve a second from the same study/endpoint. With `RUST_LOG=debug`, the
   `[TLS] loaded N system root certificate(s)` line ([tls.rs:166](../backend/tls.rs#L166))
   should appear **once per endpoint**, not once per retrieval; the second retrieval
   should be visibly faster (warm keep-alive connection).
3. Retrieval correctness (single instance, `..._until`, full series) unchanged —
   same WADO-RS paths, only the client lifetime differs.

---

## 6. Optional follow-up — process-wide TLS config cache

Even with §3, the **first** client per endpoint (plus the `FhirBackend`'s own FHIR
client, every DIMSE association, and each `echo`/`query_capabilities` probe) still
re-runs `load_native_certs()` + verifier build independently. A `OnceLock<Arc<ClientConfig>>`
in `tls.rs` that memoises `build_pinned_client_config()` for the process would remove
that cost everywhere, not just on the FHIR retrieval path.

Caveat: it would need an explicit reset hook when the user imports/clears trusted
certs (`import_pem_data` / `clear_trusted_certs`), since the pinned-fingerprint set
feeds into the config. Out of scope for this plan; noted so §3 isn't mistaken for the
complete story.

---

## 7. Summary of edits

| # | File | Change | Status |
|---|---|---|---|
| 1 | `backend/fhir/mod.rs` | add `dicomweb_cache: Mutex<HashMap<String, Arc<DicomwebBackend>>>` field + init | ✅ |
| 2 | `backend/fhir/mod.rs` | `dicomweb_for_study` → returns cached `Arc<DicomwebBackend>` | ✅ |
| 3 | `backend/fhir/mod.rs` | `use std::sync::Arc;` | ✅ |
| 4 | (optional) `backend/tls.rs` | memoise `ClientConfig` process-wide + reset on cert import/clear | ⬜ |
