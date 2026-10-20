//! Packet sources: where raw link-layer frames come from — capture files
//! ([`PcapFileSource`]) and live interfaces ([`live::LiveSource`]).

pub mod live;

use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pcap_file::PcapError;
use pcap_file::pcap::PcapReader;
use pcap_file::pcapng::blocks::interface_description::InterfaceDescriptionOption;
use pcap_file::pcapng::{Block, PcapNgReader};

/// A link-layer header type. Capture files store `LINKTYPE_*` values, libpcap
/// reports `DLT_*` values; they agree except for raw IP (see [`Linktype::is_raw_ip`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Linktype(pub u32);

impl Linktype {
    /// BSD loopback: 4-byte address family in host byte order, then IP.
    pub const NULL: Linktype = Linktype(0);
    pub const ETHERNET: Linktype = Linktype(1);
    /// `LINKTYPE_RAW` as stored in files.
    pub const RAW: Linktype = Linktype(101);
    /// OpenBSD loopback: 4-byte address family in network byte order.
    pub const LOOP: Linktype = Linktype(108);
    pub const LINUX_SLL: Linktype = Linktype(113);
    pub const IPV4: Linktype = Linktype(228);
    pub const IPV6: Linktype = Linktype(229);
    pub const LINUX_SLL2: Linktype = Linktype(276);

    /// `DLT_RAW` is 12 (14 on OpenBSD) in libpcap, `LINKTYPE_RAW` 101 in files.
    pub fn is_raw_ip(self) -> bool {
        matches!(self.0, 12 | 14 | 101 | 228 | 229)
    }
}

#[derive(Debug, Clone)]
pub struct RawPacket {
    pub ts: SystemTime,
    pub linktype: Linktype,
    /// The captured bytes (possibly shorter than `orig_len` with a snaplen).
    pub data: Vec<u8>,
    pub orig_len: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("not a pcap or pcapng capture file")]
    NotACapture,
    #[error("malformed capture file: {0}")]
    Format(String),
    #[error("live capture failed: {0}")]
    Live(String),
}

pub enum Next {
    Packet(RawPacket),
    /// Nothing arrived within the source's poll interval (live capture).
    Idle,
    /// End of file, or the capture stopped.
    End,
}

pub trait PacketSource: Send {
    fn next(&mut self) -> Result<Next, SourceError>;

    /// Packets lost before they reached the pipeline (live capture).
    fn dropped(&self) -> u64 {
        0
    }

    /// Bytes of raw packets written to disk ([`RecordingSource`]).
    fn recorded_bytes(&self) -> u64 {
        0
    }
}

/// How often a [`RecordingSource`] flushes its file, so an export taken
/// during a running capture sees recent packets.
const RECORD_FLUSH_EVERY: Duration = Duration::from_secs(1);

/// Passes packets through from another source and writes each one to a
/// pcapng file, so a live capture can be exported later (plan-65 §8). A
/// write failure stops the recording, never the capture.
pub struct RecordingSource {
    inner: Box<dyn PacketSource>,
    sink: Option<crate::pcapng::PcapNgSink<std::io::BufWriter<File>>>,
    written: u64,
    last_flush: std::time::Instant,
}

impl RecordingSource {
    /// Records to `path`. If the file cannot be created, packets still pass
    /// through and nothing is recorded (logged).
    pub fn new(inner: Box<dyn PacketSource>, path: &Path) -> Self {
        let sink = File::create(path)
            .and_then(|f| crate::pcapng::PcapNgSink::new(std::io::BufWriter::new(f)))
            .map_err(|e| {
                log::warn!(
                    "trace: not recording raw packets to {}: {e}",
                    path.display()
                )
            })
            .ok();
        Self {
            inner,
            sink,
            written: 0,
            last_flush: std::time::Instant::now(),
        }
    }

    fn flush(&mut self) {
        self.last_flush = std::time::Instant::now();
        if let Some(sink) = &mut self.sink
            && let Err(e) = sink.flush()
        {
            log::warn!("trace: raw packet recording stopped: {e}");
            self.sink = None;
        }
    }
}

