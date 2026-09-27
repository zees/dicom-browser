# 5.3 DICOM Web Services

## 5.3.1 URI Web Service (WADO-URI)

Not implemented.

## 5.3.2 Studies Web Service

The Studies Web Service (QIDO-RS, WADO-RS, STOW-RS, SEND-RS) is implemented in the **User Agent** role only. The browser does not expose any Origin Server endpoints.

### 5.3.2.1 Supported Web Media Types

#### 5.3.2.1.1 DICOM Media Types

| Media Type | User Agent (client) |
|-----------|--------------------| 
| `application/dicom` | Instance encoding *Binary* (default): requested (WADO-RS `Accept` header); sent as STOW-RS request parts |
| `application/dicom+json` | Requested and parsed for QIDO-RS. Instance encoding *JSON*: requested for WADO-RS `/metadata`; sent as the first STOW-RS request part |
| `multipart/related; type="application/dicom"` | Parsed (WADO-RS multipart responses) |
| `multipart/related; type="application/dicom+json"` | Instance encoding *JSON*: sent as the STOW-RS request body |

The **Instance encoding** is a per-connection setting (see 6.3). It is never chosen automatically, and a server that refuses it (HTTP 406 on retrieve, 415 on store) fails the transfer with an error naming the encoding and the setting.

#### 5.3.2.1.2 DICOM Bulk Data Media Type

Used with instance encoding *JSON* only.

| Media Type | User Agent (client) |
|-----------|--------------------|
| `multipart/related; type="application/octet-stream"` | Requested for bulk data; for Pixel Data with `transfer-syntax=*` |
| `application/octet-stream` | Native bulk data (little endian), in responses and STOW-RS parts |
| `image/jpeg`, `image/jls`, `image/jp2`, `image/jpx`, `image/jphc`, `image/jxl`, `image/dicom-rle`, `video/mpeg2`, `video/mp4`, `video/H265` | Compressed pixel data, one frame per part, with a `transfer-syntax` parameter; in responses and STOW-RS parts |

#### 5.3.2.1.3 Supported Rendered Media Types

Not implemented.

### 5.3.2.2 Retrieve Transaction (WADO-RS)

#### 5.3.2.2.1 User Agent

The browser sends HTTP GET requests to the upstream DICOMweb server for instance retrieval. With instance encoding *Binary* the `Accept: application/dicom` header is included.

| Resource | HTTP Method | URL Pattern |
|----------|-------------|-------------|
| Instance | GET | `{base_url}/studies/{study}/series/{series}/instances/{sop}` |
| Instance metadata (*JSON*) | GET | `{base_url}/studies/{study}/series/{series}/instances/{sop}/metadata` |
| Bulk data (*JSON*) | GET | the `BulkDataURI` from the metadata, resolved against the metadata URL |

For series retrieval, one GET request per instance is issued in parallel using a thread pool. The response body may be a raw DICOM Part 10 file or a `multipart/related` stream; the browser strips the multipart wrapper when present and parses the first DICOM part.

With instance encoding *JSON*, the metadata is fetched first and each `BulkDataURI` (including nested ones) is fetched in turn and placed back into the data set; the object is then given a file meta group of its own (Explicit VR Little Endian, or the transfer syntax the compressed pixel data came in). When only the header of an object is needed (e.g. RT Dose), bulk data past the needed attributes is not requested at all.

**Limitations:** Frame-level, rendered, and study/series-level WADO-RS retrieval are not implemented. Transfer syntax negotiation via the `Accept` header is not implemented beyond `transfer-syntax=*` on pixel bulk data.

### 5.3.2.3 Store Transaction (STOW-RS)

#### 5.3.2.3.1 User Agent

The browser sends each instance individually to the upstream DICOMweb server as:

```
POST {base_url}/studies
Content-Type: multipart/related; type="application/dicom"; boundary=<boundary>
```

With instance encoding *Binary*, each body is a single-part multipart message containing one complete DICOM Part 10 file. With *JSON*, the first part is the data set as a DICOM JSON array (`application/dicom+json`) and each further part carries one bulk data value, its `Content-Location` equal to the `BulkDataURI` in the metadata (`bulk/<n>`, or `bulk/<n>/frames/<k>` for the frames of multi-frame compressed pixel data). Pixel data and binary values larger than 4 KiB travel as bulk data; smaller ones stay inline. Explicit VR Big Endian instances, compressed transfer syntaxes without a bulk data media type, and compressed multi-frame pixel data whose frames span several fragments are refused in *JSON* mode. Non-2xx responses are treated as store failures.

