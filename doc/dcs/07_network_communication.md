# 7 Network and Media Communication Details

## 7.1 General

### 7.1.1 General Association Parameters

| Parameter | Value |
|-----------|-------|
| Maximum PDU size (receive) | 65536 bytes (configurable via `max_pdu_length`) |
| Maximum PDU size (send) | 65536 bytes (configurable; separate `transfer_pdu_length` for retrieval) |
| Asynchronous operations | Not supported |
| Extended Negotiation | Not supported; extended negotiation items from the SCP are silently ignored |
| User Identity Negotiation | SCU: optional JWT bearer token (PS3.7 D.3.3.7, IdentityType 5); SCP: not supported |
| Implementation Class UID | Delegated to `dicom-ul` library (no explicitly registered UID) |
| Implementation Version Name | Not set |

## 7.2 Specifications

### 7.2.1 DICOM-BROWSER Application Entity (SCU)

#### 7.2.1.1 Sequencing of Real-World Activities

The SCU processes one DIMSE operation per association, except for Trans-Move direct sends, where one association carries up to `cstore_chunk_size` C-STORE operations (see 5.2.5.1). Multiple concurrent associations are supported up to `max_associations` via a counting semaphore. The overall sequence for each operation is:

1. Acquire a semaphore permit.
2. Open a TCP connection to the remote SCP.
3. Negotiate the association (propose presentation contexts).
4. Execute the requested DIMSE command.
5. Release the association (A-RELEASE).
6. Return the semaphore permit.

On error at any step: send A-ABORT and close the connection; return an error to the UI.

#### 7.2.1.2 Association Parameters

| Parameter | Value |
|-----------|-------|
| Calling AE title | Configurable (`calling_ae_title`); default `DICOM_BROWSER` |
| Called AE title | Parsed from the address field (`AET@host:port`) |
| Max PDU size | Configurable (`max_pdu_length`); default 65536 |

#### 7.2.1.3 Association Initiation

**Real-World Activity: C-ECHO (Verification)**

Proposed presentation context: Verification SOP class (1.2.840.10008.1.1) with Implicit VR Little Endian.

**Real-World Activity: C-FIND (Query)**

Proposed presentation context: Study Root Q/R – Find (1.2.840.10008.5.1.4.1.2.2.1) with Implicit VR Little Endian.

**Real-World Activity: C-GET (Retrieve)**

Proposed presentation contexts:

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Proposed |
|----------------|--------------|---------------------------|
| Study Root Q/R – Get | 1.2.840.10008.5.1.4.1.2.2.3 | Implicit VR LE, Explicit VR LE |
| Storage SOP classes (see 9) | various | Implicit VR LE, Explicit VR LE (except RT-specific: Implicit VR LE only) |

If the instance's SOP class is not in the standard storage class list, an additional presentation context for that specific SOP class is also proposed.

**Real-World Activity: C-MOVE (Retrieve)**

Proposed presentation context: Study Root Q/R – Move (1.2.840.10008.5.1.4.1.2.2.2) with Implicit VR Little Endian.

**Real-World Activity: C-STORE (Trans-Move)**

Proposed presentation context: the specific Storage SOP class of the instance being forwarded, with Implicit VR Little Endian and Explicit VR Little Endian (or Implicit VR Little Endian only for RT-specific classes).

#### 7.2.1.4 Association Acceptance

The DICOM-BROWSER SCU does not accept inbound associations in its primary role. See 7.2.2 for the transient C-MOVE SCP.

---

### 7.2.2 Transient C-MOVE SCP (C-STORE Sub-operation Receiver)

#### 7.2.2.1 Sequencing of Real-World Activities

The transient SCP listener is started when `retrieve_method = "c_move"`. It listens on a configurable local port. For each inbound connection:

1. Accept A-ASSOCIATE-RQ and negotiate presentation contexts for all Storage SOP classes listed in 9.
2. For each C-STORE-RQ received: extract `MoveOriginatorMessageID`, parse the dataset, forward to the matching C-MOVE operation.
3. Send C-STORE-RSP (Success).
4. On A-RELEASE-RQ: send A-RELEASE-RP and close.
5. On error: send A-ABORT and close.

#### 7.2.2.2 Association Parameters

| Parameter | Value |
|-----------|-------|
| Called AE title | Same as calling AE title (configurable; default `DICOM_BROWSER`) |
| Max PDU size | Configurable (`transfer_pdu_length`; falls back to `max_pdu_length`) |
| Accepted callers | Any AE title |

**Accepted Presentation Contexts:**

| Abstract Syntax | SOP Class UID | Transfer Syntaxes Accepted |
|----------------|--------------|--------------------------|
| Storage SOP classes (see 9) | various | Implicit VR LE, Explicit VR LE |

## 7.3 Status Codes

### 7.3.1 General AE Communication and Failure Behavior and Handling

#### 7.3.1.1 Communication Failure Behavior as Association Initiator

If a TCP connection or association negotiation fails, the operation returns an error displayed in the browser UI. No automatic retry is performed.

#### 7.3.1.2 Communication Failure Handling as Association Acceptor

If a PDU receive error occurs on the transient C-MOVE SCP listener, the SCP sends A-ABORT and closes the TCP connection.

### 7.3.2 DIMSE Services

#### 7.3.2.5 Storage Service

##### 7.3.2.5.1 SCU of the Storage SOP Classes – C-STORE (Trans-Move)

| Status | Code | Meaning |
|--------|------|---------|
| Success | 0x0000 | Destination accepted the instance |

Any non-zero C-STORE-RSP status from the destination is treated as a failure and surfaced to the UI.

##### 7.3.2.5.2 Transient SCP – C-STORE (C-MOVE Sub-operations)

| Status | Code | Meaning |
|--------|------|---------|
| Success | 0x0000 | Instance received and forwarded to the C-MOVE operation |
| Failure – Unable to Process | 0xC000 | Parse error or no matching C-MOVE operation |

#### 7.3.2.7 Query/Retrieve Service

##### 7.3.2.7.1 SCU of the Q/R FIND SOP Classes – C-FIND

Pending (0xFF00 / 0xFF01) responses are collected; Success (0x0000) terminates collection; any other status code is logged as an error and collection stops.

##### 7.3.2.7.2 SCU of the Q/R GET SOP Classes – C-GET

| Status | Code | Meaning |
|--------|------|---------|
| Pending | 0xFF00 | One sub-operation completed |
| Success | 0x0000 | All sub-operations succeeded |
| Warning – Incomplete | 0xB000 | Some sub-operations succeeded, some failed |
| Failure | 0xA700–0xA900, 0xC000 | Retrieval failed |

##### 7.3.2.7.3 SCU of the Q/R MOVE SOP Classes – C-MOVE

| Status | Code | Meaning |
|--------|------|---------|
| Pending | 0xFF00 | One sub-operation completed |
| Success | 0x0000 | All sub-operations succeeded |
| Warning – Incomplete | 0xB000 | Some sub-operations succeeded, some failed |
| Failure | 0xA700–0xA900, 0xC000 | Retrieval failed |

### 7.3.3 DICOM Web Services

#### 7.3.3.1 Common Transaction as User Agent

Non-2xx HTTP responses from the upstream server are treated as errors and surfaced to the browser UI.

| HTTP Status | Handling |
|-------------|---------|
| 2xx | Success |
| 4xx, 5xx | Treated as operation failure; displayed in UI |
