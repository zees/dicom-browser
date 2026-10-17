# Plan 63 — Viewing Encapsulated PDF instances

Status: **proposal**. Rendering engine decided: **hayro** (§3).

---

## 1. Problem

An Encapsulated PDF instance (SOP Class `1.2.840.10008.5.1.4.1.1.104.1`,
usually Modality `DOC`) carries a complete PDF file in
*EncapsulatedDocument* (0042,0011, `OB`). Treatment summaries, physics QA
reports, consent forms and scanned referrals arrive this way, often in the
same study as the RT objects.

Today the browser can only show such an instance in the attribute viewer.
There the PDF is an opaque `OB` blob, and the only way to read it is
*Export value…* (plan-55 §8.2, `attribute_editor/edit/binary.rs`), which
writes the bytes to a file the user then opens elsewhere. `DOC` is in the
non-viewable modality list (`backend/modality.rs`), so there is no viewer
entry at all.

Goal: open an Encapsulated PDF instance and read the document **inside the
app**, in its own tab, from every backend (DIMSE, DICOMweb, folder, local
file), with a one-click way out to the system PDF viewer and to *Save PDF…*.

Non-goals: editing or annotating the PDF, text selection/copy, form filling,
printing. Other encapsulated document classes (CDA `…104.2`, STL `…104.3`,
OBJ `…104.4`, MTL `…104.5`) are out of scope; §8 notes how they fit later.

## 2. Model: the encapsulated-PDF instance

| Tag | Keyword | Use |
|---|---|---|
| (0042,0011) | EncapsulatedDocument | the PDF bytes |
| (0042,0012) | MIMETypeOfEncapsulatedDocument | must be `application/pdf` |
| (0042,0015) | EncapsulatedDocumentLength | true length; the `OB` value is padded to even length |
| (0042,0010) | DocumentTitle | tab label / header |
| (0028,0301) | BurnedInAnnotation | identifies the patient → show as a badge |
| (0040,A043) | ConceptNameCodeSequence | document type (header line) |
| (0042,0013) | SourceInstanceSequence | shown in the header (no navigation in v1) |

Extraction rule (new `dicomhelper::encapsulated_doc`, pure, unit-tested):

- Detect by SOP Class UID first, MIME type second. The modality is not
  reliable (`DOC` is typical, but `OT`, `SR` and empty values occur).
- Take the raw `OB` bytes. If *EncapsulatedDocumentLength* is present and
  ≤ the value length, truncate to it; otherwise strip a single trailing `0x00`
  pad byte. Do not trim beyond that: PDFs may legitimately end in whitespace
  after `%%EOF`.
- Sanity check the `%PDF-` header within the first 1 KiB. If it is missing,
  `warn!` and still hand the bytes to hayro (its fallback parser decides), but
  report the mismatch in the tab header.
- Parse leniently per the conventions: a missing title or length degrades
  with a `debug!`, a missing or empty document is an error shown in the tab,
  never a panic.

```rust
pub struct EncapsulatedPdf {
    pub bytes: std::sync::Arc<Vec<u8>>,
    pub title: String,
    pub concept: Option<String>,
    pub burned_in_annotation: Option<bool>,
    pub warnings: Vec<String>,
}
pub fn extract_pdf(obj: &DefaultDicomObject) -> Result<EncapsulatedPdf, String>;
pub fn is_encapsulated_pdf(sop_class_uid: &str, mime: Option<&str>) -> bool;
```

## 3. Rendering engine: hayro

**Decision:** `hayro = "0.8"` (pure Rust, `#![forbid(unsafe_code)]`,
MIT/Apache-2.0, CPU rasteriser on `vello_cpu`). Chosen over PDFium (a native
library to ship next to the binary, plus a "library not found" degraded
mode) and MuPDF (a C toolchain and libclang on every build machine). hayro
needs no packaging step and no runtime discovery, and builds like any other
crate on Windows and Linux. MSRV 1.92 ≤ the pinned 1.96.

What 0.8 provides (checked against the 0.8.0 sources):