Instances are stored in parallel, but a large instance is uploaded alone, with no other STOW-RS request in flight at the same time. Each request has a 120 s budget:

- **Transport failure** (connection refused, reset, or closed in flight): the request is re-sent after 0.5 s and again after 2 s.
- **No response within the budget:** the request is tried at most twice, with a 60 s pause between the attempts.

Any HTTP status in the 2xx range, including `202 Accepted`, counts as success. The response body (Failed SOP Sequence, Warning Reason) is not examined.

**Limitations:** The `POST /studies/{studyInstanceUID}` variant is not implemented. XML media type (`application/dicom+xml`) is not sent.

### 5.3.2.4 Search Transaction (QIDO-RS)

#### 5.3.2.4.1 User Agent

The browser sends HTTP GET requests with filter parameters encoded as URL query string parameters using DICOM keyword names (e.g., `StudyDate=20240101-20241231`). The `Accept: application/dicom+json` header is included.

| Resource | HTTP Method | URL Pattern |
|----------|-------------|-------------|
| Studies | GET | `{base_url}/studies[?filters]` |
| Series in Study | GET | `{base_url}/studies/{uid}/series[?filters]` |
| Instances in Series | GET | `{base_url}/studies/{study}/series/{series}/instances[?filters]` |

**Study-level filter parameters sent:**

| Parameter | Tag | VR |
|-----------|-----|----|
| `StudyDate` | (0008,0020) | DA |
| `ModalitiesInStudy` | (0008,0061) | CS |
| `AccessionNumber` | (0008,0050) | SH |
| `StudyDescription` | (0008,1030) | LO |
| `PatientName` | (0010,0010) | PN |
| `PatientID` | (0010,0020) | LO |

**Instance-level `includefield` parameters sent (modality-dependent):**

| Parameter | Tag | Condition |
|-----------|-----|-----------|
| `includefield=30060002` (StructureSetLabel) | (3006,0002) | RT Structure Set series |
| `includefield=30060004` (StructureSetName) | (3006,0004) | RT Structure Set series |
| `includefield=30060008` (StructureSetDate) | (3006,0008) | RT Structure Set series |
| `includefield=30060009` (StructureSetTime) | (3006,0009) | RT Structure Set series |
| `includefield=300A0002` (RTPlanLabel) | (300A,0002) | RT Plan series |
| `includefield=300A0003` (RTPlanName) | (300A,0003) | RT Plan series |
| `includefield=300A0004` (RTPlanDescription) | (300A,0004) | RT Plan series |
| `includefield=300A0006` (RTPlanDate) | (300A,0006) | RT Plan series |
| `includefield=300A0007` (RTPlanTime) | (300A,0007) | RT Plan series |
| `includefield=300A000A` (PlanIntent) | (300A,000A) | RT Plan series |
| `includefield=30100077` (TreatmentSite) | (3010,0077) | RT Plan series |
| `includefield=00080023` (ContentDate) | (0008,0023) | RT Dose series |
| `includefield=00080033` (ContentTime) | (0008,0033) | RT Dose series |
| `includefield=30040004` (DoseType) | (3004,0004) | RT Dose series |
| `includefield=30040006` (DoseComment) | (3004,0006) | RT Dose series |
| `includefield=3004000A` (DoseSummationType) | (3004,000A) | RT Dose series |
| `includefield=00200032` (ImagePositionPatient) | (0020,0032) | Image modality series |
| `includefield=00280010` (Rows) | (0028,0010) | Image modality series |
| `includefield=00280011` (Columns) | (0028,0011) | Image modality series |

**Series-level `includefield` parameters sent:** `00080021` (SeriesDate) and `00080031` (SeriesTime), since they are not QIDO-RS default return attributes.

**Limitations:** Pagination (`limit`, `offset`) is not controlled by the browser; all matches returned by the server are processed. `fuzzymatching` is not requested. PatientName and PatientID search terms are sent as separate parallel requests to improve compatibility with servers that do not support AND-combining these parameters.

### 5.3.2.5 Send Transaction (SEND-RS)

