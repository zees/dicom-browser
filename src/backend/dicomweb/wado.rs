//! WADO-RS instance retrieval, as Part-10 or as DICOM JSON plus bulk data.

use crate::backend::dicomweb::http::SendTraced as _;
use std::time::Instant;

use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};
use log::{debug, error};
use serde_json::Value;

use super::DicomwebBackend;
use super::http::{MeteredBody, error_chain, read_body_streaming, reqwest_error_chain};
use super::json::{self, first_multipart_body, multipart_parts};
use super::json_instance::{self, BulkPart, BulkRef, BulkValue};
use crate::backend::{BackendError, InstanceTransfer};
use crate::config::InstanceEncoding;
use crate::dicomhelper::raw_bytes::{RawInstance, Transport};

/// Concurrent WADO-RS instance requests per batch. Bounded so a large series
/// neither oversubscribes the machine with threads nor buries the server under
/// one request per slice; the previous code had no ceiling at all.
pub(crate) const WADO_RETRIEVE_PARALLELISM: usize = 8;

/// Opens the hint `DicomwebBackend::encoding_hint` appends to a 406/415.
const ENCODING_REFUSED: &str = " — the server refused";

/// Whether `e` is the server refusing the connection's instance encoding.
pub(super) fn is_encoding_refusal(e: &BackendError) -> bool {
    e.0.contains(ENCODING_REFUSED)
}

