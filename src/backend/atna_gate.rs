//! The ATNA outbound gate (plan-70 §3, ITI-19): with ATNA mode on, a
//! connection without TLS or without a usable client identity is refused
//! before anything is sent.
//!
//! The policy itself is [`Connection::atna_violation`]. It is checked twice:
//!
//! - when a connection is opened ([`build_backend`](super::build_backend),
//!   [`echo_connection`](super::echo_connection)), so the user gets a message
//!   that names the setting;
//! - at the wire, as a backstop for paths that never build a backend: the
//!   DIMSE association setup ([`dimse_refusal`]), and every HTTP client,
//!   which is built `https_only` in ATNA mode (`dicomweb::http`). That also
//!   covers a FHIR server's discovered DICOMweb endpoint and a redirect to
//!   plain http.

use std::path::Path;

use dicom_object::DefaultDicomObject;

use super::{BackendError, DicomBackend, Instance, Patient, Series, StudyQuery};
use crate::config::{Connection, DimseConfig};

/// Why `connection` may not be opened now, or `None`. Beyond the policy, the
/// identity has to load: an HTTP client would otherwise carry on without it.
pub fn refusal(connection: &Connection) -> Option<String> {
    if !crate::audit::is_enabled() {
        return None;
    }
    if let Some(why) = connection.atna_violation() {
        return Some(why);
    }
    let (cert, key) = connection.client_identity_paths()?;
    super::tls::load_client_identity(cert, key).err().map(|e| {
        format!("Refused by ATNA mode (Settings → ATNA / Audit): the client certificate is unusable: {e}")
    })
}

/// The DIMSE backstop: the policy alone, since the association setup loads
/// the identity itself and fails on a bad one.
pub(super) fn dimse_refusal(config: &DimseConfig) -> Option<String> {
    if !crate::audit::is_enabled() {
        return None;
    }
    Connection::Dimse(config.clone()).atna_violation()
}

/// The backend of a refused connection: every call fails with the reason, so
/// each caller reports it the way it reports an unreachable archive.
pub(super) struct RefusedBackend {
    name: String,
    reason: String,
}

impl RefusedBackend {
    pub(super) fn new(connection: &Connection, reason: String) -> Self {
        log::warn!("{}: {reason}", connection.display_label());
        Self {
            name: connection.display_label(),
            reason,
        }
    }

    fn refuse<T>(&self) -> Result<T, BackendError> {
        Err(BackendError(self.reason.clone()))
    }
}

impl DicomBackend for RefusedBackend {
    fn name(&self) -> &str {
        &self.name
    }
    fn query_studies(&self, _: &StudyQuery) -> Result<Vec<Patient>, BackendError> {
        self.refuse()
    }
    fn query_series(&self, _: &str) -> Result<Vec<Series>, BackendError> {
        self.refuse()
    }
    fn query_instances(&self, _: &str, _: &str, _: &str) -> Result<Vec<Instance>, BackendError> {
        self.refuse()
    }
    // `get_instance` and `get_instance_object` default to each other: one
    // must be overridden.
    fn get_instance_object(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<DefaultDicomObject, BackendError> {
        self.refuse()
    }
    fn store_instance(&self, _: &Path) -> Result<(), BackendError> {
        self.refuse()
    }
    fn store_instance_object(&self, _: &DefaultDicomObject) -> Result<(), BackendError> {
        self.refuse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_backend_fails_every_path_with_the_reason() {
        let conn = Connection::Dimse(DimseConfig::new("PACS@host:104"));
        let backend = RefusedBackend::new(&conn, "the reason".to_owned());
        let reason = |r: Result<(), BackendError>| r.unwrap_err().0;
        assert_eq!(reason(backend.query_series("1.2").map(drop)), "the reason");
        assert_eq!(
            reason(backend.query_studies(&StudyQuery::default()).map(drop)),
            "the reason"
        );
        assert_eq!(
            reason(backend.get_instance("1", "2", "3", "4").map(drop)),
            "the reason"
        );
        assert_eq!(
            reason(backend.get_series_objects("1", "2", &mut |_| {})),
            "the reason"
        );
        assert_eq!(
            reason(backend.store_instance(Path::new("x.dcm"))),
            "the reason"
        );
    }
}
