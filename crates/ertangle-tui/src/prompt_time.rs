//! When each prompt was sent and how long its turn took, at the right edge of its first row.
//!
//! The rows of the transcript only keep room for it and remember which prompt they show. The text
//! is drawn on top each frame, so it is never part of what is cached, searched or copied, and a
//! duration appears without laying the transcript out again.

use std::collections::{HashMap, VecDeque};

use ertangle_core::PromptLog;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::markdown::WrapRowMeta;

/// Blank columns kept before the time.
const GAP: usize = 2;
/// Columns of ` · ` and the longest duration (`99h59m`).
const DURATION_ROOM: usize = 3 + 6;
/// Fewest columns left for the prompt on its first row; a pane narrower than that drops the
/// duration first, then the time.
const MIN_TEXT: usize = 24;

/// The time kept room for on the first row of a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// Number of the prompt's line in its [`PromptLog`].
    pub(crate) line: u64,
    /// Columns at the right that the text of the row stays out of.
    pub(crate) reserve: usize,
    with_duration: bool,
}

/// The stamps of the prompts in a slice of a transcript, by the address of their line.
#[derive(Default)]
pub(crate) struct Stamps(HashMap<usize, Stamp>);

impl Stamps {
    /// The stamp of `line`, which has to be a line of the transcript itself and not a copy.
    pub(crate) fn of(&self, line: &str) -> Option<Stamp> {
        self.0.get(&(line.as_ptr() as usize)).copied()
    }

    fn set(&mut self, line: &str, stamp: Stamp) {
        self.0.insert(line.as_ptr() as usize, stamp);
    }

    /// `line` after `rename`, which may copy it; the copy keeps the stamp.
    pub(crate) fn keep<'a>(
        &self,
        into: &mut Self,
        line: std::borrow::Cow<'a, str>,
        rename: impl FnOnce(std::borrow::Cow<'a, str>) -> std::borrow::Cow<'a, str>,
    ) -> std::borrow::Cow<'a, str> {
        let stamp = self.of(&line);
        let line = rename(line);
        if let Some(stamp) = stamp {
            into.set(&line, stamp);
        }
        line
    }

    /// The stamps for the lines of `buf` from `from` on, laid out in `width` columns, `room` of
    /// which the bar leaves for the text.
    pub(crate) fn new(
        buf: &VecDeque<String>,
        from: usize,
        log: Option<&PromptLog>,
        room: usize,
        now_ms: u64,
    ) -> Self {
        let Some(log) = log else {
            return Self::default();
        };
        let today = today(now_ms);
        let first = log.dropped.saturating_add(from as u64);
        let start = log.entries.partition_point(|e| e.line < first);
        let map = log
            .entries
            .range(start..)
            .filter_map(|entry| {
                let at = usize::try_from(entry.line.checked_sub(log.dropped)?).ok()?;
                let line = buf.get(at)?;
                let time = clock(entry.sent_ms, today?)?.width();
                let fits = |reserve: usize| room >= reserve.saturating_add(MIN_TEXT);
                let short = GAP.saturating_add(time);
                let long = short.saturating_add(DURATION_ROOM);
                let (reserve, with_duration) = if entry.starts_turn && fits(long) {
                    (long, true)
                } else if fits(short) {
                    (short, false)
                } else {
                    return None;
                };
                let stamp = Stamp {
                    line: entry.line,
                    reserve,
                    with_duration,
                };
                Some((line.as_ptr() as usize, stamp))
            })
            .collect();
        Self(map)
    }
}

fn zoned(ms: u64) -> Option<ZonedDateTime> {
    let at = Timestamp::from_millisecond(i64::try_from(ms).ok()?).ok()?;
    Some(at.to_zoned_datetime(TimeZone::system()))
}

/// The local date at `now_ms`. The room kept for a time depends on it.
pub(crate) fn today(now_ms: u64) -> Option<Date> {
    zoned(now_ms).map(|at| at.date())
}

/// `14:32` for a time today, `12/30 14:32` for another day.
fn clock(at_ms: u64, today: Date) -> Option<String> {
    Some(clock_in(&zoned(at_ms)?, today))
}

fn clock_in(at: &ZonedDateTime, today: Date) -> String {
    let format = if at.date() == today {
        "%H:%M"
    } else {
        "%m/%d %H:%M"
    };
    at.strftime(format).to_string()
}

/// `48s`, `3m12s` or `1h05m`; `None` under one second.
fn duration(ms: u64) -> Option<String> {
    let secs = ms / 1000;
    let (mins, hours) = (secs / 60, secs / 3600);
    Some(match secs {
        0 => return None,
        1..60 => format!("{secs}s"),
        60..3600 => format!("{mins}m{:02}s", secs % 60),
        _ => format!("{}h{:02}m", hours.min(99), mins % 60),
    })
}

/// `line` with its time at the right edge of `width` columns; `None` when it has none to show.
pub(crate) fn paint(
    line: &Line<'static>,
    meta: Option<&WrapRowMeta>,
    log: Option<&PromptLog>,
    width: usize,
    now_ms: u64,
    style: Style,
) -> Option<Line<'static>> {
    let stamp = meta?.stamp?;
    let entry = log?.get(stamp.line)?;
    let mut text = clock(entry.sent_ms, today(now_ms)?)?;
    let took = entry
        .took_ms
        .filter(|_| stamp.with_duration)
        .and_then(duration);
    if let Some(took) = took {
        text.push_str(" · ");
        text.push_str(&took);
    }
    let pad = width
        .checked_sub(line.width())?
        .checked_sub(text.width())
        .filter(|pad| *pad > 0)?;
    let mut line = line.clone();
    line.spans.push(Span::raw(" ".repeat(pad)));
    line.spans.push(Span::styled(text, style));
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_short_and_skip_under_a_second() {
        assert_eq!(duration(999), None);
        assert_eq!(duration(48_900).as_deref(), Some("48s"));
        assert_eq!(duration(192_000).as_deref(), Some("3m12s"));
        assert_eq!(duration(185_000).as_deref(), Some("3m05s"));
        assert_eq!(duration(3_900_000).as_deref(), Some("1h05m"));
        assert_eq!(duration(u64::MAX).map(|d| d.len() <= 6), Some(true));
    }

    #[test]
    fn another_day_has_its_date_and_never_a_year() {
        let at: Timestamp = "2026-12-30T14:32:00Z".parse().expect("time");
        let at = at.to_zoned_datetime(TimeZone::UTC);
        assert_eq!(clock_in(&at, at.date()), "14:32");
        let next = at.date().tomorrow().expect("date");
        assert_eq!(clock_in(&at, next), "12/30 14:32");
    }
}
