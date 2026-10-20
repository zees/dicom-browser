//! DICOMweb service of a request, by method, path and query (PS3.18 §10).

use crate::model::{QueryLevel, WadoKind, WebResource, WebService};

/// Path segments that name a resource type rather than a UID.
const KEYWORDS: [&str; 8] = [
    "studies",
    "series",
    "instances",
    "metadata",
    "rendered",
    "thumbnail",
    "frames",
    "bulkdata",
];

/// Classifies a request. The DICOMweb base path is arbitrary, so the
/// resource path starts at the first `studies`/`series`/`instances`
/// segment.
pub(crate) fn classify(method: &str, target: &str) -> (WebService, WebResource) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let get = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");
    let post = method.eq_ignore_ascii_case("POST");

    if get && let Some(resource) = wado_uri(query) {
        return (WebService::WadoUri, resource);
    }

    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut res = WebResource::default();
    let Some(start) = segs
        .iter()
        .position(|s| matches!(*s, "studies" | "series" | "instances"))
    else {
        let service = if get && segs.contains(&"bulkdata") {
            WebService::Wado(WadoKind::Bulkdata)
        } else {
            WebService::Other
        };
        return (service, res);
    };

    // `studies[/uid]/series[/uid]/instances[/uid]`, then an optional tail.
    let mut open_collection = None;
    let mut tail: Option<&str> = None;
    let mut j = start;
    while j < segs.len() {
        let level = match segs[j] {
            "studies" => QueryLevel::Studies,
            "series" => QueryLevel::Series,
            "instances" => QueryLevel::Instances,
            other => {
                tail = Some(other);
                break;
            }
        };
        match segs.get(j + 1).filter(|s| !KEYWORDS.contains(s)) {
            Some(uid) => {
                let uid = Some((*uid).to_owned());
                match level {
                    QueryLevel::Studies => res.study = uid,
                    QueryLevel::Series => res.series = uid,
                    QueryLevel::Instances => res.instance = uid,
                }
                open_collection = None;
                j += 2;
            }
            None => {
                open_collection = Some(level);
                j += 1;
            }
        }
    }

    let rest = &segs[j..];
    let service = match (tail, open_collection) {
        // `…/studies` (search, or store into a new or given study).
        (None, Some(level)) if get => WebService::Qido(level),
        (None, Some(QueryLevel::Studies)) if post => WebService::Stow,
        (None, None) if post && res.study.is_some() && res.series.is_none() => WebService::Stow,
        (None, None) if get => WebService::Wado(WadoKind::Instances),
        (Some(_), _) if get => {
            let kind = if rest.contains(&"rendered") {
                WadoKind::Rendered
            } else if rest.contains(&"thumbnail") {
                WadoKind::Thumbnail
            } else if rest.contains(&"bulkdata") {
                WadoKind::Bulkdata
            } else if rest.contains(&"frames") {
                WadoKind::Frames
            } else if rest.contains(&"metadata") {
                WadoKind::Metadata
            } else {
                return (WebService::Other, res);
            };
            WebService::Wado(kind)
        }
        _ => WebService::Other,
    };
    (service, res)
}

/// `requestType=WADO` with its UIDs (PS3.18 §9).
fn wado_uri(query: &str) -> Option<WebResource> {
    let params: Vec<(&str, &str)> = query.split('&').filter_map(|p| p.split_once('=')).collect();
    let value = |name: &str| {
        params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| (*v).to_owned())
    };
    value("requestType")
        .filter(|v| v.eq_ignore_ascii_case("WADO"))
        .map(|_| WebResource {
            study: value("studyUID"),
            series: value("seriesUID"),
            instance: value("objectUID"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(method: &str, target: &str) -> WebService {
        classify(method, target).0
    }

    #[test]
    fn services() {
        use QueryLevel::{Series, Studies};
        use WadoKind::*;
        assert_eq!(
            service("GET", "/dicom-web/studies?PatientID=X"),
            WebService::Qido(Studies)
        );
        assert_eq!(
            service("GET", "/dicom-web/series"),
            WebService::Qido(Series)
        );
        assert_eq!(
            service("GET", "/rs/studies/1.2/series/1.3/instances"),
            WebService::Qido(QueryLevel::Instances)
        );
        assert_eq!(
            service("GET", "/rs/studies/1.2"),
            WebService::Wado(Instances)
        );
        assert_eq!(
            service("GET", "/rs/studies/1.2/series/1.3/metadata"),
            WebService::Wado(Metadata)
        );
        assert_eq!(
            service("GET", "/rs/studies/1.2/series/1.3/instances/1.4/frames/1,2"),
            WebService::Wado(Frames)
        );
        assert_eq!(
            service(
                "GET",
                "/rs/studies/1.2/series/1.3/instances/1.4/frames/1/rendered"
            ),
            WebService::Wado(Rendered)
        );
        assert_eq!(
            service("GET", "/rs/studies/1.2/thumbnail?viewport=64,64"),
            WebService::Wado(Thumbnail)
        );
        assert_eq!(
            service("GET", "/rs/bulkdata/abc"),
            WebService::Wado(Bulkdata)
        );
        assert_eq!(service("POST", "/dicom-web/studies"), WebService::Stow);
        assert_eq!(service("POST", "/dicom-web/studies/1.2"), WebService::Stow);
        assert_eq!(
            service("DELETE", "/dicom-web/studies/1.2"),
            WebService::Other
        );
        assert_eq!(service("GET", "/app/index.html"), WebService::Other);
        assert_eq!(
            service(
                "GET",
                "/wado?requestType=WADO&studyUID=1&seriesUID=2&objectUID=3"
            ),
            WebService::WadoUri
        );
    }

    #[test]
    fn resources() {
        let (_, r) = classify("GET", "/rs/studies/1.2/series/1.3/instances/1.4/metadata");
        assert_eq!(r.study.as_deref(), Some("1.2"));
        assert_eq!(r.series.as_deref(), Some("1.3"));
        assert_eq!(r.instance.as_deref(), Some("1.4"));
        let (_, r) = classify("GET", "/wado?requestType=WADO&studyUID=1&objectUID=3");
        assert_eq!(r.study.as_deref(), Some("1"));
        assert_eq!(r.instance.as_deref(), Some("3"));
    }
}
