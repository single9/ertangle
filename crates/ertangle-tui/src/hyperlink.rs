//! OSC 8 hyperlinks, so the terminal can open links with its own gesture (e.g. Cmd+click).
//!
//! Widgets [`record`] the screen cells of each link while drawing, popups [`occlude`] what they
//! cover, and [`flush`] adds the escape codes once every widget is drawn. Nothing here touches the
//! filesystem, and the text used for selection, copy and search stays plain.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU16;
use std::path::Path;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use crate::markdown::{LinkTarget, WrapRowMeta};

/// Longer URLs are not emitted: terminals truncate or drop them.
const MAX_URL_BYTES: usize = 2000;

/// What may be emitted on this terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Osc8 {
    /// Host name for `file://` URLs. `None` when the terminal is on another machine.
    pub(crate) file_host: Option<String>,
}

impl Osc8 {
    /// Read the environment. No terminal queries.
    pub(crate) fn detect() -> Option<Self> {
        let term = std::env::var("TERM").unwrap_or_default();
        let host = nix::unistd::gethostname()
            .ok()
            .and_then(|h| h.into_string().ok());
        Self::from_env(&term, crate::clipboard::is_remote(), host.as_deref())
    }

    fn from_env(term: &str, remote: bool, host: Option<&str>) -> Option<Self> {
        if term == "dumb" || term == "linux" {
            return None;
        }
        let file_host = (!remote).then(|| percent_encode(host.unwrap_or_default(), b"-._"));
        Some(Self { file_host })
    }
}

fn percent_encode(s: &str, keep: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The URL to emit for a link target, or `None` when it must not become a hyperlink.
/// Relative file targets are joined onto `base_dir` without looking at the filesystem.
pub(crate) fn link_url(target: &str, base_dir: Option<&Path>, cfg: &Osc8) -> Option<String> {
    let target = target.trim();
    // Transcript text is untrusted: a control character could end the escape sequence.
    if target.chars().any(char::is_control) {
        return None;
    }
    let lower = target.to_ascii_lowercase();
    let url = if lower.starts_with("http://") || lower.starts_with("https://") {
        // Keep URL syntax (including existing escapes), encode spaces and non-ASCII.
        percent_encode(target, b"-._~:/?#[]@!$&'()*+,;=%")
    } else {
        let host = cfg.file_host.as_ref()?;
        let (path, _) = crate::preview::parse_file_target(target)?;
        if path.chars().any(char::is_control) {
            return None;
        }
        let path = crate::preview::resolve_local_path(&path, base_dir);
        if !path.is_absolute() {
            return None;
        }
        format!("file://{host}{}", percent_encode(path.to_str()?, b"-._~/"))
    };
    (url.len() <= MAX_URL_BYTES).then_some(url)
}

/// One link on one row of rendered lines, in display columns.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RowLink {
    pub(crate) line: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) url: String,
}

/// Columns scanned on each side of the shown rows. A longer URL is not emitted anyway.
const SCAN_MARGIN: usize = MAX_URL_BYTES + 1;
/// Table cells longer than this get no bare-URL links.
const MAX_CELL_SCAN: usize = 64 * 1024;

