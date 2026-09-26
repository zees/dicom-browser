# Plan 49 — DICOM JSON instance encoding for the DICOMweb backend

## Context

The DICOMweb backend already speaks `application/dicom+json` for **queries**
(QIDO-RS, `send_json_query`) and SEND-RS status, but every **instance transfer**
is binary Part-10:

- Retrieve: `fetch_instance_bytes` ([mod.rs](../backend/dicomweb/mod.rs)) sends
  `Accept: application/dicom`, strips the first multipart part
  (`first_multipart_body`, [json.rs](../backend/dicomweb/json.rs)) and parses it
  with `OpenFileOptions`. Used by `get_instance_object`,
  `get_instance_object_until`, `get_instance_objects` (and, through the trait
  defaults, `get_instance` / `get_instance_files`).
- Store: `stow_rs_attempt` POSTs
  `multipart/related; type="application/dicom"` with one Part-10 part. Used by
  `store_instance` / `store_instance_object` via `stow_rs_bytes` (retry ladder,
  `StoreGate`).

**Goal:** a per-connection setting that switches instance transfer to the PS3.18
*metadata + bulk data* representation — `application/dicom+json` for the
attributes, bulk data (pixel data and other large binary values) as separate
`BulkDataURI` resources/parts. Use case: servers or proxies that do not serve or
accept `application/dicom` (some cloud/gateway front ends), and servers where
retrieving `/metadata` alone is much cheaper than the whole instance.

### What `dicom-json` 0.10 gives us (and what it doesn't)

`dicom-json = "0.10"` (same release train as the other dicom-rs crates; already in
the registry, not yet a direct dependency) converts `serde_json::Value` ⇄
`InMemDicomObject`:

- `Value`, `InlineBinary`, sequences, PN, NaN/inf floats: **supported**.
- `BulkDataURI` on deserialize: **dropped** with a `warn!` — the element is
  simply missing from the object.
- Encapsulated `PixelSequence` on serialize: **skipped** (commented out).
- No file meta group: JSON carries no `0002` group and no transfer syntax.

So the crate is the attribute codec; bulk data, multipart framing and file meta
are ours.

**User-confirmed decisions:**

1. **One setting** per connection governs both retrieve and store.
2. **Explicit selection only** — *Binary* or *JSON*. No automatic mode: the
   client never picks the encoding from OPTIONS capabilities, and never
   switches encoding after a refused request (406/415). A request the server
   rejects fails with an error that names the configured encoding.

## Configuration

### `DicomWebConfig` ([connections.rs](../config/connections.rs))

```rust
/// How instances travel on WADO-RS retrieve and STOW-RS store (plan-49).
/// Queries are always DICOM JSON regardless.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceEncoding {
    /// `application/dicom` (Part-10). Default; what every connection did before.
    #[default]
    Part10,
    /// `application/dicom+json` metadata + bulk data.
    Json,
}

#[serde(default, skip_serializing_if = "InstanceEncoding::is_default")]
pub instance_encoding: InstanceEncoding,
```

- Missing field → `Part10`, and `Part10` is not written back, so existing
  `connections.toml` files are unchanged byte-for-byte.
- One setting for both directions, two values, no automatic mode (decisions
  1 and 2).
- On HTTP 406 (retrieve) or 415 (store) the `BackendError` says which encoding
  was requested and that the connection's *Instance encoding* setting selects
  it — so a mismatch is diagnosable without reading logs.

### Connection settings dialog ([connection_settings_dialog.rs](../ui/connection_settings_dialog.rs))

- Buffer gets `instance_encoding: InstanceEncoding`; wire it through
  `from_connection` / `to_connection` and the ad-hoc `DicomWebConfig` literal
  used for echo/capabilities (~line 1183).
