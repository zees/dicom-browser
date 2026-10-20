//! Link-layer slicing and TCP stream reassembly.
//!
//! Ported from `dicom-trace`'s `tcp_reassembly.rs` with the plan-65 §4.2 fixes:
//! each direction starts at its first seen segment (D3), capture gaps are
//! skipped instead of stalling forever (D1/D2), and streams end on FIN+FIN,
//! RST, idle timeout or 4-tuple reuse (D4).
//!
//! A hole in a direction is either data still in flight (the network lost
//! it and the sender will retransmit) or data the capture missed. The
//! receiver's ACKs tell them apart: once they pass the hole's start, the
//! bytes arrived without the capture seeing them, and the gap is skipped
//! after a short wait. A hole the receiver has not acknowledged waits for its
//! retransmission, which can take seconds under loss. Without visible ACKs
//! (a one-directional capture) the short wait applies.
//!
//! Sequence numbers are mapped to 64-bit stream offsets relative to the next
//! expected byte, so wraparound never misorders the out-of-order buffer.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, SystemTime};

use etherparse::{NetSlice, SlicedPacket, TransportSlice};

use crate::model::CloseReason;
use crate::source::{Linktype, RawPacket};

#[derive(Debug, Clone)]
pub struct ReassemblyConfig {
    /// Skip a gap the receiver acknowledged (or one in a capture without
    /// ACKs) once this many bytes wait behind it.
    pub gap_skip_bytes: usize,
    /// … or once its oldest waiting segment is this old (packet time).
    pub gap_skip_after: Duration,
    /// Skip a gap the receiver has not acknowledged (a retransmission is
    /// due) once this many bytes wait behind it: a memory bound.
    pub retransmit_max_bytes: usize,
    /// … or once it has waited this long for the retransmission.
    pub retransmit_wait: Duration,
    /// Evict a stream after this long without packets (packet time).
    pub idle_timeout: Duration,
    /// How long a closed stream's 4-tuple swallows stray late segments.
    pub closed_linger: Duration,
}

impl Default for ReassemblyConfig {
    fn default() -> Self {
        Self {
            gap_skip_bytes: 1 << 20,
            gap_skip_after: Duration::from_secs(2),
            retransmit_max_bytes: 32 << 20,
            retransmit_wait: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(300),
            closed_linger: Duration::from_secs(60),
        }
    }
}

/// Reassembler-internal stream number (every TCP stream gets one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Opened {
        stream: StreamId,
        ts: SystemTime,
        /// The two endpoints, in canonical (sorted) order.
        endpoints: [SocketAddr; 2],
        /// Known from a SYN (or SYN-ACK) only.
        client: Option<SocketAddr>,
        joined_mid_stream: bool,
    },
    Data {
        stream: StreamId,
        ts: SystemTime,
        from: SocketAddr,
        data: Vec<u8>,
    },
    Gap {
        stream: StreamId,
        ts: SystemTime,
        from: SocketAddr,
        bytes_missing: u64,
    },
    Closed {
        stream: StreamId,
        ts: SystemTime,
        reason: CloseReason,
    },
}

/// The TCP facts of one packet.
#[derive(Debug, Clone)]
pub struct TcpPacket<'a> {
    pub src: SocketAddr,
    pub dst: SocketAddr,
    pub seq: u32,
    pub syn: bool,
    pub ack: bool,
    /// The acknowledgment number, when the ACK flag is set.
    pub ack_no: Option<u32>,
    pub fin: bool,
    pub rst: bool,
    pub payload: &'a [u8],
}

