# Plan 63 — Previewing Encapsulated PDF instances

Status: **implemented** (P1–P7), pending the manual test (§9). Rendering
engine: **hayro** (§3). Scope: the in-app view is a **brief preview**; real
reading happens in the OS PDF viewer, one click away (§5). Where the code
departs from the text below, §10 says how and why.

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

Goals, from every backend (DIMSE, DICOMweb, folder, local file):

1. **Preview:** see what a document is (title, page count, the pages at
   fit-width) without leaving the app, to tell the right report from the
   wrong one.
2. **Open in the system PDF viewer** with one click, from the preview and
   directly from the tree, for actual reading, zooming, searching and
   printing.
3. **Save PDF…** to a chosen location.

Non-goals for the preview: zoom, text selection or search, links, forms,
annotations, printing. These are the system viewer's job, and the preview
deliberately does not compete with it. Other encapsulated document classes
(CDA `…104.2`, STL `…104.3`, OBJ `…104.4`, MTL `…104.5`) are out of scope
(§8).

## 2. Model: the encapsulated-PDF instance

| Tag | Keyword | Use |
|---|---|---|
| (0042,0011) | EncapsulatedDocument | the PDF bytes |
| (0042,0012) | MIMETypeOfEncapsulatedDocument | must be `application/pdf` |
| (0042,0015) | EncapsulatedDocumentLength | true length; the `OB` value is padded to even length |
| (0042,0010) | DocumentTitle | tab label / header / external file name |
| (0028,0301) | BurnedInAnnotation | identifies the patient → show as a badge |
| (0040,A043) | ConceptNameCodeSequence | document type (header line) |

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
/// `<DocumentTitle>.pdf`, sanitised for the file system; SOP UID if no title.
pub fn pdf_file_name(pdf: &EncapsulatedPdf, sop_uid: &str) -> String;
```

## 3. Rendering engine: hayro

**Decision:** `hayro = "0.8"` (pure Rust, `#![forbid(unsafe_code)]`,
MIT/Apache-2.0, CPU rasteriser on `vello_cpu`). Chosen over PDFium (a native
library to ship next to the binary, plus a "library not found" degraded
mode) and MuPDF (a C toolchain and libclang on every build machine). hayro
needs no packaging step and no runtime discovery, and builds like any other
crate on Windows and Linux. MSRV 1.92 ≤ the pinned 1.96. Because the preview
is not where real reading happens, hayro's imperfections (below) carry little
weight, and anything that looks wrong is one click from the system viewer.

What 0.8 provides (checked against the 0.8.0 sources):

- `hayro_syntax::Pdf::new(data)` → `Result<Pdf, LoadPdfError { Decryption(_), Invalid }>`.
  A broken xref table falls back to a reconstruction scan. RC4/AES-encrypted
  files with an empty user password open; the crate README still says
  otherwise, but it is stale.
- Native JBIG2, JPEG 2000 and CCITT decoders (scanned documents). The
  default features embed the standard-14 fonts and CJK CMaps.
- `Pdf` is `Send + Sync`; `Page<'a>` borrows it. `RenderCache<'a>` is
  **not** `Send` (it uses `Rc`) and should be reused across renders of the
  same document → it lives on the render thread.
- `hayro::render(page, &cache, &InterpreterSettings, &RenderSettings,
  &PixmapSettings { x_scale, y_scale, bg_color: WHITE })` →
  `vello_cpu::Pixmap`, premultiplied RGBA8, which maps straight onto
  `egui::ColorImage::from_rgba_premultiplied`.
- `page.render_dimensions()` gives the page size in points, rotation
  applied, so placeholders can be laid out before anything renders.

Known limits, accepted for a preview: performance work has not started
upstream (a dense scan can take a noticeable moment, which is hidden by
rendering off-thread); a few rare features (blend modes, knockout groups)
are unsupported; non-embedded non-standard fonts fall back to the standard
fonts.

Wrapping: a thin, egui-free `model::pdf_doc` (open, page count, page sizes,
`render(page, width_px) -> RgbaPage`) keeps the `hayro`/`vello_cpu` types
out of the UI and the task handler.

Security: the PDF is untrusted input from a remote archive. hayro executes
no JavaScript and has no unsafe code, and the preview follows no links or
actions. Opening externally hands the file to the user's own PDF viewer,
exactly as *Export value…* plus a double-click does today.

