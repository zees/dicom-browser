# 9 Information Object Definitions (IODs)

## 9.1 Information Shared Across Multiple IODs

### 9.1.1 Common Modules

The DICOM Browser does not create instances of any IOD from scratch. Retrieved datasets are displayed or forwarded without attribute modification.

The only objects it writes are **de-identified copies** made by the anonymizer (8.4.4). Each copy keeps the IOD and SOP Class of its source, and is changed as follows:

| Module / Attribute | Tag | Change |
|--------------------|-----|--------|
| SOP Common – SOP Instance UID | (0008,0018) | New `2.25.` UID (unless *Retain UIDs*) |
| General Study / Series – Study and Series Instance UID | (0020,000D), (0020,000E) | New `2.25.` UIDs, consistent within a job (unless *Retain UIDs*) |
| Frame of Reference UID and all referenced UIDs | various | Remapped consistently, so references between copies stay valid |
| Patient – Patient's Name, Patient ID, Birth Date, Other Patient IDs | (0010,xxxx) | Replaced or removed as configured |
| Patient – Patient Identity Removed | (0012,0062) | `YES`, or `NO` if the settings deviate from the Basic Profile |
| Patient – De-identification Method | (0012,0063) | Text naming the profile and options, or the deviations |
| Patient – De-identification Method Code Sequence | (0012,0064) | CID 7050 codes (9.1.4), omitted when `NO` |
| SOP Common – Contributing Equipment Sequence | (0018,A001) | Item appended: DICOM Browser, Purpose of Reference (109104, DCM, "De-identifying Equipment") |
| SOP Common – Original Attributes Sequence | (0400,0561) | Removed |
| Image Pixel – Pixel Data | (7FE0,0010) | Defacing only: region removed, written native; transfer syntax Explicit VR Little Endian |
| General Image – Longitudinal Temporal Information Modified | (0028,0303) | `REMOVED`, `MODIFIED` (shifted) or `UNMODIFIED` (kept), on objects with pixel data; removed from all others |
| General Image – Recognizable Visual Features | (0028,0302) | Defacing only: `NO` on defaced images and Segmentations |
| RT ROI Contour – Contour Sequence | (3006,0040) | Defacing only: contours cut; ROI Volume (3006,002C) removed from cut ROIs |
| All other attributes | — | Per PS3.15 Table E.1-1 and the chosen options (detailed in 8.4.4.1–8.4.4.11) |

The following attributes are read from all datasets for display, routing, and indexing:

| Attribute | Tag | Used For |
|-----------|-----|----------|
| SOP Class UID | (0008,0016) | Presentation context selection, display, RT send ordering |
| SOP Instance UID | (0008,0018) | Instance identification |
| Study Instance UID | (0020,000D) | Query routing, archive indexing |
| Series Instance UID | (0020,000E) | Query routing, archive indexing |
| Transfer Syntax UID | (0002,0010) | Transfer syntax proposal for C-STORE |
| Specific Character Set | (0008,0005) | Text decoding (1.7) |

The viewers also read the modules needed to display images, RT Structure Sets, RT Plans, RT Doses, Segmentations, Spatial Registrations and Key Object Selections. That is display behaviour and outside the scope of this statement.

### 9.1.2 Common Functional Group Macros

Not applicable (no multi-frame functional group IODs are created).

### 9.1.3 Common Private Modules

No private attributes are added by the browser. Private attributes in received datasets are passed through unchanged when forwarding. In de-identified copies they are removed, or kept only for the safe blocks of PS3.15 Table E.3.10-1 (*Retain Safe Private*), together with their Private Creator elements.

A configurable private attribute dictionary (`private_attributes.local.csv`) is supported for display-name resolution only. It does not affect how attributes are stored or forwarded.

### 9.1.4 Coded Values

De-identified copies carry De-identification Method Code Sequence (0012,0064) items from CID 7050, Coding Scheme Designator `DCM`:

| Code Value | Code Meaning | Written When |
|------------|--------------|--------------|
| 113100 | Basic Application Confidentiality Profile | Always, unless the settings deviate from the profile |
| 113106 | Retain Longitudinal Temporal Information Full Dates Option | Dates kept |
| 113107 | Retain Longitudinal Temporal Information Modified Dates Option | Dates shifted |
| 113108 | Retain Patient Characteristics Option | Option selected |
| 113109 | Retain Device Identity Option | Option selected |
| 113110 | Retain UIDs Option | Option selected |
| 113111 | Retain Safe Private Option | Safe private blocks kept |
| 113112 | Retain Institution Identity Option | Option selected |
| 113102 | Clean Recognizable Visual Features Option | Defaced objects only, with the Basic Profile |

