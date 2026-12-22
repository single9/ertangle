//! Modal file preview overlay for clicked `file://` links.

use crate::app::App;
use crate::clipboard::write_clipboard;
use crate::highlighting::{Lang, Slot, Source, Wants};
use crate::markdown::{LinkTarget, WrapRowMeta};
use crate::mouse::{open_link_or_copy, PathResolutionContext};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
};
use ratatui::Frame as TuiFrame;
use ratatui_image::picker::ProtocolType;
use ratatui_image::protocol::halfblocks::Halfblocks;
use ratatui_image::protocol::iterm2::Iterm2;
use ratatui_image::protocol::kitty::StatefulKitty;
use ratatui_image::protocol::{StatefulProtocol, StatefulProtocolType};
use ratatui_image::{FontSize, Resize, StatefulImage};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tr::tr;

/// Maximum bytes read into memory for a single text file preview (512 KiB).
pub(crate) const PREVIEW_MAX_BYTES: usize = 512 * 1024;

/// Maximum bytes read into memory for a single image preview (16 MiB).
pub(crate) const IMAGE_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Maximum decoded image width/height in pixels.
const IMAGE_MAX_DIM: u32 = 8192;
/// Maximum decoded image allocation in bytes (64 MiB).
const IMAGE_MAX_ALLOC: u64 = 64 * 1024 * 1024;
/// Maximum lines rendered in a single file preview.
pub(crate) const PREVIEW_MAX_LINES: usize = 5000;
/// Number of leading bytes inspected for binary/image detection.
const BINARY_SNIFF_BYTES: usize = 8192;

#[derive(Clone)]
pub(crate) struct ImagePreviewState {
    image: Arc<image::DynamicImage>,
    /// Cell size in pixels the protocol was built for. With the area it keys the encoded image.
    cell: Option<(u16, u16)>,
    protocol: Arc<Mutex<StatefulProtocol>>,
}

impl ImagePreviewState {
    fn new(image: Arc<image::DynamicImage>, cell: Option<(u16, u16)>) -> Self {
        let protocol = new_image_protocol(image.as_ref().clone(), cell);
        Self {
            image,
            cell,
            protocol: Arc::new(Mutex::new(protocol)),
        }
    }
}

impl std::fmt::Debug for ImagePreviewState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImagePreviewState").finish_non_exhaustive()
    }
}

type RenderedMarkdownCache = (u16, Vec<Line<'static>>, Vec<LinkTarget>, Vec<WrapRowMeta>);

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
    /// Last rendered body rectangle (used for link click hit-testing).
    pub(crate) body_area: Rect,
    /// Original `file://` URL (used by `o` to open externally or copy).
    pub(crate) raw_url: String,
    /// The session that opened it is on another host.
    pub(crate) owner_remote: bool,
    /// Last rendered body viewport height (used for page/bottom scroll).
    pub(crate) viewport_height: usize,
    /// True when the previewed file is a Markdown document (`.md`, `.markdown`, `.mdx`).
    pub(crate) is_markdown: bool,
    /// True when rendering Markdown instead of raw line-numbered text.
    pub(crate) is_rendered_markdown: bool,
    /// Cached rendered Markdown lines, links, and wrap metadata keyed by body inner width.
    rendered_cache: Option<RenderedMarkdownCache>,
    /// True when the previewed file is an image (rendered via `ratatui-image`).
    pub(crate) is_image: bool,
    /// Pixel dimensions `(width, height)` when `is_image` is true.
    pub(crate) image_dims: Option<(u32, u32)>,
    /// Reason an image could not be decoded/displayed (shown in binary panel).
    pub(crate) image_error: Option<String>,
    /// Stateful `ratatui-image` protocol state (caches scaled output per area size).
    image_state: Option<ImagePreviewState>,
    /// The lines as the highlighter reads them, built when the raw text view is first drawn.
    highlight: OnceCell<Arc<Source>>,
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx"))
}

impl FilePreview {
    /// Open and parse a `file://` URL or local file path (absolute, relative, or `~/...`)
    /// into a bounded [`FilePreview`].
    #[cfg(test)]
    pub(crate) fn open(url: &str, base_cwd: Option<&Path>) -> Result<Self, String> {
        let ctx = PathResolutionContext {
            base_cwd,
            ..PathResolutionContext::default()
        };
        Self::open_with_context(url, &ctx)
    }