impl DicomwebBackend {
    /// Retrieve one instance in the connection's [`InstanceEncoding`], bounded
    /// at `stop_tag` when given. Every caller gets a `DefaultDicomObject`
    /// either way.
    pub(super) fn fetch_instance_object(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        stop_tag: Option<dicom_core::Tag>,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<DefaultDicomObject, BackendError> {
        match self.encoding {
            InstanceEncoding::Part10 => match stop_tag {
                Some(tag) => self.fetch_instance_until(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                    tag,
                    transfer,
                ),
                None => {
                    let bytes = self.fetch_instance_bytes(
                        study_instance_uid,
                        series_instance_uid,
                        sop_instance_uid,
                        transfer,
                    )?;
                    parse_part10(&bytes)
                }
            },
            InstanceEncoding::Json => self.fetch_instance_json(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                stop_tag,
                transfer,
            ),
        }
    }

    /// Retrieve one whole instance and keep the Part-10 body it arrived as
    /// (plan-74): the bytes are the response's own buffer, shared, not
    /// copied. DICOM JSON has no such bytes.
    pub(super) fn fetch_instance_object_raw(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
    ) -> Result<(DefaultDicomObject, Option<RawInstance>), BackendError> {
        match self.encoding {
            InstanceEncoding::Part10 => {
                let bytes = self.fetch_instance_bytes(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                    None,
                )?;
                let obj = parse_part10(&bytes)?;
                let raw = RawInstance::received(
                    bytes,
                    Transport::DicomwebPart10,
                    obj.meta().transfer_syntax(),
                );
                Ok((obj, Some(raw)))
            }
            InstanceEncoding::Json => {
                let obj = self.fetch_instance_json(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                    None,
                    None,
                )?;
                Ok((obj, None))
            }
        }
    }

    /// Retrieve one instance as DICOM JSON metadata plus bulk data (plan-49).
    ///
    /// Bulk data past `stop_tag` is never requested, so a header-only load
    /// (RT Dose, plan scans) costs one metadata request and no pixel transfer.
    fn fetch_instance_json(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        stop_tag: Option<dicom_core::Tag>,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<DefaultDicomObject, BackendError> {
        let url = self.endpoint(&format!(
            "studies/{study_instance_uid}/series/{series_instance_uid}/instances/{sop_instance_uid}/metadata"
        ));
        debug!("WADO-RS GET {url}");
        let started = Instant::now();
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom+json")
            .send_traced("WADO-RS metadata")
            .map_err(|e| {
                let detail = reqwest_error_chain(&e);
                error!("WADO-RS request failed for {url}: {detail}");
                BackendError(format!("WADO-RS request failed for {url}: {detail}"))
            })?;
        let resp = self.wado_check_status(&url, resp)?;
        // Streamed like any body: an RTSTRUCT's contours travel inline in the
        // metadata, which can take longer than one client timeout to arrive.
        let label = format!("WADO-RS metadata sop={sop_instance_uid}");
        let body = read_body_streaming(resp, &label, transfer).map_err(|e| {
            BackendError(format!(
                "Could not read DICOM JSON metadata from {url}: {}",
                error_chain(&e)
            ))
        })?;
        let datasets = serde_json::from_slice::<Vec<Value>>(&body)
            .map_err(|e| BackendError(format!("Invalid DICOM JSON metadata from {url}: {e}")))?;
        let Some(dataset) = datasets.into_iter().next() else {
            return Err(BackendError(format!(
                "WADO-RS metadata from {url} is empty"
            )));
        };
        let prepared = json_instance::prepare_metadata(dataset)
            .map_err(|e| BackendError(format!("WADO-RS metadata from {url}: {e}")))?;
        debug!(
            "WADO-RS metadata for sop={sop_instance_uid} in {:.0} ms, {} bulk reference(s)",
            started.elapsed().as_secs_f64() * 1000.0,
            prepared.bulk.len()
        );

        let base = reqwest::Url::parse(&url)
            .map_err(|e| BackendError(format!("Invalid DICOMweb URL {url}: {e}")))?;
        let obj = json_instance::assemble(prepared, stop_tag, |bref| {
            self.fetch_bulk(&base, bref, transfer).map_err(|e| e.0)
        })
        .map_err(|e| BackendError(format!("WADO-RS sop={sop_instance_uid}: {e}")))?;
        debug!(
            "WADO-RS JSON instance sop={sop_instance_uid} assembled in {:.0} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(obj)
    }

    /// Fetch one bulk data value named by a metadata `BulkDataURI`. A relative
    /// URI resolves against the metadata request URL.
    fn fetch_bulk(
        &self,
        base: &reqwest::Url,
        bref: &BulkRef,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<BulkValue, BackendError> {
        let url = base
            .join(&bref.uri)
            .map_err(|e| BackendError(format!("Invalid BulkDataURI {}: {e}", bref.uri)))?;
        // Pixel data in whatever syntax the server holds it, so compressed
        // frames arrive compressed; any other value as plain bytes.
        let accept = if bref.is_pixel_data() {
            "multipart/related; type=\"application/octet-stream\"; transfer-syntax=*"
        } else {
            "multipart/related; type=\"application/octet-stream\""
        };
        debug!("WADO-RS GET {url} (bulk data)");
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", accept)
            .send_traced("WADO-RS bulk data")
            .map_err(|e| {
                BackendError(format!(
                    "WADO-RS bulk request failed for {url}: {}",
                    reqwest_error_chain(&e)
                ))
            })?;
        let resp = self.wado_check_status(url.as_str(), resp)?;
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let label = format!("WADO-RS bulk data {url}");
        let body = read_body_streaming(resp, &label, transfer).map_err(|e| {
            BackendError(format!(
                "Could not read bulk data from {url}: {}",
                error_chain(&e)
            ))
        })?;

        let is_multipart = content_type
            .as_deref()
            .is_some_and(|ct| json::bare_media_type(ct) == "multipart/related");
        let parts = if is_multipart {
            multipart_parts(&body, content_type.as_deref())
                .ok_or_else(|| BackendError(format!("Malformed multipart bulk data from {url}")))?
                .into_iter()
                .map(|p| BulkPart {
                    content_type: p.header(&body, "content-type").map(str::to_owned),
                    body: body.slice(p.body),
                })
                .collect()
        } else {
            vec![BulkPart { content_type, body }]
        };
        json_instance::bulk_value_from_parts(parts, bref.is_pixel_data())
            .map_err(|e| BackendError(format!("Bulk data from {url}: {e}")))
    }

    /// Pass a successful WADO-RS response through; turn anything else into an
    /// error, naming the configured encoding when the server refused it.
    fn wado_check_status(
        &self,
        url: &str,
        resp: reqwest::blocking::Response,
    ) -> Result<reqwest::blocking::Response, BackendError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().unwrap_or_default();
        error!("WADO-RS HTTP {status} for {url}: {body}");
        let hint = if status == reqwest::StatusCode::NOT_ACCEPTABLE {
            self.encoding_hint()
        } else {
            String::new()
        };
        Err(BackendError(format!(
            "WADO-RS request failed for {url}: HTTP {status} {body}{hint}"
        )))
    }

    /// Appended to a 406/415: which encoding was asked for, and where it is
    /// set. The setting is never changed on the user's behalf.
    /// [`is_encoding_refusal`] recognises an error by it.
    pub(super) fn encoding_hint(&self) -> String {
        format!(
            "{ENCODING_REFUSED} {} (this connection's \"Instance encoding\" setting is \
             \"{}\"; change it in the connection settings if the server does not support it)",
            self.encoding.media_type(),
            self.encoding.label()
        )
    }

    /// Send the Part-10 GET for one instance and check its status; the body
    /// is left unread.
    fn request_instance(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
    ) -> Result<(String, reqwest::blocking::Response), BackendError> {
        let suffix = format!(
            "studies/{study_instance_uid}/series/{series_instance_uid}/instances/{sop_instance_uid}"
        );
        let url = self.endpoint(&suffix);
        debug!("WADO-RS GET {url}");
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom")
            .send_traced("WADO-RS instance")
            .map_err(|e| {
                let detail = reqwest_error_chain(&e);
                error!("WADO-RS request failed for {url}: {detail}");
                BackendError(format!("WADO-RS request failed for {url}: {detail}"))
            })?;
        let resp = self.wado_check_status(&url, resp)?;
        Ok((url, resp))
    }

    /// Retrieve one instance as Part-10, reading the response no further than
    /// `stop_tag`.
    ///
    /// The parser pulls from the socket as it goes and stops at the stop
    /// tag's element header, so the rest of the body is never transferred:
    /// the response, and with it the connection, is dropped unread. For an
    /// RT Dose read up to Pixel Data that is a few KB instead of the whole
    /// grid. The object is exactly what parsing the full body up to
    /// `stop_tag` would give.
    ///
    /// A multipart-wrapped body (a server answering `application/dicom` with
    /// `multipart/related` anyway, as some gateways do) is streamed the same
    /// way when its part declares a `Content-Length`: the stream is cut there,
    /// so the trailing boundary never reaches the parser. Without one it is
    /// read in full, since the boundary would reach the parser whenever
    /// `stop_tag` lies past the object's last element.
    fn fetch_instance_until(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        stop_tag: dicom_core::Tag,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<DefaultDicomObject, BackendError> {
        use std::io::Read;

        let started = Instant::now();
        let (url, resp) =
            self.request_instance(study_instance_uid, series_instance_uid, sop_instance_uid)?;
        let multipart = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| json::bare_media_type(ct) == "multipart/related");
        let label = format!("WADO-RS sop={sop_instance_uid}");
        let read_err = |e: &dyn std::error::Error| {
            BackendError(format!(
                "Could not read WADO-RS response body from {url} after {:.0} s: {}",
                started.elapsed().as_secs_f64(),
                error_chain(e)
            ))
        };
        let parse = |opts: OpenFileOptions, src: &mut dyn Read| {
            opts.read_until(stop_tag)
                .from_reader(src)
                .map_err(|e| read_err(&e))
        };

        let mut body = MeteredBody::new(resp, &label, transfer);
        let mut head = Vec::with_capacity(512);
        // Grow `head` to at least `n` bytes, or to the end of the body.
        let fill = |body: &mut MeteredBody, head: &mut Vec<u8>, n: usize| {
            let want = n.saturating_sub(head.len()) as u64;
            body.take(want).read_to_end(head).map(|_| ())
        };
        fill(&mut body, &mut head, 132).map_err(|e| read_err(&e))?;

        // Where the Part-10 bytes start in `head`, and how many there are.
        let mut start = 0;
        let mut part_len = None;
        if multipart || head.starts_with(b"--") {
            let found = loop {
                if let Some(found) = json::first_part_start(&head) {
                    break Some(found);
                }
                let before = head.len();
                if before > 64 * 1024 {
                    break None;
                }
                fill(&mut body, &mut head, before + 4096).map_err(|e| read_err(&e))?;
                if head.len() == before {
                    break None;
                }
            };
            match found {
                Some((body_start, Some(len))) => {
                    start = body_start;
                    part_len = Some(len as u64);
                    body.announce(len as u64);
                }
                _ => {
                    body.read_to_end(&mut head).map_err(|e| read_err(&e))?;
                    let part = first_multipart_body(&head)
                        .map(|range| &head[range])
                        .ok_or_else(|| {
                            BackendError(format!("Malformed multipart body from {url}"))
                        })?;
                    return parse(
                        OpenFileOptions::new().read_preamble(ReadPreamble::Auto),
                        &mut std::io::Cursor::new(part),
                    );
                }
            }
            fill(&mut body, &mut head, start + 132).map_err(|e| read_err(&e))?;
        }

        // The preamble is stripped here rather than left to the parser's
        // auto-detection, which decides from a single buffer fill — and a
        // socket read can return fewer than the 132 bytes it needs to see.
        let skip = if head.get(start + 128..start + 132) == Some(b"DICM") {
            128
        } else {
            0
        };
        let prefix = &head[start + skip..];
        let src = std::io::Cursor::new(prefix).chain(&mut body);
        let mut src: Box<dyn Read> = match part_len {
            Some(len) => Box::new(src.take(len.saturating_sub(skip as u64))),
            None => Box::new(src),
        };
        let obj = parse(
            OpenFileOptions::new().read_preamble(ReadPreamble::Never),
            &mut src,
        )?;
        drop(src);
        debug!(
            "WADO-RS sop={sop_instance_uid}: read {} of {} up to {stop_tag} in {:.0} ms",
            body.received(),
            body.announced().map_or_else(
                || "an unannounced size".to_owned(),
                |n| format!("{n} bytes")
            ),
            started.elapsed().as_secs_f64() * 1000.0
        );
        Ok(obj)
    }

    /// Fetch raw Part-10 bytes for a single instance, stripping multipart wrapper if present.
    ///
    /// The bytes stay in the response's own buffer — a multipart part is a
    /// slice of it — rather than being copied out: a plan dose is ~100 MB.
    fn fetch_instance_bytes(
        &self,
        study_instance_uid: &str,
        series_instance_uid: &str,
        sop_instance_uid: &str,
        transfer: Option<&InstanceTransfer>,
    ) -> Result<bytes::Bytes, BackendError> {
        let started = Instant::now();
        let (_, resp) =
            self.request_instance(study_instance_uid, series_instance_uid, sop_instance_uid)?;
        let label = format!("WADO-RS sop={sop_instance_uid}");
        let body = read_body_streaming(resp, &label, transfer).map_err(|e| {
            BackendError(format!(
                "Could not read WADO-RS response body after {:.0} s: {}",
                started.elapsed().as_secs_f64(),
                error_chain(&e)
            ))
        })?;

        // Request sent → whole body in hand: server time plus transfer.
        debug!(
            "WADO-RS received {} bytes for sop={sop_instance_uid} in {:.0} ms",
            body.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
        if body.starts_with(b"--")
            && let Some(range) = first_multipart_body(&body)
        {
            return Ok(body.slice(range));
        }
        Ok(body)
    }
}

/// Parse a whole Part-10 body, with or without preamble.
fn parse_part10(bytes: &[u8]) -> Result<DefaultDicomObject, BackendError> {
    OpenFileOptions::new()
        .read_preamble(ReadPreamble::Auto)
        .from_reader(std::io::Cursor::new(bytes))
        .map_err(|e| BackendError(format!("Failed to parse DICOM: {e}")))
}

#[cfg(test)]
mod tests {
    use super::is_encoding_refusal;
    use crate::backend::BackendError;
    use crate::backend::dicomweb::tests::unreachable_backend;
    use dicom_dictionary_std::tags;

    /// The batch's fail-fast recognises a refusal by the hint text, so the two
    /// must not drift apart.
    #[test]
    fn encoding_hint_is_recognised_as_a_refusal() {
        let backend = unreachable_backend();
        let refused = BackendError(format!(
            "HTTP 406 Not Acceptable{}",
            backend.encoding_hint()
        ));
        assert!(is_encoding_refusal(&refused));
        assert!(!is_encoding_refusal(&BackendError(
            "WADO-RS request failed: HTTP 404 Not Found".to_owned()
        )));
    }

    // -- Part-10 read up to a stop tag ------------------------------------

    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};

    use super::DicomwebBackend;
    use crate::backend::{DicomBackend, InstanceRef, TransferMeter};
    use crate::config::DicomWebConfig;

    const GRID_BYTES: usize = 8 * 1024 * 1024;

    /// A Part-10 RT Dose: a few header attributes, then a large grid.
    fn dose_part10(preamble: bool) -> Vec<u8> {
        let obj = InMemDicomObject::from_element_iter([
            DataElement::new(
                tags::SOP_CLASS_UID,
                VR::UI,
                PrimitiveValue::from("1.2.840.10008.5.1.4.1.1.481.2"),
            ),
            DataElement::new(
                tags::SOP_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from("1.2.3.4"),
            ),
            DataElement::new(tags::DOSE_TYPE, VR::CS, PrimitiveValue::from("PHYSICAL")),
            DataElement::new(
                tags::PIXEL_DATA,
                VR::OB,
                PrimitiveValue::from(vec![7u8; GRID_BYTES]),
            ),
        ]);
        let meta = FileMetaTableBuilder::new()
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.481.2")
            .media_storage_sop_instance_uid("1.2.3.4")
            .transfer_syntax("1.2.840.10008.1.2.1")
            .build()
            .unwrap();
        let mut out = Vec::new();
        obj.with_exact_meta(meta).write_all(&mut out).unwrap();
        if !preamble {
            out.drain(..128);
        }
        out
    }

    /// Serve one response carrying `body` on a local port and return the
    /// backend URL. The server gives up quietly when the client hangs up.
    fn serve_once(body: Vec<u8>, content_type: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 4096];
            let _ = sock.read(&mut req);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            if sock.write_all(head.as_bytes()).is_err() {
                return;
            }
            for chunk in body.chunks(64 * 1024) {
                if sock.write_all(chunk).is_err() {
                    return;
                }
            }
        });
        format!("http://{addr}/dicom-web")
    }

