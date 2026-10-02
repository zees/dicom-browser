# 7 Network and Media Communication Details

## 7.1 General

### 7.1.1 General Association Parameters

| Parameter | Value |
|-----------|-------|
| Maximum PDU size (receive) | 262144 bytes by default (`max_pdu_length`). C-GET, C-MOVE, and the transient SCP use `transfer_pdu_length` when it is set |
| Maximum PDU size (send) | Limited by the maximum length the peer announces. C-STORE data is fragmented to the acceptor's announced maximum |
| Asynchronous Operations Window | Not proposed; one outstanding operation per association |
| SOP Class Extended Negotiation | Not proposed; extended negotiation items from the peer are ignored |
| SCP/SCU Role Selection Negotiation | Proposed on C-GET associations for every Storage SOP Class (SCU role 0, SCP role 1; see 7.2.1.3). Not proposed elsewhere |
| User Identity Negotiation | SCU: optional JWT (PS3.7 D.3.3.7, User Identity Type 5), positive response not requested. SCP: not supported |
| Implementation Class UID | `2.25.175220362680028036156011002668768058626`, provided by the `dicom-ul` library |
| Implementation Version Name | `DICOM-rs 0.10.0`, provided by the `dicom-ul` library (follows the library version) |

## 7.2 Specifications

### 7.2.1 DICOM-BROWSER Application Entity (SCU)

#### 7.2.1.1 Sequencing of Real-World Activities

Each association carries one DIMSE operation, with one exception: in a Trans-Move direct send, one association carries up to `cstore_chunk_size` C-STORE operations (see 5.2.5.1). Up to `max_associations` associations per connection run concurrently, limited by a counting semaphore. The overall sequence for each operation is:

1. Acquire a semaphore permit.
2. Open a TCP connection (optionally TLS) to the remote SCP.
3. Negotiate the association (propose presentation contexts).
4. Execute the requested DIMSE operation.
5. Release the association (A-RELEASE).
6. Return the semaphore permit.

If the operation fails, the browser still attempts an A-RELEASE and closes the connection, and the error is shown in the UI. It sends A-ABORT in two cases: the user stops a running C-FIND, or a C-STORE batch fails midway.

#### 7.2.1.2 Association Parameters

| Parameter | Value |
|-----------|-------|
| Calling AE title | Configurable (`calling_ae_title`); default `DICOM_BROWSER` |
| Called AE title | Parsed from the address field (`AET@host:port`) |
| Max PDU size | See 7.1.1 |

#### 7.2.1.3 Association Initiation

In the tables below, *EVR LE* is Explicit VR Little Endian (1.2.840.10008.1.2.1) and *IVR LE* is Implicit VR Little Endian (1.2.840.10008.1.2). Transfer syntaxes are proposed in the order listed.

**Real-World Activity: Verification (C-ECHO)**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Proposed | Role |
|----------------|--------------|---------------------------|------|
| Verification | 1.2.840.10008.1.1 | EVR LE, IVR LE | SCU |

**Real-World Activity: Query (C-FIND)**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Proposed | Role |
|----------------|--------------|---------------------------|------|
| Study Root Q/R – Find | 1.2.840.10008.5.1.4.1.2.2.1 | EVR LE, IVR LE | SCU |

**Real-World Activity: Retrieve (C-GET)**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Proposed | Role |
|----------------|--------------|---------------------------|------|
| Study Root Q/R – Get | 1.2.840.10008.5.1.4.1.2.2.3 | EVR LE, IVR LE | SCU |
| Storage SOP Classes of 9.2, except RT | see 9.2 | EVR LE, IVR LE | SCP of sub-operations |
| RT Plan, RT Ion Plan, RT Dose, RT Structure Set Storage | see 9.2 | IVR LE only | SCP of sub-operations |
| SOP Class of the requested instance (IMAGE level only, if not in 9.2) | as recorded in the index | EVR LE, IVR LE | SCP of sub-operations |

Every Storage presentation context above is accompanied by an SCP/SCU Role Selection sub-item with SCU role = 0 and SCP role = 1 (PS3.7 D.3.3.4), since the browser receives the C-STORE sub-operations. The roles returned by the SCP are not checked; an SCP that declines the SCP role will not deliver instances over C-GET.

Compressed transfer syntaxes are not proposed for C-GET. An SCP that stores instances compressed must be able to decompress them, or the retrieval has to use C-MOVE.

