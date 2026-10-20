//! Writes captured C-STORE instances to disk as DICOM Part-10 files (D11), so
//! a long capture doesn't hold every instance in memory and the browser can
//! open them like any other file.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;

use dicom_object::meta::FileMetaTableBuilder;

pub struct Spill {
    dir: PathBuf,
    counter: u64,
    /// Bytes written so far (datasets only).
    pub bytes: u64,
}

impl Spill {
    /// `dir` must exist; the caller owns its lifetime (the app deletes it
    /// when the trace tab closes).
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            counter: 0,
            bytes: 0,
        }
    }

    /// Writes preamble, file meta and the dataset bytes exactly as captured
    /// (no re-encoding, so a deflated dataset stays deflated as Part 10 wants).
    pub fn write(
        &mut self,
        sop_class: &str,
        sop_instance: &str,
        transfer_syntax: &str,
        dataset: &[u8],
    ) -> std::io::Result<PathBuf> {
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(sop_class)
            .media_storage_sop_instance_uid(sop_instance)
            .transfer_syntax(transfer_syntax)
            .build()
            .map_err(std::io::Error::other)?;
        self.counter += 1;
        let path = self.dir.join(format!("{:06}.dcm", self.counter));
        let part = path.with_extension("dcm.part");
        {
            let mut w = BufWriter::new(File::create(&part)?);
            w.write_all(&[0u8; 128])?;
            w.write_all(b"DICM")?;
            meta.write(&mut w).map_err(std::io::Error::other)?;
            w.write_all(dataset)?;
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        std::fs::rename(&part, &path)?;
        self.bytes += dataset.len() as u64;
        Ok(path)
    }

    /// Writes a Part-10 instance received whole (DICOMweb `application/
    /// dicom`): a zero preamble, then `file` from its `DICM` prefix on, as
    /// transferred. `dataset_len` is what counts against the budget.
    pub fn write_part10(&mut self, file: &[u8], dataset_len: u64) -> std::io::Result<PathBuf> {
        self.counter += 1;
        let path = self.dir.join(format!("{:06}.dcm", self.counter));
        let part = path.with_extension("dcm.part");
        {
            let mut w = BufWriter::new(File::create(&part)?);
            w.write_all(&[0u8; 128])?;
            w.write_all(file)?;
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        std::fs::rename(&part, &path)?;
        self.bytes += dataset_len;
        Ok(path)
    }
}
