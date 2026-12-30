//! Minimal Markdown renderer (zero external dependencies).
//!
//! Converts plain agent transcript text into Ratatui [`Line`] / [`Span`] values, supporting:
//! headings, bold/italic/strikethrough, inline code, links, unordered/ordered/task lists,
//! blockquotes, horizontal rules, fenced code blocks (with language tag and background), and GFM tables.
//!
//! Also recognizes semantic prefixes added by ertangle in transcripts: `❯ ` (user prompt, drawn
//! behind a bar instead of the mark, like `» ` and `⌘ `),
//! `⋯ ` (thought, also compatible with legacy `💭 `), `▸ ` (tool call), and `💬 ` (review comment),
//! each rendered in a distinct color.
//!
//! Intentionally line-oriented: a single `render` re-renders the entire source,
//! so fence/table state does not need to be stored across calls.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::sync::Arc;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::highlighting::{CodeRef, Lang, Source, MAX_BLOCK_LINES};
use crate::theme::Theme;
use crate::ui::COLUMN_GAP;

/// Clickable link in transcript (line index, display-column range, and target URL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkTarget {
    pub line: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub url: String,
}

/// Per-visual-row metadata used to reconstruct logical lines across soft wraps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrapRowMeta {
    /// Set on code block rows that can be highlighted when drawn.
    pub(crate) code: Option<CodeRef>,
    /// True when this visual row is a soft-wrap continuation of the previous row.
    pub soft_wrap: bool,
    /// Leading display columns to skip when joining logical line text (e.g. `  ▌ ` in code blocks).
    pub content_col_start: usize,
    /// Optional exclusive display-column end (excluding right padding in code blocks).
    pub content_col_end: Option<usize>,
    /// Cells of a Markdown table row. Empty for every other row.
    pub cells: Vec<TableCell>,
    /// Drawn behind the bar of a prompt in this colour. The wrapper adds the bar to every row.
    pub(crate) bar: Option<Color>,
    /// Set on the first row of a prompt whose time is shown.
    pub(crate) time_slot: Option<crate::prompt_time::TimeSlot>,
    /// Row added for spacing. It is not part of the transcript and is never copied.
    pub(crate) spacer: bool,
    /// The transcript line this row was drawn from, shared by all of its rows.
    pub(crate) source: Option<Arc<SourceLine>>,
}

/// A transcript line as received, for copying it as Markdown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SourceLine {
    /// Without the marks that ertangle adds to stored lines.
    pub(crate) text: String,
    pub(crate) kind: SourceKind,
    /// Opening fence above this line that has no row of its own.
    pub(crate) opens: Option<String>,
    /// Closing fence below this line, which never has a row of its own.
    pub(crate) closes: Option<String>,
    /// Fences of empty unnamed blocks below this line, which have no rows at all.
    pub(crate) empty_after: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SourceKind {
    #[default]
    Text,
    /// A fence that names its language, which is drawn as the header of the block.
    Fence,
    /// A line inside a fenced block.
    Code,
}

impl SourceLine {
    /// `raw` keeps its tabs. A line with other control characters is copied as it is shown.
    pub(crate) fn new(raw: &str, kind: SourceKind) -> Self {
        Self {
            text: safe_text(raw),
            kind,
            ..Self::default()
        }
    }
}

/// `raw` as it may be copied: with its tabs, unless it has other control characters.
fn safe_text(raw: &str) -> String {
    if raw.chars().any(|c| c.is_control() && c != '\t') {
        crate::sanitize_display_text(raw).into_owned()
    } else {
        raw.to_string()
    }
}

/// What a source line adds to the drawn rows.
enum Step {
    /// Its rows are drawn from this line.
    Rows(SourceLine),
    /// A fence that opens a block and draws nothing.
    Opens(String),
    /// A fence that closes a block and draws nothing.
    Closes(String),
    /// Its rows name their source themselves.
    Done,
}

/// Name the source line of every row. `steps` are the lines in order, each with the index of its
/// first row.
fn attach_sources(rows: &mut [LineWithLinksAndMeta], steps: Vec<(usize, Step)>) {
    let mut lines: Vec<(usize, Option<SourceLine>)> = Vec::with_capacity(steps.len());
    let mut opens: Option<String> = None;
    // Empty unnamed blocks, each with the index of the row that follows it.
    let mut empty: Vec<(usize, [String; 2])> = Vec::new();
    for (start, step) in steps {
        match step {
            Step::Rows(mut line) => {
                line.opens = opens.take();
                lines.push((start, Some(line)));
            }
            Step::Opens(fence) => opens = Some(fence),
            Step::Closes(fence) => match (opens.take(), lines.last_mut()) {
                (Some(open), _) => empty.push((start, [open, fence])),
                (None, Some((_, Some(line)))) => line.closes = Some(fence),
                (None, _) => {}
            },
            Step::Done => lines.push((start, None)),
        }
    }
    let mut lines = lines.into_iter().peekable();
    while let Some((start, line)) = lines.next() {
        let end = lines.peek().map_or(rows.len(), |(next, _)| *next);
        let Some(line) = line.map(Arc::new) else {
            continue;
        };
        for (_, _, meta) in rows.get_mut(start..end).into_iter().flatten() {
            meta.source = Some(Arc::clone(&line));
        }
    }
    for (next, fences) in empty {
        add_empty_block(rows, next, fences);
    }
}

/// Keep the fences of an empty block with the line of the row above `next`, whatever drew it.
fn add_empty_block(rows: &mut [LineWithLinksAndMeta], next: usize, fences: [String; 2]) {
    let above = next.checked_sub(1).and_then(|row| rows.get(row));
    let Some(old) = above.and_then(|(_, _, meta)| meta.source.clone()) else {
        return;
    };
    let mut line = SourceLine::clone(&old);
    line.empty_after.extend(fences);
    let line = Arc::new(line);
    for (_, _, meta) in rows {
        if meta.source.as_ref().is_some_and(|s| Arc::ptr_eq(s, &old)) {
            meta.source = Some(Arc::clone(&line));
        }
    }
}

/// The part of one table cell that is shown on a visual row, with the whole cell text so a link
/// split across the rows of a wrapped cell can be read back exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableCell {
    /// Display column where this row's chunk starts.
    pub col: usize,
    /// Display width of this row's chunk.
    pub width: usize,
    /// Display width of the cell text shown on earlier rows.
    pub offset: usize,
    /// Rendered text of the whole cell.
    pub text: Arc<str>,
}

