use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Send destinations (shared across connections)
// ---------------------------------------------------------------------------

/// A named destination used by Send dialog push modes.
/// `Dimse` entries are used for C-MOVE Push; `DicomWeb` entries for SEND-RS Push.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SendDestination {
    /// DIMSE AE Title — used for C-MOVE Push (source SCP delivers directly to this AET).
    Dimse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// AE Title as registered on the source SCP, e.g. "WORKSTATION".
        ae_title: String,
    },
    /// DICOMweb base URL — used for SEND-RS Push or Direct STOW-RS.
    DicomWeb {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        url: String,
    },
}

impl SendDestination {
    pub fn display_label(&self) -> String {
        match self {
            SendDestination::Dimse { name, ae_title } => {
                match name.as_deref().filter(|n| !n.is_empty()) {
                    Some(n) => format!("{n} ({ae_title})"),
                    None => ae_title.clone(),
                }
            }
            SendDestination::DicomWeb { name, url } => {
                match name.as_deref().filter(|n| !n.is_empty()) {
                    Some(n) => format!("{n} ({url})"),
                    None => url.clone(),
                }
            }
        }
    }

    pub fn address(&self) -> &str {
        match self {
            SendDestination::Dimse { ae_title, .. } => ae_title,
            SendDestination::DicomWeb { url, .. } => url,
        }
    }

    pub fn name_mut(&mut self) -> &mut Option<String> {
        match self {
            SendDestination::Dimse { name, .. } => name,
            SendDestination::DicomWeb { name, .. } => name,
        }
    }
}