- `hayro_syntax::Pdf::new(data)` / `new_with_password(data, pw)` →
  `Result<Pdf, LoadPdfError { Decryption(_), Invalid }>`. A broken xref table
  falls back to a reconstruction scan, which helps with PDFs damaged by
  careless DICOM wrapping. RC4/AES-encrypted files open; the crate README
  still says otherwise, but it is stale.
- Native JBIG2, JPEG 2000 and CCITT decoders (`hayro-jbig2`,
  `hayro-jpeg2000`, `hayro-ccitt`), which scanned referrals depend on.
- Default features `embed-fonts`, `embed-cmaps` and `simd`: the standard-14
  fonts and CJK CMaps are compiled in, so nothing has to be installed.
- `Pdf` is `Send + Sync` (it is `Arc`-based); `Page<'a>` borrows the `Pdf`.
  `RenderCache<'a>` is **not** `Send` (it uses `Rc` internally) and should be
  reused across renders of the same document → it lives on the render thread.
- `hayro::render(page, &cache, &InterpreterSettings, &RenderSettings,
  &PixmapSettings { x_scale, y_scale, bg_color })` → `vello_cpu::Pixmap`,
  premultiplied RGBA8 (`data_as_u8_slice`), which maps straight onto
  `egui::ColorImage::from_rgba_premultiplied`. Use `bg_color: WHITE`.
- `page.render_dimensions()` gives the page size in points, rotation already
  applied, so placeholders can be laid out before anything renders.

Known limits, accepted:

- **Speed.** Upstream says performance work has not started. A text page is
  fast, but a full-page 300 dpi scan at high zoom can take a noticeable
  fraction of a second. The design hides this: rendering happens off the UI
  thread at display resolution, visible pages first, stale requests dropped
  (§4). P0 measures it.
- Unsupported features (blend modes, knockout groups, colour-key masking)
  degrade the look of a few pages. Clinical reports rarely use them.
- Non-embedded, non-standard fonts fall back to the standard-14 fonts
  (wrong metrics, still readable). `InterpreterSettings::font_resolver` is
  the hook if that ever matters.
- There is no text extraction API to build search on (§8).

Wrapping: a thin, egui-free `model::pdf_doc` (open, page count, page sizes,
`render(page, width_px) -> RgbaPage`) keeps the `hayro`/`vello_cpu` types
out of the UI and the task handler. There is only one engine, so no trait is
needed.

Security: the PDF is untrusted input from a remote archive. hayro executes
no JavaScript and has no unsafe code. Links and launch actions are not
followed. A pathological file can at worst stall its own render thread
(§4), never the UI.

## 4. Threading and data flow

**One render thread per PDF tab.** It owns the `Pdf` and the `RenderCache`
for the tab's lifetime, because the cache is `!Send` and only pays off when
reused:

```
open instance ──► worker: backend.get_instance_object()
                   └─► TaskResult::InstanceFileReady { tab_id, obj }     (existing)
task_handler: extract_pdf(obj) ──► spawn pdf render thread(tab_id, bytes)
                   └─► TaskResult::PdfOpened { tab_id, page_sizes | error }
UI frame: visible pages missing at current width ──► req_tx.send(Render{page, width_px, generation})
render thread ──► TaskResult::PdfPageRendered { tab_id, page, width_px, generation, image }
task_handler: upload as TextureHandle into the tab's page cache
tab closed ──► drop req_tx ──► render thread exits (recv error)
```

- Results carry the **`TabId`**, never a tab position (CLAUDE.md invariant).
  A result for a closed tab is dropped.
- Parsing the PDF (`Pdf::new`) also runs on the render thread. It is cheap,
  but a 50 MB scan is not free.
- The request channel is coalescing. Before each render the thread drains its
  queue, drops requests whose `generation` (bumped on every zoom change) is
  stale, and renders the remaining ones in priority order: visible pages
  first, then one page above and below as prefetch. Fast scrolling or zooming
  therefore never builds a backlog.
