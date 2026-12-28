//! Unsent text of the input box, kept with the session it was typed for.
//!
//! The box shows one draft at a time. [`sync`] swaps it whenever another session got selected, so
//! none of the many places that change the selection has to care.

use crate::app::{truncate_width, App, Mode};
use ertangle_core::SessionId;
use std::collections::HashMap;
use tr::tr;

/// Widest session title in the status line.
const TITLE_WIDTH: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Draft {
    text: String,
    cursor: usize,
    /// `Mode::Prompt` or `Mode::Message`.
    mode: Mode,
}

impl Draft {
    /// Nothing worth keeping: empty, or only what a key or menu entry typed.
    fn is_blank(&self) -> bool {
        matches!(self.text.trim(), "" | "!" | "@")
    }

    fn is_shell(&self) -> bool {
        self.text.trim_start().starts_with('!')
    }
}

/// The drafts that are not in the input box, by session. `None` is the text typed while there was
/// no session.
#[derive(Debug, Default)]
pub(crate) struct Drafts {
    kept: HashMap<Option<SessionId>, Draft>,
    /// Session whose draft is in the box; the outer `None` when the box holds no draft.
    owner: Option<Option<SessionId>>,
}

impl Drafts {
    pub(crate) fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    /// Text waiting outside the input box for `session`.
    pub(crate) fn text_of(&self, session: &str) -> Option<&str> {
        self.kept
            .get(&Some(session.to_string()))
            .map(|d| d.text.as_str())
    }
}

/// Open the input box in `mode` with the draft of the selected session.
pub(crate) fn open(app: &mut App, mode: Mode) {
    let session = app.selected_id();
    load(app, &session);
    app.mode = mode;
    app.drafts.owner = Some(session);
}

/// Open the input box for a shell line. A draft of the session stays where it is.
pub(crate) fn open_shell(app: &mut App) {
    app.drafts.owner = Some(app.selected_id());
    app.mode = Mode::Prompt;
    app.input = "!".into();
    app.input_cursor = 1;
    app.input_sel = None;
}

/// Leave the input box and keep its text for the session it was typed for.
pub(crate) fn leave(app: &mut App) {
    let owner = match app.drafts.owner.take() {
        Some(owner) => owner,
        None => app.selected_id(),
    };
    let mode = app.mode;
    app.mode = Mode::Normal;
    if stash(app, owner, mode) {
        app.status = tr!("草稿已保留，按 {keys} 繼續", keys = app.input_key_hint());
        rehome(app);
    }
}

/// Add `text` to the draft of `session`, on a new line when there already is one.
pub(crate) fn add(app: &mut App, session: Option<SessionId>, text: String) {
    let draft = Draft {
        cursor: text.chars().count(),
        text,
        mode: Mode::Prompt,
    };
    keep(app, session, draft);
}

/// Bring the input box in line with the selection. Runs after every event and every batch of
/// daemon frames.
pub(crate) fn sync(app: &mut App) {
    match app.mode {
        Mode::Prompt | Mode::Message => {}
        // A list opened from the box may put its text back.
        Mode::Pick => return rehome(app),
        _ => {
            app.drafts.owner = None;
            return rehome(app);
        }
    }
    let selected = app.selected_id();
    let previous = app.drafts.owner.replace(selected.clone());
    let owner = match previous {
        Some(owner) if owner != selected => owner,
        _ => return rehome(app),
    };
    // Text typed before there was a session goes along with the first one.
    if owner.is_none() && !app.drafts.kept.contains_key(&selected) {
        return rehome(app);
    }
    let mode = app.mode;
    let title = owner.as_deref().and_then(|id| title_of(app, id));
    if stash(app, owner, mode) {
        app.status = match title {
            Some(title) => tr!("草稿留在 {title}", title = title),
            None => tr!("草稿已保留"),
        };
    }
    rehome(app);
    load(app, &selected);
}

/// Take the text out of the input box and keep it for `owner`. Returns whether there was any.
fn stash(app: &mut App, owner: Option<SessionId>, mode: Mode) -> bool {
    let draft = Draft {
        text: std::mem::take(&mut app.input),
        cursor: std::mem::take(&mut app.input_cursor),
        mode,
    };
    app.input_sel = None;
    app.prompt_history.reset();
    if draft.is_blank() {
        return false;
    }
    keep(app, owner, draft);
    true
}

