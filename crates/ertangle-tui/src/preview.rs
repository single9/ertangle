//! Modal file preview overlay for clicked `file://` links.

use crate::app::App;
use crate::clipboard::write_clipboard;
use crate::mouse::open_link_or_copy;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame as TuiFrame;
use std::io::Read;
use std::path::{Path, PathBuf};
use tr::tr;

/// Maximum bytes read into memory for a single file preview (512 KiB).
pub(crate) const PREVIEW_MAX_BYTES: usize = 512 * 1024;
/// Maximum lines rendered in a single file preview.
pub(crate) const PREVIEW_MAX_LINES: usize = 5000;
/// Number of leading bytes inspected for binary detection.
const BINARY_SNIFF_BYTES: usize = 8192;

/// State for the centered modal file preview overlay.
#[derive(Debug, Clone)]
pub(crate) struct FilePreview {
    pub(crate) path: PathBuf,
    pub(crate) display_title: String,
    pub(crate) lines: Vec<String>,
    pub(crate) truncated: bool,
    pub(crate) is_binary: bool,
    pub(crate) file_size: u64,
    /// 1-based inclusive line range to highlight (`#Lstart-Lend`).
    pub(crate) highlight_range: Option<(usize, usize)>,
    /// 0-based top visible line index.
    pub(crate) scroll: usize,
    /// Last rendered modal rectangle (used for mouse hit-testing).
    pub(crate) area: Rect,
    /// Original `file://` URL (used by `o` to open externally or copy).
    pub(crate) raw_url: String,
    /// Last rendered body viewport height (used for page/bottom scroll).
    pub(crate) viewport_height: usize,
    /// True when the previewed file is a Markdown document (`.md`, `.markdown`, `.mdx`).
    pub(crate) is_markdown: bool,
    /// True when rendering Markdown instead of raw line-numbered text.
    pub(crate) is_rendered_markdown: bool,
    /// Cached rendered Markdown lines keyed by body inner width.
    rendered_cache: Option<(u16, Vec<Line<'static>>)>,
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx"))
}

impl FilePreview {
    /// Open and parse a `file://` URL or local file path (absolute, relative, or `~/...`)
    /// into a bounded [`FilePreview`].
    pub(crate) fn open(url: &str, base_cwd: Option<&Path>) -> Result<Self, String> {
        let Some((decoded_path, parsed_range)) = parse_file_target(url) else {
            return Err(tr!("無效的檔案連結：{url}", url = url));
        };

        let path = resolve_local_path(&decoded_path, base_cwd);
        let raw_url = if url.starts_with("file://") {
            url.to_string()
        } else {
            format!("file://{}", path.display())
        };

        let meta = std::fs::metadata(&path)
            .map_err(|e| tr!("無法讀取檔案 {path}：{err}", path = path.display(), err = e))?;
        if meta.is_dir() {
            return Err(tr!("無法預覽目錄：{path}", path = path.display()));
        }

        let file_size = meta.len();
        let display_title = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| decoded_path.clone());

        let file = std::fs::File::open(&path)
            .map_err(|e| tr!("無法開啟檔案 {path}：{err}", path = path.display(), err = e))?;

