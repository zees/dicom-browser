//! Writing captured packets as pcapng: the raw-packet recording of a live
//! capture and the packet export (plan-65 §8).

use std::borrow::Cow;
use std::io::Write;

use pcap_file::DataLink;
use pcap_file::pcapng::PcapNgWriter;
use pcap_file::pcapng::blocks::enhanced_packet::EnhancedPacketBlock;
use pcap_file::pcapng::blocks::interface_description::{
    InterfaceDescriptionBlock, InterfaceDescriptionOption,
};

use crate::source::{Linktype, RawPacket};

/// Snap length declared for every interface we write.
const SNAPLEN: u32 = 262_144;

/// A pcapng writer that declares one interface per link type as packets
/// with a new one arrive. Timestamps are written in nanoseconds
/// (`if_tsresol` 9), which is what `pcap-file` writes regardless.
pub struct PcapNgSink<W: Write> {
    writer: PcapNgWriter<W>,
    interfaces: Vec<Linktype>,
}

impl<W: Write> PcapNgSink<W> {
    pub fn new(w: W) -> std::io::Result<Self> {
        Ok(Self {
            writer: PcapNgWriter::new(w).map_err(io_err)?,
            interfaces: Vec::new(),
        })
    }

    /// Writes one packet; returns the bytes written.
    pub fn write(&mut self, p: &RawPacket) -> std::io::Result<u64> {
        let mut written = 0;
        let interface_id = match self.interfaces.iter().position(|l| *l == p.linktype) {
            Some(i) => i,
            None => {
                let mut idb = InterfaceDescriptionBlock::new(DataLink::from(p.linktype.0), SNAPLEN);
                idb.options.push(InterfaceDescriptionOption::IfTsResol(9));
                written += self.writer.write_pcapng_block(idb).map_err(io_err)?;
                self.interfaces.push(p.linktype);
                self.interfaces.len() - 1
            }
        };
        let timestamp =
            p.ts.duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
        written += self
            .writer
            .write_pcapng_block(EnhancedPacketBlock {
                interface_id: interface_id as u32,
                timestamp,
                original_len: p.orig_len,
                data: Cow::Borrowed(&p.data),
                options: Vec::new(),
            })
            .map_err(io_err)?;
        Ok(written as u64)
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        self.writer.get_mut().flush()
    }

    pub fn into_inner(self) -> W {
        self.writer.into_inner()
    }
}

fn io_err(e: pcap_file::PcapError) -> std::io::Error {
    match e {
        pcap_file::PcapError::IoError(e) => e,
        other => std::io::Error::other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::source::PcapFileSource;

    #[test]
    fn round_trip_keeps_link_types_and_nanoseconds() {
        let mut sink = PcapNgSink::new(Vec::new()).unwrap();
        let ts = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        for (lt, data) in [
            (Linktype::ETHERNET, vec![1u8; 20]),
            (Linktype::RAW, vec![2u8; 30]),
            (Linktype::ETHERNET, vec![3u8; 40]),
        ] {
            sink.write(&RawPacket {
                ts,
                linktype: lt,
                orig_len: data.len() as u32 + 5,
                data,
            })
            .unwrap();
        }
        let mut src = PcapFileSource::from_reader(Cursor::new(sink.into_inner())).unwrap();
        let mut got = Vec::new();
        while let Some(p) = src.next_packet().unwrap() {
            got.push(p);
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].linktype, Linktype::RAW);
        assert_eq!(got[2].linktype, Linktype::ETHERNET);
        assert_eq!(got[2].data, vec![3u8; 40]);
        assert_eq!(got[0].orig_len, 25);
        assert_eq!(got[0].ts, ts);
    }
}
