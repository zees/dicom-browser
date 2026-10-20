//! Synthetic captures: DICOM PDUs → TCP segments → Ethernet/IPv4 frames →
//! in-memory pcap/pcapng, decoded through `PcapFileSource` like a real file.

#![allow(dead_code)]

use std::borrow::Cow;
use std::io::Cursor;
use std::time::Duration;

use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_encoding::TransferSyntaxIndex as _;
use dicom_object::InMemDicomObject;
use dicom_trace::{Budget, PcapFileSource, TraceConfig, TraceStore, decode_all};
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use dicom_ul::pdu::{
    AssociationAC, AssociationRQ, PDataValue, PDataValueType, Pdu, PresentationContextProposed,
    PresentationContextResult, PresentationContextResultReason, UserVariableItem, write_pdu,
};
use etherparse::PacketBuilder;
use pcap_file::DataLink;
use pcap_file::pcap::{PcapHeader, PcapPacket, PcapWriter};
use pcap_file::pcapng::PcapNgWriter;
use pcap_file::pcapng::blocks::enhanced_packet::EnhancedPacketBlock;
use pcap_file::pcapng::blocks::interface_description::{
    InterfaceDescriptionBlock, InterfaceDescriptionOption,
};

pub const IMPLICIT: &str = "1.2.840.10008.1.2";
pub const EXPLICIT: &str = "1.2.840.10008.1.2.1";
pub const VERIFICATION: &str = "1.2.840.10008.1.1";
pub const CT_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.2";
pub const STUDY_ROOT_FIND: &str = "1.2.840.10008.5.1.4.1.2.2.1";
pub const STUDY_ROOT_MOVE: &str = "1.2.840.10008.5.1.4.1.2.2.2";
pub const STORAGE_COMMITMENT: &str = "1.2.840.10008.1.20.1";
pub const STORAGE_COMMITMENT_INSTANCE: &str = "1.2.840.10008.1.20.1.1";

#[derive(Clone, Copy)]
pub enum Link {
    Ethernet,
    Null,
    RawIp,
    Sll2,
}

pub struct Capture {
    pub frames: Vec<(Duration, Vec<u8>)>,
    pub t: Duration,
    pub link: Link,
}

impl Capture {
    pub fn new() -> Self {
        Self {
            frames: Vec::new(),
            t: Duration::from_secs(1_700_000_000),
            link: Link::Ethernet,
        }
    }

    pub fn advance(&mut self, ms: u64) {
        self.t += Duration::from_millis(ms);
    }

    pub fn linktype(&self) -> u32 {
        match self.link {
            Link::Ethernet => 1,
            Link::Null => 0,
            Link::RawIp => 101,
            Link::Sll2 => 276,
        }
    }

    /// pcapng; `nanos` = declare `if_tsresol` 9, else the default µs.
    pub fn pcapng(&self, nanos: bool) -> Vec<u8> {
        let mut w = PcapNgWriter::new(Vec::new()).unwrap();
        let mut idb = InterfaceDescriptionBlock::new(DataLink::from(self.linktype()), 262_144);
        if nanos {
            idb.options.push(InterfaceDescriptionOption::IfTsResol(9));
        }
        w.write_pcapng_block(idb).unwrap();
        for (t, data) in &self.frames {
            // pcap-file writes the timestamp field as nanoseconds; store the
            // raw unit count the declared resolution expects.
            let raw = if nanos {
                *t
            } else {
                Duration::from_nanos(t.as_micros() as u64)
            };
            w.write_pcapng_block(EnhancedPacketBlock {
                interface_id: 0,
                timestamp: raw,
                original_len: data.len() as u32,
                data: Cow::Borrowed(data),
                options: Vec::new(),
            })
            .unwrap();
        }
        w.into_inner()
    }

    pub fn pcap(&self) -> Vec<u8> {
        let header = PcapHeader {
            datalink: DataLink::from(self.linktype()),
            snaplen: 262_144,
            ..Default::default()
        };
        let mut w = PcapWriter::with_header(Vec::new(), header).unwrap();
        for (t, data) in &self.frames {
            w.write_packet(&PcapPacket::new(*t, data.len() as u32, data))
                .unwrap();
        }
        w.into_writer()
    }

    pub fn decode_with(&self, cfg: TraceConfig) -> TraceStore {
        let mut src = PcapFileSource::from_reader(Cursor::new(self.pcapng(false))).unwrap();
        let batch = decode_all(&mut src, cfg).unwrap();
        let mut store = TraceStore::new(Budget::default());
        store.ingest(batch);
        store
    }

    pub fn decode(&self) -> TraceStore {
        self.decode_with(TraceConfig::default())
    }

