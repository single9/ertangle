//! Syntax highlighting shared by the TUI and web file previews.
//!
//! The result is theme independent: every line is split into [`Span`]s carrying a
//! [`TokenClass`], and the spans cover the line byte for byte.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::str::FromStr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

/// Lines with more characters than this stay plain (minified files). A line cannot be
/// interrupted, so this also bounds how far one can overrun [`PARSE_BUDGET`]: the grammars'
/// worst cases grow faster than the length.
pub const MAX_LINE_CHARS: usize = 1000;
/// Time spent parsing one source, after which the rest stays plain. It is wall-clock time, and
/// unoptimized grammars are many times slower, so debug builds get more: a busy machine
/// otherwise spends it on the first line of a test.
pub const PARSE_BUDGET: Duration = Duration::from_secs(if cfg!(debug_assertions) { 60 } else { 2 });
/// Bytes parsed per file; everything after stays plain.
pub const MAX_TOTAL_BYTES: usize = 1024 * 1024;

/// What a piece of source code is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenClass {
    /// Text without a class of its own.
    Plain,
    /// Comments.
    Comment,
    /// String literals.
    String,
    /// Numeric literals.
    Number,
    /// Keywords and storage modifiers.
    Keyword,
    /// Type names.
    Type,
    /// Function names.
    Function,
    /// Named constants and escapes.
    Constant,
    /// Attributes and markup tags.
    Attribute,
    /// Operators and punctuation.
    Punctuation,
    /// Added lines of a diff.
    Inserted,
    /// Removed lines of a diff.
    Deleted,
}

impl TokenClass {
    /// Every class, in the order of [`TokenClass::code`].
    pub const ALL: [TokenClass; 12] = [
        Self::Plain,
        Self::Comment,
        Self::String,
        Self::Number,
        Self::Keyword,
        Self::Type,
        Self::Function,
        Self::Constant,
        Self::Attribute,
        Self::Punctuation,
        Self::Inserted,
        Self::Deleted,
    ];

    /// Stable numeric code used on the wire to the web page.
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// A run of one class. It starts where the previous span ends (the first at 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// Byte offset in the line just past the run.
    pub end: usize,
    /// Class of the run.
    pub class: TokenClass,
}

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

/// Scope prefixes and their classes, the more specific first.
fn rules() -> &'static [(Scope, TokenClass)] {
    use TokenClass as C;
    static RULES: OnceLock<Vec<(Scope, TokenClass)>> = OnceLock::new();
    RULES.get_or_init(|| {
        [
            ("comment", C::Comment),
            ("constant.numeric", C::Number),
            ("constant", C::Constant),
            ("string", C::String),
            ("entity.name.function", C::Function),
            ("support.function", C::Function),
            ("support.macro", C::Function),
            ("variable.function", C::Function),
            ("entity.name.tag", C::Attribute),
            ("entity.other.attribute-name", C::Attribute),
            ("variable.annotation", C::Attribute),
            ("entity.name.section", C::Type),
            ("entity.name", C::Type),
            ("entity.other.inherited-class", C::Type),
            ("support.type", C::Type),
            ("support.class", C::Type),
            ("keyword.operator", C::Punctuation),
            ("keyword", C::Keyword),
            ("storage", C::Keyword),
            ("variable.language", C::Keyword),
            ("markup.heading", C::Keyword),
            ("markup.raw", C::String),
            ("markup.underline.link", C::Function),
            ("markup.inserted", C::Inserted),
            ("markup.deleted", C::Deleted),
            ("punctuation", C::Punctuation),
        ]
        .into_iter()
        .filter_map(|(name, class)| Some((Scope::from_str(name).ok()?, class)))
        .collect()
    })
}