/// Slices a frame by its link type down to TCP. `None` for anything else.
pub fn slice_tcp(packet: &RawPacket) -> Option<TcpPacket<'_>> {
    let data = packet.data.as_slice();
    let sliced = match packet.linktype {
        Linktype::ETHERNET => SlicedPacket::from_ethernet(data).ok(),
        Linktype::NULL | Linktype::LOOP => {
            data.get(4..).and_then(|d| SlicedPacket::from_ip(d).ok())
        }
        Linktype::LINUX_SLL => SlicedPacket::from_linux_sll(data).ok(),
        // SLL2: protocol(2) reserved(2) ifindex(4) hatype(2) pkttype(1)
        // addrlen(1) addr(8), then the network layer.
        Linktype::LINUX_SLL2 => data.get(20..).and_then(|d| SlicedPacket::from_ip(d).ok()),
        lt if lt.is_raw_ip() => SlicedPacket::from_ip(data).ok(),
        lt => {
            log::debug!("trace: unknown link type {}, guessing", lt.0);
            SlicedPacket::from_ethernet(data)
                .or_else(|_| SlicedPacket::from_ip(data))
                .ok()
        }
    }?;
    let (src_ip, dst_ip) = match &sliced.net {
        Some(NetSlice::Ipv4(s)) => (
            IpAddr::V4(Ipv4Addr::from(s.header().source())),
            IpAddr::V4(Ipv4Addr::from(s.header().destination())),
        ),
        Some(NetSlice::Ipv6(s)) => (
            IpAddr::V6(Ipv6Addr::from(s.header().source())),
            IpAddr::V6(Ipv6Addr::from(s.header().destination())),
        ),
        _ => return None,
    };
    let Some(TransportSlice::Tcp(tcp)) = &sliced.transport else {
        return None;
    };
    Some(TcpPacket {
        src: SocketAddr::new(src_ip, tcp.source_port()),
        dst: SocketAddr::new(dst_ip, tcp.destination_port()),
        seq: tcp.sequence_number(),
        syn: tcp.syn(),
        ack: tcp.ack(),
        ack_no: tcp.ack().then(|| tcp.acknowledgment_number()),
        fin: tcp.fin(),
        rst: tcp.rst(),
        payload: tcp.payload(),
    })
}

/// Canonical 4-tuple: the smaller endpoint first, so both directions map to
/// the same key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StreamKey([SocketAddr; 2]);

impl StreamKey {
    fn new(a: SocketAddr, b: SocketAddr) -> Self {
        if a <= b { Self([a, b]) } else { Self([b, a]) }
    }

    fn side_of(&self, from: SocketAddr) -> usize {
        usize::from(self.0[0] != from)
    }
}

enum Chunk {
    Data(Vec<u8>),
    Gap(u64),
}

/// One direction of a stream.
#[derive(Default)]
struct Dir {
    initialized: bool,
    /// ISN of a seen SYN, to recognise SYN retransmissions.
    isn: Option<u32>,
    next_seq: u32,
    /// Stream offset of `next_seq`.
    next_off: u64,
    /// Out-of-order segments by stream offset.
    ooo: BTreeMap<u64, Vec<u8>>,
    ooo_bytes: usize,
    /// When the out-of-order buffer last became non-empty.
    ooo_since: Option<SystemTime>,
    /// Stream offset just past the FIN's data.
    fin_off: Option<u64>,
    /// The other side has sent ACKs.
    peer_acks: bool,
    /// Highest stream offset the other side acknowledged.
    acked_off: u64,
}

impl Dir {
    fn init(&mut self, seq: u32) {
        self.initialized = true;
        self.next_seq = seq;
        self.next_off = 0;
    }

    fn finished(&self) -> bool {
        self.fin_off.is_some_and(|f| self.next_off >= f)
    }

    /// Offset of `seq` relative to `next_seq` (valid within ±2 GiB).
    fn offset_of(&self, seq: u32) -> i64 {
        self.next_off as i64 + i64::from(seq.wrapping_sub(self.next_seq) as i32)
    }