## 4. Preview rendering: threading and data flow

**One render thread per PDF tab.** It owns the `Pdf` and the `RenderCache`
for the tab's lifetime, because the cache is `!Send` and only pays off when
reused:

```
open instance ──► worker: backend.get_instance_object()
                   └─► TaskResult::InstanceFileReady { tab_id, obj }     (existing)
task_handler: extract_pdf(obj) ──► spawn pdf render thread(tab_id, bytes)
                   └─► TaskResult::PdfOpened { tab_id, page_sizes | error }
UI frame: visible pages missing at current width ──► req_tx.send(Render { page, width_px })
render thread ──► TaskResult::PdfPageRendered { tab_id, page, width_px, image }
task_handler: upload as TextureHandle into the tab's page cache
tab closed ──► drop req_tx ──► render thread exits (recv error)
```

- Results carry the **`TabId`**, never a tab position (CLAUDE.md invariant).
  A result for a closed tab is dropped.
- **Fit-width only.** The single render width is the panel width ×
  `pixels_per_point`, capped at 2000 px. It changes only when the panel is
  resized; a new request goes out once the width has been stable for
  ~150 ms, and the old textures are shown scaled until then.
- Before each render the thread drains its queue and skips requests for a
  width other than the newest one, so scrolling and resizing never build a
  backlog. Visible pages come first, then one page below as prefetch.
- Textures are kept for the visible pages ±2 and freed beyond that. Other
  pages show a white placeholder of the right aspect ratio (from
  `render_dimensions`), so the scroll extent is exact from the start.
- Parsing (`Pdf::new`) also runs on the render thread. A hayro panic on a
  malformed file is caught (`catch_unwind`, as in `trans_move_worker.rs`) and
  becomes a per-page error.
- The render time of each page is logged at `debug!`, so slow documents
  show up during normal use.

## 5. UI

New `TabContent::EncapsulatedPdf { sop_uid, diff_source, viewer: Box<PdfViewer>, loading }`.
It is shaped like `StructuredReport`, so dedup, diff, workspace and
"View DICOM attributes" follow the same paths. The viewer is
`src/ui/pdf_viewer.rs`.

- **Header strip:** document title and concept name, then *n pages*, then a
  *Burned-in annotation: YES* badge. Extraction warnings appear as a small ⚠
  with a tooltip. On the right, the **primary button *Open in PDF viewer***
  (accent-coloured, the most prominent control on the tab) and a secondary
  *Save PDF…*.
