//! A thin, egui-free wrapper around the `hayro` PDF rasteriser (plan-63 §3).
//!
//! Keeps the `hayro`/`vello_cpu` types out of the UI and the task handler: a
//! [`PdfDoc`] opens a document and reports its page sizes, a [`PdfRenderer`]
//! turns one page into premultiplied RGBA at a requested width.
//!
//! `hayro`'s render cache is `!Send` and borrows the document, so a renderer
//! lives on the thread that created it, next to the [`PdfDoc`] it borrows; the
//! preview keeps one such thread per tab (`app::pdf_render`).

use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// Widest page bitmap rendered, in pixels: the preview's fit-width cap.
pub const MAX_RENDER_WIDTH_PX: u32 = 2000;

/// An opened PDF document.
pub struct PdfDoc {
    pdf: Pdf,
}

/// Why a document did not open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfOpenError {
    /// Encrypted with a password other than the empty one.
    Encrypted,
    /// Not a PDF the parser could make sense of, even after an xref rebuild.
    Invalid,
}

impl std::fmt::Display for PdfOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encrypted => f.write_str("The PDF is password-protected."),
            Self::Invalid => f.write_str("The document is not a readable PDF."),
        }
    }
}

/// One rendered page: premultiplied RGBA8, row-major, `width × height`.
pub struct RgbaPage {
    pub width: usize,
    pub height: usize,
    pub rgba_premultiplied: Vec<u8>,
}

impl PdfDoc {
    pub fn open(bytes: Arc<Vec<u8>>) -> Result<Self, PdfOpenError> {
        match Pdf::new(bytes) {
            Ok(pdf) => Ok(Self { pdf }),
            Err(LoadPdfError::Decryption(_)) => Err(PdfOpenError::Encrypted),
            Err(LoadPdfError::Invalid) => Err(PdfOpenError::Invalid),
        }
    }

    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Each page's `(width, height)` in points, rotation applied — what a
    /// placeholder needs to have the right aspect ratio before it renders.
    pub fn page_sizes(&self) -> Vec<(f32, f32)> {
        self.pdf
            .pages()
            .iter()
            .map(|p| p.render_dimensions())
            .collect()
    }

    /// A renderer over this document; reuse it for every page.
    pub fn renderer(&self) -> PdfRenderer<'_> {
        PdfRenderer {
            doc: self,
            cache: RenderCache::new(),
            settings: InterpreterSettings::default(),
        }
    }
}

/// Renders pages of one [`PdfDoc`], sharing fonts and decoded resources
/// between them.
pub struct PdfRenderer<'a> {
    doc: &'a PdfDoc,
    cache: RenderCache<'a>,
    settings: InterpreterSettings,
}

impl PdfRenderer<'_> {
    /// Render page `index` scaled to `width_px` wide (capped at
    /// [`MAX_RENDER_WIDTH_PX`]) on white. `None` for an index out of range or
    /// a page with no extent.
    pub fn render(&self, index: usize, width_px: u32) -> Option<RgbaPage> {
        let page = self.doc.pdf.pages().get(index)?;
        let (w_pt, h_pt) = page.render_dimensions();
        if !(w_pt > 0.0 && h_pt > 0.0) {
            return None;
        }
        let width_px = width_px.clamp(1, MAX_RENDER_WIDTH_PX) as f32;
        let mut scale = width_px / w_pt;
        // The rasteriser addresses pixels with `u16`; a very tall page at
        // fit-width must not overflow that.
        let max_side = f32::from(u16::MAX);
        if h_pt * scale > max_side {
            scale = max_side / h_pt;
        }
        let pixmap = hayro::render(
            page,
            &self.cache,
            &self.settings,
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let width = usize::from(pixmap.width());
        let height = usize::from(pixmap.height());
        if width == 0 || height == 0 {
            return None;
        }
        Some(RgbaPage {
            width,
            height,
            rgba_premultiplied: pixmap.data_as_u8_slice().to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_writer::{Content, Finish, Pdf as PdfWriter, Rect, Ref};

    /// A PDF with one page per `(width, height, rotate)`, each page a black
    /// square in its lower-left quarter.
    fn make_pdf(pages: &[(f32, f32, i32)]) -> Vec<u8> {
        let mut pdf = PdfWriter::new();
        let catalog_id = Ref::new(1);
        let tree_id = Ref::new(2);
        let page_ids: Vec<Ref> = (0..pages.len())
            .map(|i| Ref::new(3 + 2 * i as i32))
            .collect();
        pdf.catalog(catalog_id).pages(tree_id);
        pdf.pages(tree_id)
            .kids(page_ids.iter().copied())
            .count(pages.len() as i32);
        for (i, &(w, h, rotate)) in pages.iter().enumerate() {
            let content_id = Ref::new(page_ids[i].get() + 1);
            let mut page = pdf.page(page_ids[i]);
            page.media_box(Rect::new(0.0, 0.0, w, h));
            page.parent(tree_id);
            page.contents(content_id);
            if rotate != 0 {
                page.rotate(rotate);
            }
            page.finish();
            let mut content = Content::new();
            content.set_fill_gray(0.0);
            content.rect(0.0, 0.0, w / 2.0, h / 2.0);
            content.fill_nonzero();
            pdf.stream(content_id, &content.finish());
        }
        pdf.finish()
    }

    fn open(bytes: Vec<u8>) -> PdfDoc {
        PdfDoc::open(Arc::new(bytes)).expect("opens")
    }

    #[test]
    fn page_count_and_sizes_round_trip() {
        let doc = open(make_pdf(&[(595.0, 842.0, 0), (842.0, 595.0, 0)]));
        assert_eq!(doc.page_count(), 2);
        assert_eq!(doc.page_sizes(), vec![(595.0, 842.0), (842.0, 595.0)]);
    }

    #[test]
    fn a_rotated_page_reports_swapped_dimensions() {
        let doc = open(make_pdf(&[(200.0, 400.0, 90)]));
        assert_eq!(doc.page_sizes(), vec![(400.0, 200.0)]);
    }

    #[test]
    fn a_rendered_page_has_the_requested_width_and_is_not_blank() {
        let doc = open(make_pdf(&[(200.0, 400.0, 0)]));
        let renderer = doc.renderer();
        let page = renderer.render(0, 100).expect("renders");
        assert_eq!(page.width, 100);
        assert_eq!(page.height, 200);
        assert_eq!(page.rgba_premultiplied.len(), 100 * 200 * 4);
        let px = |x: usize, y: usize| {
            let i = (y * page.width + x) * 4;
            &page.rgba_premultiplied[i..i + 4]
        };
        // Top-right is the white background, bottom-left the black square.
        assert_eq!(px(90, 10), &[255, 255, 255, 255]);
        assert_eq!(px(10, 190), &[0, 0, 0, 255]);
    }

    #[test]
    fn the_render_width_is_capped() {
        let doc = open(make_pdf(&[(100.0, 100.0, 0)]));
        let page = doc.renderer().render(0, 10_000).expect("renders");
        assert_eq!(page.width, MAX_RENDER_WIDTH_PX as usize);
    }

    #[test]
    fn an_out_of_range_page_renders_nothing() {
        let doc = open(make_pdf(&[(100.0, 100.0, 0)]));
        assert!(doc.renderer().render(1, 100).is_none());
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(PdfDoc::open(Arc::new(b"definitely not a pdf".to_vec())).is_err());
        assert!(PdfDoc::open(Arc::new(Vec::new())).is_err());
        assert!(PdfDoc::open(Arc::new(b"%PDF-1.7\n%%EOF\n".to_vec())).is_err());
    }
}