pub type RawLink = (usize, usize, String);
pub type LineWithLinks = (Line<'static>, Vec<RawLink>);
pub type LineWithLinksAndMeta = (Line<'static>, Vec<RawLink>, WrapRowMeta);

/// Opening fence metadata used to match a CommonMark closing fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FenceOpen {
    pub ch: char,
    pub count: usize,
}

/// Line-by-line Markdown renderer.
#[derive(Default)]
pub struct Renderer {
    fence: Option<FenceOpen>,
    /// The lines of the open fence, when it names a language, and the next line in them.
    code: Option<(Arc<Source>, usize)>,
    /// Display column the source starts at (command output is indented).
    start_col: usize,
    /// Rendering what a command printed.
    in_output: bool,
    theme: Theme,
    /// The time of each source line that is the first line of a prompt with one.
    pub(crate) slots: Vec<Option<crate::prompt_time::TimeSlot>>,
}

impl Renderer {
    #[cfg(test)]
    pub fn new() -> Self {
        Self {
            fence: None,
            code: None,
            start_col: 0,
            in_output: false,
            theme: Theme::default(),
            slots: Vec::new(),
        }
    }

    /// Renderer that draws with `theme` (T159).
    pub fn with_theme(theme: &Theme) -> Self {
        Self {
            fence: None,
            code: None,
            start_col: 0,
            in_output: false,
            theme: theme.clone(),
            slots: Vec::new(),
        }
    }

    /// Render and wrap lines, returning all column-aligned link targets.
    #[cfg(test)]
    pub fn render_and_wrap<S: AsRef<str>>(
        &mut self,
        src: &[S],
        width: usize,
        base_line_idx: usize,
    ) -> (Vec<Line<'static>>, Vec<LinkTarget>) {
        let (lines, links, _) = self.render_and_wrap_with_meta(src, width, base_line_idx);
        (lines, links)
    }

    /// Render and wrap lines, returning link targets and per-row wrap metadata.
    pub fn render_and_wrap_with_meta<S: AsRef<str>>(
        &mut self,
        src: &[S],
        width: usize,
        base_line_idx: usize,
    ) -> (Vec<Line<'static>>, Vec<LinkTarget>, Vec<WrapRowMeta>) {
        let lines_with_meta = self.render_with_links_and_meta(src, width);
        wrap_lines_with_meta_and_links(lines_with_meta, width, base_line_idx)
    }

    /// Render including per-line internal link column spans.
    #[cfg(test)]
    pub fn render_with_links<S: AsRef<str>>(
        &mut self,
        src: &[S],
        width: usize,
    ) -> Vec<LineWithLinks> {
        self.render_with_links_and_meta(src, width)
            .into_iter()
            .map(|(l, links, _)| (l, links))
            .collect()
    }

    /// Render including per-line internal link column spans and soft-wrap metadata.
    pub fn render_with_links_and_meta<S: AsRef<str>>(
        &mut self,
        src: &[S],
        width: usize,
    ) -> Vec<LineWithLinksAndMeta> {
        let sanitized: Vec<std::borrow::Cow<'_, str>> = src
            .iter()
            .map(|s| crate::sanitize_display_text(s.as_ref()))
            .collect();
        let raw: Vec<&str> = src.iter().map(AsRef::as_ref).collect();
        self.render_shown(&sanitized, &raw, width)
    }

    /// Render the lines as `shown`; `raw` are the same lines as received, whose tabs only the
    /// highlighter reads.
    fn render_shown(
        &mut self,
        sanitized: &[std::borrow::Cow<'_, str>],
        raw: &[&str],
        width: usize,
    ) -> Vec<LineWithLinksAndMeta> {
        self.fence = None;
        let theme = &self.theme;
        let mut prompt_color: Option<Color> = None;
        let mut out = Vec::with_capacity(sanitized.len());
        let mut steps: Vec<(usize, Step)> = Vec::with_capacity(sanitized.len());
        let mut i = 0usize;
        while i < sanitized.len() {
            let Some(line) = sanitized.get(i).map(|s| s.as_ref()) else {
                break;
            };
            let original = raw.get(i).copied().unwrap_or(line);
            let from = |text: &str, kind| Step::Rows(SourceLine::new(text, kind));

            if let Some(color) = prompt_color {
                if let Some(rest) = line.strip_prefix("  ") {
                    let text = original.strip_prefix("  ").unwrap_or(rest);
                    steps.push((out.len(), from(text, SourceKind::Text)));
                    let (spans, links) = inline_with_links(rest.trim_end(), prompt_body(), theme);
                    out.push((Line::from(spans), links, prompt_row(color)));
                    i += 1;
                    continue;
                }
                prompt_color = None;
            }

            if line.starts_with(ertangle_core::COMMAND_OUTPUT_MARK) {
                let mark = ertangle_core::COMMAND_OUTPUT_MARK;
                let (shown, originals): (Vec<&str>, Vec<&str>) = sanitized
                    .iter()
                    .zip(raw)
                    .skip(i)
                    .map_while(|(shown, raw)| {
                        let shown = shown.strip_prefix(mark)?;
                        Some((shown, raw.strip_prefix(mark).unwrap_or(shown)))
                    })
                    .unzip();
                i += shown.len();
                steps.push((out.len(), Step::Done));
                out.extend(command_output_lines(&shown, &originals, width, theme));
                continue;
            }

            // What a command printed is not a prompt, whatever it starts with.
            if self.fence.is_none() && !self.in_output {
                if let Some(((l, links), color)) = prompt_line(line, theme) {
                    prompt_color = Some(color);
                    steps.push((out.len(), from(&prompt_text(original), SourceKind::Text)));
                    let mut row = prompt_row(color);
                    row.time_slot = self.slots.get(i).copied().flatten();
                    out.push((l, links, row));
                    i += 1;
                    continue;
                }
            }

            if let Some(open) = self.fence {
                // The bar and the tint already mark the block: the closing fence draws nothing.
                if is_closing_fence(line, open) {
                    self.fence = None;
                    steps.push((out.len(), Step::Closes(safe_text(original))));
                } else {
                    steps.push((out.len(), from(original, SourceKind::Code)));
                    let at = self.code.as_mut().map(|(source, next)| {
                        let at = (Arc::clone(source), *next);
                        *next += 1;
                        at
                    });
                    let mut offset = 0;
                    for (idx, row) in code_line_with_width(line, width, theme)
                        .into_iter()
                        .enumerate()
                    {
                        let CodeRow {
                            line: cl,
                            width: content_w,
                            bytes: len,
                        } = row;
                        let code = at
                            .as_ref()
                            .filter(|(source, i)| *i < source.len() && !line.is_empty())
                            .map(|(source, i)| CodeRef {
                                source: Arc::clone(source),
                                line: *i,
                                offset,
                                len,
                            });
                        offset += len;
                        out.push((
                            cl,
                            Vec::new(),
                            WrapRowMeta {
                                soft_wrap: idx > 0,
                                content_col_start: 4,
                                content_col_end: Some(4 + content_w),
                                code,
                                ..WrapRowMeta::default()
                            },
                        ));
                    }
                }
                i += 1;
                continue;
            }

            if let Some((open, lang)) = open_fence(line) {
                self.fence = Some(open);
                self.code = (!lang.is_empty()).then(|| {
                    let body = sanitized.iter().zip(raw).skip(i + 1);
                    (fence_source(body, open, &lang, self.start_col), 0)
                });
                // Only a named language gets a header row; the fence itself is never drawn.
                if lang.is_empty() {
                    steps.push((out.len(), Step::Opens(safe_text(original))));
                } else {
                    steps.push((out.len(), from(original, SourceKind::Fence)));
                    out.push((
                        Line::from(vec![
                            Span::styled("  ▌ ", Style::default().fg(theme.rule)),
                            Span::styled(lang, crate::ui::meta(theme)),
                        ]),
                        Vec::new(),
                        WrapRowMeta {
                            content_col_start: 4,
                            ..WrapRowMeta::default()
                        },
                    ));
                }
                i += 1;
                continue;
            }

            let next_line = sanitized.get(i + 1).map(|s| s.as_ref());
            if is_table_row(line) && next_line.is_some_and(is_table_sep) {
                let Some(sep_line) = next_line else { break };
                let mut block = vec![line];
                let mut j = i + 2;
                while let Some(row_str) = sanitized.get(j).map(|s| s.as_ref()) {
                    if !is_table_row(row_str) {
                        break;
                    }
                    block.push(row_str);
                    j += 1;
                }
                steps.push((out.len(), Step::Done));
                let source = raw.get(i..j).unwrap_or(&[]);
                out.extend(render_table(&block, sep_line, source, width, theme));
                i = j;
                continue;
            }

            let text = crate::app::strip_thought_prefix(original).unwrap_or(original);
            steps.push((out.len(), from(text, SourceKind::Text)));
            let (l, links) = render_line_with_links(line, width, theme);
            // The mark of a thought is drawn like a gutter, not part of its text.
            let meta = WrapRowMeta {
                content_col_start: crate::app::strip_thought_prefix(line)
                    .map_or(0, |_| UnicodeWidthStr::width(THOUGHT_MARK)),
                ..WrapRowMeta::default()
            };
            out.push((l, links, meta));
            i += 1;
        }
        attach_sources(&mut out, steps);
        out
    }

    /// Render source lines into styled lines. `width` is the available display width (excluding borders).
    #[cfg(test)]
    pub fn render<S: AsRef<str>>(&mut self, src: &[S], width: usize) -> Vec<Line<'static>> {
        self.render_with_links(src, width)
            .into_iter()
            .map(|(l, _)| l)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Line rendering
// ---------------------------------------------------------------------------

/// The lines of the fence opened before `body`, as the highlighter reads them.
fn fence_source<'a>(
    body: impl Iterator<Item = (&'a std::borrow::Cow<'a, str>, &'a &'a str)>,
    open: FenceOpen,
    lang: &str,
    start_col: usize,
) -> Arc<Source> {
    let lines = body
        .take(MAX_BLOCK_LINES)
        .take_while(|(shown, _)| {
            !is_closing_fence(shown, open) && !shown.starts_with(ertangle_core::COMMAND_OUTPUT_MARK)
        })
        .map(|(_, raw)| raw.to_string())
        .collect();
    Source::new(Lang::Fence(lang.to_string()), lines, start_col)
}

/// A block of command output: rendered as markdown on its own (its fences do not leak into the reply),
/// behind a muted gutter.
fn command_output_lines(
    block: &[&str],
    raw: &[&str],
    width: usize,
    theme: &Theme,
) -> Vec<LineWithLinksAndMeta> {
    let gutter = ertangle_core::COMMAND_OUTPUT_MARK;
    let indent = gutter.chars().count();
    let mut renderer = Renderer::with_theme(theme);
    renderer.start_col = UnicodeWidthStr::width(gutter);
    renderer.in_output = true;
    renderer
        .render_shown(
            &block
                .iter()
                .map(|line| std::borrow::Cow::Borrowed(*line))
                .collect::<Vec<_>>(),
            raw,
            width.saturating_sub(indent),
        )
        .into_iter()
        .enumerate()
        .map(|(i, (mut line, links, mut meta))| {
            let prefix = if i == 0 {
                gutter.to_string()
            } else {
                " ".repeat(indent)
            };
            line.spans
                .insert(0, Span::styled(prefix, Style::default().fg(theme.muted)));
            let links = links
                .into_iter()
                .map(|(a, b, url)| (a.saturating_add(indent), b.saturating_add(indent), url))
                .collect();
            meta.content_col_start = meta.content_col_start.saturating_add(indent);
            meta.content_col_end = meta.content_col_end.map(|e| e.saturating_add(indent));
            for cell in &mut meta.cells {
                cell.col = cell.col.saturating_add(indent);
            }
            (line, links, meta)
        })
        .collect()
}

/// The first line of a prompt without its mark, and the colour of its bar. Another agent's prompt
/// starts with its name.
fn prompt_line(line: &str, theme: &Theme) -> Option<(LineWithLinks, Color)> {
    let plain = |rest: &str, color: Color| {
        let (spans, links) = inline_with_links(rest, prompt_body(), theme);
        ((Line::from(spans), links), color)
    };
    let (from, rest) = ertangle_core::parse_prompt_line(line)?;
    if let Some(command) = line.strip_prefix(ertangle_core::COMMAND_PROMPT_MARK) {
        return Some(plain(command, theme.accent));
    }
    Some(match from {
        None => plain(rest, theme.user_prompt_color()),
        Some(name) => {
            let color = theme.peer_prompt_color();
            let head = format!("[{name}] ");
            let shown = prefixed_with_links(&head, rest, color, prompt_body(), theme);
            (shown, color)
        }
    })
}

/// The first line of a prompt as it is copied: without its mark, but with the name of the sender.
fn prompt_text(line: &str) -> String {
    match ertangle_core::parse_prompt_line(line) {
        Some((Some(name), rest)) => format!("[{name}] {rest}"),
        Some((None, rest)) => rest.to_string(),
        None => line.to_string(),
    }
}

/// Metadata of a prompt row, before the wrapper adds the bar.
fn prompt_row(color: Color) -> WrapRowMeta {
    WrapRowMeta {
        bar: Some(color),
        ..WrapRowMeta::default()
    }
}

/// Drawn before a thought.
const THOUGHT_MARK: &str = "· ";

fn render_line_with_links(
    line: &str,
    width: usize,
    theme: &Theme,
) -> (Line<'static>, Vec<(usize, usize, String)>) {
    if line.trim().is_empty() {
        return (Line::raw(String::new()), Vec::new());
    }
    if let Some(rest) = crate::app::strip_thought_prefix(line) {
        let thought = crate::ui::meta(theme).add_modifier(Modifier::ITALIC);
        return prefixed_with_links(THOUGHT_MARK, rest, theme.muted, thought, theme);
    }
    if let Some(rest) = line.strip_prefix("▸ ") {
        return tool_line_with_links(rest, theme);
    }
    if let Some(rest) = line.strip_prefix("💬 ") {
        let color = theme.accent_secondary;
        return prefixed_with_links("💬 ", rest, color, Style::default().fg(color), theme);
    }
    if let Some((level, rest)) = heading(line) {
        return heading_line_with_links(level, rest, theme);
    }
    if is_hr(line) {
        return (
            Line::from(Span::styled(
                "─".repeat(width.max(1)),
                Style::default().fg(theme.rule),
            )),
            Vec::new(),
        );
    }
    if let Some(rest) = line.strip_prefix("> ") {
        let prefix_span = Span::styled("▏ ", Style::default().fg(theme.success));
        let prefix_w = prefix_span.content.width();
        let (inline_spans, inline_links) = inline_with_links(
            rest,
            Style::default()
                .fg(theme.success)
                .add_modifier(Modifier::ITALIC),
            theme,
        );
        let mut spans = vec![prefix_span];
        spans.extend(inline_spans);
        let shifted = inline_links
            .into_iter()
            .map(|(s, e, u)| (s + prefix_w, e + prefix_w, u))
            .collect();
        return (Line::from(spans), shifted);
    }
    if line.trim() == ">" {
        return (
            Line::styled("▏", Style::default().fg(theme.success)),
            Vec::new(),
        );
    }
    if let Some((l, links)) = list_line_with_links(line, theme) {
        return (l, links);
    }
    let (spans, links) = inline_with_links(line, Style::default(), theme);
    (Line::from(spans), links)
}

/// Text of a prompt: bold, so that the turns of a conversation are found by weight. Its mark
/// alone carries the colour that tells who wrote it.
fn prompt_body() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

fn prefixed_with_links(
    prefix: &str,
    rest: &str,
    color: Color,
    base: Style,
    theme: &Theme,
) -> (Line<'static>, Vec<(usize, usize, String)>) {
    let p_span = Span::styled(
        prefix.to_string(),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    );
    let p_w = p_span.content.width();
    let (inline_spans, inline_links) = inline_with_links(rest, base, theme);
    let mut spans = vec![p_span];
    spans.extend(inline_spans);
    let shifted = inline_links
        .into_iter()
        .map(|(s, e, u)| (s + p_w, e + p_w, u))
        .collect();
    (Line::from(spans), shifted)
}

fn tool_line_with_links(rest: &str, theme: &Theme) -> LineWithLinks {
    let quiet = crate::ui::meta(theme);
    let mut spans = vec![Span::styled("▸ ", quiet)];
    let mut it = rest.splitn(2, ' ');
    let name = it.next().unwrap_or("");
    let tail = it.next().unwrap_or("");
    spans.push(Span::styled(name.to_string(), quiet));
    let mut links = Vec::new();
    if !tail.is_empty() {
        spans.push(Span::raw(" "));
        let prefix_w = spans_width(&spans);
        let (tail_spans, tail_links) = inline_with_links(tail, quiet, theme);
        spans.extend(tail_spans);
        links.extend(
            tail_links
                .into_iter()
                .map(|(s, e, u)| (s.saturating_add(prefix_w), e.saturating_add(prefix_w), u)),
        );
    }
    (Line::from(spans), links)
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let t = line.trim_start();
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &t[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    Some((hashes, rest.trim_start()))
}

fn heading_line_with_links(
    level: usize,
    rest: &str,
    theme: &Theme,
) -> (Line<'static>, Vec<(usize, usize, String)>) {
    // One size only: level 1 is underlined, the rest are told apart by their position.
    let style = if level == 1 {
        crate::ui::title(theme).add_modifier(Modifier::UNDERLINED)
    } else {
        crate::ui::title(theme)
    };
    let (spans, links) = inline_with_links(rest, style, theme);
    (Line::from(spans), links)
}

fn is_hr(line: &str) -> bool {
    let t = line.trim();
    let mut ch: Option<char> = None;
    let mut count = 0usize;
    for c in t.chars() {
        if c == ' ' {
            continue;
        }
        match ch {
            None if c == '-' || c == '*' || c == '_' => {
                ch = Some(c);
                count = 1;
            }
            Some(x) if x == c => count = count.saturating_add(1),
            _ => return false,
        }
    }
    count >= 3
}

fn list_line_with_links(line: &str, theme: &Theme) -> Option<LineWithLinks> {
    let indent_len = line.len() - line.trim_start().len();
    let indent = " ".repeat(indent_len);
    let t = line.trim_start();

    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(m) {
            let (mark, body) = task_marker(rest);
            let s1 = Span::raw(indent);
            let s2 = Span::styled(format!("{mark} "), crate::ui::meta(theme));
            let prefix_w = s1.content.width() + s2.content.width();
            let (inline_spans, inline_links) = inline_with_links(body, Style::default(), theme);
            let mut spans = vec![s1, s2];
            spans.extend(inline_spans);
            let shifted = inline_links
                .into_iter()
                .map(|(s, e, u)| (s + prefix_w, e + prefix_w, u))
                .collect();
            return Some((Line::from(spans), shifted));
        }
    }

    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        let after = &t[digits.len()..];
        if let Some(body) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
        {
            let s1 = Span::raw(indent);
            let s2 = Span::styled(format!("{digits}. "), crate::ui::meta(theme));
            let prefix_w = s1.content.width() + s2.content.width();
            let (inline_spans, inline_links) = inline_with_links(body, Style::default(), theme);
            let mut spans = vec![s1, s2];
            spans.extend(inline_spans);
            let shifted = inline_links
                .into_iter()
                .map(|(s, e, u)| (s + prefix_w, e + prefix_w, u))
                .collect();
            return Some((Line::from(spans), shifted));
        }
    }
    None
}

fn task_marker(rest: &str) -> (&'static str, &str) {
    if let Some(r) = rest.strip_prefix("[ ] ") {
        return ("☐", r);
    }
    if let Some(r) = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))
    {
        return ("☑", r);
    }
    ("•", rest)
}

