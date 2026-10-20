//! HTTP/1.1 dissector for DICOMweb over plain HTTP (plan-65 §4.6).
//!
//! Per direction: the message head is parsed with `httparse`, the body is
//! framed by `Content-Length`, `chunked` or the connection close, and
//! decoded into [`HttpBody`]. Responses are paired with requests in order
//! (HTTP/1.1 has no multiplexing; pipelining keeps the order). After a
//! capture gap or a malformed head the direction rescans for the next start
//! line, as the DIMSE dissector does for PDU headers.

mod body;
mod classify;

use std::collections::VecDeque;
use std::time::SystemTime;

use crate::dimse::Out;
use crate::model::{
    BodyContent, Direction, EventKind, HttpBody, HttpRequest, HttpResponse, WebResource,
    WebService, header,
};
use crate::spill::Spill;

pub(crate) use self::body::parse_dicom_json;
use self::body::{BODY_KEEP_MAX, MediaType, Multipart, decode_content, decode_single, find};

/// Largest message head accepted.
const HEAD_MAX: usize = 64 << 10;
/// Longest request line that detection waits for.
pub(crate) const LINE_MAX: usize = 8 << 10;

const METHODS: [&str; 9] = [
    "GET", "POST", "PUT", "DELETE", "HEAD", "OPTIONS", "PATCH", "TRACE", "CONNECT",
];

/// Whether `b` starts with an HTTP/1.x request line: `Some(true)` yes,
/// `None` not enough bytes yet.
pub(crate) fn request_line(b: &[u8]) -> Option<bool> {
    let mut method = false;
    for m in METHODS {
        let token = m.as_bytes();
        if b.len() <= token.len() {
            if token.starts_with(b) {
                return None;
            }
        } else if b.starts_with(token) && b[token.len()] == b' ' {
            method = true;
            break;
        }
    }
    if !method {
        return Some(false);
    }
    match find(b, b"\n") {
        Some(end) => {
            let line = b[..end].strip_suffix(b"\r").unwrap_or(&b[..end]);
            Some(line.ends_with(b" HTTP/1.1") || line.ends_with(b" HTTP/1.0"))
        }
        None if b.len() < LINE_MAX => None,
        None => Some(false),
    }
}

/// Whether `b` starts with an HTTP/1.x status line (`HTTP/1.1 200`).
pub(crate) fn status_line(b: &[u8]) -> Option<bool> {
    const PATTERN: &[u8] = b"HTTP/1.x ddd";
    for (i, &p) in PATTERN.iter().enumerate() {
        // Not enough bytes yet: undecided.
        let &c = b.get(i)?;
        let ok = match p {
            b'x' => c == b'0' || c == b'1',
            b'd' => c.is_ascii_digit(),
            _ => c == p,
        };
        if !ok {
            return Some(false);
        }
    }
    Some(true)
}

