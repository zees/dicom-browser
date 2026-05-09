# 1 Overview

## 1.1 Content and Transfer

Not applicable. The DICOM Browser does not create or originate DICOM objects. It acts as a read/write client; datasets retrieved from remote systems are displayed or transferred to other destinations without modification of image content (except re-encoding to a negotiated transfer syntax when required).

### 1.1.1 Structured Reporting Root Template IDs

Not applicable.

## 1.2 DIMSE Services

The DICOM Browser operates exclusively as an SCU. It does not expose a persistent DICOM SCP listener. A transient, internally-managed SCP listener is started automatically when the C-MOVE retrieve method is selected; this listener accepts the C-STORE sub-operations arriving from the remote PACS and is not externally configurable as a standalone service.

| Service | SCU | SCP |
|---------|-----|-----|
| **1.2.1 Verification** | Yes | No |
| **1.2.2 Storage** | Yes (Trans-Move, C-MOVE sub-ops) | Transient only (C-MOVE sub-op receiver) |
| **1.2.3 Workflow Management** | No | No |
| **1.2.4 Query/Retrieve** | Yes (C-FIND, C-GET, C-MOVE) | No |
| **1.2.5 Printing** | No | No |

### 1.2.1 Verification

| Role | Supported | SOP Class UID |
|------|-----------|---------------|
| SCU | Yes | 1.2.840.10008.1.1 |
| SCP | No | — |

### 1.2.2 Storage

| Role | Supported | Comment |
|------|-----------|---------|
| SCU | Yes | Used for Trans-Move (send to remote DIMSE node) |
| SCP (transient) | Yes | Accepts C-STORE sub-operations from C-MOVE only |

### 1.2.3 Workflow Management

Not implemented.

### 1.2.4 Query/Retrieve

| SOP Class | SCU | SCP |
|-----------|-----|-----|
| Study Root Q/R – Find (1.2.840.10008.5.1.4.1.2.2.1) | Yes | No |
| Study Root Q/R – Move (1.2.840.10008.5.1.4.1.2.2.2) | Yes | No |
| Study Root Q/R – Get (1.2.840.10008.5.1.4.1.2.2.3) | Yes | No |
| Patient Root Q/R – Find (1.2.840.10008.5.1.4.1.2.1.1) | No | No |
| Patient Root Q/R – Move (1.2.840.10008.5.1.4.1.2.1.2) | No | No |
| Patient Root Q/R – Get (1.2.840.10008.5.1.4.1.2.1.3) | No | No |

### 1.2.5 Printing

Not implemented.

## 1.3 DICOM Web Services

The DICOM Browser acts exclusively as a **User Agent** (DICOMWeb HTTP client). It does not expose any DICOMWeb Origin Server endpoints.

| Web Service | User Agent | Origin Server |
|-------------|-----------|---------------|
| **1.3.1 URI Service (WADO-URI)** | No | No |
| **1.3.2 Studies Service** | Yes | No |
| **1.3.3 Worklist Service** | No | No |
| **1.3.4 Non-Patient Instance Service** | No | No |
| **1.3.5 Storage Commitment Service** | No | No |
| **1.3.6 Modality Scheduled Procedure Step Service** | No | No |
| **1.3.7 Modality Performed Procedure Step Service** | No | No |

### 1.3.2 Studies Service

| Transaction | User Agent | Origin Server |
|-------------|-----------|---------------|
| Retrieve (WADO-RS) | Yes | No |
| Store (STOW-RS) | Yes | No |
| Search (QIDO-RS) | Yes | No |

## 1.4 Media Services

Not implemented.

## 1.5 Real-Time Video Service

Not implemented.

## 1.6 De-identification Profiles

Not implemented. The DICOM Browser does not de-identify datasets.

## 1.7 Specific Character Sets

The browser does not restrict or validate the Specific Character Set (0008,0005) attribute. Character set handling is delegated to the underlying `dicom-rs` library for parsing. Only the Default Character Repertoire (ISO-IR 6, i.e., no explicit character set declaration) is tested.
