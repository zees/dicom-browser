# 8 Security

## 8.1 Introduction

The DICOM Browser supports encrypted transport for all network connections using TLS. DICOM-TLS (PS3.15) is supported for DIMSE connections; HTTPS is supported for DICOMweb connections. Both use the `rustls` library (memory-safe Rust, no OpenSSL). Mutual TLS (client certificate authentication) is supported per connection for DIMSE, DICOMweb and FHIR. The transient C-MOVE SCP of a TLS connection accepts DICOM-TLS as well as plain associations (8.3); the FHIR webhook listener accepts plain connections only.

**ATNA mode** (Settings → ATNA / Audit, 6.6) makes the browser an IHE ATNA Secure Application: it records an audit trail of PHI access and sends it to an Audit Record Repository (8.4.6), and it admits only mutually authenticated TLS connections (8.4.2). The claim is detailed in the IHE Integration Statement (`doc/ihe-integration-statement.md`).

Optional JWT Bearer token authentication can be configured per-connection: for DIMSE via User Identity Negotiation (PS3.7 D.3.3.7), and for DICOMweb via HTTP `Authorization: Bearer` headers.

## 8.2 External Network Requirements

- The browser and its peers must be reachable over TCP/IP.
- For DICOM-TLS: the server's certificate must be trusted by the browser's certificate store (OS trust store plus the user-managed `trusted_certs.pem` bundle).
- For DICOM-TLS with mutual authentication: the client certificate and its private key must be available to the browser as PEM files, and the issuing CA must be trusted by the peer.
- For HTTPS: standard PKI trust chains apply; custom CA certificates can be added via the in-application trust workflow.
- No time synchronization (NTP) requirement is enforced by the browser. In ATNA mode the audit messages carry the workstation clock's time, so the operating system must keep it synchronised (IHE Consistent Time); the browser does not check.
- In ATNA mode: the Audit Record Repository must be reachable over TCP (syslog over TLS, default port 6514) or UDP (default port 514), or the OpenTelemetry collector over HTTPS, and must trust the audit client certificate.

## 8.3 TCP Port Configuration

By default, the browser listens only on a loopback port used to hand files to an already running instance (Windows only; ephemeral port on 127.0.0.1, protected by a random token). Two listeners on all interfaces (`0.0.0.0`) are opened only when the corresponding feature is in use:

| Interface | Bound to | Port | When open | Configurable |
|-----------|----------|------|-----------|--------------|
| Transient C-MOVE SCP (DICOM; also DICOM-TLS for a TLS connection) | `0.0.0.0` | `move_port`, else derived from `move_aet` (`RET<port>`), else 11112 | While a DIMSE connection with `retrieve_method = "c_move"` is open | Yes (`move_port`, `move_aet`) |
| FHIR rest-hook listener (HTTP, plain) | `0.0.0.0` | `webhook_bind_port` (default 9090) | While at least one FHIR subscription is monitored | Yes (`webhook_bind_port`) |
| Single-instance IPC (Windows) | `127.0.0.1` | ephemeral | Always | No |
| All outbound connections | — | Peer's port | — | Via address field |

The FHIR webhook listener does not use TLS and does not authenticate the caller. The C-MOVE SCP of a connection without TLS does neither. Both should only be reachable from the peers that need them (the PACS that performs the C-MOVE, and the FHIR server that sends notifications).

**C-MOVE SCP over TLS.** For a connection with DICOM-TLS and a client certificate, the C-MOVE SCP accepts both kinds of association on the same port, telling them apart by the first byte the archive sends. On a TLS association it presents the connection's own certificate (which must therefore also be valid for server authentication) and asks for the archive's. A certificate the archive sends is verified like a server certificate (8.4.2): it must chain to the OS trust store or a pinned CA, or be pinned itself, and be within its validity period. Outside ATNA mode the archive need not send one, and plain associations are still accepted, so an archive configured to push without TLS keeps working.

In ATNA mode the C-MOVE SCP accepts only DICOM-TLS with a valid client certificate; plain associations and TLS without a certificate are refused and audited (Node Authentication). This applies from the next association after the mode is switched. The FHIR webhook listener is not opened, and switching ATNA mode on closes a running one.

## 8.4 DICOM Security Profiles Support

### 8.4.1 Secure Use and User Identity Profiles