113101 (Clean Pixel Data Option) and 113105 (Clean Descriptors Option) are never written. The anonymizer applies the stricter Basic Profile action to descriptors instead of cleaning them.

## 9.2 Supported Storage SOP Classes

The following SOP Classes are proposed as Storage presentation contexts on C-GET associations (see 7.2.1.3). No IOD-specific attribute validation is performed.

Other SOP Classes are handled as follows:

- **Trans-Move C-STORE:** proposes the SOP Class of the instance being sent, whatever it is.
- **Transient C-MOVE SCP:** accepts any SOP Class.
- **C-GET:** can receive other classes only through the dynamic context of an IMAGE-level request.

RT-specific classes (marked †) are proposed with **Implicit VR Little Endian only**, as many clinical RT systems do not support Explicit VR for these objects.

| SOP Class Name | SOP Class UID | Implicit VR LE only |
|---------------|--------------|-----------|
| Computed Radiography Image Storage | 1.2.840.10008.5.1.4.1.1.1 | |
| Digital X-Ray Image Storage – For Presentation | 1.2.840.10008.5.1.4.1.1.1.1 | |
| CT Image Storage | 1.2.840.10008.5.1.4.1.1.2 | |
| Enhanced CT Image Storage | 1.2.840.10008.5.1.4.1.1.2.1 | |
| MR Image Storage | 1.2.840.10008.5.1.4.1.1.4 | |
| Enhanced MR Image Storage | 1.2.840.10008.5.1.4.1.1.4.1 | |
| Secondary Capture Image Storage | 1.2.840.10008.5.1.4.1.1.7 | |
| Raw Data Storage | 1.2.840.10008.5.1.4.1.1.66 | |
| Comprehensive SR Storage | 1.2.840.10008.5.1.4.1.1.88.33 | |
| Encapsulated PDF Storage | 1.2.840.10008.5.1.4.1.1.104.1 | |
| Positron Emission Tomography Image Storage | 1.2.840.10008.5.1.4.1.1.128 | |
| RT Dose Storage † | 1.2.840.10008.5.1.4.1.1.481.2 | Yes |
| RT Structure Set Storage † | 1.2.840.10008.5.1.4.1.1.481.3 | Yes |
| RT Plan Storage † | 1.2.840.10008.5.1.4.1.1.481.5 | Yes |
| RT Ion Plan Storage † | 1.2.840.10008.5.1.4.1.1.481.8 | Yes |

**Dynamically proposed classes.** For an IMAGE-level C-GET of an instance whose SOP Class is not listed above, one additional presentation context for that class is proposed, with Explicit and Implicit VR Little Endian.

Examples are Segmentation, Key Object Selection, Spatial Registration, Deformable Spatial Registration, and Ultrasound. Such classes cannot be received by a SERIES-level C-GET, so for series of these classes use `retrieve_mode = "parallel_instance_get"` or C-MOVE.

## 9.3 C-FIND Query and Return Key Attributes

The following attributes are included in C-FIND identifier datasets. The browser requests them from the remote SCP and displays them in the browser tree and attribute panel.

At every level, the identifier also carries Specific Character Set (0008,0005) with the value of the `cfind_charset` setting, unless that setting is "none" (1.7).

Matching keys carry a value only when the user enters a filter; otherwise they are sent empty, as return keys. Values are sent as typed, so the user can use wildcards (`*`, `?`) where the SCP supports them. Study Date is sent as a single date or a range (`YYYYMMDD-YYYYMMDD`).

**Study Level (QueryRetrieveLevel = STUDY):**

| Attribute | Tag | VR | Matching Key | Return Key |
|-----------|-----|----|-----------|------------|
| Query/Retrieve Level | (0008,0052) | CS | — | — |
| Specific Character Set | (0008,0005) | CS | — | — |
| Study Date | (0008,0020) | DA | User value (date or range) | Yes |
| Accession Number | (0008,0050) | SH | User value | Yes |
| Modalities in Study | (0008,0061) | CS | User value | Yes |
| Study Description | (0008,1030) | LO | User value | Yes |
| Patient's Name | (0010,0010) | PN | User value | Yes |
| Patient ID | (0010,0020) | LO | User value | Yes |
| Patient's Birth Date | (0010,0030) | DA | — | Yes |
| Patient's Sex | (0010,0040) | CS | — | Yes |
| Study Instance UID | (0020,000D) | UI | — | Yes (unique key) |
| Number of Study Related Series | (0020,1206) | IS | — | Yes |
| Number of Study Related Instances | (0020,1208) | IS | — | Yes |