// ---------------------------------------------------------------------------
// Fenced code blocks
// ---------------------------------------------------------------------------

/// Parse an opening fence (3+ `` ` `` or `~`) and its optional info string.
/// Backtick fences reject info strings containing `` ` `` (per CommonMark, those are inline code).
pub(crate) fn open_fence(line: &str) -> Option<(FenceOpen, String)> {
    let t = line.trim_start();
    let first = t.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = t.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let rest = t.get(count..).unwrap_or("");
    if first == '`' && rest.contains('`') {
        return None;
    }
    Some((FenceOpen { ch: first, count }, rest.trim().to_string()))
}

/// Whether `line` closes `open`: same fence character, at least as many repetitions, and no info string.
pub(crate) fn is_closing_fence(line: &str, open: FenceOpen) -> bool {
    let t = line.trim_start();
    let count = t.chars().take_while(|&c| c == open.ch).count();
    count >= open.count && t.get(count..).is_some_and(|rest| rest.trim().is_empty())
}

/// One drawn row of a code line.
struct CodeRow {
    line: Line<'static>,
    /// Display width of the code on the row, without padding.
    width: usize,
    /// Bytes of the source line on the row.
    bytes: usize,
}

fn code_line_with_width(line: &str, width: usize, theme: &Theme) -> Vec<CodeRow> {
    let budget = width.saturating_sub(4).max(8);
    let chunks = split_display_width(if line.is_empty() { " " } else { line }, budget);
    chunks
        .into_iter()
        .map(|s| {
            let content_w = UnicodeWidthStr::width(s.as_str());
            let pad = budget.saturating_sub(content_w);
            let bytes = if line.is_empty() { 0 } else { s.len() };
            CodeRow {
                line: Line::from(vec![
                    Span::styled("  ▌ ", Style::default().fg(theme.rule)),
                    Span::styled(
                        format!("{s}{}", " ".repeat(pad)),
                        Style::default().fg(theme.body).bg(theme.surface),
                    ),
                ]),
                width: content_w,
                bytes,
            }
        })
        .collect()
}

/// Split a string into chunks by display width (for code blocks).
fn split_display_width(s: &str, budget: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut w = 0usize;
    for (_, g, cw) in crate::columns::graphemes(s) {
        if w > 0 && w + cw > budget {
            out.push(std::mem::take(&mut cur));
            w = 0;
        }
        cur.push_str(g);
        w += cw;
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Right,
    Center,
}

pub(crate) fn is_table_row(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 2 && t.contains('|')
}

pub(crate) fn is_table_sep(line: &str) -> bool {
    let cells = split_row(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            let c = c.trim_start_matches(':').trim_end_matches(':');
            !c.is_empty() && c.chars().all(|ch| ch == '-')
        })
}