    /// Retrieve one instance through the batch path, metered; returns the
    /// object and the bytes the client read off the socket.
    fn retrieve(url: String, stop_tag: Tag) -> (DefaultDicomObject, u64) {
        let backend = DicomwebBackend::new(DicomWebConfig::new(url));
        let meter = TransferMeter::new(1, |_| {});
        let mut got = None;
        backend
            .get_instance_objects_metered(
                &[InstanceRef::new("1.2", "1.2.3", "1.2.3.4", "")],
                Some(stop_tag),
                &meter,
                &mut |out| got = Some(out.object),
            )
            .unwrap();
        let obj = got.expect("one outcome").expect("retrieved");
        (obj, meter.snapshot().bytes)
    }

    /// The point of the exercise: a header-only read of a dose transfers its
    /// header, not its grid, and still yields every attribute before it.
    #[test]
    fn header_only_read_stops_the_transfer_at_the_stop_tag() {
        let (obj, read) = retrieve(
            serve_once(dose_part10(true), "application/dicom"),
            tags::PIXEL_DATA,
        );
        assert_eq!(
            obj.element(tags::SOP_INSTANCE_UID)
                .unwrap()
                .to_str()
                .unwrap(),
            "1.2.3.4"
        );
        assert!(obj.element_opt(tags::PIXEL_DATA).unwrap().is_none());
        assert!(
            read < 256 * 1024,
            "read {read} bytes of a {GRID_BYTES}-byte grid"
        );
    }

