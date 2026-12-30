//! Unsent text of the input box, kept with the session it was typed for.
//!
//! The box shows one draft at a time. [`sync`] swaps it whenever another session got selected, so
//! none of the many places that change the selection has to care.

use crate::app::{truncate_width, App, Mode};
use ertangle_core::SessionId;
use std::collections::{HashMap, HashSet};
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
    fn new(text: String, mode: Mode) -> Self {
        Draft {
            cursor: text.chars().count(),
            text,
            mode,
        }
    }

    /// Nothing worth keeping: empty, or only what a key or menu entry typed.
    fn is_blank(&self) -> bool {
        matches!(self.text.trim(), "" | "!" | "@" | "/")
    }
}

/// The drafts that are not in the input box, by session. `None` is the text typed while there was
/// no session.
#[derive(Debug, Default)]
pub(crate) struct Drafts {
    kept: HashMap<Option<SessionId>, Draft>,
    /// Session whose draft is in the box; the outer `None` when the box holds no draft.
    owner: Option<Option<SessionId>>,
    /// How the user opened the box, for sessions whose draft does not say otherwise.
    mode: Option<Mode>,
    /// Sessions their daemon removed. One that is merely unknown may be on a host that is
    /// reconnecting or not connected.
    removed: HashSet<SessionId>,
}

/// What became of a draft that met another one of the same session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    Yes,
    /// It took the place of the older one, which is in the prompt history now.
    Instead,
    /// The older one stayed and this one is in the prompt history.
    InHistory,
}

impl Drafts {
    pub(crate) fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    pub(crate) fn note_removed(&mut self, sessions: impl IntoIterator<Item = SessionId>) {
        self.removed.extend(sessions);
    }

    /// Text waiting outside the input box for `session`.
    pub(crate) fn text_of(&self, session: &str) -> Option<&str> {
        self.kept
            .get(&Some(session.to_string()))
            .map(|d| d.text.as_str())
    }
}

/// Open the input box in `mode` with the draft of the selected session. `Mode::Prompt` continues
/// a message draft as a message.
pub(crate) fn open(app: &mut App, mode: Mode) {
    let session = app.selected_id();
    app.mode = match load(app, &session) {
        Some(kept) if mode == Mode::Prompt => kept,
        _ => mode,
    };
    app.drafts.owner = Some(session);
    app.drafts.mode = Some(mode);
    if !app.input.is_empty() {
        app.status = tr!("繼續草稿，清空輸入框即可捨棄");
    }
}

/// [`open`] ready for more text: the cursor is at the end, after a space when there is a draft,
/// as `@` only starts a file reference at the beginning of a word.
pub(crate) fn open_at_end(app: &mut App, mode: Mode) {
    open(app, mode);
    if app.input.ends_with(|c: char| !c.is_whitespace()) {
        app.input.push(' ');
    }
    app.input_cursor = app.input.chars().count();
}

/// Open the input box for a line of its own that starts with `sigil`: `!` for a shell line, `/` for
/// an agent command. A draft of the session stays where it is.
pub(crate) fn open_line(app: &mut App, sigil: char) {
    app.drafts.owner = Some(app.selected_id());
    app.drafts.mode = Some(Mode::Prompt);
    app.mode = Mode::Prompt;
    app.input = sigil.to_string();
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
    match stash(app, owner, mode) {
        Some(Kept::InHistory) => app.status = in_history_note(),
        Some(_) => app.status = tr!("草稿已保留，按 {keys} 繼續", keys = app.input_key_hint()),
        None => {}
    }
    rehome(app);
}

/// Add `text` to the draft of `session`, on a new line when there already is one. Returns a note
/// for the status line when the older draft had to make room.
pub(crate) fn add(app: &mut App, session: Option<SessionId>, text: String) -> Option<String> {
    let draft = Draft::new(text, Mode::Prompt);
    (keep(app, session, draft, true) == Kept::Instead)
        .then(|| tr!("原有的草稿在輸入紀錄 (按 ↑ 取回)"))
}

/// Keep `text` that could not be sent.
pub(crate) fn put_back(app: &mut App, session: Option<SessionId>, text: String, mode: Mode) {
    let draft = Draft::new(text, mode);
    if !draft.is_blank() {
        keep(app, session, draft, false);
    }
}

