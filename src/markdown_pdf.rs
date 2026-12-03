//! Markdown rendered as an A4 PDF, for the documents the app writes itself:
//! the de-identification run report (what the Strict preset leaves behind as
//! evidence) and the SR viewer's export.
//!
//! Each PDF is rendered from the document's own Markdown
//! ([`RunReport::to_markdown`], [`SrDocument::to_markdown`]) so the two can
//! never say different things. Only the subset those writers produce is
//! understood: `#` … `######` headings (4–6 set like `###`), `- ` bullets,
//! nested lists (two spaces per level, set a little smaller), `>` quotes (on
//! their own or inside a list item, line breaks kept), paragraphs, pipe tables
//! (with `<br>` inside cells), `---` rules, and `**bold**` / `` `code` ``
//! markers, which are dropped. A backslash before one of ``* ` _ < > # |``
//! makes it literal.
//!
//! Text is set in WinAnsi encoding in a Helvetica-compatible font that is
//! embedded in the file (see [`embed_font`]), so it looks the same in every
//! viewer. Characters outside that encoding are replaced (an arrow by `->`,
//! anything else by `?`).
//!
//! [`RunReport::to_markdown`]: crate::dicomhelper::deident::report::RunReport::to_markdown
//! [`SrDocument::to_markdown`]: crate::ui::sr_viewer::SrDocument::to_markdown

use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr};

const PAGE_W: f32 = 595.0;
const PAGE_H: f32 = 842.0;
const MARGIN: f32 = 50.0;
const FOOTER_Y: f32 = 28.0;
const TEXT_W: f32 = PAGE_W - 2.0 * MARGIN;

const BODY: f32 = 9.5;
const TABLE: f32 = 8.0;
const TREE: f32 = 8.5;
const TREE_INDENT: f32 = 12.0;
const QUOTE_INDENT: f32 = 10.0;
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
    /// A list with nested items or quotes, depth 0 at the top.
    Tree(Vec<TreeLine>),
    /// A `>` quote outside any list: its lines, breaks kept.
    Quote(Vec<String>),
    Table(Vec<Vec<String>>),
    Rule,
}

#[derive(Debug, PartialEq)]
enum TreeLine {
    /// A `- ` item at `depth`.
    Item(u8, String),
    /// A quote inside the item at `depth`: its lines, breaks kept.
    Quote(u8, Vec<String>),
}

/// Characters a backslash makes literal: what a writer escapes in values.
pub(crate) const ESCAPABLE: &str = "*`_<>#|";

fn parse(markdown: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut table: Vec<Vec<String>> = Vec::new();
    let mut list: Vec<TreeLine> = Vec::new();
    let mut quote: Vec<String> = Vec::new();

    // A flat list stays bullets; one with nested items or quotes is a tree.
    let flush_list = |list: &mut Vec<TreeLine>, blocks: &mut Vec<Block>| {
        if list.iter().all(|line| matches!(line, TreeLine::Item(0, _))) {
            blocks.extend(list.drain(..).map(|line| match line {
                TreeLine::Item(_, text) => Block::Bullet(text),
                TreeLine::Quote(..) => unreachable!("only depth-0 items here"),
            }));
        } else {
            blocks.push(Block::Tree(std::mem::take(list)));
        }
    };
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
    let flush_quote = |quote: &mut Vec<String>, blocks: &mut Vec<Block>| {
        if !quote.is_empty() {
            blocks.push(Block::Quote(std::mem::take(quote)));
        }
    };

    for raw in markdown.lines() {
        let line = raw.trim_end();
        let unindented = line.trim_start();
        let indent = line.len() - unindented.len();
        if let Some(text) = unindented.strip_prefix("- ") {
            flush_paragraph(&mut paragraph, &mut blocks);
            flush_table(&mut table, &mut blocks);
            flush_quote(&mut quote, &mut blocks);
            let depth = (indent / 2).min(u8::MAX as usize) as u8;
            list.push(TreeLine::Item(depth, inline(text)));
            continue;
        }
        if let Some(rest) = unindented.strip_prefix('>') {
            flush_paragraph(&mut paragraph, &mut blocks);
            flush_table(&mut table, &mut blocks);
            let text = inline(rest.strip_prefix(' ').unwrap_or(rest));
            // Indented under a list item, the quote belongs to that item.
            if indent >= 2 && !list.is_empty() {
                let depth = (indent / 2 - 1).min(u8::MAX as usize) as u8;
                match list.last_mut() {
                    Some(TreeLine::Quote(d, lines)) if *d == depth => lines.push(text),
                    _ => list.push(TreeLine::Quote(depth, vec![text])),
                }
            } else {
                flush_list(&mut list, &mut blocks);
                quote.push(text);
            }
            continue;
        }
        flush_list(&mut list, &mut blocks);
        flush_quote(&mut quote, &mut blocks);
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
        let hashes = line.bytes().take_while(|b| *b == b'#').count();
        if line.trim().is_empty() {
            flush_paragraph(&mut paragraph, &mut blocks);
        } else if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(hashes as u8, inline(&line[hashes + 1..])));
        } else if line.trim() == "---" {
            flush_paragraph(&mut paragraph, &mut blocks);
            blocks.push(Block::Rule);
        } else {
            paragraph.push(line.trim());
        }
    }
    flush_paragraph(&mut paragraph, &mut blocks);
    flush_table(&mut table, &mut blocks);
    flush_list(&mut list, &mut blocks);
    flush_quote(&mut quote, &mut blocks);
    blocks
}