When a `jwt_token` is configured for a DIMSE connection, the browser includes a User Identity sub-item with `IdentityType = 5 (JWT)` in the A-ASSOCIATE-RQ for every outbound association. The token is stored in plain text in `connections.toml` (8.7.3). When no token is configured, no User Identity sub-item is sent.

The transient C-MOVE SCP does not perform User Identity validation on inbound associations.

### 8.4.2 Secure Transport Connection Profiles

The browser supports the following PS3.15 Annex B profiles for DIMSE connections:

| Profile | Support |
|---------|---------|
| Basic TLS Secure Transport Connection Profile | Yes |
| TLS 1.3 Secure Transport Connection Profile | Yes |
| AES TLS Secure Transport Connection Profile | Yes (via TLS 1.2 cipher negotiation) |

**TLS implementation:** `rustls` library.

**Protocol versions:** TLS 1.2 and TLS 1.3 are both offered; the server selects.

**Cipher suites:** Delegated to `rustls` defaults; known-weak suites (RC4, 3DES, NULL cipher, anonymous cipher) are not offered.

**Certificate verification:** Server certificates are verified against the OS native trust store combined with the user-managed PEM bundle (`~/.config/dicom_browser/trusted_certs.pem`). Certificates can be imported via the in-application trust workflow, which fetches the server's certificate chain, shows the leaf certificate's details, and adds it to the PEM bundle on user confirmation. A pinned certificate replaces the chain-of-trust check, not the validity period: an expired or not-yet-valid server certificate is refused even when pinned.

**ATNA mode:** every DIMSE connection must use TLS and present a client certificate; a connection that does not is refused before any association is attempted, with a message naming the setting. The same holds for C-ECHO.

**Client certificates:** Supported per connection (mutual TLS). When `tls_client_cert` is configured, the browser presents that certificate chain whenever the peer sends a TLS CertificateRequest. The certificate chain is read from a PEM file (leaf first); the private key is read from `tls_client_key`, or from the certificate file itself when that setting is absent. Only unencrypted PKCS#8, PKCS#1 and SEC1 keys are accepted — encrypted keys and PKCS#12 (`.pfx`/`.p12`) archives must be converted to PEM first. The configuration stores file paths only; no key material is written to `connections.toml`.

### 8.4.3 Media Storage Security Profiles

Not implemented.

### 8.4.4 Attribute Confidentiality Profiles

The anonymizer implements the **Basic Application Level Confidentiality Profile** (PS3.15 Annex E) with the options listed in 1.6. It processes each instance in this order:

1. **Private attributes:** removed, or kept only for the safe private blocks of Table E.3.10-1 (*Retain Safe Private*).
2. **Profile actions:** the Table E.1-1 actions (`X`, `Z`, `D`, `U`, `K`, and the option columns) are applied recursively, sequences included.
3. **UIDs:** every remaining UID is replaced with `2.25.` + a hash of the original and a seed, unless *Retain UIDs* is selected. The seed is random per job, or entered by the user so that repeated jobs map UIDs the same way. The mapping is consistent within a job, so references between the de-identified objects (e.g. an RT Structure Set and its images) stay intact.
4. **Dates:** DA/DT values follow the profile table (removed, emptied, or replaced with the fixed dummy `19000101` — no ordering or interval between dates survives; DA/DT attributes the table does not list are treated as `X/D`), are kept (*Retain Longitudinal Full Dates*), or are all shifted by one offset for the whole job (*Modified Dates*). The offset is either fixed, chosen so the earliest Study Date lands on a given date, or random within a bound. TM values are not shifted.
5. **Identity:** Patient's Name, Patient ID, Birth Date and Other Patient IDs are replaced as configured, and user-defined rules are applied.
6. **Defacing** (*Clean Recognizable Visual Features*, when configured): a cut plane and a dental block, positioned by the operator in patient coordinates per frame of reference (or carried over rigid Spatial Registrations in the job), remove the face. Single-frame images with Image Position, Image Orientation and Pixel Spacing have their stored pixels in the removed region set to air and are written in Explicit VR Little Endian; RT Structure Set contours are cut with a polygon difference; Segmentation frames have the removed voxels cleared. Images without plane geometry must be left out or explicitly written unmasked; enhanced multi-frame images are refused. Defaced images and Segmentations get Recognizable Visual Features (0028,0302) = `NO`; defaced objects add code `113102` when the Basic Profile is claimed. *Retain UIDs* is not allowed with defacing.
7. **Provenance:** Patient Identity Removed (0012,0062), De-identification Method (0012,0063) and De-identification Method Code Sequence (0012,0064) are written (9.1.4). The application appends itself to Contributing Equipment Sequence (0018,A001) with Purpose of Reference (109104, DCM, "De-identifying Equipment"), Manufacturer `IHE-RO Tooling`, Manufacturer's Model Name `DICOM Browser` and the application version in Software Versions; items already present are kept. No Contribution DateTime or operator is recorded. Original Attributes Sequence (0400,0561) is removed.
8. **File meta:** the file meta group is updated to the new SOP Instance UID. Source Application Entity Title and the private information fields are removed.