        let mut buf = Vec::new();
        file.take((PREVIEW_MAX_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| tr!("讀取檔案失敗 {path}：{err}", path = path.display(), err = e))?;

        let sniff_len = buf.len().min(BINARY_SNIFF_BYTES);
        let sniff = buf.get(..sniff_len).unwrap_or(&[]);
        if is_binary_bytes(sniff) {
            return Ok(Self {
                path,
                display_title,
                lines: Vec::new(),
                truncated: false,
                is_binary: true,
                file_size,
                highlight_range: parsed_range,
                scroll: 0,
                area: Rect::default(),
                raw_url,
                viewport_height: 20,
                is_markdown: false,
                is_rendered_markdown: false,
                rendered_cache: None,
            });
        }

        let byte_truncated = buf.len() > PREVIEW_MAX_BYTES;
        let content_bytes = buf.get(..buf.len().min(PREVIEW_MAX_BYTES)).unwrap_or(&[]);
        let text = String::from_utf8_lossy(content_bytes);

        let mut lines = Vec::new();
        let mut line_truncated = false;
        for line in text.lines() {
            if lines.len() >= PREVIEW_MAX_LINES {
                line_truncated = true;
                break;
            }
            lines.push(line.to_string());
        }
        let truncated = byte_truncated || line_truncated;

        let highlight_range = parsed_range.and_then(|(s, e)| {
            if lines.is_empty() {
                None
            } else {
                let max_line = lines.len();
                let start = s.clamp(1, max_line);
                let end = e.clamp(start, max_line);
                Some((start, end))
            }
        });

        let is_markdown = is_markdown_path(&path);
        // Default Markdown files to rendered view unless a specific line range was requested.
        let is_rendered_markdown = is_markdown && highlight_range.is_none();
        let scroll = initial_scroll(is_rendered_markdown, highlight_range, lines.len());

        Ok(Self {
            path,
            display_title,
            lines,
            truncated,
            is_binary: false,
            file_size,
            highlight_range,
            scroll,
            area: Rect::default(),
            raw_url,
            viewport_height: 20,
            is_markdown,
            is_rendered_markdown,
            rendered_cache: None,
        })
    }

    /// Total scrollable line count in the active view mode (rendered Markdown vs raw).
    fn total_display_lines(&self) -> usize {
        if self.is_rendered_markdown {
            self.rendered_cache
                .as_ref()
                .map_or(self.lines.len(), |(_, v)| v.len())
        } else {
            self.lines.len()
        }
    }

    /// Ensure rendered Markdown lines are cached for `width`.
    fn ensure_rendered(&mut self, width: u16, theme: &crate::theme::Theme) -> &[Line<'static>] {
        let needs_rebuild = self
            .rendered_cache
            .as_ref()
            .is_none_or(|(cached_w, _)| *cached_w != width);
        if needs_rebuild {
            let wrap_w = usize::from(width.max(10));
            let rendered = crate::markdown::Renderer::with_theme(theme).render(&self.lines, wrap_w);
            self.rendered_cache = Some((width, rendered));
        }
        self.rendered_cache
            .as_ref()
            .map_or(&[], |(_, lines)| lines.as_slice())
    }

    /// Toggle between Rendered and Raw view for Markdown files.
    pub(crate) fn toggle_markdown_mode(&mut self) {
        if !self.is_markdown || self.is_binary {
            return;
        }
        self.is_rendered_markdown = !self.is_rendered_markdown;
        self.scroll = initial_scroll(
            self.is_rendered_markdown,
            self.highlight_range,
            self.lines.len(),
        );
    }

