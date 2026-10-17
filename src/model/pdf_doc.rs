//! A thin, egui-free wrapper around the `hayro` PDF rasteriser (plan-63 §3).
//!
//! Keeps the `hayro`/`vello_cpu` types out of the UI and the task handler: a
//! [`PdfDoc`] opens a document and reports its page sizes, a [`PdfRenderer`]
//! turns one page into premultiplied RGBA at a requested width, or into its
//! text layer ([`PageText`]) for search.
//!
//! `hayro`'s render cache is `!Send` and borrows the document, so a renderer
//! lives on the thread that created it, next to the [`PdfDoc`] it borrows; the
//! preview keeps one such thread per tab (`app::pdf_render`).

use std::sync::Arc;

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, TransformExt, interpret_page,
};
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::{self, BezPath, Point};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

use super::pdf_text::{PageRect, PageText, TextGlyph};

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
            text_cache: InterpreterCache::new(),
            settings: InterpreterSettings::default(),
        }
    }
}

/// Renders pages of one [`PdfDoc`], sharing fonts and decoded resources
/// between them.
pub struct PdfRenderer<'a> {
    doc: &'a PdfDoc,
    cache: RenderCache<'a>,
    /// `RenderCache` keeps its interpreter cache private, so text extraction
    /// has its own: the fonts get parsed a second time, once per document.
    text_cache: InterpreterCache<'a>,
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

    /// The text layer of page `index`, in points from the page's top-left
    /// corner (the frame [`PdfDoc::page_sizes`] describes). Invisible text — an
    /// OCR layer over a scan — counts. Empty for an index out of range.
    pub fn page_text(&self, index: usize) -> PageText {
        let Some(page) = self.doc.pdf.pages().get(index) else {
            return PageText::default();
        };
        let (w, h) = page.render_dimensions();
        let mut ctx = Context::new(
            page.initial_transform(true).to_kurbo(),
            kurbo::Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
            &self.text_cache,
            page.xref(),
            self.settings.clone(),
        );
        let mut collector = GlyphCollector::default();
        interpret_page(page, &mut ctx, &mut collector);
        PageText::new(&collector.glyphs)
    }
}

/// Glyph-space extent of a glyph box (1000 units per em): a typical descender
/// and ascender, since the fonts' own metrics aren't exposed.
const GLYPH_DESCENT: f64 = -200.0;
const GLYPH_ASCENT: f64 = 800.0;
/// Advance assumed for a glyph whose width is unknown (Type 3 fonts).
const FALLBACK_ADVANCE: f64 = 500.0;

/// A [`Device`] that draws nothing and records each glyph's text and box.
#[derive(Default)]
struct GlyphCollector {
    glyphs: Vec<TextGlyph>,
}

