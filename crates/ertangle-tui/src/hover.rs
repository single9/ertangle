//! Hover feedback for clickable links in the transcript and the file preview.
//!
//! [`on_move`] hit tests the pointer with the same code as a click and remembers what it found,
//! [`paint_transcript`] / [`paint_preview`] restyle those cells while drawing. Cached lines are
//! never touched. A hover only lasts while the screen it was computed from is unchanged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use tr::tr;

use crate::app::{App, CenterView, Mode, TranscriptStamp};
use crate::mouse::{Located, LocatedKind, SessionDirs};

/// Resolutions remembered before the cache is dropped and refilled.
const CACHE_LIMIT: usize = 256;

/// Hover state kept on [`App`].
#[derive(Default)]
pub(crate) struct Hover {
    current: Option<Current>,
    /// Path tokens already looked up: (session, preview directory, candidates) to the hint.
    resolved: HashMap<(String, Option<PathBuf>, Vec<String>), Lookup>,
}

/// How long a "no such file" answer is believed: the file may be created at any time.
const MISS_TTL: Duration = Duration::from_secs(3);

struct Lookup {
    target: Option<String>,
    at: Instant,
    /// The transcript it was asked from.
    stamp: Option<TranscriptStamp>,
}

impl Lookup {
    fn is_valid(&self, stamp: Option<TranscriptStamp>, now: Instant) -> bool {
        self.target.is_some() || (self.stamp == stamp && now.duration_since(self.at) < MISS_TTL)
    }
}

struct Current {
    screen: Screen,
    found: Found,
    /// Status text before and after the hint replaced it.
    status: Option<(String, String)>,
}

#[derive(Clone, PartialEq, Eq)]
struct Found {
    preview: bool,
    /// `(rendered line, start column, end column)`.
    spans: Vec<(usize, usize, usize)>,
    target: String,
}

/// Everything that moves or covers links. A hover is dropped when any of it changes.
#[derive(PartialEq)]
struct Screen {
    view: CenterView,
    mode: Mode,
    session: Option<String>,
    raw: bool,
    mouse_capture: bool,
    bus_overlay: bool,
    approval: Rect,
    selection: Option<((usize, usize), (usize, usize))>,
    transcript: (Option<TranscriptStamp>, usize, u16, usize, Rect),
    preview: Option<(PathBuf, usize, Rect, bool)>,
}

impl Screen {
    fn of(app: &App) -> Self {
        let cache = app.md_cache.as_ref();
        Self {
            view: app.view,
            mode: app.mode,
            session: app.selected_id(),
            raw: app.raw_md,
            mouse_capture: app.mouse_capture,
            bus_overlay: app.bus_overlay,
            approval: app.approval.area,
            selection: app.selection,
            transcript: (
                cache.map(|c| c.stamp),
                cache.map_or(0, |c| c.lines.len()),
                cache.map_or(0, |c| c.width),
                app.transcript_offset,
                app.transcript_area,
            ),
            preview: app.file_preview.as_ref().map(|p| {
                (
                    p.path.clone(),
                    p.scroll,
                    p.body_area,
                    p.is_rendered_markdown,
                )
            }),
        }
    }
}

/// The pointer moved without a button held. Returns true when the screen needs a redraw.
pub(crate) fn on_move(app: &mut App, column: u16, row: u16) -> bool {
    let found = hit(app, column, row);
    match (&app.hover.current, &found) {
        (None, None) => false,
        (Some(c), Some(f)) if c.found == *f && c.screen == Screen::of(app) => false,
        _ => {
            clear(app);
            if let Some(found) = found {
                set(app, found);
            }
            true
        }
    }
}

/// Drop the hover and give the status line back. Returns true when there was one.
pub(crate) fn clear(app: &mut App) -> bool {
    let Some(current) = app.hover.current.take() else {
        return false;
    };
    if let Some((before, hint)) = current.status {
        if app.status == hint {
            app.status = before;
        }
    }
    true
}

/// Drop a hover computed from a screen that has changed. Returns true when it did.
pub(crate) fn validate(app: &mut App) -> bool {
    let stale = app
        .hover
        .current
        .as_ref()
        .is_some_and(|c| c.screen != Screen::of(app));
    stale && clear(app)
}

