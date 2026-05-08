//! C-ECHO (Verification) SCU.

use std::time::Duration;
use dicom_core::VR;
use dicom_dictionary_std::{tags, uids};
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use super::BackendError;
use super::assoc::{base_assoc_opts, establish_dimse_assoc, with_read_timeout};
use super::pdu::{
    build_command, encode_u16, encode_ui, parse_command_field_status, split_command_data,
    NO_DATASET,
};
use crate::config::DimseConfig;

const CF_C_ECHO_RQ: u16 = 0x0030;
const CF_C_ECHO_RSP: u16 = 0x8030;

/// Perform a C-ECHO (Verification) to the remote SCP described by `config`.
/// Returns `Ok(())` on success or `Err(message)` on failure.
pub fn echo(config: &DimseConfig) -> Result<(), String> {
    let mut assoc = establish_dimse_assoc(
        with_read_timeout(
            base_assoc_opts(config)
                .with_abstract_syntax(uids::VERIFICATION)
                .max_pdu_length(config.max_pdu_length)
                .write_timeout(Duration::from_secs(config.connection_timeout_secs)),
            config.response_timeout_secs,
        ),
        config,
        "C-ECHO",
    )
    .map_err(|e: BackendError| e.0)?;

    let pc = assoc
        .presentation_contexts()
        .first()
        .cloned()
        .ok_or_else(|| "No presentation context accepted".to_owned())?;

    let echo_rq = build_command(&[
        (tags::AFFECTED_SOP_CLASS_UID, VR::UI, encode_ui(uids::VERIFICATION)),
        (tags::COMMAND_FIELD, VR::US, encode_u16(CF_C_ECHO_RQ)),
        (tags::MESSAGE_ID, VR::US, encode_u16(1)),
        (tags::COMMAND_DATA_SET_TYPE, VR::US, encode_u16(NO_DATASET)),
    ]);

    assoc
        .send(&Pdu::PData {
            data: vec![PDataValue {
                presentation_context_id: pc.id,
                value_type: PDataValueType::Command,
                is_last: true,
                data: echo_rq,
            }],
        })
        .map_err(|e| format!("Send C-ECHO-RQ: {e}"))?;

    match assoc.receive().map_err(|e| format!("Receive: {e}"))? {
        Pdu::PData { data } => {
            if let Some((_, cmd_bytes)) = split_command_data(data).0 {
                let (cf, status, _) = parse_command_field_status(&cmd_bytes)
                    .map_err(|e| format!("Parse response: {e}"))?;
                if cf != CF_C_ECHO_RSP {
                    return Err(format!("Unexpected command field: 0x{cf:04X}"));
                }
                if status != 0x0000 {
                    return Err(format!("C-ECHO-RSP status 0x{status:04X}"));
                }
            }
        }
        other => return Err(format!("Unexpected PDU: {other:?}")),
    }

    let _ = assoc.release();
    Ok(())
}
