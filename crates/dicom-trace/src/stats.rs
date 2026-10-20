//! Trace statistics (plan-65 §7): per association, per operation type, and
//! the histogram of final statuses. Computed on demand from a [`TraceStore`].

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use crate::describe::{StatusCategory, StatusInfo, describe_http_response, describe_status};
use crate::model::{ConnectionId, EventKind, Operation};
use crate::store::TraceStore;

#[derive(Debug, Clone)]
pub struct AssociationStats {
    pub id: ConnectionId,
    /// Opening to closing (or to the last event while still open).
    pub duration: Duration,
    pub requests: usize,
    pub failed: usize,
    pub warnings: usize,
    /// Requests per operation.
    pub ops: Vec<(Operation, usize)>,
    /// Payload bytes, indexed by [`crate::Direction::index`].
    pub bytes: [u64; 2],
    /// Both directions, bytes per second; `None` for a zero duration.
    pub throughput: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct OpStats {
    /// The request operation.
    pub op: Operation,
    pub requests: usize,
    /// Requests with a captured final response.
    pub answered: usize,
    pub failed: usize,
    pub warnings: usize,
    /// Dataset bytes of the requests (C-STORE: the instances; HTTP: the
    /// request bodies).
    pub request_bytes: u64,
    /// Dataset bytes of the responses (C-FIND matches; HTTP: the response
    /// bodies).
    pub response_bytes: u64,
    pub rtt_min: Option<Duration>,
    pub rtt_median: Option<Duration>,
    pub rtt_max: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct StatusCount {
    /// The request operation the status answered.
    pub op: Operation,
    pub code: u16,
    pub info: StatusInfo,
    pub count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct TraceStatistics {
    pub associations: Vec<AssociationStats>,
    /// Sorted by operation name.
    pub ops: Vec<OpStats>,
    /// Final (non-pending) response statuses, including responses whose
    /// request is not in the capture; most frequent first.
    pub statuses: Vec<StatusCount>,
}

pub fn statistics(store: &TraceStore) -> TraceStatistics {
    let mut associations = Vec::with_capacity(store.connections().len());
    for c in store.connections() {
        let last_event = c
            .event_ids
            .last()
            .and_then(|id| store.event(*id))
            .map(|e| e.ts);
        let end = c
            .meta
            .closed
            .map(|(t, _)| t)
            .into_iter()
            .chain(last_event)
            .max()
            .unwrap_or(c.meta.opened_at);
        let duration = end.duration_since(c.meta.opened_at).unwrap_or_default();
        let mut ops: BTreeMap<String, (Operation, usize)> = BTreeMap::new();
        for t in store
            .transactions()
            .iter()
            .filter(|t| t.connection == c.meta.id)
        {
            ops.entry(t.op.name()).or_insert((t.op, 0)).1 += 1;
        }
        let total = (c.meta.bytes[0] + c.meta.bytes[1]) as f64;
        associations.push(AssociationStats {
            id: c.meta.id,
            duration,
            requests: c.stats.requests,
            failed: c.stats.failed,
            warnings: c.stats.warnings,
            ops: ops.into_values().collect(),
            bytes: c.meta.bytes,
            throughput: (duration > Duration::ZERO).then(|| total / duration.as_secs_f64()),
        });
    }

    struct Acc {
        op: Operation,
        requests: usize,
        answered: usize,
        failed: usize,
        warnings: usize,
        request_bytes: u64,
        response_bytes: u64,
        rtts: Vec<Duration>,
    }
    let mut per_op: BTreeMap<String, Acc> = BTreeMap::new();
    for t in store.transactions() {
        let acc = per_op.entry(t.op.name()).or_insert(Acc {
            op: t.op,
            requests: 0,
            answered: 0,
            failed: 0,
            warnings: 0,
            request_bytes: 0,
            response_bytes: 0,
            rtts: Vec::new(),
        });
        acc.requests += 1;
        acc.request_bytes += store.event(t.request).map_or(0, |e| payload_bytes(&e.kind));
        acc.response_bytes += t
            .responses
            .iter()
            .filter_map(|id| store.event(*id))
            .map(|e| payload_bytes(&e.kind))
            .sum::<u64>();
        if t.final_status.is_some() {
            acc.answered += 1;
            match t.final_category {
                Some(StatusCategory::Failure) => acc.failed += 1,
                Some(StatusCategory::Warning) => acc.warnings += 1,
                _ => {}
            }
        }
        acc.rtts.extend(t.rtt);
    }
    let ops = per_op
        .into_values()
        .map(|mut a| {
            a.rtts.sort_unstable();
            OpStats {
                op: a.op,
                requests: a.requests,
                answered: a.answered,
                failed: a.failed,
                warnings: a.warnings,
                request_bytes: a.request_bytes,
                response_bytes: a.response_bytes,
                rtt_min: a.rtts.first().copied(),
                rtt_median: median(&a.rtts),
                rtt_max: a.rtts.last().copied(),
            }
        })
        .collect();

    let mut counts: BTreeMap<(String, u16), StatusCount> = BTreeMap::new();
    for ev in store.events() {
        let (op, code, info) = match &ev.kind {
            EventKind::Dimse(m) if m.op.is_response() => {
                let Some(code) = m.status.filter(|c| !matches!(c, 0xFF00 | 0xFF01)) else {
                    continue;
                };
                (
                    Operation::Dimse(m.op.request()),
                    code,
                    describe_status(m.op, code),
                )
            }
            EventKind::HttpResponse(r) if !r.is_interim() => (
                Operation::Http(r.service),
                r.status,
                describe_http_response(r),
            ),
            _ => continue,
        };
        counts
            .entry((op.name(), code))
            .or_insert(StatusCount {
                op,
                code,
                info,
                count: 0,
            })
            .count += 1;
    }
    let mut statuses: Vec<StatusCount> = counts.into_values().collect();
    statuses.sort_by(|a, b| b.count.cmp(&a.count).then(a.code.cmp(&b.code)));

    TraceStatistics {
        associations,
        ops,
        statuses,
    }
}

/// Dataset or body bytes an event carries.
fn payload_bytes(kind: &EventKind) -> u64 {
    match kind {
        EventKind::Dimse(m) => m.dataset.as_ref().map_or(0, |d| d.len),
        EventKind::HttpRequest(r) => r.body.len,
        EventKind::HttpResponse(r) => r.body.len,
        _ => 0,
    }
}

/// The middle value; the mean of the two middle values for an even count.
fn median(sorted: &[Duration]) -> Option<Duration> {
    let n = sorted.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(sorted[n / 2]),
        _ => Some((sorted[n / 2 - 1] + sorted[n / 2]) / 2),
    }
}

/// Seconds between two instants, for report columns (0 when reversed).
pub(crate) fn secs_between(from: SystemTime, to: SystemTime) -> f64 {
    to.duration_since(from).unwrap_or_default().as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn medians() {
        let ms = Duration::from_millis;
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[ms(5)]), Some(ms(5)));
        assert_eq!(median(&[ms(1), ms(3), ms(10)]), Some(ms(3)));
        assert_eq!(median(&[ms(2), ms(4)]), Some(ms(3)));
    }
}
