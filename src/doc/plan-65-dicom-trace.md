# Plan 65 — DICOM Trace: passive DICOM connection debugger

Status: **P0–P4 implemented** (see §12–§16). Brings the core of the stand-alone `dicom-trace` sniffer
(`/mnt/data/dev/forgejo/dicom-trace`, same author, AGPL) into this repository as a
tool for debugging DICOM connections *between any two systems* (modality → PACS,
TPS → archive, …), not only the browser's own. `dicom-trace` is archived once this
lands; it is a source to copy from, not a dependency, and is not adapted.

Scope order: **DIMSE first** (P0–P3), **DICOMweb over plain HTTP last** (P4),
once the DIMSE tool is essentially complete. **TLS is out of scope** for this
plan, for both protocols (§1.2).

See also: `plan-54-stable-viewer-tab-ids.md` (how the worker addresses its tab),
`plan-58-procedural-phantom.md` (precedent for a GUI-free workspace crate),
`plan-08-layering-assessment.md` (ui/ may not touch `std::net`).

---

## 1. Goal and non-goals

### 1.1 Goal

*Tools → DICOM Trace…* opens a tab that shows DIMSE traffic decoded per
association, from two sources:

| # | Source | Needs |
|---|---|---|
| 1 | A capture file (`.pcap` / `.pcapng`) recorded elsewhere — tcpdump, Wireshark, a customer site | nothing: no privileges, no native library |
| 2 | Live capture on a local interface | libpcap (Linux) / Npcap (Windows) and capture rights (§6) |

The tool answers the questions people actually debug connections with:

- Did the association get accepted? If not: who rejected it and why (decoded
  A-ASSOCIATE-RJ / A-ABORT source + reason).
- Which presentation contexts were proposed, which accepted, which rejected and
  with which reason (abstract syntax not supported / transfer syntaxes not
  supported) — the single most common interop failure.
- Negotiated parameters: max PDU each way, implementation class UID / version
  name, async ops window, SCP/SCU role selection, user identity, extended
  negotiation.
- Per DIMSE operation: request paired with its response(s), status decoded
  (Success / Pending / Warning / Failure, with the standard meaning of the code),
  Error Comment (0000,0902), Offending Element (0000,0901), round-trip time.
- C-MOVE / C-GET sub-operation counters, the failed SOP Instance UID list, and the
  separate store sub-association a C-MOVE triggers.
- The full command set and dataset of every message, in the browser's existing
  attribute view; every C-STORE instance can be opened in the browser like any
  other file.

### 1.2 Non-goals (v1)

- **No TLS**: no decryption, no key log, no TLS metadata (SNI, certificates).
  TLS streams are only *recognised*, so their bytes never reach a dissector, and
  counted in the statistics (§4.4). This applies to DIMSE-TLS (port 2762) and
  HTTPS alike. A key-log or proxy approach can be a later plan.
- **No DICOMweb in the initial implementation.** It comes last, as P4 (§4.6),
  restricted to plain HTTP/1.1. The model and store are shaped from P0 so that
  adding it doesn't require restructuring them (§4.5). `dicom-trace`'s `dicomweb.rs`
  is an 18-line stub and gives nothing to port.
- No replay / re-sending of captured traffic (it was a stub in `dicom-trace` too).
  Sending a *captured instance* to a connection is in scope (P3), because it is
  just the existing store path.
- No conformance or IHE profile validation.
- No persistence of a trace session other than exporting it (pcapng, CSV, .dcm).

---

## 2. Evaluation of `dicom-trace` as a source

`dicom-trace` is ~3300 lines; ~2100 are a GUI-free core (`capture/`, `dissector/`,
`model/`, `store/`, `export/dcm_writer.rs`), the rest is egui 0.34 UI. It has no
`lib.rs` and its `DICOM-TRACE-INTEGRATION-GUIDE.md` describes an API that does not
compile; ignore the guide, read the code.

### 2.1 Worth keeping

- The thread shape (capture → reassembly/dissection → UI over bounded channels)
  matches this app's worker model.
- TCP reassembly with sequence wraparound, out-of-order buffering and
  retransmission trimming (`capture/tcp_reassembly.rs`).
- The datalink dispatch (Ethernet, BSD NULL, RAW, Linux SLL v1/v2).
- PDU framing and P-DATA PDV accumulation per presentation context, holding a
  command until its dataset completes (`dissector/dimse.rs` `process`,
  `process_pdata`).

### 2.2 Defects to fix while porting

Correctness (each one loses or corrupts data silently, which is the worst failure
mode for a debugging tool):

| # | Defect | Effect | Fix (§) |
|---|---|---|---|
| D1 | Packet channel and event channel both use `try_send` and drop on full | A dropped TCP segment leaves a permanent gap: the stream stalls forever and its out-of-order buffer grows without bound | Count drops, surface them; gap handling (§4.2) |
| D2 | No gap handling at all in reassembly | Any capture loss (kernel drops too) freezes the stream | Skip the gap after a byte/time threshold, mark the stream *desynced*, let the dissector resync (§4.2, §4.3) |
| D3 | Reverse direction initialised with `next_seq = 0` when the SYN-ACK was not seen | Joining a connection mid-stream: half the reverse packets are taken as retransmissions, half wait forever | Initialise each direction from its first seen segment (§4.2) |
| D4 | FIN never removes a stream; dissector map never removes anything; a new SYN on the same 4-tuple reuses the old dissector | Memory leak; a reconnect on the same ports is merged into the previous association | Evict on FIN+FIN / RST / idle; new SYN resets the dissector and starts a new association (§4.2) |
| D5 | Responses read Message ID (0000,0110), which responses don't carry | Every response has `msg_id = 0`: no request/response pairing possible | Read Message ID Being Responded To (0000,0120) (§4.3) |
| D6 | No PDU length sanity check | After a resync onto a stray `0x04` byte, a garbage length up to 4 GiB means "incomplete" forever | Reject if reserved byte ≠ 0 or length > 64 MiB / negotiated max; resync (§4.3) |
| D7 | Accepted contexts not joined to proposed ones (`abstract_syntax: String::new()`); A-ASSOCIATE-AC result/reason per context ignored | Cannot show *which* SOP class was rejected or why | Join by PC-ID; keep result (§4.3) |
| D8 | Associations are created in the GUI (`app.rs` `ensure_association`), not the store | The core is not usable without its UI | Store creates associations itself (§4.5) |
| D9 | Port 2763 treated as DICOM-TLS; IANA assigns 2762 to DICOM-TLS (2761 ISCL) | 2762 traffic is fed to the DIMSE dissector | Fix constants; detection by content first (§4.4) |
| D10 | Content detection = "first byte is 0x01..0x07" | Any binary protocol on a non-standard port becomes "DIMSE" | Match the A-ASSOCIATE-RQ header (§4.4) |
| D11 | Every C-STORE's bytes stay in memory | A 1000-slice CT ≈ 0.5 GB per capture | Spill instance bytes to the session temp dir (§4.5) |

Gaps (missing rather than wrong):

- Hand-written PDU item and dataset parsers (~450 lines). Undefined-length
  sequences are skipped; user-information sub-items other than max PDU are
  ignored. `dicom-ul` 0.10 already has a complete PDU reader
  (`dicom_ul::pdu::read_pdu(impl Buf, max_pdu_length, strict) -> Result<Option<Pdu>>`)
  and `dicom-object` parses datasets in every transfer syntax incl. deflate. Use
  them (§4.3); both are already dependencies of the app.
- No decoding of N-services' payloads (storage commitment N-ACTION /
  N-EVENT-REPORT, MPPS N-CREATE / N-SET), no C-CANCEL, no C-MOVE/C-GET counters
  other than *remaining*, no Error Comment.
- `pcap_writer.rs`, `csv_writer.rs`, `replay/` are stubs.

### 2.3 Port / rewrite inventory