pub(crate) fn owned_headers(hs: &[httparse::Header<'_>]) -> Vec<(String, String)> {
    hs.iter()
        .map(|h| {
            (
                h.name.to_owned(),
                String::from_utf8_lossy(h.value).trim().to_owned(),
            )
        })
        .collect()
}

/// A request whose final response has not started yet.
struct Awaiting {
    seq: u32,
    method: String,
    service: WebService,
    started: SystemTime,
}

enum Head {
    Request {
        seq: u32,
        method: String,
        target: String,
        version: String,
        headers: Vec<(String, String)>,
        service: WebService,
        resource: WebResource,
    },
    Response {
        seq: Option<u32>,
        status: u16,
        reason: String,
        version: String,
        headers: Vec<(String, String)>,
        service: WebService,
    },
}

impl Head {
    fn headers(&self) -> &[(String, String)] {
        match self {
            Head::Request { headers, .. } | Head::Response { headers, .. } => headers,
        }
    }
}

enum Framing {
    Empty,
    Length(u64),
    Chunked(Chunk),
    /// A response without length: it ends with the connection.
    UntilClose,
}

enum Chunk {
    Size,
    Data(u64),
    /// The CRLF after a chunk's data.
    DataEnd,
    Trailer,
}

enum Sink {
    Buffer {
        bytes: Vec<u8>,
        overflow: bool,
    },
    Multipart(Box<Multipart>),
    /// The body lost bytes; only its length is counted.
    Discard,
}

/// A message whose head has been parsed.
struct Partial {
    started: SystemTime,
    head: Head,
    framing: Framing,
    sink: Sink,
    wire_len: u64,
    problem: Option<String>,
    /// 101 or a successful CONNECT: what follows is not HTTP/1.1.
    switches_protocol: bool,
}

#[derive(Default)]
struct Side {
    buf: Vec<u8>,
    /// When the oldest byte in `buf` arrived.
    buf_ts: Option<SystemTime>,
    /// The next byte starts a message (or continues `msg`).
    synced: bool,
    msg: Option<Partial>,
}

enum Step {
    NeedMore,
    Done,
    Error(String),
}

pub(crate) struct HttpDissector {
    /// Indexed by [`Direction::index`]: requests, then responses.
    sides: [Side; 2],
    awaiting: VecDeque<Awaiting>,
    next_seq: u32,
    /// After a protocol switch nothing more is decoded.
    upgraded: bool,
}

impl HttpDissector {
    pub fn new() -> Self {
        Self {
            sides: Default::default(),
            awaiting: VecDeque::new(),
            next_seq: 0,
            upgraded: false,
        }
    }

    pub fn on_data(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        data: &[u8],
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        if self.upgraded {
            return;
        }
        let side = &mut self.sides[dir.index()];
        if side.buf.is_empty() {
            side.buf_ts = Some(ts);
        }
        side.buf.extend_from_slice(data);
        self.process(dir, ts, spill, out);
    }

    fn process(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        let i = dir.index();
        loop {
            if self.upgraded {
                for s in &mut self.sides {
                    s.buf.clear();
                }
                return;
            }
            if !self.sides[i].synced && !resync(&mut self.sides[i], dir) {
                return;
            }
            if self.sides[i].msg.is_none() {
                if self.sides[i].buf.is_empty() {
                    return;
                }
                match self.parse_head(dir, ts) {
                    Step::Done => {}
                    Step::NeedMore => return,
                    Step::Error(message) => {
                        out.push((ts, dir, EventKind::ProtocolError { message }));
                        let side = &mut self.sides[i];
                        side.synced = false;
                        side.buf.drain(..1);
                        continue;
                    }
                }
            }
            match self.feed_body(dir, spill) {
                Step::NeedMore => return,
                Step::Done => self.finish(dir, ts, None, spill, out),
                Step::Error(message) => {
                    self.finish(dir, ts, Some(message.clone()), spill, out);
                    out.push((ts, dir, EventKind::ProtocolError { message }));
                    self.sides[i].synced = false;
                }
            }
        }
    }

    fn parse_head(&mut self, dir: Direction, ts: SystemTime) -> Step {
        let i = dir.index();
        let started = self.sides[i].buf_ts.unwrap_or(ts);
        let mut hs = [httparse::EMPTY_HEADER; 128];
        let buf = &self.sides[i].buf;
        let (len, head) = match dir {
            Direction::ClientToServer => {
                let mut req = httparse::Request::new(&mut hs);
                match req.parse(buf) {
                    Ok(httparse::Status::Complete(n)) => {
                        let method = req.method.unwrap_or_default().to_owned();
                        let target = req.path.unwrap_or_default().to_owned();
                        let (service, resource) = classify::classify(&method, &target);
                        let seq = self.next_seq;
                        self.next_seq += 1;
                        (
                            n,
                            Head::Request {
                                seq,
                                method,
                                target,
                                version: format!("HTTP/1.{}", req.version.unwrap_or(1)),
                                headers: owned_headers(req.headers),
                                service,
                                resource,
                            },
                        )
                    }
                    Ok(httparse::Status::Partial) if buf.len() > HEAD_MAX => {
                        return Step::Error("request head larger than 64 KiB".to_owned());
                    }
                    Ok(httparse::Status::Partial) => return Step::NeedMore,
                    Err(e) => return Step::Error(format!("invalid HTTP request head: {e}")),
                }
            }
            Direction::ServerToClient => {
                let mut resp = httparse::Response::new(&mut hs);
                let parsed = httparse::ParserConfig::default()
                    .allow_obsolete_multiline_headers_in_responses(true)
                    .allow_spaces_after_header_name_in_responses(true)
                    .parse_response(&mut resp, buf);
                match parsed {
                    Ok(httparse::Status::Complete(n)) => {
                        let status = resp.code.unwrap_or_default();
                        // The oldest request that started before this
                        // response answers it; without one (joined
                        // mid-stream) the request is not in the capture.
                        let matched = self
                            .awaiting
                            .front()
                            .filter(|a| a.started <= started)
                            .map(|a| (a.seq, a.method.clone(), a.service));
                        let interim = (100..200).contains(&status) && status != 101;
                        if matched.is_some() && !interim {
                            self.awaiting.pop_front();
                        }
                        let (seq, method, service) = match matched {
                            Some((seq, m, s)) => (Some(seq), Some(m), s),
                            None => (None, None, WebService::Other),
                        };
                        let head = Head::Response {
                            seq,
                            status,
                            reason: resp.reason.unwrap_or_default().to_owned(),
                            version: format!("HTTP/1.{}", resp.version.unwrap_or(1)),
                            headers: owned_headers(resp.headers),
                            service,
                        };
                        let method = method.unwrap_or_default();
                        let connect_ok =
                            method.eq_ignore_ascii_case("CONNECT") && (200..300).contains(&status);
                        let no_body = method.eq_ignore_ascii_case("HEAD")
                            || interim
                            || matches!(status, 101 | 204 | 304)
                            || connect_ok;
                        let switches = status == 101 || connect_ok;
                        return self.start(dir, ts, started, n, head, no_body, switches);
                    }
                    Ok(httparse::Status::Partial) if buf.len() > HEAD_MAX => {
                        return Step::Error("response head larger than 64 KiB".to_owned());
                    }
                    Ok(httparse::Status::Partial) => return Step::NeedMore,
                    Err(e) => return Step::Error(format!("invalid HTTP response head: {e}")),
                }
            }
        };
        let awaiting = match &head {
            Head::Request {
                seq,
                method,
                service,
                ..
            } => Some(Awaiting {
                seq: *seq,
                method: method.clone(),
                service: *service,
                started,
            }),
            Head::Response { .. } => None,
        };
        let step = self.start(dir, ts, started, len, head, false, false);
        if matches!(step, Step::Done) {
            self.awaiting.extend(awaiting);
        }
        step
    }

    /// Begins the body of a message whose head took `len` bytes.
    #[allow(clippy::too_many_arguments)]
    fn start(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        started: SystemTime,
        len: usize,
        head: Head,
        no_body: bool,
        switches_protocol: bool,
    ) -> Step {
        let headers = head.headers();
        let transfer = header(headers, "transfer-encoding").unwrap_or("");
        let chunked = transfer
            .rsplit(',')
            .next()
            .is_some_and(|c| c.trim().eq_ignore_ascii_case("chunked"));
        let framing = if no_body {
            Framing::Empty
        } else if chunked {
            Framing::Chunked(Chunk::Size)
        } else if let Some(v) = header(headers, "content-length") {
            match v.trim().parse::<u64>() {
                Ok(0) => Framing::Empty,
                Ok(n) => Framing::Length(n),
                Err(_) => return Step::Error(format!("invalid Content-Length \"{v}\"")),
            }
        } else if matches!(head, Head::Response { .. }) {
            Framing::UntilClose
        } else {
            Framing::Empty
        };
        let sink = match (&framing, content_coding(headers)) {
            (Framing::Empty, _) => Sink::Discard,
            (_, Some(_)) => Sink::Buffer {
                bytes: Vec::new(),
                overflow: false,
            },
            (_, None) => {
                let media = header(headers, "content-type").map(MediaType::parse);
                match media
                    .as_ref()
                    .filter(|m| m.essence.starts_with("multipart/"))
                {
                    Some(m) if m.param("boundary").is_some() => {
                        Sink::Multipart(Box::new(Multipart::new(
                            m.param("boundary").unwrap(),
                            m.param("type").map(str::to_owned),
                        )))
                    }
                    _ => Sink::Buffer {
                        bytes: Vec::new(),
                        overflow: false,
                    },
                }
            }
        };
        let side = &mut self.sides[dir.index()];
        side.buf.drain(..len);
        side.buf_ts = Some(ts);
        side.msg = Some(Partial {
            started,
            head,
            framing,
            sink,
            wire_len: 0,
            problem: None,
            switches_protocol,
        });
        Step::Done
    }

    /// Moves body bytes from the buffer into the sink.
    fn feed_body(&mut self, dir: Direction, spill: &mut Option<Spill>) -> Step {
        let side = &mut self.sides[dir.index()];
        let Some(msg) = side.msg.as_mut() else {
            return Step::NeedMore;
        };
        loop {
            match &mut msg.framing {
                Framing::Empty => return Step::Done,
                Framing::UntilClose => {
                    let data = std::mem::take(&mut side.buf);
                    push(msg, &data, spill);
                    return Step::NeedMore;
                }
                Framing::Length(remaining) => {
                    let take = (*remaining).min(side.buf.len() as u64) as usize;
                    *remaining -= take as u64;
                    let done = *remaining == 0;
                    let data: Vec<u8> = side.buf.drain(..take).collect();
                    push(msg, &data, spill);
                    return if done { Step::Done } else { Step::NeedMore };
                }
                Framing::Chunked(chunk) => match chunk {
                    Chunk::Size | Chunk::Trailer => {
                        let Some(end) = find(&side.buf, b"\n") else {
                            if side.buf.len() > 4096 {
                                return Step::Error("chunk size line too long".to_owned());
                            }
                            return Step::NeedMore;
                        };
                        let line: Vec<u8> = side.buf.drain(..end + 1).collect();
                        let line = String::from_utf8_lossy(&line);
                        let line = line.trim();
                        if matches!(chunk, Chunk::Trailer) {
                            if line.is_empty() {
                                return Step::Done;
                            }
                            continue;
                        }
                        let size = line.split(';').next().unwrap_or("").trim();
                        match u64::from_str_radix(size, 16) {
                            Ok(0) => *chunk = Chunk::Trailer,
                            Ok(n) => *chunk = Chunk::Data(n),
                            Err(_) => {
                                return Step::Error(format!("invalid chunk size \"{size}\""));
                            }
                        }
                    }
                    Chunk::Data(remaining) => {
                        let take = (*remaining).min(side.buf.len() as u64) as usize;
                        *remaining -= take as u64;
                        if *remaining == 0 {
                            *chunk = Chunk::DataEnd;
                        }
                        let data: Vec<u8> = side.buf.drain(..take).collect();
                        push(msg, &data, spill);
                        if take == 0 {
                            return Step::NeedMore;
                        }
                    }
                    Chunk::DataEnd => {
                        if side.buf.starts_with(b"\r\n") {
                            side.buf.drain(..2);
                        } else if side.buf.starts_with(b"\n") {
                            side.buf.drain(..1);
                        } else if side.buf.len() < 2 {
                            return Step::NeedMore;
                        } else {
                            return Step::Error("chunk data not followed by CRLF".to_owned());
                        }
                        *chunk = Chunk::Size;
                    }
                },
            }
        }
    }

    /// Emits the message in progress on `dir`.
    fn finish(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        problem: Option<String>,
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        let side = &mut self.sides[dir.index()];
        if !side.buf.is_empty() {
            side.buf_ts = Some(ts);
        }
        let Some(mut msg) = side.msg.take() else {
            return;
        };
        if let Some(p) = problem {
            msg.problem.get_or_insert(p);
        }
        if msg.switches_protocol {
            self.upgraded = true;
        }
        let mut body = body_of(&mut msg, spill);
        body.studies = body::studies_of(&body);
        let kind = match msg.head {
            Head::Request {
                seq,
                method,
                target,
                version,
                headers,
                service,
                resource,
            } => EventKind::HttpRequest(Box::new(HttpRequest {
                seq,
                method,
                target,
                version,
                headers,
                service,
                resource,
                body,
                completed: ts,
            })),
            Head::Response {
                seq,
                status,
                reason,
                version,
                headers,
                service,
            } => {
                let stow = (service == WebService::Stow)
                    .then(|| body::stow_outcome(&body.content))
                    .flatten();
                EventKind::HttpResponse(Box::new(HttpResponse {
                    seq,
                    status,
                    reason,
                    version,
                    headers,
                    service,
                    body,
                    completed: ts,
                    stow,
                }))
            }
        };
        out.push((msg.started, dir, kind));
    }

    /// Bytes of `dir` were lost. A body of known length (or one that runs
    /// to the close) stays in sync and is only marked incomplete; otherwise
    /// the message ends here and the direction rescans.
    pub fn on_gap(
        &mut self,
        dir: Direction,
        ts: SystemTime,
        bytes_missing: u64,
        spill: &mut Option<Spill>,
        out: &mut Out,
    ) {
        let why = format!("{bytes_missing} bytes missing from the capture");
        let side = &mut self.sides[dir.index()];
        if let Some(msg) = side.msg.as_mut()
            && side.buf.is_empty()
        {
            let stays_synced = match &mut msg.framing {
                Framing::Length(remaining) if bytes_missing <= *remaining => {
                    *remaining -= bytes_missing;
                    true
                }
                Framing::UntilClose => true,
                _ => false,
            };
            if stays_synced {
                msg.wire_len += bytes_missing;
                cut(msg, &why, spill);
                let done = matches!(msg.framing, Framing::Length(0));
                if done {
                    self.finish(dir, ts, None, spill, out);
                }
                out.push((
                    ts,
                    dir,
                    EventKind::Desync {
                        bytes_missing,
                        bytes_discarded: 0,
                    },
                ));
                return;
            }
        }
        if self.sides[dir.index()].msg.is_some() {
            self.finish(
                dir,
                ts,
                Some(format!("cut by a capture gap ({why})")),
                spill,
                out,
            );
        }
        let side = &mut self.sides[dir.index()];
        let bytes_discarded = side.buf.len() as u64;
        side.buf.clear();
        side.synced = false;
        out.push((
            ts,
            dir,
            EventKind::Desync {
                bytes_missing,
                bytes_discarded,
            },
        ));
    }

    pub fn on_close(&mut self, ts: SystemTime, spill: &mut Option<Spill>, out: &mut Out) {
        for dir in [Direction::ClientToServer, Direction::ServerToClient] {
            let i = dir.index();
            let open = self.sides[i].msg.as_ref().map(|msg| {
                (!matches!(msg.framing, Framing::UntilClose))
                    .then(|| "connection closed before the message was complete".to_owned())
            });
            if let Some(problem) = open {
                self.finish(dir, ts, problem, spill, out);
            }
            let side = &mut self.sides[i];
            if side.synced && !side.buf.is_empty() && !self.upgraded {
                let message = format!(
                    "connection ended inside a message head ({} bytes)",
                    side.buf.len()
                );
                out.push((ts, dir, EventKind::ProtocolError { message }));
            }
            side.buf.clear();
        }
    }
}

/// `Content-Encoding`, plus transfer codings other than `chunked`.
fn content_coding(headers: &[(String, String)]) -> Option<String> {
    let transfer: Vec<&str> = header(headers, "transfer-encoding")
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("chunked"))
        .collect();
    let content = header(headers, "content-encoding")
        .map(str::trim)
        .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("identity"));
    let all: Vec<&str> = content.into_iter().chain(transfer).collect();
    (!all.is_empty()).then(|| all.join(", "))
}

