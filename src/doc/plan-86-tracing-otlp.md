# Plan 86 — `tracing` as the logging bus, optional OTLP export

Status: **implemented** (2026-12-17). Steps 0 to 3 are done (step 2
together with plan 70 step 3). Step 4, the OTLP audit transport, is plan 70
step 6. See *Implementation notes* at the end.

## Goal

- Use **one way to emit** diagnostics (`tracing`) and send it to **several sinks**:
  - the per-session log file (always on, as today);
  - stderr (debug builds and the CLI);
  - an **OpenTelemetry collector over OTLP** (logs and spans), only when a site
    configures one. Then exporting is a settings switch, not a different build.
- Capture the diagnostics that are **dropped today**: dicom-rs events and the
  workspace crates' own logs (§1).
- Add **spans** around worker tasks and wire operations, so each log line carries
  its context (which connection, which tab, which transfer) and timing comes for
  free.
- Provide the OTLP client pieces (HTTP client with the connection TLS identity,
  endpoint policy) that plan 70's OTLP audit transport reuses.

Audit is **not** part of this bus. ATNA events keep their own typed, durable path
(plan 70, decision 11). This plan only carries diagnostics.

## 1. Current state

- [logging.rs](../logging.rs): `simplelog::CombinedLogger` with these loggers:
  - a `WriteLogger` for targets starting with `dicom_browser`, at the level set in
    settings;
  - a second `WriteLogger` on the same file for every other target, at **Error**
    only (this is what records wgpu errors before a crash);
  - a `TermLogger` at Warn in debug builds.

  It also has a panic hook that writes the panic and a backtrace to the log, and
  `clean_old_logs` (28 days, keep at least 20 files).
- [cli.rs](../cli.rs) `init_stderr_logging`: a `TermLogger` allowed for
  `dicom_browser` only, at Warn, or at Debug with `--verbose`.
- About 700 `log::` macro call sites. `crates/dicom-trace` also uses `log`.
- A changed log level takes effect at the next startup
  (`settings_apply.rs`).
- **Gaps:**
  - dicom-rs 0.10 emits through `tracing` (0.1.44 in the tree). The build
    enables only tracing's `attributes`, `std` and `default` features, not `log`,
    and no subscriber is installed. So **every dicom-rs event is discarded**.
    About 35 call sites in `dicom-ul`, `-object`, `-parser` and `-pixeldata`
    are affected, among them dicom-ul's association warnings ("Received TLS
    response to non-TLS request!", incoming TLS connection not accepted).
  - `add_filter_allow_str("dicom_browser")` matches on the target prefix, so the
    workspace crates `dicom_trace` and `phantom` get only the Error-level logger.
    Their warn/info/debug lines are dropped as well.

## 2. Decisions (defaults chosen, flag if you disagree)

1. **`tracing` is the bus, and the existing `log::` calls stay.**
   - `tracing-subscriber` is installed with its `tracing-log` feature, so
     `init()` also installs `LogTracer` and every `log::` record becomes a
     `tracing` event.
   - There is no mass rewrite. New code uses `tracing::` macros, and existing
     code is converted when it is touched anyway.
   - `crates/dicom-trace` keeps `log`. The bridge covers it, and the crate stays
     free of subscriber concerns.
2. **The file stays the default record, and its writer stays blocking.**
   - The file layer writes plain text through a `Mutex<File>` writer:
     RFC 3339 time, level, target, the span context, then the message.
   - It does **not** use `tracing-appender::non_blocking`. A background writer
     can lose the last lines before a crash, and those lines are the reason the
     dependency error logger exists. The cost is a syscall per line, the same as
     today.
   - The file name, the folder and `clean_old_logs` are unchanged.
