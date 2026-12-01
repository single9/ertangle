//! Filter terminal response sequences that leak into input.
//!
//! Terminals occasionally send responses such as Device Attributes (e.g. Secondary DA `ESC [ > 64;2500;0 c`),
//! triggered by queries from other programs or SSH latency. crossterm 0.29 does not recognize CSI starting with `ESC [ >`,
//! so the leftover bytes turn into character key events typed into the filter or input box.
//! Because these responses arrive in a single read, we drop contiguous character runs within the same ready batch that look like responses.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Character key (only Shift allowed); returns `None` for other keys.
fn plain_char(ev: &Event) -> Option<char> {
    match ev {
        Event::Key(KeyEvent {
            code: KeyCode::Char(c),
            modifiers,
            kind: KeyEventKind::Press,
            ..
        }) if (*modifiers - KeyModifiers::SHIFT).is_empty() => Some(*c),
        _ => None,
    }
}

fn is_plain_esc(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Key(KeyEvent {
            code: KeyCode::Esc,
            modifiers,
            kind: KeyEventKind::Press,
            ..
        }) if modifiers.is_empty()
    )
}

/// Whether the string is a leftover Device Attributes response: `[>64;2500;0c`, `>1;10;0c`, `64;2500;0c`, `[?62;22c`, etc.
/// Requires at least two `;`-separated numeric fields to avoid swallowing normal input.
pub(crate) fn is_device_attributes_reply(s: &str) -> bool {
    let s = s.strip_prefix('[').unwrap_or(s);
    let s = s
        .strip_prefix(|c| matches!(c, '>' | '?' | '='))
        .unwrap_or(s);
    let Some(body) = s.strip_suffix('c') else {
        return false;
    };
    let fields: Vec<&str> = body.split(';').collect();
    fields.len() >= 2
        && fields
            .iter()
            .all(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// Strip terminal responses from a single event batch: drop contiguous character keys matching the response format,
/// along with an immediately preceding standalone `Esc` (produced when the response ESC arrives separately from the rest).
pub(crate) fn strip_terminal_replies(events: Vec<Event>) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut i = 0;
    while i < events.len() {
        let Some(ev) = events.get(i) else { break };
        if plain_char(ev).is_none() {
            out.push(ev.clone());
            i += 1;
            continue;
        }
        let end = events
            .get(i..)
            .and_then(|slice| slice.iter().position(|e| plain_char(e).is_none()))
            .map_or(events.len(), |n| i + n);
        let slice = events.get(i..end).unwrap_or(&[]);
        let run: String = slice.iter().filter_map(plain_char).collect();
        if is_device_attributes_reply(&run) {
            if out.last().is_some_and(is_plain_esc) {
                out.pop();
            }
        } else {
            out.extend(slice.iter().cloned());
        }
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<Event> {
        s.chars()
            .map(|c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)))
            .collect()
    }

    fn esc() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
    }

    fn typed(events: &[Event]) -> String {
        events.iter().filter_map(plain_char).collect()
    }

    #[test]
    fn recognizes_device_attributes_replies() {
        for s in [
            "[>64;2500;0c",
            ">64;2500;0c",
            "64;2500;0c",
            "[?62;22c",
            ">1;10;0c",
        ] {
            assert!(is_device_attributes_reply(s), "{s}");
        }
    }

    #[test]
    fn keeps_ordinary_text() {
        for s in [
            "abc",
            "2c",
            "[c",
            "1;c",
            ";2c",
            "64;2500;0",
            "a;b;c",
            "gemini-4c",
        ] {
            assert!(!is_device_attributes_reply(s), "{s}");
        }
    }

    #[test]
    fn drops_reply_and_leading_esc() {
        let mut evs = vec![esc()];
        evs.extend(chars("[>64;2500;0c"));
        let out = strip_terminal_replies(evs);
        assert!(out.is_empty(), "left {} events", out.len());
    }

    #[test]
    fn keeps_esc_without_reply() {
        let mut evs = vec![esc()];
        evs.extend(chars("hi"));
        let out = strip_terminal_replies(evs);
        assert_eq!(out.len(), 3);
        assert!(is_plain_esc(&out[0]));
    }

    #[test]
    fn keeps_typed_text_around_non_char_events() {
        let mut evs = chars("gem");
        evs.push(Event::FocusGained);
        evs.extend(chars("64;2500;0c"));
        evs.push(Event::FocusLost);
        evs.extend(chars("ini"));
        let out = strip_terminal_replies(evs);
        assert_eq!(typed(&out), "gemini");
        assert_eq!(out.len(), 8);
    }
}
