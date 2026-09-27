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

The browser acts as Storage SCU for **Trans-Move (direct store)**. When copying from any backend, or from local files, to a DIMSE destination, it sends the instances to the remote node in batches. Each association carries up to `cstore_chunk_size` C-STORE operations of one Storage SOP Class, with incrementing Message IDs, and up to `max_associations` such associations run concurrently. The association is closed with A-RELEASE after the last C-STORE-RSP, or with A-ABORT if the batch fails.

**Proposed SOP Classes:** one presentation context per association, for the Storage SOP Class of the instances in the batch. The class is taken from the Media Storage SOP Class UID of the first object and may be any class, standard or private; the list in 9.2 does not restrict it.

**Transfer Syntaxes Proposed:** exactly one, the transfer syntax the instances are already encoded in. For local files, batches are split so that all instances on one association share one transfer syntax. For backend sources, the syntax of the first retrieved instance is proposed.

#### 5.2.5.1.1 Transcoding of Transfer Syntaxes

Each dataset is written in the transfer syntax accepted for the presentation context. Only the source transfer syntax is proposed, so no transcoding normally takes place. Compressed pixel data is never decompressed or recompressed. If the remote SCP does not accept the proposed syntax, the association fails for that batch.

#### 5.2.5.1.2 Send Ordering of RT Objects

Within one Trans-Move transfer, instances are sent in four strictly ordered phases: all image series first, then RT Structure Sets, then RT Plans (including RT Ion Plans), then RT Doses. Each phase completes (all C-STORE-RSPs received) before the next starts, so an SCP that validates referential integrity on ingest never receives an RT object before the objects it references.

#### 5.2.5.1.3 Association Backpressure

A batch is rescheduled with exponential backoff (up to 15 retries) instead of failing its instances in these cases:

- the remote SCP rejects the Storage association with A-ASSOCIATE-RJ result *rejected-transient* (PS3.8 §9.3.4)
- the TCP connection is refused, reset, or times out during establishment

Permanent rejections fail the batch immediately. If a rejected association proposed only a private SOP Class, the error message says so.

### 5.2.5.2 SCP of the Storage SOP Classes (Retrieve Sub-operations)

The browser accepts C-STORE-RQ in two situations, and only as part of its own retrieve requests:

1. **C-GET sub-operations** arrive on the C-GET association itself (see 5.2.7.3). Only the Storage SOP Classes proposed on that association can be received.
2. **C-MOVE sub-operations** arrive on the transient listener (see 4.1.2 and 7.2.2). The listener accepts **any** SOP Class, standard or private.

In both cases the browser:

- Sends C-STORE-RSP with status Success (0x0000) as soon as the dataset has been received, before parsing it.
- Parses the dataset afterwards and hands it to the requesting retrieve. A dataset that fails to parse is reported as an error in the browser, but the response has already been sent.
- For C-MOVE, routes instances by Move Originator Message ID. An instance that matches no active C-MOVE request is logged and discarded.

Received instances are not kept as DICOM files unless the user asks for it (Trans-Move to a file system destination, ZIP export, anonymizer). See 8.7.3 for the caches that are kept.

## 5.2.6 Storage Commitment Service

Not implemented.

## 5.2.7 Query/Retrieve Service Class

### 5.2.7.1 SCU of the Study Root Q/R Information Model – FIND SOP Class

The browser establishes an outbound association, proposing Explicit VR Little Endian and Implicit VR Little Endian. It encodes the C-FIND identifier in the accepted transfer syntax and collects all C-FIND-RSP (Pending) datasets. The identifier attributes at each query level are listed in 9.3.

Queries are issued at three levels:
- **STUDY** level: to populate the patient/study tree.
- **SERIES** level: after expanding a study node. A SERIES-level query for Number of Series Related Instances is also used to size progress bars and to choose the C-MOVE level (5.2.7.5).
- **IMAGE** level: after expanding a series node; modality-specific attributes are requested for RT and image series.

Relational queries are not used. Every query below STUDY level carries the unique keys of the levels above it. If the user stops a running query, the association is aborted (A-ABORT). C-CANCEL is not used.

### 5.2.7.2 SCU of the Patient Root Q/R Information Model – FIND SOP Class

Not implemented. The browser uses only Study Root on outbound associations.

### 5.2.7.3 SCU of the Study Root Q/R Information Model – GET SOP Class