/// The class of a scope stack: the innermost scope that means something. Punctuation gives way
/// to what encloses it, so quotes belong to their string; comments win over everything.
fn classify(stack: &ScopeStack) -> TokenClass {
    let rules = rules();
    let of = |scope: Scope| {
        rules
            .iter()
            .find(|(prefix, _)| prefix.is_prefix_of(scope))
            .map(|&(_, class)| class)
    };
    let mut found = TokenClass::Plain;
    for &scope in stack.as_slice().iter().rev() {
        match of(scope) {
            Some(TokenClass::Comment) => return TokenClass::Comment,
            Some(TokenClass::Punctuation) if found == TokenClass::Plain => {
                found = TokenClass::Punctuation;
            }
            Some(class) if matches!(found, TokenClass::Plain | TokenClass::Punctuation) => {
                found = class;
            }
            _ => {}
        }
    }
    found
}

/// The syntax for a file: by whole name (`Makefile`), extension, then first line (shebang).
fn find_syntax(path: &Path, first_line: &str) -> Option<&'static SyntaxReference> {
    let set = syntax_set();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    set.find_syntax_by_extension(name)
        .or_else(|| set.find_syntax_by_extension(ext))
        .or_else(|| set.find_syntax_by_extension(&ext.to_ascii_lowercase()))
        .or_else(|| set.find_syntax_by_first_line(first_line.trim_start_matches('\u{feff}')))
        .filter(|syntax| syntax.name != set.find_syntax_plain_text().name)
}

fn plain(line: &str) -> Vec<Span> {
    if line.is_empty() {
        return Vec::new();
    }
    vec![Span {
        end: line.len(),
        class: TokenClass::Plain,
    }]
}

/// Append a run, merging it into the previous one when the class is the same.
fn push(spans: &mut Vec<Span>, end: usize, class: TokenClass) {
    if end <= spans.last().map_or(0, |s| s.end) {
        return;
    }
    match spans.last_mut() {
        Some(last) if last.class == class => last.end = end,
        _ => spans.push(Span { end, class }),
    }
}

/// Load the syntaxes and compile the patterns of common languages, which the first use would
/// otherwise pay for. Meant for a background thread.
pub fn warm() {
    for (lang, sample) in [
        ("rust", "pub fn f() -> u8 { \"a\"; 1 } // c"),
        ("python", "def f(): return 'a'  # c"),
        ("typescript", "const a: number = `b`; // c"),
        ("json", "{\"a\": [1, true]}"),
        ("bash", "if true; then echo \"$a\"; fi # c"),
    ] {
        if let Some(mut highlighter) = Highlighter::for_language(lang) {
            highlighter.line(sample);
        }
    }
}

/// Highlights a file one line at a time, in order, carrying the parser state along.
#[derive(Clone)]
pub struct Highlighter {
    state: ParseState,
    stack: ScopeStack,
    parsed_bytes: usize,
    failed: bool,
    spent: Duration,
    budget: Duration,
    clock: fn() -> Instant,
    #[cfg(test)]
    panic_next: bool,
}

impl Highlighter {
    /// `None` when the language is unknown.
    pub fn new(path: &Path, first_line: &str) -> Option<Self> {
        find_syntax(path, first_line).map(Self::with_syntax)
    }

    /// For the info string of a Markdown code fence (`rust`, `rust,ignore`, `ts`). `None`
    /// when it names no known language.
    pub fn for_language(info: &str) -> Option<Self> {
        let token = info
            .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
            .next()
            .unwrap_or("");
        let token = match token.to_ascii_lowercase().as_str() {
            "" => return None,
            "shell" => "sh".to_string(),
            "golang" => "go".to_string(),
            "jsonc" => "json".to_string(),
            _ => token.to_string(),
        };
        let set = syntax_set();
        set.find_syntax_by_token(&token)
            .filter(|syntax| syntax.name != set.find_syntax_plain_text().name)
            .map(Self::with_syntax)
    }

    fn with_syntax(syntax: &SyntaxReference) -> Self {
        Self {
            state: ParseState::new(syntax),
            stack: ScopeStack::new(),
            parsed_bytes: 0,
            failed: false,
            spent: Duration::ZERO,
            budget: PARSE_BUDGET,
            clock: Instant::now,
            #[cfg(test)]
            panic_next: false,
        }
    }

