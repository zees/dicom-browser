//! The run report as a PDF — what the Strict preset leaves behind as evidence.
//!
//! The PDF is rendered from the report's own Markdown ([`RunReport::to_markdown`])
//! so the two can never say different things. Only the subset that report
//! writes is understood: `#` / `##` / `###` headings, `- ` bullets, paragraphs, pipe
//! tables (with `<br>` inside cells), `---` rules, and `**bold**` / `` `code` ``
//! markers, which are dropped.
//!
//! Text is set in the standard Helvetica fonts with WinAnsi encoding, so no
//! font file is needed and the file opens anywhere. Characters outside that
//! encoding are replaced (an arrow by `->`, anything else by `?`).
//!
//! [`RunReport::to_markdown`]: super::RunReport::to_markdown

use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const MARGIN: f32 = 50.0;
const FOOTER_Y: f32 = 28.0;
const TEXT_W: f32 = PAGE_W - 2.0 * MARGIN;

const BODY: f32 = 9.5;
const TABLE: f32 = 8.0;
const H1: f32 = 16.0;
const H2: f32 = 12.5;
const H3: f32 = 10.5;
const CELL_PAD: f32 = 3.0;

const REGULAR: Name<'static> = Name(b"F1");
const BOLD: Name<'static> = Name(b"F2");

/// Render `markdown` as an A4 PDF. `title` goes into the document info and
/// the footer of every page; `author` into the document info.
pub fn markdown_to_pdf(markdown: &str, title: &str, author: &str) -> Vec<u8> {
    let mut layout = Layout::new();
    for block in parse(markdown) {
        layout.block(&block);
    }
    layout.finish_page();
    write_pdf(&layout.pages, title, author)
}

// ---------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Block {
    Heading(u8, String),
    Paragraph(String),
    Bullet(String),
    Table(Vec<Vec<String>>),
    Rule,
}

fn parse(markdown: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();

    let flush_paragraph = |paragraph: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !paragraph.is_empty() {
            blocks.push(Block::Paragraph(inline(&paragraph.join(" "))));
            paragraph.clear();
        }
    };
    let flush_table = |table: &mut Vec<Vec<String>>, blocks: &mut Vec<Block>| {
        if !table.is_empty() {
            blocks.push(Block::Table(std::mem::take(table)));
        }
    };

    for raw in markdown.lines() {
        let line = raw.trim_end();
        if line.starts_with('|') {
            flush_paragraph(&mut paragraph, &mut blocks);
            let cells: Vec<String> = line
                .trim_matches('|')
                .split('|')
                .map(|c| inline(c.trim()))
                .collect();
            // The `|---|---:|` separator row carries no text.
            if !cells
                .iter()
                .all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':')))
            {
                table.push(cells);
            }
            continue;
        }
        flush_table(&mut table, &mut blocks);
        if line.trim().is_empty() {
            flush_paragraph(&mut paragraph, &mut blocks);
        } else if let Some(text) = line.strip_prefix("### ") {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(3, inline(text)));
        } else if let Some(text) = line.strip_prefix("## ") {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(2, inline(text)));
        } else if let Some(text) = line.strip_prefix("# ") {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(1, inline(text)));
        } else if let Some(text) = line.strip_prefix("- ") {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Bullet(inline(text)));
        } else if line.trim() == "---" {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Rule);
        } else {
            paragraph.push(line.trim());
        }
    }
    flush_paragraph(&mut paragraph, &mut blocks);
    flush_table(&mut table, &mut blocks);
    blocks
}