    fn push(&mut self, seq: u32, data: &[u8], fin: bool, ts: SystemTime, out: &mut Vec<Chunk>) {
        if !self.initialized {
            self.init(seq);
        }
        let start = self.offset_of(seq);
        let end = start + data.len() as i64;
        if fin {
            self.fin_off = Some(end.max(self.next_off as i64) as u64);
        }
        if data.is_empty() || end <= self.next_off as i64 {
            return; // retransmission (or bare FIN)
        }
        let (start, data) = if start < self.next_off as i64 {
            let skip = (self.next_off as i64 - start) as usize;
            (self.next_off, &data[skip..])
        } else {
            (start as u64, data)
        };
        let replace = self
            .ooo
            .get(&start)
            .is_none_or(|old| old.len() < data.len());
        if replace {
            if let Some(old) = self.ooo.insert(start, data.to_vec()) {
                self.ooo_bytes -= old.len();
            }
            self.ooo_bytes += data.len();
        }
        self.drain(out);
        if !self.ooo.is_empty() && self.ooo_since.is_none() {
            self.ooo_since = Some(ts);
        }
    }

    /// An ACK of this direction's bytes, seen from the other side.
    fn on_peer_ack(&mut self, ack: u32) {
        self.peer_acks = true;
        if self.initialized {
            let off = self.offset_of(ack);
            if off > self.acked_off as i64 {
                self.acked_off = off as u64;
            }
        }
    }

    /// Moves every in-order buffered byte to `out`.
    fn drain(&mut self, out: &mut Vec<Chunk>) {
        let mut merged: Vec<u8> = Vec::new();
        while let Some(entry) = self.ooo.first_entry() {
            if *entry.key() > self.next_off {
                break;
            }
            let overlap = (self.next_off - *entry.key()) as usize;
            let chunk = entry.remove();
            self.ooo_bytes -= chunk.len();
            if overlap >= chunk.len() {
                continue;
            }
            let fresh = &chunk[overlap..];
            self.next_off += fresh.len() as u64;
            self.next_seq = self.next_seq.wrapping_add(fresh.len() as u32);
            if merged.is_empty() && overlap == 0 {
                merged = chunk;
            } else {
                merged.extend_from_slice(fresh);
            }
        }
        if !merged.is_empty() {
            out.push(Chunk::Data(merged));
        }
        if self.ooo.is_empty() {
            self.ooo_since = None;
        }
    }

    /// Skips gaps that waited long enough (all of them with `force`).
    fn skip_gaps(
        &mut self,
        now: SystemTime,
        cfg: &ReassemblyConfig,
        force: bool,
        out: &mut Vec<Chunk>,
    ) {
        loop {
            let Some((&first, _)) = self.ooo.first_key_value() else {
                return;
            };
            let waited = self
                .ooo_since
                .and_then(|since| now.duration_since(since).ok())
                .unwrap_or_default();
            let short = waited >= cfg.gap_skip_after || self.ooo_bytes > cfg.gap_skip_bytes;
            let target = if force {
                first
            } else if self.acked_off > self.next_off {
                // Delivered, but not captured: up to what the receiver
                // has; the rest of the hole may still be retransmitted.
                if !short {
                    return;
                }
                self.acked_off.min(first)
            } else if !self.peer_acks {
                if !short {
                    return;
                }
                first
            } else {
                // Not acknowledged yet: the sender will retransmit.
                if waited < cfg.retransmit_wait && self.ooo_bytes <= cfg.retransmit_max_bytes {
                    return;
                }
                first
            };
            let missing = target - self.next_off;
            self.next_seq = self.next_seq.wrapping_add(missing as u32);
            self.next_off = target;
            out.push(Chunk::Gap(missing));
            self.drain(out);
            if !force {
                if !self.ooo.is_empty() {
                    self.ooo_since = Some(now);
                }
                return;
            }
        }
    }
}

struct Stream {
    id: StreamId,
    dirs: [Dir; 2],
    last_ts: SystemTime,
    /// Set once the stream has ended; the entry lingers as a tombstone.
    closed_at: Option<SystemTime>,
}