fn set(app: &mut App, found: Found) {
    // The hint only replaces text that carries no news.
    let idle = app.status.is_empty()
        || app.status == tr!("已連線 daemon")
        || app.status == tr!("已開啟檔案預覽 (Esc/q 關閉)");
    let status = idle.then(|| {
        let hint = crate::sanitize_display_text(&found.target).into_owned();
        (std::mem::replace(&mut app.status, hint.clone()), hint)
    });
    app.hover.current = Some(Current {
        screen: Screen::of(app),
        found,
        status,
    });
}

fn hit(app: &mut App, column: u16, row: u16) -> Option<Found> {
    if !app.mouse_capture
        || matches!(
            app.mode,
            Mode::Pick | Mode::Hosts | Mode::Help | Mode::Settings
        )
    {
        return None;
    }
    let (located, preview_dir, preview) = if let Some(preview) = &app.file_preview {
        if !preview.area.contains(Position::new(column, row)) {
            return None;
        }
        let dir = preview.path.parent().map(Path::to_path_buf);
        (preview.locate_at(column, row, &app.theme)?, dir, true)
    } else {
        if app.view != CenterView::Transcript || crate::hyperlink::is_occluded(column, row) {
            return None;
        }
        let (line, col) = crate::mouse::transcript_pos(app, column, row, false)?;
        let cache = app.md_cache.as_ref()?;
        let inline_code_bg = (!app.raw_md).then_some(app.theme.surface);
        let located = crate::mouse::locate(
            &cache.lines,
            &cache.row_meta,
            &cache.links,
            line,
            col,
            inline_code_bg,
        )?;
        (located, None, false)
    };
    let (target, range) = target_of(app, &located, preview_dir)?;
    let spans = located.spans(range);
    (!spans.is_empty()).then_some(Found {
        preview,
        spans,
        target,
    })
}

/// What a click on `located` would open, and where that is in the logical line.
fn target_of(
    app: &mut App,
    located: &Located,
    preview_dir: Option<PathBuf>,
) -> Option<(String, (usize, usize))> {
    match &located.kind {
        LocatedKind::Link(url, range) | LocatedKind::Url(url, range) => Some((url.clone(), *range)),
        LocatedKind::Paths(candidates) => {
            let session = app.selected_id().unwrap_or_default();
            let key = (session, preview_dir.clone(), candidates.clone());
            let stamp = app.md_cache.as_ref().map(|c| c.stamp);
            let now = Instant::now();
            let cached = app.hover.resolved.get(&key);
            let target = match cached.filter(|l| l.is_valid(stamp, now)) {
                Some(lookup) => lookup.target.clone(),
                None => {
                    let target = resolve_without_git(app, candidates, preview_dir.as_deref());
                    if app.hover.resolved.len() >= CACHE_LIMIT {
                        app.hover.resolved.clear();
                    }
                    let lookup = Lookup {
                        target: target.clone(),
                        at: now,
                        stamp,
                    };
                    app.hover.resolved.insert(key, lookup);
                    target
                }
            }?;
            let range = located.range_of(&target)?;
            Some((target, range))
        }
    }
}

/// The first candidate that exists, or that only a click's `git ls-files` lookup could find.
fn resolve_without_git(
    app: &App,
    candidates: &[String],
    preview_dir: Option<&Path>,
) -> Option<String> {
    let dirs = SessionDirs::of(app);
    let ctx = dirs.context(preview_dir, false);
    let parsed = || {
        candidates
            .iter()
            .filter_map(|cand| Some((cand, crate::preview::parse_file_target(cand)?)))
    };
    // What exists wins, so prose glued to a path is not taken for part of its name.
    parsed()
        .find(|(_, (path, _))| {
            matches!(
                crate::preview::resolve_path_lookup(path, &ctx),
                crate::preview::PathLookup::Found(_)
            )
        })
        .map(|(cand, _)| cand.clone())
        .or_else(|| {
            let tracked: Vec<&str> = parsed()
                .filter(|(_, (path, range))| {
                    Path::new(path).is_relative() && (range.is_some() || is_source_file(path))
                })
                .map(|(cand, _)| cand.as_str())
                .collect();
            without_prose(&tracked).map(str::to_string)
        })
}