/// Drop the `**` / `` ` `` markers, turn `<br>` into a line break and a
/// backslash-escaped [`ESCAPABLE`] character into the character itself.
fn inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '\\'
            && let Some(next) = rest[1..].chars().next()
            && ESCAPABLE.contains(next)
        {
            out.push(next);
            rest = &rest[1 + next.len_utf8()..];
        } else if let Some(after) = rest.strip_prefix("**") {
            rest = after;
        } else if c == '`' {
            rest = &rest[1..];
        } else if let Some(after) = rest.strip_prefix("<br>") {
            out.push('\n');
            rest = after;
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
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
            Block::Tree(items) => {
                let leading = TREE * 1.3;
                // An item's text sits 8 pt right of its bullet.
                let text_x = |depth: u8| MARGIN + 4.0 + f32::from(depth) * TREE_INDENT + 8.0;
                for item in items {
                    match item {
                        TreeLine::Item(depth, text) => {
                            let x = text_x(*depth);
                            self.ensure(leading);
                            let top = self.y;
                            self.y -= leading;
                            self.text(x - 8.0, false, TREE, "\u{2022}");
                            self.y = top;
                            self.lines(x, PAGE_W - MARGIN - x, false, TREE, text);
                        }
                        TreeLine::Quote(depth, lines) => {
                            self.quote(text_x(*depth), TREE, lines);
                            self.y -= 1.5;
                        }
                    }
                    self.y -= 0.5;
                }
                self.y -= 4.0;
            }
            Block::Quote(lines) => {
                self.quote(MARGIN, BODY, lines);
                self.y -= 4.0;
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

    /// Quoted lines at `x`, indented past a rule on their left. Each source
    /// line starts a new line; long ones wrap. The rule is drawn a line at a
    /// time so it follows the quote across a page break.
    fn quote(&mut self, x: f32, size: f32, lines: &[String]) {
        let leading = size * 1.3;
        let width = PAGE_W - MARGIN - x - QUOTE_INDENT;
        for line in lines {
            for piece in wrap(line, width, false, size) {
                self.ensure(leading);
                let top = self.y;
                self.y -= leading;
                self.text(x + QUOTE_INDENT, false, size, &piece);
                // From just below this baseline up to just below the previous
                // one, so consecutive segments meet.
                let rule_x = x + 2.0;
                self.ops.push(Op::Line {
                    x1: rule_x,
                    y1: self.y - 0.3 * size,
                    x2: rule_x,
                    y2: top - 0.3 * size,
                });
            }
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

/// First and last WinAnsi code the fonts carry widths for.
const FIRST_CHAR: u8 = 32;
const LAST_CHAR: u8 = 255;

/// Helvetica advance widths, 1/1000 em, for WinAnsi codes 32..=255 (Adobe
/// AFM, by glyph name through the WinAnsi encoding). 0 where WinAnsi has no
/// glyph; [`win_ansi`] never writes those codes.
const HELVETICA: [u16; 224] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
    0, 556, 0, 222, 556, 333, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0, 0, 222, 222,
    333, 333, 350, 556, 1000, 333, 1000, 500, 333, 944, 0, 500, 667, 278, 333, 556, 556, 556, 556,
    260, 556, 333, 737, 370, 556, 584, 333, 737, 333, 400, 584, 333, 333, 333, 556, 537, 278, 333,
    333, 365, 556, 834, 834, 834, 611, 667, 667, 667, 667, 667, 667, 1000, 722, 667, 667, 667, 667,
    278, 278, 278, 278, 722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667,
    611, 556, 556, 556, 556, 556, 556, 889, 500, 556, 556, 556, 556, 278, 278, 278, 278, 556, 556,
    556, 556, 556, 556, 556, 584, 611, 556, 556, 556, 556, 500, 556, 500,
];

/// Helvetica-Bold, as [`HELVETICA`].
const HELVETICA_BOLD: [u16; 224] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611, 975, 722, 722, 722, 722, 667,
    611, 778, 722, 278, 556, 722, 611, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 333, 278, 333, 584, 556, 333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556,
    278, 889, 611, 611, 611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
    0, 556, 0, 278, 556, 500, 1000, 556, 556, 333, 1000, 667, 333, 1000, 0, 611, 0, 0, 278, 278,
    500, 500, 350, 556, 1000, 333, 1000, 556, 333, 944, 0, 500, 667, 278, 333, 556, 556, 556, 556,
    280, 556, 333, 737, 370, 556, 584, 333, 737, 333, 400, 584, 333, 333, 333, 611, 556, 278, 333,
    333, 365, 556, 834, 834, 834, 611, 722, 722, 722, 722, 722, 722, 1000, 722, 667, 667, 667, 667,
    278, 278, 278, 278, 722, 722, 778, 778, 778, 778, 778, 584, 778, 722, 722, 722, 722, 667, 667,
    611, 556, 556, 556, 556, 556, 556, 889, 556, 556, 556, 556, 556, 278, 278, 278, 278, 611, 611,
    611, 611, 611, 611, 611, 584, 611, 611, 611, 611, 611, 556, 611, 556,
];

fn widths(bold: bool) -> &'static [u16; 224] {
    if bold { &HELVETICA_BOLD } else { &HELVETICA }
}

fn text_width(text: &str, bold: bool, size: f32) -> f32 {
    let widths = widths(bold);
    let units: u32 = win_ansi(text)
        .into_iter()
        .map(|b| match b {
            FIRST_CHAR..=LAST_CHAR => u32::from(widths[usize::from(b - FIRST_CHAR)]),
            _ => 0,
        })
        .sum();
    units as f32 * size / 1000.0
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

/// One of the two fonts, embedded: a font dictionary at `font_id`, its
/// descriptor at `descriptor_id` and the font file right after it.
///
/// Embedded rather than named as a standard font, because a viewer that has
/// no Helvetica substitutes whatever its font configuration picks, and the
/// report then looks wrong. The font is hayro's substitute for Helvetica
/// (Foxit Sans, a bare CFF font, BSD licence), drawn to Helvetica's metrics,
/// so [`HELVETICA`] and [`HELVETICA_BOLD`] are its widths.
fn embed_font(pdf: &mut Pdf, font_id: Ref, descriptor_id: Ref, bold: bool) {
    use hayro::hayro_interpret::font::StandardFont;
    use pdf_writer::types::FontFlags;

    let file_id = Ref::new(descriptor_id.get() + 1);
    let (standard, name, bbox, stem_v) = if bold {
        (
            StandardFont::HelveticaBold,
            Name(b"ChromSansOTF-Bold"),
            Rect::new(-170.0, -228.0, 1003.0, 962.0),
            140.0,
        )
    } else {
        (
            StandardFont::Helvetica,
            Name(b"ChromSansOTF"),
            Rect::new(-166.0, -225.0, 1000.0, 931.0),
            88.0,
        )
    };
    let (data, _) = standard.get_font_data();
    let bytes: &[u8] = (*data).as_ref();

    pdf.type1_font(font_id)
        .base_font(name)
        .first_char(FIRST_CHAR)
        .last_char(LAST_CHAR)
        .widths(widths(bold).iter().map(|&w| f32::from(w)))
        .font_descriptor(descriptor_id)
        .encoding_predefined(Name(b"WinAnsiEncoding"));
    pdf.font_descriptor(descriptor_id)
        .name(name)
        .flags(FontFlags::NON_SYMBOLIC)
        .bbox(bbox)
        .italic_angle(0.0)
        .ascent(718.0)
        .descent(-207.0)
        .cap_height(718.0)
        .stem_v(stem_v)
        .font_file3(file_id);
    pdf.stream(file_id, bytes)
        .pair(Name(b"Subtype"), Name(b"Type1C"));
}

fn write_pdf(pages: &[Vec<Op>], title: &str, author: &str) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let catalog_id = Ref::new(1);
    let tree_id = Ref::new(2);
    let regular_id = Ref::new(3);
    let bold_id = Ref::new(4);
    let info_id = Ref::new(5);
    // Two fonts, each with a descriptor and a font file.
    let first = 6;
    let first_page = first + 4;
    let page_ids: Vec<Ref> = (0..pages.len())
        .map(|i| Ref::new(first_page + 2 * i as i32))
        .collect();

    pdf.catalog(catalog_id).pages(tree_id);
    pdf.pages(tree_id)
        .kids(page_ids.iter().copied())
        .count(pages.len() as i32);
    embed_font(&mut pdf, regular_id, Ref::new(first), false);
    embed_font(&mut pdf, bold_id, Ref::new(first + 2), true);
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

    /// A flat list stays bullets; a nested one is one tree block, its depth
    /// taken from two spaces per level.
    #[test]
    fn parses_nested_lists_as_a_tree() {
        let md = "- a\n- b\n\n- Patient: X\n  - Study: 1.2\n    - Series: 1.2.3\n      - 1.2.3.4\n\nEnd.\n";
        assert_eq!(
            parse(md),
            vec![
                Block::Bullet("a".into()),
                Block::Bullet("b".into()),
                Block::Tree(vec![
                    TreeLine::Item(0, "Patient: X".into()),
                    TreeLine::Item(1, "Study: 1.2".into()),
                    TreeLine::Item(2, "Series: 1.2.3".into()),
                    TreeLine::Item(3, "1.2.3.4".into()),
                ]),
                Block::Paragraph("End.".into()),
            ]
        );
        assert!(markdown_to_pdf(md, "Report", "").starts_with(b"%PDF-"));
    }

    /// Headings go down to six levels; `#hashtag` and seven hashes are text.
    #[test]
    fn parses_deep_headings() {
        let md = "#### Four\n\n###### Six\n\n####### Seven\n\n#tag\n";
        assert_eq!(
            parse(md),
            vec![
                Block::Heading(4, "Four".into()),
                Block::Heading(6, "Six".into()),
                Block::Paragraph("####### Seven".into()),
                Block::Paragraph("#tag".into()),
            ]
        );
    }

    /// A quote indented under a list item belongs to that item, keeps its
    /// line breaks (an empty `>` line too) and does not end the list; one at
    /// the margin stands on its own.
    #[test]
    fn parses_quotes_in_and_outside_lists() {
        let md = "- **Findings**:\n  > line one  \n  >\n  > line two\n  - child\n    > deep\n- next\n\n\
                  > alone\n> again\n\nEnd.\n";
        assert_eq!(
            parse(md),
            vec![
                Block::Tree(vec![
                    TreeLine::Item(0, "Findings:".into()),
                    TreeLine::Quote(0, vec!["line one".into(), "".into(), "line two".into()]),
                    TreeLine::Item(1, "child".into()),
                    TreeLine::Quote(1, vec!["deep".into()]),
                    TreeLine::Item(0, "next".into()),
                ]),
                Block::Quote(vec!["alone".into(), "again".into()]),
                Block::Paragraph("End.".into()),
            ]
        );
        assert!(markdown_to_pdf(md, "Report", "").starts_with(b"%PDF-"));
    }

    /// Escaped characters are literal; a backslash before anything else
    /// (a Windows path) stays.
    #[test]
    fn inline_unescapes_and_drops_markers() {
        assert_eq!(inline(r"**a** `b` 2 \* 3 \`c\` x\_y"), "a b 2 * 3 `c` x_y");
        assert_eq!(inline(r"\<br> and <br>"), "<br> and \n");
        assert_eq!(inline(r"C:\dev\out \\srv\share"), r"C:\dev\out \\srv\share");
        assert_eq!(inline(r"trailing \"), r"trailing \");
        assert_eq!(inline(r"\# not a heading"), "# not a heading");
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

    /// Both fonts travel in the file: a viewer without Helvetica must not get
    /// to pick a stand-in.
    #[test]
    fn fonts_are_embedded() {
        let bytes = markdown_to_pdf("# Title\n\n**Bold** and plain.\n", "Report", "");
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(text.matches("/FontFile3").count(), 2);
        assert_eq!(text.matches("/Subtype /Type1C").count(), 2);
        assert!(!text.contains("/BaseFont /Helvetica"));
    }

    /// Exact widths: bold is wider than regular, and a WinAnsi letter
    /// outside ASCII has its own width.
    #[test]
    fn widths_cover_win_ansi() {
        assert!(text_width("Regular", true, 10.0) > text_width("Regular", false, 10.0));
        assert_eq!(text_width("é", false, 1000.0), 556.0);
        assert_eq!(text_width("Ä", true, 1000.0), 722.0);
        assert_eq!(text_width("\u{A0}", false, 1000.0), 278.0);
    }
}