    /// Replace the time budget, and the clock it is measured with.
    pub fn with_limits(mut self, budget: Duration, clock: fn() -> Instant) -> Self {
        self.budget = budget;
        self.clock = clock;
        self
    }

    /// Time spent parsing so far.
    pub fn spent(&self) -> Duration {
        self.spent
    }

    /// Whether every further line comes out plain.
    pub fn is_exhausted(&self) -> bool {
        self.failed || self.parsed_bytes >= MAX_TOTAL_BYTES || self.spent >= self.budget
    }

    /// The spans of the next line, given without its `\n`.
    pub fn line(&mut self, line: &str) -> Vec<Span> {
        // The byte length test first spares counting the characters of ordinary lines.
        let too_long = line.len() > MAX_LINE_CHARS && line.chars().count() > MAX_LINE_CHARS;
        if too_long || self.is_exhausted() {
            return plain(line);
        }
        self.parsed_bytes = self.parsed_bytes.saturating_add(line.len() + 1);
        let started = (self.clock)();
        // A panic inside the parser leaves this source plain instead of ending the thread.
        let parsed = catch_unwind(AssertUnwindSafe(|| self.parse(line))).unwrap_or(None);
        let took = (self.clock)().saturating_duration_since(started);
        self.spent = self.spent.saturating_add(took);
        match parsed {
            Some(spans) => spans,
            None => {
                self.failed = true;
                plain(line)
            }
        }
    }