    #[test]
    fn stop_tag_past_the_end_reads_the_whole_object() {
        let (obj, read) = retrieve(
            serve_once(dose_part10(true), "application/dicom"),
            Tag(0x7FE0, 0x0011),
        );
        let grid = obj.element(tags::PIXEL_DATA).unwrap().to_bytes().unwrap();
        assert_eq!(grid.len(), GRID_BYTES);
        assert!(read as usize > GRID_BYTES);
    }

    /// No preamble: the body starts at "DICM".
    #[test]
    fn preambleless_body_is_read_too() {
        let (obj, _) = retrieve(
            serve_once(dose_part10(false), "application/dicom"),
            tags::PIXEL_DATA,
        );
        assert_eq!(
            obj.element(tags::SOP_INSTANCE_UID)
                .unwrap()
                .to_str()
                .unwrap(),
            "1.2.3.4"
        );
    }

    /// A server that wraps the instance in multipart anyway: read in full,
    /// so the trailing boundary never reaches the parser — even when the stop
    /// tag lies past the object's last element.
    #[test]
    fn multipart_body_falls_back_to_a_full_read() {
        let mut body = b"--XYZ\r\nContent-Type: application/dicom\r\n\r\n".to_vec();
        body.extend(dose_part10(true));
        body.extend(b"\r\n--XYZ--\r\n");
        let (obj, _) = retrieve(
            serve_once(
                body,
                "multipart/related; type=\"application/dicom\"; boundary=XYZ",
            ),
            Tag(0x7FE0, 0x0011),
        );
        let grid = obj.element(tags::PIXEL_DATA).unwrap().to_bytes().unwrap();
        assert_eq!(grid.len(), GRID_BYTES);
    }