If the chosen settings deviate from the Basic Profile in a way no option covers (e.g. keeping all private attributes or the real birth date), Patient Identity Removed is set to `NO`. The code sequence is then omitted, and the method text names what was kept.

**Not supported:** removal of burned-in annotations (*Clean Pixel Data*; the Strict preset refuses instances likely to carry them instead, 8.4.4.11), *Clean Graphics*, *Clean Structured Content* and *Clean Descriptors*. *Clean Recognizable Visual Features* covers the face only (not ears or other features), and whether it is gone is the operator's judgement of the preview. Structured content is treated as ordinary attributes. The output is not certified and must be reviewed before release.

The subsections below describe the attribute handling in detail.

#### 8.4.4.1 Profile Table

The Table E.1-1 actions are compiled into the application. The table is generated from the online "current" edition of PS3.15 and has 655 rows. Three of them are repeating-group patterns: Curve Data (50xx,xxxx), Overlay Data (60xx,3000) and Overlay Comments (60xx,4000).

- A row applies wherever its attribute occurs, at any sequence nesting level. The items of a sequence are processed before the action on the sequence itself. An instance with sequences nested deeper than 32 levels is not written, because the levels below were not processed.
- An attribute that is not in the table is **kept unchanged** by this step. UIDs, dates and private attributes are still handled by their own steps.
- The application has no IOD type information for an attribute. Each compound action is therefore resolved to the least destructive alternative that still de-identifies, so that Type 1 attributes stay present.

| Table E.1-1 action | Rows | Action applied |
|--------------------|------|----------------|
| `X` | 415 | Removed |
| `Z` | 42 | Replaced with a zero-length value |
| `D` | 93 | Replaced with a dummy value (8.4.4.2) |
| `U` | 55 | Replaced with a new UID (8.4.4.5) |
| `X/Z` | 11 | Zero-length value |
| `X/D` | 23 | Dummy value |
| `X/Z/D` | 8 | Dummy value |
| `Z/D` | 6 | Dummy value |
| `X/Z/U*` | 2 | Sequence kept; the UIDs inside it are replaced |

With no options selected, the table therefore removes 415 attributes, empties 53, replaces 130 with dummy values and remaps 57 UID attributes.

#### 8.4.4.2 Dummy Values

A `D` action writes a fixed value that is valid for the attribute's VR:

| VR | Value written |
|----|---------------|
| PN, AE | `ANONYMOUS` |
| LO, SH, ST, LT, UT, UC, CS | `ANONYMIZED` |
| DA | `19000101` |
| TM | `000000` |
| DT | `19000101000000` |
| AS | `000Y` |
| IS, DS | `0` |
| US, SS, UL, SL, UV, SV, FL, FD, OW | `0` |
| UR | `http://localhost/anonymized` |
| UI | The replacement UID of the original value (8.4.4.5) |
| SQ, AT, OB and other binary VRs | Zero-length value |

A `D` action on a sequence therefore leaves an **empty sequence**. The exception is Content Sequence (0040,A730), whose content tree is kept so that Structured Reports and Key Object Selection documents still reference their images. The profile is applied inside each content item like anywhere else: referenced and observation UIDs are replaced (8.4.4.5), and Date, Time, DateTime and Person Name values get the dummy values above. Text Value (0040,A160) is not listed in Table E.1-1; inside a content item it is replaced with `ANONYMIZED`, in every preset. Coded entries (Concept Name and Concept Code Sequences) are kept as they are.

#### 8.4.4.3 Option Columns