    /// Format the path for clipboard copy (`y`), preserving `#L...` when present.
    pub(crate) fn copy_target(&self) -> String {
        match self.highlight_range {
            Some((s, e)) if s == e => format!("{}#L{s}", self.path.display()),
            Some((s, e)) => format!("{}#L{s}-L{e}", self.path.display()),
            None => self.path.display().to_string(),
        }
    }
}

fn initial_scroll(
    is_rendered_markdown: bool,
    highlight_range: Option<(usize, usize)>,
    total_lines: usize,
) -> usize {
    if is_rendered_markdown {
        return 0;
    }
    match highlight_range {
        Some((start, _)) => start.saturating_sub(4).min(total_lines.saturating_sub(1)),
        None => 0,
    }
}

/// Detect binary content from the leading byte slice.
fn is_binary_bytes(sniff: &[u8]) -> bool {
    if sniff.contains(&0) {
        return true;
    }
    if sniff.is_empty() {
        return false;
    }
    // Check lossy replacement ratio when UTF-8 decoding fails (ignore up to 3 trailing bytes
    // that could be an incomplete multi-byte character at the sniff boundary).
    let check_len = match std::str::from_utf8(sniff) {
        Ok(_) => return false,
        Err(e) if e.error_len().is_none() => return false,
        Err(_) => sniff.len(),
    };
    let lossy = String::from_utf8_lossy(sniff.get(..check_len).unwrap_or(sniff));
    let total_chars = lossy.chars().count().max(1);
    let replacements = lossy.chars().filter(|&c| c == '\u{FFFD}').count();
    replacements * 10 > total_chars
}

/// Parse either a `file://` URL or a plain local file path (e.g. `/path/doc.md`,
/// `docs/doc.md#L10-L20`, `src/main.rs:42`, `src/main.rs:42:5`, `~/notes.md`).
pub(crate) fn parse_file_target(target: &str) -> Option<(String, Option<(usize, usize)>)> {
    if target.starts_with("file://") {
        return parse_file_url(target);
    }
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || has_uri_scheme(trimmed) {
        return None;
    }
    let (without_frag, fragment) = match trimmed.split_once('#') {
        Some((p, frag)) => (p, Some(frag)),
        None => (trimmed, None),
    };
    let (raw_path, range) = if let Some(frag) = fragment {
        (without_frag, parse_line_fragment(frag))
    } else if let Some((p, r)) = split_colon_line_suffix(without_frag) {
        (p, Some(r))
    } else {
        (without_frag, None)
    };
    let decoded = percent_decode(raw_path);
    if decoded.is_empty() {
        return None;
    }
    Some((decoded, range))
}

fn is_valid_uri_scheme(scheme: &str) -> bool {
    if scheme.len() < 2 {
        return false;
    }
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// True when `s` starts with a URI scheme like `http://`, `https://`, `mailto:`, etc.
/// Single-letter prefixes (e.g. Windows drive `C:\...`) and `file:line` paths (e.g. `README.md:42`)
/// are not treated as URI schemes.
pub(crate) fn has_uri_scheme(s: &str) -> bool {
    if let Some((scheme, _)) = s.split_once("://") {
        if is_valid_uri_scheme(scheme) {
            return true;
        }
    }
    if split_colon_line_suffix(s).is_some() {
        return false;
    }
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    is_valid_uri_scheme(scheme)
}

/// Resolve a decoded local path (expanding leading `~/` and joining relative paths onto `base_cwd`).
pub(crate) fn resolve_local_path(decoded_path: &str, base_cwd: Option<&Path>) -> PathBuf {
    if let Some(tail) = decoded_path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(tail);
        }
    }
    let raw_path = PathBuf::from(decoded_path);
    if raw_path.is_relative() {
        match base_cwd {
            Some(cwd) => cwd.join(&raw_path),
            None => raw_path,
        }
    } else {
        raw_path
    }
}

/// Return `true` when `target` parses as a local file path that exists on disk as a regular file.
pub(crate) fn is_existing_local_file(target: &str, base_cwd: Option<&Path>) -> bool {
    let Some((decoded_path, _)) = parse_file_target(target) else {
        return false;
    };
    let path = resolve_local_path(&decoded_path, base_cwd);
    std::fs::metadata(&path).is_ok_and(|m| m.is_file())
}

fn parse_positive_usize(s: &str) -> Option<usize> {
    s.parse::<usize>().ok().filter(|&n| n > 0)
}

/// Split trailing `:line`, `:line:col`, or `:start-end` suffix from a plain file path.
fn split_colon_line_suffix(path: &str) -> Option<(&str, (usize, usize))> {
    let (head, tail) = path.rsplit_once(':')?;
    if head.is_empty() || tail.is_empty() {
        return None;
    }
    if tail.chars().all(|c| c.is_ascii_digit()) {
        // Handle `path:line:col` when `head` also ends with a positive `:line`.
        if let Some((file_head, line_part)) = head.rsplit_once(':') {
            if let Some(line) = (!file_head.is_empty())
                .then(|| parse_positive_usize(line_part))
                .flatten()
            {
                return Some((file_head, (line, line)));
            }
        }
        let line = parse_positive_usize(tail)?;
        return Some((head, (line, line)));
    }
    let (a, b) = tail.split_once('-')?;
    let start = parse_positive_usize(a)?;
    let end = parse_positive_usize(b)?;
    Some((head, (start.min(end), start.max(end))))
}

