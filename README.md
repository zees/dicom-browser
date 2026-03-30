# DICOM Query Browser

Ein DICOM-Query-Browser in Rust mit `egui` / `eframe`.

## Features

- **Address bar** with type recognition (DIMSE / DICOMweb / file system), history dropdown
- **Tree View** – Patient → Study → Series → Instance
- **Sidebar** – show Query-Details
- **Viewer** – View DICOM data (different viewer options: attribute, pixel data, dose overlay...)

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

- `backend/dimse.rs` – C-FIND / C-GET via `dicom-rs` / `dicom-ul`
- `backend/dicomweb.rs` – QIDO-RS / WADO-RS via `reqwest`
- `backend/filesystem.rs` – directory scanner using  `dicom-rs`
- WASM-Export: `cargo build --target wasm32-unknown-unknown` (eframe supports this out-of-the-box)
