# DICOM Query Browser

A DICOM-Query-Browser in Rust using `egui` / `eframe`.

## Features

- **Address bar** with type recognition (DIMSE / DICOMweb / file system), history dropdown
- **Tree View** – Query Patient → Study → Series → Instance
- **Sidebar** – show Query details
- **Attribute Viewer** – View DICOM attributes
  - **ROI Overview** – show ROI details for RT Structure Sets
  - **Beam Overview** – show Beam summary for RT Plans
- **Attribute Differ** – View differences between DICOM messages
- **Image Series Viewer** – View image series

### Screenshots

#### Main Window

![Main Window](img/dicom_browser_main.png)

#### Attribute Editor

![Attribute Editor](img/attribute_editor.png)

## Build

```bash
cargo run
```

## Next Steps

- WASM-Export: `cargo build --target wasm32-unknown-unknown` (eframe supports this out-of-the-box)
