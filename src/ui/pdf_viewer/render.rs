//! The preview's render thread (plan-63 §4): one per PDF tab.
//!
//! It owns the parsed document and `hayro`'s render cache for the tab's
//! lifetime — the cache is `!Send` and only pays off when reused — and talks to
//! its [`super::PdfViewer`] over a private pair of channels. Closing the tab
//! drops the viewer and with it the request sender, so the thread's `recv`
//! fails and it exits; a reply into a dropped receiver ends it the same way.

use std::collections::{HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::time::Instant;

use log::{debug, warn};

use crate::model::pdf_doc::{PdfDoc, RgbaPage};

pub(super) enum Request {
    /// Render these pages, in this order, at `width_px`. Replaces whatever was
    /// still queued: the newest wish is the only one that matters, so
    /// scrolling and resizing never build a backlog.
    Want { pages: Vec<usize>, width_px: u32 },
    /// The viewer dropped these pages' textures; render them again if they
    /// are wanted later.
    Evicted(Vec<usize>),
}

pub(super) enum Reply {
    /// Page sizes in points, or why the document did not open.
    Opened(Result<Vec<(f32, f32)>, String>),
    Page {
        page: usize,
        width_px: u32,
        result: Result<RgbaPage, String>,
    },
}

pub(super) fn spawn(
    bytes: Arc<Vec<u8>>,
    ctx: egui::Context,
) -> (mpsc::Sender<Request>, mpsc::Receiver<Reply>) {
    let (req_tx, req_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    if let Err(e) = std::thread::Builder::new()
        .name("pdf-render".to_owned())
        .spawn(move || run(bytes, req_rx, reply_tx, ctx))
    {
        warn!("[PDF] could not start the render thread: {e}");
    }
    (req_tx, reply_rx)
}

/// What is queued, at which width, and what has already been delivered.
#[derive(Default)]
struct Queue {
    width_px: u32,
    pending: VecDeque<usize>,
    /// Pages sent at `width_px` and not evicted since: a `Want` that crossed
    /// a reply in flight must not render the page twice.
    done: HashSet<usize>,
}

impl Queue {
    fn apply(&mut self, req: Request) {
        match req {
            Request::Want { pages, width_px } => {
                if width_px != self.width_px {
                    self.width_px = width_px;
                    self.done.clear();
                }
                self.pending.clear();
                let mut seen = HashSet::new();
                self.pending.extend(
                    pages
                        .into_iter()
                        .filter(|p| !self.done.contains(p) && seen.insert(*p)),
                );
            }
            Request::Evicted(pages) => {
                for p in pages {
                    self.done.remove(&p);
                }
            }
        }
    }

    fn next(&mut self) -> Option<usize> {
        let page = self.pending.pop_front()?;
        self.done.insert(page);
        Some(page)
    }
}

fn run(
    bytes: Arc<Vec<u8>>,
    requests: mpsc::Receiver<Request>,
    replies: mpsc::Sender<Reply>,
    ctx: egui::Context,
) {
    let opened = catch_unwind(AssertUnwindSafe(|| PdfDoc::open(bytes)));
    let doc = match opened {
        Ok(Ok(doc)) if doc.page_count() > 0 => doc,
        Ok(Ok(_)) => {
            let _ = replies.send(Reply::Opened(Err("The PDF has no pages.".to_owned())));
            ctx.request_repaint();
            return;
        }
        Ok(Err(e)) => {
            let _ = replies.send(Reply::Opened(Err(e.to_string())));
            ctx.request_repaint();
            return;
        }
        Err(p) => {
            warn!("[PDF] parser panicked: {}", panic_message(&p));
            let _ = replies.send(Reply::Opened(Err(
                "The PDF could not be read (the parser failed).".to_owned(),
            )));
            ctx.request_repaint();
            return;
        }
    };
    if replies.send(Reply::Opened(Ok(doc.page_sizes()))).is_err() {
        return;
    }
    ctx.request_repaint();

    let renderer = doc.renderer();
    let mut queue = Queue::default();
    loop {
        if queue.pending.is_empty() {
            match requests.recv() {
                Ok(req) => queue.apply(req),
                Err(_) => return,
            }
        }
        // Before each render, take everything that arrived meanwhile.
        while let Ok(req) = requests.try_recv() {
            queue.apply(req);
        }
        let Some(page) = queue.next() else {
            continue;
        };
        let width_px = queue.width_px;
        let started = Instant::now();
        let result = match catch_unwind(AssertUnwindSafe(|| renderer.render(page, width_px))) {
            Ok(Some(img)) => Ok(img),
            Ok(None) => Err("The page has no content area.".to_owned()),
            Err(p) => {
                warn!(
                    "[PDF] renderer panicked on page {}: {}",
                    page + 1,
                    panic_message(&p)
                );
                Err("The page could not be rendered.".to_owned())
            }
        };
        debug!(
            "[PDF] page {} at {width_px} px rendered in {:.0?}",
            page + 1,
            started.elapsed()
        );
        if replies
            .send(Reply::Page {
                page,
                width_px,
                result,
            })
            .is_err()
        {
            return;
        }
        ctx.request_repaint();
    }
}

fn panic_message(p: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(pages: &[usize], width_px: u32) -> Request {
        Request::Want {
            pages: pages.to_vec(),
            width_px,
        }
    }

    #[test]
    fn a_new_want_replaces_the_queue() {
        let mut q = Queue::default();
        q.apply(want(&[0, 1, 2], 800));
        q.apply(want(&[5, 6], 800));
        assert_eq!(q.pending, [5, 6]);
    }

    #[test]
    fn a_delivered_page_is_not_rendered_again_at_the_same_width() {
        let mut q = Queue::default();
        q.apply(want(&[0, 1], 800));
        assert_eq!(q.next(), Some(0));
        // The viewer has not seen page 0 yet and asks again.
        q.apply(want(&[0, 1, 2], 800));
        assert_eq!(q.pending, [1, 2]);
    }

    #[test]
    fn a_new_width_renders_everything_again() {
        let mut q = Queue::default();
        q.apply(want(&[0], 800));
        q.next();
        q.apply(want(&[0], 1000));
        assert_eq!(q.pending, [0]);
    }

    #[test]
    fn an_evicted_page_can_be_wanted_again() {
        let mut q = Queue::default();
        q.apply(want(&[3], 800));
        q.next();
        q.apply(Request::Evicted(vec![3]));
        q.apply(want(&[3], 800));
        assert_eq!(q.pending, [3]);
    }

    #[test]
    fn duplicates_in_a_want_are_dropped() {
        let mut q = Queue::default();
        q.apply(want(&[1, 1, 2], 800));
        assert_eq!(q.pending, [1, 2]);
    }
}
