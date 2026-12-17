use super::*;

#[test]
fn the_endpoint_policy_wants_https_or_this_machine() {
    let ok = |e: &str, loopback| otlp_endpoint_policy(e, loopback).is_ok();
    assert!(ok("https://otel.site.example:4318", false));
    assert!(ok(" https://otel.site.example/otlp/ ", true));
    // Plain http only for a collector on this machine, and only for diagnostics.
    assert!(ok("http://localhost:4318", true));
    assert!(ok("http://127.0.0.1:4318", true));
    assert!(ok("http://[::1]:4318", true));
    assert!(
        !ok("http://localhost:4318", false),
        "audit allows no plain http"
    );
    assert!(!ok("http://otel.site.example:4318", true));
    assert!(!ok("http://10.0.0.5:4318", true));
    assert!(!ok("grpc://otel:4317", true));
    assert!(!ok("otel:4318", true));
    assert!(!ok("not a url", true));
}

#[test]
fn signals_go_under_the_base_path() {
    let base = Url::parse("https://otel.example:4318").unwrap();
    assert_eq!(
        signal_url(&base, "logs"),
        "https://otel.example:4318/v1/logs"
    );
    let proxied = Url::parse("https://gw.example/otlp/").unwrap();
    assert_eq!(
        signal_url(&proxied, "traces"),
        "https://gw.example/otlp/v1/traces"
    );
}

#[test]
fn the_export_never_carries_its_own_records() {
    use tracing::Level;
    let f = super::super::filter::otlp(tracing::level_filters::LevelFilter::INFO);
    for target in [
        "opentelemetry_sdk",
        "opentelemetry-otlp",
        "opentelemetry-http",
        "reqwest::connect",
        "hyper_util::client",
        "rustls::conn",
    ] {
        assert!(!f.would_enable(target, &Level::ERROR), "{target}");
    }
    assert!(f.would_enable("dicom_browser::app", &Level::INFO));
    assert!(f.would_enable("dicom_ul::association", &Level::WARN));
    assert!(!f.would_enable("dicom_ul::association", &Level::INFO));
    assert!(f.would_enable("wgpu_core", &Level::ERROR));
    assert!(!f.would_enable("wgpu_core", &Level::WARN));
    // The file still records the SDK's warnings: "collector unreachable".
    let file = super::super::filter::file(tracing::level_filters::LevelFilter::INFO);
    assert!(file.would_enable("opentelemetry_sdk", &Level::WARN));
    assert!(!file.would_enable("opentelemetry_sdk", &Level::INFO));
}

#[test]
fn the_probe_names_what_is_missing() {
    let mut s = TelemetrySettings::default();
    assert!(probe(&s).unwrap_err().contains("No collector"));
    s.otlp_endpoint = Some("http://otel.site.example:4318".to_owned());
    assert!(probe(&s).unwrap_err().contains("localhost"));
}

#[cfg(feature = "otlp")]
mod export {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
    use prost::Message;
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::SubscriberExt;

    use super::super::layers;
    use crate::config::TelemetrySettings;