    /// A part as a DICOMweb gateway sends it for `application/dicom`: its
    /// headers declare the part's length.
    fn gateway_multipart(part: Vec<u8>) -> Vec<u8> {
        let mut body = format!(
            "--GW\r\nContent-Type: application/dicom\r\nContent-Length: {}\r\n\r\n",
            part.len()
        )
        .into_bytes();
        body.extend(part);
        body.extend(b"\r\n--GW--\r\n");
        body
    }

    const GATEWAY_TYPE: &str = "multipart/related; type=\"application/dicom\"; boundary=GW";

    fn retrieve_raw(
        url: String,
        encoding: crate::config::InstanceEncoding,
    ) -> Option<crate::dicomhelper::raw_bytes::RawInstance> {
        let mut config = DicomWebConfig::new(url);
        config.instance_encoding = encoding;
        let (obj, raw) = DicomwebBackend::new(config)
            .get_instance_object_raw("1.2", "1.2.3", "1.2.3.4", "")
            .unwrap();
        assert_eq!(
            obj.element(tags::SOP_INSTANCE_UID)
                .unwrap()
                .to_str()
                .unwrap(),
            "1.2.3.4"
        );
        raw
    }

    /// The hex view's bytes are the body exactly as served (plan-74).
    #[test]
    fn a_part10_body_is_kept_as_served() {
        use crate::config::InstanceEncoding;
        let body = dose_part10(true);
        let raw = retrieve_raw(
            serve_once(body.clone(), "application/dicom"),
            InstanceEncoding::Part10,
        )
        .expect("bytes");
        assert_eq!(raw.full_bytes().unwrap()[..], body[..]);
        // Cut for keeping: the grid's value goes, every header stays.
        let kept = raw.into_kept();
        assert_eq!(kept.bytes.len(), body.len());
        assert_eq!(kept.bytes.gaps().len(), 1);
    }