/// Of the candidates only git could find, the one with the most prose cut off the first: hover
/// does not run git, and prose written against a name is likelier than a name that contains it.
/// A cut through a `/` is not prose, it would drop a directory.
fn without_prose<'a>(candidates: &[&'a str]) -> Option<&'a str> {
    let first = *candidates.first()?;
    let path_of = |cand: &'a str| cand.split('#').next().unwrap_or(cand);
    candidates
        .iter()
        .copied()
        .filter(|cand| {
            first
                .split_once(path_of(cand))
                .is_some_and(|(prose, _)| !prose.contains('/'))
        })
        .min_by_key(|cand| cand.chars().filter(|c| !c.is_ascii()).count())
        .or(Some(first))
}

fn is_source_file(path: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        "c", "cc", "cpp", "cs", "css", "gd", "go", "h", "hpp", "html", "java", "js", "json", "jsx",
        "kt", "lua", "md", "php", "py", "rb", "rs", "scss", "sh", "sql", "svelte", "swift", "toml",
        "ts", "tsx", "vue", "yaml", "yml", "zig",
    ];
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e))
}

/// The hovered spans for this surface, or nothing when the screen changed since the hit test.
fn live_spans(app: &mut App, preview: bool) -> Vec<(usize, usize, usize)> {
    let Some(current) = app.hover.current.as_ref() else {
        return Vec::new();
    };
    let other_surface = current.found.preview != preview;
    if validate(app) || other_surface {
        return Vec::new();
    }
    app.hover
        .current
        .as_ref()
        .map_or_else(Vec::new, |c| c.found.spans.clone())
}

fn paint(
    buf: &mut Buffer,
    area: Rect,
    first_line: usize,
    spans: &[(usize, usize, usize)],
    style: Style,
) {
    for &(line, start, end) in spans {
        let Some(row) = line
            .checked_sub(first_line)
            .and_then(|r| u16::try_from(r).ok())
            .filter(|r| *r < area.height)
        else {
            continue;
        };
        let clamp = |col: usize| u16::try_from(col).unwrap_or(u16::MAX).min(area.width);
        let cells = Rect::new(
            area.x.saturating_add(clamp(start)),
            area.y.saturating_add(row),
            clamp(end).saturating_sub(clamp(start)),
            1,
        );
        buf.set_style(cells, style);
    }
}

// Markdown links are already underlined in the link colour, so bold sets the hovered one apart.
fn hover_style(app: &App) -> Style {
    Style::default()
        .fg(app.theme.info)
        .add_modifier(Modifier::UNDERLINED | Modifier::BOLD)
}

/// Restyle the hovered link in the transcript, drawn in `area` starting at line `first_line`.
pub(crate) fn paint_transcript(app: &mut App, buf: &mut Buffer, area: Rect, first_line: usize) {
    let spans = live_spans(app, false);
    paint(buf, area, first_line, &spans, hover_style(app));
}

/// Restyle the hovered link in the preview overlay.
pub(crate) fn paint_preview(app: &mut App, buf: &mut Buffer) {
    let spans = live_spans(app, true);
    if let Some((area, first_line)) = app.file_preview.as_ref().and_then(|p| p.text_area()) {
        paint(buf, area, first_line, &spans, hover_style(app));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prose_is_cut_from_a_name_only_git_could_find() {
        for (text, needle, expected) in [
            ("請看main.rs", "main", "main.rs"),
            ("請看main.rs的內容", "main", "main.rs"),
            ("改了src/main.rs", "main", "src/main.rs"),
            ("docs/使用說明v2.md", "v2", "docs/使用說明v2.md"),
        ] {
            let col = crate::columns::width(text.split(needle).next().unwrap_or_default());
            let candidates = crate::mouse::extract_path_candidates_at_col(text, col);
            let found = resolve_without_git(&crate::tests::sample_app(&[]), &candidates, None);
            assert_eq!(found.as_deref(), Some(expected), "{text}: {candidates:?}");
        }
    }

    #[test]
    fn a_missing_file_is_asked_again_later_or_after_new_output() {
        let now = Instant::now();
        let stamp = Some(TranscriptStamp::default());
        let mut lookup = Lookup {
            target: None,
            at: now,
            stamp,
        };
        assert!(lookup.is_valid(stamp, now));
        assert!(!lookup.is_valid(stamp, now + MISS_TTL));
        assert!(!lookup.is_valid(None, now));
        lookup.target = Some("a.rs".into());
        assert!(lookup.is_valid(None, now + MISS_TTL));
    }
}
