# 3 Introduction

## 3.1 Revision History

| Version | Date | Author | Changes |
|---------|------|--------|---------|
| 1.0 | 2026-05-09 | IHE-RO Tooling Group | Initial release (product 0.9.0) |
| 1.1 | 2026-09-27 | IHE-RO Tooling Group | Product 0.9.9. Adds DICOM JSON instance encoding, SEND-RS, de-identification, non-standard DELETE and change feed, FHIR backend, mutual TLS, and C-MOVE level selection. Corrects the negotiated transfer syntaxes, Implementation Class UID, retry behaviour, and sub-operation status codes. C-GET now proposes RT Ion Plan Storage and SCP/SCU Role Selection; QIDO-RS 204 is read as no matches. SEND-RS requests now carry the UID filter of the selection. |

## 3.2 Audience

This Conformance Statement is intended for PACS administrators, system integrators, and clinical informaticists who need to evaluate the interoperability of the DICOM Browser with other DICOM-compliant systems. The reader is expected to be familiar with the DICOM Standard (PS3.1 through PS3.18) and with TCP/IP networking.

## 3.3 Remarks

The DICOM Browser is a desktop GUI application for browsing, retrieving, and transferring DICOM data. It supports four types of backends that can be selected independently for each connection:

- **DIMSE backend** (`AET@host:port` or `dimses://AET@host:port`): communicates with a remote DICOM node via DIMSE over TCP. Retrieval can use C-GET (default) or C-MOVE.
- **DICOMweb backend** (`http://...` or `https://...`): communicates with a DICOMweb server via QIDO-RS, WADO-RS, and STOW-RS.
- **FHIR backend** (`http://...` or `https://...` FHIR base URL): queries Patient and ImagingStudy resources on a FHIR R4/R5 server. Retrieval is delegated to the DICOMweb endpoint named in `ImagingStudy.endpoint`. FHIR itself is not a DICOM service and is covered here only where it affects DICOM behaviour.
- **File System backend** (local path): reads DICOM Part 10 files directly from a local directory tree indexed by a SQLite database, and writes received instances into it.

Any backend can be the source or destination of a Trans-Move operation (copying data from one backend to another).

## 3.4 Terms and Definitions

| Term | Definition |
|------|-----------|
| **Application Entity (AE)** | An end-point of a DICOM association (PS3.8) |
| **Association** | A connection between two AEs for exchanging DIMSE messages |
| **SCU** | Service Class User: the AE that uses a DICOM service |
| **SCP** | Service Class Provider: the AE that provides a DICOM service |
| **Transfer Syntax** | Encoding rules for a DICOM dataset (PS3.5) |
| **Presentation Context** | A negotiated (Abstract Syntax, Transfer Syntax) pair within an association |
| **Trans-Move** | Application feature for copying DICOM data between two backends |
| **User Agent** | DICOMweb client role (PS3.18): sends HTTP requests |
| **Instance encoding** | Per-connection DICOMweb setting: instances travel as Part 10 (`application/dicom`) or as DICOM JSON metadata plus bulk data |
| **Anonymizer** | Application feature that writes de-identified copies of instances (PS3.15 Annex E) |

## 3.5 Abbreviations

| Abbreviation | Meaning |
|-------------|---------|
| AE | Application Entity |
| AET | AE Title |
| CS | Code String (DICOM VR) |
| DA | Date (DICOM VR) |
| DIMSE | DICOM Message Service Element |
| DS | Decimal String (DICOM VR) |
| FHIR | Fast Healthcare Interoperability Resources (HL7) |
| JWT | JSON Web Token |
| HTTP | HyperText Transfer Protocol |
| HTTPS | HTTP over TLS |
| IOD | Information Object Definition |
| IS | Integer String (DICOM VR) |
| LO | Long String (DICOM VR) |
| PACS | Picture Archiving and Communication System |
| PDU | Protocol Data Unit |
| PN | Person Name (DICOM VR) |
| Q/R | Query/Retrieve |
| QIDO-RS | Query based on ID for DICOM Objects by RESTful Services (PS3.18) |
| SH | Short String (DICOM VR) |
| SNI | Server Name Indication (TLS extension) |
| SEND-RS | Send transaction of the Studies Service (DICOMweb) |
| SOP | Service-Object Pair |
| STOW-RS | STore Over the Web by RESTful Services (PS3.18) |
| TLS | Transport Layer Security |
| TM | Time (DICOM VR) |
| TS | Transfer Syntax |
| UI | Unique Identifier (DICOM VR) |
| UID | Unique Identifier |
| UL | Unsigned Long (DICOM VR); also DICOM Upper Layer protocol |
| US | Unsigned Short (DICOM VR) |
| WADO-RS | Web Access to DICOM Objects by RESTful Services (PS3.18) |

## 3.6 References

| Reference | Title |
|-----------|-------|
| DICOM PS3.1 | Introduction and Overview |
| DICOM PS3.2 | Conformance |
| DICOM PS3.3 | Information Object Definitions |
| DICOM PS3.4 | Service Class Specifications |
| DICOM PS3.5 | Data Structures and Encoding |
| DICOM PS3.7 | Message Exchange |
| DICOM PS3.8 | Network Communication Support for Message Exchange |
| DICOM PS3.15 | Security and System Management Profiles |
| DICOM PS3.16 | Content Mapping Resource (CID 7050) |
| DICOM PS3.18 | Web Services |
| HL7 FHIR R4 / R5 | ImagingStudy, Patient, Endpoint, Subscription resources |
| RFC 8446 | The Transport Layer Security (TLS) Protocol Version 1.3 |
