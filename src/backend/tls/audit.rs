//! Node Authentication alerts (plan-70 §5) for every outbound TLS link:
//! DIMSE associations, DICOMweb and FHIR requests.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{looks_like_certificate_error, looks_like_client_cert_required};

/// At most one alert per peer in this interval. A batch retrieve against a
/// peer whose certificate is rejected fails once per instance; the trail
/// needs the fact, not one copy per image.
const REPEAT_AFTER: Duration = Duration::from_secs(60);

/// A TLS link that failed on a certificate (the peer's, or ours as the peer
/// judged it) is a Node Authentication alert. Other failures (refused, timed
/// out, rejected association, HTTP errors) are not. `link` names the
/// protocol for the description ("DIMSE TLS association", "HTTPS request").
pub fn audit_node_authentication_failure(peer: &str, link: &str, error: &str) {
    if !crate::audit::is_enabled()
        || !(looks_like_certificate_error(error) || looks_like_client_cert_required(error))
        || !first_in_a_while(peer, Instant::now())
    {
        return;
    }
    use crate::audit::{AlertKind, AlertSubject, AuditEvent, Outcome};
    crate::audit::emit(AuditEvent::security_alert(
        AlertKind::NodeAuthentication,
        Outcome::SeriousFailure,
        AlertSubject::Node(peer.to_owned()),
        format!("{link} failed: {error}"),
    ));
}

fn first_in_a_while(peer: &str, now: Instant) -> bool {
    static LAST: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
    let mut guard = LAST.lock().unwrap_or_else(|p| p.into_inner());
    let last = guard.get_or_insert_with(HashMap::new);
    last.retain(|_, at| now.saturating_duration_since(*at) < REPEAT_AFTER);
    if last.contains_key(peer) {
        return false;
    }
    last.insert(peer.to_owned(), now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_alert_per_peer_per_interval() {
        let t0 = Instant::now();
        let peer = "repeat-test.example:443";
        assert!(first_in_a_while(peer, t0));
        assert!(!first_in_a_while(peer, t0 + Duration::from_secs(1)));
        assert!(first_in_a_while("other-test.example:443", t0));
        assert!(first_in_a_while(peer, t0 + REPEAT_AFTER));
    }
}
