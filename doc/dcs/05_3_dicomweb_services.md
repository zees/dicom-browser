# 5.3 DICOM Web Services

## 5.3.1 URI Web Service (WADO-URI)

Not implemented.

## 5.3.2 Studies Web Service

The Studies Web Service (QIDO-RS, WADO-RS, STOW-RS) is implemented in the **User Agent** role only. The browser does not expose any Origin Server endpoints.

### 5.3.2.1 Supported Web Media Types

#### 5.3.2.1.1 DICOM Media Types

| Media Type | User Agent (client) |
|-----------|--------------------| 
| `application/dicom` | Requested (WADO-RS `Accept` header); sent as STOW-RS request parts |
| `application/dicom+json` | Requested (QIDO-RS `Accept` header); parsed from QIDO-RS responses |
| `multipart/related; type="application/dicom"` | Parsed (WADO-RS multipart responses) |

#### 5.3.2.1.2 DICOM Bulk Data Media Type

Not implemented.

#### 5.3.2.1.3 Supported Rendered Media Types

Not implemented.

### 5.3.2.2 Retrieve Transaction (WADO-RS)

#### 5.3.2.2.1 User Agent

The browser sends HTTP GET requests to the upstream DICOMWeb server for instance retrieval. The `Accept: application/dicom` header is included.

| Resource | HTTP Method | URL Pattern |
|----------|-------------|-------------|
| Instance | GET | `{base_url}/studies/{study}/series/{series}/instances/{sop}` |

For series retrieval, one GET request per instance is issued in parallel using a thread pool. The response body may be a raw DICOM Part 10 file or a `multipart/related` stream; the browser strips the multipart wrapper when present and parses the first DICOM part.

**Limitations:** Metadata-only (`/metadata`), bulk data, frame-level, and study/series-level WADO-RS retrieval are not implemented. Transfer syntax negotiation via the `Accept` header is not implemented.

### 5.3.2.3 Store Transaction (STOW-RS)

#### 5.3.2.3.1 User Agent

The browser sends each instance individually to the upstream DICOMWeb server as:

```
POST {base_url}/studies
Content-Type: multipart/related; type="application/dicom"; boundary=<boundary>
```

Each body is a single-part multipart message containing one complete DICOM Part 10 file. Non-2xx responses are treated as store failures.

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

**Limitations:** Pagination (`limit`, `offset`) is not controlled by the browser; all matches returned by the server are processed. `fuzzymatching` is not requested. PatientName and PatientID search terms are sent as separate parallel requests to improve compatibility with servers that do not support AND-combining these parameters.

### 5.3.2.5 Send Transaction (SEND-RS)

Not implemented.

## 5.3.3 – 5.3.8

Not implemented. (Worklist, Non-Patient Instance, Storage Commitment, Modality SPS/MPPS web services are not implemented.)
