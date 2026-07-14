//! C-ECHO (Verification) SCU.

use super::BackendError;
use super::assoc::{
    base_assoc_opts, establish_dimse_assoc, is_dimse_tls_enabled, with_read_timeout,
};
use super::pdu::{
    NO_DATASET, build_command, encode_u16, encode_ui, parse_command_field_status,
    split_command_data,
};
use crate::config::DimseConfig;
use dicom_core::VR;
use dicom_dictionary_std::{tags, uids};
use dicom_ul::pdu::{PDataValue, PDataValueType, Pdu};
use log::{debug, error, info};
use std::time::Duration;

const CF_C_ECHO_RQ: u16 = 0x0030;
const CF_C_ECHO_RSP: u16 = 0x8030;

/// Perform a C-ECHO (Verification) to the remote SCP described by `config`.
/// Returns `Ok(())` on success or `Err(message)` on failure.
pub fn echo(config: &DimseConfig) -> Result<(), String> {
    info!(
        "DIMSE C-ECHO: address={} calling_aet={} tls={} server_name={:?} timeouts(connect={}s, response={}s)",
        config.address,
        config.calling_ae_title,
        is_dimse_tls_enabled(config),
        config.tls_server_name.as_deref().unwrap_or(""),
        config.connection_timeout_secs,
        config.response_timeout_secs,
    );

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
    .map_err(|e| {
        let e = BackendError::from(e);
        error!("DIMSE C-ECHO: association failed: {}", e.0);
        e.0
    })?;
    debug!(
        "DIMSE C-ECHO: association established to {}",
        config.address
    );

    let pc = assoc
        .presentation_contexts()
        .first()
        .cloned()
        .ok_or_else(|| {
            error!(
                "DIMSE C-ECHO: no presentation context accepted (server rejected Verification?)"
            );
            "No presentation context accepted".to_owned()
        })?;
    debug!("DIMSE C-ECHO: accepted presentation context id={}", pc.id);

    let echo_rq = build_command(&[
        (
            tags::AFFECTED_SOP_CLASS_UID,
            VR::UI,
            encode_ui(uids::VERIFICATION),
        ),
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
        .map_err(|e| {
            error!("DIMSE C-ECHO: send C-ECHO-RQ failed: {e}");
            format!("Send C-ECHO-RQ: {e}")
        })?;
    debug!("DIMSE C-ECHO: C-ECHO-RQ sent, awaiting response");

    match assoc.receive().map_err(|e| {
        error!("DIMSE C-ECHO: receive failed: {e}");
        format!("Receive: {e}")
    })? {
        Pdu::PData { data } => {
            if let Some((_, cmd_bytes)) = split_command_data(data).0 {
                let (cf, status, _) = parse_command_field_status(&cmd_bytes).map_err(|e| {
                    error!("DIMSE C-ECHO: parse response failed: {e}");
                    format!("Parse response: {e}")
                })?;
                if cf != CF_C_ECHO_RSP {
                    error!("DIMSE C-ECHO: unexpected command field 0x{cf:04X}");
                    return Err(format!("Unexpected command field: 0x{cf:04X}"));
                }
                if status != 0x0000 {
                    error!("DIMSE C-ECHO: non-success status 0x{status:04X}");
                    return Err(format!("C-ECHO-RSP status 0x{status:04X}"));
                }
            }
        }
        other => {
            error!("DIMSE C-ECHO: unexpected PDU: {other:?}");
            return Err(format!("Unexpected PDU: {other:?}"));
        }
    }

    let _ = assoc.release();
    info!("DIMSE C-ECHO: success ({})", config.address);
    Ok(())
}