/// Links on rows `rows` of rendered lines: Markdown links, then bare `http(s)` URLs (including
/// ones split across wrapped rows). The cells of a Markdown link never take a URL from its label,
/// even when its own target may not be emitted.
pub(crate) fn row_links(
    lines: &[Line<'static>],
    meta: &[WrapRowMeta],
    links: &[LinkTarget],
    rows: std::ops::Range<usize>,
    base_dir: Option<&Path>,
    cfg: &Osc8,
) -> Vec<RowLink> {
    let markdown: Vec<&LinkTarget> = links.iter().filter(|l| rows.contains(&l.line)).collect();
    let mut out: Vec<RowLink> = markdown
        .iter()
        .filter_map(|l| {
            Some(RowLink {
                line: l.line,
                start: l.col_start,
                end: l.col_end,
                url: link_url(&l.url, base_dir, cfg)?,
            })
        })
        .collect();
    for (line, start, end, url) in bare_urls(lines, meta, rows) {
        let in_markdown = markdown
            .iter()
            .any(|l| l.line == line && start < l.col_end && l.col_start < end);
        if let Some(url) = link_url(&url, base_dir, cfg).filter(|_| !in_markdown) {
            out.push(RowLink {
                line,
                start,
                end,
                url,
            });
        }
    }
    out
}

fn web_urls(text: &str) -> impl Iterator<Item = (usize, usize, String)> {
    crate::mouse::url_spans(text)
        .into_iter()
        .filter(|(_, _, url)| url.starts_with("http"))
}

/// `(row, start column, end column, URL)` of the bare URLs shown on `rows`.
fn bare_urls(
    lines: &[Line<'static>],
    meta: &[WrapRowMeta],
    rows: std::ops::Range<usize>,
) -> Vec<(usize, usize, usize, String)> {
    let mut out = Vec::new();
    let mut cells = HashMap::new();
    let end = rows.end.min(lines.len());
    let mut row = rows.start;
    while row < end {
        if let Some(m) = meta.get(row).filter(|m| !m.cells.is_empty()) {
            for cell in m.cells.iter().filter(|c| c.text.len() <= MAX_CELL_SCAN) {
                let urls = cells
                    .entry(cell.text.as_ptr())
                    .or_insert_with(|| web_urls(&cell.text).collect::<Vec<_>>());
                for (from, to, url) in urls {
                    let a = (*from).max(cell.offset);
                    let b = (*to).min(cell.offset.saturating_add(cell.width));
                    if a < b {
                        let col = |x: usize| cell.col + (x - cell.offset);
                        out.push((row, col(a), col(b), url.clone()));
                    }
                }
            }
            row += 1;
            continue;
        }
        let mut next = row + 1;
        while next < end && crate::logical::is_continuation(meta, next) {
            next += 1;
        }
        let logical = crate::logical::join(lines, meta, row..next, SCAN_MARGIN);
        for (from, to, url) in web_urls(&logical.text) {
            let shown = logical.spans(from..to).filter(|(r, ..)| rows.contains(r));
            out.extend(shown.map(|(r, a, b)| (r, a, b, url.clone())));
        }
        row = next;
    }
    out
}

struct ScreenLink {
    x: u16,
    y: u16,
    /// What was drawn there, to leave alone a cell that something else drew over later.
    symbol: String,
    url: String,
}

thread_local! {
    static CELLS: RefCell<Vec<ScreenLink>> = const { RefCell::new(Vec::new()) };
    static OCCLUDED: RefCell<Vec<Rect>> = const { RefCell::new(Vec::new()) };
}

/// Forget the previous frame.
pub(crate) fn reset() {
    CELLS.with(|c| c.borrow_mut().clear());
    OCCLUDED.with(|c| c.borrow_mut().clear());
}

/// Whether a popup drawn in this frame covers the position.
pub(crate) fn is_occluded(column: u16, row: u16) -> bool {
    let pos = ratatui::layout::Position::new(column, row);
    OCCLUDED.with(|c| c.borrow().iter().any(|r| r.contains(pos)))
}

/// Remember the drawn cells of `links`, whose line `first_line` is at the top of `area`.
pub(crate) fn record(buf: &Buffer, area: Rect, first_line: usize, links: &[RowLink]) {
    CELLS.with(|cells| {
        let mut cells = cells.borrow_mut();
        for link in links {
            let Some(row) = link.line.checked_sub(first_line) else {
                continue;
            };
            if row >= usize::from(area.height) {
                continue;
            }
            let y = area
                .y
                .saturating_add(u16::try_from(row).unwrap_or(u16::MAX));
            let mut col = link.start;
            while col < link.end.min(usize::from(area.width)) {
                let x = area
                    .x
                    .saturating_add(u16::try_from(col).unwrap_or(u16::MAX));
                let Some(cell) = buf.cell((x, y)) else {
                    break;
                };
                let symbol = cell.symbol().to_string();
                col += symbol.width().max(1);
                cells.push(ScreenLink {
                    x,
                    y,
                    symbol,
                    url: link.url.clone(),
                });
            }
        }
    });
}

/// A popup or overlay covers `area`.
pub(crate) fn occlude(area: Rect) {
    OCCLUDED.with(|c| c.borrow_mut().push(area));
    CELLS.with(|cells| {
        cells.borrow_mut().retain(|c| {
            // A wide character half under the popup counts as covered.
            let width = u16::try_from(c.symbol.width().max(1)).unwrap_or(1);
            !area.intersects(Rect::new(c.x, c.y, width, 1))
        });
    });
}

/// Wrap every recorded cell in its own OSC 8 pair, so a partial redraw never leaves a link open.
pub(crate) fn flush(buf: &mut Buffer) {
    CELLS.with(|cells| {
        for link in cells.borrow_mut().drain(..) {
            let Some(cell) = buf.cell_mut((link.x, link.y)) else {
                continue;
            };
            if cell.symbol() != link.symbol || cell.diff_option != CellDiffOption::None {
                continue;
            }
            let width = u16::try_from(link.symbol.width()).unwrap_or(1);
            let Some(width) = NonZeroU16::new(width) else {
                continue;
            };
            let mut hasher = DefaultHasher::new();
            link.url.hash(&mut hasher);
            let symbol = format!(
                "\x1b]8;id={:x};{}\x1b\\{}\x1b]8;;\x1b\\",
                hasher.finish(),
                link.url,
                link.symbol
            );
            cell.set_symbol(&symbol)
                .set_diff_option(CellDiffOption::ForcedWidth(width));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;
    use ratatui::widgets::{Paragraph, Widget};

    fn local() -> Osc8 {
        Osc8 {
            file_host: Some("box".into()),
        }
    }

    fn draw(src: &[&str], width: u16) -> (Buffer, Vec<RowLink>) {
        let (lines, links, meta) =
            crate::markdown::Renderer::new().render_and_wrap_with_meta(src, usize::from(width), 0);
        let found = row_links(&lines, &meta, &links, 0..lines.len(), None, &local());
        let area = Rect::new(0, 0, width, lines.len() as u16);
        let mut buf = Buffer::empty(area);
        Paragraph::new(lines).render(area, &mut buf);
        (buf, found)
    }

    #[test]
    fn urls_are_checked_and_encoded() {
        let cfg = local();
        assert_eq!(
            link_url("https://e.com/a b?q=1#x", None, &cfg).as_deref(),
            Some("https://e.com/a%20b?q=1#x")
        );
        for bad in [
            "https://e.com/\x1b]8;;",
            "https://e.com/\x07",
            "https://e.com/\u{9b}",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "#anchor",
            "relative/without/base.rs",
        ] {
            assert_eq!(link_url(bad, None, &cfg), None, "{bad:?}");
        }
        let long = format!("https://e.com/{}", "a".repeat(MAX_URL_BYTES));
        assert_eq!(link_url(&long, None, &cfg), None);
        assert_eq!(
            link_url("src/a b.rs:12", Some(Path::new("/w")), &cfg).as_deref(),
            Some("file://box/w/src/a%20b.rs")
        );
    }

    #[test]
    fn remote_and_limited_terminals() {
        assert_eq!(Osc8::from_env("dumb", false, Some("h")), None);
        assert_eq!(Osc8::from_env("linux", false, Some("h")), None);
        let remote = Osc8::from_env("xterm", true, Some("h")).unwrap();
        assert_eq!(link_url("/tmp/a.rs", None, &remote), None);
        assert!(link_url("https://e.com", None, &remote).is_some());
    }

    #[test]
    fn wrapped_and_cjk_links_share_one_id_and_keep_column_widths() {
        for src in [
            "see [a long link label here](https://e.com/x) end",
            "[中文連結標籤很長的文字](https://e.com/x)",
            "https://e.com/x/a/very/long/path/indeed",
        ] {
            let (plain, found) = draw(&[src], 12);
            assert!(found.len() >= 2, "{src}: {found:?}");
            let mut buf = plain.clone();
            reset();
            record(&buf, buf.area, 0, &found);
            flush(&mut buf);
            let linked: Vec<_> = buf
                .content
                .iter()
                .zip(&plain.content)
                .filter(|(a, b)| a.symbol() != b.symbol())
                .collect();
            assert!(!linked.is_empty());
            let first_id = linked[0].0.symbol().split(';').nth(1).unwrap().to_string();
            for (cell, was) in linked {
                assert!(cell.symbol().starts_with("\x1b]8;id="), "{src}");
                assert!(cell.symbol().ends_with("\x1b]8;;\x1b\\"));
                assert_eq!(cell.symbol().split(';').nth(1), Some(first_id.as_str()));
                let CellDiffOption::ForcedWidth(w) = cell.diff_option else {
                    panic!("width not forced");
                };
                assert_eq!(usize::from(w.get()), was.symbol().width());
            }
        }
    }

    #[test]
    fn table_cell_urls_are_linked_on_every_row() {
        let (_, found) = draw(
            &[
                "| U | N |",
                "| - | - |",
                "| https://e.com/a/long/path/in/a/cell | x |",
            ],
            20,
        );
        assert!(found.len() >= 2);
        assert!(found
            .iter()
            .all(|l| l.url == "https://e.com/a/long/path/in/a/cell"));
    }

    #[test]
    fn a_rejected_link_never_takes_a_url_from_its_label() {
        for src in [
            "[https://good.com/login](javascript:alert(1))",
            "[https://good.com/a/very/long/label/that/wraps](javascript:x)",
            "| a |\n| - |\n| [https://good.com](mailto:a@b) |",
        ] {
            let lines: Vec<&str> = src.split('\n').collect();
            let (_, found) = draw(&lines, 24);
            assert!(found.is_empty(), "{src}: {found:?}");
        }
        let long = format!("[https://good.com](https://e.com/{})", "a".repeat(2100));
        assert!(draw(&[&long], 40).1.is_empty());
    }

    #[test]
    fn extreme_lines_are_scanned_only_around_what_is_shown() {
        let url = "https://example.com/a ";
        let line = url.repeat(500_000 / url.len());
        let lines = crate::markdown::wrap_line(Line::raw(line), 100);
        let meta: Vec<WrapRowMeta> = (0..lines.len())
            .map(|row| WrapRowMeta {
                soft_wrap: row > 0,
                ..WrapRowMeta::default()
            })
            .collect();
        let logical = crate::logical::join(&lines, &meta, 2000..2040, SCAN_MARGIN);
        assert!(logical.text.len() < 16 * 1024, "{}", logical.text.len());
        let found = row_links(&lines, &meta, &[], 2000..2040, None, &local());
        assert!(!found.is_empty());
        assert!(found.iter().all(|l| l.url == "https://example.com/a"));
    }

    #[test]
    fn covered_and_overdrawn_cells_are_left_alone() {
        let (plain, found) = draw(&["https://e.com/abc"], 40);
        let mut buf = plain.clone();
        reset();
        record(&buf, buf.area, 0, &found);
        occlude(Rect::new(0, 0, 4, 1));
        buf.set_string(4, 0, "Z", Style::default());
        flush(&mut buf);
        assert!(buf.content[..5]
            .iter()
            .all(|c| !c.symbol().contains('\x1b')));
        assert!(buf.content[5].symbol().contains("\x1b]8;"));
    }
}