    /// One request the test collector received.
    struct Received {
        path: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    /// An OTLP/HTTP collector on 127.0.0.1 that answers every request with
    /// `status` and keeps what it got.
    struct Collector {
        url: String,
        received: Arc<Mutex<Vec<Received>>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Collector {
        fn start(status: u16) -> Self {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let port = server.server_addr().to_ip().unwrap().port();
            let received = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (got, done) = (Arc::clone(&received), Arc::clone(&stop));
            let thread = std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(20)) else {
                        continue;
                    };
                    let mut body = Vec::new();
                    let _ = req.as_reader().read_to_end(&mut body);
                    got.lock().unwrap().push(Received {
                        path: req.url().to_owned(),
                        headers: req
                            .headers()
                            .iter()
                            .map(|h| (h.field.to_string(), h.value.to_string()))
                            .collect(),
                        body,
                    });
                    let _ = req.respond(tiny_http::Response::empty(status));
                }
            });
            Self {
                url: format!("http://127.0.0.1:{port}"),
                received,
                stop,
                thread: Some(thread),
            }
        }

        fn finish(mut self) -> Vec<Received> {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
            std::mem::take(&mut *self.received.lock().unwrap())
        }
    }

    fn text(v: &Option<AnyValue>) -> Option<&str> {
        match v.as_ref()?.value.as_ref()? {
            any_value::Value::StringValue(s) => Some(s),
            _ => None,
        }
    }

    fn attr<'a>(attrs: &'a [KeyValue], key: &str) -> Option<&'a str> {
        attrs
            .iter()
            .find(|kv| kv.key == key)
            .and_then(|kv| text(&kv.value))
    }

    #[test]
    fn logs_and_spans_reach_the_collector_with_resource_and_headers() {
        let collector = Collector::start(200);
        let settings = TelemetrySettings {
            otlp_endpoint: Some(collector.url.clone()),
            headers: [("x-tenant".to_owned(), "site-a".to_owned())].into(),
            ..TelemetrySettings::default()
        };
        let (providers, layers) = layers::<Registry>(&settings).unwrap();
        let subscriber = tracing_subscriber::registry().with(layers);
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(target: "dicom_browser::app", "task", kind = "probe");
            let _entered = span.enter();
            tracing::info!(target: "dicom_browser::app", "EXPORTED");
            tracing::warn!(target: "opentelemetry_sdk", "LOOP");
            tracing::debug!(target: "dicom_browser::app", "TOO_DETAILED");
        });
        providers.shutdown(Duration::from_secs(5));
        let received = collector.finish();

        for r in &received {
            assert!(
                r.headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("x-tenant") && v == "site-a"),
                "{} lacks the configured header",
                r.path
            );
        }

        let logs: Vec<ExportLogsServiceRequest> = received
            .iter()
            .filter(|r| r.path == "/v1/logs")
            .map(|r| ExportLogsServiceRequest::decode(r.body.as_slice()).unwrap())
            .collect();
        let resource_logs: Vec<_> = logs.iter().flat_map(|l| &l.resource_logs).collect();
        assert!(!resource_logs.is_empty(), "no log export arrived");
        let resource = resource_logs[0].resource.as_ref().unwrap();
        assert_eq!(
            attr(&resource.attributes, "service.name"),
            Some("dicom_browser")
        );
        assert_eq!(
            attr(&resource.attributes, "service.version"),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert!(attr(&resource.attributes, "host.name").is_some());
        assert!(attr(&resource.attributes, "service.instance.id").is_some());
        assert!(
            !resource.attributes.iter().any(|kv| kv.key.contains("user")),
            "the OS user is never sent: {:?}",
            resource.attributes
        );
        let records: Vec<_> = resource_logs
            .iter()
            .flat_map(|r| &r.scope_logs)
            .flat_map(|s| &s.log_records)
            .collect();
        let bodies: Vec<&str> = records.iter().filter_map(|r| text(&r.body)).collect();
        assert!(bodies.contains(&"EXPORTED"), "{bodies:?}");
        assert!(!bodies.contains(&"LOOP"), "the SDK's own records stay out");
        assert!(!bodies.contains(&"TOO_DETAILED"), "below the export level");

        let spans: Vec<_> = received
            .iter()
            .filter(|r| r.path == "/v1/traces")
            .map(|r| ExportTraceServiceRequest::decode(r.body.as_slice()).unwrap())
            .flat_map(|t| t.resource_spans)
            .flat_map(|r| r.scope_spans)
            .flat_map(|s| s.spans)
            .collect();
        let task = spans
            .iter()
            .find(|s| s.name == "task")
            .expect("the span arrives");
        assert_eq!(attr(&task.attributes, "kind"), Some("probe"));

        // The record logged inside the span carries its trace, so a collector
        // shows it under the same trace.
        let exported = records
            .iter()
            .find(|r| text(&r.body) == Some("EXPORTED"))
            .unwrap();
        assert_eq!(
            exported.trace_id, task.trace_id,
            "log record joins the span's trace"
        );
        assert_eq!(exported.span_id, task.span_id);
    }

    #[test]
    fn exit_is_not_held_by_an_unreachable_collector() {
        // A port that was free a moment ago: connections are refused.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let settings = TelemetrySettings {
            otlp_endpoint: Some(format!("http://127.0.0.1:{port}")),
            ..TelemetrySettings::default()
        };
        let (providers, layers) = layers::<Registry>(&settings).unwrap();
        let subscriber = tracing_subscriber::registry().with(layers);
        tracing::subscriber::with_default(subscriber, || {
            let _span = tracing::info_span!(target: "dicom_browser::app", "task").entered();
            tracing::info!(target: "dicom_browser::app", "UNDELIVERABLE");
        });
        let started = Instant::now();
        providers.shutdown(Duration::from_secs(2));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "shutdown took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_misconfigured_export_is_refused_with_the_reason() {
        let mut settings = TelemetrySettings {
            otlp_endpoint: Some("http://otel.site.example:4318".to_owned()),
            ..TelemetrySettings::default()
        };
        let err = layers::<Registry>(&settings).err().unwrap();
        assert!(err.contains("localhost"), "{err}");
        settings.otlp_endpoint = Some("https://otel.site.example:4318".to_owned());
        settings.tls_client_cert = Some("does-not-exist.pem".to_owned());
        let err = layers::<Registry>(&settings).err().unwrap();
        assert!(err.contains("Client certificate"), "{err}");
    }
}
