//! WADO-RS instance retrieval, as Part-10 or as DICOM JSON plus bulk data.

use std::time::Instant;

use dicom_object::{DefaultDicomObject, OpenFileOptions, file::ReadPreamble};
use log::{debug, error};
use serde_json::Value;

use super::DicomwebBackend;
use super::http::{error_chain, read_body_streaming, reqwest_error_chain};
use super::json::{self, first_multipart_body, multipart_parts};
use super::json_instance::{self, BulkPart, BulkRef, BulkValue};
use crate::backend::{BackendError, InstanceTransfer};
use crate::config::InstanceEncoding;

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
            InstanceEncoding::Part10 => {
                // The whole instance comes over the wire; bounding the *parse*
                // at `stop_tag` still avoids decoding and allocating the heavy
                // trailing payload (e.g. RT Dose pixel data).
                let bytes = self.fetch_instance_bytes(
                    study_instance_uid,
                    series_instance_uid,
                    sop_instance_uid,
                    transfer,
                )?;
                let mut opts = OpenFileOptions::new().read_preamble(ReadPreamble::Auto);
                if let Some(tag) = stop_tag {
                    opts = opts.read_until(tag);
                }
                opts.from_reader(std::io::Cursor::new(bytes))
                    .map_err(|e| BackendError(format!("Failed to parse DICOM: {e}")))
            }
            InstanceEncoding::Json => self.fetch_instance_json(
                study_instance_uid,
                series_instance_uid,
                sop_instance_uid,
                stop_tag,
                transfer,
            ),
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
            .send()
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
            .send()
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
    ) -> Result<impl AsRef<[u8]> + use<>, BackendError> {
        let suffix = format!(
            "studies/{study_instance_uid}/series/{series_instance_uid}/instances/{sop_instance_uid}"
        );
        let url = self.endpoint(&suffix);
        debug!("WADO-RS GET {url}");

        let started = Instant::now();
        let resp = self
            .client
            .get(url.clone())
            .header("Accept", "application/dicom")
            .send()
            .map_err(|e| {
                let detail = reqwest_error_chain(&e);
                error!("WADO-RS request failed for {url}: {detail}");
                BackendError(format!("WADO-RS request failed for {url}: {detail}"))
            })?;

        let resp = self.wado_check_status(&url, resp)?;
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

#[cfg(test)]
mod tests {
    use super::is_encoding_refusal;
    use crate::backend::BackendError;
    use crate::backend::dicomweb::tests::unreachable_backend;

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
}
