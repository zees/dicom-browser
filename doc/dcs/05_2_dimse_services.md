# 5.2 DIMSE Services

## 5.2.1 Basic Worklist Management Service

Not implemented.

## 5.2.2 Modality Performed Procedure Step Service

Not implemented.

## 5.2.3 Unified Worklist and Procedure Step Service

Not implemented.

## 5.2.4 Instance Availability Notification Service

Not implemented.

## 5.2.5 Storage Service

### 5.2.5.1 SCU of the Storage SOP Classes

The browser acts as Storage SCU in two situations:

1. **C-GET sub-operations:** after a C-GET-RSP (Pending) is received, the remote SCP sends C-STORE-RQ sub-operations back on the same association. The browser accepts these and responds with C-STORE-RSP. No separate association is initiated.
2. **Trans-Move (direct store):** when copying from any backend or from local files to a DIMSE destination, instances are sent to the remote PACS in batches: each association carries up to `cstore_chunk_size` C-STORE operations of one Storage SOP class (with incrementing MessageID), and up to `max_associations` such associations run concurrently. The association is closed with A-RELEASE after the last C-STORE-RSP.

**Proposed SOP Classes (for outbound C-STORE associations):** the specific Storage SOP class of the instances in the batch (one presentation context per association). See 9 for the supported SOP class list.

**Transfer Syntaxes Proposed:** the transfer syntax the instances are already encoded in (for local files, batches are split so all instances of an association share one transfer syntax; for backend sources, the syntax of the first retrieved instance is proposed).

#### 5.2.5.1.1 Transcoding of Transfer Syntaxes

The browser re-encodes the dataset in the transfer syntax accepted for the negotiated presentation context. Transcoding between Implicit VR Little Endian and Explicit VR Little Endian is supported. Compressed transfer syntaxes are not transcoded; if the dataset's original transfer syntax is not accepted by the remote SCP, the C-STORE operation fails.

#### 5.2.5.1.2 Send Ordering of RT Objects

Within one Trans-Move transfer, instances are sent in four strictly ordered phases: all image series first, then RT Structure Sets, then RT Plans (including RT Ion Plans), then RT Doses. Each phase completes (all C-STORE-RSPs received) before the next starts, so an SCP that validates referential integrity on ingest never receives an RT object before the objects it references.

#### 5.2.5.1.3 Association Backpressure

If the remote SCP rejects an outbound Storage association with A-ASSOCIATE-RJ result *rejected-transient* (PS3.8 §9.3.4), or the TCP connection is refused, reset, or times out during establishment, the batch is rescheduled with exponential backoff (up to 15 retries) instead of failing its instances. Permanent rejections fail the batch immediately.

### 5.2.5.2 Transient SCP of the Storage SOP Classes (C-MOVE sub-operations)

When `retrieve_method = "c_move"`, a transient SCP listener accepts inbound C-STORE-RQ sub-operations from the remote PACS. The browser:

- Accepts C-STORE-RQ for all Storage SOP classes listed in 9.
- Demultiplexes sub-operations by `MoveOriginatorMessageID`.
- Sends C-STORE-RSP (Success) after parsing and buffering the received dataset.
- Returns the parsed dataset to the requesting C-MOVE operation in the browser.

## 5.2.6 Storage Commitment Service

Not implemented.

## 5.2.7 Query/Retrieve Service Class

### 5.2.7.1 SCU of the Study Root Q/R Information Model – FIND SOP Class

The browser establishes an outbound association, encodes the C-FIND identifier in the negotiated transfer syntax (Implicit VR Little Endian), and collects all C-FIND-RSP (Pending) datasets. The identifier attributes at each query level are listed in 9.

Queries are issued at three levels:
- **STUDY** level: to populate the patient/study tree.
- **SERIES** level: after expanding a study node.
- **IMAGE** level: after expanding a series node; modality-specific attributes are requested for RT and image series.

### 5.2.7.2 SCU of the Patient Root Q/R Information Model – FIND SOP Class

Not implemented. The browser uses only Study Root on outbound associations.

### 5.2.7.3 SCU of the Study Root Q/R Information Model – GET SOP Class

Used when `retrieve_method = "c_get"` (default). The browser sends a C-GET-RQ to the remote SCP and processes the resulting C-STORE-RQ sub-operations on the same association.

Two retrieval modes are available:
- **Series-level C-GET** (`retrieve_mode = "series_get"`, default): one C-GET-RQ with `QueryRetrieveLevel = SERIES` retrieves all instances in a series.
- **Parallel instance-level C-GET** (`retrieve_mode = "parallel_instance_get"`): one C-GET-RQ per instance at `QueryRetrieveLevel = IMAGE`, run in parallel up to `max_associations`.

For single-instance retrieval (e.g., opening a DICOM object), an IMAGE-level C-GET is always used.

**Proposed presentation contexts:** Study Root Q/R – Get, plus all Storage SOP classes listed in 9 (to accept the C-STORE sub-operations from the SCP). RT-specific classes are proposed with Implicit VR Little Endian only.

### 5.2.7.4 SCU of the Patient Root Q/R Information Model – GET SOP Class

Not implemented.

### 5.2.7.5 SCU of the Study Root Q/R Information Model – MOVE SOP Class

Used when `retrieve_method = "c_move"`. The browser sends a C-MOVE-RQ to the remote SCP with the local C-MOVE AE title as the move destination. A transient local SCP listener (see 5.2.5.2) receives the resulting C-STORE sub-operations.

The retrieval level is chosen by what is needed, so a whole series is never pulled for one object:

- **Whole series** (opening a series, SEG/registration loads, ZIP/anonymizer export): one C-MOVE-RQ with `QueryRetrieveLevel = SERIES`.
- **Single objects** (RT Plan, RT Dose, RT Structure Set, …): one C-MOVE-RQ at `QueryRetrieveLevel = IMAGE`.
- **Instance sets** (the images referenced by an RT Structure Set or a Key Object Selection, the RT bundle scan, workspace export): planned per series. A series the set covers completely — the number of distinct instances requested reaches the series' `NumberOfSeriesRelatedInstances` from a SERIES-level C-FIND — is moved at SERIES level; a partially requested series, or one whose size the SCP does not report, is moved instance by instance at IMAGE level.

With `retrieve_mode = "parallel_instance_get"` every retrieval, series included, is done instance by instance at IMAGE level.

C-MOVE retrievals run in parallel up to `max_associations`. Instances are handed on as the C-STORE sub-operations arrive, not after the final C-MOVE-RSP. The sub-operation counters of the first Pending C-MOVE-RSP give the progress total.

**IMAGE-level fallback:** if an IMAGE-level C-MOVE completes without delivering the instance, it is retried once at SERIES level and only the wanted instance is kept. Once such a retry succeeds, the connection uses SERIES level for the rest of the session.

QueryRetrieveLevel may be STUDY, SERIES, or IMAGE.

### 5.2.7.6 SCU of the Patient Root Q/R Information Model – MOVE SOP Class

Not implemented.

## 5.2.8 Print Management Service

Not implemented.
