//! Starting worker threads (plan-77 phase 7).
//!
//! Every worker reports through [`TaskResult`]s on the app's channel and must
//! wake the UI after each one. [`spawn_task`] and [`spawn_stream`] do that part
//! once: they name the thread (the panic hook logs the name), send through a
//! [`WorkerCtx`] whose [`send`](WorkerCtx::send) always repaints, and turn a
//! panic into [`TaskResult::WorkerPanicked`] instead of a silent dead thread
//! and a tab that stays "loading" without a word.
//!
//! Workers that own a cancel flag or a long-lived loop (`change_poll`,
//! `folder_watch`, `trace_worker`) keep their own threads.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::Sender;

use log::error;

use super::types::TaskResult;
use crate::logging::TraceContext;

/// What a worker needs to report back: the app's channel and the context to
/// wake. Cheap to clone; one per worker.
#[derive(Clone)]
pub(super) struct WorkerCtx {
    tx: Sender<TaskResult>,
    ctx: egui::Context,
}

impl WorkerCtx {
    pub(super) fn new(tx: Sender<TaskResult>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    /// The context to wake, for a job that also reports on a channel of its
    /// own.
    pub(super) fn egui_ctx(&self) -> &egui::Context {
        &self.ctx
    }

    /// Send `result` and wake the UI. `false` when the app has gone (the
    /// receiver was dropped), so a streaming worker can stop early.
    pub(super) fn send(&self, result: TaskResult) -> bool {
        let sent = self.tx.send(result).is_ok();
        if sent {
            self.ctx.request_repaint();
        }
        sent
    }
}

impl super::DicomBrowserApp {
    /// A [`WorkerCtx`] on the app's task channel.
    pub(super) fn worker(&self) -> WorkerCtx {
        WorkerCtx::new(self.task_tx.clone(), self.egui_ctx.clone())
    }
}

/// Run `f` on a thread named `name` and send the one result it returns.
pub(super) fn spawn_task<F>(name: &'static str, wctx: WorkerCtx, f: F)
where
    F: FnOnce() -> TaskResult + Send + 'static,
{
    spawn_stream(name, wctx, move |w| {
        w.send(f());
    });
}

/// Run `f` on a thread named `name`; it sends as many results as it likes
/// through the [`WorkerCtx`] it is given (zero included).
pub(super) fn spawn_stream<F>(name: &'static str, wctx: WorkerCtx, f: F)
where
    F: FnOnce(&WorkerCtx) + Send + 'static,
{
    let task = task_context(name);
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || task.in_scope(|| run_guarded(name, &wctx, f)))
        .expect("spawn worker thread");
}

/// The `task` span a worker runs in (plan-86 §3.4), a child of the span that
/// was current where it was started, so its events nest under the action that
/// started it. A thread does not inherit the spawner's span by itself.
fn task_context(kind: &'static str) -> TraceContext {
    TraceContext::with_span(tracing::info_span!("task", kind))
}

/// Run `f` on a thread named `name`, reporting nothing: housekeeping (cache
/// pruning, settings applied off the UI thread) whose failure the user cannot
/// act on. A panic is logged, by the panic hook and here.
///
/// A job that reports on a channel of its own but that the user is waiting on
/// uses [`spawn_stream`] instead and ignores the `WorkerCtx`, so that a panic
/// still reaches the status line.
pub(super) fn spawn_detached<F>(name: &'static str, f: F)
where
    F: FnOnce() + Send + 'static,
{
    let task = task_context(name);
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            task.in_scope(|| {
                if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
                    error!(
                        "[worker] '{name}' panicked: {}",
                        panic_message(payload.as_ref())
                    );
                }
            })
        })
        .expect("spawn worker thread");
}

