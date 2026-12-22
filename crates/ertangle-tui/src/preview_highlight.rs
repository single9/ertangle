//! Syntax highlighting of the file preview: parsed on a background thread, painted when ready.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use ertangle_core::highlight::{Highlighter, Span as Token, TokenClass};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::theme::Theme;

#[derive(Debug)]
struct Shared {
    /// Spans of the displayed (sanitized) text of each line, filled in order.
    lines: Vec<OnceLock<Vec<Token>>>,
    finished: AtomicBool,
}

impl Shared {
    fn has(&self, line: usize) -> bool {
        self.lines.get(line).is_some_and(|l| l.get().is_some())
    }
}

/// The highlighting of one preview. Dropping it stops the thread.
#[derive(Debug, Clone)]
pub(crate) struct PreviewHighlight {
    shared: Arc<Shared>,
    /// Last line that was drawn plain because it was not parsed yet.
    waiting: Cell<Option<usize>>,
}

impl PreviewHighlight {
    pub(crate) fn start(path: &Path, lines: &[String]) -> Self {
        let shared = Arc::new(Shared {
            lines: lines.iter().map(|_| OnceLock::new()).collect(),
            finished: AtomicBool::new(false),
        });
        let worker = Arc::clone(&shared);
        let path = path.to_path_buf();
        let lines = lines.to_vec();
        let spawned = std::thread::Builder::new()
            .name("preview-highlight".to_string())
            .spawn(move || parse(&worker, path, &lines));
        if spawned.is_err() {
            shared.finished.store(true, Ordering::Release);
        }
        Self {
            shared,
            waiting: Cell::new(None),
        }
    }

    /// The spans of a line, or `None` while it is not parsed (or never will be).
    pub(crate) fn line(&self, index: usize) -> Option<&[Token]> {
        let spans = self.shared.lines.get(index).and_then(|l| l.get());
        if spans.is_none() && !self.shared.finished.load(Ordering::Acquire) {
            self.waiting
                .set(Some(self.waiting.get().map_or(index, |w| w.max(index))));
        }
        spans.map(Vec::as_slice)
    }

    /// Whether lines drawn plain have been parsed since, so the preview needs a redraw.
    pub(crate) fn take_progress(&self) -> bool {
        let Some(line) = self.waiting.get() else {
            return false;
        };
        let ready = self.shared.has(line) || self.shared.finished.load(Ordering::Acquire);
        if ready {
            self.waiting.set(None);
        }
        ready
    }

    #[cfg(test)]
    pub(crate) fn wait(&self) {
        while !self.shared.finished.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
}

fn parse(shared: &Arc<Shared>, path: PathBuf, lines: &[String]) {
    let first = lines.first().map_or("", String::as_str);
    if let Some(mut highlighter) = Highlighter::new(&path, first) {
        for (line, slot) in lines.iter().zip(&shared.lines) {
            // The preview was closed: nobody will read the rest.
            if Arc::strong_count(shared) == 1 || highlighter.is_exhausted() {
                break;
            }
            // Over-long lines stay plain, and are not worth sanitizing.
            if line.len() > 4 * ertangle_core::highlight::MAX_LINE_CHARS {
                continue;
            }
            let shown = crate::sanitize_display_text(line);
            // A line is set once, by this thread only.
            let _ = slot.set(highlighter.line(&shown));
        }
    }
    shared.finished.store(true, Ordering::Release);
}

fn class_style(class: TokenClass, theme: &Theme) -> Style {
    let fg = |color: Color| Style::default().fg(color);
    match class {
        TokenClass::Plain | TokenClass::Punctuation => Style::default(),
        TokenClass::Comment => fg(theme.muted).add_modifier(Modifier::ITALIC),
        TokenClass::String => fg(theme.success),
        TokenClass::Number | TokenClass::Constant => fg(theme.accent_secondary),
        TokenClass::Keyword => fg(theme.accent).add_modifier(Modifier::BOLD),
        TokenClass::Type => fg(theme.code),
        TokenClass::Function => fg(theme.info),
        TokenClass::Attribute => fg(theme.label),
    }
}

/// Split the shown start of a line into coloured spans over the `base` style.
///
/// With `filled` (the range highlight), colours too close to the background keep the base
/// foreground.
pub(crate) fn styled<'a>(
    text: &'a str,
    tokens: Option<&[Token]>,
    base: Style,
    filled: bool,
    theme: &Theme,
) -> Vec<Span<'a>> {
    let mut out = Vec::new();
    let mut start = 0;
    for token in tokens.unwrap_or_default() {
        let mut end = token.end.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let Some(part) = text.get(start..end).filter(|p| !p.is_empty()) else {
            continue;
        };
        let mut style = class_style(token.class, theme);
        let faint = token.class == TokenClass::Comment
            || matches!(style.fg, Some(Color::DarkGray | Color::Blue));
        if filled && faint {
            style.fg = None;
        }
        out.push(Span::styled(part, base.patch(style)));
        start = end;
    }
    if let Some(rest) = text.get(start..).filter(|r| !r.is_empty()) {
        out.push(Span::styled(rest, base));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(end: usize, class: TokenClass) -> Token {
        Token { end, class }
    }

    #[test]
    fn spans_are_clipped_to_the_shown_text() {
        let theme = Theme::default();
        let tokens = [
            token(2, TokenClass::Keyword),
            token(4, TokenClass::String),
            token(20, TokenClass::Comment),
        ];
        // The cut falls inside a three byte character.
        let out = styled("fn 中", Some(&tokens), Style::default(), false, &theme);
        let text: Vec<&str> = out.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, ["fn", " ", "中"]);
        assert_eq!(out[0].style.fg, Some(theme.accent));
        let cut = styled("fn", Some(&tokens), Style::default(), false, &theme);
        assert_eq!(cut.len(), 1);
    }

    #[test]
    fn highlighted_range_keeps_faint_colours_readable() {
        let theme = Theme::builtin("ansi").expect("ansi");
        let base = Style::default().fg(Color::White).bg(theme.surface);
        for class in [TokenClass::Comment, TokenClass::Type] {
            let out = styled("x", Some(&[token(1, class)]), base, true, &theme);
            assert_eq!(out[0].style.fg, Some(Color::White));
            assert_eq!(out[0].style.bg, Some(Color::Black));
        }
    }
}
