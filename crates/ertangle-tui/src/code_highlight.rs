//! Syntax highlighting of fenced code blocks.
//!
//! Transcripts are rendered again on every update, so the result and the parser state after
//! each line are cached under a hash of the block up to that line: a block that grows while
//! streaming only parses its new lines.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use ertangle_core::highlight::{Highlighter, Span as Token};

/// Lines of one block that are highlighted; the rest stays plain.
const MAX_BLOCK_LINES: usize = 500;
/// Bytes of one block that are highlighted.
const MAX_BLOCK_BYTES: usize = 32 * 1024;
/// Entries per cache generation. Two are kept, so what is in use survives a turnover.
const GENERATION: usize = 20_000;

struct Parsed {
    /// The parser after this line.
    after: Highlighter,
    spans: Vec<Token>,
}

#[derive(Default)]
struct Cache {
    young: HashMap<u64, Rc<Parsed>>,
    old: HashMap<u64, Rc<Parsed>>,
}

impl Cache {
    fn get(&mut self, key: u64) -> Option<Rc<Parsed>> {
        if let Some(found) = self.young.get(&key) {
            return Some(Rc::clone(found));
        }
        let found = self.old.remove(&key)?;
        self.insert(key, Rc::clone(&found));
        Some(found)
    }

    fn insert(&mut self, key: u64, value: Rc<Parsed>) {
        if self.young.len() >= GENERATION {
            self.old = std::mem::take(&mut self.young);
        }
        self.young.insert(key, value);
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

fn chain(previous: u64, text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    previous.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

/// The highlighting of one open fence, fed its lines in order.
pub(crate) struct CodeBlock {
    start: Highlighter,
    last: Option<Rc<Parsed>>,
    key: u64,
    lines: usize,
    bytes: usize,
}

impl CodeBlock {
    /// `None` when the fence names no known language.
    pub(crate) fn new(info: &str) -> Option<Self> {
        Some(Self {
            start: Highlighter::for_language(info)?,
            last: None,
            key: chain(0, info),
            lines: 0,
            bytes: 0,
        })
    }

    /// The spans of the next line; empty once the block is too large.
    pub(crate) fn line(&mut self, line: &str) -> Vec<Token> {
        self.lines = self.lines.saturating_add(1);
        self.bytes = self.bytes.saturating_add(line.len());
        if self.lines > MAX_BLOCK_LINES || self.bytes > MAX_BLOCK_BYTES {
            return Vec::new();
        }
        self.key = chain(self.key, line);
        let parsed = CACHE.with(|cache| {
            if let Some(found) = cache.borrow_mut().get(self.key) {
                return found;
            }
            let mut after = self.last.as_ref().map_or(&self.start, |p| &p.after).clone();
            let spans = after.line(line);
            let parsed = Rc::new(Parsed { after, spans });
            cache.borrow_mut().insert(self.key, Rc::clone(&parsed));
            parsed
        });
        let spans = parsed.spans.clone();
        self.last = Some(parsed);
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::highlight::TokenClass;

    #[test]
    fn state_carries_on_from_cached_lines() {
        let run = |lines: &[&str]| {
            let mut block = CodeBlock::new("rust").expect("rust");
            lines.iter().map(|l| block.line(l)).collect::<Vec<_>>()
        };
        let partial = run(&["/*", "comm"]);
        let whole = run(&["/*", "comment", "*/ let a = 1;"]);
        assert_eq!(partial[0], whole[0]);
        assert_eq!(whole[1][0].class, TokenClass::Comment);
        assert_eq!(whole, run(&["/*", "comment", "*/ let a = 1;"]));
    }

    #[test]
    fn large_blocks_stop_being_highlighted() {
        let mut block = CodeBlock::new("rust").expect("rust");
        for _ in 0..MAX_BLOCK_LINES {
            assert!(!block.line("let a = 1;").is_empty());
        }
        assert!(block.line("let a = 1;").is_empty());
        assert!(CodeBlock::new("text").is_none());
    }

    /// `cargo test --release -p ertangle-tui transcript_timing -- --ignored --nocapture`
    #[test]
    #[ignore = "timing report"]
    fn transcript_timing() {
        let filter = crate::app::TranscriptFilter::default();
        let theme = crate::theme::Theme::default();
        ertangle_core::highlight::warm();
        for tag in ["text", "rust"] {
            let lines: Vec<String> = (0..150)
                .flat_map(|block| {
                    let mut out = vec![format!("Change {block}:"), format!("```{tag}")];
                    out.extend((0..15).map(|i| {
                        format!("    let value_{block}_{i} = compute({i}, \"name\"); // step")
                    }));
                    out.push("```".to_string());
                    out
                })
                .collect();
            for pass in ["first", "again"] {
                let start = std::time::Instant::now();
                let out = crate::draw::render_transcript_slice(
                    lines.iter(),
                    false,
                    &filter,
                    &[],
                    100,
                    0,
                    &theme,
                );
                println!(
                    "{tag} {pass}: {} rows in {:?}",
                    out.0.len(),
                    start.elapsed()
                );
            }
        }
    }
}
