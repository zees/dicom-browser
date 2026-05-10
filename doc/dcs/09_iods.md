# 9 Information Object Definitions (IODs)

## 9.1 Information Shared Across Multiple IODs

### 9.1.1 Common Modules

The DICOM Browser does not create or modify DICOM objects. Retrieved datasets are displayed or forwarded without attribute modification. The following attributes are read from datasets for display, routing, and indexing purposes:

| Attribute | Tag | Used For |
|-----------|-----|----------|
| SOP Class UID | (0008,0016) | Presentation context matching, browser display |
| SOP Instance UID | (0008,0018) | Instance identification |
| Study Instance UID | (0020,000D) | Query routing, archive indexing |
| Series Instance UID | (0020,000E) | Query routing, archive indexing |
| Transfer Syntax UID | (0002,0010) | Transfer syntax negotiation for C-GET sub-ops |

### 9.1.2 Common Functional Group Macros

Not applicable.

### 9.1.3 Common Private Modules

No private attributes are added by the browser. Private attributes present in received datasets are passed through unchanged. A configurable private attribute dictionary (`private_attributes.local.csv`) is supported for display-name resolution only; it does not affect how attributes are stored or forwarded.

### 9.1.4 Coded Values

Not applicable.

## 9.2 Supported Storage SOP Classes

The following SOP classes are proposed in presentation contexts for C-GET and C-STORE operations. The browser accepts C-STORE sub-operations from any SOP class in this list. No IOD-specific attribute validation is performed.

RT-specific classes (marked †) are proposed with **Implicit VR Little Endian only**, as many clinical RT systems do not support Explicit VR for these objects.

| SOP Class Name | SOP Class UID | RT-only TS |
|---------------|--------------|-----------|
| Computed Radiography Image Storage | 1.2.840.10008.5.1.4.1.1.1 | |
| Digital X-Ray Image Storage – For Presentation | 1.2.840.10008.5.1.4.1.1.1.1 | |
| Secondary Capture Image Storage | 1.2.840.10008.5.1.4.1.1.7 | |
| CT Image Storage | 1.2.840.10008.5.1.4.1.1.2 | |
| Enhanced CT Image Storage | 1.2.840.10008.5.1.4.1.1.2.1 | |
| MR Image Storage | 1.2.840.10008.5.1.4.1.1.4 | |
| Enhanced MR Image Storage | 1.2.840.10008.5.1.4.1.1.4.1 | |
| Positron Emission Tomography Image Storage | 1.2.840.10008.5.1.4.1.1.128 | |
| Raw Data Storage | 1.2.840.10008.5.1.4.1.1.66 | |
| Comprehensive SR Storage | 1.2.840.10008.5.1.4.1.1.88.33 | |
| Encapsulated PDF Storage | 1.2.840.10008.5.1.4.1.1.104.1 | |
| RT Plan Storage † | 1.2.840.10008.5.1.4.1.1.481.5 | Yes |
| RT Dose Storage † | 1.2.840.10008.5.1.4.1.1.481.2 | Yes |
| RT Structure Set Storage † | 1.2.840.10008.5.1.4.1.1.481.3 | Yes |

**Note:** If a retrieved instance has a SOP class not listed above, an additional presentation context for that specific SOP class is proposed dynamically during the C-GET association.

## 9.3 C-FIND Query and Return Key Attributes

The following attributes are included in C-FIND identifier datasets and/or returned as results. The browser requests these attributes from the remote SCP and displays them in the browser tree and attribute panel.

**Study Level (QueryRetrieveLevel = STUDY):**

| Attribute | Tag | VR | Query Key | Return Key |
|-----------|-----|----|-----------|------------|
| Query/Retrieve Level | (0008,0052) | CS | R | R |
| Study Date | (0008,0020) | DA | O | R |
| Study Description | (0008,1030) | LO | O | R |
| Accession Number | (0008,0050) | SH | O | R |
| Modalities in Study | (0008,0061) | CS | O | R |
| Patient's Name | (0010,0010) | PN | O | R |
| Patient ID | (0010,0020) | LO | O | R |
| Patient's Birth Date | (0010,0030) | DA | — | R |
| Patient's Sex | (0010,0040) | CS | — | R |
| Study Instance UID | (0020,000D) | UI | U | R |
| Number of Study Related Series | (0020,1206) | IS | — | R |
| Number of Study Related Instances | (0020,1208) | IS | — | R |

**Series Level (QueryRetrieveLevel = SERIES):**

| Attribute | Tag | VR | Query Key | Return Key |
|-----------|-----|----|-----------|------------|
| Query/Retrieve Level | (0008,0052) | CS | R | R |
| Modality | (0008,0060) | CS | — | R |
| Series Description | (0008,103E) | LO | — | R |
| Study Instance UID | (0020,000D) | UI | U | R |
| Series Instance UID | (0020,000E) | UI | U | R |
| Series Number | (0020,0011) | IS | — | R |
| Number of Series Related Instances | (0020,1209) | IS | — | R |

**Instance Level (QueryRetrieveLevel = IMAGE) — common attributes:**

| Attribute | Tag | VR | Query Key | Return Key |
|-----------|-----|----|-----------|------------|
| Query/Retrieve Level | (0008,0052) | CS | R | R |
| SOP Class UID | (0008,0016) | UI | — | R |
| SOP Instance UID | (0008,0018) | UI | U | R |
| Study Instance UID | (0020,000D) | UI | U | R |
| Series Instance UID | (0020,000E) | UI | U | R |
| Instance Number | (0020,0013) | IS | — | R |

**Instance Level — RT Structure Set additional attributes (when Modality = RTSTRUCT):**

| Attribute | Tag | VR | Return Key |
|-----------|-----|----|------------|
| Structure Set Label | (3006,0002) | LO | R |
| Structure Set Name | (3006,0004) | LO | R |
| Structure Set Date | (3006,0008) | DA | R |
| Structure Set Time | (3006,0009) | TM | R |

**Instance Level — RT Plan additional attributes (when Modality = RTPLAN):**

| Attribute | Tag | VR | Return Key |
|-----------|-----|----|------------|
| RT Plan Label | (300A,0002) | SH | R |
| RT Plan Name | (300A,0003) | LO | R |
| RT Plan Description | (300A,0004) | ST | R |
| RT Plan Date | (300A,0006) | DA | R |
| RT Plan Time | (300A,0007) | TM | R |
| Plan Intent | (300A,000A) | CS | R |
| Treatment Site | (3010,0077) | LO | R |

**Instance Level — RT Dose additional attributes (when Modality = RTDOSE):**

| Attribute | Tag | VR | Return Key |
|-----------|-----|----|------------|
| Content Date | (0008,0023) | DA | R |
| Content Time | (0008,0033) | TM | R |
| Dose Type | (3004,0004) | CS | R |
| Dose Comment | (3004,0006) | LO | R |
| Dose Summation Type | (3004,000A) | CS | R |

**Instance Level — Image modality additional attributes (when Modality is an image type):**

| Attribute | Tag | VR | Return Key |
|-----------|-----|----|------------|
| Image Position (Patient) | (0020,0032) | DS | R |
| Rows | (0028,0010) | US | R |
| Columns | (0028,0011) | US | R |

**Key:** R = Required; U = Unique key; O = Optional
