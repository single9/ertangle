//! Syntax highlighting of fenced code blocks and file previews, parsed off the UI thread.
//!
//! Drawing is plain first: text, wrapping and hit-testing never depend on the parser. Each frame
//! looks up the spans of the rows on screen, paints what is there and [`request`]s the rest, and
//! a background thread parses every source from its first line only as far as asked. Results
//! are kept under a hash of the source up to that line, so a block that grows while streaming,
//! a re-rendered transcript or a reopened file continue where they were, and results for
//! content that has gone are simply never looked up.

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use ertangle_core::highlight::{Highlighter, Span as Token, TokenClass, MAX_LINE_CHARS};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::markdown::WrapRowMeta;
use crate::theme::Theme;

/// Lines of one fenced block that are highlighted; the rest stays plain.
pub(crate) const MAX_BLOCK_LINES: usize = 500;
/// Bytes of one fenced block that are highlighted.
const MAX_BLOCK_BYTES: usize = 32 * 1024;
/// Entries per cache generation. Two are kept, so what is in use survives a turnover.
const GENERATION: usize = 20_000;
/// Time parsed before the worker looks at the queue again. A line is never interrupted.
const SLICE: Duration = Duration::from_millis(20);

const WORKER_NAME: &str = "highlight";

/// How the syntax of a source is chosen.
#[derive(Debug)]
pub(crate) enum Lang {
    /// The info string of a Markdown fence.
    Fence(String),
    /// A file, by name, extension or first line.
    File(PathBuf),
}

/// Lines to highlight, with their tabs.
#[derive(Debug)]
pub(crate) struct Source {
    lang: Lang,
    lines: Vec<String>,
    /// Cache key of each highlightable line.
    keys: Vec<u64>,
    /// Display column the lines start at, which decides how far tabs reach.
    start_col: usize,
}

impl PartialEq for Source {
    fn eq(&self, other: &Self) -> bool {
        self.keys == other.keys
    }
}

impl Eq for Source {}

fn chain(previous: u64, text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    previous.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

impl Source {
    pub(crate) fn new(lang: Lang, lines: Vec<String>, start_col: usize) -> Arc<Self> {
        let (name, max_lines, max_bytes) = match &lang {
            Lang::Fence(info) => (format!("`{info}"), MAX_BLOCK_LINES, MAX_BLOCK_BYTES),
            // The parser has its own byte cap.
            Lang::File(path) => (path.to_string_lossy().into_owned(), usize::MAX, usize::MAX),
        };
        let mut key = chain(u64::try_from(start_col).unwrap_or(u64::MAX), &name);
        let mut bytes = 0usize;
        let keys = lines
            .iter()
            .take(max_lines)
            .map_while(|line| {
                bytes = bytes.saturating_add(line.len());
                key = chain(key, line);
                (bytes <= max_bytes).then_some(key)
            })
            .collect();
        Arc::new(Self {
            lang,
            lines,
            keys,
            start_col,
        })
    }

    /// Lines that can be highlighted.
    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// The spans of a line over its displayed text, once parsed.
    pub(crate) fn lookup(&self, line: usize) -> Option<Arc<[Token]>> {
        let key = *self.keys.get(line)?;
        lock(&shared().cache)
            .get(key)
            .map(|parsed| Arc::clone(&parsed.spans))
    }

    fn highlighter(&self) -> Option<Highlighter> {
        match &self.lang {
            Lang::Fence(info) => Highlighter::for_language(info),
            Lang::File(path) => {
                Highlighter::new(path, self.lines.first().map_or("", String::as_str))
            }
        }
    }
}

struct Parsed {
    /// The parser after this line.
    after: Highlighter,
    spans: Arc<[Token]>,
}

#[derive(Default)]
struct Cache {
    young: HashMap<u64, Arc<Parsed>>,
    old: HashMap<u64, Arc<Parsed>>,
}

impl Cache {
    fn get(&mut self, key: u64) -> Option<Arc<Parsed>> {
        if let Some(found) = self.young.get(&key) {
            return Some(Arc::clone(found));
        }
        let found = self.old.remove(&key)?;
        self.insert(key, Arc::clone(&found));
        Some(found)
    }

    fn insert(&mut self, key: u64, value: Arc<Parsed>) {
        if self.young.len() >= GENERATION {
            self.old = std::mem::take(&mut self.young);
        }
        self.young.insert(key, value);
    }
}

/// Which part of the screen asks. A new request replaces the slot's previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Slot {
    Preview,
    Transcript,
}

/// Parse `source` until lines `first..=upto` are cached.
#[derive(Debug, Clone)]
struct Job {
    owner: (ThreadId, Slot),
    source: Arc<Source>,
    first: usize,
    upto: usize,
}