Used when `retrieve_method = "c_get"` (default). The browser sends a C-GET-RQ to the remote SCP and processes the resulting C-STORE-RQ sub-operations on the same association.

Two retrieval modes are available:
- **Series-level C-GET** (`retrieve_mode = "series_get"`, default): one C-GET-RQ with `QueryRetrieveLevel = SERIES` retrieves all instances in a series.
- **Parallel instance-level C-GET** (`retrieve_mode = "parallel_instance_get"`): one C-GET-RQ per instance at `QueryRetrieveLevel = IMAGE`, run in parallel up to `max_associations`.

For single-instance retrieval (e.g., opening a DICOM object), an IMAGE-level C-GET is always used.

**Proposed presentation contexts:** Study Root Q/R – Get, plus the Storage SOP Classes listed in 9.2 (to receive the C-STORE sub-operations). For an IMAGE-level C-GET, the SOP Class of the requested instance is also proposed if it is not in that list. A SERIES-level C-GET proposes only the 9.2 list, so a series whose instances belong to other SOP Classes can only be retrieved instance by instance or with C-MOVE. See 7.2.1.3 for the transfer syntaxes.

If the association is rejected, establishment is retried after 10, 50 and 200 ms before the retrieval fails.

### 5.2.7.4 SCU of the Patient Root Q/R Information Model – GET SOP Class

Not implemented.

### 5.2.7.5 SCU of the Study Root Q/R Information Model – MOVE SOP Class

Used when `retrieve_method = "c_move"`. The browser sends a C-MOVE-RQ to the remote SCP with the C-MOVE AE title (`move_aet`) as the Move Destination. The transient local SCP listener (see 5.2.5.2) receives the resulting C-STORE sub-operations. The remote SCP must be configured with this AE title, the browser's host address, and the C-MOVE port.

The retrieval level depends on what is needed, so a whole series is never pulled for one object:

- **Whole series** (opening a series, SEG/registration loads, ZIP/anonymizer export): one C-MOVE-RQ with `QueryRetrieveLevel = SERIES`.
- **Single objects** (RT Plan, RT Dose, RT Structure Set, …): one C-MOVE-RQ at `QueryRetrieveLevel = IMAGE`.
- **Instance sets** (the images referenced by an RT Structure Set or a Key Object Selection, the RT bundle scan, workspace export): planned per series. If the set covers a whole series, that series is moved at SERIES level. "Covers" means the number of distinct instances requested reaches the series' Number of Series Related Instances, taken from a SERIES-level C-FIND. A series that is only partly requested, or whose size the SCP does not report, is moved instance by instance at IMAGE level.

With `retrieve_mode = "parallel_instance_get"` every retrieval, series included, is done instance by instance at IMAGE level.

C-MOVE retrievals run in parallel up to `max_associations`. Instances are handed on as the C-STORE sub-operations arrive, not after the final C-MOVE-RSP. The sub-operation counters of the first Pending C-MOVE-RSP give the progress total.

**IMAGE-level fallback:** if an IMAGE-level C-MOVE completes without delivering the instance, it is retried once at SERIES level and only the wanted instance is kept. Once such a retry succeeds, the connection uses SERIES level for the rest of the session.

For retrieval into the browser, QueryRetrieveLevel is SERIES or IMAGE; STUDY level is not used.

#### 5.2.7.5.1 C-MOVE Push (Third-Party Move)

Trans-Move can also run as a *C-MOVE Push* from a DIMSE source. The browser sends a C-MOVE-RQ to the source SCP with a user-entered destination AE title as the Move Destination. The source then sends the instances straight to that destination; nothing passes through the browser and no local listener is involved. The destination AE must be known to the source SCP.

- One C-MOVE-RQ at `QueryRetrieveLevel = SERIES` is issued per series in the selection. For a study selection, the series are first found with a SERIES-level C-FIND.
- Progress is taken from the sub-operation counters of the Pending C-MOVE-RSPs.
- Final status 0x0000, 0xB000 or 0xB006 counts as done (the warnings are reported). Any other status, including 0xB007, counts as a failure for that series.
- The association is not retried on rejection.

### 5.2.7.6 SCU of the Patient Root Q/R Information Model – MOVE SOP Class

Not implemented.

## 5.2.8 Print Management Service

Not implemented.