    fn parse(&mut self, line: &str) -> Option<Vec<Span>> {
        #[cfg(test)]
        if self.panic_next {
            panic!("injected");
        }
        let body = line.strip_suffix('\r').unwrap_or(line);
        let text = format!("{body}\n");
        let ops = self.state.parse_line(&text, syntax_set()).ok()?;
        let mut spans = Vec::new();
        for (offset, op) in ops {
            let offset = offset.min(body.len());
            if !body.is_char_boundary(offset) {
                return None;
            }
            push(&mut spans, offset, classify(&self.stack));
            self.stack.apply(&op).ok()?;
        }
        push(&mut spans, body.len(), classify(&self.stack));
        match spans.last_mut() {
            Some(last) => last.end = line.len(),
            None => return Some(plain(line)),
        }
        Some(spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TokenClass as C;

    /// `(class, text)` of every span, checking that they rebuild each line.
    fn run(name: &str, source: &str) -> Vec<Vec<(TokenClass, String)>> {
        let lines: Vec<&str> = source.split('\n').collect();
        let mut hl = Highlighter::new(Path::new(name), lines.first().copied().unwrap_or(""))
            .unwrap_or_else(|| panic!("no syntax for {name}"));
        lines
            .iter()
            .map(|line| {
                let mut start = 0;
                let parts: Vec<(TokenClass, String)> = hl
                    .line(line)
                    .iter()
                    .map(|s| {
                        let part = (s.class, line[start..s.end].to_string());
                        start = s.end;
                        part
                    })
                    .collect();
                assert_eq!(
                    parts.iter().map(|p| p.1.as_str()).collect::<String>(),
                    *line
                );
                parts
            })
            .collect()
    }

    fn class_of(rows: &[Vec<(TokenClass, String)>], needle: &str) -> TokenClass {
        rows.iter()
            .flatten()
            .find(|(_, text)| text.contains(needle))
            .unwrap_or_else(|| panic!("{needle} not found in {rows:?}"))
            .0
    }

    #[test]
    fn common_languages_are_classified() {
        let rs = run("a.rs", "// note\nfn main() { let s = \"hi\"; let n = 42; }");
        assert_eq!(class_of(&rs, "note"), C::Comment);
        assert_eq!(class_of(&rs, "fn"), C::Keyword);
        assert_eq!(class_of(&rs, "main"), C::Function);
        assert_eq!(class_of(&rs, "hi"), C::String);
        assert_eq!(class_of(&rs, "42"), C::Number);

        let py = run("a.py", "def go():\n    return 'x'  # c");
        assert_eq!(class_of(&py, "def"), C::Keyword);
        assert_eq!(class_of(&py, "go"), C::Function);
        assert_eq!(class_of(&py, "'x'"), C::String);
        assert_eq!(class_of(&py, "# c"), C::Comment);

        for name in ["a.ts", "a.tsx"] {
            let ts = run(name, "const n: number = 7; // c");
            assert_eq!(class_of(&ts, "const"), C::Keyword, "{name}");
            assert_eq!(class_of(&ts, "7"), C::Number, "{name}");
        }

        let toml = run("Cargo.toml", "[package]\nname = \"x\" # c");
        assert_eq!(class_of(&toml, "\"x\""), C::String);
        assert_eq!(class_of(&toml, "# c"), C::Comment);

        let json = run("a.json", "{\"k\": [1, true, \"v\"]}");
        assert_eq!(class_of(&json, "1"), C::Number);
        assert_eq!(class_of(&json, "true"), C::Constant);
        assert_eq!(class_of(&json, "v"), C::String);

        let sh = run("run", "#!/bin/sh\nif true; then echo 'a'; fi");
        assert_eq!(class_of(&sh, "if"), C::Keyword);
        assert_eq!(class_of(&sh, "'a'"), C::String);
    }

    #[test]
    fn special_files_are_found_by_name() {
        for name in ["Dockerfile", "Makefile", "README.md"] {
            assert!(Highlighter::new(Path::new(name), "").is_some(), "{name}");
        }
    }

    #[test]
    fn fence_languages_are_found_by_tag() {
        for tag in [
            "rust",
            "Rust",
            "rs",
            "rust,ignore",
            "python",
            "py",
            "ts",
            "typescript",
            "tsx",
            "toml",
            "json",
            "jsonc",
            "bash",
            "sh",
            "shell",
            "yaml",
            "go",
            "golang",
            "c++",
            "dockerfile",
            "diff",
            "html",
            "sql",
        ] {
            assert!(Highlighter::for_language(tag).is_some(), "{tag}");
        }
        for tag in ["", "text", "nonsense", "{.x}"] {
            assert!(Highlighter::for_language(tag).is_none(), "{tag}");
        }
        warm();
    }

    #[test]
    fn state_carries_over_lines() {
        let rs = run("a.rs", "/*\n still\n*/ let a = \"one\ntwo\";");
        assert_eq!(class_of(&rs, "still"), C::Comment);
        assert_eq!(class_of(&rs, "two"), C::String);
    }

    #[test]
    fn spans_keep_unicode_tabs_crlf_and_empty_lines() {
        run(
            "a.rs",
            "\u{feff}let 名 = \"中文 🎉\";\r\n\r\n\n\tlet x = 1;\r",
        );
    }

    #[test]
    fn unknown_extensions_and_huge_lines_stay_plain() {
        assert!(Highlighter::new(Path::new("a.zzz"), "hello").is_none());
        assert!(Highlighter::new(Path::new("a.txt"), "fn main() {}").is_none());
        let mut hl = Highlighter::new(Path::new("a.rs"), "").expect("rust");
        let long = format!("let a = 1; {}", "x".repeat(MAX_LINE_CHARS));
        assert_eq!(hl.line(&long), plain(&long));
        // Characters count, not bytes.
        let wide = format!("// {}", "中".repeat(900));
        assert_eq!(hl.line(&wide).first().map(|s| s.class), Some(C::Comment));
    }

    /// Advances a second every time it is read.
    fn ticking() -> Instant {
        use std::cell::Cell;
        thread_local! {
            static NOW: Cell<Option<Instant>> = const { Cell::new(None) };
        }
        let next = NOW.get().unwrap_or_else(Instant::now) + Duration::from_secs(1);
        NOW.set(Some(next));
        next
    }

    #[test]
    fn parsing_stops_when_the_time_budget_is_spent() {
        let mut hl = Highlighter::new(Path::new("a.rs"), "")
            .expect("rust")
            .with_limits(Duration::from_secs(2), ticking);
        let line = "fn a() {}";
        assert_ne!(hl.line(line), plain(line));
        assert!(!hl.is_exhausted());
        assert_ne!(hl.line(line), plain(line));
        assert!(hl.is_exhausted());
        assert_eq!(hl.line(line), plain(line));
        assert_eq!(hl.spent(), Duration::from_secs(2));
    }

    #[test]
    fn a_parser_panic_leaves_the_source_plain() {
        let mut hl = Highlighter::new(Path::new("a.rs"), "").expect("rust");
        hl.panic_next = true;
        assert_eq!(hl.line("fn a() {}"), plain("fn a() {}"));
        assert!(hl.is_exhausted());
    }

    #[test]
    fn diff_lines_are_coloured_whole() {
        for name in ["a.diff", "a.patch"] {
            let rows = run(name, "@@ -1 +1 @@\n-old line\n+new line\n same");
            assert_eq!(rows[1], [(C::Deleted, "-old line".to_string())], "{name}");
            assert_eq!(rows[2], [(C::Inserted, "+new line".to_string())], "{name}");
        }
        assert!(Highlighter::for_language("diff").is_some());
    }

    #[test]
    fn total_work_is_capped() {
        let mut hl = Highlighter::new(Path::new("a.rs"), "").expect("rust");
        hl.parsed_bytes = MAX_TOTAL_BYTES;
        assert!(hl.is_exhausted());
        assert_eq!(hl.line("fn a() {}"), plain("fn a() {}"));
    }

    /// `cargo test --release -p ertangle-core pathological -- --ignored --nocapture`
    #[test]
    #[ignore = "timing report"]
    fn pathological_timing() {
        let cases = [
            ("a.md", "`"),
            ("a.css", " "),
            ("a.sh", "\t"),
            ("a.ts", "a"),
            ("a.cs", "_"),
        ];
        for (name, ch) in cases {
            for chars in [MAX_LINE_CHARS, 1990] {
                let line = ch.repeat(chars);
                let mut hl = Highlighter::new(Path::new(name), "").expect("syntax");
                let start = Instant::now();
                for _ in 0..128 {
                    hl.line(&line);
                }
                println!("{name} {chars} chars x128: {:?}", start.elapsed());
            }
        }
    }

    /// `cargo test --release -p ertangle-core highlight_timing -- --ignored --nocapture`
    #[test]
    #[ignore = "timing report"]
    fn highlight_timing() {
        let unit = "/// Adds two numbers together and returns the result of that.\n\
                    pub fn add_numbers(left: u64, right: u64) -> Option<u64> {\n    \
                    let message = format!(\"{left} plus {right} is being computed now\");\n    \
                    if message.len() > 10 { return left.checked_add(right); }\n    \
                    None // nothing to add here, which should not really happen\n}\n";
        let source: String = unit
            .repeat(5000 / unit.lines().count())
            .lines()
            .map(|line| format!("{line:<70} // padding to a realistic width\n"))
            .collect();
        let start = std::time::Instant::now();
        let mut hl = Highlighter::new(Path::new("a.rs"), "").expect("rust");
        let first = hl.line("fn a() {}");
        let load = start.elapsed();
        for (i, line) in source.lines().enumerate() {
            std::hint::black_box(hl.line(line));
            if i == 60 {
                println!("first screen: {:?}", start.elapsed());
            }
        }
        println!(
            "{} bytes, {} lines: load + first line {load:?} ({} spans), total {:?}",
            source.len(),
            source.lines().count(),
            first.len(),
            start.elapsed()
        );
    }
}
