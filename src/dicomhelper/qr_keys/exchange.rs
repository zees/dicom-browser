//! The query in forms other tools take (plan-83 §7.6): a dcmtk `findscu`
//! command line, and the identifier as a DICOM file (`findscu`'s query file).

use dicom_core::header::Header;
use dicom_core::value::Value;
use dicom_object::mem::InMemElement;
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};

use super::InfoModel;

/// Where `findscu` would send the query: a DIMSE connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindscuTarget {
    pub calling_ae: String,
    /// `CALLED_AE@host:port`.
    pub address: String,
    pub tls: bool,
}

/// A `findscu` command line for the query: the model's root option, the AE
/// titles, host and port, then one `-k` per key, sequence keys as dcmtk
/// paths (`(0008,1110)[0].(0008,1150)=…`). Single-quoted for a POSIX shell.
pub fn findscu_command(
    target: &FindscuTarget,
    model: InfoModel,
    identifier: &InMemDicomObject,
) -> String {
    let (called, host_port) = target
        .address
        .split_once('@')
        .unwrap_or(("ANY-SCP", target.address.as_str()));
    let (host, port) = host_port.rsplit_once(':').unwrap_or((host_port, "104"));
    let mut args: Vec<String> = vec![
        "findscu".to_owned(),
        "-v".to_owned(),
        match model {
            InfoModel::PatientRoot => "-P",
            InfoModel::StudyRoot => "-S",
        }
        .to_owned(),
    ];
    if target.tls {
        // dcmtk needs the client's own key and certificate for TLS; the
        // connection's are not copied into a command line.
        args.push("+tls".to_owned());
        args.push("KEY.pem".to_owned());
        args.push("CERT.pem".to_owned());
    }
    args.extend([
        "-aet".to_owned(),
        quote(&target.calling_ae),
        "-aec".to_owned(),
        quote(called),
        quote(host),
        quote(port),
    ]);
    let mut keys = Vec::new();
    push_keys(identifier, "", &mut keys);
    for k in keys {
        args.push("-k".to_owned());
        args.push(quote(&k));
    }
    args.join(" ")
}

/// One `-k` value per leaf: `(gggg,eeee)=value`, or the bare path for an
/// empty key. An empty sequence, or an empty item, is given as its path.
fn push_keys(obj: &InMemDicomObject, prefix: &str, out: &mut Vec<String>) {
    for elem in obj.iter() {
        let t = elem.tag();
        let path = format!("{prefix}({:04X},{:04X})", t.group(), t.element());
        match elem.value() {
            Value::Sequence(seq) if seq.items().is_empty() => out.push(path),
            Value::Sequence(seq) => {
                for (i, item) in seq.items().iter().enumerate() {
                    let item_path = format!("{path}[{i}]");
                    if item.iter().next().is_none() {
                        out.push(item_path);
                    } else {
                        push_keys(item, &format!("{item_path}."), out);
                    }
                }
            }
            _ => match text(elem) {
                Some(v) if !v.is_empty() => out.push(format!("{path}={v}")),
                _ => out.push(path),
            },
        }
    }
}

fn text(elem: &InMemElement) -> Option<String> {
    match elem.value() {
        Value::Primitive(pv) => Some(pv.to_str().trim_end_matches(['\0', ' ']).to_owned()),
        _ => None,
    }
}

/// `'…'`, with embedded quotes closed and escaped; plain words unquoted.
fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.,:/@".contains(&b))
    {
        return s.to_owned();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The identifier as a DICOM file (Explicit VR Little Endian), the form
/// `findscu` reads a query from. The file meta names the model's C-FIND SOP
/// class and a fresh instance UID; the data set is the identifier as is.
pub fn identifier_file(
    model: InfoModel,
    identifier: &InMemDicomObject,
) -> Result<DefaultDicomObject, String> {
    let meta = FileMetaTableBuilder::new()
        .transfer_syntax(dicom_dictionary_std::uids::EXPLICIT_VR_LITTLE_ENDIAN)
        .media_storage_sop_class_uid(model.find_sop_class())
        .media_storage_sop_instance_uid(format!("2.25.{}", uuid::Uuid::new_v4().as_u128()))
        .build()
        .map_err(|e| format!("file meta: {e}"))?;
    Ok(identifier.clone().with_exact_meta(meta))
}

/// A DICOM file's data set as an identifier: the file meta dropped.
pub fn identifier_from_file(file: DefaultDicomObject) -> InMemDicomObject {
    file.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_core::{DataElement, VR};
    use dicom_dictionary_std::tags;

    fn target() -> FindscuTarget {
        FindscuTarget {
            calling_ae: "DICOM_BROWSER".to_owned(),
            address: "ARCHIVE@pacs.example:11112".to_owned(),
            tls: false,
        }
    }

    #[test]
    fn a_command_line_carries_every_key() {
        let mut id = InMemDicomObject::new_empty();
        id.put(DataElement::new(
            tags::QUERY_RETRIEVE_LEVEL,
            VR::CS,
            "STUDY",
        ));
        id.put(DataElement::new(tags::PATIENT_NAME, VR::PN, "O'Brien*"));
        id.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, ""));
        let mut item = InMemDicomObject::new_empty();
        item.put(DataElement::new(
            tags::REFERENCED_SOP_INSTANCE_UID,
            VR::UI,
            "1.2",
        ));
        id.put(DataElement::new(
            tags::REFERENCED_STUDY_SEQUENCE,
            VR::SQ,
            Value::Sequence(DataSetSequence::from(vec![item])),
        ));
        id.put(DataElement::new(
            tags::REFERENCED_PATIENT_SEQUENCE,
            VR::SQ,
            Value::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new())),
        ));
        let cmd = findscu_command(&target(), InfoModel::StudyRoot, &id);
        assert_eq!(
            cmd,
            "findscu -v -S -aet DICOM_BROWSER -aec ARCHIVE pacs.example 11112 \
             -k '(0008,0052)=STUDY' \
             -k '(0008,1110)[0].(0008,1155)=1.2' \
             -k '(0008,1120)' \
             -k '(0010,0010)=O'\\''Brien*' \
             -k '(0020,000D)'"
        );
        let cmd = findscu_command(
            &FindscuTarget {
                tls: true,
                ..target()
            },
            InfoModel::PatientRoot,
            &InMemDicomObject::new_empty(),
        );
        assert!(cmd.starts_with("findscu -v -P +tls"), "{cmd}");
    }

    #[test]
    fn the_identifier_file_round_trips() {
        let mut id = InMemDicomObject::new_empty();
        id.put(DataElement::new(
            tags::QUERY_RETRIEVE_LEVEL,
            VR::CS,
            "SERIES",
        ));
        id.put(DataElement::new(tags::MODALITY, VR::CS, "CT"));
        let file = identifier_file(InfoModel::StudyRoot, &id).unwrap();
        assert_eq!(
            file.meta().media_storage_sop_class_uid(),
            InfoModel::StudyRoot.find_sop_class()
        );
        let mut bytes = Vec::new();
        file.write_all(&mut bytes).unwrap();
        let back = dicom_object::from_reader(&bytes[128..]).unwrap();
        let back = identifier_from_file(back);
        assert_eq!(back.get(tags::MODALITY).unwrap().to_str().unwrap(), "CT");
        assert!(back.get(tags::TRANSFER_SYNTAX_UID).is_none());
    }
}