impl PacketSource for RecordingSource {
    fn next(&mut self) -> Result<Next, SourceError> {
        let next = self.inner.next()?;
        match &next {
            Next::Packet(p) => {
                if let Some(sink) = &mut self.sink {
                    match sink.write(p) {
                        Ok(n) => self.written += n,
                        Err(e) => {
                            log::warn!("trace: raw packet recording stopped: {e}");
                            self.sink = None;
                        }
                    }
                }
                if self.last_flush.elapsed() >= RECORD_FLUSH_EVERY {
                    self.flush();
                }
            }
            Next::Idle | Next::End => self.flush(),
        }
        Ok(next)
    }

    fn dropped(&self) -> u64 {
        self.inner.dropped()
    }

    fn recorded_bytes(&self) -> u64 {
        self.written
    }
}

impl Drop for RecordingSource {
    fn drop(&mut self) {
        self.flush();
    }
}

/// pcap (micro- and nanosecond, both byte orders) and pcapng magic numbers.
pub fn is_capture_magic(head: &[u8]) -> bool {
    matches!(
        head.get(..4),
        Some(
            [0xA1, 0xB2, 0xC3, 0xD4]
                | [0xD4, 0xC3, 0xB2, 0xA1]
                | [0xA1, 0xB2, 0x3C, 0x4D]
                | [0x4D, 0x3C, 0xB2, 0xA1]
                | [0x0A, 0x0D, 0x0D, 0x0A]
        )
    )
}

/// Whether the file at `path` starts with a capture-file magic number.
pub fn is_capture_file(path: &Path) -> bool {
    let mut head = [0u8; 4];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && is_capture_magic(&head)
}

type BoxRead = Box<dyn Read + Send>;

/// Per-interface facts of a pcapng section.
struct NgInterface {
    linktype: Linktype,
    /// `if_tsresol`: bit 7 clear = 10^-n s, set = 2^-n s. Default 6 (µs).
    tsresol: u8,
    /// `if_tsoffset`, seconds.
    tsoffset: u64,
}

enum Reader {
    Pcap(PcapReader<BoxRead>),
    PcapNg(PcapNgReader<BoxRead>, Vec<NgInterface>),
}

/// Reads `.pcap` and `.pcapng` files (pure Rust, no libpcap). pcapng files
/// may mix interfaces with different link types.
pub struct PcapFileSource {
    reader: Reader,
    /// Timestamp of the previous packet, for Simple Packet Blocks (which have none).
    last_ts: SystemTime,
}

impl PcapFileSource {
    pub fn open(path: &Path) -> Result<Self, SourceError> {
        Self::from_reader(BufReader::with_capacity(1 << 20, File::open(path)?))
    }

    pub fn from_reader(mut reader: impl Read + Send + 'static) -> Result<Self, SourceError> {
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        if !is_capture_magic(&magic) {
            return Err(SourceError::NotACapture);
        }
        let reader: BoxRead = Box::new(Cursor::new(magic).chain(reader));
        let reader = if magic == [0x0A, 0x0D, 0x0D, 0x0A] {
            Reader::PcapNg(PcapNgReader::new(reader).map_err(format_err)?, Vec::new())
        } else {
            Reader::Pcap(PcapReader::new(reader).map_err(format_err)?)
        };
        Ok(Self {
            reader,
            last_ts: UNIX_EPOCH,
        })
    }
}

fn format_err(e: PcapError) -> SourceError {
    match e {
        PcapError::IoError(e) => SourceError::Io(e),
        other => SourceError::Format(other.to_string()),
    }
}

/// A capture cut off mid-packet (tcpdump killed, disk full) is common; the
/// packets before the cut are still worth decoding.
fn is_truncation(e: &PcapError) -> bool {
    match e {
        PcapError::IncompleteBuffer => true,
        PcapError::IoError(io) => io.kind() == std::io::ErrorKind::UnexpectedEof,
        _ => false,
    }
}

/// `raw` units of 10^-n or 2^-n seconds → duration.
fn scale_ts(raw: u64, tsresol: u8) -> Duration {
    let n = u32::from(tsresol & 0x7F);
    let nanos: u128 = if tsresol & 0x80 == 0 {
        if n <= 9 {
            u128::from(raw) * 10u128.pow(9 - n)
        } else {
            u128::from(raw) / 10u128.pow((n - 9).min(38))
        }
    } else {
        (u128::from(raw) * 1_000_000_000) >> n.min(127)
    };
    Duration::new(
        (nanos / 1_000_000_000) as u64,
        (nanos % 1_000_000_000) as u32,
    )
}