/// `f(wctx)`, with a panic reported as [`TaskResult::WorkerPanicked`]. The
/// panic hook has logged it in full by the time `catch_unwind` returns.
fn run_guarded(name: &'static str, wctx: &WorkerCtx, f: impl FnOnce(&WorkerCtx)) {
    // Nothing the closure captured is used after a panic, so observing
    // half-updated state through it is impossible.
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| f(wctx))) {
        let message = panic_message(payload.as_ref());
        error!("[worker] '{name}' panicked: {message}");
        wctx.send(TaskResult::WorkerPanicked { name, message });
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn worker() -> (WorkerCtx, mpsc::Receiver<TaskResult>) {
        let (tx, rx) = mpsc::channel();
        (WorkerCtx::new(tx, egui::Context::default()), rx)
    }

    fn recv(rx: &mpsc::Receiver<TaskResult>) -> TaskResult {
        rx.recv_timeout(Duration::from_secs(10)).expect("a result")
    }

    #[test]
    fn a_task_sends_its_result() {
        let (w, rx) = worker();
        spawn_task("test-task", w, || TaskResult::TraceStatus("done".into()));
        assert!(matches!(recv(&rx), TaskResult::TraceStatus(s) if s == "done"));
    }

    #[test]
    fn the_thread_is_named() {
        let (w, rx) = worker();
        spawn_task("test-named", w, || {
            TaskResult::TraceStatus(std::thread::current().name().unwrap_or("").to_owned())
        });
        assert!(matches!(recv(&rx), TaskResult::TraceStatus(s) if s == "test-named"));
    }

    #[test]
    fn a_stream_sends_every_result_in_order() {
        let (w, rx) = worker();
        spawn_stream("test-stream", w, |w| {
            for i in 0..3 {
                w.send(TaskResult::TraceStatus(i.to_string()));
            }
        });
        for i in 0..3 {
            assert!(matches!(recv(&rx), TaskResult::TraceStatus(s) if s == i.to_string()));
        }
        // The thread ends and drops its sender: nothing else arrives.
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_err());
    }

    #[test]
    fn a_panic_is_reported_with_its_message() {
        let (w, rx) = worker();
        spawn_task("test-panic", w, || panic!("boom {}", 42));
        match recv(&rx) {
            TaskResult::WorkerPanicked { name, message } => {
                assert_eq!(name, "test-panic");
                assert_eq!(message, "boom 42");
            }
            _ => panic!("expected WorkerPanicked"),
        }
    }

    #[test]
    fn a_panic_after_partial_results_keeps_them() {
        let (w, rx) = worker();
        spawn_stream("test-partial", w, |w| {
            w.send(TaskResult::TraceStatus("first".into()));
            panic!("static message");
        });
        assert!(matches!(recv(&rx), TaskResult::TraceStatus(s) if s == "first"));
        assert!(matches!(
            recv(&rx),
            TaskResult::WorkerPanicked { message, .. } if message == "static message"
        ));
    }

    #[test]
    fn a_detached_job_runs_on_a_named_thread_and_survives_a_panic() {
        let (tx, rx) = mpsc::channel();
        spawn_detached("test-detached", move || {
            let _ = tx.send(std::thread::current().name().map(str::to_owned));
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).expect("ran"),
            Some("test-detached".to_owned())
        );
        // A panic stays on its thread: caught, logged, nothing else happens.
        spawn_detached("test-detached-panic", || panic!("ignored"));
    }

    /// An event on the worker thread carries the `task` span and, above it,
    /// the span that was current where the worker was started.
    #[test]
    fn a_worker_runs_inside_the_spawners_span() {
        use tracing_subscriber::layer::SubscriberExt;
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let sink = std::sync::Arc::clone(&lines);
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || SinkWriter(std::sync::Arc::clone(&sink))),
        );
        // Scoped to this thread: the worker sees it only because spawning
        // carries the dispatcher along with the span.
        let (w, rx) = worker();
        tracing::subscriber::with_default(subscriber, || {
            let _open = tracing::info_span!("open_series", tab = 7).entered();
            spawn_task("test-span", w, || {
                tracing::info!("WORKER-EVENT");
                TaskResult::TraceStatus("done".into())
            });
            recv(&rx);
        });
        let out = String::from_utf8(lines.lock().unwrap().clone()).unwrap();
        let line = out
            .lines()
            .find(|l| l.contains("WORKER-EVENT"))
            .expect("logged");
        assert!(
            line.contains("open_series{tab=7}:task{kind=\"test-span\"}"),
            "{line}"
        );
    }

    struct SinkWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for SinkWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn send_reports_a_closed_app() {
        let (w, rx) = worker();
        drop(rx);
        assert!(!w.send(TaskResult::TraceStatus("x".into())));
    }
}