| `dicom-trace` file | Lines | Here |
|---|---|---|
| `capture/tcp_reassembly.rs` | 256 | **Port** + D1–D4 |
| `capture/pcap_capture.rs`, `interface.rs`, `mod.rs` | 242 | **Rewrite** around the `PacketSource` abstraction (§4.1, §6) |
| `dissector/mod.rs` | 136 | **Port** + D4, D9, D10 |
| `dissector/dimse.rs` | 867 | **Keep** framing + PDV accumulation (~250); **replace** PDU item parsing with `dicom-ul` and dataset parsing with `dicom-object`; D5–D7 |
| `dissector/tls_detect.rs` | 10 | **Port** + D9 |
| `model/*` | 375 | **Port + extend** (§5) |
| `store/event_store.rs` | 208 | **Port** + D8, D11 |
| `export/dcm_writer.rs` | 137 | **Drop**: `dicom-object` `FileMetaTableBuilder` + `dicomhelper::write::write_atomic` |
| `ui/*`, `app.rs`, `main.rs` | ~990 | **Rewrite** on egui 0.36 with the browser's widgets (§7) |

---

## 3. Placement

### 3.1 A workspace crate for the core

`crates/dicom-trace` (package `dicom-trace`, lib `dicom_trace`), following the
`crates/phantom` precedent:

- **No egui** (enforced by its `Cargo.toml`, as for phantom).
- Unlike phantom it **may use dicom-rs** (`dicom-ul`, `dicom-object`,
  `dicom-core`, `dicom-dictionary-std`, same 0.10 versions as the app): PDU and
  dataset decoding are its job.
