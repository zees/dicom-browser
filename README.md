# DICOM Query Browser

A DICOM-Query-Browser in Rust using `egui` / `eframe`.

## Features

- **Address bar** with type recognition (DIMSE / DICOMweb / file system), history dropdown
- **Query**:
  - **Tree View** – Query Patient → Study → Series → Instance
  - **Multiple Backends** – Query DIMSE / DICOMWeb / file system DICOM nodes
  - **Sidebar** – show Query details for all levels
  - **Instance Level Query** – Support instance level query for common attributes of common (RT) modalities
  - **Search** – Search through all query responses (automatic fetching of missing responses)
- **Retrieve**:
  - **Multiple Backends** – Retrieve from DIMSE / DICOMWeb / file system DICOM nodes
  - **Multiple Associations** – handle multiple parallel associations (default: 100)
- **Attribute Viewer** – View DICOM attributes
  - **ROI Overview** – show ROI details for RT Structure Sets
  - **Beam Overview** – show Beam summary for RT Plans
- **Attribute Differ** – View differences between DICOM messages
- **Image Series Viewer** – View image series in a multi-planar reconstruction (axial, sagittal, coronal)
- **Trans-Move** – Move data from any backend (DIMSE / DICOMWeb / file system) to any other backend
- **Resolve References** - For File System-based queries, resolve references to other instances

### Screenshots

#### Main Window

![Main Window](img/dicom_browser_main.png)

#### Attribute Viewer

![Attribute Editor](img/attribute_editor.png)

## Build

```bash
cargo run
```

## Next Steps

- WASM-Export: `cargo build --target wasm32-unknown-unknown` (eframe supports this out-of-the-box)
