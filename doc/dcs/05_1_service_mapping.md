# 5 Service and Interoperability Description

## 5.1 Mapping of Services to Application Entities

The following table maps each implemented DICOM service to the Application Entity that uses or provides it, and the backend type required.

| Service | AE / Role | Required Backend |
|---------|-----------|-----------------|
| Verification (C-ECHO) SCU | DICOM-BROWSER | DIMSE |
| Q/R Find (C-FIND) SCU | DICOM-BROWSER | DIMSE |
| Q/R Get (C-GET) SCU | DICOM-BROWSER | DIMSE (`retrieve_method = "c_get"`) |
| Q/R Move (C-MOVE) SCU | DICOM-BROWSER | DIMSE (`retrieve_method = "c_move"`) |
| Storage (C-STORE) SCU | DICOM-BROWSER | DIMSE (Trans-Move destination) |
| Storage (C-STORE) SCP, C-GET sub-operations | DICOM-BROWSER | DIMSE (`retrieve_method = "c_get"`) |
| Storage (C-STORE) SCP (transient), C-MOVE sub-operations | DICOM-BROWSER (C-MOVE listener) | DIMSE (`retrieve_method = "c_move"`) |
| QIDO-RS Search (User Agent) | DICOM-BROWSER | DICOMweb, FHIR (discovered endpoint) |
| WADO-RS Retrieve (User Agent) | DICOM-BROWSER | DICOMweb, FHIR (discovered endpoint) |
| STOW-RS Store (User Agent) | DICOM-BROWSER | DICOMweb (Trans-Move destination) |
| SEND-RS Send (User Agent) | DICOM-BROWSER | DICOMweb |
| Capabilities (OPTIONS) (User Agent) | DICOM-BROWSER | DICOMweb |
| DELETE (non-standard, User Agent) | DICOM-BROWSER | DICOMweb |
| Change feed (non-standard, User Agent) | DICOM-BROWSER | DICOMweb (when advertised) |
| De-identification (PS3.15 Annex E) | Anonymizer (local) | Any backend as source; local folder or ZIP as output |
