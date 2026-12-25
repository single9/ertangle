//! What the TUI says about a session waiting for its quota. The daemon sends only epoch
//! milliseconds, so times show in the clock of the machine the TUI runs on.

use ertangle_core::{now_millis, Quota, Session};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use tr::tr;

use crate::app::App;

/// Waits longer than this show their date even when it is today.
const DATED_AFTER_MS: u64 = 6 * 60 * 60 * 1000;

/// `HH:MM`, with the date when `is_dated` or it is not today.
fn clock(at: &ZonedDateTime, now: &ZonedDateTime, is_dated: bool) -> String {
    let format = if !is_dated && at.date() == now.date() {
        "%H:%M"
    } else {
        "%m/%d %H:%M"
    };
    at.strftime(format).to_string()
}

/// `at_ms` in local time.
pub(crate) fn local_time(at_ms: u64, now_ms: u64) -> Option<String> {
    let zone = TimeZone::system();
    let local = |ms: u64| {
        let at = Timestamp::from_millisecond(i64::try_from(ms).ok()?).ok()?;
        Some(at.to_zoned_datetime(zone.clone()))
    };
    let is_dated = at_ms.saturating_sub(now_ms) > DATED_AFTER_MS;
    Some(clock(&local(at_ms)?, &local(now_ms)?, is_dated))
}

/// The note of a waiting session; `None` when it is not waiting.
fn waiting_note(s: &Session, quota: Option<&Quota>, now_ms: u64) -> Option<String> {
    let eta = s.quota_resume_eta(quota, now_ms)?;
    let time = local_time(eta.at_ms, now_ms)?;
    Some(if eta.is_reset_known {
        tr!(
            "額度用完，預計 {time} 自動接續 (resume_after_quota)",
            time = time
        )
    } else {
        tr!("額度用完，{time} 再試 (resume_after_quota)", time = time)
    })
}

/// The note to show for `s`: its own, or for a waiting session when it resumes.
pub(crate) fn session_note(app: &App, s: &Session) -> Option<String> {
    let state = std::iter::once(&app.state)
        .chain(app.hosts.values().map(|h| &h.state))
        .find(|state| state.sessions.contains_key(&s.id))
        .unwrap_or(&app.state);
    waiting_note(s, state.quotas.get(s.kind.id()), now_millis())
        .or_else(|| s.status_note.clone())
        .filter(|n| !n.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_shows_its_date_only_when_not_today_or_asked() {
        let at = |s: &str| {
            let at: Timestamp = s.parse().expect("time");
            at.to_zoned_datetime(TimeZone::UTC)
        };
        let now = at("2026-01-02T03:00:00+00:00");
        let today = at("2026-01-02T05:00:00+00:00");
        assert_eq!(clock(&today, &now, false), "05:00");
        assert_eq!(clock(&today, &now, true), "01/02 05:00");
        let tomorrow = at("2026-01-03T05:00:00+00:00");
        assert_eq!(clock(&tomorrow, &now, false), "01/03 05:00");
    }

    #[test]
    fn a_waiting_session_says_when_it_is_tried_again() {
        let mut s: Session = serde_json::from_value(serde_json::json!({
            "id": "s1", "kind": "claude_code", "label": "w", "cwd": "/tmp", "branch": null,
            "role": "worker", "status": "failed", "model": null,
            "cost": ertangle_core::Cost::default(), "parent": null, "created_ms": 1,
            "transport": "acp", "quota_wait": { "since_ms": 0 },
        }))
        .expect("session");
        let note = waiting_note(&s, None, 0).expect("waiting");
        assert!(note.contains("resume_after_quota"), "{note}");
        s.quota_wait = None;
        assert_eq!(waiting_note(&s, None, 0), None);
    }
}