#### 5.3.2.5.1 User Agent

Trans-Move can run as a *SEND-RS Push* from a DICOMweb source. The browser asks the origin server to forward instances to a user-entered destination URL itself; nothing passes through the browser. For each item of the selection, the browser generates a new Transaction UID (`2.25.` + UUID) and sends:

| Scope | HTTP Method | URL Pattern |
|-------|-------------|-------------|
| Study | POST | `{base_url}/studies/send-requests/{txUID}?destination={url}&StudyInstanceUID={study}` |
| Series | POST | `{base_url}/studies/{study}/series/send-requests/{txUID}?destination={url}&SeriesInstanceUID={series}` |
| Instance | POST | `{base_url}/studies/{study}/series/{series}/instances/send-requests/{txUID}?destination={url}&SOPInstanceUID={sop}` |
| Progress | GET | same path as the POST, without query parameters |

The target resource names a collection, and the origin server sends every instance in it that matches the request's QIDO-RS filter. The browser therefore always adds the UID matching key of the selection. One transaction is issued per selected study; a study with a single series is sent as that series, and a series with a single instance as that instance.

Both requests carry `Accept: application/dicom+json`, and the POST has an empty body. The response is read as a DICOM JSON data set containing Status (0000,0900), the sub-operation counters (0000,1020–1023), and Failed SOP Instance UID List (0008,0058).

- **POST:** 202 means accepted; 409 means a duplicate Transaction UID; any other status is a failure.
- **GET:** 202 means still pending, and 200 means finished. 404 and 410 are failures (unknown and expired transaction).
- **Polling:** the browser polls the transaction until it finishes, waiting for the interval given in `Retry-After` (default 5 s, clamped to 2–30 s).

SEND-RS is offered for a connection regardless of whether the capabilities document (5.3.2.6) advertises it.

### 5.3.2.6 Capabilities Transaction (OPTIONS)

The browser sends `OPTIONS {base_url}` with `Accept: application/dicom+json` in two situations:

- **Connection test.** If OPTIONS fails, it falls back to `GET {base_url}/health`, then `HEAD {base_url}`.
- **Capabilities.** It reads the `Allow` header and a JSON body of the form `{"studies": {"QIDO-RS"|"WADO-RS"|"STOW-RS"|"SEND-RS": {"mimeTypes": […], "queryParameters": […]}}}`, and the optional non-standard `changes` resource (5.3.4.2).

A server that does not answer OPTIONS remains fully usable. The capabilities document only enables the change feed.

## 5.3.3 Other Web Services

Not implemented. (Worklist, Non-Patient Instance, Storage Commitment, Modality SPS/MPPS web services are not implemented.)

## 5.3.4 Non-Standard Extensions

The following requests are **not part of PS3.18**. They target archives that implement them, such as the DICOM Gateway and dcm4chee-arc, and are harmless against archives that do not.

### 5.3.4.1 DELETE

The user can delete studies, series, or instances from a DICOMweb archive:

| Resource | HTTP Method | URL Pattern |
|----------|-------------|-------------|
| Study | DELETE | `{base_url}/studies/{study}` |
| Series | DELETE | `{base_url}/studies/{study}/series/{series}` |
| Instance | DELETE | `{base_url}/studies/{study}/series/{series}/instances/{sop}` |

The checked instances are merged into as few requests as possible, at the highest level the selection allows, because some archives accept only study-level DELETE. Responses are handled as follows:

- `200` (optionally with a body `{"deleted": n}`) is success.
- `404` means nothing matched.
- `405` means deletion is disabled or unsupported, and is reported as a failure.

No capability is advertised for DELETE, so the command is always offered and the user confirms every deletion. The request timeout is 300 s.

### 5.3.4.2 Change Feed

If the capabilities document (5.3.2.6) contains a `changes` resource, the browser polls:

```
GET {base_url}/changes?level=series|patient[&since=<cursor>]
```

Polling happens every `change_poll_secs` seconds (default 30, 0 disables it), to mark the parts of the tree that changed on the archive. The browser uses `level=series` if the server lists `series` among its accepted `levels`, and `level=patient` otherwise. It never asks for instance-level changes. If the advertised feed does not work, the browser stops using it for the rest of the session. The same feed is used on connect to update a remembered archive tree (see 8.7.3).