- The texture cache holds rendered pages for the current width, with an LRU
  cap on total pixels (e.g. 64 MPixel). Other pages show a white placeholder
  of the right size (from `render_dimensions`), so the scroll extent is exact
  from the start.
- Render width = displayed width × `pixels_per_point`. While zooming, the
  stale texture is shown scaled until the sharp one arrives.
- A panic in hayro on a malformed file is caught (`catch_unwind` around the
  render call) and becomes a per-page error, so one bad page does not kill
  the thread.
- If P0 shows slow pages, `Pdf` being `Sync` allows a second render thread
  sharing an `Arc<Pdf>`, each with its own `RenderCache`. This is not in v1.

## 5. UI

New `TabContent::EncapsulatedPdf { sop_uid, diff_source, viewer: Box<PdfViewer>, loading }`.
It is shaped like `StructuredReport`, so dedup, diff, workspace and
"View DICOM attributes" follow the same paths. The viewer is
`src/ui/pdf_viewer.rs`.

Layout:

- **Header strip:** document title, concept name, *Burned-in annotation:
  YES* badge, page `n / N`, zoom (Fit width ▾ / Fit page / 50–400 %), and
  the buttons *Save PDF…*, *Open externally*. Extraction warnings appear as
  a small ⚠ with a tooltip.
- **Body:** a continuous vertical `ScrollArea` of pages, centred, with
  8 px gaps (`id_salt("pdf_viewer_scroll")`). The page indicator follows the
  topmost visible page. A page still rendering shows a subtle spinner on its
  placeholder.
- **Keys** (when the tab has focus): PgUp/PgDn, Home/End, Ctrl + wheel and
  Ctrl +/− to zoom, Ctrl 0 for fit width.
- **Error state** (`LoadPdfError::Invalid`, a password-protected file, or no
  document at all): a message plus the same two buttons, so the bytes are
  always reachable. For `Decryption`, the message reads "password-protected —
  open externally". A password prompt is §8.

*Save PDF…*: an `rfd` dialog with default name `<DocumentTitle or SOP UID>.pdf`.
It reuses the `extension_for_mime` / write logic from `binary.rs`; lift that
into `dicomhelper::encapsulated_doc` instead of duplicating it.

*Open externally*: write the bytes to a session temp dir (`TempDirGuard`
under the app temp root) and call the OS opener (the `open` crate, or the
existing launch helper if there is one). The guard lives on the tab. Deleting
the file on tab close is acceptable, because external viewers hold their own
copy or lock the file (on Windows a failed delete only `warn!`s, as
`TempDirGuard` already does).

## 6. Entry points

1. **Tree double-click** (`TreeAction::InstanceActivated` →
   `open_remote_instance_view`): route to the PDF tab when
   `is_encapsulated_pdf(sop_class_uid, None)`, next to the existing
   `is_structured_report` branch in `tree_actions/remote_open.rs`. Extend the
   dedup `matches!` to the new variant.
2. **Attribute tab context menu:** a new
   `SpecializedViewAction::EncapsulatedPdf` from `for_instance` (SOP class)
   gives *View PDF*, mirroring *View Structured Report*
   (`tabs/instance_tab_strip.rs`, `app_ui/tab_actions.rs`). Conversely, the PDF
   tab gets *View DICOM attributes*.
3. **Tree instance context menu:** *View PDF* for matching instances.
4. **Series level:** a `DOC` series with a single PDF instance opens it
   directly. With several, open the first and leave the rest in the tree (no
   series-level viewer; `series_viewer("DOC")` stays `None`).
5. **Local files** (open dialog, drag & drop, command line):
   `open_local_instance_file` dispatches by SOP class to a new
   `open_local_pdf_file`, the way `open_local_structured_report_file` does.
6. **Workspaces:** a new `TabKind::Pdf` saved via `remote_recipe` and
   restored in `ws_open_remote_instance` (same shape as `TabKind::Sr`).
   Older readers treat an unknown kind per the existing workspace rules (check
   that `TabKind` deserialisation is tolerant; if it is not, map it to
   `Attribute` on save, behind a version bump).