    /// A gateway's multipart wrapper is not part of the instance.
    #[test]
    fn a_multipart_body_keeps_only_its_part() {
        use crate::config::InstanceEncoding;
        let part = dose_part10(false);
        let raw = retrieve_raw(
            serve_once(gateway_multipart(part.clone()), GATEWAY_TYPE),
            InstanceEncoding::Part10,
        )
        .expect("bytes");
        assert_eq!(raw.full_bytes().unwrap()[..], part[..]);
    }

    /// DICOM JSON never had DICOM bytes.
    #[test]
    fn dicom_json_has_no_bytes() {
        use crate::config::InstanceEncoding;
        let metadata = br#"[{
            "00080016": {"vr": "UI", "Value": ["1.2.840.10008.5.1.4.1.1.481.2"]},
            "00080018": {"vr": "UI", "Value": ["1.2.3.4"]}
        }]"#
        .to_vec();
        let raw = retrieve_raw(
            serve_once(metadata, "application/dicom+json"),
            InstanceEncoding::Json,
        );
        assert!(raw.is_none());
    }

    /// Multipart with a part length streams like a plain body: a header-only
    /// read stops at the stop tag instead of taking the grid.
    #[test]
    fn multipart_with_a_part_length_is_streamed_and_cut() {
        let (obj, read) = retrieve(
            serve_once(gateway_multipart(dose_part10(true)), GATEWAY_TYPE),
            tags::PIXEL_DATA,
        );
        assert_eq!(
            obj.element(tags::SOP_INSTANCE_UID)
                .unwrap()
                .to_str()
                .unwrap(),
            "1.2.3.4"
        );
        assert!(obj.element_opt(tags::PIXEL_DATA).unwrap().is_none());
        assert!(
            read < 256 * 1024,
            "read {read} bytes of a {GRID_BYTES}-byte grid"
        );
    }

    /// Read past the end of the part: the part length keeps the trailing
    /// boundary away from the parser.
    #[test]
    fn multipart_with_a_part_length_reads_whole_objects_cleanly() {
        let (obj, _) = retrieve(
            serve_once(gateway_multipart(dose_part10(false)), GATEWAY_TYPE),
            Tag(0x7FE0, 0x0011),
        );
        let grid = obj.element(tags::PIXEL_DATA).unwrap().to_bytes().unwrap();
        assert_eq!(grid.len(), GRID_BYTES);
    }

    /// A caller's abort stops the transfer and fails the instance.
    #[test]
    fn aborted_transfer_fails_the_instance() {
        let backend = DicomwebBackend::new(DicomWebConfig::new(serve_once(
            dose_part10(true),
            "application/dicom",
        )));
        let meter = TransferMeter::new(1, |_| {}).with_abort(|| true);
        let mut got = None;
        backend
            .get_instance_objects_metered(
                &[InstanceRef::new("1.2", "1.2.3", "1.2.3.4", "")],
                Some(Tag(0x7FE0, 0x0011)),
                &meter,
                &mut |out| got = Some(out.object),
            )
            .unwrap();
        let err = got.expect("one outcome").expect_err("aborted");
        assert!(
            err.0.contains(crate::backend::TRANSFER_ABORTED),
            "unexpected error: {err}"
        );
    }
}