fn in_history_note() -> String {
    tr!("Session 已有草稿，這一行在輸入紀錄 (輸入時按 ↑ 取回)")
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
    let Some(owner) = previous else {
        app.drafts.mode = Some(app.mode);
        return rehome(app);
    };
    // Text typed before there was any session can only be for the first one.
    if owner == selected || (owner.is_none() && is_only_session(app, &selected)) {
        return rehome(app);
    }
    let mode = app.mode;
    let title = owner.as_deref().and_then(|id| title_of(app, id));
    match stash(app, owner, mode) {
        Some(Kept::InHistory) => app.status = in_history_note(),
        Some(_) => {
            app.status = match title {
                Some(title) => tr!("草稿留在 {title}", title = title),
                None => tr!("草稿已保留，沒有選取 session 時可以繼續"),
            }
        }
        None => {}
    }
    rehome(app);
    app.mode = load(app, &selected).or(app.drafts.mode).unwrap_or(mode);
}

/// Take the text out of the input box and keep it for `owner`; `None` when there was none.
fn stash(app: &mut App, owner: Option<SessionId>, mode: Mode) -> Option<Kept> {
    let text = std::mem::take(&mut app.input);
    let cursor = std::mem::take(&mut app.input_cursor);
    app.input_sel = None;
    // An old prompt that is only being looked at is no draft; what was typed before it is.
    let typed = app.prompt_history.take_unsent(&text);
    app.prompt_history.reset();
    let draft = match typed {
        Some(typed) => Draft::new(typed, mode),
        None => Draft { text, cursor, mode },
    };
    (!draft.is_blank()).then(|| keep(app, owner, draft, false))
}

/// Put the draft of `session` into the input box and return its mode, or empty the box.
fn load(app: &mut App, session: &Option<SessionId>) -> Option<Mode> {
    app.input_sel = None;
    app.prompt_history.reset();
    let mut draft = app.drafts.kept.remove(session);
    if draft.is_none() && is_only_session(app, session) {
        draft = app.drafts.kept.remove(&None);
    }
    let Some(draft) = draft else {
        app.input.clear();
        app.input_cursor = 0;
        return None;
    };
    app.input = draft.text;
    app.input_cursor = draft.cursor;
    Some(draft.mode)
}

/// Whether no session but this one exists on any host.
fn is_only_session(app: &App, session: &Option<SessionId>) -> bool {
    let states = app.host_states();
    let mut ids = states.iter().flat_map(|(_, st)| st.sessions.keys());
    session.is_some() && ids.next() == session.as_ref() && ids.next().is_none()
}

/// Keep `new` for `session`. Next to an older draft it goes on a new line, unless one of them is
/// a command or a message to somebody else: joined, the other would become part of it. Then the
/// prompt history gets the one that has to go, which is the command unless `is_preferred`.
fn keep(app: &mut App, session: Option<SessionId>, new: Draft, is_preferred: bool) -> Kept {
    let Some(old) = app.drafts.kept.remove(&session) else {
        app.drafts.kept.insert(session, new);
        return Kept::Yes;
    };
    let is_old_routed = crate::commands::is_routed(app, &old.text);
    let is_new_routed = crate::commands::is_routed(app, &new.text);
    let (stays, goes, outcome) = if !is_old_routed && !is_new_routed {
        let text = format!("{}\n{}", old.text.trim_end(), new.text);
        (Draft::new(text, new.mode), None, Kept::Yes)
    } else if is_preferred || is_old_routed {
        (new, Some(old), Kept::Instead)
    } else {
        (old, Some(new), Kept::InHistory)
    };
    if let Some(goes) = goes {
        app.prompt_history.push_unsent(&goes.text);
    }
    app.drafts.kept.insert(session, stays);
    outcome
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
                keep(app, Some(home), draft, false);
                app.status = tr!("草稿已移到接手的 {title}", title = title);
            }
            None => {
                app.prompt_history.push_unsent(&draft.text);
                app.status = tr!("Session 已移除，草稿在輸入紀錄 (輸入時按 ↑ 取回)");
            }
        }
    }
}