pub struct TcpReassembler {
    cfg: ReassemblyConfig,
    streams: HashMap<StreamKey, Stream>,
    next_id: u64,
    last_sweep: Option<SystemTime>,
}

impl TcpReassembler {
    pub fn new(cfg: ReassemblyConfig) -> Self {
        Self {
            cfg,
            streams: HashMap::new(),
            next_id: 0,
            last_sweep: None,
        }
    }

    /// Feeds one TCP packet; appends what it completes to `out`.
    pub fn push(&mut self, ts: SystemTime, p: &TcpPacket<'_>, out: &mut Vec<StreamEvent>) {
        self.sweep_if_due(ts, out);
        let key = StreamKey::new(p.src, p.dst);
        let side = key.side_of(p.src);

        let open_new = match self.streams.get(&key) {
            None => p.syn || !p.payload.is_empty(),
            Some(s) if s.closed_at.is_some() => p.syn && !p.ack,
            Some(s) => {
                // A SYN that isn't a retransmission of the one we saw opens
                // a new connection on the same 4-tuple.
                let d = &s.dirs[side];
                p.syn && d.initialized && d.isn != Some(p.seq)
            }
        };
        if open_new {
            if self
                .streams
                .get(&key)
                .is_some_and(|s| s.closed_at.is_none())
            {
                self.close(key, ts, CloseReason::Reused, out);
            }
            let id = StreamId(self.next_id);
            self.next_id += 1;
            let client = match (p.syn, p.ack) {
                (true, false) => Some(p.src),
                (true, true) => Some(p.dst),
                _ => None,
            };
            out.push(StreamEvent::Opened {
                stream: id,
                ts,
                endpoints: key.0,
                client,
                joined_mid_stream: !p.syn,
            });
            self.streams.insert(
                key,
                Stream {
                    id,
                    dirs: Default::default(),
                    last_ts: ts,
                    closed_at: None,
                },
            );
        }
        let Some(stream) = self.streams.get_mut(&key) else {
            return;
        };
        if stream.closed_at.is_some() {
            return; // late segment of a finished connection
        }
        stream.last_ts = ts;

        if p.rst {
            self.close(key, ts, CloseReason::Rst, out);
            return;
        }

        let id = stream.id;
        // The ACK says what the sender had received before sending this
        // payload, so the other direction comes first.
        if let Some(ack) = p.ack_no {
            let other = &mut stream.dirs[1 - side];
            other.on_peer_ack(ack);
            let mut chunks = Vec::new();
            other.skip_gaps(ts, &self.cfg, false, &mut chunks);
            emit(id, ts, p.dst, chunks, out);
        }
        let dir = &mut stream.dirs[side];
        let mut seq = p.seq;
        if p.syn {
            if dir.isn == Some(p.seq) {
                return;
            }
            dir.isn = Some(p.seq);
            seq = p.seq.wrapping_add(1);
            dir.init(seq);
        }
        let mut chunks = Vec::new();
        dir.push(seq, p.payload, p.fin, ts, &mut chunks);
        dir.skip_gaps(ts, &self.cfg, false, &mut chunks);
        emit(id, ts, p.src, chunks, out);

        if stream.dirs.iter().all(Dir::finished) {
            self.close(key, ts, CloseReason::Fin, out);
        }
    }

    /// Ends every open stream (end of capture).
    pub fn finish(&mut self, out: &mut Vec<StreamEvent>) {
        let mut open: Vec<(StreamId, StreamKey, SystemTime)> = self
            .streams
            .iter()
            .filter(|(_, s)| s.closed_at.is_none())
            .map(|(k, s)| (s.id, *k, s.last_ts))
            .collect();
        open.sort_by_key(|(id, _, _)| *id);
        for (_, key, ts) in open {
            self.close(key, ts, CloseReason::EndOfCapture, out);
        }
    }