**Real-World Activity: Retrieve (C-MOVE) and C-MOVE Push**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Proposed | Role |
|----------------|--------------|---------------------------|------|
| Study Root Q/R – Move | 1.2.840.10008.5.1.4.1.2.2.2 | EVR LE, IVR LE | SCU |

**Real-World Activity: Trans-Move Store (C-STORE)**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Proposed | Role |
|----------------|--------------|---------------------------|------|
| SOP Class of the instances in the batch (any, incl. private) | from the file meta information | Exactly the transfer syntax the instances are encoded in, compressed ones included | SCU |

#### 7.2.1.4 Association Acceptance

The DICOM-BROWSER SCU does not accept inbound associations in its primary role. See 7.2.2 for the transient C-MOVE SCP.

---

### 7.2.2 Transient C-MOVE SCP (C-STORE Sub-operation Receiver)

#### 7.2.2.1 Sequencing of Real-World Activities

The transient SCP listener runs while a DIMSE connection with `retrieve_method = "c_move"` is open (see 4.1.2). For each inbound connection it proceeds as follows:

1. Accept the A-ASSOCIATE-RQ and negotiate presentation contexts (7.2.2.2).
2. For each C-STORE-RQ: receive the dataset and send C-STORE-RSP (Success).
3. Parse the dataset and hand it to the C-MOVE operation named by the Move Originator Message ID. Discard it if no such operation is active.
4. On A-RELEASE-RQ: send A-RELEASE-RP and close.
5. On A-ABORT or a receive error: close the TCP connection.

DIMSE messages other than C-STORE-RQ (including C-ECHO-RQ) are ignored and get no response.

#### 7.2.2.2 Association Parameters

| Parameter | Value |
|-----------|-------|
| Called AE title | Not checked; any called AE title is accepted |
| Own AE title | `move_aet` (default: the calling AE title) |
| Max PDU size | `transfer_pdu_length`; falls back to `max_pdu_length` |
| Accepted callers | Any AE title, any address |

**Accepted Presentation Contexts:**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Accepted | Role |
|----------------|--------------|--------------------------|------|
| Any Storage SOP Class (standard or private) | any | The first proposed transfer syntax that `dicom-rs` supports; compressed syntaxes included | SCP |

## 7.3 Status Codes

### 7.3.1 General AE Communication and Failure Behavior and Handling

#### 7.3.1.1 Communication Failure Behavior as Association Initiator

If a TCP connection or association negotiation fails, the operation returns an error that is displayed in the browser UI. Automatic retries are limited to these cases:

| Operation | Retry |
|-----------|-------|
| C-GET | A rejected association is retried after 10, 50 and 200 ms |
| Trans-Move C-STORE batch | A transient rejection or failed TCP connect is retried with exponential backoff, up to 15 retries (5.2.5.1.3) |
| IMAGE-level C-MOVE that delivered nothing | Retried once at SERIES level (5.2.7.5) |
| C-ECHO, C-FIND, C-MOVE Push | No retry |

If an association is rejected and the only proposed abstract syntax is a private SOP Class, the error message names the likely cause.

A peer can send A-ABORT, or close the connection, before the final response. For a retrieve, that ends the operation, and the result reflects the instances actually received.

#### 7.3.1.2 Communication Failure Handling as Association Acceptor

If a PDU receive error occurs on the transient C-MOVE SCP, the SCP closes the TCP connection without sending A-ABORT. The C-MOVE operation it belongs to then completes with the instances received so far.

### 7.3.2 DIMSE Services

#### 7.3.2.1 Verification Service

| Status | Code | Behaviour |
|--------|------|-----------|
| Success | 0x0000 | Connection test reported as successful |
| Any other | — | Connection test reported as failed, with the status code |

#### 7.3.2.5 Storage Service

##### 7.3.2.5.1 SCU of the Storage SOP Classes – C-STORE (Trans-Move)

| Status | Code | Behaviour |
|--------|------|-----------|
| Success | 0x0000 | Instance counted as stored |
| Any other | — | Instance counted as failed and reported in the UI with the status code (warnings included) |

##### 7.3.2.5.2 SCP of the Storage SOP Classes – C-STORE Sub-operations (C-GET and C-MOVE)

| Status | Code | When |
|--------|------|------|
| Success | 0x0000 | Always. The response is sent as soon as the dataset has been received, before it is parsed |