Each option enables one column of Table E.1-1. A `K` in an enabled column keeps the value. A `C` (clean) is only honoured for *Modified Dates*, where the value is kept so that the date step can shift it. Every other `C` falls back to the basic action, because no other cleaning is implemented.

| Option | Rows with `K` | Rows with `C` | Effect of `C` |
|--------|---------------|---------------|---------------|
| Retain Longitudinal Temporal Information with Full Dates | 169 | 0 | — |
| Retain Longitudinal Temporal Information with Modified Dates | 0 | 169 | Kept, then shifted (8.4.4.6) |
| Retain UIDs | 60 | 0 | — |
| Retain Device Identity | 48 | 11 | Basic action |
| Retain Patient Characteristics | 14 | 5 | Basic action |
| Retain Institution Identity | 10 | 0 | — |
| Clean Descriptors | 0 | 140 | Basic action |

The Full Dates and Modified Dates options are mutually exclusive. The setting for Clean Descriptors is stored with the job but has no effect, and code 113105 is never written (9.1.4).

#### 8.4.4.4 Patient Identity

After the profile table has run, the patient identity is written as configured. These settings always override the table.

| Attribute | Tag | Settings | Default |
|-----------|-----|----------|---------|
| Patient's Name | (0010,0010) | Fixed text, or zero-length | `ANONYMOUS` |
| Patient ID | (0010,0020) | Fixed text, or zero-length | `ANON001` |
| Patient's Birth Date | (0010,0030) | Zero-length; year only (`YYYY0101`); or kept | Zero-length |
| Accession Number, Study ID, Other Patient IDs | (0008,0050), (0020,0010), (0010,1000) | Zero-length when *Other IDs* is selected | Selected |
| Other Patient IDs Sequence | (0010,1002) | Removed when *Other IDs* is selected | Selected |

When dates are shifted, the birth date is shifted by the same offset before the year-only reduction, so that the patient's age stays correct. The *Other IDs* setting applies to the top-level dataset. Table E.1-1 already empties or removes these attributes at every level.

Keeping the real birth date is not covered by any PS3.15 option. A job that keeps it writes Patient Identity Removed = `NO` (see above).

#### 8.4.4.5 UIDs

Every attribute with VR UI is replaced, at every nesting level, including UID attributes that Table E.1-1 does not list. These values are never replaced:

- empty values;
- values under the DICOM root `1.2.840.10008.` (SOP Classes, Transfer Syntaxes, well-known instances);
- SOP Class UID (0008,0016), Media Storage SOP Class UID (0002,0002), Transfer Syntax UID (0002,0010), Implementation Class UID (0002,0012) and Referenced SOP Class UID in File (0004,1510), so that private SOP Classes are preserved.

A replacement UID is `2.25.` followed by the first 16 bytes of SHA-256(seed, 0x00, original UID), read as an unsigned 128-bit integer. One mapping is shared by all instances of a job, so every reference to an instance, series, study or frame of reference points to the same new UID. The same seed gives the same UIDs in a later job, so follow-up data can be linked. Anyone who has the seed and the original data can recompute the mapping, so a saved seed must be protected like the original data.

With *Retain UIDs*, no UID is replaced.

#### 8.4.4.6 Dates and Times

| Date setting | Option claimed | DA and DT values | TM values |
|--------------|----------------|------------------|-----------|
| Remove | none | Per Table E.1-1 (zero-length, removed, or `19000101`) | Per Table E.1-1 |
| Shift by a fixed number of days | Modified Dates | Shifted by the offset | Kept where Table E.1-1 has `C` under Modified Dates, otherwise per the table |
| Shift so the earliest Study Date falls on a chosen date | Modified Dates | Shifted by the offset | As above |
| Shift by a random offset within ±N days | Modified Dates | Shifted by the offset | As above |
| Keep | Full Dates | Kept where Table E.1-1 has `K` under Full Dates, otherwise per the table | Same as DA and DT |

In the shift modes:

- One offset applies to the whole job, so intervals between studies are kept exactly.
- **Every** DA and DT value still present after the profile table is shifted, at every nesting level, including attributes that Table E.1-1 does not list.
- For DT, only the date part is shifted; the time, fraction and UTC offset are kept. A DT value with less than a full date (year or year and month only) is kept unchanged.
- A value that cannot be parsed is kept unchanged, and a warning is logged.
- The random offset is derived from the seed and the original Patient ID, so the same seed gives the same offset for the same patient.
- If no usable Study Date is found for the anchored shift, the job falls back to *Remove*.