    /// Flushes a stream (skipping all gaps) and turns it into a tombstone.
    fn close(
        &mut self,
        key: StreamKey,
        ts: SystemTime,
        reason: CloseReason,
        out: &mut Vec<StreamEvent>,
    ) {
        let Some(stream) = self.streams.get_mut(&key) else {
            return;
        };
        for side in 0..2 {
            let mut chunks = Vec::new();
            stream.dirs[side].skip_gaps(ts, &self.cfg, true, &mut chunks);
            emit(stream.id, ts, key.0[side], chunks, out);
        }
        stream.closed_at = Some(ts);
        out.push(StreamEvent::Closed {
            stream: stream.id,
            ts,
            reason,
        });
    }

    /// At most once per second of packet time: time-based gap skipping, idle
    /// eviction, tombstone expiry.
    fn sweep_if_due(&mut self, now: SystemTime, out: &mut Vec<StreamEvent>) {
        let due = self.last_sweep.is_none_or(|t| {
            now.duration_since(t)
                .is_ok_and(|d| d >= Duration::from_secs(1))
        });
        if !due {
            return;
        }
        self.last_sweep = Some(now);
        let age = |t: SystemTime| now.duration_since(t).unwrap_or_default();

        let linger = self.cfg.closed_linger;
        self.streams
            .retain(|_, s| s.closed_at.is_none_or(|t| age(t) < linger));

        let mut keys: Vec<(StreamId, StreamKey)> = self
            .streams
            .iter()
            .filter(|(_, s)| s.closed_at.is_none())
            .map(|(k, s)| (s.id, *k))
            .collect();
        keys.sort_by_key(|(id, _)| *id);
        for (_, key) in keys {
            let stream = self.streams.get_mut(&key).expect("key collected above");
            if age(stream.last_ts) >= self.cfg.idle_timeout {
                let last = stream.last_ts;
                self.close(key, last, CloseReason::Idle, out);
                continue;
            }
            for side in 0..2 {
                let mut chunks = Vec::new();
                stream.dirs[side].skip_gaps(now, &self.cfg, false, &mut chunks);
                emit(stream.id, now, key.0[side], chunks, out);
            }
        }
    }
}