**Series Level (QueryRetrieveLevel = SERIES):**

| Attribute | Tag | VR | Matching Key | Return Key |
|-----------|-----|----|-----------|------------|
| Query/Retrieve Level | (0008,0052) | CS | — | — |
| Specific Character Set | (0008,0005) | CS | — | — |
| Series Date | (0008,0021) | DA | — | Yes |
| Series Time | (0008,0031) | TM | — | Yes |
| Modality | (0008,0060) | CS | — | Yes |
| Series Description | (0008,103E) | LO | — | Yes |
| Study Instance UID | (0020,000D) | UI | Single value (unique key) | Yes |
| Series Instance UID | (0020,000E) | UI | — (single value when sizing one series) | Yes (unique key) |
| Series Number | (0020,0011) | IS | — | Yes |
| Number of Series Related Instances | (0020,1209) | IS | — | Yes |

**Instance Level (QueryRetrieveLevel = IMAGE) — common attributes:**

| Attribute | Tag | VR | Matching Key | Return Key |
|-----------|-----|----|-----------|------------|
| Query/Retrieve Level | (0008,0052) | CS | — | — |
| Specific Character Set | (0008,0005) | CS | — | — |
| SOP Class UID | (0008,0016) | UI | — | Yes |
| SOP Instance UID | (0008,0018) | UI | — | Yes (unique key) |
| Study Instance UID | (0020,000D) | UI | Single value (unique key) | Yes |
| Series Instance UID | (0020,000E) | UI | Single value (unique key) | Yes |
| Instance Number | (0020,0013) | IS | — | Yes |

**Instance Level — RT Structure Set additional return keys (when Modality = RTSTRUCT):**

| Attribute | Tag | VR |
|-----------|-----|----|
| Structure Set Label | (3006,0002) | LO |
| Structure Set Name | (3006,0004) | LO |
| Structure Set Date | (3006,0008) | DA |
| Structure Set Time | (3006,0009) | TM |

**Instance Level — RT Plan additional return keys (when Modality = RTPLAN):**

| Attribute | Tag | VR |
|-----------|-----|----|
| RT Plan Label | (300A,0002) | SH |
| RT Plan Name | (300A,0003) | LO |
| RT Plan Description | (300A,0004) | ST |
| RT Plan Date | (300A,0006) | DA |
| RT Plan Time | (300A,0007) | TM |
| Plan Intent | (300A,000A) | CS |
| Treatment Site | (3010,0077) | LO |

**Instance Level — RT Dose additional return keys (when Modality = RTDOSE):**

| Attribute | Tag | VR |
|-----------|-----|----|
| Content Date | (0008,0023) | DA |
| Content Time | (0008,0033) | TM |
| Dose Type | (3004,0004) | CS |
| Dose Comment | (3004,0006) | LO |
| Dose Summation Type | (3004,000A) | CS |

**Instance Level — Image modality additional return keys (when Modality is an image type):**

| Attribute | Tag | VR |
|-----------|-----|----|
| Image Position (Patient) | (0020,0032) | DS |
| Rows | (0028,0010) | US |
| Columns | (0028,0011) | US |

Several of the RT and image attributes above are not Required or Optional keys of the Study Root information model (PS3.4 C.6.2). An SCP that does not support them simply returns them empty, and the browser then shows less detail in the tree.

## 9.4 Data Dictionary of Private Attributes

No private attributes are defined or created by the DICOM Browser.

## 9.5 Coded Terminology and Templates

The only coded values written are the CID 7050 De-identification Method codes listed in 9.1.4. No templates are used, and no context groups are extended.

## 9.6 Grayscale Image Consistency

Not supported. Images are displayed for review only; the Grayscale Standard Display Function (PS3.14) is not applied.

## 9.7 Standard Extended / Specialized / Private SOP Classes

None.

## 9.8 Private Transfer Syntaxes

None.