impl<'a> Device<'a> for GlyphCollector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        for g in run.glyphs() {
            let text = match g.as_unicode() {
                Some(BfString::Char(c)) => c.to_string(),
                Some(BfString::String(s)) => s,
                None => continue,
            };
            let advance = match &**g {
                Glyph::Outline(o) => o
                    .advance_width()
                    .filter(|w| *w > 0.0)
                    .map_or(FALLBACK_ADVANCE, f64::from),
                Glyph::Type3(_) => FALLBACK_ADVANCE,
            };
            let t = props.transform * g.transform();
            let corners = [
                (0.0, GLYPH_DESCENT),
                (advance, GLYPH_DESCENT),
                (0.0, GLYPH_ASCENT),
                (advance, GLYPH_ASCENT),
            ]
            .map(|(x, y)| t * Point::new(x, y));
            let min = |f: fn(&Point) -> f64| corners.iter().map(f).fold(f64::INFINITY, f64::min);
            let max =
                |f: fn(&Point) -> f64| corners.iter().map(f).fold(f64::NEG_INFINITY, f64::max);
            let (x0, x1) = (min(|p| p.x) as f32, max(|p| p.x) as f32);
            let (y0, y1) = (min(|p| p.y) as f32, max(|p| p.y) as f32);
            if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
                continue;
            }
            // A ligature ("ﬁ" → "fi") shares its box out evenly.
            let n = text.chars().count().max(1) as f32;
            let step = (x1 - x0) / n;
            for (k, ch) in text.chars().enumerate() {
                let left = x0 + step * k as f32;
                self.glyphs.push(TextGlyph {
                    ch,
                    rect: PageRect {
                        x0: left,
                        y0,
                        x1: left + step,
                        y1,
                    },
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::pdf_text::Query;
    use pdf_writer::{Content, Finish, Name, Pdf as PdfWriter, Rect, Ref, Str};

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

    /// A 200 × 400 pt page with `lines` in 10 pt Helvetica, one per
    /// `(x, y)` in PDF user space (origin bottom-left), each word set with
    /// its own `Tj` and no space glyph between words — as many generators do.
    fn make_text_pdf(lines: &[(f32, f32, &[&str])]) -> Vec<u8> {
        let mut pdf = PdfWriter::new();
        let (catalog_id, tree_id, page_id, content_id, font_id) = (
            Ref::new(1),
            Ref::new(2),
            Ref::new(3),
            Ref::new(4),
            Ref::new(5),
        );
        pdf.catalog(catalog_id).pages(tree_id);
        pdf.pages(tree_id).kids([page_id]).count(1);
        let mut page = pdf.page(page_id);
        page.media_box(Rect::new(0.0, 0.0, 200.0, 400.0));
        page.parent(tree_id);
        page.contents(content_id);
        page.resources().fonts().pair(Name(b"F1"), font_id);
        page.finish();
        pdf.type1_font(font_id).base_font(Name(b"Helvetica"));
        let mut content = Content::new();
        for &(x, y, words) in lines {
            content.begin_text();
            content.set_font(Name(b"F1"), 10.0);
            content.next_line(x, y);
            for w in words {
                content.show(Str(w.as_bytes()));
                // Move on by the word's rough width plus a word gap.
                content.next_line(6.0 * w.len() as f32 + 4.0, 0.0);
            }
            content.end_text();
        }
        pdf.stream(content_id, &content.finish());
        pdf.finish()
    }

    #[test]
    fn page_text_finds_words_where_they_are_drawn() {
        let doc = open(make_text_pdf(&[
            (20.0, 350.0, &["Total", "Dose"]),
            (20.0, 50.0, &["Dose", "per", "fraction"]),
        ]));
        let text = doc.renderer().page_text(0);
        assert!(!text.is_empty());

        let found = text.find(&Query::new("total dose"));
        assert_eq!(found.len(), 1);
        let r = found[0][0];
        // Baseline 350 pt up is 50 pt down from the top; the box straddles it.
        assert!((18.0..22.0).contains(&r.x0), "{r:?}");
        assert!(r.y0 < 50.0 && r.y1 > 45.0 && r.y1 < 55.0, "{r:?}");

        let doses = text.find(&Query::new("DOSE"));
        assert_eq!(doses.len(), 2);
        assert!(doses[1][0].y0 > 340.0, "{:?}", doses[1]);
        assert_eq!(text.find(&Query::new("per fraction")).len(), 1);
    }

    #[test]
    fn a_page_without_text_has_an_empty_text_layer() {
        let doc = open(make_pdf(&[(100.0, 100.0, 0)]));
        let renderer = doc.renderer();
        assert!(renderer.page_text(0).is_empty());
        assert!(renderer.page_text(7).is_empty());
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        assert!(PdfDoc::open(Arc::new(b"definitely not a pdf".to_vec())).is_err());
        assert!(PdfDoc::open(Arc::new(Vec::new())).is_err());
        assert!(PdfDoc::open(Arc::new(b"%PDF-1.7\n%%EOF\n".to_vec())).is_err());
    }
}