/// Parse a `file://` URL into `(decoded_path, Option<(start_line, end_line)>)`.
///
/// Supports `#L42`, `#L42-L60`, and `#L42-60`. Invalid or non-numeric fragments
/// degrade gracefully to `None` without failing path parsing.
pub(crate) fn parse_file_url(url: &str) -> Option<(String, Option<(usize, usize)>)> {
    let rest = url.strip_prefix("file://")?;
    let (raw_path, fragment) = match rest.split_once('#') {
        Some((p, frag)) => (p, Some(frag)),
        None => (rest, None),
    };
    let raw_path = raw_path
        .strip_prefix("localhost/")
        .map_or(raw_path, |tail| {
            // Keep leading `/` by slicing from `localhost` length.
            raw_path.get("localhost".len()..).unwrap_or(tail)
        });
    let decoded = percent_decode(raw_path);
    if decoded.is_empty() {
        return None;
    }
    let range = fragment.and_then(parse_line_fragment);
    Some((decoded, range))
}

fn parse_line_fragment(frag: &str) -> Option<(usize, usize)> {
    let body = frag.strip_prefix('L')?;
    if let Some((a, b)) = body.split_once('-') {
        let start: usize = a.parse().ok()?;
        let b_num_str = b.strip_prefix('L').unwrap_or(b);
        let end: usize = b_num_str.parse().ok()?;
        if start == 0 || end == 0 {
            return None;
        }
        Some((start.min(end), start.max(end)))
    } else {
        let line: usize = body.parse().ok()?;
        if line == 0 {
            return None;
        }
        Some((line, line))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while let Some(&b) = bytes.get(i) {
        if b == b'%' {
            if let (Some(&h1), Some(&h2)) = (bytes.get(i + 1), bytes.get(i + 2)) {
                if let (Some(v1), Some(v2)) = (hex_val(h1), hex_val(h2)) {
                    out.push((v1 << 4) | v2);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Render the centered file preview modal overlay on top of the main UI.
pub(crate) fn draw_preview(f: &mut TuiFrame, app: &mut App) {
    let Some(preview) = app.file_preview.as_mut() else {
        return;
    };
    let full = f.area();
    if full.width < 10 || full.height < 6 {
        return;
    }

    let w = ((u32::from(full.width) * 85) / 100)
        .max(40)
        .min(u32::from(full.width)) as u16;
    let h = ((u32::from(full.height) * 80) / 100)
        .max(10)
        .min(u32::from(full.height)) as u16;
    let area = Rect::new(
        full.x + full.width.saturating_sub(w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        w,
        h,
    );
    preview.area = area;

    crate::draw::clear_overlay(f, area, &app.theme);

    let range_badge = match preview.highlight_range {
        Some((s, e)) if s == e => format!(" #L{s}"),
        Some((s, e)) => format!(" #L{s}-L{e}"),
        None => String::new(),
    };
    let mode_badge = if preview.is_markdown && !preview.is_binary {
        if preview.is_rendered_markdown {
            " [Rendered]"
        } else {
            " [Raw]"
        }
    } else {
        ""
    };
    let trunc_badge = if preview.truncated {
        tr!(" [已截斷]")
    } else {
        String::new()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(app.theme.border_focused))
        .title(format!(
            " {}{}{}{} ",
            preview.display_title, range_badge, mode_badge, trunc_badge
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);

    if inner.height < 3 || inner.width < 4 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let header_area = chunks.first().copied().unwrap_or(inner);
    let body_area = chunks.get(1).copied().unwrap_or(inner);
    let footer_area = chunks.get(2).copied().unwrap_or(inner);

    preview.viewport_height = usize::from(body_area.height).max(1);
    if preview.is_rendered_markdown && !preview.is_binary && !preview.lines.is_empty() {
        // Reserve 3 columns for left padding and scrollbar.
        let md_width = body_area.width.saturating_sub(3).max(10);
        let _ = preview.ensure_rendered(md_width, &app.theme);
    }
    let total_lines = preview.total_display_lines();
    let max_scroll = total_lines.saturating_sub(1);
    preview.scroll = preview.scroll.min(max_scroll);

    let pct = if preview.is_binary || total_lines <= preview.viewport_height {
        100usize
    } else {
        let denom = total_lines.saturating_sub(preview.viewport_height).max(1);
        (preview.scroll * 100 / denom).min(100)
    };

    let header_line = Line::from(vec![
        Span::styled(
            format!(" {} ", preview.path.display()),
            Style::default().fg(app.theme.muted),
        ),
        Span::styled(
            format!("({})  {}%", format_size(preview.file_size), pct),
            Style::default().fg(app.theme.label),
        ),
    ]);
    f.render_widget(Paragraph::new(header_line), header_area);

    if preview.is_binary {
        let info = vec![
            Line::raw(""),
            Line::from(Span::styled(
                format!("  {}", tr!("二進位檔案無法預覽")),
                Style::default()
                    .fg(app.theme.warn)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::raw(""),
            Line::from(format!("  {} {}", tr!("路徑："), preview.path.display())),
            Line::from(format!(
                "  {} {}",
                tr!("大小："),
                format_size(preview.file_size)
            )),
            Line::raw(""),
            Line::from(Span::styled(
                format!("  {}", tr!("按 y 複製路徑，或按 o 嘗試以外部程式開啟")),
                Style::default().fg(app.theme.muted),
            )),
        ];
        f.render_widget(Paragraph::new(info), body_area);
    } else if preview.lines.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled(
                format!("  {}", tr!("(空白檔案)")),
                Style::default().fg(app.theme.muted),
            )),
            body_area,
        );
    } else if preview.is_rendered_markdown {
        let visible_h = usize::from(body_area.height);
        let md_width = body_area.width.saturating_sub(3).max(10);
        let scroll = preview.scroll;
        let rendered: Vec<Line<'static>> = preview
            .ensure_rendered(md_width, &app.theme)
            .iter()
            .skip(scroll)
            .take(visible_h)
            .map(|line| {
                let mut spans = Vec::with_capacity(line.spans.len() + 1);
                spans.push(Span::raw(" "));
                spans.extend(line.spans.iter().cloned());
                Line::from(spans)
            })
            .collect();
        f.render_widget(Paragraph::new(rendered), body_area);

        if total_lines > visible_h {
            let mut sb =
                ScrollbarState::new(total_lines.saturating_sub(visible_h)).position(preview.scroll);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                body_area,
                &mut sb,
            );
        }
    } else {
        let gutter_w = preview.lines.len().to_string().len().max(3);
        let visible_h = usize::from(body_area.height);
        let mut rendered = Vec::with_capacity(visible_h);
        for (idx, text) in preview
            .lines
            .iter()
            .enumerate()
            .skip(preview.scroll)
            .take(visible_h)
        {
            let line_no = idx + 1;
            let highlighted = preview
                .highlight_range
                .is_some_and(|(s, e)| line_no >= s && line_no <= e);
            let gutter_style = if highlighted {
                Style::default()
                    .fg(app.theme.warn)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(app.theme.muted)
            };
            let content_style = if highlighted {
                Style::default()
                    .bg(app.theme.surface)
                    .fg(app.theme.badge_fg(app.theme.surface))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            rendered.push(Line::from(vec![
                Span::styled(format!(" {line_no:>gutter_w$} │ "), gutter_style),
                Span::styled(crate::sanitize_display_text(text.as_str()), content_style),
            ]));
        }
        f.render_widget(Paragraph::new(rendered), body_area);

        if preview.lines.len() > visible_h {
            let mut sb = ScrollbarState::new(preview.lines.len().saturating_sub(visible_h))
                .position(preview.scroll);
            f.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight),
                body_area,
                &mut sb,
            );
        }
    }

    let footer_text = if preview.is_markdown && !preview.is_binary {
        tr!("j/k 捲動 · PgUp/PgDn 翻頁 · g/G 頂/底 · r 切換渲染/原始 · y 複製路徑 · o 外部開啟 · Esc/q 關閉")
    } else {
        tr!("j/k 捲動 · PgUp/PgDn 翻頁 · g/G 頂/底 · y 複製路徑 · o 外部開啟 · Esc/q 關閉")
    };
    let footer = Line::from(Span::styled(
        format!(" {footer_text} "),
        Style::default().fg(app.theme.muted),
    ));
    f.render_widget(Paragraph::new(footer), footer_area);
}

/// Handle keyboard events while the file preview overlay is open.
pub(crate) fn handle_preview_key(app: &mut App, key: KeyEvent) {
    let Some(preview) = app.file_preview.as_mut() else {
        return;
    };
    let page = preview.viewport_height.max(1);
    let half_page = (page / 2).max(1);
    let total_lines = preview.total_display_lines();
    let max_scroll = total_lines.saturating_sub(1);

    match key.code {
        KeyCode::Esc | KeyCode::Char('q') => {
            app.file_preview = None;
        }
        KeyCode::Char('r') | KeyCode::Char('m') if preview.is_markdown && !preview.is_binary => {
            preview.toggle_markdown_mode();
        }
        KeyCode::Char('j') | KeyCode::Down => {
            preview.scroll = (preview.scroll + 1).min(max_scroll);
        }
        KeyCode::Char('k') | KeyCode::Up => {
            preview.scroll = preview.scroll.saturating_sub(1);
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            preview.scroll = (preview.scroll + half_page).min(max_scroll);
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            preview.scroll = preview.scroll.saturating_sub(half_page);
        }
        KeyCode::PageDown => {
            preview.scroll = (preview.scroll + page).min(max_scroll);
        }
        KeyCode::PageUp => {
            preview.scroll = preview.scroll.saturating_sub(page);
        }
        KeyCode::Char('g') | KeyCode::Home => {
            preview.scroll = 0;
        }
        KeyCode::Char('G') | KeyCode::End => {
            preview.scroll = total_lines.saturating_sub(page);
        }
        KeyCode::Char('y') => {
            let target = preview.copy_target();
            match write_clipboard(&target) {
                Ok(backend) => {
                    app.status = tr!(
                        "已複製檔案路徑 ({backend})：{path}",
                        backend = backend,
                        path = target
                    );
                }
                Err(e) => {
                    app.status = tr!("複製檔案路徑失敗：{e}", e = e);
                }
            }
        }
        KeyCode::Char('o') => {
            let raw_url = preview.raw_url.clone();
            open_link_or_copy(app, &raw_url);
        }
        _ => {}
    }
}

/// Handle mouse events while the file preview overlay is open.
///
/// Returns `true` when the event was consumed by the overlay.
pub(crate) fn handle_preview_mouse(app: &mut App, me: MouseEvent) -> bool {
    let Some(preview) = app.file_preview.as_mut() else {
        return false;
    };
    let pos = Position::new(me.column, me.row);
    match me.kind {
        MouseEventKind::ScrollUp if preview.area.contains(pos) => {
            preview.scroll = preview.scroll.saturating_sub(3);
            true
        }
        MouseEventKind::ScrollDown if preview.area.contains(pos) => {
            let max = preview.total_display_lines().saturating_sub(1);
            preview.scroll = (preview.scroll + 3).min(max);
            true
        }
        MouseEventKind::Down(MouseButton::Left) if !preview.area.contains(pos) => {
            app.file_preview = None;
            true
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crossterm::event::KeyModifiers;
    use std::io::Write;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl_key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn parse_file_url_decodes_percent_and_fragments() {
        assert_eq!(
            parse_file_url("file:///tmp/my%20dir/hello%2Bworld.rs#L42"),
            Some(("/tmp/my dir/hello+world.rs".to_string(), Some((42, 42))))
        );
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#L10-L25"),
            Some(("/tmp/foo.rs".to_string(), Some((10, 25))))
        );
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#L10-25"),
            Some(("/tmp/foo.rs".to_string(), Some((10, 25))))
        );
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#L25-L10"),
            Some(("/tmp/foo.rs".to_string(), Some((10, 25))))
        );
        assert_eq!(
            parse_file_url("file://localhost/tmp/foo.rs"),
            Some(("/tmp/foo.rs".to_string(), None))
        );
    }

    #[test]
    fn parse_file_url_degrades_gracefully_on_invalid_fragments() {
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#invalid"),
            Some(("/tmp/foo.rs".to_string(), None))
        );
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#L"),
            Some(("/tmp/foo.rs".to_string(), None))
        );
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#L0"),
            Some(("/tmp/foo.rs".to_string(), None))
        );
        assert_eq!(
            parse_file_url("file:///tmp/foo.rs#L10-abc"),
            Some(("/tmp/foo.rs".to_string(), None))
        );
        assert_eq!(parse_file_url("https://example.com"), None);
        assert_eq!(parse_file_url("file://"), None);
    }

    #[test]
    fn open_detects_binary_file() {
        let dir = ertangle_test_support::temp_dir("ertangle-preview-bin");
        let file_path = dir.join("sample.bin");
        std::fs::write(&file_path, b"PNG\x00\x01\x02\x03binary").unwrap();

        let url = format!("file://{}", file_path.display());
        let preview = FilePreview::open(&url, None).expect("binary preview should open");
        assert!(preview.is_binary);
        assert!(preview.lines.is_empty());
        assert_eq!(preview.file_size, 13);
    }

    #[test]
    fn open_truncates_large_file_by_bytes_and_lines() {
        let dir = ertangle_test_support::temp_dir("ertangle-preview-trunc");
        let file_path = dir.join("many_lines.txt");
        {
            let mut f = std::fs::File::create(&file_path).unwrap();
            for i in 1..=5100 {
                writeln!(f, "line {i}").unwrap();
            }
        }
        let url = format!("file://{}", file_path.display());
        let preview = FilePreview::open(&url, None).expect("large file should open");
        assert!(!preview.is_binary);
        assert!(preview.truncated);
        assert_eq!(preview.lines.len(), PREVIEW_MAX_LINES);

        let big_bytes_path = dir.join("big_bytes.txt");
        let big_line = "x".repeat(1024);
        {
            let mut f = std::fs::File::create(&big_bytes_path).unwrap();
            for _ in 0..600 {
                writeln!(f, "{big_line}").unwrap();
            }
        }
        let big_url = format!("file://{}", big_bytes_path.display());
        let big_preview = FilePreview::open(&big_url, None).expect("big byte file should open");
        assert!(big_preview.truncated);
        assert!(big_preview.lines.len() < 600);
    }

    #[test]
    fn open_errors_on_missing_or_directory() {
        let dir = ertangle_test_support::temp_dir("ertangle-preview-err");
        let dir_url = format!("file://{}", dir.display());
        assert!(FilePreview::open(&dir_url, None).is_err());

        let missing_url = format!("file://{}/does-not-exist.rs", dir.display());
        assert!(FilePreview::open(&missing_url, None).is_err());
    }

    #[test]
    fn auto_scroll_keyboard_mouse_copy_and_dismiss() {
        let dir = ertangle_test_support::temp_dir("ertangle-preview-ui");
        let file_path = dir.join("code.rs");
        let mut content = String::new();
        for i in 1..=50 {
            content.push_str(&format!("fn line_{i}() {{}}\n"));
        }
        std::fs::write(&file_path, content).unwrap();

        let url = format!("file://{}#L20-L25", file_path.display());
        let mut preview = FilePreview::open(&url, None).expect("preview should open");
        preview.area = Rect::new(5, 5, 60, 20);
        preview.viewport_height = 16;
        // 1-based line 20 -> 0-based index 19 -> with 3 lines top context = 16.
        assert_eq!(preview.scroll, 16);
        assert_eq!(preview.highlight_range, Some((20, 25)));
        assert_eq!(
            preview.copy_target(),
            format!("{}#L20-L25", file_path.display())
        );

        let mut app = App::new();
        app.file_preview = Some(preview);

        // Keyboard scroll down/up, Ctrl+d/u, g/G
        handle_preview_key(&mut app, key(KeyCode::Char('j')));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 17);
        handle_preview_key(&mut app, key(KeyCode::Char('k')));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 16);
        handle_preview_key(&mut app, ctrl_key('d'));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 24);
        handle_preview_key(&mut app, ctrl_key('u'));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 16);
        handle_preview_key(&mut app, key(KeyCode::Char('g')));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 0);
        handle_preview_key(&mut app, key(KeyCode::Char('G')));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 34);

        // Mouse wheel inside area
        let wheel_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_preview_mouse(&mut app, wheel_up));
        assert_eq!(app.file_preview.as_ref().unwrap().scroll, 31);

        // `y` copies path (or reports cleanly in headless test env)
        handle_preview_key(&mut app, key(KeyCode::Char('y')));
        assert!(!app.status.is_empty());

        // Click outside modal dismisses it
        let outside_click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_preview_mouse(&mut app, outside_click));
        assert!(app.file_preview.is_none());

        // Esc and q dismiss
        app.file_preview = Some(FilePreview::open(&url, None).unwrap());
        handle_preview_key(&mut app, key(KeyCode::Esc));
        assert!(app.file_preview.is_none());

        app.file_preview = Some(FilePreview::open(&url, None).unwrap());
        handle_preview_key(&mut app, key(KeyCode::Char('q')));
        assert!(app.file_preview.is_none());
    }

    #[test]
    fn parse_and_open_plain_local_paths_with_line_suffixes() {
        assert_eq!(
            parse_file_target("/tmp/doc.md"),
            Some(("/tmp/doc.md".to_string(), None))
        );
        assert_eq!(
            parse_file_target("docs/doc.md#L10-L20"),
            Some(("docs/doc.md".to_string(), Some((10, 20))))
        );
        assert_eq!(
            parse_file_target("src/main.rs:42"),
            Some(("src/main.rs".to_string(), Some((42, 42))))
        );
        assert_eq!(
            parse_file_target("src/main.rs:42:7"),
            Some(("src/main.rs".to_string(), Some((42, 42))))
        );
        assert_eq!(
            parse_file_target("src/main.rs:10-25"),
            Some(("src/main.rs".to_string(), Some((10, 25))))
        );
        assert_eq!(
            parse_file_target("README.md:42"),
            Some(("README.md".to_string(), Some((42, 42))))
        );
        assert_eq!(
            parse_file_target("Cargo.toml:10-20"),
            Some(("Cargo.toml".to_string(), Some((10, 20))))
        );
        assert_eq!(parse_file_target("https://example.com/a.md"), None);
        assert_eq!(parse_file_target("#section"), None);

        let dir = ertangle_test_support::temp_dir("ertangle-preview-plain");
        let sub = dir.join("docs");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("note.md");
        std::fs::write(&file, "l1\nl2\nl3\nl4\nl5\n").unwrap();

        let p_rel = FilePreview::open("docs/note.md:3", Some(dir.as_path())).unwrap();
        assert_eq!(p_rel.path, file);
        assert_eq!(p_rel.highlight_range, Some((3, 3)));
        assert_eq!(p_rel.raw_url, format!("file://{}", file.display()));

        let p_abs = FilePreview::open(&format!("{}#L2-L4", file.display()), None).unwrap();
        assert_eq!(p_abs.highlight_range, Some((2, 4)));
        assert!(p_abs.is_markdown);
        assert!(!p_abs.is_rendered_markdown); // line range opens in Raw mode so line numbers align

        // Markdown without line range defaults to Rendered, and `r`/`m` toggles Raw/Rendered.
        let mut p_md = FilePreview::open("docs/note.md", Some(dir.as_path())).unwrap();
        assert!(p_md.is_markdown);
        assert!(p_md.is_rendered_markdown);
        assert!(!p_md
            .ensure_rendered(60, &crate::theme::Theme::default())
            .is_empty());

        let mut app = App::new();
        app.file_preview = Some(p_md);
        handle_preview_key(&mut app, key(KeyCode::Char('r')));
        assert!(!app.file_preview.as_ref().unwrap().is_rendered_markdown);
        handle_preview_key(&mut app, key(KeyCode::Char('m')));
        assert!(app.file_preview.as_ref().unwrap().is_rendered_markdown);

        // Non-Markdown file stays in Raw mode even when `r` is pressed.
        let rs_file = dir.join("lib.rs");
        std::fs::write(&rs_file, "fn main() {}\n").unwrap();
        let p_rs = FilePreview::open("lib.rs", Some(dir.as_path())).unwrap();
        assert!(!p_rs.is_markdown);
        assert!(!p_rs.is_rendered_markdown);
        app.file_preview = Some(p_rs);
        handle_preview_key(&mut app, key(KeyCode::Char('r')));
        assert!(!app.file_preview.as_ref().unwrap().is_rendered_markdown);
    }
}