/// Drop the inline markers; `<br>` becomes a line break.
fn inline(text: &str) -> String {
    text.replace("**", "")
        .replace('`', "")
        .replace("<br>", "\n")
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

enum Op {
    Text {
        x: f32,
        y: f32,
        bold: bool,
        size: f32,
        text: String,
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    Shade {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
}

struct Layout {
    pages: Vec<Vec<Op>>,
    ops: Vec<Op>,
    /// Baseline cursor, from the top of the page down.
    y: f32,
}

impl Layout {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            ops: Vec::new(),
            y: PAGE_H - MARGIN,
        }
    }

    fn finish_page(&mut self) {
        if !self.ops.is_empty() || self.pages.is_empty() {
            self.pages.push(std::mem::take(&mut self.ops));
        }
        self.y = PAGE_H - MARGIN;
    }

    /// Start a new page unless `height` still fits above the footer.
    fn ensure(&mut self, height: f32) {
        if self.y - height < MARGIN + 10.0 {
            self.finish_page();
        }
    }

    fn text(&mut self, x: f32, bold: bool, size: f32, text: &str) {
        self.ops.push(Op::Text {
            x,
            y: self.y,
            bold,
            size,
            text: text.to_owned(),
        });
    }

    fn lines(&mut self, x: f32, width: f32, bold: bool, size: f32, text: &str) {
        let leading = size * 1.3;
        for line in wrap(text, width, bold, size) {
            self.ensure(leading);
            self.y -= leading;
            self.text(x, bold, size, &line);
        }
    }

    fn block(&mut self, block: &Block) {
        match block {
            Block::Heading(level, text) => {
                let (size, gap) = match level {
                    1 => (H1, 4.0),
                    2 => (H2, 10.0),
                    _ => (H3, 6.0),
                };
                // Keep a heading with at least two lines of what follows it.
                self.ensure(gap + size * 1.3 + 3.0 * BODY * 1.3);
                self.y -= gap;
                self.lines(MARGIN, TEXT_W, true, size, text);
                self.y -= 4.0;
            }
            Block::Paragraph(text) => {
                self.lines(MARGIN, TEXT_W, false, BODY, text);
                self.y -= 4.0;
            }
            Block::Bullet(text) => {
                let leading = BODY * 1.3;
                self.ensure(leading);
                let top = self.y;
                self.y -= leading;
                self.text(MARGIN + 4.0, false, BODY, "\u{2022}");
                self.y = top;
                self.lines(MARGIN + 14.0, TEXT_W - 14.0, false, BODY, text);
                self.y -= 1.5;
            }
            Block::Rule => {
                self.ensure(10.0);
                self.y -= 6.0;
                self.ops.push(Op::Line {
                    x1: MARGIN,
                    y1: self.y,
                    x2: PAGE_W - MARGIN,
                    y2: self.y,
                });
                self.y -= 4.0;
            }
            Block::Table(rows) => self.table(rows),
        }
    }

    fn table(&mut self, rows: &[Vec<String>]) {
        let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let widths = column_widths(rows, columns);
        let leading = TABLE * 1.25;

        let draw_row = |layout: &mut Layout, row: &[String], header: bool| {
            let cells: Vec<Vec<String>> = (0..columns)
                .map(|c| {
                    let text = row.get(c).map(String::as_str).unwrap_or("");
                    wrap(text, widths[c] - 2.0 * CELL_PAD, header, TABLE)
                })
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1).max(1) as f32 * leading
                + 2.0 * CELL_PAD;
            let top = layout.y;
            if header {
                layout.ops.push(Op::Shade {
                    x: MARGIN,
                    y: top - height,
                    w: widths.iter().sum(),
                    h: height,
                });
            }
            let mut x = MARGIN;
            for (c, lines) in cells.iter().enumerate() {
                layout.y = top - CELL_PAD;
                for line in lines {
                    layout.y -= leading;
                    layout.text(x + CELL_PAD, header, TABLE, line);
                }
                x += widths[c];
            }
            layout.y = top - height;
            layout.ops.push(Op::Line {
                x1: MARGIN,
                y1: layout.y,
                x2: MARGIN + widths.iter().sum::<f32>(),
                y2: layout.y,
            });
            height
        };

        let header = &rows[0];
        self.ensure(4.0 * leading + 4.0 * CELL_PAD);
        self.y -= 2.0;
        draw_row(self, header, true);
        for row in &rows[1..] {
            // A row that does not fit moves to the next page, under the
            // header again.
            let height = row_height(row, &widths, leading);
            if self.y - height < MARGIN + 10.0 {
                self.finish_page();
                draw_row(self, header, true);
            }
            draw_row(self, row, false);
        }
        self.y -= 6.0;
    }
}

fn row_height(row: &[String], widths: &[f32], leading: f32) -> f32 {
    widths
        .iter()
        .enumerate()
        .map(|(c, w)| {
            let text = row.get(c).map(String::as_str).unwrap_or("");
            wrap(text, w - 2.0 * CELL_PAD, false, TABLE).len().max(1)
        })
        .max()
        .unwrap_or(1) as f32
        * leading
        + 2.0 * CELL_PAD
}

