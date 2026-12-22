//! Logical lines rebuilt from the rows they are shown on, shared by clicking, hovering and OSC 8.

use std::ops::Range;
use std::sync::Arc;

use ratatui::style::Color;
use ratatui::text::Line;

use crate::columns;
use crate::markdown::{TableCell, WrapRowMeta};

/// A logical line, or the window of an extremely long one around the requested rows.
pub(crate) struct Logical {
    pub(crate) text: Arc<str>,
    pub(crate) parts: Vec<Part>,
}

/// The piece of a logical line shown on one row.
pub(crate) struct Part {
    pub(crate) row: usize,
    /// Screen column of the piece and its offset in the logical line, both in display columns.
    pub(crate) col: usize,
    pub(crate) offset: usize,
    pub(crate) width: usize,
}

pub(crate) fn plain_text(line: &Line<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// Whether `row` continues the row above it.
pub(crate) fn is_continuation(meta: &[WrapRowMeta], row: usize) -> bool {
    meta.get(row).is_some_and(|m| m.soft_wrap)
}

/// The content columns of a row, without gutters and padding.
fn content(meta: &[WrapRowMeta], row: usize, width: usize) -> Range<usize> {
    let m = meta.get(row);
    let start = m.map_or(0, |m| m.content_col_start).min(width);
    let end = m.and_then(|m| m.content_col_end).unwrap_or(width);
    start..end.min(width).max(start)
}

/// Join the soft-wrapped line that shows `rows`, taking at most about `margin` columns before and
/// after them.
pub(crate) fn join(
    lines: &[Line<'_>],
    meta: &[WrapRowMeta],
    rows: Range<usize>,
    margin: usize,
) -> Logical {
    let row_width =
        |row: usize| -> usize { lines.get(row).map_or(0, |l| columns::width(&plain_text(l))) };
    let mut first = rows.start;
    let mut before = 0usize;
    while first > 0 && before < margin && is_continuation(meta, first) {
        first -= 1;
        before += row_width(first);
    }
    let mut end = rows.end;
    let mut after = 0usize;
    while end < lines.len() && after < margin && is_continuation(meta, end) {
        after += row_width(end);
        end += 1;
    }

    let mut text = String::new();
    let mut offset = 0usize;
    let mut parts = Vec::with_capacity(end.saturating_sub(first));
    for row in first..end.min(lines.len()) {
        let Some(line) = lines.get(row) else {
            break;
        };
        let full = plain_text(line);
        let range = content(meta, row, columns::width(&full));
        let piece = columns::slice(&full, range.start, range.end);
        let width = columns::width(piece);
        parts.push(Part {
            row,
            col: range.start,
            offset,
            width,
        });
        offset += width;
        text.push_str(piece);
    }
    Logical {
        text: text.into(),
        parts,
    }
}

/// The logical text of a table cell and the rows around `row` that show it.
pub(crate) fn join_cell(
    meta: &[WrapRowMeta],
    row: usize,
    cell: &TableCell,
    margin: usize,
) -> Logical {
    let part = |row: usize| {
        let c = meta
            .get(row)?
            .cells
            .iter()
            .find(|c| Arc::ptr_eq(&c.text, &cell.text))?;
        Some(Part {
            row,
            col: c.col,
            offset: c.offset,
            width: c.width,
        })
    };
    let near = |p: &Part| p.offset.abs_diff(cell.offset) <= margin;
    let mut parts: Vec<Part> = (0..row).rev().map_while(|r| part(r).filter(near)).collect();
    parts.reverse();
    parts.extend((row..meta.len()).map_while(|r| part(r).filter(near)));
    Logical {
        text: Arc::clone(&cell.text),
        parts,
    }
}

impl Logical {
    /// The offset in the logical line of a screen position.
    pub(crate) fn offset_of(&self, row: usize, col: usize) -> Option<usize> {
        self.parts
            .iter()
            .find(|p| p.row == row && col >= p.col && col < p.col + p.width)
            .map(|p| p.offset + col - p.col)
    }

    /// `(row, start column, end column)` on screen for a range of the logical line.
    pub(crate) fn spans(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.parts.iter().filter_map(move |p| {
            let a = range.start.max(p.offset);
            let b = range.end.min(p.offset + p.width);
            (a < b).then(|| (p.row, p.col + (a - p.offset), p.col + (b - p.offset)))
        })
    }

    /// The contiguous inline-code text (background `bg`) around offset `at`.
    pub(crate) fn inline_code(&self, lines: &[Line<'_>], at: usize, bg: Color) -> Option<String> {
        // (is code, grapheme) in logical order, and the index of the one at `at`.
        let mut flat: Vec<(bool, &str)> = Vec::new();
        let mut hit = None;
        for p in &self.parts {
            let mut col = 0usize;
            for span in &lines.get(p.row)?.spans {
                for (_, g, w) in columns::graphemes(&span.content) {
                    if col >= p.col && col < p.col + p.width {
                        let offset = p.offset + col - p.col;
                        if at >= offset && at < offset + w {
                            hit = Some(flat.len());
                        }
                        flat.push((span.style.bg == Some(bg), g));
                    }
                    col += w;
                }
            }
        }
        let hit = hit.filter(|&i| flat.get(i).is_some_and(|(code, _)| *code))?;
        let before = flat
            .get(..hit)?
            .iter()
            .rev()
            .take_while(|(c, _)| *c)
            .count();
        let after = flat.get(hit..)?.iter().take_while(|(c, _)| *c).count();
        let text: String = flat
            .get(hit - before..hit + after)?
            .iter()
            .map(|(_, g)| *g)
            .collect();
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}
