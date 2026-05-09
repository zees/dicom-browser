# 4 Implementation Model

## 4.1 Application Entities and Data Flow

The DICOM Browser contains a single Application Entity acting exclusively in the SCU/User Agent role. It initiates all network connections; it does not accept inbound associations as a standing service.

| AE Name | Role | Active When |
|---------|------|-------------|
| **DICOM-BROWSER** | DIMSE SCU | Any DIMSE backend operation |
| **DICOM-BROWSER** (C-MOVE transient SCP) | DIMSE SCP (transient) | C-MOVE retrieve method only, for the duration of a retrieve operation |

The same AE title is used for both the outbound SCU associations and the transient C-MOVE SCP listener. The AE title is configurable by the user (default: `DICOM_BROWSER`).

**Data flow diagram:**

```mermaid
flowchart TD
    UI["DICOM Browser GUI"]

    DIMSE_SCU["DIMSE SCU\nC-ECHO / C-FIND / C-GET / C-MOVE / C-STORE"]
    DW_UA["DICOMWeb User Agent\nQIDO-RS / WADO-RS / STOW-RS"]
    FS["File System Backend\nLocal DICOM files + SQLite"]

    CMOVE_SCP["Transient C-MOVE SCP\n(C-STORE sub-op receiver)"]

    PACS["Remote PACS / DICOM Node"]
    DWS["DICOMWeb Server"]
    DISK["Local Filesystem"]

    UI --> DIMSE_SCU
    UI --> DW_UA
    UI --> FS

    DIMSE_SCU -->|"DIMSE (TCP)"| PACS
    PACS -->|"C-STORE sub-ops (C-MOVE only)"| CMOVE_SCP
    CMOVE_SCP --> UI

    DW_UA -->|"HTTP(S)"| DWS
    FS --> DISK
```

### 4.1.1 Functional Definition of DICOM-BROWSER (DIMSE SCU)

The **DICOM-BROWSER** AE is an association initiator. It:

- Establishes outbound TCP connections to a configured DICOM node (`AET@host:port`).
- Performs Verification (C-ECHO) to test connectivity.
- Performs Study Root C-FIND queries at STUDY, SERIES, and IMAGE levels to populate the browser tree.
- Retrieves individual instances or entire series using Study Root C-GET (default) or C-MOVE.
- Sends instances to a remote DIMSE node using C-STORE as part of Trans-Move operations.
- Optionally uses DICOM-TLS on all outbound connections (PS3.15).
- Optionally includes a JWT token in User Identity Negotiation (PS3.7 D.3.3.7) on all outbound associations.

### 4.1.2 Functional Definition of the Transient C-MOVE SCP

When the user selects the C-MOVE retrieve method, the browser starts a transient TCP listener on a configurable local port (default derived from the C-MOVE AE title or `11112`). This listener:

- Accepts inbound C-STORE-RQ sub-operations from the remote PACS.
- Demultiplexes incoming instances to the correct C-MOVE operation using the `MoveOriginatorMessageID`.
- Sends a C-STORE-RSP for each received instance.
- Terminates when the browser exits.

The transient SCP is not accessible to external systems for general C-STORE operations; it only processes sub-operations belonging to an active C-MOVE request issued by the same browser session.

### 4.1.3 Functional Definition of DICOMWeb User Agent

The **DICOM-BROWSER** DICOMWeb client:

- Sends QIDO-RS search requests to enumerate studies, series, and instances.
- Sends WADO-RS retrieve requests to fetch individual instances or entire series (one HTTP request per instance, run in parallel).
- Sends STOW-RS store requests to push instances to a remote DICOMWeb server as part of Trans-Move operations.
- Probes capabilities via an HTTP OPTIONS request (PS3.18 §8.9 / Annex H).
- Optionally uses HTTPS and a JWT Bearer token.

### 4.1.4 Functional Definition of File System Backend

The **DICOM-BROWSER** file system backend:

- Scans a local directory tree for DICOM Part 10 files using a SQLite metadata index.
- Supports queries by PatientName, PatientID, StudyDate, StudyDescription, Modality, AccessionNumber.
- Provides instance retrieval by returning the local file path.
- Used as a source or destination for Trans-Move operations.