/// Put the draft of `session` into the input box, or the text typed without a session.
fn load(app: &mut App, session: &Option<SessionId>) {
    app.input_sel = None;
    app.prompt_history.reset();
    let kept = &mut app.drafts.kept;
    match kept.remove(session).or_else(|| kept.remove(&None)) {
        Some(draft) => {
            app.input = draft.text;
            app.input_cursor = draft.cursor;
            app.mode = draft.mode;
        }
        None => {
            app.input.clear();
            app.input_cursor = 0;
        }
    }
}

fn keep(app: &mut App, session: Option<SessionId>, new: Draft) {
    let merged = match app.drafts.kept.remove(&session) {
        None => new,
        // Joined with a shell line, a prompt would be run by the shell. The history keeps the
        // one that has to go.
        Some(old) if old.is_shell() || new.is_shell() => {
            let (stays, goes) = if new.is_shell() && !old.is_shell() {
                (old, new)
            } else {
                (new, old)
            };
            app.prompt_history.push(&goes.text);
            stays
        }
        Some(old) => {
            let text = format!("{}\n{}", old.text.trim_end(), new.text);
            Draft {
                cursor: text.chars().count(),
                text,
                mode: new.mode,
            }
        }
    };
    app.drafts.kept.insert(session, merged);
}

/// Move the drafts of sessions that were handed off to their successor, and those of removed
/// sessions to the prompt history.
fn rehome(app: &mut App) {
    let moves: Vec<(SessionId, Option<SessionId>)> = app
        .drafts
        .kept
        .keys()
        .flatten()
        .map(|id| (id.clone(), home_of(app, id)))
        .filter(|(id, home)| home.as_ref() != Some(id))
        .collect();
    for (from, home) in moves {
        let Some(draft) = app.drafts.kept.remove(&Some(from)) else {
            continue;
        };
        match home {
            Some(home) => {
                let title = title_of(app, &home).unwrap_or_default();
                keep(app, Some(home), draft);
                app.status = tr!("草稿已移到接手的 {title}", title = title);
            }
            None => {
                app.prompt_history.push(&draft.text);
                app.status = tr!("Session 已移除，草稿在輸入紀錄 (輸入時按 ↑ 取回)");
            }
        }
    }
}

/// Session that the draft of `id` belongs to now; `None` when it is gone.
fn home_of(app: &App, id: &SessionId) -> Option<SessionId> {
    let states = app.host_states();
    let found = states
        .iter()
        .find_map(|(_, st)| st.sessions.get(id).map(|s| (st, s)));
    let Some((state, session)) = found else {
        // A worker on a host that is not connected yet is only a row in the list.
        return app.session_ids().contains(id).then(|| id.clone());
    };
    if session.status.is_live() {
        return Some(id.clone());
    }
    let successor = state.successor_of(id);
    let is_live = |s: &ertangle_core::Session| s.status.is_live();
    if state.sessions.get(&successor).is_some_and(is_live) {
        Some(successor)
    } else {
        Some(id.clone())
    }
}

