//! Carrying the tracing context onto another thread (plan-86 §3.4).
//!
//! A new thread starts with no current span, so a worker's events would lose
//! the context of the action that started it. [`TraceContext`] captures the
//! span and the dispatcher on the spawning thread and re-enters both on the
//! new one. The dispatcher matters for a scoped subscriber (tests): the
//! global one needs no carrying, but carrying it costs one `Arc` clone.

use tracing::{Dispatch, Span, dispatcher};

#[derive(Clone)]
pub struct TraceContext {
    dispatch: Dispatch,
    span: Span,
}

impl TraceContext {
    /// The current thread's span.
    pub fn current() -> Self {
        Self::with_span(Span::current())
    }

    /// `span`, created on the current thread, to be entered elsewhere.
    pub fn with_span(span: Span) -> Self {
        Self {
            dispatch: dispatcher::get_default(Dispatch::clone),
            span,
        }
    }

    /// Run `f` inside the captured context.
    pub fn in_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        dispatcher::with_default(&self.dispatch, || self.span.in_scope(f))
    }
}
