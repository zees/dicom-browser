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
| Storage (C-STORE) SCP (transient) | DICOM-BROWSER (C-MOVE listener) | DIMSE (`retrieve_method = "c_move"`) |
| QIDO-RS Search (User Agent) | DICOM-BROWSER | DICOMWeb |
| WADO-RS Retrieve (User Agent) | DICOM-BROWSER | DICOMWeb |
| STOW-RS Store (User Agent) | DICOM-BROWSER | DICOMWeb (Trans-Move destination) |