/// Share the text width between the columns by how much each one holds, with
/// a floor so a narrow column of counts stays readable.
fn column_widths(rows: &[Vec<String>], columns: usize) -> Vec<f32> {
    let natural: Vec<f32> = (0..columns)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .flat_map(|cell| cell.lines())
                .map(|line| text_width(line, true, TABLE) + 2.0 * CELL_PAD)
                .fold(24.0f32, f32::max)
        })
        .collect();
    let total: f32 = natural.iter().sum();
    if total <= TEXT_W {
        return natural;
    }
    // Columns that fit in their fair share keep their width; the rest share
    // what is left by the square root of their content, so one long column
    // does not squeeze a label column into a word per line.
    let fair = TEXT_W / columns as f32;
    let small: f32 = natural.iter().filter(|w| **w <= fair).sum();
    let weight: f32 = natural
        .iter()
        .filter(|w| **w > fair)
        .map(|w| w.sqrt())
        .sum();
    let left = (TEXT_W - small).max(36.0);
    natural
        .iter()
        .map(|w| {
            if *w <= fair {
                *w
            } else {
                (left * w.sqrt() / weight).max(36.0)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// Break `text` into lines no wider than `width`, at spaces where possible and
/// mid-word when a single word is wider than the line (a UID in a cell).
fn wrap(text: &str, width: f32, bold: bool, size: f32) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if text_width(&candidate, bold, size) <= width {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            // A word longer than the line is split where it must be.
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if text_width(&piece, bold, size) > width && piece.chars().count() > 1 {
                    let last = piece.pop().expect("piece has two characters");
                    out.push(std::mem::take(&mut piece));
                    piece.push(last);
                }
            }
            line = piece;
        }
        out.push(line);
    }
    out
}

/// Helvetica advance widths, 1/1000 em, for ASCII 32..=126 (Adobe AFM).
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

fn text_width(text: &str, bold: bool, size: f32) -> f32 {
    let units: u32 = text
        .chars()
        .map(|c| match c as u32 {
            32..=126 => HELVETICA[(c as u32 - 32) as usize] as u32,
            _ => 556,
        })
        .sum();
    // Helvetica-Bold runs about 5 % wider; enough for line breaking.
    let factor = if bold { 1.05 } else { 1.0 };
    units as f32 * size / 1000.0 * factor
}