fn emit(
    stream: StreamId,
    ts: SystemTime,
    from: SocketAddr,
    chunks: Vec<Chunk>,
    out: &mut Vec<StreamEvent>,
) {
    for c in chunks {
        out.push(match c {
            Chunk::Data(data) => StreamEvent::Data {
                stream,
                ts,
                from,
                data,
            },
            Chunk::Gap(bytes_missing) => StreamEvent::Gap {
                stream,
                ts,
                from,
                bytes_missing,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    struct T {
        r: TcpReassembler,
        out: Vec<StreamEvent>,
        t: u64,
    }

    impl T {
        fn new() -> Self {
            Self {
                r: TcpReassembler::new(ReassemblyConfig::default()),
                out: Vec::new(),
                t: 0,
            }
        }

        fn pkt(&mut self, from: &str, to: &str, seq: u32, flags: &str, payload: &[u8]) {
            self.send(from, to, seq, flags, None, payload);
        }

        /// A bare ACK from `from` acknowledging `ack`.
        fn ack(&mut self, from: &str, to: &str, seq: u32, ack: u32) {
            self.send(from, to, seq, "A", Some(ack), b"");
        }

        fn send(
            &mut self,
            from: &str,
            to: &str,
            seq: u32,
            flags: &str,
            ack_no: Option<u32>,
            payload: &[u8],
        ) {
            self.t += 1;
            let p = TcpPacket {
                src: addr(from),
                dst: addr(to),
                seq,
                syn: flags.contains('S'),
                ack: flags.contains('A') || ack_no.is_some(),
                ack_no,
                fin: flags.contains('F'),
                rst: flags.contains('R'),
                payload,
            };
            let ts = UNIX_EPOCH + Duration::from_millis(self.t);
            self.r.push(ts, &p, &mut self.out);
        }

        /// Moves packet time forward.
        fn wait(&mut self, ms: u64) {
            self.t += ms;
        }

        fn gaps(&self) -> Vec<u64> {
            self.out
                .iter()
                .filter_map(|e| match e {
                    StreamEvent::Gap { bytes_missing, .. } => Some(*bytes_missing),
                    _ => None,
                })
                .collect()
        }

        fn data_from(&self, from: &str) -> Vec<u8> {
            let from = addr(from);
            self.out
                .iter()
                .filter_map(|e| match e {
                    StreamEvent::Data { from: f, data, .. } if *f == from => Some(data.clone()),
                    _ => None,
                })
                .flatten()
                .collect()
        }
    }

    const C: &str = "10.0.0.1:50000";
    const S: &str = "10.0.0.2:104";

    #[test]
    fn in_order_out_of_order_and_duplicates() {
        let mut t = T::new();
        t.pkt(C, S, 100, "S", b"");
        t.pkt(S, C, 900, "SA", b"");
        t.pkt(C, S, 101, "A", b"abc");
        t.pkt(C, S, 107, "A", b"ghi"); // ahead
        t.pkt(C, S, 104, "A", b"def");
        t.pkt(C, S, 101, "A", b"abcd"); // duplicate
        t.pkt(S, C, 901, "A", b"xyz");
        assert_eq!(t.data_from(C), b"abcdefghi");
        assert_eq!(t.data_from(S), b"xyz");
        assert!(
            matches!(t.out[0], StreamEvent::Opened { client: Some(c), joined_mid_stream: false, .. } if c == addr(C))
        );
    }

    #[test]
    fn sequence_wraparound() {
        let mut t = T::new();
        let isn = u32::MAX - 3;
        t.pkt(C, S, isn, "S", b"");
        t.pkt(C, S, isn.wrapping_add(5), "A", b"6789"); // crosses 0, arrives first
        t.pkt(C, S, isn.wrapping_add(1), "A", b"2345");
        assert_eq!(t.data_from(C), b"23456789");
    }

    #[test]
    fn mid_stream_join_initialises_each_direction() {
        let mut t = T::new();
        t.pkt(C, S, 5000, "A", b"req");
        t.pkt(S, C, 77_000, "A", b"rsp");
        t.pkt(C, S, 5003, "A", b"more");
        assert_eq!(t.data_from(C), b"reqmore");
        assert_eq!(t.data_from(S), b"rsp");
        assert!(matches!(
            t.out[0],
            StreamEvent::Opened {
                client: None,
                joined_mid_stream: true,
                ..
            }
        ));
    }

    #[test]
    fn gap_skipped_on_close() {
        let mut t = T::new();
        t.pkt(C, S, 0, "S", b"");
        t.pkt(C, S, 1, "A", b"ab");
        t.pkt(C, S, 13, "A", b"zz"); // 10 bytes lost
        t.pkt(C, S, 0, "R", b"");
        let gap = t.out.iter().find_map(|e| match e {
            StreamEvent::Gap { bytes_missing, .. } => Some(*bytes_missing),
            _ => None,
        });
        assert_eq!(gap, Some(10));
        assert_eq!(t.data_from(C), b"abzz");
        assert!(matches!(
            t.out.last(),
            Some(StreamEvent::Closed {
                reason: CloseReason::Rst,
                ..
            })
        ));
    }

    #[test]
    fn gap_skipped_by_byte_threshold() {
        let mut t = T::new();
        t.r.cfg.gap_skip_bytes = 4;
        t.pkt(C, S, 0, "S", b"");
        t.pkt(C, S, 11, "A", b"abc"); // 10 missing
        assert!(!t.out.iter().any(|e| matches!(e, StreamEvent::Gap { .. })));
        t.pkt(C, S, 14, "A", b"de");
        assert!(t.out.iter().any(|e| matches!(
            e,
            StreamEvent::Gap {
                bytes_missing: 10,
                ..
            }
        )));
        assert_eq!(t.data_from(C), b"abcde");
    }

    #[test]
    fn unacknowledged_hole_waits_for_a_slow_retransmission() {
        // The network lost "def"; the receiver keeps acknowledging only up
        // to the hole, and the retransmission comes 5 s later (RTO backoff).
        let mut t = T::new();
        t.pkt(C, S, 100, "S", b"");
        t.pkt(S, C, 900, "SA", b"");
        t.pkt(C, S, 101, "A", b"abc");
        t.pkt(C, S, 107, "A", b"ghi");
        t.ack(S, C, 901, 104); // duplicate ACK: still missing 104
        for _ in 0..5 {
            t.wait(1_000);
            t.pkt(C, S, 110, "A", b""); // packets keep the sweep going
            t.ack(S, C, 901, 104);
        }
        assert!(t.gaps().is_empty());
        t.pkt(C, S, 104, "A", b"def");
        assert_eq!(t.data_from(C), b"abcdefghi");
        assert!(t.gaps().is_empty());
    }

    #[test]
    fn acknowledged_hole_is_capture_loss() {
        // The receiver acknowledges past the hole: the bytes arrived, the
        // capture missed them.
        let mut t = T::new();
        t.pkt(C, S, 100, "S", b"");
        t.pkt(S, C, 900, "SA", b"");
        t.pkt(C, S, 101, "A", b"abc");
        t.pkt(C, S, 107, "A", b"ghi");
        t.ack(S, C, 901, 110);
        assert!(t.gaps().is_empty(), "not before the short wait");
        t.wait(2_100);
        t.pkt(C, S, 110, "A", b"jk");
        assert_eq!(t.gaps(), [3]);
        assert_eq!(t.data_from(C), b"abcghijk");
    }

    #[test]
    fn partly_acknowledged_hole_skips_only_what_was_delivered() {
        let mut t = T::new();
        t.pkt(C, S, 100, "S", b"");
        t.pkt(S, C, 900, "SA", b"");
        t.pkt(C, S, 101, "A", b"ab");
        t.pkt(C, S, 109, "A", b"ij"); // 103..109 missing
        t.ack(S, C, 901, 105); // 103, 104 delivered unseen
        t.wait(2_100);
        t.pkt(C, S, 111, "A", b"");
        assert_eq!(t.gaps(), [2]);
        // The unacknowledged rest is retransmitted and fills in.
        t.pkt(C, S, 105, "A", b"efgh");
        assert_eq!(t.data_from(C), b"abefghij");
    }

    #[test]
    fn unacknowledged_hole_gives_up_eventually() {
        let mut t = T::new();
        t.pkt(C, S, 100, "S", b"");
        t.pkt(S, C, 900, "SA", b"");
        t.pkt(C, S, 104, "A", b"def");
        t.ack(S, C, 901, 101);
        t.wait(61_000);
        t.ack(S, C, 901, 101);
        assert_eq!(t.gaps(), [3]);
    }

    #[test]
    fn fin_closes_and_port_reuse_opens_new_stream() {
        let mut t = T::new();
        t.pkt(C, S, 0, "S", b"");
        t.pkt(S, C, 0, "SA", b"");
        t.pkt(C, S, 1, "AF", b"x");
        t.pkt(S, C, 1, "AF", b"");
        assert!(matches!(
            t.out.last(),
            Some(StreamEvent::Closed {
                reason: CloseReason::Fin,
                ..
            })
        ));
        t.pkt(C, S, 3, "A", b""); // late ACK: swallowed by the tombstone
        t.pkt(C, S, 1000, "S", b"");
        let opened: Vec<_> = t
            .out
            .iter()
            .filter_map(|e| match e {
                StreamEvent::Opened { stream, .. } => Some(*stream),
                _ => None,
            })
            .collect();
        assert_eq!(opened, vec![StreamId(0), StreamId(1)]);
    }
}