Every consumer of `TabContent::StructuredReport` (grep finds `diff.rs`,
`workspace_ops.rs`, `workspace_restore.rs`, `task_handler/browser.rs`,
`task_handler/attr_saved.rs`, `tabs/instance_tab_strip.rs`,
`tabs/tab_content_view.rs`) gets a matching arm. Where the behaviour is
identical, use or-patterns so the two cannot drift apart.

## 7. Steps

**P0 — Fidelity and timing check (2 h).** A throw-away bin in the scratch
area that renders a sample set with hayro to PNG at 150 dpi and times each
page: a LibreOffice report, vendor treatment summaries (Eclipse, RayStation,
Monaco, if the user has them), a scanned JBIG2/JPX referral, a CMYK document,
an encrypted file and a slightly corrupt one. Compare the output with a
reference viewer by eye. Record the per-page times here; they decide whether
§4's second render thread is needed. Also record the release-binary size
increase.

**P1 — Extraction.** `dicomhelper::encapsulated_doc` with `extract_pdf`,
`is_encapsulated_pdf` and the `binary.rs` helpers lifted in. Unit tests use
in-memory objects: odd/even length with pad, the length attribute
present/absent/wrong, a wrong MIME type, no document, a missing `%PDF-`
header.

**P2 — Renderer wrapper.** Add `hayro = "0.8"` and `model::pdf_doc`. Tests
build their PDFs with the existing `pdf-writer` dependency (no fixture
files): page count and sizes round-trip, a rendered page is the expected
pixel size and not blank, a rotated page reports swapped dimensions, and
garbage bytes return an error instead of panicking.

**P3 — Tab, render thread and viewer.** `TabContent::EncapsulatedPdf`, the
`PdfOpened` / `PdfPageRendered` `TaskResult`s, the per-tab render thread with
coalescing and `catch_unwind`, the texture LRU, and `ui/pdf_viewer.rs` with
the header, scroll, zoom and keys.

**P4 — Entry points.** §6 items 1–5, plus Save / Open externally.

**P5 — Workspaces.** §6 item 6.

**P6 — User docs.** A section in `doc/` on opening PDF documents, the
limits (password-protected files open externally) and Save / Open
externally.

## 8. Later

- **Password prompt** for encrypted PDFs (`Pdf::new_with_password` is
  already there).
- A second render thread, or a thumbnail sidebar, if P0 or use shows the need.
- **Text search/selection.** hayro has no text API. It would need a separate
  text extractor (e.g. `pdf-extract`/`lopdf`) mapped onto page coordinates,
  which is a project of its own.
- **CDA** (`…104.2`, `text/xml`): could reuse the XML tree from
  `dicomhelper::embedded_decode` in the same tab type.
- **STL/OBJ** (`…104.3/4`): a mesh view could share the MPR 3-D renderer.

## 9. Manual test checklist (user)

1. Folder connection: double-click a DOC/PDF instance. The PDF tab opens,
   the title appears in the tab label, and every page renders.
2. Same instance over DIMSE and DICOMweb: identical result; the UI stays
   responsive during the download.
3. Scroll a 50+ page document quickly, then zoom 50 % → 400 % → fit width.
   No UI stalls, pages sharpen after a moment, memory stays bounded.
4. A scanned (image-only) PDF renders, including at 400 %.
5. Double-click again: the existing tab is focused, not duplicated.
6. *Save PDF…*: the saved file opens in an external viewer and its byte size
   equals EncapsulatedDocumentLength.
7. *Open externally*: the system viewer opens the document.
8. Attribute tab of the same instance → *View PDF*; PDF tab → *View DICOM
   attributes*.
9. Open a local `.dcm` PDF file via File → Open and via drag & drop.
10. Save a workspace with a PDF tab, restart, and restore it.
11. A password-protected PDF shows the "open externally" message, and both
    buttons work.
12. A corrupt or non-PDF payload labelled PDF: an error appears in the tab
    and nothing panics.