    /// Open and parse a `file://` URL or local file path using full session/preview resolution context.
    pub(crate) fn open_with_context(
        url: &str,
        ctx: &PathResolutionContext<'_>,
    ) -> Result<Self, String> {
        let Some((decoded_path, parsed_range)) = parse_file_target(url) else {
            return Err(tr!("無效的檔案連結：{url}", url = url));
        };

        let path = match resolve_path_lookup(&decoded_path, ctx) {
            PathLookup::Found(p) => p,
            PathLookup::Ambiguous(_) => {
                return Err(tr!("找到多個符合的檔案：{path}", path = decoded_path));
            }
            PathLookup::NotFound => {
                resolve_local_path(&decoded_path, ctx.preview_dir.or(ctx.base_cwd))
            }
        };
        // Keep the URL as written only while it names the file that was found.
        let as_written = resolve_local_path(&decoded_path, ctx.preview_dir.or(ctx.base_cwd));
        let raw_url = if url.starts_with("file://") && as_written == path {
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

        let mut file = std::fs::File::open(&path)
            .map_err(|e| tr!("無法開啟檔案 {path}：{err}", path = path.display(), err = e))?;

        let mut sniff_buf = Vec::new();
        (&mut file)
            .take(BINARY_SNIFF_BYTES as u64)
            .read_to_end(&mut sniff_buf)
            .map_err(|e| tr!("讀取檔案失敗 {path}：{err}", path = path.display(), err = e))?;
        let blank = Self::blank(path, display_title, file_size, parsed_range, raw_url);

        if let Some(fmt) = detect_supported_image_format(&sniff_buf) {
            return Ok(Self::open_image(blank, fmt, sniff_buf, file));
        }

        let mut buf = sniff_buf;
        let remaining = (PREVIEW_MAX_BYTES + 1).saturating_sub(buf.len());
        if remaining > 0 {
            file.take(remaining as u64)
                .read_to_end(&mut buf)
                .map_err(|e| {
                    tr!(
                        "讀取檔案失敗 {path}：{err}",
                        path = blank.path.display(),
                        err = e
                    )
                })?;
        }

        let sniff_len = buf.len().min(BINARY_SNIFF_BYTES);
        let sniff = buf.get(..sniff_len).unwrap_or(&[]);
        if is_binary_bytes(sniff) {
            return Ok(Self {
                is_binary: true,
                ..blank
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

        let is_markdown = is_markdown_path(&blank.path);
        // Default Markdown files to rendered view unless a specific line range was requested.
        let is_rendered_markdown = is_markdown && highlight_range.is_none();
        let scroll = initial_scroll(is_rendered_markdown, highlight_range, lines.len());

        Ok(Self {
            lines,
            truncated,
            highlight_range,
            scroll,
            is_markdown,
            is_rendered_markdown,
            ..blank
        })
    }

    /// A preview with no content yet.
    fn blank(
        path: PathBuf,
        display_title: String,
        file_size: u64,
        highlight_range: Option<(usize, usize)>,
        raw_url: String,
    ) -> Self {
        Self {
            path,
            display_title,
            lines: Vec::new(),
            truncated: false,
            is_binary: false,
            file_size,
            highlight_range,
            scroll: 0,
            area: Rect::default(),
            body_area: Rect::default(),
            raw_url,
            owner_remote: false,
            viewport_height: 20,
            is_markdown: false,
            is_rendered_markdown: false,
            rendered_cache: None,
            is_image: false,
            image_dims: None,
            image_error: None,
            image_state: None,
            highlight: OnceCell::new(),
        }
    }

    fn open_image(
        blank: Self,
        format: image::ImageFormat,
        buf: Vec<u8>,
        file: std::fs::File,
    ) -> Self {
        match decode_image(blank.file_size, format, buf, file) {
            Ok(image) => Self {
                is_image: true,
                image_dims: Some((image.width(), image.height())),
                image_state: Some(ImagePreviewState::new(Arc::new(image), window_cell_size())),
                ..blank
            },
            Err(reason) => Self {
                is_binary: true,
                image_error: Some(reason),
                ..blank
            },
        }
    }

    /// The cell size the image was last built for.
    pub(crate) fn image_cell(&self) -> Option<(u16, u16)> {
        self.image_state.as_ref().and_then(|s| s.cell)
    }

    /// Rebuild the image when the terminal's cell size has changed (e.g. a font zoom).
    pub(crate) fn refresh_cell_size(&mut self, cell: Option<(u16, u16)>) {
        if let Some(state) = self.image_state.as_mut().filter(|s| s.cell != cell) {
            *state = ImagePreviewState::new(Arc::clone(&state.image), cell);
        }
    }

    /// Scroll the rendered document to the heading `anchor` names. `None` when this view has no
    /// headings to jump to, `Some(false)` when none matches.
    pub(crate) fn scroll_to_anchor(
        &mut self,
        anchor: &str,
        theme: &crate::theme::Theme,
    ) -> Option<bool> {
        let width = self
            .rendered_cache
            .as_ref()
            .filter(|_| self.is_rendered_markdown)?
            .0;
        let Some(source) = heading_line(&self.lines, &percent_decode(anchor).to_lowercase()) else {
            return Some(false);
        };
        let before = self.lines.get(..source)?;
        let (rows, _, _) = crate::markdown::Renderer::with_theme(theme).render_and_wrap_with_meta(
            before,
            usize::from(width.max(10)),
            0,
        );
        self.scroll = rows.len();
        Some(true)
    }

    /// Where the text is drawn (without padding, gutter and scrollbar) and its first line.
    pub(crate) fn text_area(&self) -> Option<(Rect, usize)> {
        if self.is_binary || self.is_image {
            return None;
        }
        let left = if self.is_rendered_markdown {
            1
        } else {
            self.lines.len().to_string().len().max(3) + 4
        };
        let left = u16::try_from(left).unwrap_or(u16::MAX);
        let body = self.body_area;
        let area = Rect::new(
            body.x.saturating_add(left),
            body.y,
            body.width.saturating_sub(left.saturating_add(1)),
            body.height,
        );
        Some((area, self.scroll))
    }

    /// The clickable thing at a screen position.
    pub(crate) fn locate_at(
        &self,
        column: u16,
        row: u16,
        theme: &crate::theme::Theme,
    ) -> Option<crate::mouse::Located> {
        let (area, first) = self.text_area()?;
        // The last column is the scrollbar's, but long lines still run under it.
        let area = Rect::new(area.x, area.y, area.width.saturating_add(1), area.height);
        if !area.contains(Position::new(column, row)) {
            return None;
        }
        let line = first.saturating_add(usize::from(row - area.y));
        let col = usize::from(column - area.x);
        if self.is_rendered_markdown {
            let (_, lines, links, meta) = self.rendered_cache.as_ref()?;
            return crate::mouse::locate(lines, meta, links, line, col, Some(theme.surface));
        }
        // The same text as drawn, so tabs do not shift the columns.
        let text = shown_prefix(self.lines.get(line)?, col + crate::mouse::HIT_MARGIN);
        let shown = [Line::raw(text)];
        let mut located = crate::mouse::locate(&shown, &[], &[], 0, col, None)?;
        located.move_to(line);
        Some(located)
    }

    /// Total scrollable line count in the active view mode (rendered Markdown vs raw).
    fn total_display_lines(&self) -> usize {
        if self.is_rendered_markdown {
            self.rendered_cache
                .as_ref()
                .map_or(self.lines.len(), |(_, v, _, _)| v.len())
        } else {
            self.lines.len()
        }
    }

    /// Ensure rendered Markdown lines, links, and row metadata are cached for `width`.
    fn ensure_rendered(&mut self, width: u16, theme: &crate::theme::Theme) -> &[Line<'static>] {
        let needs_rebuild = self
            .rendered_cache
            .as_ref()
            .is_none_or(|(cached_w, _, _, _)| *cached_w != width);
        if needs_rebuild {
            let wrap_w = usize::from(width.max(10));
            let (rendered, links, row_meta) = crate::markdown::Renderer::with_theme(theme)
                .render_and_wrap_with_meta(&self.lines, wrap_w, 0);
            self.rendered_cache = Some((width, rendered, links, row_meta));
        }
        self.rendered_cache
            .as_ref()
            .map_or(&[], |(_, lines, _, _)| lines.as_slice())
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

/// Read the rest of an image file and decode it within the size limits.
fn decode_image(
    file_size: u64,
    format: image::ImageFormat,
    mut buf: Vec<u8>,
    file: std::fs::File,
) -> Result<image::DynamicImage, String> {
    if file_size > IMAGE_MAX_BYTES as u64 {
        return Err(tr!(
            "圖片檔案過大 ({size}，上限 {limit})",
            size = format_size(file_size),
            limit = format_size(IMAGE_MAX_BYTES as u64)
        ));
    }
    let remaining = (IMAGE_MAX_BYTES + 1).saturating_sub(buf.len());
    file.take(remaining as u64)
        .read_to_end(&mut buf)
        .map_err(|e| tr!("讀取圖片失敗：{err}", err = e))?;
    if buf.len() > IMAGE_MAX_BYTES {
        return Err(tr!(
            "圖片檔案過大 (超過 {limit} 上限)",
            limit = format_size(IMAGE_MAX_BYTES as u64)
        ));
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(&buf), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(IMAGE_MAX_DIM);
    limits.max_image_height = Some(IMAGE_MAX_DIM);
    limits.max_alloc = Some(IMAGE_MAX_ALLOC);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|e| tr!("無法解碼圖片：{err}", err = e))
}

/// The index of the line holding the heading with the GitHub-style slug `anchor`.
fn heading_line(lines: &[String], anchor: &str) -> Option<usize> {
    let theme = crate::theme::Theme::default();
    let mut fence = None;
    let mut seen: HashMap<String, usize> = HashMap::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(open) = fence {
            if crate::markdown::is_closing_fence(line, open) {
                fence = None;
            }
            continue;
        }
        if let Some((open, _)) = crate::markdown::open_fence(line) {
            fence = Some(open);
            continue;
        }
        let trimmed = line.trim_start();
        let title = trimmed.trim_start_matches('#');
        if !(1..=6).contains(&(trimmed.len() - title.len())) || !title.starts_with(' ') {
            continue;
        }
        let shown: String = crate::markdown::inline(title.trim(), Style::default(), &theme)
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        let base = slug(&shown);
        let count = seen.entry(base.clone()).or_insert(0);
        let name = match *count {
            0 => base,
            n => format!("{base}-{n}"),
        };
        *count += 1;
        if name == anchor {
            return Some(index);
        }
    }
    None
}

fn slug(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            '-' | '_' => Some(c),
            c if c.is_alphanumeric() => Some(c),
            _ => None,
        })
        .collect()
}

/// The sanitized start of a line, enough to fill `cols` columns. Lines can be hundreds of
/// kilobytes long, far more than is ever on screen.
fn shown_prefix(line: &str, cols: usize) -> String {
    let mut end = cols.saturating_mul(4).min(line.len());
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    crate::sanitize_display_text(line.get(..end).unwrap_or(line)).into_owned()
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

/// Detect supported image formats (`png`, `jpeg`, `gif`, `webp`, `bmp`) by content magic bytes.
pub(crate) fn detect_supported_image_format(sniff: &[u8]) -> Option<image::ImageFormat> {
    let fmt = image::guess_format(sniff).ok()?;
    match fmt {
        image::ImageFormat::Png
        | image::ImageFormat::Jpeg
        | image::ImageFormat::Gif
        | image::ImageFormat::WebP => Some(fmt),
        // "BM" alone also starts ordinary text, so require the zeroed reserved bytes too.
        image::ImageFormat::Bmp if sniff.get(6..10) == Some(&[0; 4]) => Some(fmt),
        _ => None,
    }
}

/// Detect the graphics protocol from environment variables alone (never queries stdin). The
/// terminal's own identity decides: variables inherited from an outer terminal do not count, and
/// anything unknown gets half-blocks.
fn detect_protocol(var: &dyn Fn(&str) -> Option<String>) -> ProtocolType {
    let get = |k: &str| var(k).filter(|v| !v.is_empty()).unwrap_or_default();
    let term = get("TERM");
    let program = get("TERM_PROGRAM").to_ascii_lowercase();
    let multiplexed = ["TMUX", "STY", "ZELLIJ"].iter().any(|k| !get(k).is_empty())
        || term.starts_with("tmux")
        || term.starts_with("screen")
        || program == "tmux";
    if multiplexed {
        return ProtocolType::Halfblocks;
    }
    match (program.as_str(), term.as_str()) {
        ("wezterm" | "iterm.app", _) => ProtocolType::Iterm2,
        ("ghostty" | "kitty", _) => ProtocolType::Kitty,
        ("", "xterm-kitty" | "xterm-ghostty") => ProtocolType::Kitty,
        ("", "wezterm") => ProtocolType::Iterm2,
        // iTerm2 forwards this one over SSH, where `TERM_PROGRAM` is lost.
        ("", _) if get("LC_TERMINAL") == "iTerm2" => ProtocolType::Iterm2,
        _ => ProtocolType::Halfblocks,
    }
}

/// The size of a terminal cell in pixels, when the terminal reports one.
pub(crate) fn window_cell_size() -> Option<(u16, u16)> {
    let ws = crossterm::terminal::window_size().ok()?;
    let cell = (
        ws.width.checked_div(ws.columns)?,
        ws.height.checked_div(ws.rows)?,
    );
    (ws.width > 0 && ws.height > 0).then_some((cell.0.max(1), cell.1.max(1)))
}

/// Build the image protocol state. `ratatui-image`'s `Picker` is avoided on purpose: its
/// constructors run `tmux set allow-passthrough on` inside tmux, changing the user's settings.
fn new_image_protocol(image: image::DynamicImage, cell: Option<(u16, u16)>) -> StatefulProtocol {
    let protocol = match cell.map(|_| detect_protocol(&|k| std::env::var(k).ok())) {
        Some(ProtocolType::Kitty) => {
            static NEXT: AtomicU32 = AtomicU32::new(1);
            let id = (std::process::id() << 12) ^ NEXT.fetch_add(1, Ordering::Relaxed);
            StatefulProtocolType::Kitty(StatefulKitty::new(id, false, false, false))
        }
        Some(ProtocolType::Iterm2) => StatefulProtocolType::ITerm2(Iterm2::default()),
        _ => StatefulProtocolType::Halfblocks(Halfblocks::default()),
    };
    let (width, height) = cell.unwrap_or((10, 20));
    StatefulProtocol::new(image, FontSize::new(width, height), None, protocol)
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
    let trimmed = target.trim();
    let trimmed = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .map(str::trim)
        .unwrap_or(trimmed);
    if trimmed.starts_with("file://") {
        return parse_file_url(trimmed);
    }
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

/// Outcome of resolving a local file path against the session and project context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PathLookup {
    Found(PathBuf),
    Ambiguous(Vec<String>),
    NotFound,
}

/// Map an absolute path inside a removed `<repo>/.ertangle/wt/<ses>/<rel>` worktree
/// back to `<repo>/<rel>`.
pub(crate) fn map_removed_worktree_path(path: &Path) -> Option<PathBuf> {
    let s = path.to_str()?;
    let marker = "/.ertangle/wt/";
    let (repo_prefix, after_wt) = s.split_once(marker)?;
    if repo_prefix.is_empty() {
        return None;
    }
    let (session, rel) = after_wt.split_once('/')?;
    // While the worktree is there, a missing file was deleted in it: the repo's copy is another file.
    let worktree = Path::new(repo_prefix).join(".ertangle/wt").join(session);
    if rel.is_empty() || worktree.exists() {
        return None;
    }
    Some(PathBuf::from(repo_prefix).join(rel))
}

/// Output of `git ls-files -z` per directory, so that resolving many candidates of one click runs
/// git once for each.
#[derive(Debug)]
pub(crate) struct TrackedFiles {
    lister: fn(&Path) -> Option<Vec<u8>>,
    listed: RefCell<HashMap<PathBuf, Rc<Option<Vec<u8>>>>>,
}

impl Default for TrackedFiles {
    fn default() -> Self {
        Self::new(git_ls_files)
    }
}

impl TrackedFiles {
    pub(crate) fn new(lister: fn(&Path) -> Option<Vec<u8>>) -> Self {
        Self {
            lister,
            listed: RefCell::default(),
        }
    }

    fn of(&self, dir: &Path) -> Rc<Option<Vec<u8>>> {
        Rc::clone(
            self.listed
                .borrow_mut()
                .entry(dir.to_path_buf())
                .or_insert_with(|| Rc::new((self.lister)(dir))),
        )
    }
}

fn git_ls_files(dir: &Path) -> Option<Vec<u8>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.fsmonitor=false", "ls-files", "-z"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// Search the tracked files of `dir` for a unique path-component-boundary suffix match.
fn git_ls_files_suffix_match(tracked: &TrackedFiles, dir: &Path, norm_rel: &str) -> PathLookup {
    let listed = tracked.of(dir);
    let Some(stdout) = listed.as_deref() else {
        return PathLookup::NotFound;
    };
    let slash_suffix = format!("/{norm_rel}");
    let mut matches: Vec<String> = Vec::new();
    for raw in stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(rel) = std::str::from_utf8(raw) else {
            continue;
        };
        // Unmerged files are listed once per stage.
        if (rel == norm_rel || rel.ends_with(&slash_suffix)) && !matches.iter().any(|m| m == rel) {
            let cand = dir.join(rel);
            if std::fs::metadata(&cand).is_ok_and(|m| m.is_file()) {
                matches.push(rel.to_string());
                if matches.len() > 2 {
                    break;
                }
            }
        }
    }
    if matches.len() == 1 {
        if let Some(only) = matches.into_iter().next() {
            return PathLookup::Found(dir.join(only));
        }
    } else if matches.len() > 1 {
        return PathLookup::Ambiguous(matches);
    }
    PathLookup::NotFound
}

/// Resolve `decoded_path` to an existing regular file in priority order:
/// 1. absolute / `~/` (plus removed `<repo>/.ertangle/wt/<ses>/` fallback)
/// 2. `preview_dir` (when clicking inside a file preview)
/// 3. `base_cwd` (session cwd)
/// 4. `repo_root` (session repo root)
/// 5. `active_project`
/// 6. unique path-component-boundary suffix match over `git ls-files` (only when `allow_git_ls_files` is true)
pub(crate) fn resolve_path_lookup(
    decoded_path: &str,
    ctx: &PathResolutionContext<'_>,
) -> PathLookup {
    let expanded = expand_home(decoded_path);
    if expanded.is_absolute() {
        return resolve_absolute(expanded);
    }
    let dirs = [
        ctx.preview_dir,
        ctx.base_cwd,
        ctx.repo_root,
        ctx.active_project,
    ];
    let found = dirs
        .into_iter()
        .flatten()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(&expanded))
        .find(|cand| is_file(cand));
    match found {
        Some(path) => PathLookup::Found(path),
        None if ctx.allow_git_ls_files => resolve_tracked(decoded_path, ctx),
        None => PathLookup::NotFound,
    }
}

fn expand_home(decoded_path: &str) -> PathBuf {
    match (decoded_path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(tail), Some(home)) => PathBuf::from(home).join(tail),
        _ => PathBuf::from(decoded_path),
    }
}

fn is_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

fn resolve_absolute(path: PathBuf) -> PathLookup {
    if is_file(&path) {
        return PathLookup::Found(path);
    }
    match map_removed_worktree_path(&path).filter(|mapped| is_file(mapped)) {
        Some(mapped) => PathLookup::Found(mapped),
        None => PathLookup::NotFound,
    }
}

/// Look for a shortened path among the tracked files of the session's directories.
fn resolve_tracked(decoded_path: &str, ctx: &PathResolutionContext<'_>) -> PathLookup {
    let norm = decoded_path.trim_start_matches("./");
    if norm.is_empty() {
        return PathLookup::NotFound;
    }
    let own;
    let tracked = match ctx.tracked {
        Some(tracked) => tracked,
        None => {
            own = TrackedFiles::default();
            &own
        }
    };
    let mut tried: Vec<&Path> = Vec::new();
    for dir in [ctx.base_cwd, ctx.repo_root, ctx.active_project]
        .into_iter()
        .flatten()
    {
        if dir.as_os_str().is_empty() || tried.contains(&dir) {
            continue;
        }
        tried.push(dir);
        match git_ls_files_suffix_match(tracked, dir, norm) {
            PathLookup::NotFound => continue,
            other => return other,
        }
    }
    PathLookup::NotFound
}

/// Return `true` when `target` parses as a local file path that exists on disk as a regular file.
#[cfg(test)]
pub(crate) fn is_existing_local_file(target: &str, base_cwd: Option<&Path>) -> bool {
    let ctx = PathResolutionContext {
        base_cwd,
        ..PathResolutionContext::default()
    };
    let Some((decoded_path, _)) = parse_file_target(target) else {
        return false;
    };
    matches!(
        resolve_path_lookup(&decoded_path, &ctx),
        PathLookup::Found(_)
    )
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

/// Draw the preview overlay, when one is open.
pub(crate) fn draw_preview(f: &mut TuiFrame, app: &mut App) {
    // Empty unless code is shown, which drops what an earlier view asked for.
    let wants = draw_overlay(f, app);
    crate::highlighting::request(Slot::Preview, wants);
}

fn draw_overlay(f: &mut TuiFrame, app: &mut App) -> Wants {
    let mut osc8 = app.osc8.clone();
    let mut wants = Wants::default();
    let Some(preview) = app.file_preview.as_mut() else {
        return wants;
    };
    if let Some(cfg) = osc8.as_mut().filter(|_| preview.owner_remote) {
        cfg.file_host = None;
    }
    let Some([header, body, footer]) = draw_frame(f, preview, &app.theme) else {
        return wants;
    };
    preview.body_area = body;
    preview.viewport_height = usize::from(body.height).max(1);
    if preview.is_rendered_markdown && !preview.is_binary && !preview.lines.is_empty() {
        let _ = preview.ensure_rendered(rendered_width(body), &app.theme);
    }
    let max_scroll = preview.total_display_lines().saturating_sub(1);
    preview.scroll = preview.scroll.min(max_scroll);

    draw_header(f, preview, header, &app.theme);
    if preview.is_image {
        draw_image_body(f, preview, body);
    } else if preview.is_binary {
        draw_binary_body(f, preview, body, &app.theme);
    } else if preview.lines.is_empty() {
        let empty = Span::styled(
            format!("  {}", tr!("(空白檔案)")),
            Style::default().fg(app.theme.muted),
        );
        f.render_widget(Paragraph::new(empty), body);
    } else if preview.is_rendered_markdown {
        wants = draw_markdown_body(f, preview, body, &app.theme, osc8.as_ref());
    } else {
        wants = draw_text_body(f, preview, body, &app.theme, osc8.as_ref());
    }
    draw_footer(f, preview, footer, &app.theme);
    wants
}

/// Width the Markdown is rendered at: 3 columns are left padding and scrollbar.
fn rendered_width(body: Rect) -> u16 {
    body.width.saturating_sub(3).max(10)
}

/// Draw the box and title, and split the inside into header, body and footer.
fn draw_frame(
    f: &mut TuiFrame,
    preview: &mut FilePreview,
    theme: &crate::theme::Theme,
) -> Option<[Rect; 3]> {
    let full = f.area();
    if full.width < 10 || full.height < 6 {
        return None;
    }
    let percent = |of: u16, p: u32, min: u32| {
        u16::try_from((u32::from(of) * p / 100).max(min).min(u32::from(of))).unwrap_or(of)
    };
    let w = percent(full.width, 85, 40);
    let h = percent(full.height, 80, 10);
    let area = Rect::new(
        full.x + full.width.saturating_sub(w) / 2,
        full.y + full.height.saturating_sub(h) / 2,
        w,
        h,
    );
    preview.area = area;
    crate::draw::clear_overlay(f, area, theme);

    let range_badge = match preview.highlight_range {
        Some((s, e)) if s == e => format!(" #L{s}"),
        Some((s, e)) => format!(" #L{s}-L{e}"),
        None => String::new(),
    };
    let mode_badge = match (
        preview.is_markdown && !preview.is_binary,
        preview.is_rendered_markdown,
    ) {
        (true, true) => " [Rendered]",
        (true, false) => " [Raw]",
        _ => "",
    };
    let trunc_badge = if preview.truncated {
        tr!(" [已截斷]")
    } else {
        String::new()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border_focused))
        .title(format!(
            " {}{}{}{} ",
            preview.display_title, range_badge, mode_badge, trunc_badge
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height < 3 || inner.width < 4 {
        return None;
    }
    Some(
        Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(inner),
    )
}

fn draw_header(f: &mut TuiFrame, preview: &FilePreview, area: Rect, theme: &crate::theme::Theme) {
    let total = preview.total_display_lines();
    let scrolls = !preview.is_binary && !preview.is_image && total > preview.viewport_height;
    let pct = if scrolls {
        let denom = total.saturating_sub(preview.viewport_height).max(1);
        (preview.scroll * 100 / denom).min(100)
    } else {
        100
    };
    let size = format_size(preview.file_size);
    let meta = match preview.image_dims {
        Some((width, height)) => format!("({size}, {width}×{height})"),
        None => format!("({size})  {pct}%"),
    };
    // The path gives way, so a long one never pushes the size and dimensions off the row.
    let path_width = usize::from(area.width).saturating_sub(Span::raw(meta.as_str()).width() + 2);
    let path = crate::app::truncate_width(&preview.path.display().to_string(), path_width);
    let line = Line::from(vec![
        Span::styled(format!(" {path} "), Style::default().fg(theme.muted)),
        Span::styled(meta, Style::default().fg(theme.label)),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn draw_image_body(f: &mut TuiFrame, preview: &FilePreview, body: Rect) {
    let Some(state) = preview.image_state.as_ref() else {
        return;
    };
    let mut protocol = state.protocol.lock().unwrap_or_else(|e| e.into_inner());
    let fit = protocol.size_for(Resize::Fit(None), body.as_size());
    let area = Rect::new(
        body.x + body.width.saturating_sub(fit.width) / 2,
        body.y + body.height.saturating_sub(fit.height) / 2,
        fit.width,
        fit.height,
    );
    f.render_stateful_widget(
        StatefulImage::default().resize(Resize::Fit(None)),
        area,
        &mut *protocol,
    );
}

/// The panel for files that cannot be shown, with the reason.
fn draw_binary_body(
    f: &mut TuiFrame,
    preview: &FilePreview,
    body: Rect,
    theme: &crate::theme::Theme,
) {
    let heading = preview
        .image_error
        .clone()
        .unwrap_or_else(|| tr!("二進位檔案無法預覽"));
    let info = vec![
        Line::raw(""),
        Line::from(Span::styled(
            format!("  {heading}"),
            Style::default().fg(theme.warn).add_modifier(Modifier::BOLD),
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
            Style::default().fg(theme.muted),
        )),
    ];
    f.render_widget(Paragraph::new(info), body);
}

fn draw_scrollbar(f: &mut TuiFrame, preview: &FilePreview, body: Rect) {
    let total = preview.total_display_lines();
    let visible = usize::from(body.height);
    if total > visible {
        let mut state = ScrollbarState::new(total.saturating_sub(visible)).position(preview.scroll);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            body,
            &mut state,
        );
    }
}

fn draw_markdown_body(
    f: &mut TuiFrame,
    preview: &FilePreview,
    body: Rect,
    theme: &crate::theme::Theme,
    osc8: Option<&crate::hyperlink::Osc8>,
) -> Wants {
    let Some((_, lines, links, meta)) = preview.rendered_cache.as_ref() else {
        return Wants::default();
    };
    let visible = usize::from(body.height);
    let shown: Vec<Line<'_>> = lines
        .iter()
        .enumerate()
        .skip(preview.scroll)
        .take(visible)
        .map(|(row, line)| {
            let line = match meta.get(row).and_then(|m| m.code.as_ref()) {
                Some(code) => crate::highlighting::paint(line.clone(), code, theme),
                None => line.clone(),
            };
            let mut spans = Vec::with_capacity(line.spans.len() + 1);
            spans.push(Span::raw(" "));
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(shown), body);
    if let (Some(cfg), Some((area, first))) = (osc8, preview.text_area()) {
        let found = crate::hyperlink::row_links(
            lines,
            meta,
            links,
            first..first.saturating_add(visible),
            preview.path.parent(),
            cfg,
        );
        crate::hyperlink::record(f.buffer_mut(), area, first, &found);
    }
    draw_scrollbar(f, preview, body);
    Wants::near(meta, preview.scroll, visible)
}

fn draw_text_body(
    f: &mut TuiFrame,
    preview: &FilePreview,
    body: Rect,
    theme: &crate::theme::Theme,
    osc8: Option<&crate::hyperlink::Osc8>,
) -> Wants {
    let gutter_w = preview.lines.len().to_string().len().max(3);
    // One more than the body shows, so a URL cut at the edge is still read whole.
    let cols = usize::from(body.width) + crate::mouse::HIT_MARGIN;
    let shown: Vec<String> = preview
        .lines
        .iter()
        .skip(preview.scroll)
        .take(usize::from(body.height))
        .map(|line| shown_prefix(line, cols))
        .collect();
    let source = preview.highlight.get_or_init(|| {
        let lang = Lang::File(preview.path.clone());
        Source::new(lang, preview.lines.clone(), 0)
    });
    // Parsed up to a screen below the view, and further as it scrolls.
    let height = usize::from(body.height);
    let mut wants = Wants::default();
    wants.add(
        source,
        preview.scroll.saturating_sub(height),
        preview.scroll + 2 * height,
    );
    let rows: Vec<Line<'_>> = shown
        .iter()
        .enumerate()
        .map(|(row, text)| {
            let line_no = preview.scroll + row + 1;
            let highlighted = preview
                .highlight_range
                .is_some_and(|(s, e)| line_no >= s && line_no <= e);
            let gutter = Style::default().fg(if highlighted { theme.warn } else { theme.muted });
            let (gutter, content) = if highlighted {
                (
                    gutter.add_modifier(Modifier::BOLD),
                    Style::default()
                        .bg(theme.surface)
                        .fg(theme.badge_fg(theme.surface))
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                (gutter, Style::default())
            };
            let mut spans = vec![Span::styled(format!(" {line_no:>gutter_w$} │ "), gutter)];
            let tokens = source.lookup(line_no - 1);
            spans.extend(crate::highlighting::styled(
                text,
                tokens.as_deref(),
                content,
                highlighted,
                theme,
            ));
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(rows), body);
    if let (Some(cfg), Some((area, _))) = (osc8, preview.text_area()) {
        let lines: Vec<Line<'static>> = shown.into_iter().map(Line::raw).collect();
        let found = crate::hyperlink::row_links(&lines, &[], &[], 0..lines.len(), None, cfg);
        crate::hyperlink::record(f.buffer_mut(), area, 0, &found);
    }
    draw_scrollbar(f, preview, body);
    wants
}

fn draw_footer(f: &mut TuiFrame, preview: &FilePreview, area: Rect, theme: &crate::theme::Theme) {
    let text = if preview.is_image {
        tr!("y 複製路徑 · o 外部開啟 · Esc/q 關閉")
    } else if preview.is_markdown && !preview.is_binary {
        tr!("j/k 捲動 · PgUp/PgDn 翻頁 · g/G 頂/底 · r 切換渲染/原始 · y 複製路徑 · o 外部開啟 · Esc/q 關閉")
    } else {
        tr!("j/k 捲動 · PgUp/PgDn 翻頁 · g/G 頂/底 · y 複製路徑 · o 外部開啟 · Esc/q 關閉")
    };
    let footer = Line::from(Span::styled(
        format!(" {text} "),
        Style::default().fg(theme.muted),
    ));
    f.render_widget(Paragraph::new(footer), area);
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
        KeyCode::Char('j') | KeyCode::Down if !preview.is_image => {
            preview.scroll = (preview.scroll + 1).min(max_scroll);
        }
        KeyCode::Char('k') | KeyCode::Up if !preview.is_image => {
            preview.scroll = preview.scroll.saturating_sub(1);
        }
        KeyCode::Char('d')
            if key.modifiers.contains(KeyModifiers::CONTROL) && !preview.is_image =>
        {
            preview.scroll = (preview.scroll + half_page).min(max_scroll);
        }
        KeyCode::Char('u')
            if key.modifiers.contains(KeyModifiers::CONTROL) && !preview.is_image =>
        {
            preview.scroll = preview.scroll.saturating_sub(half_page);
        }
        KeyCode::PageDown if !preview.is_image => {
            preview.scroll = (preview.scroll + page).min(max_scroll);
        }
        KeyCode::PageUp if !preview.is_image => {
            preview.scroll = preview.scroll.saturating_sub(page);
        }
        KeyCode::Char('g') | KeyCode::Home if !preview.is_image => {
            preview.scroll = 0;
        }
        KeyCode::Char('G') | KeyCode::End if !preview.is_image => {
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
    let is_ctrl = crate::mouse::is_ctrl_click(&me);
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
        MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Down(MouseButton::Right)
            if (matches!(me.kind, MouseEventKind::Down(MouseButton::Left)) || is_ctrl)
                && !preview.is_binary
                && !preview.is_image
                && preview.body_area.contains(pos) =>
        {
            let preview_dir = preview.path.parent().map(Path::to_path_buf);
            if let Some(located) = preview.locate_at(me.column, me.row, &app.theme) {
                crate::mouse::open_located(app, located.kind, preview_dir.as_deref(), is_ctrl);
            }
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

    #[test]
    fn resolution_priority_worktree_mapping_and_git_ls_files_boundary() {
        let root = ertangle_test_support::temp_dir("ertangle-resolve-order");
        let cwd = root.join("sub");
        let proj = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&proj).unwrap();

        // Initialize git repo in `root`
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init"]);
        std::fs::create_dir_all(root.join("crates/a/src")).unwrap();
        std::fs::create_dir_all(root.join("crates/b/src")).unwrap();
        std::fs::write(root.join("crates/a/src/unique.rs"), "fn u() {}\n").unwrap();
        std::fs::write(root.join("crates/a/src/shared.rs"), "fn s1() {}\n").unwrap();
        std::fs::write(root.join("crates/b/src/shared.rs"), "fn s2() {}\n").unwrap();
        std::fs::write(root.join("crates/a/src/foobar.rs"), "fn fb() {}\n").unwrap();
        git(&["add", "."]);

        // 1. Removed worktree path `<root>/.ertangle/wt/ses_123/crates/a/src/unique.rs` maps to `<root>/crates/a/src/unique.rs`
        let wt_path = root.join(".ertangle/wt/ses_123/crates/a/src/unique.rs");
        let ctx = PathResolutionContext {
            base_cwd: Some(cwd.as_path()),
            repo_root: Some(root.as_path()),
            active_project: Some(proj.as_path()),
            allow_git_ls_files: true,
            ..Default::default()
        };
        assert_eq!(
            resolve_path_lookup(wt_path.to_str().unwrap(), &ctx),
            PathLookup::Found(root.join("crates/a/src/unique.rs"))
        );

        // 2. git ls-files unique suffix match on component boundary
        assert_eq!(
            resolve_path_lookup("unique.rs", &ctx),
            PathLookup::Found(root.join("crates/a/src/unique.rs"))
        );

        // 3. Non-boundary suffix `bar.rs` must NOT match `foobar.rs`
        assert_eq!(resolve_path_lookup("bar.rs", &ctx), PathLookup::NotFound);

        // 4. Ambiguous suffix `shared.rs` returns Ambiguous
        assert!(matches!(
            resolve_path_lookup("shared.rs", &ctx),
            PathLookup::Ambiguous(_)
        ));
    }

    #[test]
    fn preview_overlay_clicks_resolve_relative_to_previewed_file_dir() {
        let dir = ertangle_test_support::temp_dir("ertangle-preview-links");
        let docs = dir.join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let index = docs.join("index.md");
        let sibling = docs.join("sibling.md");
        std::fs::write(&index, "See [sibling](sibling.md) for details\n").unwrap();
        std::fs::write(&sibling, "# Sibling\n").unwrap();

        let mut app = App::new();
        app.file_preview = Some(FilePreview::open(index.to_str().unwrap(), None).unwrap());

        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw_preview(f, &mut app)).unwrap();

        let body = app.file_preview.as_ref().unwrap().body_area;
        // Click on `sibling` in row 0 of rendered markdown (`See sibling for details` with 1-col left pad)
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x + 6,
            row: body.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_preview_mouse(&mut app, click));
        assert_eq!(app.file_preview.as_ref().unwrap().path, sibling);
    }

    #[test]
    fn image_preview_decodes_by_content_handles_corrupt_and_oversized_and_keeps_svg_text() {
        let dir = ertangle_test_support::temp_dir("ertangle-image-preview");

        // 1. Valid 2x3 PNG saved with `.bin` extension (content detection, not extension)
        let img_path = dir.join("sample.bin");
        let img = image::DynamicImage::new_rgba8(2, 3);
        img.save_with_format(&img_path, image::ImageFormat::Png)
            .unwrap();
        let p_img = FilePreview::open(img_path.to_str().unwrap(), None).unwrap();
        assert!(p_img.is_image);
        assert!(!p_img.is_binary);
        assert_eq!(p_img.image_dims, Some((2, 3)));

        // Draws without panic and omits scroll keys in footer
        let mut app = App::new();
        app.file_preview = Some(p_img);
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let frame = terminal.draw(|f| draw_preview(f, &mut app)).unwrap();
        let screen: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
        let screen = screen.replace(' ', "");
        assert!(screen.contains("2×3"), "{screen}");
        assert!(screen.contains("y複製路徑"), "{screen}");
        assert!(!screen.contains("j/k"), "{screen}");

        // 2. SVG stays text
        let svg_path = dir.join("icon.svg");
        std::fs::write(
            &svg_path,
            "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\n",
        )
        .unwrap();
        let p_svg = FilePreview::open(svg_path.to_str().unwrap(), None).unwrap();
        assert!(!p_svg.is_image);
        assert!(!p_svg.is_binary);
        assert_eq!(p_svg.lines.len(), 1);

        // 3. Corrupt PNG falls back to binary panel with reason
        let bad_png = dir.join("corrupt.png");
        std::fs::write(&bad_png, b"\x89PNG\r\n\x1a\nnot-a-valid-ihdr").unwrap();
        let p_bad = FilePreview::open(bad_png.to_str().unwrap(), None).unwrap();
        assert!(!p_bad.is_image);
        assert!(p_bad.is_binary);
        assert!(p_bad.image_error.is_some());

        // 4. Oversized image (> IMAGE_MAX_BYTES) falls back to binary panel with reason
        let big_png = dir.join("huge.png");
        let mut big_bytes = Vec::with_capacity(IMAGE_MAX_BYTES + 16);
        big_bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        big_bytes.resize(IMAGE_MAX_BYTES + 16, 0);
        std::fs::write(&big_png, big_bytes).unwrap();
        let p_big = FilePreview::open(big_png.to_str().unwrap(), None).unwrap();
        assert!(!p_big.is_image);
        assert!(p_big.is_binary);
        let reason = p_big.image_error.unwrap();
        assert!(
            reason.contains(&format_size(IMAGE_MAX_BYTES as u64)),
            "{reason}"
        );
    }

    #[test]
    fn text_starting_with_bm_is_not_treated_as_a_bitmap() {
        assert_eq!(detect_supported_image_format(b"BMW notes\n"), None);
        assert_eq!(
            detect_supported_image_format(b"BM\x36\0\0\0\0\0\0\0\x36\0\0\0"),
            Some(image::ImageFormat::Bmp)
        );
    }

    #[test]
    fn raw_preview_click_columns_follow_expanded_tabs() {
        let dir = ertangle_test_support::temp_dir("ertangle-preview-tabs");
        let main = dir.join("list.txt");
        let other = dir.join("other.rs");
        std::fs::write(&main, "\tother.rs\n").unwrap();
        std::fs::write(&other, "fn o() {}\n").unwrap();
        let mut app = App::new();
        app.file_preview = Some(FilePreview::open(main.to_str().unwrap(), None).unwrap());
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw_preview(f, &mut app)).unwrap();
        let body = app.file_preview.as_ref().unwrap().body_area;
        // Gutter is 7 columns, the tab expands to 4, so column 17 is the last `s`.
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x + 7 + 4 + 7,
            row: body.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(handle_preview_mouse(&mut app, click));
        assert_eq!(app.file_preview.as_ref().unwrap().path, other);
    }

    #[test]
    fn a_live_worktree_is_not_replaced_by_the_repo_copy() {
        let root = ertangle_test_support::temp_dir("ertangle-live-wt");
        std::fs::write(root.join("gone.rs"), "main copy").unwrap();
        let path = root.join(".ertangle/wt/ses_1/gone.rs");
        std::fs::create_dir_all(root.join(".ertangle/wt/ses_1")).unwrap();
        assert_eq!(map_removed_worktree_path(&path), None);
        std::fs::remove_dir(root.join(".ertangle/wt/ses_1")).unwrap();
        assert_eq!(map_removed_worktree_path(&path), Some(root.join("gone.rs")));

        // `o` and `y` name the file that was opened, not the dead one.
        let url = format!("file://{}", path.display());
        let preview = FilePreview::open(&url, None).unwrap();
        assert_eq!(
            preview.raw_url,
            format!("file://{}", root.join("gone.rs").display())
        );
    }

    #[test]
    fn graphics_protocol_follows_the_terminals_own_identity() {
        let detect = |vars: &[(&str, &str)]| {
            detect_protocol(&|key| {
                vars.iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| v.to_string())
            })
        };
        let kitty_id = ("KITTY_WINDOW_ID", "1");
        for other in [("TERM_PROGRAM", "vscode"), ("TERM", "alacritty")] {
            assert_eq!(
                detect(&[other, kitty_id]),
                ProtocolType::Halfblocks,
                "{other:?}"
            );
        }
        assert_eq!(detect(&[("TERM", "xterm-kitty")]), ProtocolType::Kitty);
        assert_eq!(detect(&[("TERM_PROGRAM", "ghostty")]), ProtocolType::Kitty);
        assert_eq!(
            detect(&[("TERM_PROGRAM", "iTerm.app")]),
            ProtocolType::Iterm2
        );
        assert_eq!(detect(&[("TERM_PROGRAM", "WezTerm")]), ProtocolType::Iterm2);
        assert_eq!(detect(&[("LC_TERMINAL", "iTerm2")]), ProtocolType::Iterm2);
        assert_eq!(detect(&[]), ProtocolType::Halfblocks);
        for mux in [("TMUX", "x"), ("STY", "x"), ("TERM", "screen-256color")] {
            assert_eq!(
                detect(&[mux, ("TERM_PROGRAM", "iTerm.app")]),
                ProtocolType::Halfblocks,
                "{mux:?}"
            );
        }
    }

    #[test]
    fn anchor_links_scroll_the_rendered_preview_and_never_reach_an_opener() {
        let dir = ertangle_test_support::temp_dir("ertangle-anchor");
        let file = dir.join("a.md");
        let mut text =
            String::from("[go](#%E5%AE%89%E8%A3%9D-1)\n\n## 安裝\n\n```\n## 安裝\n```\n");
        text.push_str(&"filler\n".repeat(30));
        text.push_str("## 安裝\nend\n");
        std::fs::write(&file, text).unwrap();
        let mut app = App::new();
        app.file_preview = Some(FilePreview::open(file.to_str().unwrap(), None).unwrap());
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| draw_preview(f, &mut app)).unwrap();
        crate::mouse::activate_link_with_preview_dir(&mut app, "#安裝-1", None);
        let preview = app.file_preview.as_ref().unwrap();
        let (_, lines, _, _) = preview.rendered_cache.as_ref().unwrap();
        let shown = crate::logical::plain_text(&lines[preview.scroll]);
        assert!(shown.contains("安裝") && preview.scroll > 30, "{shown}");

        crate::mouse::activate_link_with_preview_dir(&mut app, "#nowhere", None);
        assert!(app.status.contains("nowhere"));
        app.file_preview = None;
        crate::mouse::activate_link_with_preview_dir(&mut app, "#top", None);
        assert!(app.status.contains("top"));
        assert!(crate::mouse::take_test_opened().is_empty());
        assert!(crate::clipboard::take_test_clipboard().is_empty());
    }

    #[test]
    fn a_long_path_leaves_room_for_the_image_size() {
        let dir = ertangle_test_support::temp_dir("ertangle-long-path").join("d".repeat(120));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.png");
        image::DynamicImage::new_rgba8(2, 3).save(&path).unwrap();

        let mut app = App::new();
        app.file_preview = Some(FilePreview::open(path.to_str().unwrap(), None).unwrap());
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let frame = terminal.draw(|f| draw_preview(f, &mut app)).unwrap();
        let screen: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(screen.contains("… ("), "{screen}");
        assert!(screen.contains("2×3)"), "{screen}");
    }

    #[test]
    fn a_new_cell_size_rebuilds_the_image() {
        let dir = ertangle_test_support::temp_dir("ertangle-cell-size");
        let file = dir.join("a.png");
        image::DynamicImage::new_rgba8(40, 40)
            .save_with_format(&file, image::ImageFormat::Png)
            .unwrap();
        let mut preview = FilePreview::open(file.to_str().unwrap(), None).unwrap();
        for cell in [Some((10, 20)), Some((20, 40)), None] {
            preview.refresh_cell_size(cell);
            assert_eq!(preview.image_cell(), cell);
        }
    }

    #[test]
    fn images_over_the_dimension_limit_say_why() {
        let dir = ertangle_test_support::temp_dir("ertangle-wide-image");
        let file = dir.join("wide.png");
        image::DynamicImage::new_luma8(IMAGE_MAX_DIM + 1, 1)
            .save_with_format(&file, image::ImageFormat::Png)
            .unwrap();
        let preview = FilePreview::open(file.to_str().unwrap(), None).unwrap();
        assert!(preview.is_binary && !preview.is_image);
        let reason = preview.image_error.unwrap();
        assert!(
            reason.starts_with(&tr!("無法解碼圖片：{err}", err = "")),
            "{reason}"
        );
    }

    #[test]
    fn highlighting_keeps_the_range_and_links() {
        let path = ertangle_test_support::temp_dir("preview_highlight").join("a.rs");
        std::fs::write(
            &path,
            "fn a() {}\n\t// see https://example.com/x\nlet s = \"hi\";\n",
        )
        .unwrap();
        let mut app = App::new();
        app.file_preview =
            Some(FilePreview::open(&format!("{}#L2", path.display()), None).unwrap());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw_preview(f, &mut app)).unwrap();
        // The draw path never parses.
        assert_eq!(crate::highlighting::parsed_on_this_thread(), 0);
        crate::highlighting::wait_idle();
        term.draw(|f| draw_preview(f, &mut app)).unwrap();

        let preview = app.file_preview.as_ref().unwrap();
        let (area, _) = preview.text_area().unwrap();
        let buf = term.backend().buffer();
        let cell = |x: u16, y: u16| buf.cell((area.x + x, area.y + y)).unwrap();
        assert_eq!(cell(0, 0).fg, app.theme.accent, "keyword");
        assert_eq!(cell(4, 1).bg, app.theme.surface, "range background");
        assert_eq!(cell(8, 2).fg, app.theme.success, "string");
        let at = preview
            .locate_at(area.x + 16, area.y + 1, &app.theme)
            .expect("link under the pointer");
        assert!(
            matches!(at.kind, crate::mouse::LocatedKind::Url(url, _) if url == "https://example.com/x")
        );
    }

    #[test]
    fn a_preview_is_parsed_only_near_the_view_and_a_far_jump_catches_up() {
        let path = ertangle_test_support::temp_dir("preview_lazy").join("lazy.rs");
        let source: String = (0..2000).map(|i| format!("let lazy_{i} = 1;\n")).collect();
        std::fs::write(&path, source).unwrap();
        let mut app = App::new();
        app.file_preview = Some(FilePreview::open(&path.display().to_string(), None).unwrap());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| draw_preview(f, &mut app)).unwrap();
        crate::highlighting::wait_idle();
        let parsed = |app: &App, line: usize| {
            let preview = app.file_preview.as_ref().unwrap();
            preview.highlight.get().unwrap().lookup(line).is_some()
        };
        assert!(parsed(&app, 20));
        assert!(!parsed(&app, 100), "nothing far below the view");

        app.file_preview.as_mut().unwrap().scroll = 1500;
        term.draw(|f| draw_preview(f, &mut app)).unwrap();
        crate::highlighting::wait_idle();
        assert!(parsed(&app, 1500));
        assert!(!parsed(&app, 1900));
        assert_eq!(crate::highlighting::parsed_on_this_thread(), 0);
    }

    #[test]
    fn closing_the_preview_cancels_its_highlighting() {
        let path = ertangle_test_support::temp_dir("preview_close").join("close.rs");
        std::fs::write(&path, "let close = 1;\n").unwrap();
        let mut app = App::new();
        app.file_preview = Some(FilePreview::open(&path.display().to_string(), None).unwrap());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| crate::draw::draw(f, &mut app)).unwrap();
        assert_eq!(crate::highlighting::last_request(Slot::Preview), Some(1));
        app.file_preview = None;
        term.draw(|f| crate::draw::draw(f, &mut app)).unwrap();
        assert_eq!(crate::highlighting::last_request(Slot::Preview), Some(0));
    }
}