impl PacketSource for PcapFileSource {
    fn next(&mut self) -> Result<Next, SourceError> {
        Ok(match self.next_packet()? {
            Some(p) => Next::Packet(p),
            None => Next::End,
        })
    }
}

impl PcapFileSource {
    /// `Ok(None)` at the end of the file.
    pub fn next_packet(&mut self) -> Result<Option<RawPacket>, SourceError> {
        match &mut self.reader {
            Reader::Pcap(r) => {
                let linktype = Linktype(r.header().datalink.into());
                match r.next_packet() {
                    None => Ok(None),
                    Some(Err(e)) if is_truncation(&e) => {
                        log::warn!("trace: capture file ends mid-packet; stopping there");
                        Ok(None)
                    }
                    Some(Err(e)) => Err(format_err(e)),
                    Some(Ok(p)) => {
                        let ts = UNIX_EPOCH + p.timestamp;
                        self.last_ts = ts;
                        Ok(Some(RawPacket {
                            ts,
                            linktype,
                            data: p.data.into_owned(),
                            orig_len: p.orig_len,
                        }))
                    }
                }
            }
            Reader::PcapNg(r, interfaces) => loop {
                let block = match r.next_block() {
                    None => return Ok(None),
                    Some(Err(e)) if is_truncation(&e) => {
                        log::warn!("trace: capture file ends mid-block; stopping there");
                        return Ok(None);
                    }
                    Some(Err(e)) => return Err(format_err(e)),
                    Some(Ok(b)) => b,
                };
                let (interface_id, raw_ts, orig_len, data) = match block {
                    Block::SectionHeader(_) => {
                        interfaces.clear();
                        continue;
                    }
                    Block::InterfaceDescription(idb) => {
                        let mut iface = NgInterface {
                            linktype: Linktype(idb.linktype.into()),
                            tsresol: 6,
                            tsoffset: 0,
                        };
                        for opt in &idb.options {
                            match opt {
                                InterfaceDescriptionOption::IfTsResol(v) => iface.tsresol = *v,
                                InterfaceDescriptionOption::IfTsOffset(v) => iface.tsoffset = *v,
                                _ => {}
                            }
                        }
                        interfaces.push(iface);
                        continue;
                    }
                    // pcap-file reads the 64-bit timestamp as nanoseconds
                    // whatever `if_tsresol` says; recover the raw units.
                    Block::EnhancedPacket(p) => (
                        p.interface_id,
                        Some(p.timestamp.as_nanos() as u64),
                        p.original_len,
                        p.data.into_owned(),
                    ),
                    Block::Packet(p) => (
                        u32::from(p.interface_id),
                        Some(p.timestamp),
                        p.original_len,
                        p.data.into_owned(),
                    ),
                    Block::SimplePacket(p) => (0, None, p.original_len, p.data.into_owned()),
                    _ => continue,
                };
                let Some(iface) = interfaces.get(interface_id as usize) else {
                    log::debug!("trace: packet for undeclared interface {interface_id}; skipped");
                    continue;
                };
                let ts = match raw_ts {
                    Some(raw) => {
                        UNIX_EPOCH
                            + Duration::from_secs(iface.tsoffset)
                            + scale_ts(raw, iface.tsresol)
                    }
                    None => self.last_ts,
                };
                self.last_ts = ts;
                return Ok(Some(RawPacket {
                    ts,
                    linktype: iface.linktype,
                    data,
                    orig_len,
                }));
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_resolution_scaling() {
        assert_eq!(scale_ts(1_500_000, 6), Duration::from_millis(1500));
        assert_eq!(scale_ts(1_500_000_000, 9), Duration::from_millis(1500));
        assert_eq!(scale_ts(15, 1), Duration::from_millis(1500));
        // 2^-10 s units
        assert_eq!(scale_ts(1024, 0x8A), Duration::from_secs(1));
    }

    #[test]
    fn magic_numbers() {
        assert!(is_capture_magic(&[0xD4, 0xC3, 0xB2, 0xA1, 2, 0]));
        assert!(is_capture_magic(&[0x0A, 0x0D, 0x0D, 0x0A]));
        assert!(!is_capture_magic(b"DICM"));
        assert!(!is_capture_magic(&[0xD4]));
    }
}