    /// `ack` is the acknowledgment number sent with the 'A' flag.
    fn frame(
        &self,
        src: ([u8; 4], u16),
        dst: ([u8; 4], u16),
        seq: u32,
        ack: u32,
        flags: &str,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let ip = |out: &mut Vec<u8>| {
            let mut b = PacketBuilder::ipv4(src.0, dst.0, 64).tcp(src.1, dst.1, seq, 65_535);
            if flags.contains('S') {
                b = b.syn();
            }
            if flags.contains('A') {
                b = b.ack(ack);
            }
            if flags.contains('F') {
                b = b.fin();
            }
            if flags.contains('R') {
                b = b.rst();
            }
            b.write(out, payload).unwrap();
        };
        match self.link {
            Link::Ethernet => {
                out.extend_from_slice(&[2, 0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 1, 0x08, 0x00]);
                ip(&mut out);
            }
            Link::Null => {
                out.extend_from_slice(&2u32.to_le_bytes());
                ip(&mut out);
            }
            Link::RawIp => ip(&mut out),
            Link::Sll2 => {
                let mut hdr = [0u8; 20];
                hdr[0..2].copy_from_slice(&0x0800u16.to_be_bytes());
                out.extend_from_slice(&hdr);
                ip(&mut out);
            }
        }
        out
    }

    pub fn push_frame(&mut self, frame: Vec<u8>) {
        self.advance(1);
        self.frames.push((self.t, frame));
    }
}

/// One TCP connection; `seq` fields are the next sequence numbers to send.
pub struct Conn {
    pub client: ([u8; 4], u16),
    pub server: ([u8; 4], u16),
    pub cseq: u32,
    pub sseq: u32,
    pub mss: usize,
}

impl Conn {
    pub fn new(client_port: u16, server_port: u16) -> Self {
        Self {
            client: ([10, 0, 0, 1], client_port),
            server: ([10, 0, 0, 2], server_port),
            cseq: 1000,
            sseq: 50_000,
            mss: 1460,
        }
    }

    fn ends(&self, from_client: bool) -> (([u8; 4], u16), ([u8; 4], u16)) {
        if from_client {
            (self.client, self.server)
        } else {
            (self.server, self.client)
        }
    }

    pub fn handshake(&mut self, cap: &mut Capture) {
        let f = cap.frame(self.client, self.server, self.cseq, 0, "S", b"");
        cap.push_frame(f);
        let f = cap.frame(
            self.server,
            self.client,
            self.sseq,
            self.cseq.wrapping_add(1),
            "SA",
            b"",
        );
        cap.push_frame(f);
        self.cseq = self.cseq.wrapping_add(1);
        self.sseq = self.sseq.wrapping_add(1);
    }

    /// The frames that would carry `payload`, advancing the sequence number.
    /// Each acknowledges everything the other side has sent.
    pub fn segments(&mut self, cap: &Capture, from_client: bool, payload: &[u8]) -> Vec<Vec<u8>> {
        let (src, dst) = self.ends(from_client);
        let mut frames = Vec::new();
        for chunk in payload.chunks(self.mss) {
            let (seq, ack) = if from_client {
                (&mut self.cseq, self.sseq)
            } else {
                (&mut self.sseq, self.cseq)
            };
            frames.push(cap.frame(src, dst, *seq, ack, "A", chunk));
            *seq = seq.wrapping_add(chunk.len() as u32);
        }
        frames
    }

    pub fn send(&mut self, cap: &mut Capture, from_client: bool, payload: &[u8]) {
        for f in self.segments(cap, from_client, payload) {
            cap.push_frame(f);
        }
    }

    pub fn fin(&mut self, cap: &mut Capture) {
        let f = cap.frame(self.client, self.server, self.cseq, self.sseq, "AF", b"");
        cap.push_frame(f);
        let f = cap.frame(
            self.server,
            self.client,
            self.sseq,
            self.cseq.wrapping_add(1),
            "AF",
            b"",
        );
        cap.push_frame(f);
        self.cseq = self.cseq.wrapping_add(1);
        self.sseq = self.sseq.wrapping_add(1);
    }
}

pub fn pdu_bytes(pdu: &Pdu) -> Vec<u8> {
    let mut v = Vec::new();
    write_pdu(&mut v, pdu).unwrap();
    v
}

pub fn assoc_rq(calling: &str, called: &str, contexts: &[(u8, &str, &[&str])]) -> Vec<u8> {
    pdu_bytes(&Pdu::AssociationRQ(AssociationRQ {
        protocol_version: 1,
        calling_ae_title: calling.into(),
        called_ae_title: called.into(),
        application_context_name: "1.2.840.10008.3.1.1.1".into(),
        presentation_contexts: contexts
            .iter()
            .map(|(id, a, ts)| PresentationContextProposed {
                id: *id,
                abstract_syntax: (*a).into(),
                transfer_syntaxes: ts.iter().map(|t| t.to_string()).collect(),
            })
            .collect(),
        user_variables: vec![
            UserVariableItem::MaxLength(16_384),
            UserVariableItem::ImplementationClassUID("1.2.3.4.5".into()),
            UserVariableItem::ImplementationVersionName("TESTSCU".into()),
        ],
    }))
}

