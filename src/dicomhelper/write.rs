//! Writing DICOM files safely.

use std::path::Path;

use dicom_object::DefaultDicomObject;

/// Write to `<dest>.dcm.part` and rename over `dest`, so an interrupted write
/// never leaves a truncated object where a valid one was.
///
/// The file meta group is written as the object carries it: nothing here
/// regenerates UIDs or implementation identifiers (plan-55 decision 5).
pub fn write_atomic(obj: &DefaultDicomObject, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension("dcm.part");
    obj.write_to_file(&tmp)
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("renaming to {}: {e}", dest.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::{DataElement, VR};
    use dicom_dictionary_std::tags;
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    #[test]
    fn the_file_meta_is_written_exactly_as_read() {
        // An edited SOP Instance UID must not leak into the meta, and the
        // writer must not stamp its own implementation identity.
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tags::SOP_CLASS_UID,
            VR::UI,
            "1.2.840.10008.5.1.4.1.1.2",
        ));
        obj.put(DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.2"));
        // Numeric UIDs only: dicom-object (0.10.1+) refuses to read a meta UID
        // with any other character.
        // `with_exact_meta`: a meta that disagrees with the data set, as a file
        // read from disk after an edit carries it (`with_meta` would fill the
        // meta from the data set instead).
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax("1.2.840.10008.1.2.1")
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
            .media_storage_sop_instance_uid("1.2.3.1")
            .implementation_class_uid("1.2.3.4.5.6")
            .implementation_version_name("THEIRS_1")
            .build()
            .unwrap();
        let file = obj.with_exact_meta(meta);
        let dir = std::env::temp_dir().join(format!("dcmb-write-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("x.dcm");
        write_atomic(&file, &dest).unwrap();
        assert!(!dir.join("x.dcm.part").exists(), "temp file renamed away");

        let back = dicom_object::open_file(&dest).unwrap();
        let meta = back.meta();
        assert_eq!(
            meta.media_storage_sop_instance_uid().trim_end_matches('\0'),
            "1.2.3.1"
        );
        assert_eq!(
            meta.implementation_class_uid().trim_end_matches('\0'),
            "1.2.3.4.5.6"
        );
        assert_eq!(
            meta.implementation_version_name
                .as_deref()
                .map(|s| s.trim()),
            Some("THEIRS_1")
        );
        let sop = back
            .element(tags::SOP_INSTANCE_UID)
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(sop.trim_end_matches('\0'), "1.2.3.2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
