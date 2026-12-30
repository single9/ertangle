//! Multiline layout for the input box: soft wrapping, cursor position, and vertical navigation.

use unicode_width::UnicodeWidthChar;

/// Maximum number of content lines shown in the input box (scrolls beyond this).
pub(crate) const MAX_ROWS: usize = 8;

/// A single display row: `[start, end)` is the char index range; `hard` indicates the row ends with an actual newline
/// (the newline char itself is at index `end` and belongs to no row's content).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) hard: bool,
}

fn char_width(c: char) -> usize {
    c.width().unwrap_or(0).max(1)
}

/// Lay out input into display rows for the given width. Always returns at least one row.
pub(crate) fn rows(text: &str, width: usize) -> Vec<Row> {
    let width = width.max(2);
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    let mut w = 0;
    for (i, &c) in chars.iter().enumerate() {
        if c == '\n' {
            out.push(Row {
                start,
                end: i,
                hard: true,
            });
            start = i + 1;
            w = 0;
            continue;
        }
        let cw = char_width(c);
        if w + cw > width && i > start {
            out.push(Row {
                start,
                end: i,
                hard: false,
            });
            start = i;
            w = 0;
        }
        w += cw;
    }
    out.push(Row {
        start,
        end: chars.len(),
        hard: false,
    });
    out
}

/// Cursor position as `(row_index, column_width)`.
pub(crate) fn cursor_pos(text: &str, rows: &[Row], cursor: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let last = rows.len().saturating_sub(1);
    let r = rows
        .iter()
        .enumerate()
        .find(|(i, row)| cursor < row.end || (cursor == row.end && (row.hard || *i == last)))
        .map_or(last, |(i, _)| i);
    let row = rows.get(r).copied().unwrap_or(Row {
        start: 0,
        end: 0,
        hard: false,
    });
    let col = chars
        .get(row.start..cursor.max(row.start))
        .unwrap_or(&[])
        .iter()
        .map(|&c| char_width(c))
        .sum();
    (r, col)
}

/// Find the char index on row `r` closest to but not exceeding `col` display columns.
pub(crate) fn index_at(text: &str, rows: &[Row], r: usize, col: usize) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let row = rows
        .get(r.min(rows.len().saturating_sub(1)))
        .copied()
        .unwrap_or(Row {
            start: 0,
            end: 0,
            hard: false,
        });
    let mut w = 0;
    let mut idx = row.start;
    while idx < row.end {
        let cw = chars.get(idx).map_or(0, |&c| char_width(c));
        if w + cw > col {
            break;
        }
        w += cw;
        idx += 1;
    }
    idx
}

/// Start and end char indices of the current logical line (delimited by newline chars).
pub(crate) fn line_bounds(text: &str, cursor: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let start = chars
        .get(..cursor)
        .unwrap_or(&[])
        .iter()
        .rposition(|&c| c == '\n')
        .map_or(0, |p| p + 1);
    let end = chars
        .get(cursor..)
        .unwrap_or(&[])
        .iter()
        .position(|&c| c == '\n')
        .map_or(chars.len(), |p| cursor + p);
    (start, end)
}

/// The part of the single line `text` that fits `width` columns and keeps the cursor in view.
pub(crate) fn line_window(text: &str, width: usize, cursor: usize) -> Row {
    let widths: Vec<usize> = text.chars().map(char_width).collect();
    let cursor = cursor.min(widths.len());
    // One column is for the cursor itself.
    let mut room = width.saturating_sub(1);
    let before = widths.get(..cursor).unwrap_or(&[]);
    let fits = before
        .iter()
        .rev()
        .take_while(|w| {
            let ok = **w <= room;
            room = room.saturating_sub(if ok { **w } else { room });
            ok
        })
        .count();
    let start = cursor.saturating_sub(fits);
    let mut used = 0usize;
    let shown = widths
        .get(start..)
        .unwrap_or(&[])
        .iter()
        .take_while(|w| {
            used = used.saturating_add(**w);
            used <= width
        })
        .count();
    Row {
        start,
        end: start.saturating_add(shown),
        hard: false,
    }
}

/// Extract the text of row `r`.
pub(crate) fn row_text(text: &str, row: Row) -> String {
    text.chars()
        .skip(row.start)
        .take(row.end - row.start)
        .collect()
}

/// Render one row into a `Line`; `sel` is the selected char index range `[lo, hi)`, highlighted with reverse video.
pub(crate) fn row_line(
    text: &str,
    row: Row,
    sel: Option<(usize, usize)>,
) -> ratatui::text::Line<'static> {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};

    let plain = row_text(text, row);
    let Some((lo, hi)) = sel else {
        return Line::raw(plain);
    };
    let from = lo.max(row.start).min(row.end);
    let to = hi.min(row.end).max(from);
    if from >= to {
        return Line::raw(plain);
    }
    let chars: Vec<char> = text.chars().collect();
    let prefix: String = chars.get(row.start..from).unwrap_or(&[]).iter().collect();
    let mid: String = chars.get(from..to).unwrap_or(&[]).iter().collect();
    let suffix: String = chars.get(to..row.end).unwrap_or(&[]).iter().collect();
    Line::from(vec![
        Span::raw(prefix),
        Span::styled(mid, Style::default().add_modifier(Modifier::REVERSED)),
        Span::raw(suffix),
    ])
}

/// Convert selection range into half-open char indices `[lo, hi)`; anchor == cursor means no selection.
pub(crate) fn selection_range(sel: Option<(usize, usize)>) -> Option<(usize, usize)> {
    let (a, h) = sel?;
    if a == h {
        None
    } else if a < h {
        Some((a, h + 1))
    } else {
        Some((h, a + 1))
    }
}

/// Plain text within the selection range.
pub(crate) fn selected_text(text: &str, sel: Option<(usize, usize)>) -> String {
    let Some((lo, hi)) = selection_range(sel) else {
        return String::new();
    };
    text.chars().skip(lo).take(hi.saturating_sub(lo)).collect()
}

/// Columns before the text: the left margin, the `>` prompt and a space.
pub(crate) const PROMPT_W: u16 = 4;

/// Width available to the text of an input area `outer_width` columns wide.
pub(crate) fn text_width(outer_width: u16) -> usize {
    usize::from(outer_width.saturating_sub(PROMPT_W))
}

/// Where the text goes inside the input area: below the separator line, after the prompt.
pub(crate) fn text_area(area: ratatui::layout::Rect) -> ratatui::layout::Rect {
    ratatui::layout::Rect {
        x: area.x.saturating_add(PROMPT_W),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(PROMPT_W),
        height: area.height.saturating_sub(1),
    }
}

/// Required height of the input area: the separator line plus the text rows.
pub(crate) fn height_for(text: &str, outer_width: u16) -> u16 {
    let n = rows(text, text_width(outer_width)).len().clamp(1, MAX_ROWS);
    n as u16 + 1
}