impl Job {
    /// The first wanted line that is not cached, whether never parsed or evicted since.
    fn missing(&self, cache: &mut Cache) -> Option<usize> {
        (self.first..=self.upto).find(|&i| {
            self.source
                .keys
                .get(i)
                .is_some_and(|&key| cache.get(key).is_none())
        })
    }
}

struct Shared {
    cache: Mutex<Cache>,
    jobs: Mutex<Vec<Job>>,
    wake: Condvar,
    /// A job finished since the last [`take_progress`].
    progress: AtomicBool,
}

/// The lines wanted by one frame.
#[derive(Default)]
pub(crate) struct Wants(Vec<(Arc<Source>, usize, usize)>);

impl Wants {
    /// Ask for lines `first..=upto` of `source`, merging with what was already asked of it.
    pub(crate) fn add(&mut self, source: &Arc<Source>, first: usize, upto: usize) {
        let Some(last) = source.len().checked_sub(1) else {
            return;
        };
        let (first, upto) = (first.min(last), upto.min(last));
        match self.0.iter_mut().find(|(s, ..)| Arc::ptr_eq(s, source)) {
            Some(entry) => {
                entry.1 = entry.1.min(first);
                entry.2 = entry.2.max(upto);
            }
            None => self.0.push((Arc::clone(source), first, upto)),
        }
    }

    /// The code rows of a rendered view showing `height` rows from `top`, with a screen on
    /// either side so scrolling meets code that is already coloured.
    pub(crate) fn near(meta: &[WrapRowMeta], top: usize, height: usize) -> Self {
        let mut wants = Self::default();
        let rows = meta
            .iter()
            .skip(top.saturating_sub(height))
            .take(height * 3);
        for code in rows.filter_map(|meta| meta.code.as_ref()) {
            wants.add(&code.source, code.line, code.line);
        }
        wants
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The queue and cache, starting the worker on first use.
fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    static WORKER: OnceLock<()> = OnceLock::new();
    let shared = SHARED.get_or_init(|| Shared {
        cache: Mutex::default(),
        jobs: Mutex::default(),
        wake: Condvar::new(),
        progress: AtomicBool::new(false),
    });
    WORKER.get_or_init(|| {
        // Failing to start the thread leaves everything plain.
        let _ = std::thread::Builder::new()
            .name(WORKER_NAME.to_string())
            .spawn(move || work(shared));
    });
    shared
}

/// Start the worker early, so loading the syntaxes is over before code is first shown.
pub(crate) fn start() {
    // The engine turns a parser panic into plain text, so the worker's panic message must not
    // be printed over the screen.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() != Some(WORKER_NAME) {
            previous(info);
        }
    }));
    shared();
}

/// Replace what `slot` is waiting for.
pub(crate) fn request(slot: Slot, wants: Wants) {
    let owner = (std::thread::current().id(), slot);
    #[cfg(test)]
    let wanted = wants.0.len();
    let missing: Vec<Job> = wants
        .0
        .into_iter()
        .map(|(source, first, upto)| Job {
            owner,
            source,
            first,
            upto,
        })
        .filter(|job| job.missing(&mut lock(&shared().cache)).is_some())
        .collect();
    #[cfg(test)]
    LAST_REQUEST.with(|last| {
        last.borrow_mut().insert(slot, wanted);
    });
    let shared = shared();
    let mut jobs = lock(&shared.jobs);
    jobs.retain(|job| job.owner != owner);
    if !missing.is_empty() {
        jobs.extend(missing);
        shared.wake.notify_one();
    }
}

/// Whether requested lines have been parsed since the last call, so a redraw shows them.
pub(crate) fn take_progress() -> bool {
    shared().progress.swap(false, Ordering::AcqRel)
}

fn work(shared: &'static Shared) {
    ertangle_core::highlight::warm();
    loop {
        let job = {
            let mut jobs = lock(&shared.jobs);
            loop {
                // The preview lies over the transcript, so it comes first.
                let next = jobs
                    .iter()
                    .find(|j| j.owner.1 == Slot::Preview)
                    .or_else(|| jobs.first());
                if let Some(job) = next {
                    break job.clone();
                }
                jobs = shared.wake.wait(jobs).unwrap_or_else(|e| e.into_inner());
            }
        };
        match advance(shared, &job) {
            // Unknown language: nothing will ever come.
            None => remove(shared, &job),
            Some(true) => {
                remove(shared, &job);
                shared.progress.store(true, Ordering::Release);
            }
            Some(false) => {}
        }
    }
}

fn remove(shared: &Shared, done: &Job) {
    lock(&shared.jobs).retain(|job| {
        !(job.owner == done.owner
            && job.first == done.first
            && job.upto == done.upto
            && Arc::ptr_eq(&job.source, &done.source))
    });
}

thread_local! {
    /// Lines this thread parsed. It stays zero on threads that draw.
    static PARSED_LINES: Cell<usize> = const { Cell::new(0) };
}