#### 8.4.4.7 Private Attributes

A private attribute is any attribute in an odd group other than 0001, 0003, 0005, 0007 and FFFF. Private attributes are handled at every nesting level, before the profile table is applied.

| Setting | Result | Claim |
|---------|--------|-------|
| Remove all | All private attributes removed | Basic Profile |
| Retain safe | Only the attributes in PS3.15 Table E.3.10-1 are kept | Basic Profile + 113111 |
| Retain all | All private attributes kept | Patient Identity Removed = `NO`, no code sequence |

The safe list ships with the application and has 479 entries. An entry is matched by group, element offset within the block, and Private Creator value, because the block number is assigned per dataset. A Private Creator element is kept only while its block still contains a safe attribute. A private attribute whose block has no Private Creator element is always removed.

#### 8.4.4.8 Presets

The anonymizer offers four presets. Changing any setting of Full, Research or Pseudonymize turns the preset into *Custom*. Strict cannot be changed except for its Patient ID (8.4.4.11).

| Setting | Full de-identification | Strict (locked) | Research | Pseudonymize only |
|---------|------------------------|-----------------|----------|-------------------|
| Patient's Name / Patient ID | `ANONYMOUS` / `ANON001` | `ANONYMOUS` / editable, default `ANON-` + 8 random hex digits | `ANONYMOUS` / `ANON001` | `ANONYMOUS` / `ANON001` |
| Other IDs | Replaced | Replaced | Replaced | Replaced |
| Birth Date | Zero-length | Zero-length | Zero-length | Kept |
| Patient Characteristics | Per Table E.1-1 | Per Table E.1-1 | Retained | Retained |
| UIDs | Replaced | Replaced, seed never saved | Replaced | Replaced |
| Dates | Per Table E.1-1 | Per Table E.1-1 | Shifted by −3650 days | Kept |
| Private attributes | Removed | Removed | Removed | All kept |
| Device Identity | Per Table E.1-1 | Per Table E.1-1 | Retained | Retained |
| Institution Identity | Per Table E.1-1 | Per Table E.1-1 | Per Table E.1-1 | Retained |
| Defacing | Optional | Required for head and neck images; images without Body Part Examined need defacing or an operator confirmation | Optional | Optional |
| Patient Identity Removed | `YES` | `YES` | `YES` | `NO` |

*Pseudonymize only* is not a PS3.15 profile, and is labelled as such in the application.

#### 8.4.4.9 User-Defined Changes

The operator can add rules that delete or set attributes at a path through sequences, including private attributes. Rules run after the profile and the identity settings, so a rule always takes effect. Rules are not checked against the profile: a rule that puts identifying data back does not change Patient Identity Removed or the code sequence. Responsibility for such rules lies with the operator.

#### 8.4.4.10 Effects on Specific Objects

With no retain options selected, Table E.1-1 has the following results. They are listed because they affect how the copies can be used:

| Object | Attribute | Result |
|--------|-----------|--------|
| SR, Key Object Selection | Content Sequence (0040,A730) | Kept, with the profile applied inside; Text Value `ANONYMIZED` (8.4.4.2) |
| RT Structure Set | Structure Set Label (3006,0002) | `ANONYMIZED` |
| RT Structure Set | ROI Name (3006,0026), ROI Interpreter (3006,00A6) | Zero-length |
| RT Structure Set | ROI Observation Label (3006,0085) | Removed |
| RT Structure Set (defaced) | ROI Volume (3006,002C) | Removed from ROIs whose contours were cut |
| RT Plan | RT Plan Label (300A,0002) | `ANONYMIZED` |
| All | Study Description (0008,1030), Series Description (0008,103E), Image Comments (0020,4000) | Removed |
| All | Protocol Name (0018,1030), Station Name (0008,1010), Institution Name (0008,0080) | `ANONYMIZED` (unless retained by an option) |
| All | Overlay Data (60xx,3000), Curve Data (50xx,xxxx) | Removed |

Pixel data is not changed except by defacing. Burned-in Annotation (0028,0301) is never changed; only the Strict preset reads it (8.4.4.11).

#### 8.4.4.11 Strict Preset