/// `text` as WinAnsi (Windows-1252) bytes, the encoding the fonts declare.
fn win_ansi(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars() {
        match c {
            ' '..='~' => out.push(c as u8),
            '\u{A0}'..='\u{FF}' => out.push(c as u32 as u8),
            '\u{20AC}' => out.push(0x80),
            '\u{2026}' => out.push(0x85),
            '\u{2018}' => out.push(0x91),
            '\u{2019}' => out.push(0x92),
            '\u{201C}' => out.push(0x93),
            '\u{201D}' => out.push(0x94),
            '\u{2022}' => out.push(0x95),
            '\u{2013}' => out.push(0x96),
            '\u{2014}' => out.push(0x97),
            '\u{2192}' => out.extend_from_slice(b"->"),
            '\u{2190}' => out.extend_from_slice(b"<-"),
            '\u{2212}' => out.push(b'-'),
            '\u{2264}' => out.extend_from_slice(b"<="),
            '\u{2265}' => out.extend_from_slice(b">="),
            _ => out.push(b'?'),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------

fn write_pdf(pages: &[Vec<Op>], title: &str, author: &str) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let catalog_id = Ref::new(1);
    let tree_id = Ref::new(2);
    let regular_id = Ref::new(3);
    let bold_id = Ref::new(4);
    let info_id = Ref::new(5);
    let first = 6;
    let page_ids: Vec<Ref> = (0..pages.len())
        .map(|i| Ref::new(first + 2 * i as i32))
        .collect();

    pdf.catalog(catalog_id).pages(tree_id);
    pdf.pages(tree_id)
        .kids(page_ids.iter().copied())
        .count(pages.len() as i32);
    pdf.type1_font(regular_id)
        .base_font(Name(b"Helvetica"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));
    pdf.type1_font(bold_id)
        .base_font(Name(b"Helvetica-Bold"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));
    pdf.document_info(info_id)
        .title(TextStr(title))
        .author(TextStr(author))
        .creator(TextStr("DICOM Browser"));

    let total = pages.len();
    for (i, ops) in pages.iter().enumerate() {
        let page_id = page_ids[i];
        let content_id = Ref::new(page_id.get() + 1);
        let mut page = pdf.page(page_id);
        page.media_box(Rect::new(0.0, 0.0, PAGE_W, PAGE_H));
        page.parent(tree_id);
        page.contents(content_id);
        let mut resources = page.resources();
        resources
            .fonts()
            .pair(REGULAR, regular_id)
            .pair(BOLD, bold_id);
        resources.finish();
        page.finish();

        let mut content = Content::new();
        for op in ops {
            match op {
                Op::Shade { x, y, w, h } => {
                    content.set_fill_gray(0.9);
                    content.rect(*x, *y, *w, *h);
                    content.fill_nonzero();
                    content.set_fill_gray(0.0);
                }
                Op::Line { x1, y1, x2, y2 } => {
                    content.set_stroke_gray(0.6);
                    content.set_line_width(0.5);
                    content.move_to(*x1, *y1);
                    content.line_to(*x2, *y2);
                    content.stroke();
                }
                Op::Text {
                    x,
                    y,
                    bold,
                    size,
                    text,
                } => {
                    let bytes = win_ansi(text);
                    content.begin_text();
                    content.set_font(if *bold { BOLD } else { REGULAR }, *size);
                    content.next_line(*x, *y);
                    content.show(Str(&bytes));
                    content.end_text();
                }
            }
        }
        // Footer: the title on the left, the page count on the right.
        let footer = format!("Page {} of {total}", i + 1);
        let footer_bytes = win_ansi(&footer);
        let title_bytes = win_ansi(title);
        content.begin_text();
        content.set_font(REGULAR, 7.5);
        content.next_line(MARGIN, FOOTER_Y);
        content.show(Str(&title_bytes));
        content.end_text();
        content.begin_text();
        content.set_font(REGULAR, 7.5);
        content.next_line(PAGE_W - MARGIN - text_width(&footer, false, 7.5), FOOTER_Y);
        content.show(Str(&footer_bytes));
        content.end_text();
        pdf.stream(content_id, &content.finish());
    }
    pdf.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_report_subset() {
        let md = "# Title\n\n- **Run:** today\n\nOne\nparagraph.\n\n## Section\n\n\
                  | A | B |\n|---|---:|\n| `x` | 1<br>2 |\n\n---\n\nEnd.\n";
        assert_eq!(
            parse(md),
            vec![
                Block::Heading(1, "Title".into()),
                Block::Bullet("Run: today".into()),
                Block::Paragraph("One paragraph.".into()),
                Block::Heading(2, "Section".into()),
                Block::Table(vec![
                    vec!["A".into(), "B".into()],
                    vec!["x".into(), "1\n2".into()],
                ]),
                Block::Rule,
                Block::Paragraph("End.".into()),
            ]
        );
    }

    #[test]
    fn wraps_at_spaces_and_splits_long_words() {
        let lines = wrap(
            "aaa bbb ccc",
            text_width("aaa bbb", false, 10.0),
            false,
            10.0,
        );
        assert_eq!(lines, vec!["aaa bbb", "ccc"]);
        let uid = "1.2.840.113619.2.55.3.604688119.968.1234567890.123";
        let lines = wrap(uid, 60.0, false, 8.0);
        assert!(lines.len() > 1);
        assert_eq!(lines.concat(), uid);
        assert!(lines.iter().all(|l| text_width(l, false, 8.0) <= 60.0));
    }

    #[test]
    fn win_ansi_maps_what_it_can() {
        assert_eq!(win_ansi("Größe"), b"Gr\xF6\xDFe");
        assert_eq!(win_ansi("a — b • c"), b"a \x97 b \x95 c");
        assert_eq!(win_ansi("x → y"), b"x -> y");
        assert_eq!(win_ansi("✔"), b"?");
    }

    /// A long report spills over several pages, each with a footer, and the
    /// result is a PDF.
    #[test]
    fn renders_a_multi_page_pdf() {
        let mut md = String::from("# De-identification run report\n\n## Attributes\n\n");
        md.push_str("| Tag | Keyword | Action |\n|---|---|---|\n");
        for i in 0..200 {
            md.push_str(&format!("| (0010,{i:04X}) | Keyword{i} | remove |\n"));
        }
        let bytes = markdown_to_pdf(&md, "Report", "TEST\\user");
        assert!(bytes.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.matches("/Type /Page\n").count() + text.matches("/Type /Page ").count() > 0);
        assert!(text.contains("Page 1 of"));
        assert!(
            !text.contains("Page 1 of 1)"),
            "200 rows need more than one page"
        );
    }
}
