//! Display-column arithmetic. Columns are counted per grapheme cluster, as ratatui draws them.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// `(byte offset, grapheme, width)` for every grapheme of `s`.
pub(crate) fn graphemes(s: &str) -> impl Iterator<Item = (usize, &str, usize)> {
    s.grapheme_indices(true).map(|(at, g)| (at, g, g.width()))
}

/// Display width of `s`.
pub(crate) fn width(s: &str) -> usize {
    graphemes(s).map(|(_, _, w)| w).sum()
}

/// The graphemes of `s` that start in the columns `from..to`.
pub(crate) fn slice(s: &str, from: usize, to: usize) -> &str {
    let mut col = 0usize;
    let mut start = s.len();
    let mut end = s.len();
    for (at, _, w) in graphemes(s) {
        if col >= to {
            end = at;
            break;
        }
        if col >= from && start == s.len() {
            start = at;
        }
        col += w;
    }
    s.get(start..end).unwrap_or("")
}

/// Byte offset of the grapheme covering column `col`.
pub(crate) fn byte_at(s: &str, col: usize) -> Option<usize> {
    let mut seen = 0usize;
    graphemes(s).find_map(|(at, _, w)| {
        let hit = col >= seen && col < seen + w.max(1);
        seen += w;
        hit.then_some(at)
    })
}

/// Characters that end a URL or a path in running text.
pub(crate) fn is_text_delimiter(c: char) -> bool {
    c.is_whitespace() || "\"'`<>「」『』（）《》【】“”‘’，。、；：！？│".contains(c)
}
