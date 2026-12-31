//! Session titles: a short summary shown in place of a generated label.
//!
//! The first meaningful prompt typed by a person gives a title at once from its first line. Agents
//! that can name a conversation (Claude, some ACP agents, Codex) replace it when they answer.

use std::sync::Arc;

use ertangle_core::{Event, Session, SessionStatus};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::paths::config_dir;
use crate::{config, lock, Shared};

/// Display columns a title is clipped to.
const TITLE_WIDTH: usize = 40;
/// Shorter prompts (`ok`, `好`, `continue`) say nothing about the session.
const MIN_PROMPT_WIDTH: usize = 10;
/// Characters of the prompt sent to the agent to be summarized.
const MAX_DESCRIPTION: usize = 2000;

/// The first line with text, without markdown marks or control characters.
fn first_line(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line: String = line
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .filter(|c| !matches!(c, '`' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'))
            .collect();
        let line = line.replace("**", "").replace("__", "");
        let line = line
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '#' | '>' | '*' | '-'));
        let words: Vec<&str> = line.split_whitespace().collect();
        (!words.is_empty()).then(|| words.join(" "))
    })
}

/// Display columns a prompt suggestion is clipped to.
const SUGGESTION_WIDTH: usize = 120;

/// `text` as a one-line prompt suggestion, or `None` when nothing is left of it.
pub(crate) fn clean_suggestion(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .filter(|c| {
            !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then(|| clip(&line, SUGGESTION_WIDTH))
}

/// Clips to `max` columns, at a space when one is not too far back.
fn clip(line: &str, max: usize) -> String {
    if line.width() <= max {
        return line.to_string();
    }
    let mut width = 0;
    let mut kept = String::new();
    let mut at_boundary = false;
    for c in line.chars() {
        width += c.width().unwrap_or(0);
        // One column is left for the ellipsis.
        if width >= max {
            at_boundary = c == ' ';
            break;
        }
        kept.push(c);
    }
    if !at_boundary {
        if let Some((head, _)) = kept.rsplit_once(' ') {
            // CJK text has few spaces; do not give up most of the title for one.
            if head.width() >= max / 2 {
                kept.truncate(head.len());
            }
        }
    }
    format!("{}…", kept.trim_end())
}

/// `text` as a title, or `None` when nothing is left of it.
pub(crate) fn clean(text: &str) -> Option<String> {
    first_line(text).map(|line| clip(&line, TITLE_WIDTH))
}

/// The title a prompt gives by itself; `None` for commands and prompts too short to say anything.
fn from_prompt(text: &str) -> Option<String> {
    let text = text.trim();
    let is_command = text.starts_with('!')
        || text.strip_prefix('/').is_some_and(|rest| {
            rest.split_whitespace()
                .next()
                .is_some_and(|name| !name.contains('/'))
        });
    if is_command {
        return None;
    }
    let line = first_line(text)?;
    (line.width() >= MIN_PROMPT_WIDTH).then(|| clip(&line, TITLE_WIDTH))
}

impl Shared {
    fn is_auto_title_on(&self) -> bool {
        config::Config::load(&config_dir(), &self.default_cwd())
            .sessions
            .auto_title()
    }

    pub(crate) fn session_snapshot(&self, sid: &str) -> Option<Session> {
        lock(&self.inner).state.sessions.get(sid).cloned()
    }

    /// Titles an unnamed session after a prompt a person typed, and asks the agent for a better one.
    pub(crate) fn title_from_prompt(self: &Arc<Self>, sid: &str, prompt: &str) {
        let Some(title) = from_prompt(prompt) else {
            return;
        };
        let wants_title = self
            .session_snapshot(sid)
            .is_some_and(|s| s.title.is_none() && s.has_generated_label());
        if !wants_title || !self.is_auto_title_on() {
            return;
        }
        self.emit(Event::SessionTitle {
            session: sid.to_string(),
            title,
        });
        if let Some((_, ctl)) = self.control(sid) {
            let description: String = prompt.chars().take(MAX_DESCRIPTION).collect();
            if let Err(e) = ctl.request_title(&description) {
                // The title from the prompt stays; the turn is not affected.
                tracing::debug!("title request failed: {e}");
            }
        }
    }

    /// The event for a suggestion the agent sent. Dropped for spawned sessions, when turned off,
    /// and when a new turn has already started.
    pub(crate) fn agent_suggestion(&self, sid: &str, text: &str) -> Option<Event> {
        let text = clean_suggestion(text)?;
        let session = self.session_snapshot(sid)?;
        let is_wanted = session.parent.is_none()
            && session.remote_parent.is_none()
            && session.status != SessionStatus::Busy;
        let is_on = config::Config::load(&config_dir(), &self.default_cwd())
            .sessions
            .prompt_suggestions();
        (is_wanted && is_on).then(|| Event::PromptSuggestion {
            session: sid.to_string(),
            text: Some(text),
        })
    }

    /// The event for a title the agent sent, unless the session has a name of its own by now.
    pub(crate) fn agent_title(&self, sid: &str, title: &str) -> Option<Event> {
        let title = clean(title)?;
        let session = self.session_snapshot(sid)?;
        let is_news = session.has_generated_label() && session.title.as_deref() != Some(&title);
        (is_news && self.is_auto_title_on()).then(|| Event::SessionTitle {
            session: sid.to_string(),
            title,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_become_one_clean_line() {
        assert_eq!(
            clean_suggestion(" run\u{200b} the\n\ttests\u{7} ").as_deref(),
            Some("run the tests")
        );
        assert_eq!(clean_suggestion(" \u{feff}\n "), None);
        let long = clean_suggestion(&"word ".repeat(60)).unwrap_or_default();
        assert!(
            long.width() <= SUGGESTION_WIDTH && long.ends_with('…'),
            "{long}"
        );
    }

    #[test]
    fn prompts_that_say_nothing_give_no_title() {
        for prompt in [
            "",
            "   \n",
            "ok",
            "好",
            "continue",
            "繼續",
            "/compact keep the plan",
            "! cargo test --all",
            "!! git status --short",
            "```",
        ] {
            assert_eq!(from_prompt(prompt), None, "{prompt:?}");
        }
    }

    #[test]
    fn titles_are_on_unless_turned_off() {
        let on = config::Config::default().sessions.auto_title();
        let off: config::SessionsCfg = toml::from_str("auto_title = false").unwrap();
        assert!(on);
        assert!(!off.auto_title());
    }

    #[test]
    fn a_path_is_not_a_command() {
        assert_eq!(
            from_prompt("/tmp/x.log 裡的錯誤是什麼").as_deref(),
            Some("/tmp/x.log 裡的錯誤是什麼")
        );
    }

    #[test]
    fn the_first_line_is_cleaned() {
        assert_eq!(
            clean("\n## **Fix** the `login`\tflow\u{7}\nmore").as_deref(),
            Some("Fix the login flow")
        );
        assert_eq!(clean("- \u{202e}  "), None);
    }

    #[test]
    fn long_titles_are_clipped_by_width_at_a_word() {
        let english = clean("please refactor the session handling so that it is easier").unwrap();
        assert_eq!(english, "please refactor the session handling so…");
        let cjk = clean(&"標題".repeat(30)).unwrap();
        assert_eq!(cjk, format!("{}標…", "標題".repeat(9)));
        assert!(cjk.width() <= TITLE_WIDTH);
    }
}
