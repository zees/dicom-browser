# De-identification run report

- **Started:** 2026-10-14 09:00:00
- **Finished:** 2026-10-14 09:05:12 +02:00
- **Operator:** CLINIC\jdoe
- **Workstation:** WS-RT-07
- **Software:** DICOM Browser 26.12.1 (IHE-RO Tooling)
- **Profile:** Strict (locked)
- **Destination:** 
- **Instances:** 1 written, 16 failed
- **Attribute actions:** 1

## Options claimed by the written objects

**None.** These settings do not implement the PS3.15 Basic Application Level Confidentiality Profile, so the objects carry no DeidentificationMethodCodeSequence (0012,0064) and are stamped PatientIdentityRemoved (0012,0062) = `NO`. What was done is in DeidentificationMethod (0012,0063).

## Defacing

Operator-positioned cut plane and dental block, applied to every image with plane geometry in each frame of reference below, and to the RTSTRUCT contours and SEG frames in it. Frames of reference are numbered; their UIDs are not stated.

| Frame of reference | Coverage | Geometry (patient mm) |
|---:|---|---|

| Objects | Count |
|---|---:|
| Images masked | 0 (0 pixels) |
| RTSTRUCT clipped | 0 (0 contours cut, 0 removed) |
| SEG clipped | 0 (0 frames touched, 0 voxels) |
| Refused by defacing | 0 |

Whether the face is gone is the operator's judgement of the 3-D preview; ears and other features are not covered.

## Attributes

| Tag | Keyword | Action | Instances | Occurrences | Max depth |
|---|---|---|---:|---:|---:|
| (0010,0010) | PatientName | zero | 1 | 1 | 0 |

## Not included

16 instance(s) were **not** written, for the reasons below. The report does not name them: it travels with the output, and an original UID leads back to the source. The application listed them when the run finished.

| Reason | Instances |
|---|---:|
| the image may show the face and was not defaced | 2 |
| Burned In Annotation is YES | 1 |
| Strict requires a defacing job, and this run has none | 1 |
| a US image without Burned In Annotation (0028,0301) may carry burned-in text | 1 |
| a secondary capture without Burned In Annotation (0028,0301) may carry burned-in text | 1 |
| an encapsulated document's content cannot be de-identified | 1 |
| defacing: ROI 3: frame of reference (UID) is not covered by the defacing job | 1 |
| defacing: cannot be masked (no pixel data); leave it out or write it unmasked | 1 |
| defacing: enhanced multi-frame is not supported for defacing | 1 |
| defacing: frame of reference (UID) is not covered by the defacing job | 1 |
| sequences are nested deeper than 32 levels; what lies below was not processed | 1 |
| the file could not be written | 1 |
| the image has no Body Part Examined, was not defaced, and was not confirmed to show no face | 1 |
| the replacement Patient ID contains the original Patient ID | 1 |
| the retrieved copy could not be read | 1 |

## Regulatory reference (informative)

How the measures of this Strict run relate to the HIPAA Privacy Rule and the GDPR. This section documents the technical measures applied; it does not certify compliance. Whether the output is de-identified (HIPAA) or anonymous (GDPR) is decided by the covered entity or the controller, who must review what remains (last column).

### HIPAA Safe Harbor, 45 CFR § 164.514(b)(2)

| Identifier | Measure applied in this run | Remains for review |
|---|---|---|
| (A) Names | Patient's Name replaced; names listed in PS3.15 Table E.1-1 emptied or removed; names the table does not list emptied | Names in other short text attributes; burned-in text |
| (B) Geographic subdivisions smaller than a state | Patient's Address, Region and Country of Residence removed | Free text |
| (C) Dates (except year); ages over 89 | All dates removed or set to 19000101, the year included; birth date and age removed | — |
| (D) Telephone, (E) fax numbers, (F) e-mail addresses | Patient's Telephone Numbers and Telecom Information removed | Free text |
| (G) Social security, (H) medical record, (I) health plan, (J) account numbers | Patient ID replaced and checked not to contain the original (1 instance(s) refused); Other Patient IDs, Accession Number, Admission ID, Issuer of Patient ID and insurance plan removed or emptied | Free text |
| (K) Certificate or license numbers, (L) vehicle identifiers | Not DICOM attributes; all private attributes removed | Free text |
| (M) Device identifiers and serial numbers | Device Serial Number, Station Name and Device UID replaced | — |
| (N) URLs | URL attributes replaced or removed, including those the table does not list | — |
| (O) IP addresses | Not DICOM attributes; all private attributes removed | Free text |
| (P) Biometric identifiers | The face: see (Q) | — |
| (Q) Full-face photographs and comparable images | Defacing required for head and neck images. This run: 0 frame(s) of reference defaced (0 image(s) masked, 0 RT Structure Set(s) and 0 Segmentation(s) clipped); 0 confirmed in the viewer by the operator to show no face; 0 without a face by Body Part Examined; 7 instance(s) not written because they were not defaced | Ears and other features; the operator's judgement of the 3-D preview and of each confirmation |
| (R) Any other unique identifying number, characteristic or code | All UIDs replaced from a random seed that is not stored, so no re-identification code is retained (§ 164.514(c)); private attributes removed; this report names no original UID | — |
| Burned-in text (any identifier) | Not written: instances declaring burned-in annotation, and ultrasound, secondary capture, photographic and projection images not declaring it (3 instance(s)) | Burned-in text in other images, e.g. CT or MR |
| Encapsulated documents (any identifier) | Not written: the content of a PDF, CDA or other encapsulated document is not examined (1 instance(s)) | — |
| (b)(2)(ii) No actual knowledge of re-identifiability | Cannot be established by software | The covered entity |

### GDPR (EU 2016/679) and BDSG

| Reference | Relevance to this run |
|---|---|
| Art. 4(5), Recital 26 — pseudonymisation, anonymous information | Identity and UIDs replaced; the UID seed is not stored. Image content (anatomy, implants, rare findings) may still allow identification; whether the output is pseudonymised or anonymous is the controller's decision. |
| Art. 5(1)(c) — data minimisation | PS3.15 Basic Application Level Confidentiality Profile without retain options; all private attributes removed. |
| Art. 5(2), Art. 30 — accountability, records of processing | This report: operator CLINIC\jdoe, workstation WS-RT-07, run from 2026-10-14 09:00:00 to 2026-10-14 09:05:12 +02:00. |
| Art. 9 — health data | Unchanged by this run: if the output is personal data, it remains health data. |
| Art. 25 — data protection by design and by default | Locked preset; instances that could not be cleaned are not written (16 instance(s)). |
| Art. 32(1)(a) — security of processing | Pseudonymisation, one of the security measures the article names. The output is not encrypted: protect it in transit and at rest. |
| Art. 89(1) — safeguards for research | Pseudonymisation, which the article names as a safeguard for research. Other safeguards (ethics approval, contracts, access control) are the controller's. |
| § 22(2), § 27 BDSG | Pseudonymisation is one of the measures § 22(2) no. 6 requires for health data, on which § 27(1) makes research without consent depend. § 27(3) asks for anonymisation as soon as the research purpose allows, and for anything that links back to a person to be kept apart from the data: this report, which travels with the output, names no original UID, and the UID seed is not stored. |

---

This report records tags, actions and counts, and names the written objects as the output identifies them — it quotes no other attribute value. It is evidence of what was done, not a copy of what was removed. Pixel data is not cleaned of burned-in text. The Strict preset did not write instances that declare burned-in annotation, nor those of ultrasound, secondary capture, photographic and projection images that do not declare it either way; burned-in text in any other image would survive.