3. **Each sink has its own filter** (`Layer::with_filter`):

   | Sink | Filter |
   |---|---|
   | File | `dicom_browser`, `dicom_trace`, `phantom`: the configured level. dicom-rs (`dicom_*`): **Warn**. Everything else: **Error**, as today. |
   | stderr (debug builds) | Warn |
   | CLI stderr | as today, plus dicom-rs at Warn |
   | OTLP | its own level (`telemetry.level`, default Info), with the same per-target rules |

   - When `RUST_LOG` is set, it replaces the file filter (`EnvFilter`). This is
     meant for developers and for support sessions ("start it with
     `RUST_LOG=dicom_ul=debug`").
   - A settings field is not worth it yet.
4. **OTLP is off unless an endpoint is configured.** A new `[telemetry]` table
   in `settings.toml` (with `#[serde(default)]`, so old files load unchanged):

   | Field | Default | Meaning |
   |---|---|---|
   | `otlp_endpoint` | — | Base URL, e.g. `https://otel.site.local:4318`. Unset means no export. |
   | `export_logs` | `true` | Send log records |
   | `export_traces` | `true` | Send spans |
   | `level` | `info` | OTLP filter level (decision 3) |
   | `tls_client_cert`, `tls_client_key` | — | Identity toward the collector, with the same PEM / Windows store rules as plans 23 and 24 |
   | `headers` | — | Extra HTTP headers, e.g. a tenant or API-key header some collectors need. Stored like the other connection secrets. |

   Like the log level, a change takes effect at the next startup. Reloading at
   runtime is possible with `reload::Layer`, but it is out of scope.
5. **Transport: OTLP/HTTP with protobuf, through the existing `reqwest`
   blocking client.**
   - The client is built from `build_rustls_client_config_owned` with the
     telemetry identity. Pinned certificates, the Windows store and mutual TLS
     therefore work the same way as for any connection, and certificate
     failures go through the existing diagnostics.
   - gRPC (`tonic`) is not offered: it would add an async runtime, and
     every current collector also accepts HTTP on 4318.
   - **Endpoint policy:** `https://` is required. `http://` is allowed only for a
     loopback host, for a local Jaeger or collector during development. The
     check is `fn otlp_endpoint_policy(&Url) -> Result<(), String>`, and plan 70
     calls the same function.
6. **Telemetry is best-effort.**
   - The SDK's batch processors run on their own thread (no async runtime),
     with bounded queues. On overflow they drop records.
   - That is acceptable for diagnostics, and it is the explicit reason audit
     does not go through this path (plan 70, decision 11).
7. **No feedback loop.** The OTel SDK and exporter log their own errors through
   `tracing`, under the targets `opentelemetry*`.
   - Those targets are **excluded from the OTLP layer**. Otherwise an
     unreachable collector produces export errors, which are exported, which
     fail again, and so on.
   - They still go to the file at Warn, so "collector unreachable" shows up
     there.
8. **Resource attributes:**
   - `service.name = dicom_browser`, `service.version`;
   - `host.name = workstation_name()`;
   - `service.instance.id` = a random UUID per process;
   - `os.type`.

   The OS user (`operator_name`) is **not** sent. It is personal data and adds
   nothing for diagnostics.
9. **What spans and fields may carry.**
   - **Allowed in span fields:** connection names, AE titles, hosts, `TabId`,
     counts, byte sizes, SOP class UIDs, transfer syntaxes and status codes.
   - **Never in span fields:** patient demographics or instance, series or
     study UIDs. This is the rule the log already follows ("logs persist and
     get shared"), applied to structured fields.
   - Event *messages* are sent as they are written. Anything a log line
     contains today therefore reaches the collector when export is on, and
     [08_security.md](../../doc/dcs/08_security.md) states that. This is also
     why decision 5 requires TLS.
10. **Exit and crash.**
    - In eframe `on_exit`, `shutdown()` is called on the logger and tracer
      providers with a **2 s** total timeout, so exit never hangs on an
      unreachable collector.
    - The panic hook does not touch OTel. Flushing from inside a panic could
      deadlock if the panic happened in the exporter. The file is the crash
      record, and with decision 2 it is already on disk.
11. **Dependency cost.** All `opentelemetry*` crates and `tracing-opentelemetry`
    are pinned to one matching release set, and upgrades happen together.
    - The cost in build time and binary size is measured in step 3.
    - If the cost is significant, they move behind a default-on cargo feature
      `otlp`, so a lean build is possible. Without the feature, the
      `[telemetry]` settings are ignored with one `warn!`.

## 3. Changes

### 3.1 Dependencies ([Cargo.toml](../../Cargo.toml))

- Remove `simplelog`.
- Add `tracing` as a direct dependency.
- Add `tracing-subscriber`, features `fmt`, `env-filter`, `registry`,
  `tracing-log`.
- Add `opentelemetry` and `opentelemetry_sdk` (`logs`, `trace`).
- Add `opentelemetry-otlp` with `default-features = false` and the features
  `http-proto`, `reqwest-blocking-client`, `logs`, `trace`.
- Add `opentelemetry-appender-tracing` and `tracing-opentelemetry`.
- Dev-dependency: `opentelemetry-proto` (`gen-tonic-messages` / prost types
  only), to decode what the test server receives.

Check every feature name against the release set actually chosen: these
crates rename features between 0.x versions.

### 3.2 `src/logging/` (replaces `src/logging.rs`)

- `mod.rs`:
  - `init(&LoggingSettings) -> LoggingHandle`: builds the registry with the
    file, stderr and optional OTLP layers, installs it globally (which also
    installs `LogTracer`) and installs the panic hook.
  - `LoggingHandle { log_path: Option<PathBuf>, otel: Option<OtelProviders> }`,
    and `LoggingHandle::shutdown(timeout)`.
  - `clean_old_logs` and its tests move here unchanged.
- `file.rs`: the blocking `MakeWriter` and the line format.
- `filter.rs`: the per-sink filters from decision 3, built as functions so they
  can be tested.
- `otlp.rs`:
  - `otlp_endpoint_policy`;
  - `http_client(identity) -> reqwest::blocking::Client`;
  - the resource from decision 8;
  - the providers, the layers and the exclusion from decision 7.

  `http_client` and `otlp_endpoint_policy` are `pub(crate)` for plan 70.
- `init_cli(verbose)`: stderr only, for [cli.rs](../cli.rs).
  `init_stderr_logging` goes away.

### 3.3 Settings

- `TelemetrySettings` in [settings.rs](../config/settings.rs) (decision 4).
- In the settings dialog, a *Telemetry* group next to the log level:
  - the endpoint, the identity, the logs/traces toggles and the level;
  - an inline `otlp_endpoint_policy` result;
  - "takes effect at next startup", the same as the log level.
- A **Test** button sends one log record and one span through a short-lived
  provider and shows the HTTP or TLS result through the existing certificate
  diagnostics.

### 3.4 Spans

- **Propagation across threads.** The worker spawn helper in
  [app/spawn.rs](../app/spawn.rs) captures `Span::current()` and enters it in the
  new thread. A worker's events then nest under the span of the action that
  started it.
- **Per task:** one span per worker task, `task{kind, tab}`, at the spawn site.
  The kind names the worker: series, rtstruct, seg, dose, trans_move, download,
  and so on.
- **Wire level:**
  - `dimse.assoc{conn, peer_aet, host, tls}` around association setup;
  - `dimse.op{op, sop_class}` for C-FIND, C-MOVE, C-GET and C-STORE, with
    status and counts recorded on close;
  - `http.request{conn, method, route}` in the DICOMweb and FHIR clients. The
    route is the template (`/studies/{study}/series`), never the expanded URL
    with its UIDs (decision 9).
- **Heavy local work:** `ImageVolume::build`, structure mesh reconstruction,
  DVH, the filesystem index scan.
- **Not instrumented:** the egui frame loop. Spans every frame would be noise.
  `puffin` is the tool for frame timing and is out of scope here.

### 3.5 Wiring

- [main.rs](../main.rs): `logging::init` from `AppSettings`. The handle is kept
  alive for the process lifetime.
- `shell/`: `on_exit` calls `handle.shutdown(2 s)`, after plan 70's
  *Application Stop* is queued.
- [cli.rs](../cli.rs): `logging::init_cli(verbose)`.

### 3.6 Documentation

- [06_configuration.md](../../doc/dcs/06_configuration.md) §6.6: the
  `[telemetry]` table, the per-sink filters and `RUST_LOG`.
- [08_security.md](../../doc/dcs/08_security.md): the optional outbound
  OTLP data flow, what it carries (decisions 8 and 9), and the TLS requirement.
- CLAUDE.md conventions:
  - new logging uses `tracing` macros;
  - span fields follow decision 9;
  - worker threads are spawned through `spawn.rs` so spans propagate.

## 4. Testing

Machine-independent:

- **Filters:** build the registry with an in-memory `MakeWriter` under
  `tracing::subscriber::with_default`, not the global default. Check that:
  - a `dicom_ul` Warn event reaches the file and a `dicom_ul` Debug event does
    not;
  - `dicom_trace` and `phantom` Info events appear at level Info;
  - a `wgpu` Warn event is dropped and a `wgpu` Error event is kept;
  - `RUST_LOG` overrides the file filter.
- **The `log` bridge:** a `log::warn!` reaches the file layer. `LogTracer` is
  global, so this runs in its own integration test binary.
- **Span propagation:** an event in a thread started by the spawn helper
  carries the parent span's fields.
- **OTLP:** a `tiny_http` server (already a dependency) on `127.0.0.1:0`
  serves `/v1/logs` and `/v1/traces`. Decode the requests with
  `opentelemetry-proto` and check that:
  - the resource attributes are present and contain no OS user;
  - a `log::warn!` arrives as a log record;
  - a span arrives with its fields;
  - the `opentelemetry*` targets never arrive.
- **Feedback loop:** while the test server answers 500, no export-error record
  is exported, and the file receives the error.
- **Shutdown bound:** with an unreachable endpoint (a closed port),
  `shutdown(2 s)` returns in under 3 s.
- **`otlp_endpoint_policy`:** https passes; http on loopback passes; http on
  any other host is refused; a malformed URL is refused.

**Manual (user):**

- **No endpoint:** the log file looks as before, plus span context. A DIMSE
  connection to a TLS port with TLS switched off now shows dicom-ul's warning
  in the file.
- **Local collector:** run Jaeger all-in-one (OTLP HTTP on 4318) with
  `otlp_endpoint = "http://localhost:4318"`. Open a series from a DIMSE
  connection and check that the trace shows `task` → `dimse.assoc` →
  `dimse.op` with counts. Log records should appear under the same trace.
- **Collector down:** stop Jaeger while browsing. The UI is unaffected, the
  file shows the export errors once per batch rather than one per record, and
  exit takes no longer than 2 s.
- **mTLS collector:** an OTel Collector with `tls.client_ca_file` set. It works
  with the identity configured and is refused without it.

## 5. Suggested order

0. **Stopgap, ships on its own.** It is worth doing now because step 1 comes
   only third in the cross-plan order (§6). It has two parts, and the first
   alone brings in only dicom-rs *errors*:
   - **Cargo.toml:** `tracing = { version = "0.1", features = ["log"] }`.
     With no subscriber installed, tracing forwards its events to `log` under
     their module target (e.g. `dicom_ul::association::client`).
   - **`simplelog` filters** in [logging.rs](../logging.rs):
     - the app logger allows `dicom_browser`, `dicom_trace` and `phantom` at
       the configured level;
     - a new logger allows `dicom_` at **Warn** and ignores the two workspace
       crates;
     - the dependency logger also ignores `dicom_` and `phantom`, so nothing is
       written twice.

     [cli.rs](../cli.rs) `init_stderr_logging` gets the same filters.

   Watch the volume. If `dicom_pixeldata` or `dicom_parser` warn once per
   frame on sloppy data, lower those two targets to Error. Step 1 removes the
   stopgap again: with a subscriber installed, the feature is redundant.
1. `src/logging/` on `tracing-subscriber`: file, stderr, CLI and panic hook.
   Remove `simplelog`. No change in behaviour apart from §1's gaps being closed.
2. Spans: propagation in `spawn.rs`, the wire level, the heavy local work.
3. The OTLP layer, the settings, the Test button, the docs. Measure the
   dependency cost (decision 11).
4. Plan 70's OTLP audit transport, which reuses `otlp::http_client` and
   `otlp_endpoint_policy`. It also needs plan 70 step 1 (the audit module,
   queue and sender).

## 6. Cross-plan order (plans 70 and 86)

The two plans are independent in their core, but they meet in three places:

- **The OTLP audit transport** (plan 70 step 6) needs both plan 70 step 1 and
  this plan's step 3.
- **The wire functions.** Plan 70 step 3 adds the query audit events in
  `cfind.rs`, `qido.rs` and the FHIR client. Step 2 here puts the `dimse.op`
  and `http.request` spans in the same functions. Doing both in one pass
  avoids touching that code twice, and it places each audit call inside its
  span, which gives plan 70's trace-ID correlation something to capture.
- **Trace IDs in the audit queue.** The queue gets its nullable trace and span
  columns in plan 70 step 1, so no schema migration is needed later. They stay
  empty until step 3 here installs the span layer.

Recommended order:

| # | Step | Why here |
|---|---|---|
| 1 | 86.0, the stopgap | dicom-rs diagnostics now, at almost no cost |
| 2 | 70.1 and 70.2: the audit module (syslog transports), Application Activity, Security Alerts, Export | the compliance value; needs nothing from this plan |
| 3 | 86.1: `tracing-subscriber` replaces `simplelog` | prerequisite for the spans |
| 4 | 86.2 together with 70.3: spans plus `AuditingBackend` and the wire-level query audit | one pass over the wire code |
| 5 | 70.4: the ITI-19 tightening | independent of this plan |
| 6 | 86.3: the OTLP layer, settings, Test button | prerequisite for the OTLP audit transport |
| 7 | 70.6: the OTLP audit transport | needs 70.1 and 86.3 |
| — | 70.5: the C-MOVE SCP over TLS | gated on the dicom-ul check; independent of everything else, never blocks the rest |
| 8 | 70.7: documentation and the Integration Statement | describes the final state |

## Implementation notes (step 1, 2026-12-16)

- `src/logging/`: `mod.rs` (init, panic hook, CLI, `clean_old_logs`),
  `filter.rs` (the per-sink `Targets`) and `tests.rs`. There is no `file.rs`:
  `Mutex<File>` is already a blocking `MakeWriter`, and the fmt layer writes
  each line in one call.
- `init` still returns `Option<PathBuf>`. `LoggingHandle` and its `shutdown`
  come with step 3, when there are providers to shut down.
- The stopgap is gone: `simplelog` and tracing's `log` feature are removed.
  `tracing-subscriber` is built without default features
  (`env-filter`, `fmt`, `registry`, `std`, `tracing-log`), so no `ansi`: the
  debug-build stderr echo is uncoloured.
- The line format is the fmt default (level, span context, target,
  message), except for the time: RFC 3339 *local* time with microseconds and
  its UTC offset (`logging::LocalTime`, via chrono). It matches the user's clock
  and stays unambiguous across a DST change.
- An invalid `RUST_LOG` falls back to the configured level and logs one
  warning after start-up.
- `cli.rs` calls `logging::init_cli(verbose)`; `init_stderr_logging` is gone.
- The `log` bridge is tested with a `LogTracer` that is constructed but not
  installed, inside a scoped subscriber, so the test needs no separate
  binary. `tracing-log` is a dev-dependency for that.
- The panic hook no longer flushes: the file layer is unbuffered.

## Implementation notes (step 2, 2026-12-17)

- **Context across threads.** `logging::TraceContext` (`context.rs`) captures
  the current dispatcher *and* span. Capturing the span alone is not enough
  under a scoped (`with_default`) subscriber, which is thread-local.
  - `app/spawn.rs` opens a `task{kind}` span for every worker it spawns, and
    runs the worker inside it.
  - The scoped pools in `backend/retrieve.rs` and `dimse/cmove.rs` re-enter
    the caller's context.
- **DIMSE spans:**
  - `dimse.assoc` (op, peer, tls);
  - C-GET, C-MOVE, C-STORE (single, object, shard) and C-FIND (streamed and
    raw). Only C-FIND records `status`.
- **HTTP spans.** `dicomweb/http.rs` `SendTraced::send_traced(route)` replaces
  `.send()` at all 23 DICOMweb and FHIR sites. It opens `http.request`
  (method, route, peer, status). It also raises plan 70's HTTPS Node
  Authentication alert. `route` is an operation label ("QIDO-RS", "WADO-RS
  instance"), not a path template: no UIDs go into fields. `update_check.rs`
  is left alone.
- **Heavy compute spans:** `volume.build`, `dvh`, `structure.mesh` (both
  builders), `fs.scan`.
- The audit queue's trace and span ID columns stay empty until step 3 adds
  OpenTelemetry IDs.

## Implementation notes (step 3, 2026-12-17)

- **Release set:** `opentelemetry`, `opentelemetry_sdk`, `opentelemetry-otlp`,
  `opentelemetry-appender-tracing` 0.33 with `tracing-opentelemetry` 0.34,
  all behind the default-on cargo feature `otlp` (decision 11, see *Cost*
  below).
  - `opentelemetry-otlp` is built with `http-proto`,
    `reqwest-blocking-client`, `trace`, `logs` and `internal-logs`.
    `http-proto` pulls in `metrics` as well; no metrics are produced.
  - It uses reqwest 0.13, the same as the app, so the exporters get **our**
    blocking client (`with_http_client`): `build_http_client` with the
    telemetry identity. Pinned certificates, system roots and mutual TLS
    behave as for any connection.
  - No async runtime: the SDK's batch processors run on their own threads.
- **Code:**
  - `logging/otlp/mod.rs` (always compiled): `otlp_endpoint_policy(endpoint,
    allow_loopback_http)` (plan 70 passes `false`), `signal_url`,
    `http_client` (an unusable identity is an error here), and `probe` for the
    Test button.
  - `logging/otlp/export.rs` (feature `otlp`): the exporters, the providers,
    the resource and the two layers (`OpenTelemetryTracingBridge`,
    `tracing_opentelemetry::layer`), each filtered by `filter::otlp(level)`.
  - `logging::init(level, &TelemetrySettings) -> LoggingHandle`. `main.rs`
    calls `handle.shutdown(2 s)` after the audit trail's shutdown.
  - Settings: `config/telemetry.rs` (`[telemetry]`).
- **Filters (decision 7):**
  - `filter::otlp` is the file's rules at the export level, with these
    targets OFF: `opentelemetry*`, `tracing_opentelemetry`, `reqwest`,
    `hyper`, `hyper_util`, `h2` and `rustls`. The HTTP stack the exporter
    sends with is excluded too, so its errors cannot feed back either.
  - The file takes `opentelemetry*` at Warn.
- **Endpoint:** the exporters use the endpoint exactly as given (no
  `OTEL_EXPORTER_OTLP_*` variables apply), so the code passes
  `{base}/v1/logs` and `{base}/v1/traces` and keeps any path prefix of the
  base.
- **Trace correlation works:** a log record emitted inside a span carries
  that span's trace and span IDs. The tests assert it.
- **Deviations:**
  - **A *Telemetry* settings page** of its own, next to *ATNA / Audit*,
    instead of a group beside the log level. The General page was already
    full.
  - **The Test button** sends an *empty* export request to each enabled
    signal rather than one record and one span. An empty request is valid
    OTLP, so a 2xx proves the URL, TLS, identity and headers without adding
    data. Unlike the batch exporter, which only logs failures, it returns the
    HTTP status or the TLS error chain.
  - **`headers`** are stored in `settings.toml` in plain text, like the JWT
    tokens in `connections.toml`.
  - **In ATNA mode,** every HTTP client is built `https_only` (plan 70
    step 4), so a loopback `http://` collector receives nothing there.
- **Exit:** the providers are shut down after `run_native` returns, beside the
  audit shutdown, not in `on_exit`. The effect is the same, and it runs after
  the Application Stop message is queued.
- **Tests** (`logging/otlp/tests.rs`):
  - the endpoint policy, signal URLs, the filter exclusions, and the probe's
    errors;
  - with the feature: a `tiny_http` collector decodes the requests with
    `opentelemetry-proto`. Checked: the resource (no user), the headers, a
    log record, a span with its fields, the exclusion of the SDK's own
    records, the export level, and trace correlation;
  - shutdown with a refused port returns within 3 s;
  - a refused configuration names its reason.
- **Cost (decision 11):** measured with clean release builds in separate
  target folders, one after the other (Windows, 2026-12-17):

  | Build | Time | Binary | Crates compiled |
  |---|---|---|---|
  | `--no-default-features` | 674 s | 72.97 MB | 462 |
  | default (`otlp`) | 716 s | 72.38 MB | 479 |

  - **17 extra crates:** the five OTel crates, `opentelemetry-http`,
    `opentelemetry-proto`, `prost` and `prost-derive`, `async-trait`, two
    `futures` crates, and `rand` with its helpers.
  - About +6 % clean build time.
  - **No measurable size cost:** the build with the feature even came out
    0.6 MB smaller, which is link-order noise.
  - The cost is not significant. The feature stays default-on, and
    `--no-default-features` remains for a lean build.

## 7. Out of scope

- **OTel metrics:** transfer throughput and cache hit rates would fit, as a
  follow-up on the same providers.
- Reloading the filter or the endpoint at runtime.
- OTLP over gRPC.
- `puffin` frame profiling.
- A JSON log file format.
- Uploading log files from earlier sessions.
- Audit events of any kind. They belong to plan 70.