/// `results`: (PC ID, reason, transfer syntax).
pub fn assoc_ac(
    calling: &str,
    called: &str,
    results: &[(u8, PresentationContextResultReason, &str)],
) -> Vec<u8> {
    pdu_bytes(&Pdu::AssociationAC(AssociationAC {
        protocol_version: 1,
        calling_ae_title: calling.into(),
        called_ae_title: called.into(),
        application_context_name: "1.2.840.10008.3.1.1.1".into(),
        presentation_contexts: results
            .iter()
            .map(|(id, reason, ts)| PresentationContextResult {
                id: *id,
                reason: reason.clone(),
                transfer_syntax: (*ts).into(),
            })
            .collect(),
        user_variables: vec![UserVariableItem::MaxLength(32_768)],
    }))
}

pub fn release_rq() -> Vec<u8> {
    pdu_bytes(&Pdu::ReleaseRQ)
}

pub fn release_rp() -> Vec<u8> {
    pdu_bytes(&Pdu::ReleaseRP)
}

/// A command set, built element by element.
pub struct Cmd(InMemDicomObject);

impl Cmd {
    pub fn new(command_field: u16) -> Self {
        let mut o = InMemDicomObject::new_empty();
        o.put(DataElement::new(
            Tag(0, 0x0100),
            VR::US,
            PrimitiveValue::from(command_field),
        ));
        o.put(DataElement::new(
            Tag(0, 0x0800),
            VR::US,
            PrimitiveValue::from(0x0101u16),
        ));
        Self(o)
    }

    pub fn us(mut self, element: u16, v: u16) -> Self {
        self.0.put(DataElement::new(
            Tag(0, element),
            VR::US,
            PrimitiveValue::from(v),
        ));
        self
    }

    pub fn ui(mut self, element: u16, v: &str) -> Self {
        self.0.put(DataElement::new(
            Tag(0, element),
            VR::UI,
            PrimitiveValue::from(v),
        ));
        self
    }

    pub fn lo(mut self, element: u16, v: &str) -> Self {
        self.0.put(DataElement::new(
            Tag(0, element),
            VR::LO,
            PrimitiveValue::from(v),
        ));
        self
    }

    pub fn with_dataset(self) -> Self {
        self.us(0x0800, 0x0000)
    }

    pub fn bytes(&self) -> Vec<u8> {
        encode(&self.0, IMPLICIT)
    }
}

pub fn encode(obj: &InMemDicomObject, ts: &str) -> Vec<u8> {
    let ts = TransferSyntaxRegistry.get(ts).unwrap();
    let mut v = Vec::new();
    obj.write_dataset_with_ts(&mut v, ts).unwrap();
    v
}

pub fn dataset(elements: &[(Tag, VR, &str)]) -> InMemDicomObject {
    let mut o = InMemDicomObject::new_empty();
    for (tag, vr, v) in elements {
        o.put(DataElement::new(*tag, *vr, PrimitiveValue::from(*v)));
    }
    o
}

/// P-DATA-TF PDUs for a command and optional dataset, each PDU carrying one
/// PDV of at most `max_pdv` bytes.
pub fn pdata(pc_id: u8, command: &[u8], data: Option<&[u8]>, max_pdv: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut put = |bytes: &[u8], ty: PDataValueType| {
        let chunks: Vec<&[u8]> = bytes.chunks(max_pdv).collect();
        for (i, c) in chunks.iter().enumerate() {
            out.extend(pdu_bytes(&Pdu::PData {
                data: vec![PDataValue {
                    presentation_context_id: pc_id,
                    value_type: ty.clone(),
                    is_last: i + 1 == chunks.len(),
                    data: c.to_vec(),
                }],
            }));
        }
    };
    put(command, PDataValueType::Command);
    if let Some(d) = data {
        put(d, PDataValueType::Data);
    }
    out
}

pub const MSG_ID: u16 = 0x0110;
pub const RESPONDS_TO: u16 = 0x0120;
pub const STATUS: u16 = 0x0900;
pub const AFFECTED_CLASS: u16 = 0x0002;
pub const AFFECTED_INSTANCE: u16 = 0x1000;
pub const REQUESTED_CLASS: u16 = 0x0003;
pub const REQUESTED_INSTANCE: u16 = 0x1001;

pub fn echo_rq(id: u16) -> Vec<u8> {
    Cmd::new(0x0030)
        .ui(AFFECTED_CLASS, VERIFICATION)
        .us(MSG_ID, id)
        .bytes()
}

pub fn echo_rsp(id: u16, status: u16) -> Vec<u8> {
    Cmd::new(0x8030)
        .ui(AFFECTED_CLASS, VERIFICATION)
        .us(RESPONDS_TO, id)
        .us(STATUS, status)
        .bytes()
}