/// Parse a slice of a job. `Some(true)` once all its lines are cached.
fn advance(shared: &Shared, job: &Job) -> Option<bool> {
    let source = &job.source;
    // Resume after the last line parsed before the first missing one.
    let (from, mut highlighter) = {
        let mut cache = lock(&shared.cache);
        let Some(missing) = job.missing(&mut cache) else {
            return Some(true);
        };
        let found = (0..missing)
            .rev()
            .find_map(|i| Some((i + 1, cache.get(*source.keys.get(i)?)?)));
        match found {
            Some((from, parsed)) => (from, parsed.after.clone()),
            None => (0, source.highlighter()?),
        }
    };
    let started = Instant::now();
    for index in from..=job.upto {
        let (Some(line), Some(&key)) = (source.lines.get(index), source.keys.get(index)) else {
            break;
        };
        let spans = parse_line(&mut highlighter, line, source.start_col);
        let parsed = Arc::new(Parsed {
            after: highlighter.clone(),
            spans: spans.into(),
        });
        lock(&shared.cache).insert(key, parsed);
        if started.elapsed() >= SLICE {
            break;
        }
    }
    let done = job.missing(&mut lock(&shared.cache)).is_none();
    Some(done)
}

/// Spans of `line` over its displayed text, parsed with the tabs the grammar expects.
fn parse_line(highlighter: &mut Highlighter, line: &str, start_col: usize) -> Vec<Token> {
    // Over-long lines stay plain, and are not worth cleaning up.
    if line.len() > 4 * MAX_LINE_CHARS {
        return Vec::new();
    }
    PARSED_LINES.with(|n| n.set(n.get().saturating_add(1)));
    let text = strip_controls(line);
    let mut spans = highlighter.line(&text);
    if text.contains('\t') {
        expand_ends(&text, start_col, &mut spans);
    }
    spans
}

/// `line` without what is not displayed, keeping tabs.
fn strip_controls(line: &str) -> String {
    line.split('\t')
        .map(crate::sanitize_display_text)
        .collect::<Vec<_>>()
        .join("\t")
}

/// Move span ends from `text` to the same text with its tabs expanded to spaces.
fn expand_ends(text: &str, start_col: usize, spans: &mut [Token]) {
    let mut col = start_col;
    let mut shown = 0usize;
    let mut chars = text.char_indices().peekable();
    for span in spans {
        while let Some(&(_, c)) = chars.peek().filter(|(at, _)| *at < span.end) {
            let (bytes, width) = if c == '\t' {
                let spaces = 4 - (col % 4);
                (spaces, spaces)
            } else {
                let width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                (c.len_utf8(), width)
            };
            shown = shown.saturating_add(bytes);
            col = col.saturating_add(width);
            chars.next();
        }
        span.end = shown;
    }
}

/// Where a rendered code block row sits in its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodeRef {
    pub(crate) source: Arc<Source>,
    pub(crate) line: usize,
    /// The part of the displayed line shown on this row, in bytes.
    pub(crate) offset: usize,
    pub(crate) len: usize,
}

