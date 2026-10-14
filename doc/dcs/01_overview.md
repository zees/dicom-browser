# 1 Overview

## 1.1 Content and Transfer

The DICOM Browser is primarily a query/retrieve and transfer client. Datasets retrieved from remote systems are displayed, or transferred to other destinations, without modification of their content (except re-encoding to a negotiated transfer syntax where required, see 5.2.5.1.1).

The one exception is **de-identification** (see 1.6). The anonymizer creates new SOP Instances that are de-identified copies of existing ones. It does not create objects of any other kind; it keeps the SOP Class of each source instance. Details are in 9.1.

| Content | Creates | Receives / Reads | Sends |
|---------|---------|------------------|-------|
| Any Storage SOP Class (image, RT, SR, SEG, KOS, …) | Only as a de-identified copy of a received instance | Yes | Yes (Trans-Move) |

### 1.1.1 Structured Reporting Root Template IDs

Not applicable. No SR documents are created.

## 1.2 DIMSE Services

The DICOM Browser operates as an SCU. It does not expose a persistent DICOM SCP listener. A transient, internally managed SCP listener is started automatically when the C-MOVE retrieve method is selected. This listener accepts the C-STORE sub-operations arriving from the remote PACS and is not intended as a general-purpose storage service.

| Service | SCU | SCP |
|---------|-----|-----|
| **1.2.1 Verification** | Yes | No |
| **1.2.2 Storage** | Yes (Trans-Move) | Transient only (C-GET and C-MOVE sub-operation receiver) |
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
| SCU | Yes | Trans-Move (send to a remote DIMSE node) |
| SCP (transient) | Yes | C-STORE sub-operations of the browser's own C-GET (same association) and C-MOVE (transient listener) requests only |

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

The DICOM Browser acts exclusively as a **User Agent** (DICOMweb HTTP client). It does not expose any DICOMweb Origin Server endpoints.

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
| Send (SEND-RS) | Yes | No |
| Capabilities (OPTIONS) | Yes | No |

The browser also uses two **non-standard** HTTP extensions offered by some archives: a DELETE request on study, series, and instance resources, and an archive change feed. They are described in 5.3.4 and are not part of PS3.18.

## 1.4 Media Services

No Media Storage Application Profile is supported, and no File-set Reader, Creator, or Updater role is claimed. No DICOMDIR is read or written.

The browser reads and writes individual DICOM Part 10 files in local folders and ZIP archives (the file system backend, "Create Zip file…", and de-identified output). These are not DICOM File-sets. See 7.4.

## 1.5 Real-Time Video Service

Not implemented.

## 1.6 De-identification Profiles

The anonymizer implements the **Basic Application Level Confidentiality Profile** (PS3.15 Annex E, Table E.1-1) with the following options:

| Option | Supported |
|--------|-----------|
| Clean Pixel Data | No |
| Clean Recognizable Visual Features | Yes, operator-positioned (cut plane and dental block); images with plane geometry, RT Structure Set, Segmentation (8.4.4) |
| Clean Graphics | No |
| Clean Structured Content | No |
| Clean Descriptors | No (the stricter Basic Profile action is applied instead, see 9.1.4) |
| Retain Longitudinal Temporal Information with Full Dates | Yes |
| Retain Longitudinal Temporal Information with Modified Dates | Yes (date shift) |
| Retain Patient Characteristics | Yes |
| Retain Device Identity | Yes |
| Retain UIDs | Yes |
| Retain Safe Private | Yes |
| Retain Institution Identity | Yes |

Burned-in annotations in pixel data are **not** removed. The output is not certified and must be reviewed before release. See 8.4.4 and 9.1.

## 1.7 Specific Character Sets

Specific Character Set (0008,0005) is handled by the underlying `dicom-rs` library, which decodes these single-byte and multi-byte repertoires:

| Defined Term(s) | Repertoire |
|-----------------|------------|
| (none), `ISO_IR 6`, `ISO 2022 IR 6` | Default repertoire (ASCII) |
| `ISO_IR 100` / `101` / `109` / `110` / `126` / `127` / `138` / `144` / `166` (and their `ISO 2022 IR` forms) | Latin-1/2/3/4, Greek, Arabic, Hebrew, Cyrillic, Thai |
| `ISO_IR 13`, `ISO 2022 IR 13` | Japanese Katakana (JIS X 0201) |
| `ISO 2022 IR 87` | Japanese Kanji (JIS X 0208) |
| `ISO 2022 IR 149` | Korean (KS X 1001) |
| `ISO_IR 192` | Unicode UTF-8 |
| `GB18030`, `GBK`, `ISO 2022 IR 58` | Chinese |

`ISO_IR 148` (Latin-5), `ISO_IR 203` (Latin-9) and `ISO 2022 IR 159` (JIS X 0212) are recognised by name in the attribute display but are not decoded. Code extension techniques (a multi-valued Specific Character Set with ISO 2022 escape sequences) are not tested.

**C-FIND identifiers** declare Specific Character Set (0008,0005) at every query level, and the matching keys are encoded in that set. The value is the global `cfind_charset` setting (6.1): `ISO_IR 192` (default), `ISO_IR 100`, `ISO_IR 101`, `ISO_IR 144`, or none, in which case the attribute is omitted and only the default repertoire should be used. C-FIND responses are decoded according to the Specific Character Set they carry.

The browser never changes the Specific Character Set of an object it forwards. The anonymizer does not change it either. QIDO-RS and FHIR responses are JSON and therefore always UTF-8.