- A combo box in the DICOMweb block, labelled **Instance encoding**, with
  *Binary (application/dicom)* / *JSON + bulk data (application/dicom+json)* and
  a one-line hint under it. It is shown for **send-only** connections too (STOW
  uses it), unlike the retrieve/browse settings hidden by #163.
- `DicomWebConfig::new` sets the default.

### Capabilities hint

`ServiceCapabilities.mime_types` already comes back from OPTIONS. In the
capabilities dialog, flag when the selected encoding's media type is not listed
for WADO-RS / STOW-RS (only when the server lists any at all — an empty list
means "not advertised", not "unsupported"). Advisory only: nothing is blocked
and the setting is never changed on the user's behalf.

## Retrieve (WADO-RS)

New module `src/backend/dicomweb/json_instance.rs`; `fetch_instance_bytes` stays
as the Part-10 path, and a new `fetch_instance_object(item, stop_tag)` dispatches
on `self.encoding`. The three trait methods call it instead of parsing bytes
themselves, so every caller downstream still receives a `DefaultDicomObject`.

1. **Metadata.** `GET …/instances/{sop}/metadata`, `Accept: application/dicom+json`
   → a one-element array.
2. **Extract bulk references.** Walk the JSON; every element carrying
   `BulkDataURI` is recorded as `BulkRef { path, vr, uri }` and removed from the
   JSON (so `dicom-json` neither warns nor drops it silently). `path` is the
   tag/item-index chain, so nested bulk data (e.g. an Icon Image Sequence's pixel
   data) is handled, not only top-level `7FE0,0010`. Relative URIs resolve
   against the metadata request URL (`Url::join`).
3. **Deserialize** the stripped JSON with `dicom_json::from_value::<InMemDicomObject>`.
4. **Fetch bulk data**, skipping every `BulkRef` whose top-level tag is ≥
   `stop_tag`. This is a real gain over Part-10: `get_instance_object_until`
   (RT Dose headers, plan scans) then costs **one metadata request and no pixel
   transfer**, where the binary path downloads the whole ~100 MB instance and
   only bounds the parse.
   - Pixel data: `Accept: multipart/related; type="application/octet-stream";
     transfer-syntax=*`.
     - One `application/octet-stream` part → native pixels, little endian
       (PS3.18 §8.7.3) → `PrimitiveValue::U8`/`U16` by VR.
     - One part per frame with a compressed media type (`image/jls`,
       `image/jpeg`, `image/jp2`, `image/jphc`, `video/*`, …) carrying a
       `transfer-syntax=` parameter → `PixelFragmentSequence` with one fragment
       per frame and an empty offset table; that transfer syntax becomes the
       object's.
   - Other bulk values: `Accept: application/octet-stream` → primitive by VR
     (`OB`/`UN` u8, `OW` u16, `OF` f32, `OD` f64, `OL` u32, `OV` u64).
   - Bulk fetches of one instance run sequentially inside the existing batch
     worker — the batch engine's `WADO_RETRIEVE_PARALLELISM` already bounds the
     fan-out; nesting another pool would multiply it.
5. **File meta.** `FileMetaTableBuilder` with Media Storage SOP Class/Instance
   from `0008,0016`/`0008,0018` and transfer syntax = Explicit VR Little Endian
   for native pixels, or the one negotiated in step 4.

Multipart parsing: generalise `first_multipart_body` into
`multipart_parts(bytes, content_type) -> Vec<Part { headers, range }>`, boundary
taken from the response `Content-Type` (falling back to the first body line as
today). Keep the zero-copy `Bytes::slice` approach — the Part-10 path keeps using
the first part only.

**Later (not v1):** when a batch holds a whole series, fetch
`…/series/{uid}/metadata` once instead of one metadata request per instance.
Interacts with `prefers_series_batches`, so it deserves its own measurement.

## Store (STOW-RS)

Body: `multipart/related; type="application/dicom+json"; boundary=…`

- Part 1: `Content-Type: application/dicom+json`, a JSON **array** with the one
  dataset.