fn push(msg: &mut Partial, data: &[u8], spill: &mut Option<Spill>) {
    msg.wire_len += data.len() as u64;
    match &mut msg.sink {
        Sink::Buffer { bytes, overflow } => {
            if *overflow {
                return;
            }
            if bytes.len() + data.len() > BODY_KEEP_MAX {
                *overflow = true;
                *bytes = Vec::new();
            } else {
                bytes.extend_from_slice(data);
            }
        }
        Sink::Multipart(m) => m.push(data, spill),
        Sink::Discard => {}
    }
}

/// The body lost bytes: stop decoding it, keep complete multipart parts.
fn cut(msg: &mut Partial, why: &str, spill: &mut Option<Spill>) {
    msg.problem.get_or_insert_with(|| why.to_owned());
    match &mut msg.sink {
        Sink::Multipart(m) => m.cut(why, spill),
        sink => *sink = Sink::Discard,
    }
}

fn body_of(msg: &mut Partial, spill: &mut Option<Spill>) -> HttpBody {
    let headers = msg.head.headers();
    let content_type = header(headers, "content-type").map(str::to_owned);
    let content_encoding = content_coding(headers);
    let mut body = HttpBody {
        content_type,
        content_encoding,
        wire_len: msg.wire_len,
        len: msg.wire_len,
        content: BodyContent::Empty,
        problem: msg.problem.clone(),
        studies: Vec::new(),
    };
    let sink = std::mem::replace(&mut msg.sink, Sink::Discard);
    match sink {
        Sink::Discard if msg.wire_len == 0 => {}
        Sink::Discard => body.content = BodyContent::Binary,
        Sink::Buffer { overflow: true, .. } => {
            body.content = BodyContent::Binary;
            body.problem
                .get_or_insert_with(|| "body larger than 256 MiB; not decoded".to_owned());
        }
        // An incomplete body would decode to garbage.
        Sink::Buffer { .. } if body.problem.is_some() => body.content = BodyContent::Binary,
        Sink::Buffer { bytes, .. } => {
            let bytes = match &body.content_encoding {
                Some(enc) => match decode_content(enc, &bytes) {
                    Ok(decoded) => decoded,
                    Err(e) => {
                        body.problem = Some(e);
                        body.content = BodyContent::Binary;
                        return body;
                    }
                },
                None => bytes,
            };
            body.len = bytes.len() as u64;
            let media = body.content_type.as_deref().map(MediaType::parse);
            match media
                .as_ref()
                .filter(|m| m.essence.starts_with("multipart/"))
            {
                Some(m) if m.param("boundary").is_some() => {
                    let mut mp = Multipart::new(
                        m.param("boundary").unwrap(),
                        m.param("type").map(str::to_owned),
                    );
                    mp.push(&bytes, spill);
                    let (parts, problem) = mp.finish(spill);
                    body.content = BodyContent::Multipart(parts);
                    body.problem = body.problem.or(problem);
                }
                _ => {
                    let (content, problem) =
                        decode_single(body.content_type.as_deref(), bytes, spill);
                    body.content = content;
                    body.problem = body.problem.or(problem);
                }
            }
        }
        Sink::Multipart(m) => {
            let (parts, problem) = m.finish(spill);
            body.content = BodyContent::Multipart(parts);
            body.problem = body.problem.or(problem);
        }
    }
    body
}