- **Body:** a continuous vertical `ScrollArea` of pages at fit-width with
  8 px gaps (`id_salt("pdf_viewer_scroll")`), plus a small `n / N` page
  indicator that follows the topmost visible page. There is no zoom control,
  and double-clicking a page opens it in the system viewer (the natural "I
  want to read this" gesture).
- **Error state** (`Invalid`, password-protected, no document): a message
  plus the same two buttons. *Open in PDF viewer* is the way forward there,
  since the system viewer can prompt for a password.

### 5.1 Open in PDF viewer

- Add `open_file(path)` to `src/reveal.rs`, next to `open_folder`, using the
  same per-platform program matrix (`explorer.exe` / `open` / `xdg-open`), the
  same spawn-and-drop behaviour, and the same `Err` → status line handling. No
  new crate.
- **Where the file goes.** One directory per app session,
  `temp_dir()/dicom-browser-pdf-<uuid>/`, created lazily and held by a
  `TempDirGuard` on the app (not on the tab). Closing the preview tab must not
  delete a file the system viewer still has open; the directory goes when the
  app exits. At startup, sweep `dicom-browser-pdf-*` directories older than
  a day: a crash skips the guard, and these files carry patient data.
- On Unix, create the directory with mode `0700`, because `/tmp` is shared
  and the PDF is PHI. On Windows `temp_dir()` is already per-user.
- **File name:** `pdf_file_name`, so the system viewer's title bar and
  taskbar show *Treatment Summary.pdf*, not a UUID. On a name clash within
  the session, append the SOP UID's last 8 characters. Opening the same
  instance twice reuses the file it already wrote.
- Writing the file is fast (bytes are already in memory), so it runs on the
  UI thread when opened from the preview. From the tree (§6 item 3) a worker
  fetches first.

## 6. Entry points

1. **Tree double-click** (`TreeAction::InstanceActivated` →
   `open_remote_instance_view`): open the preview tab when
   `is_encapsulated_pdf(sop_class_uid, None)`, next to the existing
   `is_structured_report` branch in `tree_actions/remote_open.rs`. Extend the
   dedup `matches!` to the new variant.
2. **Tree instance context menu, *Preview PDF***: same as the double-click.
3. **Tree instance context menu, *Open in PDF viewer***: no tab. A worker
   fetches the instance (`get_instance_object`), extracts the PDF, writes the
   file (§5.1) and opens it. It reports back with `TaskResult::PdfExternalOpened
   { result }`, which only sets the status line. This is the fast path for
   users who already know which document they want.
4. **Attribute tab context menu:** a new
   `SpecializedViewAction::EncapsulatedPdf` from `for_instance` (SOP class)
   gives *Preview PDF* and *Open in PDF viewer*, mirroring *View Structured
   Report* (`tabs/instance_tab_strip.rs`, `app_ui/tab_actions.rs`). The
   preview tab gets *View DICOM attributes*.
5. **Series level:** a `DOC` series with a single PDF instance previews it
   directly. With several, preview the first and leave the rest in the tree
   (no series-level viewer; `series_viewer("DOC")` stays `None`).
6. **Local files** (open dialog, drag & drop, command line):
   `open_local_instance_file` dispatches by SOP class to a new
   `open_local_pdf_file`, the way `open_local_structured_report_file` does.
7. **Workspaces:** a new `TabKind::Pdf` saved via `remote_recipe` and
   restored in `ws_open_remote_instance` (same shape as `TabKind::Sr`).
   Check that `TabKind` deserialisation in older readers tolerates an unknown
   kind; if it does not, save the tab as `Attribute`, behind a version bump.

Every consumer of `TabContent::StructuredReport` (grep finds `diff.rs`,
`workspace_ops.rs`, `workspace_restore.rs`, `task_handler/browser.rs`,
`task_handler/attr_saved.rs`, `tabs/instance_tab_strip.rs`,
`tabs/tab_content_view.rs`) gets a matching arm. Where the behaviour is
identical, use or-patterns so the two cannot drift apart.

## 7. Steps

**P1 — Extraction.** `dicomhelper::encapsulated_doc` with `extract_pdf`,
`is_encapsulated_pdf`, `pdf_file_name` and the `binary.rs` export helpers
lifted in. Unit tests use in-memory objects: odd/even length with pad, the
length attribute present/absent/wrong, a wrong MIME type, no document, a
missing `%PDF-` header, file-name sanitising (`/`, `\`, `:`, reserved
Windows names, empty title).

**P2 — Renderer wrapper.** Add `hayro = "0.8"` and `model::pdf_doc`. Tests
build their PDFs with the existing `pdf-writer` dependency (no fixture
files): page count and sizes round-trip, a rendered page is the expected
pixel size and not blank, a rotated page reports swapped dimensions, and
garbage bytes return an error instead of panicking.

**P3 — Preview tab.** `TabContent::EncapsulatedPdf`, the `PdfOpened` /
`PdfPageRendered` `TaskResult`s, the per-tab render thread, the texture
window, and `ui/pdf_viewer.rs` (header with *Save PDF…*, fit-width scroll,
page indicator, error state). The header leaves room for the primary button
that P5 adds.

**P4 — Preview entry points.** §6 items 1, 2, 5 and 6, plus the *Preview
PDF* half of item 4. After this step the preview is usable end to end.

**P5 — External open.** `reveal::open_file`, the session PDF directory
(lazy, `0700`, startup sweep), the primary *Open in PDF viewer* button and
page double-click in the preview, and the tree / attribute-tab *Open in PDF
viewer* entries (§6 item 3 and the rest of item 4).

**P6 — Workspaces.** §6 item 7.

**P7 — User docs.** A section in `doc/`: preview vs. *Open in PDF viewer*,
where the temporary copies live and when they are removed.

## 8. Later

- **CDA** (`…104.2`, `text/xml`): could reuse the XML tree from
  `dicomhelper::embedded_decode` in the same tab type, with *Open in PDF
  viewer* generalised to *Open externally* by MIME type.
- **STL/OBJ** (`…104.3/4`): *Open externally* hands them to the system's
  3-D viewer the same way; a mesh view could share the MPR 3-D renderer.

Deliberately not planned: zoom, search, text selection or a thumbnail
sidebar in the preview. If those are wanted, the system viewer is the answer.

## 9. Manual test checklist (user)

1. Folder connection: double-click a DOC/PDF instance. The preview tab
   opens, the title appears in the tab label, and every page renders at
   fit-width.
2. Same instance over DIMSE and DICOMweb: identical result; the UI stays
   responsive during the download.
3. Scroll a 50+ page document quickly, then resize the window. No UI stalls,
   pages re-sharpen shortly after the resize, memory stays bounded.
4. A scanned (image-only) PDF previews correctly.
5. *Open in PDF viewer* (button, and double-click on a page): the system
   viewer opens and its title shows the document title. Close the preview
   tab: the document stays open in the system viewer.
6. Tree context menu → *Open in PDF viewer* on an instance that has no tab:
   the system viewer opens and no tab appears.
7. Quit the app: the `dicom-browser-pdf-*` temp directory is gone. Kill the
   app instead: the directory is removed at the next start once it is a day
   old.
8. *Save PDF…*: the saved file opens in an external viewer and its byte size
   equals EncapsulatedDocumentLength.
9. Double-click the instance again: the existing tab is focused, not
   duplicated.
10. Attribute tab of the same instance → *Preview PDF* / *Open in PDF
    viewer*; preview tab → *View DICOM attributes*.
11. Open a local `.dcm` PDF file via File → Open and via drag & drop.
12. Save a workspace with a preview tab, restart, and restore it.
13. A password-protected PDF: the preview shows the error state, and *Open in
    PDF viewer* lets the system viewer ask for the password.
14. A corrupt or non-PDF payload labelled PDF: an error appears in the tab
    and nothing panics.

## 10. Implementation notes

What was built differs from the text above in these places:

- **Render replies don't go through `TaskResult` (§4).** The render thread
  answers over a channel the `PdfViewer` owns (`ui/pdf_viewer/render.rs`), the
  way the MPR structure-mask builder does. The viewer drains it at the start of
  `show` and uploads textures there. That removes `PdfOpened` /
  `PdfPageRendered` and the `TabId` lookup: the channel *is* the tab, and
  closing the tab drops both ends, so the thread exits. The thread is spawned
  lazily on the first `show` after extraction, because it needs the
  `egui::Context` for repaints. The only new `TaskResult` is
  `PdfExternalOpened` (tree *Open in PDF viewer*).
- **Requests replace the queue.** The viewer sends `Want { pages, width_px }`
  (visible pages first, then one prefetch) only when that list changes. The
  thread replaces its queue with each one, and keeps a `done` set so that a
  `Want` crossing a reply in flight doesn't render the same page twice. The
  viewer reports evicted textures (`Evicted`) so those pages can be rendered
  again later.
- **Workspaces (§6 item 7).** `TabKind` is a strict serde enum: an unknown
  kind fails the whole workspace in older builds. So a preview tab is saved as
  `kind: "attribute"` plus `pdf_preview: true` (omitted when false). Older
  builds ignore the unknown field and open an attribute tab. No schema bump,
  and no `TabKind::Pdf`.
- **Local files (§6 item 6).** The dispatch sits in `open_local_instance_file`
  itself (`open_local_file(path, preview_pdf)`).
  `open_local_instance_attributes` is the non-dispatching variant, used by
  *View DICOM attributes* on a local preview tab so it doesn't loop back.
- **Tab titles.** `instance_title` labels an Encapsulated PDF by *Document
  Title* (then Series Description), keyed by SOP Class, for preview and
  attribute tabs alike.
- **Dev builds** compile hayro and vello at `opt-level = 2`
  (`Cargo.toml`). Unoptimised, a dense page takes seconds to render.
- **`extract_pdf`** takes `&InMemDicomObject` (a `DefaultDicomObject` derefs
  to it), so the unit tests can build bare objects. `extension_for_mime` moved
  from `binary.rs` into `encapsulated_doc`, and `report_dicom` re-exports
  `ENCAPSULATED_PDF_STORAGE` from there.
- **Temp directory (§5.1)** lives in `app/pdf_external.rs`
  (`PdfSessionDir`, shared as an `Arc` with the tree workers; it is removed
  when the last holder drops, i.e. at app exit). A title clash gets
  `" <last 8 of SOP UID>"` appended. The stale sweep runs on the startup
  cache-pruning thread.