- Parts 2..n: bulk data, each with `Content-Location` equal to the
  `BulkDataURI` it answers (e.g. `bulk/0`, `bulk/1/frame/3`).

Building the dataset:

1. Clone the object without its file meta; take out every bulk candidate —
   Pixel Data, Float/Double Float Pixel Data, and any `OB/OW/OF/OD/OL/OV/UN`
   primitive larger than a threshold (4 KiB; smaller ones stay `InlineBinary`,
   which `dicom-json` emits).
2. `dicom_json::to_value`, then patch each taken-out path in the JSON to
   `{"vr": …, "BulkDataURI": "bulk/<n>"}` (the crate cannot emit `BulkDataURI`
   itself).
3. Bulk parts:
   - Native pixel data: one `application/octet-stream` part, little-endian bytes.
     A big-endian source (retired Explicit VR Big Endian) is rejected with a
     clear error rather than silently byte-swapped.
   - Encapsulated pixel data: one part per frame, media type from a transfer
     syntax table (PS3.18 Table 8.7.3-2/-3) with `transfer-syntax=` parameter.
     v1 requires fragments == `NumberOfFrames` (or one frame); multi-fragment
     frames split by the offset table come later. An unmapped transfer syntax
     is a `BackendError` naming it and suggesting the binary encoding.

Plumbing: `stow_rs_attempt` currently builds its own body. Change it to take a
prepared `StowPayload { content_type, body }`, built once per instance and
cloned per attempt; the retry ladder, `StoreGate` admission (by payload size)
and timeout handling stay untouched. `store_instance` (file path) parses the
file first in JSON mode.

## Known lossiness (document in `doc/`)

- JSON numbers re-format `DS`/`IS` (`"1.50"` → `1.5`); values are equal, strings
  are not. The DICOM diff view will show these.
- Private elements the server only knows as `UN` arrive as `InlineBinary` bytes.
- Retrieved objects are rebuilt, so their file meta (implementation class UID,
  transfer syntax) is ours, not the archive's. Files saved via
  *Download to folder* are valid but not byte-identical to the stored ones.

## Tests (machine-independent)

- Config: old TOML without the field → `Part10`; `Part10` not serialized; `Json`
  round-trips.
- Bulk-reference walk: top-level and nested-sequence `BulkDataURI`s found with
  correct paths, relative URI resolution, stripped JSON deserializes cleanly.
- `multipart_parts`: several parts, with/without `Content-Length`, boundary from
  header vs. first line.
- STOW body ⇄ retrieve assembler round trip: build a native multi-frame object
  and an encapsulated one, encode to a STOW JSON body, feed its parts back into
  the retrieve assembler as the bulk source, compare element by element.
- Transfer syntax ⇄ media type table, unmapped syntax error.
- Opt-in end-to-end against a live server via env var
  (`DICOMWEB_JSON_TEST_URL`), no-op when unset — never a hardcoded server.

## Phases

1. Config enum + dialog combo + serde tests (no behaviour change).
2. Retrieve path, `multipart_parts`, stop-tag bulk skipping.
3. STOW JSON path + `StowPayload` refactor.
4. Capabilities hint; user doc note on lossiness.
5. (Optional) series-level `/metadata` batching.

## Manual test checklist

- Existing DICOMweb connection opens unchanged; `connections.toml` not rewritten
  with a new key.
- Switch a connection to JSON: browse a CT series (MPR), an RT Dose (header-only
  load should be visibly faster), an RTSTRUCT, a SEG, a compressed (JPEG-LS/J2K)
  series, a multi-frame instance.
- Send a series and an RT plan to a JSON-mode connection; re-retrieve and diff.
- Send-only connection shows the setting; capabilities dialog shows the hint
  against a server that does not list `application/dicom+json`.
- Against a server that refuses the selected encoding, the error names the
  encoding and the setting; the connection's setting is unchanged afterwards.