fn split_row(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = if t.starts_with("\\|") {
        t
    } else {
        t.strip_prefix('|').unwrap_or(t)
    };
    let t = if t.ends_with("\\|") {
        t
    } else {
        t.strip_suffix('|').unwrap_or(t)
    };
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut escaped = false;
    for ch in t.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                cur.push(ch);
                escaped = true;
            }
            '`' => {
                in_code = !in_code;
                cur.push(ch);
            }
            '|' if !in_code => {
                cells.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_align(sep: &str, n: usize) -> Vec<Align> {
    let mut v: Vec<Align> = split_row(sep)
        .iter()
        .map(|c| {
            let l = c.starts_with(':');
            let r = c.ends_with(':');
            match (l, r) {
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                _ => Align::Left,
            }
        })
        .collect();
    v.resize(n, Align::Left);
    v
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans
        .iter()
        .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
        .sum()
}

/// Truncate spans by display width (preserving styles), appending `…` on overflow.
fn truncate_spans(spans: Vec<Span<'static>>, max: usize, theme: &Theme) -> Vec<Span<'static>> {
    if spans_width(&spans) <= max {
        return spans;
    }
    if max == 0 {
        return Vec::new();
    }
    let budget = max - 1;
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for span in spans {
        let mut buf = String::new();
        let mut full = false;
        for ch in span.content.chars() {
            let cw = ch.width().unwrap_or(0);
            if used + cw > budget {
                full = true;
                break;
            }
            buf.push(ch);
            used += cw;
        }
        if !buf.is_empty() {
            out.push(Span::styled(buf, span.style));
        }
        if full || used >= budget {
            break;
        }
    }
    out.push(Span::styled(
        "…".to_string(),
        Style::default().fg(theme.rule),
    ));
    out
}

/// The rows of a table. `raw` are the lines of its source, the separator included, which the rows
/// name as theirs.
fn render_table<S: AsRef<str>>(
    rows: &[S],
    sep: &str,
    raw: &[&str],
    width: usize,
    theme: &Theme,
) -> Vec<LineWithLinksAndMeta> {
    let sources: Vec<Arc<SourceLine>> = raw
        .iter()
        .map(|line| Arc::new(SourceLine::new(line, SourceKind::Text)))
        .collect();
    let from = |line: usize, (drawn, links, meta): LineWithLinksAndMeta| {
        let source = sources.get(line).cloned();
        (drawn, links, WrapRowMeta { source, ..meta })
    };
    let header = rows
        .first()
        .map_or_else(Vec::new, |r| split_row(r.as_ref()));
    let n = header.len().max(1);
    let aligns = parse_align(sep, n);
    let body: Vec<Vec<String>> = rows
        .get(1..)
        .unwrap_or(&[])
        .iter()
        .map(|r| split_row(r.as_ref()))
        .collect();
    let header_style = crate::ui::title(theme);

    let mut widths = vec![1usize; n];
    for (c, cell) in header.iter().enumerate().take(n) {
        if let Some(w) = widths.get_mut(c) {
            *w = (*w).max(spans_width(&inline(cell, header_style, theme)));
        }
    }
    for row in &body {
        for (c, cell) in row.iter().enumerate().take(n) {
            if let Some(w) = widths.get_mut(c) {
                *w = (*w).max(spans_width(&inline(cell, Style::default(), theme)));
            }
        }
    }

    // Converge to available width: each column is at least 1, subtracting excess from the widest column.
    let overhead = COLUMN_GAP * n.saturating_sub(1);
    let avail = width.saturating_sub(overhead).max(n);
    let mut total: usize = widths.iter().sum();
    while total > avail {
        let widest = widths
            .iter()
            .enumerate()
            .max_by_key(|(_, w)| **w)
            .map(|(i, _)| i);
        match widest {
            Some(idx) => {
                if let Some(w) = widths.get_mut(idx) {
                    if *w > 1 {
                        *w -= 1;
                        total -= 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            _ => break,
        }
    }

    // Wrap inside cells when content overflows (no truncation); add a separator between data rows when any row wraps.
    let head_lines = table_row(&header, &widths, &aligns, true, theme);
    let body_lines: Vec<Vec<TableLine>> = body
        .iter()
        .map(|row| table_row(row, &widths, &aligns, false, theme))
        .collect();
    let multiline = body_lines.iter().any(|r| r.len() > 1);
    let row = |(line, links, cells): TableLine| {
        let (line, links) = clip_with_links((line, links), width, theme);
        let meta = WrapRowMeta {
            cells,
            ..WrapRowMeta::default()
        };
        (line, links, meta)
    };
    // Only the rule below the header is part of the source.
    let separator = |spacer: bool| {
        (
            clip(table_sep(&widths, theme), width, theme),
            Vec::new(),
            WrapRowMeta {
                spacer,
                ..WrapRowMeta::default()
            },
        )
    };
    let mut out: Vec<LineWithLinksAndMeta> =
        head_lines.into_iter().map(|l| from(0, row(l))).collect();
    out.push(from(1, separator(false)));
    for (i, lines) in body_lines.into_iter().enumerate() {
        if multiline && i > 0 {
            out.push(separator(true));
        }
        let source = i.saturating_add(2);
        out.extend(lines.into_iter().map(|l| from(source, row(l))));
    }
    out
}

/// Hard-truncate a line to `width` display columns (ending with `…` on overflow), preserving span styles.
/// Only used for tables when even the borders do not fit in the available width.
fn clip(line: Line<'static>, width: usize, theme: &Theme) -> Line<'static> {
    if spans_width(&line.spans) <= width {
        line
    } else {
        Line::from(truncate_spans(line.spans, width, theme))
    }
}

fn clip_with_links((line, links): LineWithLinks, width: usize, theme: &Theme) -> LineWithLinks {
    if spans_width(&line.spans) <= width {
        return (line, links);
    }
    let clipped = Line::from(truncate_spans(line.spans, width, theme));
    let max_col = spans_width(&clipped.spans).saturating_sub(1);
    let kept = links
        .into_iter()
        .filter_map(|(s, e, u)| {
            if s >= max_col {
                None
            } else {
                Some((s, e.min(max_col), u))
            }
        })
        .collect();
    (clipped, kept)
}

type TableLine = (Line<'static>, Vec<RawLink>, Vec<TableCell>);

/// One table row: wrap each cell to column width; returns as many lines as the tallest cell.
fn table_row(
    cells: &[String],
    widths: &[usize],
    aligns: &[Align],
    header: bool,
    theme: &Theme,
) -> Vec<TableLine> {
    let style = if header {
        crate::ui::title(theme)
    } else {
        Style::default()
    };
    let mut texts: Vec<Arc<str>> = Vec::with_capacity(widths.len());
    let wrapped: Vec<(Vec<Line<'static>>, Vec<LinkTarget>)> = widths
        .iter()
        .enumerate()
        .map(|(c, w)| {
            let cell = cells.get(c).map(String::as_str).unwrap_or("");
            let (cell_spans, cell_links) = inline_with_links(cell, style, theme);
            let text: String = cell_spans.iter().map(|s| s.content.as_ref()).collect();
            texts.push(text.into());
            wrap_line_with_links(Line::from(cell_spans), &cell_links, 0, *w)
        })
        .collect();
    let height = wrapped
        .iter()
        .map(|(wl, _)| wl.len())
        .max()
        .unwrap_or(1)
        .max(1);
    let mut offsets = vec![0usize; widths.len()];
    (0..height)
        .map(|r| {
            let mut row_cells = Vec::new();
            let mut spans = Vec::new();
            let mut row_links: Vec<RawLink> = Vec::new();
            let mut col_x = 0usize;
            for (c, w) in widths.iter().enumerate() {
                let cell_spans = wrapped
                    .get(c)
                    .and_then(|(wc, _)| wc.get(r))
                    .map(|l| l.spans.clone())
                    .unwrap_or_default();
                let cw = spans_width(&cell_spans);
                let pad = w.saturating_sub(cw);
                let (left, right) = match aligns.get(c).copied().unwrap_or(Align::Left) {
                    Align::Left => (0, pad),
                    Align::Right => (pad, 0),
                    Align::Center => (pad / 2, pad - pad / 2),
                };
                if c > 0 {
                    spans.push(Span::raw(" ".repeat(COLUMN_GAP)));
                    col_x = col_x.saturating_add(COLUMN_GAP);
                }
                if left > 0 {
                    spans.push(Span::raw(" ".repeat(left)));
                    col_x = col_x.saturating_add(left);
                }
                if let Some((_, cell_targets)) = wrapped.get(c) {
                    for t in cell_targets {
                        if t.line == r {
                            row_links.push((
                                col_x.saturating_add(t.col_start),
                                col_x.saturating_add(t.col_end),
                                t.url.clone(),
                            ));
                        }
                    }
                }
                if let (Some(text), Some(offset)) = (texts.get(c), offsets.get_mut(c)) {
                    if cw > 0 {
                        row_cells.push(TableCell {
                            col: col_x,
                            width: cw,
                            offset: *offset,
                            text: Arc::clone(text),
                        });
                        *offset = offset.saturating_add(cw);
                    }
                }
                spans.extend(cell_spans);
                col_x = col_x.saturating_add(cw);
                if right > 0 {
                    spans.push(Span::raw(" ".repeat(right)));
                    col_x = col_x.saturating_add(right);
                }
            }
            (Line::from(spans), row_links, row_cells)
        })
        .collect()
}

fn table_sep(widths: &[usize], theme: &Theme) -> Line<'static> {
    let gaps = COLUMN_GAP * widths.len().saturating_sub(1);
    let s = "─".repeat(widths.iter().sum::<usize>().saturating_add(gaps));
    // Styled as a span: the transcript copies spans and drops the style of the line.
    Line::from(Span::styled(s, Style::default().fg(theme.rule)))
}

// ---------------------------------------------------------------------------
// Inline styles
// ---------------------------------------------------------------------------

/// Find the matching closing run of `tick_count` backticks in `after`, returning its byte offset.
fn find_closing_backticks(after: &str, tick_count: usize) -> Option<usize> {
    let bytes = after.as_bytes();
    let mut j = 0usize;
    while j < bytes.len() {
        if bytes.get(j) == Some(&b'`') {
            let start = j;
            while bytes.get(j) == Some(&b'`') {
                j = j.saturating_add(1);
            }
            if j.saturating_sub(start) == tick_count {
                return Some(start);
            }
        } else {
            j = j.saturating_add(1);
        }
    }
    None
}

/// Find a closing inline delimiter (e.g. `**`, `__`, `~~`, `*`, `_`) while skipping
/// backslash escapes and inline code spans. When `word_boundary` is true (for `_`/`__`),
/// the closing delimiter must not be immediately followed by an alphanumeric character.
fn find_closing_delim(after: &str, delim: &str, word_boundary: bool) -> Option<usize> {
    let mut j = 0usize;
    while j < after.len() {
        let Some(slice) = after.get(j..) else {
            break;
        };
        if slice.starts_with('\\') && slice.len() > 1 {
            if let Some(ch) = slice.get(1..).and_then(|s| s.chars().next()) {
                j = j.saturating_add(1).saturating_add(ch.len_utf8());
                continue;
            }
        }
        if slice.starts_with('`') {
            let ticks = slice.bytes().take_while(|&b| b == b'`').count();
            if let Some(after_ticks) = slice.get(ticks..) {
                if let Some(end) = find_closing_backticks(after_ticks, ticks) {
                    j = j
                        .saturating_add(ticks)
                        .saturating_add(end)
                        .saturating_add(ticks);
                    continue;
                }
            }
        }
        if slice.starts_with(delim) && j > 0 {
            let next_ok = if word_boundary {
                slice
                    .get(delim.len()..)
                    .and_then(|s| s.chars().next())
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_')
            } else {
                true
            };
            if next_ok {
                return Some(j);
            }
        }
        let Some(ch) = slice.chars().next() else {
            break;
        };
        j = j.saturating_add(ch.len_utf8());
    }
    None
}

/// Parse `[label](url)` at the start of `rest`, respecting backticks/escapes in `label`
/// and balanced parentheses in `url`. Returns `(label, url, total_consumed_bytes)`.
fn parse_inline_link(rest: &str) -> Option<(&str, &str, usize)> {
    let after_open = rest.strip_prefix('[')?;
    let mut j = 0usize;
    let mut close_bracket = None;
    while j < after_open.len() {
        let slice = after_open.get(j..)?;
        if slice.starts_with('\\') && slice.len() > 1 {
            if let Some(ch) = slice.get(1..).and_then(|s| s.chars().next()) {
                j = j.saturating_add(1).saturating_add(ch.len_utf8());
                continue;
            }
        }
        if slice.starts_with('`') {
            let ticks = slice.bytes().take_while(|&b| b == b'`').count();
            if let Some(after_ticks) = slice.get(ticks..) {
                if let Some(end) = find_closing_backticks(after_ticks, ticks) {
                    j = j
                        .saturating_add(ticks)
                        .saturating_add(end)
                        .saturating_add(ticks);
                    continue;
                }
            }
        }
        if slice.starts_with("](") {
            close_bracket = Some(j);
            break;
        }
        if slice.starts_with(']') {
            return None;
        }
        let ch = slice.chars().next()?;
        j = j.saturating_add(ch.len_utf8());
    }
    let close = close_bracket?;
    let label = after_open.get(..close)?;
    let url_start = after_open.get(close.saturating_add(2)..)?;
    if let Some(after_lt) = url_start.strip_prefix('<') {
        let mut k = 0usize;
        let mut close_gt = None;
        while k < after_lt.len() {
            let slice = after_lt.get(k..)?;
            if slice.starts_with('\\') && slice.len() > 1 {
                if let Some(ch) = slice.get(1..).and_then(|s| s.chars().next()) {
                    k = k.saturating_add(1).saturating_add(ch.len_utf8());
                    continue;
                }
            }
            let ch = slice.chars().next()?;
            if ch == '>' {
                close_gt = Some(k);
                break;
            }
            if ch == '<' || ch == '\n' {
                return None;
            }
            k = k.saturating_add(ch.len_utf8());
        }
        let gt = close_gt?;
        let rest_after_gt = after_lt.get(gt.saturating_add(1)..)?;
        if !rest_after_gt.starts_with(')') {
            return None;
        }
        let url = after_lt.get(..gt)?;
        // Total bytes: '[' (1) + label (close) + "](<" (3) + url (gt) + ">)" (2)
        let consumed = close.saturating_add(gt).saturating_add(6);
        return Some((label, url, consumed));
    }
    let mut depth = 0usize;
    let mut k = 0usize;
    let mut close_paren = None;
    while k < url_start.len() {
        let slice = url_start.get(k..)?;
        if slice.starts_with('\\') && slice.len() > 1 {
            if let Some(ch) = slice.get(1..).and_then(|s| s.chars().next()) {
                k = k.saturating_add(1).saturating_add(ch.len_utf8());
                continue;
            }
        }
        let ch = slice.chars().next()?;
        match ch {
            '(' => depth = depth.saturating_add(1),
            ')' => {
                if depth == 0 {
                    close_paren = Some(k);
                    break;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        k = k.saturating_add(ch.len_utf8());
    }
    let paren = close_paren?;
    let url = url_start.get(..paren)?;
    // Total bytes: '[' (1) + label (close) + "](" (2) + url (paren) + ')' (1)
    let consumed = close.saturating_add(paren).saturating_add(4);
    Some((label, url, consumed))
}

/// Parse inline Markdown (bold, italic, strikethrough, code, links), returning `(styled_spans, link_column_spans)`.
pub fn inline_with_links(
    text: &str,
    base: Style,
    theme: &Theme,
) -> (Vec<Span<'static>>, Vec<(usize, usize, String)>) {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut links: Vec<(usize, usize, String)> = Vec::new();
    let mut cur_col = 0usize;
    let mut buf = String::new();
    let len = text.len();
    let mut i = 0usize;
    // Once a delimiter fails to find a closer anywhere in the remainder of `text`,
    // avoid O(N^2) rescans on lines with hundreds of unclosed delimiters.
    let mut no_bold_star = false;
    let mut no_bold_under = false;
    let mut no_strike = false;
    let mut no_italic_star = false;
    let mut no_italic_under = false;
    let mut no_link = !text.contains("](");
    let mut no_single_tick = false;

    macro_rules! flush_buf {
        () => {
            if !buf.is_empty() {
                cur_col += buf.width();
                spans.push(Span::styled(std::mem::take(&mut buf), base));
            }
        };
    }

    // Emphasis content may itself hold links or code (`**[a](u)**`), so parse it recursively
    // and shift any link columns by where the emphasis starts.
    macro_rules! push_nested {
        ($content:expr, $modifier:expr) => {{
            let (inner, inner_links) =
                inline_with_links($content, base.add_modifier($modifier), theme);
            links.extend(
                inner_links
                    .into_iter()
                    .map(|(s, e, u)| (s + cur_col, e + cur_col, u)),
            );
            cur_col += spans_width(&inner);
            spans.extend(inner);
        }};
    }

    while i < len {
        let Some(rest) = text.get(i..) else {
            break;
        };
        let prev_is_word = text
            .get(..i)
            .and_then(|s| s.chars().next_back())
            .is_some_and(|c| c.is_alphanumeric() || c == '_');

        if rest.starts_with('\\') && rest.len() > 1 {
            if let Some(ch) = rest.get(1..).and_then(|s| s.chars().next()) {
                buf.push(ch);
                i = i.saturating_add(1).saturating_add(ch.len_utf8());
                continue;
            }
        }

        if !no_bold_star {
            if let Some(after) = rest.strip_prefix("**") {
                if let Some(end) = find_closing_delim(after, "**", false) {
                    if let Some(inner) = after.get(..end) {
                        flush_buf!();
                        push_nested!(inner, Modifier::BOLD);
                        i = i.saturating_add(4).saturating_add(end);
                        continue;
                    }
                } else {
                    no_bold_star = true;
                }
            }
        }

        if !no_bold_under && !prev_is_word {
            if let Some(after) = rest.strip_prefix("__") {
                if let Some(end) = find_closing_delim(after, "__", true) {
                    if let Some(inner) = after.get(..end) {
                        flush_buf!();
                        push_nested!(inner, Modifier::BOLD);
                        i = i.saturating_add(4).saturating_add(end);
                        continue;
                    }
                } else {
                    no_bold_under = true;
                }
            }
        }

        if !no_strike {
            if let Some(after) = rest.strip_prefix("~~") {
                if let Some(end) = find_closing_delim(after, "~~", false) {
                    if let Some(inner) = after.get(..end) {
                        flush_buf!();
                        push_nested!(inner, Modifier::CROSSED_OUT);
                        i = i.saturating_add(4).saturating_add(end);
                        continue;
                    }
                } else {
                    no_strike = true;
                }
            }
        }

        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|&b| b == b'`').count();
            if !(ticks == 1 && no_single_tick) {
                if let Some(after) = rest.get(ticks..) {
                    if let Some(end) = find_closing_backticks(after, ticks) {
                        if let Some(raw_content) = after.get(..end) {
                            flush_buf!();
                            // Per CommonMark, strip a single leading and trailing space if both exist and content isn't all spaces.
                            let content = if raw_content.len() >= 2
                                && raw_content.starts_with(' ')
                                && raw_content.ends_with(' ')
                                && raw_content.bytes().any(|b| b != b' ')
                            {
                                raw_content
                                    .get(1..raw_content.len().saturating_sub(1))
                                    .unwrap_or(raw_content)
                            } else {
                                raw_content
                            };
                            cur_col = cur_col.saturating_add(content.width());
                            spans.push(Span::styled(
                                content.to_string(),
                                Style::default().fg(theme.body).bg(theme.surface),
                            ));
                            i = i
                                .saturating_add(ticks)
                                .saturating_add(end)
                                .saturating_add(ticks);
                            continue;
                        }
                    } else if ticks == 1 {
                        no_single_tick = true;
                    }
                }
            }
            // Emit the entire unclosed backtick run at once instead of retrying every sub-run.
            if let Some(run) = rest.get(..ticks) {
                buf.push_str(run);
                i = i.saturating_add(ticks);
                continue;
            }
        }

        if !no_link && rest.starts_with('[') {
            if let Some((label, url, consumed)) = parse_inline_link(rest) {
                flush_buf!();
                let link_style = base.fg(theme.info).add_modifier(Modifier::UNDERLINED);
                let col_start = cur_col;
                if label.is_empty() {
                    let w = url.width();
                    cur_col = cur_col.saturating_add(w);
                    spans.push(Span::styled(url.to_string(), link_style));
                } else {
                    let inner = inline(label, link_style, theme);
                    let w = spans_width(&inner);
                    cur_col = cur_col.saturating_add(w);
                    spans.extend(inner);
                }
                links.push((col_start, cur_col, url.to_string()));
                i = i.saturating_add(consumed);
                continue;
            } else if !rest.contains("](") {
                no_link = true;
            }
        }

        if !no_italic_star {
            if let Some(after) = rest.strip_prefix('*') {
                if let Some(end) = find_closing_delim(after, "*", false) {
                    if let Some(inner) = after.get(..end) {
                        flush_buf!();
                        push_nested!(inner, Modifier::ITALIC);
                        i = i.saturating_add(2).saturating_add(end);
                        continue;
                    }
                } else {
                    no_italic_star = true;
                }
            }
        }

        if !no_italic_under && !prev_is_word {
            if let Some(after) = rest.strip_prefix('_') {
                if let Some(end) = find_closing_delim(after, "_", true) {
                    if let Some(inner) = after.get(..end) {
                        flush_buf!();
                        push_nested!(inner, Modifier::ITALIC);
                        i = i.saturating_add(2).saturating_add(end);
                        continue;
                    }
                } else {
                    no_italic_under = true;
                }
            }
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        buf.push(ch);
        i = i.saturating_add(ch.len_utf8());
    }

    if !buf.is_empty() {
        spans.push(Span::styled(buf, base));
    }
    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    (spans, links)
}

/// Parse inline Markdown (bold, italic, strikethrough, code, links).
pub fn inline(text: &str, base: Style, theme: &Theme) -> Vec<Span<'static>> {
    inline_with_links(text, base, theme).0
}

// ---------------------------------------------------------------------------
// Line wrapping (hard-wrap rendered lines by display width)
// ---------------------------------------------------------------------------

/// Characters that may not start a row, and those that may not end one.
const NO_ROW_START: &str = "，。、：；！？）」』》〉】…,.:;!?)]}";
const NO_ROW_END: &str = "（「『《〈【([{";

/// Whether a row may end between two neighbouring graphemes given as `(text, columns)`: after a
/// space, and next to a CJK character unless that would strand its punctuation.
fn can_break((prev, prev_w): (&str, usize), (next, next_w): (&str, usize)) -> bool {
    if next.trim().is_empty() {
        return false;
    }
    if prev.trim().is_empty() {
        return true;
    }
    (prev_w == 2 || next_w == 2) && !NO_ROW_START.contains(next) && !NO_ROW_END.contains(prev)
}

/// Indices of the graphemes that start a new row when `spans` wrap at `first` columns for the first
/// row and `rest` for the others. Words stay
/// whole, except where that would leave a row less than half full (long paths and URLs).
fn row_starts(spans: &[Span<'_>], first: usize, rest: usize) -> Vec<usize> {
    let mut starts = Vec::new();
    // Columns before the current grapheme, before its row, and at the last place to break.
    let (mut col, mut row_col) = (0usize, 0usize);
    let mut candidate: Option<(usize, usize)> = None;
    let mut prev: Option<(&str, usize)> = None;
    let graphemes = spans
        .iter()
        .flat_map(|s| crate::columns::graphemes(&s.content));
    for (idx, (_, g, w)) in graphemes.enumerate() {
        if prev.is_some_and(|p| can_break(p, (g, w))) {
            candidate = Some((idx, col));
        }
        let width = if starts.is_empty() { first } else { rest };
        if col > row_col && col.saturating_sub(row_col).saturating_add(w) > width {
            let (start, start_col) = candidate
                .filter(|(_, c)| c.saturating_sub(row_col).saturating_mul(2) >= width)
                .unwrap_or((idx, col));
            starts.push(start);
            row_col = start_col;
            candidate = None;
        }
        col = col.saturating_add(w);
        prev = Some((g, w));
    }
    starts
}

/// Wrap a single styled line by display width, preserving styles and mapping link column positions.
pub fn wrap_line_with_links(
    line: Line<'static>,
    line_links: &[(usize, usize, String)],
    start_line_idx: usize,
    width: usize,
) -> (Vec<Line<'static>>, Vec<LinkTarget>) {
    wrap_line_first_narrower(line, line_links, start_line_idx, width, width)
}

/// [`wrap_line_with_links`] with `first` columns for the first row and `width` for the rest.
fn wrap_line_first_narrower(
    line: Line<'static>,
    line_links: &[(usize, usize, String)],
    start_line_idx: usize,
    first: usize,
    width: usize,
) -> (Vec<Line<'static>>, Vec<LinkTarget>) {
    if width == 0 {
        let targets = line_links
            .iter()
            .map(|(s, e, u)| LinkTarget {
                line: start_line_idx,
                col_start: *s,
                col_end: *e,
                url: u.clone(),
            })
            .collect();
        return (vec![line], targets);
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut targets: Vec<LinkTarget> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;
    let mut orig_col = 0usize;

    let mut active_link: Option<(usize, usize)> = None;
    let mut starts = row_starts(&line.spans, first, width).into_iter().peekable();
    let mut index = 0usize;

    for span in line.spans {
        let style = span.style;
        let mut buf = String::new();
        for (_, g, cw) in crate::columns::graphemes(&span.content) {
            let matching_link_idx = line_links
                .iter()
                .position(|(s, e, _)| orig_col >= *s && orig_col < *e);

            if let Some(l_idx) = matching_link_idx {
                match active_link {
                    Some((prev_idx, w_start)) if prev_idx != l_idx => {
                        targets.push(LinkTarget {
                            line: start_line_idx + out.len(),
                            col_start: w_start,
                            col_end: cur_w,
                            url: line_links
                                .get(prev_idx)
                                .map_or_else(String::new, |l| l.2.clone()),
                        });
                        active_link = Some((l_idx, cur_w));
                    }
                    None => {
                        active_link = Some((l_idx, cur_w));
                    }
                    Some(_) => {}
                }
            } else if let Some((l_idx, w_start)) = active_link.take() {
                targets.push(LinkTarget {
                    line: start_line_idx + out.len(),
                    col_start: w_start,
                    col_end: cur_w,
                    url: line_links
                        .get(l_idx)
                        .map_or_else(String::new, |l| l.2.clone()),
                });
            }

            let starts_row = starts.next_if_eq(&index).is_some();
            index = index.saturating_add(1);
            if starts_row {
                if let Some((l_idx, w_start)) = active_link.take() {
                    targets.push(LinkTarget {
                        line: start_line_idx + out.len(),
                        col_start: w_start,
                        col_end: cur_w,
                        url: line_links
                            .get(l_idx)
                            .map_or_else(String::new, |l| l.2.clone()),
                    });
                    active_link = Some((l_idx, 0));
                }
                if !buf.is_empty() {
                    cur.push(Span::styled(std::mem::take(&mut buf), style));
                }
                out.push(Line::from(std::mem::take(&mut cur)));
                cur_w = 0;
            }
            buf.push_str(g);
            cur_w += cw;
            orig_col += cw;
        }
        if !buf.is_empty() {
            cur.push(Span::styled(buf, style));
        }
    }
    if let Some((l_idx, w_start)) = active_link.take() {
        targets.push(LinkTarget {
            line: start_line_idx + out.len(),
            col_start: w_start,
            col_end: cur_w,
            url: line_links
                .get(l_idx)
                .map_or_else(String::new, |l| l.2.clone()),
        });
    }
    out.push(Line::from(cur));
    (out, targets)
}

/// The bar in front of every row of a prompt. A box-drawing line fills the whole cell, so it
/// lines up with text of any font, and the bars of adjacent rows join.
const BAR: &str = "┃ ";
pub(crate) const BAR_WIDTH: usize = 2;

/// Wrap a line to `width` columns including a bar in front of every row.
pub(crate) fn wrap_behind_bar(
    line: Line<'static>,
    links: &[(usize, usize, String)],
    start_line_idx: usize,
    width: usize,
    bar: Style,
) -> (Vec<Line<'static>>, Vec<LinkTarget>) {
    wrap_behind_bar_reserving(line, links, start_line_idx, width, 0, bar)
}

/// [`wrap_behind_bar`] whose first row is `reserve` columns narrower.
fn wrap_behind_bar_reserving(
    line: Line<'static>,
    links: &[(usize, usize, String)],
    start_line_idx: usize,
    width: usize,
    reserve: usize,
    bar: Style,
) -> (Vec<Line<'static>>, Vec<LinkTarget>) {
    let room = width.saturating_sub(BAR_WIDTH).max(1);
    let first = room.saturating_sub(reserve).max(1);
    let (mut lines, mut targets) =
        wrap_line_first_narrower(line, links, start_line_idx, first, room);
    for line in &mut lines {
        line.spans.insert(0, Span::styled(BAR, bar));
    }
    for target in &mut targets {
        target.col_start = target.col_start.saturating_add(BAR_WIDTH);
        target.col_end = target.col_end.saturating_add(BAR_WIDTH);
    }
    (lines, targets)
}

/// Wrap a single styled line by display width, preserving styles.
pub fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_line_with_links(line, &[], 0, width).0
}

/// Wrap all rendered lines with metadata, collecting links and per-row wrap metadata. Rows laid
/// out for the whole pane wrap at `width`, all others at `prose` columns.
pub fn wrap_lines_with_meta_and_links(
    lines_with_meta: Vec<LineWithLinksAndMeta>,
    width: usize,
    base_line_idx: usize,
) -> (Vec<Line<'static>>, Vec<LinkTarget>, Vec<WrapRowMeta>) {
    let mut out_lines = Vec::new();
    let mut out_targets = Vec::new();
    let mut out_meta = Vec::new();
    for (line, links, initial_meta) in lines_with_meta {
        let first_idx = base_line_idx.saturating_add(out_lines.len());
        let mut initial_meta = initial_meta;
        let (wl, wt) = match initial_meta.bar {
            Some(color) => {
                initial_meta.content_col_start = BAR_WIDTH;
                let bar = Style::default().fg(color);
                let reserve = initial_meta.time_slot.map_or(0, |s| s.reserve);
                wrap_behind_bar_reserving(line, &links, first_idx, width, reserve, bar)
            }
            None => wrap_line_with_links(line, &links, first_idx, width),
        };
        // Apart from the bar the wrapper adds no indent: continuation rows are content.
        let continuation = WrapRowMeta {
            soft_wrap: true,
            bar: initial_meta.bar,
            content_col_start: initial_meta.bar.map_or(0, |_| BAR_WIDTH),
            source: initial_meta.source.clone(),
            ..WrapRowMeta::default()
        };
        let extra = wl.len().saturating_sub(1);
        out_meta.push(initial_meta);
        out_meta.extend(std::iter::repeat_n(continuation, extra));
        out_lines.extend(wl);
        out_targets.extend(wt);
    }
    (out_lines, out_targets, out_meta)
}

/// Wrap a single styled line and return per-row wrap metadata.
pub fn wrap_line_with_meta(
    line: Line<'static>,
    width: usize,
) -> (Vec<Line<'static>>, Vec<WrapRowMeta>) {
    let wrapped = wrap_line(line, width);
    let meta = (0..wrapped.len())
        .map(|idx| WrapRowMeta {
            soft_wrap: idx > 0,
            ..WrapRowMeta::default()
        })
        .collect();
    (wrapped, meta)
}

/// Wrap all rendered lines and return per-row wrap metadata.
pub fn wrap_lines_with_meta(
    lines: Vec<Line<'static>>,
    width: usize,
) -> (Vec<Line<'static>>, Vec<WrapRowMeta>) {
    let mut out = Vec::with_capacity(lines.len());
    let mut out_meta = Vec::with_capacity(lines.len());
    for l in lines {
        let (wl, wm) = wrap_line_with_meta(l, width);
        out.extend(wl);
        out_meta.extend(wm);
    }
    (out, out_meta)
}

/// Wrap all rendered lines.
pub fn wrap_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::with_capacity(lines.len());
    for l in lines {
        out.extend(wrap_line(l, width));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlighting::{paint, parsed_on_this_thread, request, wait_idle, Slot, Wants};

    fn plain(text: &str) -> Vec<String> {
        text.lines().map(|l| l.to_string()).collect()
    }

    fn contents(line: &Line<'_>) -> Vec<String> {
        line.spans.iter().map(|s| s.content.to_string()).collect()
    }

    #[test]
    fn inline_link_inside_bold_is_parsed_with_shifted_columns() {
        let (spans, links) = inline_with_links(
            "x **[SC2P-1](https://j/1)** y",
            Style::default(),
            &Theme::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "x SC2P-1 y");
        assert_eq!(links, vec![(2, 8, "https://j/1".to_string())]);
        let label = spans.iter().find(|s| s.content == "SC2P-1").expect("label");
        assert!(label.style.add_modifier.contains(Modifier::BOLD));
        assert!(label.style.add_modifier.contains(Modifier::UNDERLINED));
    }

    #[test]
    fn inline_code_inside_bold_is_parsed() {
        let (spans, _) = inline_with_links("**a `b` c**", Style::default(), &Theme::default());
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "a b c");
        assert!(spans
            .iter()
            .any(|s| s.content == "b" && s.style.bg == Some(Theme::default().surface)));
    }

    #[test]
    fn inline_bold_italic_code_link() {
        let (spans, links) = inline_with_links(
            "a **b** *c* `d` [e](http://x)",
            Style::default(),
            &Theme::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "a b c d e");

        let bold = spans.iter().find(|s| s.content == "b").expect("bold span");
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        let italic = spans
            .iter()
            .find(|s| s.content == "c")
            .expect("italic span");
        assert!(italic.style.add_modifier.contains(Modifier::ITALIC));
        let code = spans.iter().find(|s| s.content == "d").expect("code span");
        assert_eq!(code.style.bg, Some(Theme::default().surface));
        let link = spans.iter().find(|s| s.content == "e").expect("link span");
        assert_eq!(link.style.fg, Some(Theme::default().info));
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].2, "http://x");
    }

    #[test]
    fn fence_toggles_and_colors_code() {
        let mut r = Renderer::new();
        let src = plain("before\n```rust\nlet x = 1;\n```\nafter");
        let out = r.render(&src, 80);
        // before / language header / code / after: the fences themselves draw nothing.
        assert_eq!(out.len(), 4);
        assert!(contents(&out[0]).join("").contains("before"));
        assert_eq!(contents(&out[1]).join("").trim(), "▌ rust");
        let all: String = out.iter().map(|l| contents(l).join("")).collect();
        assert!(!all.contains("```"), "{all}");
        assert!(contents(&out[2]).join("").contains("let x = 1;"));
        assert_eq!(
            out[2].spans.last().unwrap().style.bg,
            Some(Theme::default().surface)
        );
        assert!(contents(&out[3]).join("").contains("after"));
    }

    /// Draw the rows as the transcript does, after the highlighter caught up.
    fn painted(lines: &[Line<'static>], meta: &[WrapRowMeta], theme: &Theme) -> Vec<Line<'static>> {
        let mut wants = Wants::default();
        for code in meta.iter().filter_map(|m| m.code.as_ref()) {
            wants.add(&code.source, code.line, code.line);
        }
        request(Slot::Transcript, wants);
        wait_idle();
        lines
            .iter()
            .zip(meta)
            .map(|(line, meta)| match &meta.code {
                Some(code) => paint(line.clone(), code, theme),
                None => line.clone(),
            })
            .collect()
    }

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(|l| contents(l).join("")).collect()
    }

    #[test]
    fn colouring_wrapped_rows_changes_no_text_and_rendering_parses_nothing() {
        let src = plain("```rust\nlet 名前 = \"a long string that wraps around\"; // c\n```");
        let theme = Theme::default();
        let (lines, _, meta) = Renderer::with_theme(&theme).render_and_wrap_with_meta(&src, 24, 0);
        assert!(lines.len() > 3, "wrapped");
        assert_eq!(parsed_on_this_thread(), 0);
        // Plain until parsed: two spans per row.
        assert!(lines[1..].iter().all(|l| l.spans.len() == 2));
        let coloured = painted(&lines, &meta, &theme);
        assert_eq!(parsed_on_this_thread(), 0);
        assert_eq!(text(&coloured), text(&lines));
        let styled: Vec<&Span<'_>> = coloured.iter().flat_map(|l| &l.spans).collect();
        assert!(styled
            .iter()
            .any(|s| s.content == "let" && s.style.fg == Some(theme.accent)));
        assert!(styled
            .iter()
            .filter(|s| s.content.contains("wraps") || s.content.contains("long"))
            .all(|s| s.style.fg == Some(theme.success) && s.style.bg == Some(theme.surface)));
    }

    #[test]
    fn unknown_tags_keep_their_look() {
        let theme = Theme::default();
        let src = plain("```text\nlet a = 1;\n```");
        let (lines, _, meta) = Renderer::with_theme(&theme).render_and_wrap_with_meta(&src, 40, 0);
        assert_eq!(painted(&lines, &meta, &theme), lines);
    }

    #[test]
    fn command_output_fences_keep_tabs_for_the_grammar() {
        let mark = ertangle_core::COMMAND_OUTPUT_MARK;
        let theme = Theme::default();
        let src = [
            format!("{mark}```make"),
            format!("{mark}all:"),
            format!("{mark}\techo hi"),
        ];
        let (lines, _, meta) = Renderer::with_theme(&theme).render_and_wrap_with_meta(&src, 60, 0);
        let coloured = painted(&lines, &meta, &theme);
        assert_eq!(text(&coloured), text(&lines));
        // The spans cover the row as drawn.
        let row = coloured.last().expect("row");
        let code = meta.last().and_then(|m| m.code.as_ref()).expect("code row");
        let spans = code.source.lookup(code.line).expect("parsed");
        let drawn = contents(row)[2..].join("");
        assert_eq!(spans.last().map(|s| s.end), Some(drawn.trim_end().len()));
    }

    #[test]
    fn command_output_with_tabs_reads_as_before() {
        let mark = ertangle_core::COMMAND_OUTPUT_MARK;
        let out = Renderer::new().render(&[format!("{mark}x\ty")], 40);
        // The tab counts from the start of the line, mark included.
        assert_eq!(text(&out), [format!("{mark}x y")]);
        let fenced = [
            format!("{mark}```rust"),
            format!("{mark}x\ty"),
            format!("{mark}```"),
        ];
        let theme = Theme::default();
        let (lines, _, meta) = Renderer::new().render_and_wrap_with_meta(&fenced, 40, 0);
        let coloured = painted(&lines, &meta, &theme);
        assert_eq!(text(&coloured), text(&lines));
        assert!(text(&lines)[1].contains("x y"), "{:?}", text(&lines));
        let code = meta[1].code.as_ref().expect("code row");
        let spans = code.source.lookup(code.line).expect("parsed");
        assert_eq!(spans.last().map(|s| s.end), Some("x y".len()));
    }

    #[test]
    fn a_fence_renders_the_same_streamed_or_at_once() {
        let whole = plain("```rust\n/* a\nb */ let x = \"y\";\n```\nafter");
        let theme = Theme::default();
        let mut r = Renderer::new();
        let mut draw = |src: &[String]| {
            let (lines, _, meta) = r.render_and_wrap_with_meta(src, 80, 0);
            painted(&lines, &meta, &theme)
        };
        for upto in 1..whole.len() {
            draw(&whole[..upto]);
        }
        let streamed = draw(&whole);
        let (lines, _, meta) = Renderer::new().render_and_wrap_with_meta(&whole, 80, 0);
        assert_eq!(streamed, painted(&lines, &meta, &theme));
        assert!(
            streamed[2]
                .spans
                .iter()
                .any(|s| s.content.contains("b */")
                    && s.style.add_modifier.contains(Modifier::ITALIC))
        );
    }

    #[test]
    fn fence_without_a_language_has_no_header_row() {
        let mut r = Renderer::new();
        let out = r.render(
            &plain(
                "```
let x = 1;
```
after",
            ),
            80,
        );
        assert_eq!(out.len(), 2, "code / after: {out:?}");
        assert!(contents(&out[0]).join("").contains("let x = 1;"));
        assert_eq!(contents(&out[1]).join(""), "after");
        assert!(r.fence.is_none());
    }

    #[test]
    fn heading_and_list_and_quote() {
        let mut r = Renderer::new();
        let src = plain("# Title\n- one\n1. two\n> quote");
        let out = r.render(&src, 80);
        assert_eq!(contents(&out[0]).join(""), "Title");
        assert!(out[0]
            .spans
            .last()
            .unwrap()
            .style
            .add_modifier
            .contains(Modifier::BOLD));
        assert_eq!(contents(&out[1]).join(""), "• one");
        assert_eq!(contents(&out[2]).join(""), "1. two");
        assert_eq!(contents(&out[3]).join(""), "▏ quote");
    }

    #[test]
    fn table_aligns_columns() {
        let mut r = Renderer::new();
        let src = plain("| a | b |\n|---|--:|\n| 1 | 2 |");
        let out = r.render(&src, 80);
        assert_eq!(out.len(), 3);
        // header + rule + 1 row, without a frame
        assert!(contents(&out[0]).join("").starts_with("a"));
        assert!(contents(&out[1]).join("").starts_with("─"));
        assert_eq!(out[1].spans[0].style.fg, Some(Theme::default().rule));
        // right-aligned column pads on the left
        let row = contents(&out[2]).join("");
        assert!(row.trim_end().ends_with("2"));
    }

    #[test]
    fn table_alignment_left_center_right() {
        let mut r = Renderer::new();
        let src = plain("| left | mid | right |\n|:-----|:---:|------:|\n| x | y | z |");
        let out = r.render(&src, 80);
        assert_eq!(out.len(), 3);

        // Column widths are determined by the widest cell: left=4, mid=3, right=5.
        assert_eq!(contents(&out[1]).join(""), "──────────────────");
        // Padding differs for left, center, and right alignment.
        assert_eq!(contents(&out[2]).join(""), "x       y        z");
    }

    #[test]
    fn table_header_is_bold() {
        let mut r = Renderer::new();
        let src = plain("| h |\n|---|\n| b |");
        let out = r.render(&src, 80);
        let header = out[0]
            .spans
            .iter()
            .find(|s| s.content == "h")
            .expect("header cell");
        assert!(header.style.add_modifier.contains(Modifier::BOLD));
        let body = out[2]
            .spans
            .iter()
            .find(|s| s.content == "b")
            .expect("body cell");
        assert!(!body.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn table_shrinks_to_width() {
        let mut r = Renderer::new();
        let src = plain("| aaaaaaaaaa | bbbbbbbbbb |\n|---|---|\n| 1 | 2 |");
        // Even at very narrow widths, every line must stay within the available width.
        let out = r.render(&src, 12);
        for line in &out {
            let w = UnicodeWidthStr::width(contents(line).join("").as_str());
            assert!(
                w <= 12,
                "line too wide ({w}): {:?}",
                contents(line).join("")
            );
        }
    }

    #[test]
    fn peer_prompt_is_styled_apart_from_user_prompt() {
        let mut r = Renderer::new();
        let out = r.render(&plain("» [coord/a] do it\n❯ mine"), 80);
        let fg = |l: &Line<'_>, text: &str| {
            l.spans
                .iter()
                .find(|s| s.content.contains(text))
                .and_then(|s| s.style.fg)
        };
        assert_eq!(contents(&out[0]).join(""), "[coord/a] do it");
        // Only the name and the bar are coloured; the text keeps the body colour.
        assert_eq!(fg(&out[0], "[coord/a]"), Some(Theme::default().warn));
        assert_eq!(fg(&out[0], "do it"), None);
        assert_eq!(fg(&out[1], "mine"), None);
    }

    #[test]
    fn every_row_of_a_prompt_has_the_bar_and_the_rest_has_none() {
        let theme = Theme::default();
        let (lines, links, meta) = Renderer::new().render_and_wrap_with_meta(
            &plain("❯ 第一行很長會換行 [x](http://x)\n  \n  more\nreply\n» [api] done\n⌘ /compact"),
            14,
            5,
        );
        let rows: Vec<String> = lines.iter().map(|l| contents(l).join("")).collect();
        let reply = rows.iter().position(|r| r == "reply").expect("reply");
        assert!(reply > 3, "the first line wraps: {rows:?}");
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.starts_with(BAR), i != reply, "{rows:?}");
            assert!(row.width() <= 14, "{row}");
            let start = if i == reply { 0 } else { BAR_WIDTH };
            assert_eq!(meta[i].content_col_start, start);
        }
        assert_eq!(rows[reply - 2].trim_end(), "┃", "a blank line keeps it");
        assert!(meta[1].soft_wrap);
        assert_eq!(rows[reply + 1], "┃ [api] done");
        assert_eq!(rows[reply + 2], "┃ /compact");
        let bar = |i: usize| lines[i].spans[0].style.fg;
        assert_eq!(bar(0), Some(theme.user_prompt_color()));
        assert_eq!(bar(1), Some(theme.user_prompt_color()));
        assert_eq!(bar(reply + 1), Some(theme.peer_prompt_color()));
        assert_eq!(bar(reply + 2), Some(theme.accent));

        // The link still covers its text behind the bar.
        let link = &links[0];
        let row = &rows[link.line - 5];
        let text = crate::mouse::slice_display(row, link.col_start, link.col_end);
        assert_eq!(text, "x");
    }

    #[test]
    fn multiline_user_prompt_keeps_prompt_style_and_ignores_block_markdown() {
        let bold = |l: &Line<'_>, text: &str| {
            l.spans
                .iter()
                .find(|s| s.content.contains(text))
                .is_some_and(|s| s.style.add_modifier.contains(Modifier::BOLD))
        };
        let mut r = Renderer::new();
        let out = r.render(
            &plain("❯ first line\n  # not heading\n  - not bullet\n  ```\n  \n  after blank\nassistant reply"),
            80,
        );
        assert!(bold(&out[0], "first line"));
        assert!(bold(&out[1], "# not heading"));
        assert!(bold(&out[2], "- not bullet"));
        assert!(r.fence.is_none());
        assert!(bold(&out[5], "after blank"));
        assert!(!bold(&out[6], "assistant reply"));
    }

    #[test]
    fn table_wraps_long_cells_instead_of_truncating() {
        let mut r = Renderer::new();
        let long = "這是一段很長的說明文字，在窄的終端機裡應該換行而不是被截成省略號";
        let src = plain(&format!(
            "| 票 | 說明 |\n|---|---|\n| T1 | {long} |\n| T2 | 短 |"
        ));
        let out = r.render(&src, 30);
        let all: String = out.iter().map(|l| contents(l).join("")).collect();
        assert!(!all.contains('…'), "content truncated: {all}");
        // After stripping rules and spaces, every character of the long content is preserved.
        let body: String = all.chars().filter(|c| !"─ ".contains(*c)).collect();
        assert!(body.contains(long), "content lost: {body}");
        for line in &out {
            assert!(line_width(line) <= 30, "{:?}", contents(line).join(""));
        }
        // Separator between wrapped rows: header, header sep, T1 wrapped, sep, T2.
        let seps = out
            .iter()
            .filter(|l| contents(l).join("").starts_with('─'))
            .count();
        assert_eq!(seps, 2);
    }

    fn line_width(line: &Line<'_>) -> usize {
        UnicodeWidthStr::width(contents(line).join("").as_str())
    }

    #[test]
    fn table_cjk_uses_display_width() {
        let mut r = Renderer::new();
        let src = plain("| 名稱 | 值 |\n|---|---|\n| 測試 | 1 |");
        let out = r.render(&src, 80);
        assert_eq!(out.len(), 3);
        assert_eq!(contents(&out[1]).join(""), "─────────");
        assert_eq!(contents(&out[0]).join(""), "名稱   值");
        assert_eq!(contents(&out[2]).join(""), "測試   1 ");
        for line in &out {
            assert!(line_width(line) <= 80);
        }
    }

    #[test]
    fn table_cell_inline_markup_is_rendered() {
        let mut r = Renderer::new();
        let src = plain("| **b** | `c` |\n|---|---|\n| [x](http://e) | y |");
        let out = r.render(&src, 80);
        let all: String = out.iter().map(|l| contents(l).join("")).collect();
        assert!(!all.contains("**"), "bold markup leaked: {all}");
        assert!(!all.contains('`'), "code markup leaked: {all}");
        assert!(all.contains('b'));
        assert!(all.contains('c'));
        assert!(all.contains('x'));
    }

    #[test]
    fn table_pipe_inside_code_cell() {
        let mut r = Renderer::new();
        let src = plain("| a | b |\n|---|---|\n| `x|y` | z |");
        let out = r.render(&src, 80);
        let row = contents(&out[2]).join("");
        assert!(row.contains("x|y"), "code cell split wrongly: {row}");
        assert!(row.contains('z'));
    }

    #[test]
    fn wrap_keeps_words_whole_and_loses_nothing() {
        let rows = |src: &str, width: usize| -> Vec<String> {
            wrap_line(Line::raw(src.to_string()), width)
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        assert_eq!(rows("one two three", 9), ["one two ", "three"]);
        // The space does not fit either: the row ends one word earlier.
        assert_eq!(rows("aaa bbb ccc", 7), ["aaa ", "bbb ccc"]);
        // CJK breaks anywhere, but punctuation does not start a row and brackets do not end one.
        assert_eq!(rows("你好世界，再見", 8), ["你好世", "界，再見"]);
        assert_eq!(rows("你好世「再見」", 8), ["你好世", "「再見」"]);
        // A word longer than half a row fills the row instead of leaving it almost empty.
        assert_eq!(rows("• /a/long/path", 8), ["• /a/lon", "g/path"]);
        for width in 1..20 {
            let src = "• see 中文，與 (words) https://example.com/x 結束。";
            assert_eq!(rows(src, width).concat(), src, "{width}");
            assert!(rows(src, width).iter().all(|r| r.width() <= width.max(2)));
        }
    }

    #[test]
    fn wrap_uses_display_width_for_cjk() {
        let out = wrap_line(Line::raw("你好世界"), 4);
        assert_eq!(out.len(), 2);
        assert_eq!(contents(&out[0]).join(""), "你好");
        assert_eq!(contents(&out[1]).join(""), "世界");
        for line in &out {
            assert_eq!(line_width(line), 4);
        }
    }

    #[test]
    fn table_ignored_inside_code_fence() {
        let mut r = Renderer::new();
        let src = plain("```\n| a | b |\n|---|---|\n```");
        let out = r.render(&src, 80);
        assert_eq!(out.len(), 2, "2 code lines; the fences draw nothing");
        let all: String = out.iter().map(|l| contents(l).join("")).collect();
        assert!(!all.contains('┼'), "table should not be parsed in a fence");
    }

    #[test]
    fn link_shows_clean_label_and_tracks_target() {
        let (spans, links) = inline_with_links(
            "see [docs](https://example.com/x) now",
            Style::default(),
            &Theme::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "see docs now");
        let link = spans
            .iter()
            .find(|s| s.content == "docs")
            .expect("link span");
        assert_eq!(link.style.fg, Some(Theme::default().info));
        assert!(link.style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].2, "https://example.com/x");
    }

    #[test]
    fn strike_and_escapes() {
        let spans = inline(
            "~~gone~~ and \\*literal\\*",
            Style::default(),
            &Theme::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "gone and *literal*");
        let gone = spans
            .iter()
            .find(|s| s.content == "gone")
            .expect("strike span");
        assert!(gone.style.add_modifier.contains(Modifier::CROSSED_OUT));
    }

    #[test]
    fn semantic_prefixes() {
        let mut r = Renderer::new();
        let src = plain("⋯ thinking\n💭 legacy thought\n▸ Bash ls\n💬 review x");
        let out = r.render(&src, 80);
        assert_eq!(out[0].spans[0].content, "· ");
        assert_eq!(out[0].spans[0].style.fg, Some(Theme::default().muted));
        assert_eq!(out[1].spans[0].content, "· ");
        assert_eq!(out[1].spans[0].style.fg, Some(Theme::default().muted));
        assert_eq!(out[2].spans[1].style.fg, Some(Theme::default().muted));
        assert_eq!(
            out[3].spans[0].style.fg,
            Some(Theme::default().accent_secondary)
        );
    }

    #[test]
    fn wrap_preserves_style_and_width() {
        let spans = vec![Span::styled(
            "abcdef",
            Style::default().fg(Theme::default().info),
        )];
        let out = wrap_line(Line::from(spans), 4);
        assert_eq!(out.len(), 2);
        assert_eq!(contents(&out[0]).join(""), "abcd");
        assert_eq!(contents(&out[1]).join(""), "ef");
        assert_eq!(out[1].spans[0].style.fg, Some(Theme::default().info));
    }

    #[test]
    fn snake_case_identifiers_are_not_mangled_by_underscores() {
        let spans = inline(
            "call foo_bar_baz and mcp__ertangle__send plus _italic_ and __bold__",
            Style::default(),
            &Theme::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(
            text,
            "call foo_bar_baz and mcp__ertangle__send plus italic and bold"
        );
        assert!(spans
            .iter()
            .any(|s| s.content == "italic" && s.style.add_modifier.contains(Modifier::ITALIC)));
        assert!(spans
            .iter()
            .any(|s| s.content == "bold" && s.style.add_modifier.contains(Modifier::BOLD)));
    }

    #[test]
    fn nested_and_mismatched_fences_close_properly() {
        let mut r = Renderer::new();
        let src = plain("````markdown\n```rust\nlet x = 1;\n```\n~~~\n````\nafter");
        let out = r.render(&src, 80);
        // header (markdown) + 4 code lines + after = 6 lines; the closing fence draws nothing.
        assert_eq!(out.len(), 6, "lines: {out:?}");
        assert_eq!(
            out[1].spans.last().unwrap().style.bg,
            Some(Theme::default().surface)
        );
        assert_eq!(
            out[4].spans.last().unwrap().style.bg,
            Some(Theme::default().surface)
        );
        assert_eq!(contents(&out[5]).join(""), "after");
    }

    #[test]
    fn inline_multi_backticks_bold_with_code_and_balanced_link_urls() {
        let (spans, links) = inline_with_links(
            "`` `x` `` **a `**` b** [**bold**](https://en.wikipedia.org/wiki/Rust_(lang))",
            Style::default(),
            &Theme::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "`x` a ** b bold");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].2, "https://en.wikipedia.org/wiki/Rust_(lang)");
        assert!(spans.iter().any(|s| s.content == "bold"
            && s.style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)));
    }

    #[test]
    fn adjacent_links_preserve_distinct_urls() {
        let mut r = Renderer::new();
        let src = plain("[a](https://one)[b](https://two)");
        let (_, links) = r.render_and_wrap(&src, 80, 0);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].url, "https://one");
        assert_eq!(links[1].url, "https://two");
        assert_eq!((links[0].col_start, links[0].col_end), (0, 1));
        assert_eq!((links[1].col_start, links[1].col_end), (1, 2));
    }

    #[test]
    fn hr_requires_at_least_three_markers() {
        assert!(!is_hr("- -"));
        assert!(is_hr("- - -"));
        assert!(is_hr("---"));
    }

    #[test]
    fn table_cells_preserve_clickable_links() {
        let mut r = Renderer::new();
        let src = plain("| col |\n|-----|\n| [doc](https://example.com) |");
        let (_, links) = r.render_and_wrap(&src, 80, 0);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].line, 2);
        assert_eq!(links[0].url, "https://example.com");
    }

    #[test]
    fn angle_bracket_link_targets_with_spaces_are_parsed() {
        let mut r = Renderer::new();
        let src = ["See [my doc](<my dir/my file.md#L10>) now"];
        let (_, links, _) = r.render_and_wrap_with_meta(&src, 80, 0);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "my dir/my file.md#L10");
    }

    #[test]
    fn wrapped_markdown_links_and_code_blocks_record_row_meta() {
        let mut r = Renderer::new();
        let src = [
            "Check [a very long link label](https://example.com/path) here",
            "```",
            "https://example.com/very/long/code/block/url/that/wraps",
            "```",
        ];
        let (lines, links, meta) = r.render_and_wrap_with_meta(&src, 24, 0);
        assert_eq!(lines.len(), meta.len());
        assert!(links.len() >= 2);
        assert!(links.iter().all(|l| l.url == "https://example.com/path"));
        let code_cont: Vec<_> = meta
            .iter()
            .filter(|m| m.content_col_start == 4 && m.soft_wrap)
            .collect();
        assert!(!code_cont.is_empty());
    }
}