*Strict (locked)* is the Full de-identification preset with every setting fixed. The operator can change only the replacement Patient ID. The lock is applied again when the job starts, so a saved or imported profile marked Strict runs with the preset's settings whatever else it contains. Strict always writes to a new folder or a ZIP archive, never over the originals.

Compared with *Full de-identification*:

| Aspect | Strict behaviour |
|--------|------------------|
| Patient ID | Defaults to `ANON-` and 8 random hexadecimal digits. An entered value must not contain the original Patient ID, compared without regard to case. The run is blocked otherwise, and each instance is checked again. |
| Retain options | None. The objects claim `113100` only, plus `113102` when defaced. |
| UIDs | Replaced from a random seed that is never shown, saved or exported. |
| Change table, rules | Not available. |
| Unlisted names, text and URLs | Every PN attribute that Table E.1-1 does not list is emptied, and every LT, ST, UT, UC and UR attribute it does not list is removed, at every nesting level. This includes Text Value (0040,A160) and Retrieve URL (0008,1190). A content item's own Text Value is the exception: it has already been replaced with `ANONYMIZED` (8.4.4.2) and is kept, because a TEXT content item requires it. |
| Defacing | Always on, and *Write unmasked* is not offered. Each frame of reference is handled by the largest face risk of its images (below). **Yes:** the frame must be defaced or left out. **No:** the frame is written without defacing and without a defacing claim. **Unknown:** the frame must be defaced or left out, unless the operator opens it in the MPR viewer from the coverage table and confirms there, in the defacing section, that its images show no face. The frame is then written without defacing, and the run report lists it as "No face — confirmed by the operator". A frame that has only RT Structure Sets or Segmentations, and no image in the job, counts as Yes. Series without plane geometry cannot be shown in the viewer: with face risk No they are written without defacing; otherwise they must be left out. |
| Burned-in text | An instance with pixel data is not written if Burned In Annotation (0028,0301) is `YES`. It is also not written if the attribute is missing and the instance is a Secondary Capture or a Visible Light image (SOP Class UID under `1.2.840.10008.5.1.4.1.1.7`), or has modality US, XA, RF, ES, XC, GM, OP, SM, OT, SC, CR, DX, IO or PX. |

The **face risk** of an image is decided from its header:

| Face risk | Image |
|-----------|-------|
| Yes | Modality CT, MR or PT, and Body Part Examined (0018,0015) is one of: HEAD, BRAIN, SKULL, FACE, HEADNECK, NECK, CSPINE, WHOLEBODY, EAR, IAC, EYE, ORBIT, NOSE, SINUS, JAW, MAXILLA, MANDIBLE, TMJ, PAROTID, PITUITARY, LARYNX, PHARYNX, NASOPHARYNX, OROPHARYNX, TONGUE, KOPF, SCHAEDEL, SCHÄDEL, HALS, GESICHT |
| Unknown | Modality CT, MR or PT, and Body Part Examined is missing or empty |
| No | Any other image, including CT, MR or PT with any other Body Part Examined |

Body Part Examined is compared as a whole word, without regard to case. All of these checks use the instance as received, before any attribute is changed. When writing, an image with face risk Yes that was not defaced is refused; so is an image with face risk Unknown that was not defaced and whose frame or series was not confirmed by the operator.

An instance that fails a check is not written. When the run ends, the de-identification tool lists every instance it did not write, grouped by series, with the reason, what the operator can do about it, and a button that deselects the series for the next run. The run report states only the reasons and their counts. Strict never writes a copy marked Patient Identity Removed = `NO` in place of one it refused.

**Run report.** At the end of every Strict run the run report is saved automatically as a PDF. In addition to the content of the run report of any other job (options claimed, defacing coverage per frame of reference including operator confirmations, attribute actions, the number of instances not written for each reason), and the software name, version and manufacturere that every run report states, it states the operating-system account the application runs under, as reported by the operating system (Windows: `DOMAIN\user` from `GetUserNameExW`; Linux and macOS: the login name of the real user ID from the password database, with the invoking user added when run through `sudo`; only if the system cannot answer, the name from the environment, marked as such), the workstation's host name, and the start and end time of the run with the UTC offset. The PDF goes **with the output**: as `deidentification-report_<YYYYMMDD-HHMMSS>.pdf` at the top of the output folder, or as an entry of that name at the root of the ZIP archive. It is not stored anywhere else. **The report names no original UID and no path**: it lists the written instances only by their new identity (Patient's Name, Study, Series and SOP Instance UIDs as written, with each instance's Modality and SOP Class), the destination is given as the folder or archive name only, frames of reference are numbered, and an instance that was not written is counted under its reason, never named. A reason that quotes a UID has it replaced by `(UID)`, and a read or write error is stated without its file path. If the output cannot take the report, or writing the ZIP archive fails, the report goes to `deidentification-reports/` in the configuration directory instead (8.7.3). An existing report is never overwritten. Apart from that list of the written instances, the report records no attribute values. The staging folder a ZIP archive is built from is deleted afterwards, whether the archive was written or not.

