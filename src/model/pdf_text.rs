//! A page's text layer and the search over it, for the PDF preview's Ctrl+F.
//!
//! Pure and `hayro`-free: [`super::pdf_doc`] collects one [`TextGlyph`] per
//! character in content-stream order, [`PageText`] turns that into searchable
//! text and maps matches back to boxes on the page.
//!
//! PDFs rarely store the spaces between words or the breaks between lines —
//! a word is just placed further along — so [`PageText::new`] infers a space
//! from the geometry: a gap wider than a fraction of the glyph height, or a
//! jump to another line. Matching is case-insensitive and treats any run of
//! whitespace as one space, so a phrase still matches across a line break.

/// An axis-aligned box on the page, in points from its top-left corner, y down
/// — the frame the preview draws pages in (rotation applied).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl PageRect {
    fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    fn center_y(&self) -> f32 {
        0.5 * (self.y0 + self.y1)
    }

    fn union(&self, o: &Self) -> Self {
        Self {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    /// Whether `o` sits on the same text line: their vertical centres are less
    /// than half the smaller height apart.
    fn same_line(&self, o: &Self) -> bool {
        let h = self.height().min(o.height()).max(f32::EPSILON);
        (self.center_y() - o.center_y()).abs() < 0.5 * h
    }
}

/// One character as drawn on the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextGlyph {
    pub ch: char,
    pub rect: PageRect,
}

/// A gap wider than this fraction of the glyph height reads as a word break.
const WORD_GAP: f32 = 0.25;

/// What to look for: lowercased, whitespace collapsed, trimmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query(Vec<char>);

impl Query {
    pub fn new(text: &str) -> Self {
        let mut chars = Vec::new();
        for c in text.trim().chars() {
            push_normalized(&mut chars, c);
        }
        Self(chars)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Append `c` lowercased, a whitespace character as one space unless the text
/// already ends in one. Returns how many chars were appended.
fn push_normalized(out: &mut Vec<char>, c: char) -> usize {
    if c.is_whitespace() {
        if out.last().is_none_or(|&l| l == ' ') {
            return 0;
        }
        out.push(' ');
        return 1;
    }
    let before = out.len();
    out.extend(c.to_lowercase());
    out.len() - before
}

/// A page's searchable text.
#[derive(Clone, Debug, Default)]
pub struct PageText {
    /// Normalized as a [`Query`] is.
    chars: Vec<char>,
    /// Each char's box; `None` for a space inferred from the layout.
    boxes: Vec<Option<PageRect>>,
}

impl PageText {
    pub fn new(glyphs: &[TextGlyph]) -> Self {
        let mut text = Self::default();
        let mut prev: Option<PageRect> = None;
        for g in glyphs {
            if let Some(p) = prev
                && !g.ch.is_whitespace()
                && is_break(&p, &g.rect)
            {
                text.push(' ', None);
            }
            text.push(g.ch, Some(g.rect));
            prev = Some(g.rect);
        }
        text
    }

    fn push(&mut self, c: char, rect: Option<PageRect>) {
        let n = push_normalized(&mut self.chars, c);
        self.boxes.extend(std::iter::repeat_n(rect, n));
    }

    /// Whether the page has any text at all (a scan without OCR has none).
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// Every non-overlapping occurrence of `query`, in reading order, each as
    /// one box per line it spans.
    pub fn find(&self, query: &Query) -> Vec<Vec<PageRect>> {
        let q = &query.0;
        let mut found = Vec::new();
        if q.is_empty() || q.len() > self.chars.len() {
            return found;
        }
        let mut i = 0;
        while i + q.len() <= self.chars.len() {
            if self.chars[i..i + q.len()] == q[..] {
                found.push(merge_lines(&self.boxes[i..i + q.len()]));
                i += q.len();
            } else {
                i += 1;
            }
        }
        found
    }
}

/// Whether the reader would see a space between `prev` and `next`: another
/// line, a jump backwards, or a gap wider than [`WORD_GAP`].
fn is_break(prev: &PageRect, next: &PageRect) -> bool {
    if !prev.same_line(next) {
        return true;
    }
    let h = prev.height().max(next.height());
    let gap = next.x0 - prev.x1;
    gap > WORD_GAP * h || gap < -h
}

/// Union consecutive boxes on the same line, so a match is highlighted as one
/// bar per line rather than one box per glyph.
fn merge_lines(boxes: &[Option<PageRect>]) -> Vec<PageRect> {
    let mut lines: Vec<PageRect> = Vec::new();
    for r in boxes.iter().flatten() {
        match lines.last_mut() {
            Some(last) if last.same_line(r) => *last = last.union(r),
            _ => lines.push(*r),
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Glyphs for `words` on one line each `(text, x, y)`, 6 pt wide and 10 pt
    /// high per character, packed without any space glyphs.
    fn layout(words: &[(&str, f32, f32)]) -> Vec<TextGlyph> {
        let mut out = Vec::new();
        for &(w, x, y) in words {
            for (k, ch) in w.chars().enumerate() {
                let x0 = x + 6.0 * k as f32;
                out.push(TextGlyph {
                    ch,
                    rect: PageRect {
                        x0,
                        y0: y,
                        x1: x0 + 6.0,
                        y1: y + 10.0,
                    },
                });
            }
        }
        out
    }

    #[test]
    fn spaces_are_inferred_from_gaps_and_line_breaks() {
        let text = PageText::new(&layout(&[
            ("Total", 10.0, 10.0),
            ("Dose", 50.0, 10.0),
            ("Gy", 10.0, 30.0),
        ]));
        assert_eq!(text.chars.iter().collect::<String>(), "total dose gy");
        assert_eq!(text.chars.len(), text.boxes.len());
    }

    #[test]
    fn matching_ignores_case_and_extra_whitespace() {
        let text = PageText::new(&layout(&[("Total", 10.0, 10.0), ("Dose", 50.0, 10.0)]));
        assert_eq!(text.find(&Query::new("  TOTAL   dose ")).len(), 1);
        assert_eq!(text.find(&Query::new("dose")).len(), 1);
        assert!(text.find(&Query::new("doses")).is_empty());
        assert!(text.find(&Query::new("   ")).is_empty());
    }

    #[test]
    fn a_match_is_one_box_per_line() {
        let text = PageText::new(&layout(&[("Total", 10.0, 10.0), ("Dose", 10.0, 30.0)]));
        let found = text.find(&Query::new("total dose"));
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0],
            vec![
                PageRect {
                    x0: 10.0,
                    y0: 10.0,
                    x1: 40.0,
                    y1: 20.0
                },
                PageRect {
                    x0: 10.0,
                    y0: 30.0,
                    x1: 34.0,
                    y1: 40.0
                },
            ]
        );
    }

    #[test]
    fn matches_do_not_overlap() {
        let text = PageText::new(&layout(&[("aaaa", 0.0, 0.0)]));
        assert_eq!(text.find(&Query::new("aa")).len(), 2);
    }

    #[test]
    fn real_space_glyphs_are_not_doubled() {
        let text = PageText::new(&layout(&[("a b", 0.0, 0.0), ("c", 100.0, 0.0)]));
        assert_eq!(text.chars.iter().collect::<String>(), "a b c");
    }
}