The browser never returns a failure status. A dataset that cannot be parsed, or that matches no active C-MOVE operation, is reported in the UI and log only. The sending SCP therefore counts it as a completed sub-operation.

#### 7.3.2.7 Query/Retrieve Service

##### 7.3.2.7.1 SCU of the Q/R FIND SOP Classes – C-FIND

| Status | Code | Behaviour |
|--------|------|-----------|
| Pending | 0xFF00, 0xFF01 | Identifier collected |
| Success | 0x0000 | Collection complete |
| Warning | 0x0001, 0x0107, … (high nibble 0) | Logged; collection continues |
| Failure / Cancel | any other (e.g. 0xA700, 0xA900, 0xC000, 0xFE00) | Logged as an error; collection stops. Results collected so far are shown |

##### 7.3.2.7.2 SCU of the Q/R GET SOP Classes – C-GET

| Status | Code | Behaviour |
|--------|------|-----------|
| Pending | 0xFF00 | Sub-operations continue |
| Success | 0x0000 | Retrieval complete |
| Warning / Failure | any other (e.g. 0xB000, 0xA701, 0xA900, 0xC000) | Logged; retrieval ends. Instances already received are kept, and a missing instance is reported as not retrieved |

##### 7.3.2.7.3 SCU of the Q/R MOVE SOP Classes – C-MOVE

| Status | Code | Behaviour |
|--------|------|-----------|
| Pending | 0xFF00, 0xFF01 | Sub-operation counters of the first Pending response give the progress total |
| Success | 0x0000 | Retrieval complete |
| Warning | 0xBxxx (e.g. 0xB000) | Logged as a warning; instances received are kept |
| Failure | any other (e.g. 0xA701, 0xA801 *Move Destination unknown*, 0xA900, 0xC000) | Reported as a failure; instances already received are kept |

For a C-MOVE Push (5.2.7.5.1), a final status of 0x0000, 0xB000 or 0xB006 counts as done, and any other status (including 0xB007) as failed.

### 7.3.3 DICOM Web Services

#### 7.3.3.1 Common Transaction as User Agent

Any 2xx response is treated as success. Any other response is treated as a failure of that request and shown in the UI with the status code and response body. Redirects are followed, except across hosts when a client certificate is configured (8.6).

#### 7.3.3.2 Transaction-Specific Handling

| Transaction | HTTP Status | Behaviour |
|-------------|-------------|-----------|
| QIDO-RS | 200 | Results (an empty JSON array or empty body means no matches) |
| QIDO-RS | 204 | No matches |
| QIDO-RS | other | Query failed |
| WADO-RS | 200 | Instance, metadata, or bulk data received |
| WADO-RS | 406 | Failure; the message names the configured instance encoding (6.3) |
| STOW-RS | 200, 202 | Success; the response body (Failed SOP Sequence, Warning Reason) is not examined |
| STOW-RS | 409, other 4xx/5xx | Failure for that instance |
| STOW-RS | 415 | Failure; the message names the configured instance encoding (6.3) |
| STOW-RS | no response / connection error | Retried (5.3.2.3) |
| SEND-RS POST | 202 | Accepted; progress polled |
| SEND-RS POST | 409 | Failure: duplicate Transaction UID |
| SEND-RS GET | 200 / 202 | Final / pending result |
| SEND-RS GET | 404 / 410 | Failure: unknown / expired transaction |
| OPTIONS | any | Only the connection test and change-feed discovery depend on it |
| DELETE (non-standard) | 200 / 404 / 405 | Deleted / nothing matched / not supported |

## 7.4 Media Interchange

No Media Storage Application Profile is supported (see 1.4). The browser reads and writes individual Part 10 files:

- **Reading.** The file system backend reads any Part 10 file in a folder tree. A DICOMDIR is not interpreted as a directory of the File-set.
- **Writing.** These features write each instance as a Part 10 file in the transfer syntax it was received in:
  - Trans-Move to a file system connection
  - the tree's "Download…" action
  - "Create Zip file…"
  - the anonymizer

  The files are laid out in `flat`, `patient`, or `patient/study/series` folders (6.4). No DICOMDIR is written.
- **File meta information.** For instances received over the network, the browser writes a file meta group. The group contains Media Storage SOP Class/Instance UID, Transfer Syntax UID, and the dicom-rs Implementation Class UID and Version Name (7.1.1). Files that already exist on disk are copied unchanged.

## 7.5 Support of Extended Character Sets

See 1.7.