The Strict report ends with an informative **regulatory reference** section. It maps the measures of the run onto the identifiers of the HIPAA Safe Harbor method (45 CFR § 164.514(b)(2)(i) (A)–(R) and (ii)) and onto GDPR Art. 4(5), 5(1)(c), 5(2), 9, 25, 30, 32(1)(a), 89(1), Recital 26, and § 22(2) and § 27 BDSG, with the counts of this run (frames defaced and confirmed, instances refused for burned-in text, for missing defacing, or for a Patient ID that contained the original), and names for each identifier what remains for review. It states that it does not certify compliance: whether the output is de-identified (HIPAA) or anonymous (GDPR) is decided by the covered entity or the controller.

### 8.4.5 Digital Signature Profiles

Not implemented.

### 8.4.6 Additional DICOM Security Profiles

In ATNA mode (6.6) the browser supports:

| Profile | Support |
|---------|---------|
| Audit Trail Message Format Profile (PS3.15 A.5) | Yes |
| Audit Trail Message Transmission Profile – SYSLOG-TLS | Yes (RFC 5425, mutually authenticated, default port 6514) |
| Audit Trail Message Transmission Profile – SYSLOG-UDP | Yes (RFC 5426, unprotected) |

The audited events — application start and stop, queries, instances transferred, exports, and security alerts for node authentication failures and security, network and audit configuration changes — are listed with their codes in the IHE Integration Statement (`doc/ihe-integration-statement.md`). Deletions, attribute edits and viewing are not audited yet. Messages are kept in a local queue until sent (8.7.3), so a repository outage loses nothing until the configured queue limit is reached; a drop is reported in the trail itself.

As a site-specific alternative outside these profiles, the messages can be sent over OTLP/HTTPS to an OpenTelemetry collector that forwards them (6.6).

## 8.5 User Identity Negotiation Support

### 8.5.1 Association Initiation

When `jwt_token` is configured for a DIMSE connection, the browser includes a User Identity Request sub-item (`IdentityType = 5, JWT`) in every A-ASSOCIATE-RQ, with *Positive-response-requested* = 0; a server response is neither requested nor checked. When no token is configured, no User Identity sub-item is included.

### 8.5.2 Association Acceptance

The transient C-MOVE SCP does not examine User Identity sub-items in inbound A-ASSOCIATE-RQ PDUs.

## 8.6 Web Services Security Features

- HTTPS (TLS 1.2/1.3 via `rustls`) is supported for all DICOMweb connections.
- HTTP Bearer token authentication is supported per-connection. When `jwt_token` is configured, all DICOMweb requests include an `Authorization: Bearer <token>` header.
- Certificate trust for HTTPS uses the same combined OS + user-managed PEM bundle as DIMSE-TLS.
- In ATNA mode, every DICOMweb and FHIR URL must be `https://` and the connection must present a client certificate; every HTTP client is built HTTPS-only, so a redirect to plain HTTP is not followed. Certificate failures are audited (Security Alert, Node Authentication).
- Client certificates (mutual TLS) are supported per connection for DICOMweb and FHIR. When `tls_client_cert` is configured, the certificate is presented whenever the server sends a TLS CertificateRequest; it is never sent to a server that does not ask for one. The PEM format restrictions listed in 8.4.2 apply equally here.
- A client configured with a certificate follows redirects only within the host of the request it came from. A cross-host redirect is not followed, so neither the client certificate nor the bearer token is presented to a host the original request did not name.
- A FHIR connection's credentials — bearer token and client certificate — are reused for the DICOMweb endpoint discovered through `ImagingStudy.endpoint`, and for FHIR subscription and webhook requests.
- The FHIR rest-hook listener (8.3) accepts notifications over plain HTTP without authentication. The resource carried in a notification is shown in the updates panel as delivered, without being checked against the server. Anyone who can reach the port can therefore post notifications that will be displayed. Retrieving images still goes to the configured server with the connection's own credentials.
- CORS headers are not required; the browser is a desktop application.

