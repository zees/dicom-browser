[![Clippy and Tests](https://github.com/zees/dicom-browser/actions/workflows/check.yml/badge.svg)](https://github.com/zees/dicom-browser/actions/workflows/check.yml)

[![Format](https://github.com/zees/dicom-browser/actions/workflows/fmt.yml/badge.svg)](https://github.com/zees/dicom-browser/actions/workflows/fmt.yml)

[![Release Builds](https://github.com/zees/dicom-browser/actions/workflows/build.yaml/badge.svg)](https://github.com/zees/dicom-browser/actions/workflows/build.yaml)


# DICOM Browser

![](img/DICOM_Browser.png)

A DICOM Browser written in Rust working on multiple backends.

## Motivation

The main motivations for this project are:

- Create a viewer that natively supports DICOMWeb
- Create an application that natively can handle TLS encrypted connections
- Create an application that can work with DIMSE, DICOMWeb and file system interchangeably
- ... and while doing all of the provide some viewing "amenities" (see below)

## Features

- **Query**:
  - **Multiple Backends**
    - Query
      - DIMSE
      - DICOMweb
      - file system
      - FHIR
  - **Tree View** – Query Patient → Study → Series → Instance
  - **Sidebar** – show Query details for all levels
  - **Instance Level Query** – Support instance level query for common attributes of common (RT) modalities
  - **Search Query Information** – Search through all query responses (automatic fetching of missing responses)
- **Retrieve**:
  - **Multiple Backends**
    - Retrieve from
      - DIMSE
      - DICOMWeb
      - file system
  - **Multiple Associations** – handle multiple parallel associations (default: 10)
- **DICOM Sniffer** - Trace DICOM communication (DIMSE and DICOMweb over plain HTTP)
- **Anonymizer** - Full anonymization with de-facing option
- **Attribute Viewer** – View DICOM attributes
  - **ROI Overview** – show ROI details for RT Structure Sets
  - **Beam Overview** – show Beam summary for RT Plans
  - **MLC View** - show MLC leaves
  - **Dose Reference Viewer** - show all Dose References in an RT Plan and the beam contributions
  - **XML View** - show embedded XML data
- **Attribute Differ** – View differences between DICOM messages
- **Patient Overview** - View Series and "RT Bundles" of a selected patient
  - **Image Series Viewer** – View image series in a multi-planar reconstruction (axial, sagittal, coronal)
  - **RT Viewer** - View RT Structure Set ROIs, RT Dose volumes and MLC positions as overlays on the MPR views/reconstructed views
- **Structured Report Viewer** - View content of SR documents as textual reports
- **Registration Viewer** - View registration between two Frame of References in a fused view
  - View contours from RT Structure Sets (including "HDSS" contours)
- **Synthetic Data Generator** - Generate synthetic image data for
  - Geometric shapes
  - artificial head anatomy
- **Trans-Move** – Move data from any backend (DIMSE / DICOMWeb / file system) to any other backend
- **Resolve References** - For File System-based queries, resolve references to other instances
- **Zip files**:
  - Zip DICOM files (on Patient/Study/Series level)
  - Drop a zip file including DICOM files on the application to view the archive
- **FHIR Subscriptions** - subscribe to Patient or ImagingStudy resources on a FHIR server and retrieve updates.

### Screenshots

  | <img src="img/patient_overview_1.png" width="200"/> | <img src="img/patient_overview_2.png" width="200"/> | <img src="img/mpr_rt.png" width="200"/> |
  | --- | --- | --- |
  | <img src="img/diff_viewer.png" width="200"/> | <img src="img/anonymization_with_defacing.png" width="200"/> | <img src="img/dicom_trace.png" width="200"/> |