/// Discards bytes up to the next start line (request line on the client
/// side, status line on the server side). `false` = none found yet.
fn resync(side: &mut Side, dir: Direction) -> bool {
    let mut at = 0;
    loop {
        let rest = &side.buf[at..];
        let found = match dir {
            Direction::ClientToServer => request_line(rest),
            Direction::ServerToClient => status_line(rest),
        };
        match found {
            Some(true) => {
                side.buf.drain(..at);
                side.synced = true;
                return true;
            }
            None => {
                side.buf.drain(..at);
                return false;
            }
            Some(false) => match find(rest, b"\n") {
                Some(p) => at += p + 1,
                None => {
                    side.buf.clear();
                    return false;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_lines() {
        assert_eq!(request_line(b"GE"), None);
        assert_eq!(request_line(b"GET /studies HT"), None);
        assert_eq!(request_line(b"GET /studies HTTP/1.1\r\n"), Some(true));
        assert_eq!(request_line(b"POST /x HTTP/1.0\n"), Some(true));
        assert_eq!(request_line(b"GET /x SIP/2.0\r\n"), Some(false));
        assert_eq!(request_line(b"\x01\x00\x00\x00"), Some(false));
        assert_eq!(status_line(b"HTTP/1.1 20"), None);
        assert_eq!(status_line(b"HTTP/1.1 200 OK"), Some(true));
        assert_eq!(status_line(b"HTTP/2 200"), Some(false));
    }
}
