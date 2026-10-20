//! Passive DICOM connection debugger core (plan-65).
//!
//! Captured packets ([`source`]) are reassembled into TCP streams
//! ([`reassembly`]), recognised as DIMSE, HTTP (DICOMweb), TLS or other
//! traffic, and decoded per connection into [`TraceEvent`]s ([`pipeline`]);
//! the [`TraceStore`] turns them into connections, association or HTTP
//! session state and request/response transactions. [`describe`] renders
//! codes as text.
//!
//! No GUI here (keep it that way); the app owns the UI and the worker that
//! forwards [`EventBatch`]es. Ported from the archived stand-alone
//! `dicom-trace` with the plan-65 §2.2 defects fixed.

#![deny(unsafe_code)]

pub mod describe;
mod dimse;
pub mod export;
mod http;
pub mod model;
pub mod pcapng;
pub mod peers;
pub mod pipeline;
pub mod reassembly;
pub mod source;
mod spill;
pub mod stats;
pub mod store;

pub use model::*;
pub use peers::KnownPeer;
pub use pipeline::{
    DEFAULT_DICOM_PORTS, DEFAULT_HTTP_PORTS, Pipeline, TraceConfig, TraceHandle, TraceSession,
    decode_all,
};
pub use source::live::{self, LiveAvailability, LiveConfig, LiveSource};
pub use source::{
    Linktype, Next, PacketSource, PcapFileSource, RawPacket, RecordingSource, SourceError,
    is_capture_file,
};
pub use store::{
    Association, AssociationState, Budget, Connection, ConnectionBody, HttpSession, MoveLink,
    Negotiation, TraceStore, Transaction, TxId, WebStudy,
};