## 8.7 Other Security Features

### 8.7.1 Media Storage Security

Not applicable (media services not implemented).

### 8.7.2 Network Security

No AE title or IP allowlisting. The browser connects only to explicitly configured peers. The transient C-MOVE SCP and the FHIR webhook listener accept connections from any remote address (8.3). In ATNA mode the C-MOVE SCP admits only archives with a valid client certificate, and the webhook listener is not opened.

No firewall rules are configured by the browser; port access control is the responsibility of the operating system and network infrastructure.

### 8.7.3 Data at Rest

The browser keeps the following data in the configuration directory. The directory is not encrypted, and access control is left to the operating system account:

| File | Content | Contains PHI |
|------|---------|--------------|
| `connections.toml` | Connection settings, **including JWT tokens in plain text**. Client-certificate settings are file paths only | Credentials |
| `filesystem_cache.db` | Metadata index of local folders | Yes |
| `archive_tree.db` | Remembered patient/study trees of remote archives, so a reconnect can paint at once. Controlled per connection (`archive_cache`, 6.1) and globally (`archive_tree_cache`). With `probe_state_only` or `off`, no patient data is stored | Yes (unless disabled) |
| `series_preview.db` | Series thumbnails (derived from pixel data) and series metadata | Yes |
| `rt_bundle_cache.db` | Header attributes of RT Plan, RT Structure Set and RT Dose objects | Yes |
| `recent_items.db`, `workspaces/` | Recently opened items and saved workspaces (UIDs, labels) | Yes |
| `logs/` | Operation logs with peer addresses and UIDs; at `debug`/`trace` level also attribute values | Possibly |
| `deidentification-reports/` | PDF run reports of Strict de-identification runs that the output could not take, or whose ZIP archive could not be written (8.4.4.11). Names the operator and the written instances by their new UIDs; names no original UID | Operator name |
| `settings.toml` | Application settings, including the audit (`[atna]`) and diagnostics export (`[telemetry]`) settings. Certificate settings are file paths only; extra telemetry HTTP headers are stored in plain text | Possibly credentials (telemetry headers) |
| `audit_queue.db` | Audit messages not yet sent to the repository (ATNA mode). The messages name patients, studies and peers. Created only once ATNA mode has been switched on | Yes |
| `trusted_certs.pem` | Trusted server certificates | No |

Retrieved instances are not otherwise written to disk, except for temporary folders used for exports, which are cleaned up afterwards. Files are only kept permanently where the user asks for them (Trans-Move, Download, ZIP, anonymizer).

### 8.7.4 Other Security Features

The browser logs all outbound association events, DIMSE commands, and HTTP requests with the peer address and relevant UIDs at the configured log level. Deletion (5.3.4.1, and deleting local files) always requires explicit confirmation in the UI.

**Diagnostics export (optional).** When a collector is configured (6.1, `[telemetry]`), the browser additionally sends its log records and operation spans to that OpenTelemetry collector over OTLP/HTTP. This is an outbound data flow from the workstation:

- **What it carries.** Log messages are sent as written, so anything the log file contains at the export's level also reaches the collector, including UIDs. Span attributes carry only connection names, hosts, AE titles, operation names, counts, SOP classes and status codes; no patient demographics and no study, series or instance UIDs. Every record names the application, its version, the workstation's host name and a random per-process ID; it never names the operating-system user.
- **Transport.** TLS is required (`https://`), with the same certificate trust as connections (8.2) and an optional client certificate; plain `http://` is accepted only for a collector on the same machine. Configured extra headers are stored in plain text in `settings.toml`.
- **Reliability.** The export is best-effort: records are held in bounded memory queues and dropped when the collector is unreachable or slow, and at exit the browser waits at most 2 seconds for them. The log file remains the complete record.
- **Not audit.** Audit messages (ATNA) never travel on this path, even when the audit trail itself uses the OTLP transport (6.6): that has its own endpoint, queue and acknowledgement.

**Audit trail (ATNA mode).** See 8.4.6 and 6.6. The audit trail is independent of the log: the log level neither suppresses nor adds audit messages.
