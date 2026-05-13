# DICOM Browser

A DICOM-Query-Browser in Rust using `egui` / `eframe`.

## Features

- **Query**:
  - **Multiple Backends**
    - Query
      - DIMSE
      - DICOMweb
      - file system
      - FHIR
  - **Tree View** – Query Patient → Study → Series → Instance
  - **Multiple Backends** – Query DIMSE / DICOMWeb / file system DICOM nodes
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
- **Attribute Viewer** – View DICOM attributes
  - **ROI Overview** – show ROI details for RT Structure Sets
  - **Beam Overview** – show Beam summary for RT Plans
  - **MLC View** - show MLC leaves
- **Attribute Differ** – View differences between DICOM messages
- **Image Series Viewer** – View image series in a multi-planar reconstruction (axial, sagittal, coronal)
- **RT Viewer** - View RT Structure Set ROIs, RT Dose volumes and MLC positions as overlays on the MPR views/reconstructed views
- **Structured Report Viewer** - View content of SR documents as textual reports
- **Registration Viewer** - View registration between two Frame of References in a fused view
  - View contours from RT Structure Sets (including "HDSS" contours)
- **Trans-Move** – Move data from any backend (DIMSE / DICOMWeb / file system) to any other backend
- **Resolve References** - For File System-based queries, resolve references to other instances

### Screenshots

#### Main Window

![Main Window](img/dicom_browser_main.png)

#### RT Viewer

![RT Viewer](img/view_rt_data.png)

## Build

```bash
cargo run
```

## Next Steps

- WASM-Export: `cargo build --target wasm32-unknown-unknown` (eframe supports this out-of-the-box)