- Owns: packet sources, reassembly, dissection, the event/association model,
  the store, exports. Logs through `log` (the app's facade), not `tracing`.
- Tests run against synthetic packets (§9) with no privileges and no network.

Why a crate rather than `src/trace/`: the boundary (no egui, no app types) is
enforced by the compiler; the core is testable without building the GUI; and the
native capture dependency (§6) stays contained in one place.

### 3.2 In the app

| Path | Role |
|---|---|
| `src/app/trace_worker.rs` | Owns a running pipeline (`TraceSession`), forwards event batches as `TaskResult::TraceBatch { tab_id, batch }` |
| `src/app/types.rs` | `TabContent::Trace { viewer: Box<TraceViewer> }`; new `TaskResult` variants |
| `src/app/task_handler/` | Drains batches into the tab's `TraceStore` (resolve by `TabId`; `None` → drop and stop the session) |
| `src/app/shell/mod.rs` | *Tools ▸ DICOM Trace ▸ Open Capture File… / Live Capture…* next to *Generate Phantom…* / *FHIR Subscriptions…*; live item gated by the startup probe (§6.3) |
| file-open path | pcap/pcapng recognised by magic number (File ▸ Open, drag & drop, command line) → trace tab |
| `src/ui/trace_view/` | Toolbar, association tree, event table, detail pane, negotiation pane, statistics (§7) |

Layering (`tools/check-layering.sh`): `ui/` may not name `std::net`. The model
carries `IpAddr`/`SocketAddr`, so `ui/` formats them via `Display` only, or the
crate re-exports display helpers; no `use std::net` in `src/ui/trace_view/`.

---

## 4. Core design

### 4.1 Pipeline

```
PacketSource ──RawPacket──▶ pipeline thread ──EventBatch──▶ trace_worker ──TaskResult──▶ UI
 (file | libpcap)            reassembly + dissection        (batches ≤100 ms)
```

```rust
pub trait PacketSource: Send {
    fn datalink(&self) -> Linktype;
    /// `Ok(None)` = end of file / stopped.
    fn next_packet(&mut self) -> Result<Option<RawPacket>, SourceError>;
}
```

- `PcapFileSource` — pure Rust via the `pcap-file` crate (pcap and pcapng,
  multiple interfaces with their own link types in pcapng). Runs as fast as it can
  parse; there is no packet channel at all, the pipeline pulls directly.
- `LiveSource` — libpcap/Npcap (§6). Here a bounded channel decouples the kernel
  read loop from dissection, and **every drop is counted** (D1): packets dropped
  by us, plus `pcap_stats` kernel/interface drops.

`TraceSession::start(source, config) -> (TraceHandle, Receiver<EventBatch>)`;
`TraceHandle::stop()` joins the threads (the `dicom-trace` handle just set a flag
and leaked the `JoinHandle`s).

Event delivery is **lossless after the source**: the pipeline batches events and
uses a blocking `send` towards the worker. Back-pressure therefore lands on the
packet channel, where it is counted, never on decoded events.

### 4.2 TCP reassembly

Port of `tcp_reassembly.rs` with:

- **Per-direction init from the first seen segment** (SYN if seen, else the first
  data segment of that direction) — D3. Streams joined mid-way are flagged
  `joined_mid_stream`.
- **Gap handling** — D1/D2. If the out-of-order buffer holds more than
  `GAP_SKIP_BYTES` (1 MiB) or the oldest buffered segment is older than
  `GAP_SKIP_AFTER` (2 s, by packet timestamp), skip to the lowest buffered seq,
  emit `Segment::Gap { bytes_missing }` to the dissector, increment the stream's
  gap counter.
- **Lifecycle** — D4. FIN in both directions or RST ends the stream (after
  flushing); idle eviction after 5 min of packet time; a SYN on a known 4-tuple
  whose seq doesn't fit closes the old stream and opens a new one.
- `ReassembledSegment` gains `direction: ClientToServer | ServerToClient`
  (client = SYN sender, else the A-ASSOCIATE-RQ sender, else unknown) instead of
  the canonical-address-order `forward` flag, which says nothing about roles.

### 4.3 DIMSE dissector

Per stream, per direction, a byte buffer and the framing loop from `dimse.rs`.

- **Framing**: 6-byte header; accept only known PDU types with reserved byte 0
  and `length ≤ min(64 MiB, negotiated max + slack)` — D6. Otherwise skip one byte
  and rescan. After a `Gap` segment, discard the buffer and the partial
  P-DATA accumulators of that direction, and rescan for a plausible header;
  the association records a *desync* event so the UI can say "n bytes missing
  here" instead of decoding garbage.
- **PDU decoding**: hand the complete PDU slice to
  `dicom_ul::pdu::read_pdu(slice, MAXIMUM_PDU_SIZE, false)`. The returned
  `Pdu::AssociationRQ/AC` carry presentation contexts with per-context result,
  and all user variables. P-DATA PDVs come back as `PDataValue { presentation_context_id, value_type, is_last, data }`.
  Verify during P0 that the reader is lenient enough (non-strict mode) for
  real-world malformed PDUs; if not, keep the hand-written item walk as a
  fallback and record the parse error on the event.
- **Context join** — D7: the AC's contexts are joined to the RQ's by PC-ID, giving
  `NegotiatedContext { id, abstract_syntax, proposed_ts: Vec, result, accepted_ts }`.
- **Command set**: always Implicit VR LE (PS3.7); parse with
  `dicom-object` (`InMemDicomObject::read_dataset_with_ts`). Read
  Command Field, Message ID (0000,0110), **Message ID Being Responded To
  (0000,0120)** (D5), Affected/Requested SOP Class/Instance, Status, Error Comment
  (0000,0902), Offending Element (0000,0901), Error ID (0000,0903), Move
  Destination, sub-operation counters (0000,1020–1023), Move Originator AE/Message
  ID (0000,1030/1031), Priority, Action/Event Type ID.
- **Dataset**: parse with `dicom-object` using the accepted context's transfer
  syntax. Joined mid-stream (no AC seen): try Explicit VR LE, then Implicit VR LE,
  and mark the dataset `ts_guessed`. Parse errors keep the raw bytes and attach
  the error text — never panic, never drop.
- **All command fields** map to `DimseOp` (C-STORE/FIND/GET/MOVE/ECHO/CANCEL,
  N-EVENT-REPORT/GET/SET/ACTION/CREATE/DELETE, request and response); unknown
  values are kept as `Other(u16)`.

### 4.4 Stream detection

Detection runs in this order:

1. **TLS record header** (`0x16 0x03 0x0[0-4]`): the stream is marked TLS and
   skipped. It is only counted in the statistics, not decoded (§1.2). This also
   covers port 2762, which IANA assigns to DICOM-TLS (D9).
2. **DIMSE**, if the first bytes of either direction form a plausible
   A-ASSOCIATE-RQ: type `0x01`, reserved `0x00`, protocol version `0x0001` at
   offset 6 (D10).
3. **DIMSE in *joined mid-stream* mode**, if the stream is on a configured DICOM
   port. The dissector resyncs on the first plausible PDU header.
4. **(P4) HTTP/1.1** request line (`GET `/`POST `/… followed by `HTTP/1.`), on
   any port.
5. Anything else is ignored and counted.

Default ports are 104, 11112 and 4242, plus every port of the DIMSE
connections in `connections.toml`, plus user-added ports. From P4 on, the
DICOMweb connections' ports are added too. Ports matter only for the live
capture filter and for mid-stream joins; file analysis looks at every TCP
stream.

### 4.5 Store

`TraceStore` (port of `EventStore`), owned by the tab on the UI thread:

- Creates the `Association` itself from the first event of a stream — D8 — and
  updates it from RQ/AC/RJ/release/abort/desync events.
- Assigns global event IDs; keeps `by_association` indices.
- **Transactions**: pairs requests with responses by
  `(association, message id)`; a C-FIND/C-MOVE/C-GET collects all its pending
  responses; records round-trip time. A C-MOVE is linked to the sub-association
  that follows it (calling AE = Move Destination, opened while the C-MOVE is
  pending; Move Originator Message ID confirms it when present).
- **Instance spill** — D11: a C-STORE dataset is written to the session's temp dir
  (`app/temp_dir.rs` conventions, cleaned when the tab closes); the event keeps
  the path, the SOP UIDs and a handful of summary tags. Other datasets (queries,
  N-service payloads) stay in memory; they are small.
- **Budget**: event-count and byte budgets (defaults 200 000 events / 1 GiB spilled).
  At the limit live capture stops with a visible notice rather than evicting
  silently.
- Stats: per-association and global counters, failures by status, drops and
  gaps, and the number of skipped TLS streams.
- **Shaped for P4 from the start**: the top level of the store is a
  *connection* (one TCP stream) that carries a protocol-specific body —
  `Dimse(Association)` now, `Http(HttpSession)` in P4. Event IDs, the
  transaction pairing, the spill and the budgets work per connection, so they
  serve both protocols. Only the DIMSE body is implemented in P0–P3.

### 4.6 DICOMweb over plain HTTP (P4)

This starts once P0–P3 are done. It reuses the source, the reassembly, the
store, the spill and the UI; it adds only a dissector and the detail renderers.

- **HTTP/1.1 dissector**: parse the request/status line and headers with
  `httparse`. Handle bodies framed by `Content-Length`, `chunked` and
  close-delimited responses. Pair requests and responses in order on each
  connection (HTTP/1.1 has no multiplexing, and pipelining keeps the order).
  Decode `Content-Encoding: gzip`/`deflate`. HTTP/2 cleartext (`h2c`) is out:
  it is rare in DICOMweb deployments.
- **Classification** by method, path and media type, following PS3.18:
  - QIDO-RS: `GET …/studies|series|instances` with a query string.
  - WADO-RS: retrieve and metadata paths, and the `rendered`/`thumbnail`
    variants.
  - STOW-RS: `POST …/studies`.
  - WADO-URI: `requestType=WADO`.
  - Anything else is shown as plain HTTP.
- **Bodies**:
  - DICOM JSON is parsed with `dicom-json` (already a dependency); DICOM XML is
    shown as text.
  - `multipart/related` is split into its parts. Each `application/dicom` part
    is spilled like a C-STORE instance and can be opened in the browser. Bulk
    data and other parts are listed with type and size.
  - STOW responses (Referenced/Failed SOP Sequence with Failure Reason) are
    decoded like DIMSE statuses.
- **What the tool answers**: HTTP status plus the DICOMweb meaning of 4xx/5xx
  and Warning headers, round-trip time, transferred bytes, QIDO match counts,
  STOW per-instance outcome.
- **Credentials**: `Authorization` and `Cookie` header values are masked by
  default, with the same "reveal" as user identity in A-ASSOCIATE-RQ (R4).
- **Detection**: request-line match on any port (§4.4). The default capture
  filter adds 80, 8080 and 8042 (Orthanc) and the ports of the DICOMweb
  connections in `connections.toml`.
- **Tests**: synthetic HTTP exchanges in the same harness as §9 — chunked,
  gzip, multipart with several instances, pipelined requests, and a response
  cut by a capture gap.

---

## 5. Model (crate-public)

```rust
pub struct TraceEvent {
    pub id: EventId,
    pub ts: SystemTime,
    pub association: AssociationId,
    pub direction: Direction,          // ClientToServer | ServerToClient | Unknown
    pub kind: EventKind,
}

pub enum EventKind {
    AssociateRq(AssociateRq),          // contexts, user variables, max PDU, impl UID/version
    AssociateAc(AssociateAc),
    AssociateRj { result: u8, source: u8, reason: u8 },
    ReleaseRq, ReleaseRp,
    Abort { source: u8, reason: u8 },
    Dimse(DimseMessage),
    Desync { bytes_missing: u64 },     // gap in the capture (§4.2)
    // P4: HttpRequest / HttpResponse — see §4.6, §16
}

pub struct DimseMessage {
    pub pc_id: u8,
    pub op: DimseOp,                   // incl. request/response
    pub message_id: Option<u16>,
    pub responds_to: Option<u16>,
    pub status: Option<u16>,
    pub command: CommandSummary,       // the fields of §4.3
    pub command_bytes: Arc<[u8]>,      // for the attribute view
    pub dataset: Option<DatasetRef>,   // InMemory(bytes, ts) | Spilled(path, ts)
    pub ts_guessed: bool,
    pub parse_error: Option<String>,
}
```

Human-readable decoding lives in the crate (`describe_status(op, code)`,
`describe_reject(result, source, reason)`, `describe_abort`, PC result names) so
it is unit-tested and the UI only renders strings. SOP class / transfer syntax
names come from `dicom-dictionary-std` (the app already enables `sop-class`).

---

## 6. Live capture: libpcap / Npcap

### 6.1 Reaching libpcap — decision D-A (risk R2)

Live capture needs libpcap on Linux and Npcap's `wpcap.dll` on Windows. *How*
the binary reaches that library decides whether the browser still builds
everywhere, and whether it still **starts** on a machine that has no capture
library. Both must stay true: live capture is one optional tool in a viewer most
users run for other reasons.

#### 6.1.1 What linking through the `pcap` crate costs

The `pcap` crate (2.5) is a safe, maintained wrapper, but it links at build time
(`#[link(name = "pcap")]` / `#[link(name = "wpcap")]` in `raw.rs`):

| Concern | Linux | Windows |
|---|---|---|
| Build machine | needs `libpcap-dev` (the unversioned `libpcap.so` symlink); CI image gets one more package | needs the **Npcap SDK** and `LIBPCAP_LIBDIR` pointing at its `Lib\x64` |
| Startup without the library | the dynamic loader refuses to start the app (`error while loading shared libraries`) — a missing `DT_NEEDED` entry is fatal, there is no lazy variant | the exe fails to start ("wpcap.dll was not found") on every machine without Npcap |
| Portability of the released binary | built on Debian (`rust:latest` in CI) it records the soname `libpcap.so.0.8`; Fedora, Arch and others ship only `libpcap.so.1`, so the release tarball won't start there | — |
| Feature detection | `build.rs` reads the version of the *build machine's* library; if none is found it assumes 1.9.1 (Linux) or **1.0.0 (Windows)**, which compiles out `pcap_set_immediate_mode` and friends | same |

Each of these hits users who never touch the tool. The `pcap` crate's own API is
not the problem; build-time linking is.

#### 6.1.2 Options

| | Option | Build | App starts without lib | Unsafe in our code | Verdict |
|---|---|---|---|---|---|
| A | `pcap` crate, always on | SDK/dev pkg everywhere | **no** (both OSes) | none | rejected (§6.1.1) |
| B | `pcap` crate behind a `live-capture` cargo feature | SDK only for feature builds | only in builds without the feature | none | two kinds of release binaries; the feature build keeps every problem of A |
| C | `pcap` crate + `/DELAYLOAD:wpcap.dll` on Windows | as A | Windows yes (MSVC only), Linux **no** | a little | half a fix; a pcap call before a successful probe raises an SEH exception and kills the process |
| D | **Load libpcap at runtime** (`libloading`), own minimal bindings | nothing extra | **yes** | one module, ~300 lines | **chosen** |
| E | No libpcap in-process: run Wireshark's `dumpcap` as a child process and read its pcapng stream | nothing extra | yes | none | possible later fallback (§6.1.4); makes Wireshark a prerequisite |
| F | Pure Rust (`AF_PACKET` via `libc`) | nothing | yes | some | Linux only; Windows has no capture without the Npcap driver; no BPF compiler. Rejected |

**Decision: D.** It is the only option where the build is unchanged, the
binary starts everywhere, the release runs on every distribution, and live
capture works without installing Wireshark. P2 implements D alone. Whether E is
added as a fallback is decided after P2 (§6.1.4).

#### 6.1.3 Design of option D

`crates/dicom-trace/src/source/live/ffi.rs` is the only module with `unsafe`.
Everything above it is safe Rust (`PcapLib`, `PcapHandle`, `Interface`).
`libloading` 0.8 is already in `Cargo.lock` (via wgpu), so no new crate is
pulled in.

**Loading.** Probe once at startup on a background thread (§6.3), so the menu
knows whether live capture is possible. Only a *successful* load is cached
(`OnceLock<Arc<PcapLib>>`): a failure is retried the next time the *Tools* menu
opens (throttled to once every 5 s), so installing Npcap or libpcap while the
app runs takes effect without a restart. A loaded library is **never
unloaded**: Npcap must not go away while a handle is open, and keeping it for
the life of the process avoids that question entirely.

| Platform | Candidates, in order | Notes |
|---|---|---|
| Linux | `libpcap.so.1`, `libpcap.so.0.8`, `libpcap.so` | By soname through `dlopen`, so it works on Debian- and Fedora-style distributions. With file capabilities set (§6.2), secure-exec mode ignores `LD_LIBRARY_PATH`, which is what we want. |
| Windows | `<GetSystemDirectoryW>\Npcap\wpcap.dll`, then `<GetSystemDirectoryW>\wpcap.dll` (Npcap in WinPcap-compatible mode, or legacy WinPcap) | **Absolute paths only.** Never a bare `wpcap.dll`, which would search the exe's directory first (DLL planting). Load with `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR \| LOAD_LIBRARY_SEARCH_SYSTEM32` (`libloading::os::windows::Library::load_with_flags`) so its dependency `Packet.dll` resolves from the Npcap directory. |

After loading, call `pcap_lib_version()` and keep the string for the about/error
text. Legacy **WinPcap** (`"WinPcap version 4.1.x"`) is unmaintained and
unreliable on Windows 10/11: show a warning recommending Npcap, but don't block.

**Symbols.** Required symbols fail the load if missing. Optional ones are
`Option<fn>` and degrade the feature gracefully.

| Required (libpcap ≥ 1.0) | Optional |
|---|---|
| `pcap_lib_version`, `pcap_findalldevs`, `pcap_freealldevs`, `pcap_create`, `pcap_set_snaplen`, `pcap_set_promisc`, `pcap_set_timeout`, `pcap_activate`, `pcap_geterr`, `pcap_datalink`, `pcap_compile`, `pcap_setfilter`, `pcap_freecode`, `pcap_next_ex`, `pcap_stats`, `pcap_setnonblock`, `pcap_close`, `pcap_open_dead` | `pcap_set_immediate_mode` (1.5; without it, small bursts arrive late), `pcap_set_buffer_size` (kernel buffer, raise to 64 MiB against drops), `pcap_init` (1.10; called with `PCAP_CHAR_ENC_UTF_8` so Windows error strings and adapter descriptions are UTF-8 instead of the ANSI code page), `pcap_get_selectable_fd` (unix, for `poll`) |

**ABI details that must be right.** These are the parts that differ between
platforms and are easy to get silently wrong:

- `struct pcap_pkthdr { struct timeval ts; u32 caplen; u32 len; }`. `timeval` is
  `{i64, i64}` on 64-bit Linux but `{i32, i32}` on Windows (`long` is 32-bit
  there). Use `libc::timeval` on unix and an explicit `#[repr(C)] { i32, i32 }`
  on Windows. A wrong layout here produces garbage lengths, not a crash on the
  first packet.
- `struct pcap_stat`: three `u_int`s, plus three more under `_WIN32` in Npcap's
  header. Allocate the larger layout on Windows so a library writing it can never
  overrun our buffer; read only the first three.
- `pcap_if_t` / `pcap_addr_t`: a linked list of `sockaddr` pointers. Decode
  `AF_INET`/`AF_INET6` by hand. The values differ: `AF_INET6` is 10 on Linux and
  23 on Windows. `sa_family` is `u16` on both targets. macOS (BSD `sa_len`
  layout, `AF_INET6` = 30) is added by plan-66
  (`plan-66-macos-live-capture.md`). Copy everything into owned
  `Interface` values, then `pcap_freealldevs` immediately.
- `struct bpf_program`: opaque to us. Allocate it zeroed, pass it to
  `pcap_compile`/`pcap_setfilter`, and always `pcap_freecode` it (RAII guard).
- `pcap_next_ex` returns `1` (packet), `0` (timeout / none in non-blocking mode),
  `-1` (error → `pcap_geterr`), `-2` (EOF, not used live). The header and data
  pointers stay valid only until the next call, so copy them into `RawPacket`
  at once.
- `pcap_geterr` and `errbuf` strings (`PCAP_ERRBUF_SIZE = 256`) are copied into
  `String` immediately and never retained as pointers.
- Everything is `extern "C"`, which is the only calling convention on x86_64 and
  aarch64 for both OSes.

**Threading.**
- A `pcap_t` is used only by the capture thread that opened it. `PcapHandle` is
  `Send` but not `Sync`, and `pcap_close` runs in its `Drop`.
- `pcap_compile` was not thread-safe before libpcap 1.8, so compile under a
  process-wide `Mutex`. It is rare and cheap.
- Filter validation in the toolbar compiles against `pcap_open_dead(linktype,
  snaplen)`, so typos show inline before *Start* and need no capture rights.

**Read loop and stopping.** Open in non-blocking mode. On unix, `poll()` the
selectable fd with a 100 ms timeout. On Windows, use `pcap_next_ex` with
`pcap_set_timeout(100)`. Check the stop flag on every wake-up, so *Stop* and
tab close take effect within about 100 ms on both OSes. This avoids the Linux
behaviour where a blocking read with `TPACKET_V3` can wait indefinitely on an
idle interface.

**Error mapping.** Translate `pcap_activate` results into actionable messages,
with the raw libpcap text included:

| Result | Message |
|---|---|
| library not found | "Live capture needs libpcap (Linux: package `libpcap0.8`/`libpcap`) or Npcap (Windows: npcap.com). Opening capture files works without it." |
| `PCAP_ERROR_PERM_DENIED` (Linux) | capture-rights guidance of §6.2 with the exact `setcap` command for `current_exe()` |
| `PCAP_ERROR_PERM_DENIED` / "access denied" (Windows) | "Npcap is installed in admin-only mode. Reinstall it without *Restrict Npcap driver's access to Administrators only*, or start the browser as administrator." |
| `PCAP_ERROR_NO_SUCH_DEVICE`, `PCAP_ERROR_IFACE_NOT_UP` | interface vanished or is down; refresh the list |
| `PCAP_WARNING_PROMISC_NOTSUP` | proceed, and note that traffic between *other* hosts may not be visible |

**Testing the FFI layer** (machine-independent):
- Layout tests: `size_of`/`offset_of` of the `#[repr(C)]` structs against the
  documented C layouts, per `cfg(target_os)`.
- `sockaddr` decoding from hand-built byte buffers for both OS family values.
- A load test that is a **no-op when no libpcap is installed** (same convention
  as the `*_TEST_FILE` tests). Where the library is present, it checks
  `pcap_lib_version`, `pcap_findalldevs` (needs no rights), and
  `pcap_open_dead` + `pcap_compile` of the default filter and a deliberately
  broken one.
- Actual capture stays in the `#[ignore]`d E2E test of §9.

**Maintenance.** The bound API is libpcap's stable C API, which hasn't broken
compatibility since 1.0. The 18 required symbols are fixed. The unsafe code is
one reviewed file whose invariants (copy-out, free-on-drop, single-thread
handle) are listed in its module docs.

#### 6.1.4 Deferred: `dumpcap` fallback (option E)

Decide this after P2, based on how live capture works out in practice. The
case for it: on Linux, Wireshark installs `dumpcap` with capture rights for the
`wireshark` group, so live capture would work without `setcap` on the browser
binary. If it is added:
- It is a second `LiveSource`: `dumpcap -i <if> -f <bpf> -w -`, with the pcapng
  output on stdout read by the same `pcap-file` reader as capture files.
- It stops with SIGTERM, so `dumpcap` flushes its interface statistics block,
  which carries the drop counts.
- `dumpcap`'s stderr is shown when it fails.
- The startup probe (§6.3) gains a `Dumpcap` route.

Nothing in P0–P2 depends on it.

### 6.2 Capture rights

- **Windows**: Npcap installed without "restrict to administrators" works for
  normal users. Otherwise show the error text from `pcap_activate`.
- **Linux**: libpcap needs `CAP_NET_RAW,CAP_NET_ADMIN` on the binary
  (`setcap cap_net_raw,cap_net_admin+eip …/dicom_browser`). The guidance shows
  that exact command for the running binary's path, and notes that a rebuild
  drops the capability.
- **macOS**: see plan-66 §3.3 (access to `/dev/bpf*` through Wireshark's
  ChmodBPF; no command is offered).
- Never suggest running the GUI as root.

### 6.3 Availability at startup and in the menu

Opening a capture file is **always** possible, on every build and machine. Live
capture is enabled only when it can work.

At startup a background thread (never the UI thread) computes a
`LiveAvailability` and sends it as a `TaskResult`:

| State | How it is determined | *Tools ▸ DICOM Trace ▸ Live Capture…* |
|---|---|---|
| `Unavailable { reason }` | no libpcap/Npcap could be loaded | **disabled**; the hover text says what to install (`on_disabled_hover_text`) |
| `NeedsRights { hint }` | Linux: the library is loaded, but the process lacks `CAP_NET_RAW` (bit 13 of `CapEff` in `/proc/self/status`) and isn't root | **enabled**; the tab opens with the rights guidance of §6.2 (the exact `setcap` command) instead of the interface picker |
| `Available { version }` | the library is loaded and the rights are present | enabled |

Why the item is disabled rather than hidden: a hidden item is not
discoverable, while a disabled one with an explanation tells the user what to
install. Why `NeedsRights` is not the same as unavailable: the library being
present is not enough on Linux, and that state needs instructions, not a dead
menu item.

The probe is cheap (`dlopen` and a few symbol lookups, and a `/proc` read). It
does **not** open any interface. Windows has no
way to know about admin-only Npcap without trying, so that case surfaces at
*Start* (§6.1.3, error mapping). Until the probe answers, the item shows as
disabled with "checking…".

Menu layout:

```
Tools ▸ DICOM Trace ▸ Open Capture File…      (always enabled)
                    ▸ Live Capture…           (per the table above)
```

Capture files also open the way other files do: through *File ▸ Open*, drag
and drop, and the command line. The file-open path recognises them by magic
number (pcap `a1b2c3d4`/`d4c3b2a1` and the nanosecond variants, pcapng
`0a0d0d0a`) and routes them to a trace tab instead of the DICOM parser.

### 6.4 Capture configuration (toolbar)

Interface (with description and addresses from `pcap_findalldevs`; `any` on
Linux), host A / host B, ports (defaults of §4.4, editable), snaplen 262144,
immediate mode on. The BPF filter is built as in `dicom-trace`
(`(host A and host B) and (port … or …)`) and shown read-only, with an "edit"
escape hatch for a raw BPF expression. Last-used settings persist with the app's
other settings.

---

## 7. UI (`src/ui/trace_view/`)

Layout: toolbar on top; left the association tree; centre the event table; right
(or bottom, following the browser's split conventions) the detail pane.

- **Toolbar**: *Open capture…* (pcap/pcapng via `rfd`), source picker (file /
  interface), Start / Stop, filter text (AE title, IP, SOP class, SOP instance
  UID, command), "failures only" toggle, *Export ▾* (§8). Status strip: packets,
  events, associations, **drops and gaps in a warning colour when non-zero**,
  memory/spill usage.
- **Association tree**: one node per association, labelled
  `CALLING → CALLED  ip:port → ip:port  hh:mm:ss  (n ops, k failed)`, coloured by
  outcome (accepted / rejected / aborted / desynced / still open). C-MOVE
  sub-associations nest under the association that triggered them. AE/host pairs
  that match a configured connection get its name as a tag.
- **Event table**: virtualised (`egui_extras::TableBuilder`, already used in the
  app). Columns: time (relative to capture start / absolute), Δt, direction
  arrow, operation, message ID, status (decoded, coloured), SOP class name, SOP
  instance UID / summary, RTT for responses. The filtered index is cached and
  rebuilt only when the filter or the store changes.
- **Detail pane** by event kind:
  - A-ASSOCIATE-RQ/AC: the **negotiation table** — one row per presentation
    context: ID, abstract syntax (name + UID), proposed transfer syntaxes,
    result (accepted / user-rejection / no-reason / abstract syntax not
    supported / transfer syntaxes not supported), accepted TS. Rejected rows
    highlighted. Below: max PDU each way, implementation UIDs/versions, async
    ops, role selection, user identity type (never the password/token value
    unless the user clicks "reveal"), extended negotiation.
  - RJ / Abort: source and reason in words.
  - DIMSE: command set and dataset rendered with the existing attribute
    renderers (read-only); status block with Error Comment and Offending
    Element; for responses, a link to the request (and back); for C-MOVE the
    counters and the sub-association link; for C-STORE *Open in browser*
    (opens the spilled file through the normal file-open path, so the attribute
    editor, diff and every viewer just work) and *Save as…*.
  - Desync: bytes missing, where, and that subsequent decoding resynced.
- **Statistics** (section or sub-tab): per association duration, op counts,
  bytes, throughput, RTT min/median/max per op type; status histogram.

Snapshot + deferred-changes pattern for all mutations; ids via `id_salt`.

---

## 8. Export

- **pcapng** of the packets that made up the selected associations (or all),
  so a case can be handed to Wireshark or attached to a ticket. Live capture keeps
  the raw packets in a spill file for this; file sources re-read the input.
- **CSV** of the (filtered) event table; C-FIND responses additionally as one row
  per match with the returned attributes as columns (the `dicom-trace` stub's
  intent).
- **.dcm** of captured instances: proper File Meta (`FileMetaTableBuilder`), the
  transfer syntax from the accepted context, written with `write_atomic`. Bulk:
  "Save all instances of this association to folder…".
- **Text report** of one association (negotiation table, op list with statuses) —
  meant for pasting into a ticket.

---

## 9. Testing

All machine-independent, no privileges, no network:

- **Synthetic captures**: a test helper builds packet streams from PDUs —
  `dicom_ul::pdu::write_pdu` for the DICOM layer, `etherparse::PacketBuilder` for
  Ethernet/IPv4/TCP with explicit sequence numbers — and feeds them through
  `PcapFileSource` over an in-memory pcapng. Scenarios:
  - echo; find with 3 pending + final; store with dataset split across many PDVs
    and PDUs; move with sub-association; N-ACTION / N-EVENT-REPORT (storage
    commitment).
  - Rejected association (RJ reasons); partially rejected presentation contexts.
  - Out-of-order and duplicated segments; sequence wraparound.
  - **Lost segment** → `Desync` emitted, the next operation still decoded (D1/D2).
  - Mid-stream join (no SYN, no RQ/AC; both directions) (D3).
  - Port reuse after FIN (D4).
  - Response pairing via (0000,0120) (D5); stray `0x04` with huge length (D6).
- **Unit tests** for status/reject/abort descriptions and the BPF filter builder.
- **Opt-in real capture**: `TRACE_TEST_PCAP=<file>` decodes a user-supplied pcap and
  asserts "no panics, no parse errors on accepted associations"; no-op when unset
  (same convention as `KO_TEST_FILE`).
- **Optional E2E** (`#[ignore]`, like the dcmtk tests): capture `lo` while
  `echoscu`/`storescu` talk to `storescp`. Runs only when the test process has
  capture rights (root or `CAP_NET_RAW`), and is a no-op otherwise.
- GUI: manual checklist per phase (user-run, per CLAUDE.md).

---

## 10. Phases

| Phase | Content | Done when |
|---|---|---|
| **P0** | `crates/dicom-trace`: port reassembly + dissector + model + store with D1–D11 fixed; `dicom-ul`/`dicom-object` decoding; `PcapFileSource`; synthetic-capture test harness and the §9 scenarios | `cargo test --workspace` green; no egui in the crate |
| **P1** | App integration for **files**: *Tools → DICOM Trace…*, `TabContent::Trace`, worker, association tree, event table, detail pane incl. negotiation table and status decoding, *Open in browser* for C-STORE instances | A Wireshark-recorded pcapng of a storescu session can be opened and fully inspected |
| **P2** | **Live capture**: runtime-loaded libpcap/Npcap (option D; the `dumpcap` fallback is decided afterwards, §6.1.4), startup availability probe, interface picker, filter, start/stop, drop/gap counters, budgets, error guidance | Live capture of a local `storescu → storescp` session on Linux and Windows |
| **P3** | Exports (pcapng, CSV, .dcm bulk, text report); statistics; C-MOVE sub-association linking; connection-name tags; *Send captured instance to connection…* (via `DicomBackend::store_instance_object`) | Feature-complete v1 |
| **P4** | **DICOMweb over plain HTTP/1.1** (§4.6): HTTP dissector, QIDO/WADO/STOW classification, DICOM JSON/XML and multipart decoding, request/response pairing, open STOW/WADO instances in the browser, CSV of QIDO results | A plain-HTTP session of the browser's own DICOMweb backend against Orthanc can be captured and fully inspected |
| later | ladder/sequence diagram; TLS (key log or proxy) as its own plan | — |

P1 before P2 on purpose: the decoding and UI are the value, and file analysis
delivers them with zero platform risk. Live capture is then "another source".

---

## 11. Risks and open decisions

| # | Item | Recommendation |
|---|---|---|
| R1 | `dicom_ul::pdu::read_pdu` too strict / rejects real-world PDUs even in non-strict mode | Check in P0 against malformed fixtures; keep the hand-written walk as fallback |
| R2 | Runtime loading of libpcap (D-A) adds an unsafe FFI module (ABI layouts, DLL search, string lifetimes) | **Decided: D**, contained as specified in §6.1.3. It is the only option that keeps the build unchanged, the binary starting on every machine and distribution, and live capture free of a Wireshark prerequisite. Linking via the `pcap` crate (A–C) is rejected, see §6.1.1 |
| R3 | Linux capture rights friction (`setcap` needed, lost on every rebuild) | Clear `setcap` guidance with the exact command; if it proves too painful, add the `dumpcap` fallback (§6.1.4) |
| R4 | Captures contain PHI (patient data in datasets, user identity in RQ) | Nothing leaves the machine; spill files in the session temp dir, deleted on tab close; user-identity values hidden by default; exports are explicit user actions |
| R5 | Very long live captures | Budgets (§4.5) stop capture visibly; raw packets spill to disk |
| R6 | High-rate capture on busy links drops packets | BPF filter in kernel; drops are counted and shown, and gaps are marked, so the user knows the trace is incomplete |

---

## 12. P0 implementation notes

P0 is in `crates/dicom-trace` (no egui; `log`, `dicom-*` 0.10, `etherparse`,
`pcap-file` 2, `thiserror`). Modules: `source` (pcap/pcapng), `reassembly`,
`pipeline` (detection, connection mapping, `TraceSession`), `dimse`
(dissector), `spill`, `store`, `describe`, `model`. 32 tests: unit tests per
module plus `tests/synthetic.rs` with the §9 scenarios on in-memory captures
(Ethernet, BSD NULL, raw IP, SLL2; pcap and pcapng in µs and ns).
`examples/trace_dump.rs` prints a capture's decoded traffic:
`cargo run -p dicom-trace --example trace_dump -- capture.pcapng [port…]`.

Checked against real traffic: dcmtk 3.6.9 `echoscu`/`storescu` → `storescp`
captured on `lo` (accepted and partially rejected contexts, C-STORE, A-ABORT)
decodes completely, through `dicom-ul` without the fallback.

Where the code differs from the text above, and why:

| § | Plan | Implemented | Why |
|---|---|---|---|
| 4.1 | `PacketSource::datalink()` | The link type travels on each `RawPacket` | pcapng files mix interfaces with different link types |
| 4.1 | — | `pcap-file` 2.0 reads every EPB timestamp as nanoseconds; `PcapFileSource` rescales by `if_tsresol` (default µs) and adds `if_tsoffset` | Wireshark/tcpdump write µs; timestamps would be off by 1000× |
| 4.2 | Sequence numbers in a `BTreeMap<u32,…>` | Mapped to 64-bit stream offsets relative to the next expected byte | Keyed by raw `u32`, wraparound misorders the out-of-order buffer |
| 4.2 | Skip a gap after 1 MiB or 2 s | **ACK-aware**: a hole the receiver has acknowledged (delivered, but not captured) is skipped after 1 MiB / 2 s, up to the acknowledged point only; a hole it has not acknowledged waits for the retransmission (up to 60 s or 32 MiB buffered); without visible ACKs (one-directional capture) the 1 MiB / 2 s rule applies. An ACK is applied before its packet's payload | Found in a live capture: a lossy link's retransmissions took 3.4 s, and the 2 s rule declared a gap in a capture that was complete |
| 4.2 | — | A closed stream lingers 60 s (packet time) as a tombstone that swallows late segments; only a SYN reopens the 4-tuple | Otherwise a retransmission after FIN starts a bogus mid-stream association |
| 4.3 | All PDUs through `read_pdu` | `read_pdu` for A-ASSOCIATE-RQ/AC; P-DATA PDVs, RJ, release and abort decoded by hand | The PDV walk was kept as the inventory (§2.3) says; RJ/abort keep their raw codes even when `dicom-ul` has no enum value for them |
| 4.3 / R1 | Verify leniency | **`read_pdu` rejects a whole A-ASSOCIATE-RQ/AC that contains any unknown variable item.** The lenient item walk is implemented as fallback and sets `lenient_note` instead of losing the contexts | Real-world peers do send private items |
| 4.3 | Desync after a gap only | Also `EventKind::ProtocolError` when a synced direction meets an invalid header (or a malformed PDV); framing then rescans. `Desync` carries `bytes_discarded` as well | A peer bug must be visible, not silently skipped |
| 4.3 | Resync on "a plausible header" | Resync looks into the body too: P-DATA needs a sane first PDV (length, odd PC ID, control ≤ 3), RQ/AC protocol version bit 0, RJ/release/abort exact length and field ranges | A header check alone locks onto stray bytes |
| 4.4 | Direction `Unknown` | No `Unknown`: client = SYN sender, else A-ASSOCIATE-RQ sender, else the endpoint *not* on a DICOM port, else arbitrary with `ConnectionMeta::roles_guessed` | Request/response pairing needs two distinct directions on every connection |
| 4.5 | Spill in `TraceStore` | `DimseDissector` spills on the pipeline thread to `TraceConfig::spill_dir`, as a Part-10 file (preamble, file meta, dataset bytes as captured, written via `.part` + rename); the store counts spilled bytes for the budget | The store lives on the UI thread, which must not write files |
| 4.5 | Store creates the association from the first event | Batches carry a `ConnectionMeta` snapshot for every new/changed connection, ahead of its events; the store creates the connection from it (and from a bare event if a caller sends none) | Endpoints, mid-stream flag, gaps and close reason are transport facts the events don't carry |
| 5 | `TraceEvent::association: AssociationId` | `TraceEvent::connection: ConnectionId` (one association per TCP connection); `EventId` is the index into `TraceStore::events()` | Same identity, P4-ready name |
| 5 | `DatasetRef = InMemory \| Spilled` | `DatasetRef { storage, transfer_syntax, len, summary, parse_error }` | Summary tags for tables/filters; the bytes survive a failed parse |
| 3.2 | — | `is_capture_file(path)` / `is_capture_magic` exported for the app's file-open routing (P1) | — |

Left for later phases as planned: C-MOVE ↔ sub-association linking (P3; the
C-STORE sub-operation's Move Originator fields are already decoded), live
capture and the BPF filter builder (P2), exports (P3).

---

## 13. P1 implementation notes

| Path | Role |
|---|---|
| `src/app/trace_worker.rs` | `open_trace_file`: private spill dir (`dicom-browser-trace-<uuid>`, 0700), `TraceSession`, a forwarder thread relaying `TaskResult::TraceBatch { tab_id, batch }`; `on_trace_batch`; `handle_trace_action` (*Open in browser*, *Save as…*); DIMSE ports from `connections.toml` (address port and move port) |
| `src/ui/trace_view/` | `mod.rs` toolbar, filter, incremental filtered index; `sidebar.rs` association list; `table.rs` virtualised event table; `detail.rs` negotiation table, association parameters, DIMSE summary with request/response links, command set / dataset in the attribute viewer |
| `AttributeEditorDialog::view_dataset` | Read-only tree of a bare dataset (no file meta), used for command sets and captured datasets |
| `local_files.rs` | Capture files (by magic number) open as a trace tab from *File ▸ Open*, drag & drop, the command line and Recent; `open_captured_instance` opens a spilled instance without adding it to Recent |
| *Tools ▸ DICOM Trace ▸ Open Capture File…* | File dialog with pcap/pcapng filter; *Live Capture…* comes with P2 |

Decisions:

- The trace tab is filed under "Misc." (a capture spans patients) and
  deduplicated by file path.
- The spill directory is an `Arc<TempDirGuard>` held by the tab
  (`TabContent::Trace::_spill`) **and** by the forwarder until the pipeline has
  stopped, so it is never removed under a spill write. Closing the tab drops the
  worker's `CancelOnDrop`, which stops the pipeline. An attribute tab opened
  from a captured instance keeps its parsed object, but its file goes with the
  trace tab.
- Datasets are parsed through `dicom_trace` (`DatasetRef::load`,
  `DimseMessage::command_object`) when the user switches the detail pane to
  *Command set* / *Dataset*; `ui/` stays free of file parsing.
- The app keeps a clone of the `egui::Context` (`DicomBrowserApp::egui_ctx`)
  so a worker started without a frame at hand (drag & drop) can still request
  repaints.
- *Failures only* shows the failing events themselves (failure/warning
  statuses, rejections, aborts, gaps, decoding problems, rejected contexts);
  the detail pane links each response to its request.
- C-MOVE sub-association nesting and connection-name tags remain P3.

---

## 14. P2 implementation notes

Crate (`crates/dicom-trace/src/source/`):

| Path | Role |
|---|---|
| `live/ffi.rs` | The only `unsafe` module (the crate is `#![deny(unsafe_code)]`). `PcapLib` (load, symbols, `pcap_init` UTF-8, `interfaces`, `check_filter` on a dead handle, `open`), `PcapHandle` (`Send`, not `Sync`; poll-based read on unix, read timeout on Windows; `stats`; close on drop). Layout and `sockaddr` tests per target; a load/list/compile test that is a no-op without libpcap |
| `live/mod.rs` | `library()` (success cached in a `OnceLock`, failures retried after 5 s), `probe()` → `LiveAvailability`, `rights_hint`/`setcap_command` (plan-66: `rights_command() -> Option<String>`), `build_filter`, `parse_ports`, `check_filter`, activation error mapping, and `LiveSource` (opens the interface **on its capture thread**, bounded channel of 8192 packets, counts our drops and `pcap_stats` kernel/interface drops) |
| `mod.rs` | `PacketSource::next() -> Next { Packet, Idle, End }` and `dropped()`: a quiet interface yields `Idle` every 100 ms, so *Stop* and batching stay responsive |

App: *Tools ▸ DICOM Trace ▸ Live Capture…* (gated by the startup probe,
re-probed when the Tools menu opens, at most every 5 s), a live trace tab with
the setup bar (`ui/trace_view/live.rs`): interface picker, hosts, ports, the
generated filter with *Edit* and inline validation, Start/Stop, the
`NeedsRights` guidance with *Copy command* and *Check again*. The fields
persist as `AppSettings::trace_live`. Opening the interface happens on the
forwarder thread; failures come back as `TaskResult::TraceLiveFailed` with
the actionable message. *Stop* drops the worker's `CancelOnDrop`; the
forwarder then asks the pipeline to stop (`TraceHandle::request_stop`) and
keeps relaying until the final batch, so streams are flushed. A running
capture keeps the table scrolled to the newest row. *Start new capture* in a
stopped tab clears it and uses a fresh spill directory. A capture file given
on the command line now opens as a trace tab too.

Verified on Linux without root: in a user+network namespace (`unshare -rn`,
which grants `CAP_NET_RAW` on a private loopback) `trace_dump --live lo` and
the `#[ignore]`d `tests/live_e2e.rs` capture and decode dcmtk echo/store
sessions. The Windows code paths (`GetSystemDirectoryW`, `load_with_flags`,
the 32-bit `timeval`, the long `pcap_stat`) compile and pass clippy for
`x86_64-pc-windows-gnu`; running them needs a Windows machine with Npcap.

Differences from §6:

- The plan's `LiveSource` holds a separate raw-packet spill for pcapng export;
  that comes with the exports (P3).
- Opening rights on Windows can't be probed; an admin-only Npcap surfaces at
  *Start* with the §6.1.3 message.
- Budget: reaching it stops the capture (the store refuses further events and
  the app drops the worker), as for files.

---

## 15. P3 implementation notes

Crate (`crates/dicom-trace`):

| Path | Role |
|---|---|
| `store.rs` | C-MOVE ↔ sub-association linking: `Association::move_parent` (`MoveLink { tx, confirmed }`), `Transaction::{move_destination, sub_associations}`, `move_parent()`, `with_sub_associations()`; `negotiation()` (RQ/AC joined by PC-ID, shared by the detail pane and the report) |
| `stats.rs` | `statistics(store)`: per association (duration, ops, bytes each way, throughput), per operation (requests, answered, failed, warnings, dataset bytes, RTT min/median/max), final-status histogram per operation |
| `export.rs` | `events_csv`, `find_results_csv` (one row per match, one column per returned attribute), `association_report` (text), `PacketSelector` + `export_pcapng`, `captured_instances` + `save_instances` |
| `pcapng.rs` | `PcapNgSink`: pcapng writer with one interface per link type, ns timestamps (`if_tsresol` 9) |
| `peers.rs` | `KnownPeer` / `peer_name`: tags an association with the configured connection its acceptor matches |
| `source/mod.rs` | `RecordingSource`: tees a live capture's packets into `capture.pcapng` in the spill directory; `PacketSource::recorded_bytes` → `PipelineStats::recorded_bytes` |
| `pipeline.rs` | `EventKind::details()` (moved from the table, so the table, CSV and report agree) |

App: *Export ▾* and an *Events / Statistics* switch in the trace toolbar
(`ui/trace_view/mod.rs`, `stats.rs`); C-MOVE nesting and `[connection]` tags
in the association list; *Sub-operation of C-MOVE #n* in the detail header and
the sub-association links on C-MOVE requests/responses; *Send to* on a C-STORE
instance and *Send n instances to* in the export menu. `trace_worker.rs` asks
for the destination (rfd), builds text exports on the UI thread (the store
lives there), and writes, copies, exports packets and sends on a worker
thread that reports through `TaskResult::TraceStatus`; each job holds the
spill directory until it is done.

Decisions and differences from the text above:

| § | Plan | Implemented | Why |
|---|---|---|---|
| 4.5 | Sub-association: *calling* AE = Move Destination | **Called** AE = Move Destination, opened while the C-MOVE is pending (another connection, request earlier). Among several candidates, the one whose association was called on the AE that now calls (the move SCP) wins, then the latest. A C-STORE-RQ with Move Originator Message ID (and AE) confirms or corrects the link | The move SCP opens the sub-association *towards* the destination, so the destination is the acceptor |
| 7 | — | Export scope is the selected association **plus its C-MOVE sub-associations** (all associations without a selection) | The instances of a C-MOVE arrive on the sub-association |
| 8 | pcapng of "the packets that made up" the associations | Packets are selected by address pair and time window: from a connection's opening until the next connection on the same pair opened (late ACKs after the close stay with it). File tabs re-read the input; live tabs read their recording | The reassembler's stream identity is not kept per packet; the window reproduces it |
| 8 | .dcm via `FileMetaTableBuilder` + `write_atomic` | Spilled instances (already Part-10 with file meta) are copied; in-memory ones get `DatasetRef::load_file`'s meta. Both via `.part` + rename, named `<SOP Instance UID>.dcm`, numbered on collision | `write_atomic` is an app function; the crate keeps its own atomic write |
| 8 | Text report | Never includes user identity values (only their type) | R4 |
| 4.5 | Budget: 1 GiB spilled | The byte budget counts the raw packet recording too | Both are disk used by the session |
| 7 | Connection-name tags for "AE/host pairs" | Port and called AE title must match; the host only when it is an IP literal or `localhost` (no DNS on the UI thread). Without a captured AE title the host must match. The browser's own move SCP (`move_aet`/`move_port`) is tagged `<name>: move SCP` | — |
| P3 | *Send captured instance to connection* via `store_instance_object` | Via `store_shard`, one batch per SOP class and transfer syntax, proposing the captured transfer syntax | One association per batch instead of one per instance on DIMSE |

The *Statistics* view is computed from the store on demand and cached until
the event or packet count changes.

---

## 16. P4 implementation notes

Crate (`crates/dicom-trace`, new dependencies `httparse`, `flate2`,
`dicom-json`, `serde_json`):

| Path | Role |
|---|---|
| `http/mod.rs` | `HttpDissector`: heads via `httparse`, bodies framed by `Content-Length`, `chunked` (extensions, trailers) or the close; 1xx interim responses, `HEAD`/204/304 without body, 101 / successful `CONNECT` end decoding; pairing in order; gap and resync handling; `request_line` / `status_line` for detection |
| `http/body.rs` | Content coding (gzip, deflate; others are reported), `MediaType`, the streaming `multipart/related` splitter, Part-10 instances (meta read, dataset parsed for the summary, spilled as received via `Spill::write_part10`), DICOM JSON detection and parsing (`dicom-json`, arrays split by hand), STOW-RS outcome |
| `http/classify.rs` | `WebService` (QIDO-RS per level, WADO-RS instances / metadata / rendered / thumbnail / frames / bulk data, STOW-RS, WADO-URI, other) and the path UIDs (`WebResource`); the resource path starts at the first `studies`/`series`/`instances` segment, so any base path works |
| `model.rs` | `Protocol` on `ConnectionMeta`; `EventKind::HttpRequest` / `HttpResponse`; `HttpBody` / `BodyContent` / `BodyPart`; `StowOutcome`; `Operation { Dimse, Http }` |
| `store.rs` | `ConnectionBody::Http(HttpSession)` (Host, User-Agent, Server, desynced); `Connection::association()` is now `Option`, `Connection::label()` / `desynced()`; HTTP transactions keyed by position; `Transaction::{op: Operation, message_id: u32, final_category}` |
| `describe.rs` | `describe_http_status` (DICOMweb meaning per service), `describe_http_response` (2xx with a `Warning` header or STOW failures → warning), `is_credential_header` |
| `export.rs` | `query_results_csv` (was `find_results_csv`; C-FIND and QIDO-RS rows, `operation` column), `connection_report` (was `association_report`; HTTP report without credential values), DICOMweb instances in `captured_instances` |
| `tests/http.rs` | Synthetic HTTP: chunked DICOM JSON, gzip, multipart STOW with `100-continue` and a partial failure, pipelining, a chunked response cut by a gap, a length-framed body across a gap, a mid-stream join, plain HTTP on an arbitrary port |

App: the trace tab lists HTTP connections next to associations
(`#4 HTTP host`); the table shows HTTP status, request number and RTT; the
detail pane shows request line / status with its DICOMweb meaning, the body,
multipart parts, the STOW-RS outcome, request/response links and the
headers (credentials masked, *Reveal* checkbox). A *Body* view shows DICOM
JSON datasets and instances in the attribute viewer (item picker for several)
and text bodies; DICOMweb instances get *Open in browser*, *Save as…* and
*Send to*. Plain-HTTP DICOMweb connections from `connections.toml` tag the
connections they reached, and add their ports to the mid-stream ports and
to the live capture's default ports (with 80, 8080, 8042).

**HTTP is listed by study, not by connection.** The browser's DICOMweb
client (`reqwest`, pooled keep-alive) sends every study's requests over the
same few connections and opens extra ones in parallel for a series
retrieve, so one TCP connection mixes patients and one study spans several
connections. `TraceStore::web_studies()` therefore files HTTP traffic by
study: a request by the study UID in its path (else the one study its body
names, for STOW-RS to `…/studies`), a response with its request (an early
one when its request arrives), a capture gap or protocol error with its
connection's latest request; requests naming no study go to *Searches and
other requests*. Labels come from what the bodies say (`HttpBody::studies`:
patient name and ID, modalities from QIDO-RS results, metadata and
instances). The list shows one entry per study (requests, failures, how many
connections), with an *HTTP by Study | Connection* toggle (default Study)
for transport problems; associations are unchanged. A selected study's
table shows its events from all connections with a *Connection* column; the
exports (`export::Scope::Events`, `study_report`) follow the selection, and
its packet export takes the connections that carried it. Pairing stays per
connection, as HTTP/1.1 requires.

Decisions and differences from the text above:

| § | Plan | Implemented | Why |
|---|---|---|---|
| 5 | `EventKind::Http(HttpExchange)` | A request event and a response event, paired by the store like DIMSE | The table shows both directions with their own times; a hanging request is visible before it is answered |
| 4.4 | HTTP request line after the DIMSE port fallback | Detection order: TLS, A-ASSOCIATE-RQ, HTTP request line **or status line**, then the DIMSE ports, then the HTTP ports (mid-stream join, resync on the next start line) | Content beats ports; a status line identifies a capture that missed the request side |
| 4.6 | Pair in order | Pair in order, but a response never pairs with a request that started after it | Joined mid-stream, the first responses answer requests that are not in the capture |
| 4.6 | — | A response decoded before its request completed (`Expect: 100-continue`, early error during an upload) is attached when the request arrives | The request event is emitted once complete |
| 4.6 | Split multipart, spill `application/dicom` parts | Split **while the body streams**: only one part is in memory; bodies and parts above 256 MiB are counted, not decoded. Encoded (gzip) bodies are buffered, decoded, then split | A WADO-RS series retrieve is often larger than memory should hold |
| 4.6 | Response cut by a gap | A `Content-Length` (or close-delimited) body stays in sync: it is marked incomplete and the next message decodes; complete multipart parts are kept. Other gaps end the message and resync on the next start line | Length framing still says where the next message starts |
| 4.6 | DICOM XML as text | As planned; plain JSON, HTML error pages and other text too (first 4 MiB) | — |
| 4.6 | Credentials masked | Masked in the UI, never in the report or CSV (which carry no headers) | R4 |

Verified against the DICOM Gateway (archive mode,
`http://localhost:5136/dicomweb`) with curl through a recording proxy
(the session had no capture rights, so the TCP segmentation of that pcap is
synthetic; the HTTP content is the gateway's): QIDO-RS at all three levels,
WADO-RS metadata and three series retrieves (multipart, up to 19 MB) on one
keep-alive connection plus a second one, and the gateway's 404 for root-level
`/series` all decode, pair and parse (`TRACE_TEST_PCAP` now also checks HTTP
bodies). Not exercised against a real server: STOW-RS (it would write to the
archive) and gzip (the gateway does not compress); both are in the synthetic
tests.

