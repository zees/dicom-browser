# 4 Implementation Model

## 4.1 Application Entities and Data Flow

The DICOM Browser contains a single Application Entity. It initiates all DIMSE associations, and accepts inbound ones only for the C-STORE sub-operations of its own C-MOVE requests.

| AE Name | Role | Active When |
|---------|------|-------------|
| **DICOM-BROWSER** | DIMSE SCU | Any DIMSE backend operation |
| **DICOM-BROWSER** (C-MOVE transient SCP) | DIMSE SCP (transient) | While a DIMSE connection with the C-MOVE retrieve method is open |

The outbound associations use the calling AE title (`calling_ae_title`, default `DICOM_BROWSER`). The transient C-MOVE SCP uses the C-MOVE AE title (`move_aet`), which defaults to the calling AE title.

**Data flow diagram:**

```mermaid
flowchart TD
    UI["DICOM Browser GUI"]

    DIMSE_SCU["DIMSE SCU\nC-ECHO / C-FIND / C-GET / C-MOVE / C-STORE"]
    DW_UA["DICOMweb User Agent\nQIDO-RS / WADO-RS / STOW-RS / SEND-RS"]
    FHIR["FHIR client\nPatient / ImagingStudy"]
    FS["File System Backend\nLocal DICOM files + SQLite"]
    ANON["Anonymizer\n(PS3.15 Annex E)"]

    CMOVE_SCP["Transient C-MOVE SCP\n(C-STORE sub-op receiver)"]
    HOOK["FHIR webhook listener\n(optional)"]

    PACS["Remote PACS / DICOM Node"]
    DWS["DICOMweb Server"]
    FHIRS["FHIR Server"]
    DISK["Local Filesystem / ZIP"]

    UI --> DIMSE_SCU
    UI --> DW_UA
    UI --> FHIR
    UI --> FS
    UI --> ANON

    DIMSE_SCU -->|"DIMSE (TCP)"| PACS
    PACS -->|"C-STORE sub-ops (C-MOVE only)"| CMOVE_SCP
    CMOVE_SCP --> UI

    DW_UA -->|"HTTP(S)"| DWS
    FHIR -->|"HTTP(S)"| FHIRS
    FHIR -->|"ImagingStudy.endpoint"| DW_UA
    FHIRS -->|"rest-hook notifications"| HOOK
    HOOK --> UI
    FS --> DISK
    ANON --> DISK
```

### 4.1.1 Functional Definition of DICOM-BROWSER (DIMSE SCU)

The **DICOM-BROWSER** AE is an association initiator. It:

- Establishes outbound TCP connections to a configured DICOM node (`AET@host:port`).
- Performs Verification (C-ECHO) to test connectivity.
- Performs Study Root C-FIND queries at STUDY, SERIES, and IMAGE levels to populate the browser tree.
- Retrieves individual instances, sets of instances, or entire series using Study Root C-GET (default) or C-MOVE.
- Sends instances to a remote DIMSE node using C-STORE as part of Trans-Move operations.
- Optionally uses DICOM-TLS on all outbound connections (PS3.15), including mutual TLS with a client certificate.
- Optionally includes a JWT in User Identity Negotiation (PS3.7 D.3.3.7) on all outbound associations.

### 4.1.2 Functional Definition of the Transient C-MOVE SCP

When a DIMSE connection is configured with the C-MOVE retrieve method, the browser opens a TCP listener on all local interfaces (`0.0.0.0`) at the C-MOVE port. The port is `move_port` if set. Otherwise it is taken from a C-MOVE AE title of the form `RET<port>` (e.g. `RET11113` → 11113), and is `11112` if neither applies. This listener:

- Accepts inbound C-STORE-RQ sub-operations from the remote PACS.
- Demultiplexes incoming instances to the correct C-MOVE operation using the Move Originator Message ID.
- Sends a C-STORE-RSP for each received instance.
- Is closed when the connection is closed or the browser exits.

The listener is shared by all C-MOVE operations of that connection. Instances that belong to no active C-MOVE request are acknowledged and discarded, so the listener does not function as a general storage service.

### 4.1.3 Functional Definition of DICOMweb User Agent

The **DICOM-BROWSER** DICOMweb client:

- Sends QIDO-RS search requests to enumerate studies, series, and instances.
- Sends WADO-RS retrieve requests to fetch individual instances or entire series (one HTTP request per instance, run in parallel). Instances travel either as Part 10 or as DICOM JSON metadata plus bulk data, per the connection's *instance encoding* setting.
- Sends STOW-RS store requests to push instances to a remote DICOMweb server as part of Trans-Move operations.
- Sends SEND-RS requests that ask the server to forward studies, series, or instances to another destination, and polls their progress.
- Probes capabilities via an HTTP OPTIONS request (PS3.18 §8.9 / Annex H).
- If the server advertises them, uses the non-standard DELETE and change-feed extensions (5.3.4).
- Optionally uses HTTPS (with an optional client certificate) and a JWT Bearer token.

### 4.1.4 Functional Definition of File System Backend

The **DICOM-BROWSER** file system backend:

- Scans a local directory tree for DICOM Part 10 files and records their metadata in a SQLite index (`filesystem_cache.db`).
- Supports queries by PatientName, PatientID, StudyDate, StudyDescription, Modality, AccessionNumber.
- Provides instance retrieval by reading the local file.
- As a Trans-Move destination, writes each received instance as a Part 10 file into a configurable folder layout (`store_layout`), in the transfer syntax it arrived in.
- Can optionally watch the folder for changes and delete instances from disk.

### 4.1.5 Functional Definition of the FHIR Client

The FHIR client (not a DICOM AE):

- Queries `Patient` and `ImagingStudy` resources on a FHIR R4/R5 server and builds the study/series/instance tree from them.
- Retrieves instances through the DICOMweb User Agent against the endpoint named in `ImagingStudy.endpoint` (preferring connection type `dicom-wado-rs`). It presents the same credentials there as to the FHIR server.
- Optionally creates rest-hook `Subscription` resources and receives their notifications on a local HTTP listener (8.3).

### 4.1.6 Functional Definition of the Anonymizer

The anonymizer takes instances that have already been retrieved, applies the PS3.15 Annex E Basic Profile with the chosen options (1.6), and writes the results to a folder or a ZIP archive, or over the source files (local folder sources only, after explicit confirmation). It uses no network service of its own. The de-identified copies can then be sent anywhere with Trans-Move.