/// Session that the draft of `id` belongs to now; `None` when it was removed.
fn home_of(app: &App, id: &SessionId) -> Option<SessionId> {
    let states = app.host_states();
    let found = states
        .iter()
        .find_map(|(_, st)| st.sessions.get(id).map(|s| (st, s)));
    let Some((state, session)) = found else {
        return (!app.drafts.removed.contains(id)).then(|| id.clone());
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

/// Whether a session inside the closed "ended" group has a draft.
pub(crate) fn is_in_ended_fold(app: &App) -> bool {
    if app.show_ended || app.drafts.is_empty() {
        return false;
    }
    let shown = app.visible_sessions();
    let mut all = app.visible_sessions_with(true).into_iter();
    all.any(|row| app.drafts.text_of(&row.1).is_some() && !shown.contains(&row))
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
        handle_event(app, w, CtEvent::Key(KeyEvent::new(code, modifiers)));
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
        handle_event(app, w, CtEvent::Mouse(event));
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
        assert!(app.status.contains("繼續草稿"), "{}", app.status);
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
    fn text_without_a_session_is_not_handed_to_an_unrelated_one() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.selected = usize::MAX;
        app.start_prompt();
        type_text(&mut app, &mut w, "build X");
        select(&mut app, "ses_b");
        sync(&mut app);
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, ""));
        assert!(app.status.contains("草稿已保留"), "{}", app.status);
        key(&mut app, &mut w, KeyCode::Esc);
        key(&mut app, &mut w, KeyCode::Char('i'));
        assert_eq!(app.input, "");
        app.selected = usize::MAX;
        sync(&mut app);
        assert_eq!(app.input, "build X");
    }

    #[test]
    fn a_command_is_never_joined_with_a_draft() {
        for (old, new) in [
            ("half done", "!ls"),
            ("!ls", "fix it"),
            ("/compact", "fix it"),
            ("fix it", "/compact"),
            ("@second hi", "fix it"),
            ("#team hi", "fix it"),
        ] {
            let mut app = app3();
            let (mut w, _peer) = pair_writer();
            add(&mut app, Some("ses_b".into()), old.into());
            app.start_prompt();
            app.input = new.into();
            press(&mut app, &mut w, KeyCode::Char('t'), KeyModifiers::CONTROL);
            type_text(&mut app, &mut w, "second");
            key(&mut app, &mut w, KeyCode::Enter);
            assert_eq!(
                (selected(&app).as_str(), app.input.as_str()),
                ("ses_b", new)
            );
            assert!(app.status.contains("原有的草稿"), "{}", app.status);
            key(&mut app, &mut w, KeyCode::Up);
            assert_eq!(app.input, old);
        }
    }

    #[test]
    fn looking_at_the_history_does_not_replace_the_draft() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.prompt_history.push("old prompt");
        app.start_prompt();
        type_text(&mut app, &mut w, "abc");
        key(&mut app, &mut w, KeyCode::Up);
        assert_eq!(app.input, "old prompt");
        // The removal of another session does not end the recall.
        add(&mut app, Some("ses_c".into()), "other".into());
        remove(&mut app, "ses_c");
        assert_eq!(app.prompt_history.newest_first().next(), Some("other"));
        click(&mut app, &mut w, "ses_b");
        assert_eq!(app.drafts.text_of("ses_test"), Some("abc"));

        // Nothing typed is no draft, an edited entry is one.
        key(&mut app, &mut w, KeyCode::Up);
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!(app.drafts.text_of("ses_b"), None);
        key(&mut app, &mut w, KeyCode::Char('i'));
        key(&mut app, &mut w, KeyCode::Up);
        type_text(&mut app, &mut w, "!");
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!(app.drafts.text_of("ses_b"), Some("other!"));
    }

    #[test]
    fn the_kind_of_input_does_not_leak_to_another_session() {
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        select(&mut app, "ses_b");
        key(&mut app, &mut w, KeyCode::Char('m'));
        type_text(&mut app, &mut w, "note");
        key(&mut app, &mut w, KeyCode::Esc);
        select(&mut app, "ses_test");
        key(&mut app, &mut w, KeyCode::Char('i'));
        click(&mut app, &mut w, "ses_b");
        assert_eq!((app.mode, app.input.as_str()), (Mode::Message, "note"));
        click(&mut app, &mut w, "ses_c");
        assert_eq!(app.mode, Mode::Prompt);

        // `i` continues a message as a message.
        key(&mut app, &mut w, KeyCode::Esc);
        select(&mut app, "ses_b");
        key(&mut app, &mut w, KeyCode::Char('i'));
        assert_eq!((app.mode, app.input.as_str()), (Mode::Message, "note"));
    }

    #[test]
    fn a_failed_send_keeps_the_text_and_the_tui() {
        for (open_key, mode) in [('i', Mode::Prompt), ('m', Mode::Message)] {
            let mut app = app3();
            let mut w = HostRouter::new();
            key(&mut app, &mut w, KeyCode::Char(open_key));
            type_text(&mut app, &mut w, "important");
            key(&mut app, &mut w, KeyCode::Enter);
            assert!(app.status.contains("操作失敗"), "{}", app.status);
            key(&mut app, &mut w, KeyCode::Char('i'));
            assert_eq!((app.mode, app.input.as_str()), (mode, "important"));
        }
        let mut app = app3();
        let mut w = HostRouter::new();
        crate::input::start_review_comment(&mut app);
        type_text(&mut app, &mut w, "comment");
        key(&mut app, &mut w, KeyCode::Enter);
        assert_eq!(app.prompt_history.newest_first().next(), Some("comment"));

        let queue = vec!["queued".to_string()];
        app.state.queues.insert("ses_test".into(), queue.clone());
        assert!(crate::commands::execute_command(&mut app, &mut w, "unqueue").is_err());
        assert_eq!(app.state.queues.get("ses_test"), Some(&queue));
    }

    #[test]
    fn a_draft_outlives_a_host_that_is_added_again() {
        let mut app = crate::tests::two_host_app();
        let remote = app.hosts["remote_box"].state.clone();
        let id = remote.sessions.keys().next().unwrap().clone();
        add(&mut app, Some(id.clone()), "remote work".into());
        app.remove_remote_host("remote_box");
        app.add_remote_host("remote_box", "addr");
        sync(&mut app);
        assert_eq!(app.drafts.text_of(&id), Some("remote work"));
        let snapshot = |state: &ertangle_core::State| Frame::Snapshot {
            state: Box::new(state.clone()),
        };
        app.apply_host_frame("remote_box", snapshot(&remote));
        sync(&mut app);
        assert_eq!(app.drafts.text_of(&id), Some("remote work"));

        // Removed while the connection was down: the next snapshot tells.
        let mut later = remote.clone();
        later.sessions.remove(&id);
        app.apply_host_frame("remote_box", snapshot(&later));
        sync(&mut app);
        assert!(app.drafts.is_empty());
        assert_eq!(
            app.prompt_history.newest_first().next(),
            Some("remote work")
        );
    }

    #[test]
    fn a_draft_in_the_closed_ended_group_is_marked() {
        let mut app = app3();
        app.show_ended = false;
        add(&mut app, Some("ses_c".into()), "x".into());
        assert!(!is_in_ended_fold(&app));
        app.state.sessions.get_mut("ses_c").unwrap().status = SessionStatus::Exited;
        assert!(is_in_ended_fold(&app));
        let (_, screen) = render_size(&mut app, 140, 30);
        assert!(screen.contains('✎'), "{screen}");
        app.show_ended = true;
        assert!(!is_in_ended_fold(&app));
    }

    #[test]
    fn a_pasted_file_after_a_draft_stays_a_reference() {
        let d = crate::tests::temp_dir_with(&[("a.txt", b"x")]);
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        app.start_prompt();
        type_text(&mut app, &mut w, "look at");
        key(&mut app, &mut w, KeyCode::Home);
        key(&mut app, &mut w, KeyCode::Esc);
        let path = d.join("a.txt").display().to_string();
        handle_event(&mut app, &mut w, CtEvent::Paste(path.clone()));
        assert_eq!(app.input, format!("look at @{path} "));
    }

    #[test]
    fn cancelling_the_resume_question_restores_the_prompt_as_typed() {
        let d = crate::tests::temp_dir_with(&[("a.txt", b"x")]);
        let mut app = app3();
        let (mut w, _peer) = pair_writer();
        let session = app.state.sessions.get_mut("ses_test").unwrap();
        session.status = SessionStatus::Sleeping;
        session.cwd = d.display().to_string();
        select(&mut app, "ses_test");
        app.start_prompt();
        app.input = "see @a.txt now".into();
        app.input_cursor = app.input.chars().count();
        key(&mut app, &mut w, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Pick, "{}", app.status);
        crate::menu::dismiss_picker(&mut app);
        assert_eq!(
            (app.mode, app.input.as_str()),
            (Mode::Prompt, "see @a.txt now")
        );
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
        assert!(app.status.contains("註解在輸入紀錄"), "{}", app.status);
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