fn title_of(app: &App, id: &str) -> Option<String> {
    app.host_states()
        .iter()
        .find_map(|(_, st)| st.sessions.get(id))
        .map(|s| truncate_width(&crate::redirect::session_title(app, s), TITLE_WIDTH))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handle_event;
    use crate::hosts::HostRouter;
    use crate::tests::{add_session, pair_writer, render_size, sample_app, sent_requests};
    use crossterm::event::{
        Event as CtEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ertangle_core::{Event, Record, SessionStatus, Target};
    use ertangle_protocol::{Frame, Request};

    /// `ses_test` (`worker`, selected), `ses_b` (`second`) and `ses_c` (`third`).
    fn app3() -> App {
        let mut app = sample_app(&["hi"]);
        add_session(&mut app, "ses_b", "second", 2);
        add_session(&mut app, "ses_c", "third", 3);
        select(&mut app, "ses_test");
        app
    }

    fn select(app: &mut App, id: &str) {
        app.selected = row_of(app, id);
    }

    fn row_of(app: &App, id: &str) -> usize {
        let ids = app.session_ids();
        ids.iter().position(|s| s == id).expect("listed")
    }

    fn selected(app: &App) -> String {
        app.selected_id().expect("a selected session")
    }

    fn press(app: &mut App, w: &mut HostRouter, code: KeyCode, modifiers: KeyModifiers) {
        handle_event(app, w, CtEvent::Key(KeyEvent::new(code, modifiers))).unwrap();
    }

    fn key(app: &mut App, w: &mut HostRouter, code: KeyCode) {
        press(app, w, code, KeyModifiers::NONE);
    }

    fn type_text(app: &mut App, w: &mut HostRouter, text: &str) {
        for c in text.chars() {
            key(app, w, KeyCode::Char(c));
        }
    }

    fn mouse(app: &mut App, w: &mut HostRouter, kind: MouseEventKind, column: u16, row: u16) {
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        handle_event(app, w, CtEvent::Mouse(event)).unwrap();
    }

    /// Click the row of `id` in the session list.
    fn click(app: &mut App, w: &mut HostRouter, id: &str) {
        render_size(app, 140, 30);
        let list = crate::draw::sessions_list_area(app.sessions_area);
        let row = list.y + u16::try_from(row_of(app, id)).unwrap();
        let kind = MouseEventKind::Down(MouseButton::Left);
        mouse(app, w, kind, list.x + 2, row);
        assert_eq!(selected(app), id);
    }

    /// What the daemon sends, followed by the sync of the event loop.
    fn daemon(app: &mut App, event: Event) {
        let record = Box::new(Record {
            seq: 1,
            ts: 1,
            event,
        });
        app.apply_host_frame("local", Frame::Record { record });
        sync(app);
    }

    fn remove(app: &mut App, id: &str) {
        daemon(app, Event::SessionRemoved { session: id.into() });
    }

    #[test]
    fn a_click_leaves_the_draft_with_its_session_and_brings_it_back() {
        let mut app = app3();
        let (mut w, peer) = pair_writer();
        key(&mut app, &mut w, KeyCode::Char('i'));
        type_text(&mut app, &mut w, "for worker");
        key(&mut app, &mut w, KeyCode::Home);
        click(&mut app, &mut w, "ses_b");
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, ""));
        assert!(app.status.contains("worker"), "{}", app.status);

        // Keys go on as text, and `Enter` sends only what was typed here.
        type_text(&mut app, &mut w, "xK");
        key(&mut app, &mut w, KeyCode::Enter);
        let sent = sent_requests(&peer);
        assert!(
            matches!(sent.as_slice(), [Request::Prompt { session, text, .. }]
                if session == "ses_b" && text == "xK"),
            "{sent:?}"
        );

        click(&mut app, &mut w, "ses_test");
        assert_eq!((app.mode, app.input.as_str()), (Mode::Normal, ""));
        key(&mut app, &mut w, KeyCode::Char('i'));
        assert_eq!((app.input.as_str(), app.input_cursor), ("for worker", 0));
        assert!(app.drafts.is_empty());
    }

    #[test]
    fn the_wheel_over_the_list_swaps_the_drafts() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        let first = app.session_ids().first().cloned().unwrap();
        select(&mut app, &first);
        app.start_prompt();
        type_text(&mut app, &mut w, "one");
        render_size(&mut app, 140, 30);
        let area = app.sessions_area;
        let (x, y) = (area.x + 2, area.y + 2);
        mouse(&mut app, &mut w, MouseEventKind::ScrollDown, x, y);
        assert_ne!(selected(&app), first);
        assert_eq!(app.input, "");
        type_text(&mut app, &mut w, "two");
        mouse(&mut app, &mut w, MouseEventKind::ScrollUp, x, y);
        assert_eq!((selected(&app), app.input.as_str()), (first, "one"));
        mouse(&mut app, &mut w, MouseEventKind::ScrollDown, x, y);
        assert_eq!(app.input, "two");
    }

    #[test]
    fn esc_keeps_the_draft_and_shows_it_until_it_is_deleted() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        key(&mut app, &mut w, KeyCode::Char('i'));
        type_text(&mut app, &mut w, "half a thought");
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!((app.mode, app.input.as_str()), (Mode::Normal, ""));
        assert!(app.status.contains("草稿已保留"), "{}", app.status);
        let (_, screen) = render_size(&mut app, 140, 30);
        assert!(screen.contains("half a thought"), "{screen}");
        assert!(screen.contains('✎'), "{screen}");

        key(&mut app, &mut w, KeyCode::Char('i'));
        assert_eq!(app.input, "half a thought");
        press(&mut app, &mut w, KeyCode::Char('u'), KeyModifiers::CONTROL);
        key(&mut app, &mut w, KeyCode::Esc);
        assert!(app.drafts.is_empty());
        let (_, screen) = render_size(&mut app, 140, 30);
        assert!(!screen.contains('✎'), "{screen}");
    }

    #[test]
    fn a_message_draft_stays_a_message() {
        let mut app = app3();
        let (mut w, peer) = pair_writer();
        key(&mut app, &mut w, KeyCode::Char('m'));
        type_text(&mut app, &mut w, "note");
        click(&mut app, &mut w, "ses_b");
        key(&mut app, &mut w, KeyCode::Esc);
        key(&mut app, &mut w, KeyCode::Char('i'));
        click(&mut app, &mut w, "ses_test");
        assert_eq!((app.mode, app.input.as_str()), (Mode::Message, "note"));
        key(&mut app, &mut w, KeyCode::Enter);
        let sent = sent_requests(&peer);
        assert!(
            matches!(sent.as_slice(), [Request::BusSend { to: Target::Direct(id), .. }]
                if id == "ses_test"),
            "{sent:?}"
        );
    }

    #[test]
    fn the_draft_of_a_removed_session_goes_to_the_history() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.start_prompt();
        type_text(&mut app, &mut w, "orphan");
        remove(&mut app, "ses_test");
        assert_ne!(selected(&app), "ses_test");
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, ""));
        assert!(app.status.contains("已移除"), "{}", app.status);
        key(&mut app, &mut w, KeyCode::Up);
        assert_eq!(app.input, "orphan");

        // Also when it was not in the box.
        app.input = "later".into();
        key(&mut app, &mut w, KeyCode::Esc);
        assert!(!app.drafts.is_empty());
        let id = selected(&app);
        remove(&mut app, &id);
        assert!(app.drafts.is_empty());
        assert_eq!(app.prompt_history.newest_first().next(), Some("later"));
    }

    #[test]
    fn a_session_that_takes_the_focus_does_not_take_the_text() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.start_prompt();
        type_text(&mut app, &mut w, "typing");
        app.select_or_pend("ses_new");
        let mut session = app.state.sessions["ses_test"].clone();
        session.id = "ses_new".into();
        session.label = "fresh".into();
        daemon(&mut app, Event::SessionStarted { session });
        assert_eq!(
            (selected(&app).as_str(), app.input.as_str()),
            ("ses_new", "")
        );
        assert_eq!(app.drafts.text_of("ses_test"), Some("typing"));
        assert!(app.status.contains("worker"), "{}", app.status);
    }

    #[test]
    fn a_handed_off_session_passes_its_draft_on() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        select(&mut app, "ses_b");
        app.start_prompt();
        type_text(&mut app, &mut w, "continue");
        key(&mut app, &mut w, KeyCode::Esc);
        let handoff = Event::SessionHandedOff {
            from: "ses_b".into(),
            to: "ses_c".into(),
        };
        daemon(&mut app, handoff);
        assert_eq!(app.drafts.text_of("ses_b"), Some("continue"), "still live");
        let ended = Event::SessionStatus {
            session: "ses_b".into(),
            status: SessionStatus::Exited,
        };
        daemon(&mut app, ended);
        assert_eq!(app.drafts.text_of("ses_b"), None);
        assert_eq!(app.drafts.text_of("ses_c"), Some("continue"));
        assert!(app.status.contains("third"), "{}", app.status);
    }

    #[test]
    fn a_shell_line_never_replaces_a_draft() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.start_prompt();
        type_text(&mut app, &mut w, "draft");
        key(&mut app, &mut w, KeyCode::Esc);
        key(&mut app, &mut w, KeyCode::Char('!'));
        assert_eq!(app.input, "!");
        type_text(&mut app, &mut w, "ls");
        click(&mut app, &mut w, "ses_b");
        assert_eq!(app.drafts.text_of("ses_test"), Some("draft"));
        assert_eq!(app.prompt_history.newest_first().next(), Some("!ls"));

        // Without a draft it is one; a prompt takes its place rather than joining the command.
        key(&mut app, &mut w, KeyCode::Esc);
        key(&mut app, &mut w, KeyCode::Char('!'));
        type_text(&mut app, &mut w, "pwd");
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!(app.drafts.text_of("ses_b"), Some("!pwd"));
        add(&mut app, Some("ses_b".into()), "prompt".into());
        assert_eq!(app.drafts.text_of("ses_b"), Some("prompt"));

        // A lone `!` is not worth keeping.
        select(&mut app, "ses_c");
        key(&mut app, &mut w, KeyCode::Char('!'));
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!(app.drafts.text_of("ses_c"), None);
    }

    #[test]
    fn a_moved_prompt_is_added_to_the_draft_of_the_target() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        select(&mut app, "ses_b");
        app.start_prompt();
        type_text(&mut app, &mut w, "already here");
        click(&mut app, &mut w, "ses_test");
        type_text(&mut app, &mut w, "moved");
        press(&mut app, &mut w, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(app.mode, Mode::Pick);
        type_text(&mut app, &mut w, "second");
        key(&mut app, &mut w, KeyCode::Enter);
        assert_eq!(selected(&app), "ses_b");
        assert_eq!(app.input, "already here\nmoved");
        assert_eq!(app.input_cursor, app.input.chars().count());
        assert!(app.drafts.is_empty());
    }

    #[test]
    fn a_prompt_taken_out_of_the_queue_is_added_to_the_draft() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        add(&mut app, Some("ses_test".into()), "draft".into());
        let queue = vec!["queued".to_string()];
        app.state.queues.insert("ses_test".into(), queue);
        crate::commands::execute_command(&mut app, &mut w, "unqueue").unwrap();
        assert_eq!(app.mode, Mode::Prompt);
        assert_eq!(app.input, "draft\nqueued");
    }

    #[test]
    fn a_draft_put_back_by_a_closed_list_returns_to_its_session() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.start_prompt();
        type_text(&mut app, &mut w, "mine");
        press(&mut app, &mut w, KeyCode::Char('t'), KeyModifiers::CONTROL);
        select(&mut app, "ses_b");
        sync(&mut app);
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, ""));
        assert_eq!(app.drafts.text_of("ses_test"), Some("mine"));
    }

    #[test]
    fn text_typed_without_a_session_goes_along_with_the_first_one() {
        let mut app = sample_app(&["hi"]);
        let (mut w, _peer) = pair_writer();
        let session = app.state.sessions.remove("ses_test").unwrap();
        app.start_prompt();
        type_text(&mut app, &mut w, "early");
        daemon(
            &mut app,
            Event::SessionStarted {
                session: session.clone(),
            },
        );
        assert_eq!(
            (selected(&app).as_str(), app.input.as_str()),
            ("ses_test", "early")
        );

        // Left before the session came, it waits for `i`.
        remove(&mut app, "ses_test");
        app.input = "again".into();
        key(&mut app, &mut w, KeyCode::Esc);
        daemon(&mut app, Event::SessionStarted { session });
        key(&mut app, &mut w, KeyCode::Char('i'));
        assert_eq!(app.input, "again");
    }

    #[test]
    fn a_menu_entry_adds_to_the_draft() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.start_prompt();
        type_text(&mut app, &mut w, "look at");
        key(&mut app, &mut w, KeyCode::Esc);
        crate::menu::prefill(&mut app, Mode::Prompt, "@");
        assert_eq!(app.input, "look at @");
        assert_eq!(app.input_cursor, app.input.chars().count());
    }

    #[test]
    fn a_review_comment_goes_to_the_line_it_was_opened_on() {
        let mut app = app3();
        let (mut w, peer) = pair_writer();
        app.diff_lines = vec!["+first".into(), "+other".into()];
        let location = app.current_diff_location();
        crate::input::start_review_comment(&mut app);
        type_text(&mut app, &mut w, "why");
        app.diff_cursor = 1;
        assert_ne!(app.current_diff_location(), location);
        select(&mut app, "ses_b");
        let (_, screen) = render_size(&mut app, 140, 30);
        assert!(screen.contains("· worker ·"), "{screen}");
        key(&mut app, &mut w, KeyCode::Enter);
        let sent = sent_requests(&peer);
        assert!(
            matches!(sent.as_slice(), [Request::ReviewComment { session, location: l, .. }]
                if session == "ses_test" && *l == location),
            "{sent:?}"
        );

        // The session is gone: the text is not lost.
        crate::input::start_review_comment(&mut app);
        type_text(&mut app, &mut w, "late");
        remove(&mut app, "ses_b");
        key(&mut app, &mut w, KeyCode::Enter);
        assert!(sent_requests(&peer).is_empty());
        assert!(app.status.contains("註解未送出"), "{}", app.status);
        assert_eq!(app.prompt_history.newest_first().next(), Some("late"));
    }

    #[test]
    fn a_kept_draft_prevents_an_automatic_reload() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        assert!(app.nothing_to_lose());
        app.start_prompt();
        type_text(&mut app, &mut w, "wait");
        key(&mut app, &mut w, KeyCode::Esc);
        assert!(!app.nothing_to_lose());
    }
}