/// Colour a code block row, whose last span is its text followed by padding. The text of the
/// line does not change; until the row is parsed it is returned as it is.
pub(crate) fn paint(mut line: Line<'static>, code: &CodeRef, theme: &Theme) -> Line<'static> {
    let Some(tokens) = code.source.lookup(code.line).filter(|t| !t.is_empty()) else {
        return line;
    };
    let Some(last) = line.spans.last() else {
        return line;
    };
    let base = last.style;
    let (Some(chunk), Some(pad)) = (last.content.get(..code.len), last.content.get(code.len..))
    else {
        return line;
    };
    let here: Vec<Token> = tokens
        .iter()
        .filter(|t| t.end > code.offset)
        .map(|t| Token {
            end: t.end - code.offset,
            class: t.class,
        })
        .collect();
    let mut painted: Vec<Span<'static>> = styled(chunk, Some(&here), base, true, theme)
        .into_iter()
        .map(|span| Span::styled(span.content.into_owned(), span.style))
        .collect();
    painted.push(Span::styled(pad.to_string(), base));
    line.spans.pop();
    line.spans.extend(painted);
    line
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
        TokenClass::Inserted => fg(theme.diff_add),
        TokenClass::Deleted => fg(theme.diff_del),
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
        // The muted colour is what the theme reserves for text that may recede.
        let faint = style.fg == Some(theme.muted)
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

/// Wait until the worker has done everything this thread asked for.
#[cfg(test)]
pub(crate) fn wait_idle() {
    let me = std::thread::current().id();
    while lock(&shared().jobs).iter().any(|j| j.owner.0 == me) {
        std::thread::yield_now();
    }
}

#[cfg(test)]
thread_local! {
    /// How many sources each slot last asked for.
    static LAST_REQUEST: std::cell::RefCell<HashMap<Slot, usize>> = Default::default();
}

#[cfg(test)]
pub(crate) fn last_request(slot: Slot) -> Option<usize> {
    LAST_REQUEST.with(|last| last.borrow().get(&slot).copied())
}

#[cfg(test)]
pub(crate) fn parsed_on_this_thread() -> usize {
    PARSED_LINES.with(Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(end: usize, class: TokenClass) -> Token {
        Token { end, class }
    }

    fn fence(lines: &[&str]) -> Arc<Source> {
        Source::new(
            Lang::Fence("rust".to_string()),
            lines.iter().map(|l| l.to_string()).collect(),
            0,
        )
    }

    fn parse(source: &Arc<Source>, upto: usize) {
        let mut wants = Wants::default();
        wants.add(source, 0, upto);
        request(Slot::Transcript, wants);
        wait_idle();
    }

    #[test]
    fn parses_only_up_to_what_was_asked_and_resumes() {
        let lines: Vec<String> = (0..300).map(|i| format!("let resume_{i} = 1;")).collect();
        let source = Source::new(Lang::File("resume.rs".into()), lines, 0);
        assert!(source.lookup(0).is_none());
        parse(&source, 100);
        assert!(source.lookup(100).is_some());
        assert!(source.lookup(101).is_none(), "beyond the request");
        parse(&source, 299);
        assert!(source.lookup(299).is_some());
        assert_eq!(parsed_on_this_thread(), 0);
    }

    #[test]
    fn evicted_lines_above_the_last_one_are_parsed_again() {
        let lines: Vec<String> = (0..40).map(|i| format!("let evict_{i} = 1;")).collect();
        let source = Source::new(Lang::File("evict.rs".into()), lines, 0);
        parse(&source, 39);
        {
            let mut cache = lock(&shared().cache);
            for key in source.keys.iter().skip(10).take(5) {
                cache.young.remove(key);
                cache.old.remove(key);
            }
        }
        assert!(source.lookup(12).is_none());
        assert!(source.lookup(39).is_some());
        parse(&source, 39);
        assert!(source.lookup(12).is_some());
    }

    #[test]
    fn muted_coloured_tokens_stay_readable_on_the_range() {
        let theme = Theme::builtin("monochrome").expect("monochrome");
        let base = Style::default().fg(theme.text).bg(theme.surface);
        let tokens = [token(1, TokenClass::Function)];
        let out = styled("f", Some(&tokens), base, true, &theme);
        assert_eq!(out[0].style.fg, Some(theme.text));
    }

    #[test]
    fn state_carries_on_as_a_block_grows() {
        let partial = fence(&["/* grows", "comm"]);
        parse(&partial, 1);
        let whole = fence(&["/* grows", "comment", "*/ let a = 1;"]);
        parse(&whole, 2);
        let class = |line: usize| whole.lookup(line).expect("parsed")[0].class;
        assert_eq!(partial.lookup(0), whole.lookup(0));
        assert_eq!(class(1), TokenClass::Comment);
        assert_eq!(class(2), TokenClass::Comment);
    }

    #[test]
    fn large_blocks_and_unknown_languages_stay_plain() {
        let source = fence(&vec!["let big = 1;"; MAX_BLOCK_LINES + 5]);
        assert_eq!(source.len(), MAX_BLOCK_LINES);
        let unknown = Source::new(Lang::Fence("nonsense".into()), vec!["x".into()], 0);
        parse(&unknown, 0);
        assert!(unknown.lookup(0).is_none());
    }

    #[test]
    fn the_grammar_sees_tabs_and_spans_follow_the_expanded_text() {
        // A recipe is only one when it starts with a tab.
        let lines = vec!["all:".to_string(), "\techo \"$(X)\"".to_string()];
        let source = Source::new(Lang::File("Makefile".into()), lines.clone(), 0);
        parse(&source, 1);
        let spans = source.lookup(1).expect("parsed");
        let shown = crate::sanitize_display_text(&lines[1]);
        assert_eq!(spans.last().expect("spans").end, shown.len());
        let mut hl = Highlighter::new("Makefile".as_ref(), "all:").expect("make");
        hl.line("all:");
        let raw = hl.line(&lines[1]);
        assert_eq!(spans.len(), raw.len());
        for (mapped, raw) in spans.iter().zip(raw.iter()) {
            assert_eq!(mapped.end, raw.end + 3, "one tab, four spaces");
        }
    }

    #[test]
    fn tab_stops_follow_the_start_column() {
        let mut spans = [token(2, TokenClass::Plain), token(3, TokenClass::String)];
        expand_ends("a\tb", 2, &mut spans);
        assert_eq!(spans.map(|s| s.end), [2, 3]);
        assert_eq!(strip_controls("\x1b[31ma\tb\x07"), "a\tb");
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
