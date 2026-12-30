//! Moving a prompt typed in the wrong session to another one (`Ctrl-T`, `:move`).
//!
//! The text goes to the input box of the chosen session, where the user sends it. The session it
//! was typed in is only stopped once a target is chosen.

use crate::app::{project_name, truncate_width, App, CenterView, Mode};
use crate::hosts::HostRouter;
use crate::menu::{PickStage, Picker};
use ertangle_core::{Event, Session, SessionId, SessionStatus, State};
use ertangle_protocol::Request;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tr::tr;

/// First characters of the transcript line that stands for one attachment.
const ATTACHMENT_MARK: &str = "📎 ";
/// Widest `project · label` shown before the input hint.
const CUE_WIDTH: usize = 40;
/// Widest prompt preview in the picker title.
const PREVIEW_WIDTH: usize = 40;

/// A prompt as the agent got it: its text and the names of its attachments.
type SentForm = (String, Vec<String>);

/// The prompt being moved, kept while the user picks a session.
#[derive(Clone)]
pub(crate) struct MovedPrompt {
    /// What goes into the input box of the target.
    text: String,
    /// Where the prompt was already sent; `None` for a draft.
    sent: Option<SentPrompt>,
    /// Whether attachments could not be recovered from what was sent.
    attachments_lost: bool,
    /// Whether an `@path` could not be made absolute, as its project is on another machine.
    has_relative_refs: bool,
}

#[derive(Clone)]
struct SentPrompt {
    session: SessionId,
    host: String,
    form: SentForm,
    /// Directory its `@file` references are relative to.
    root: PathBuf,
}

/// Where the newest prompt of the user is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Held by ertangle until the turn ends.
    Queued,
    /// Sent, but the agent has not taken it yet.
    Pending,
    /// In the transcript. `is_last` when no other prompt came after it.
    Taken { is_last: bool },
}

struct LatestPrompt {
    place: Place,
    /// As typed for `Queued`, as shown in the transcript otherwise.
    text: String,
}

impl LatestPrompt {
    fn form(&self, root: &Path) -> SentForm {
        if self.place == Place::Queued {
            crate::attach::sent_form(&self.text, root)
        } else {
            split_attachments(&self.text)
        }
    }
}

/// What has to happen in the session the prompt was sent to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Undo {
    /// Its turn is over, or it was never sent.
    Nothing,
    PopQueue,
    CancelTurn,
    /// The agent read it during a turn that something else started; a cancel would stop that too.
    JoinedTurn,
    /// The agent holds it and answers it even after a cancel.
    TooLate,
    /// A newer prompt arrived; stopping would hit that one.
    Superseded,
}

/// The newest prompt the user sent to `id`.
fn latest_prompt(state: &State, id: &str) -> Option<LatestPrompt> {
    if let Some(text) = state.queues.get(id).and_then(|q| q.last()) {
        return Some(LatestPrompt {
            place: Place::Queued,
            text: text.clone(),
        });
    }
    let pending = state.pending_prompts.get(id).into_iter().flatten();
    if let Some(p) = pending.rev().find(|p| p.from.is_none()) {
        return Some(LatestPrompt {
            place: Place::Pending,
            text: p.text.trim_end().to_string(),
        });
    }
    // A terminal session has no prompt lines of ours; a shell prompt may look like one.
    if state.sessions.get(id).is_none_or(|s| s.transport == "pty") {
        return None;
    }
    let lines = state.transcripts.get(id)?;
    let start = lines.iter().rposition(|l| own_prompt(l).is_some())?;
    let first = own_prompt(lines.get(start)?)?;
    let mut block = vec![first];
    block.extend(
        lines
            .iter()
            .skip(start.saturating_add(1))
            .map_while(|l| l.strip_prefix("  ")),
    );
    // Attachments end a prompt; indented lines after them are the agent's.
    if let Some(end) = block.iter().rposition(|l| attachment_name(l).is_some()) {
        block.truncate(end.saturating_add(1));
    }
    let is_last = !lines
        .iter()
        .skip(start.saturating_add(1))
        .any(|l| ertangle_core::parse_prompt_line(l).is_some_and(|(_, text)| !is_shell(text)));
    Some(LatestPrompt {
        place: Place::Taken { is_last },
        text: block.join("\n").trim_end().to_string(),
    })
}

/// The text of a transcript line that starts a prompt or an agent command of the user.
fn own_prompt(line: &str) -> Option<&str> {
    match ertangle_core::parse_prompt_line(line)? {
        (None, text) if !is_shell(text) => Some(text),
        _ => None,
    }
}

/// Whether a prompt line stands for a `!` / `!!` shell command, which the agent does not run.
fn is_shell(text: &str) -> bool {
    text.starts_with("! ") || text.starts_with("!! ")
}

/// Whether `text` is `start`, or goes on with more lines.
fn starts_with_lines(text: &str, start: &str) -> bool {
    text.strip_prefix(start)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n'))
}

/// The prompt without the indented lines the agent wrote right after it, which look the same in
/// the transcript. Known from the prompt history, so `None` for one sent from elsewhere.
fn without_agent_lines(app: &App, shown: &str) -> Option<String> {
    app.prompt_history
        .newest_first()
        .map(str::trim)
        .filter(|entry| !entry.is_empty() && starts_with_lines(shown, entry))
        .max_by_key(|entry| entry.len())
        .map(str::to_string)
}

/// Keep `joined` up to date with an event that is about to be applied to `state`.
pub(crate) fn track_joined_turns(joined: &mut HashSet<SessionId>, state: &State, event: &Event) {
    match event {
        Event::PromptDelivered { session, text, .. } => {
            let is_pending = state
                .pending_prompts
                .get(session)
                .is_some_and(|list| list.iter().any(|p| p.matches(text)));
            if is_pending && is_running(state, session) {
                joined.insert(session.clone());
            }
        }
        Event::SessionStatus { session, status } if !is_running_status(*status) => {
            joined.remove(session);
        }
        Event::SessionExited { session, .. } | Event::SessionRemoved { session } => {
            joined.remove(session);
        }
        _ => {}
    }
}

fn is_running_status(status: SessionStatus) -> bool {
    matches!(status, SessionStatus::Busy | SessionStatus::WaitingApproval)
}

fn is_running(state: &State, session: &str) -> bool {
    state
        .sessions
        .get(session)
        .is_some_and(|s| is_running_status(s.status))
}

/// File name in an attachment line of the transcript (`📎 name (mime, N KB)`).
fn attachment_name(line: &str) -> Option<&str> {
    let (name, size) = line.strip_prefix(ATTACHMENT_MARK)?.rsplit_once(" (")?;
    size.ends_with(" KB)").then_some(name)
}

/// Split a prompt shown in the transcript into its text and the names of its attachments.
fn split_attachments(shown: &str) -> SentForm {
    let mut lines: Vec<&str> = shown.split('\n').collect();
    let mut names = Vec::new();
    while let Some(name) = lines.last().copied().and_then(attachment_name) {
        names.push(name.to_string());
        lines.pop();
    }
    names.reverse();
    (lines.join("\n"), names)
}

/// The text the user typed for a prompt with attachments. The transcript keeps only the file
/// names, so the prompt history is searched for an entry that is sent the same way.
fn typed_text(app: &App, form: &SentForm, root: &Path) -> Option<String> {
    app.prompt_history
        .newest_first()
        .filter(|entry| {
            // Text before the first `@` is sent unchanged: skip the file lookups if it differs.
            entry
                .split_once('@')
                .is_some_and(|(before, _)| form.0.starts_with(before))
        })
        .find(|entry| crate::attach::sent_form(entry, root) == *form)
        .map(str::to_string)
}

/// The draft in the input box, or else the newest prompt of the selected session.
fn prompt_to_move(app: &App) -> Option<MovedPrompt> {
    let root = app.search_root();
    // Otherwise `root` is the directory the TUI was started in, not the project of the session.
    let is_project_here = app
        .selected_cwd()
        .is_none_or(|cwd| Path::new(&cwd).is_dir());
    let absolute = |typed: &str| {
        let text = crate::attach::absolute_refs(typed, &root, is_project_here);
        let is_relative = !is_project_here && crate::attach::has_relative_path_ref(&text);
        (text, is_relative)
    };
    if app.mode == Mode::Prompt && !app.input.trim().is_empty() {
        let (text, has_relative_refs) = absolute(&app.input);
        return Some(MovedPrompt {
            text,
            sent: None,
            attachments_lost: false,
            has_relative_refs,
        });
    }
    let session = app.selected_id()?;
    let mut found = latest_prompt(&app.state, &session)?;
    if matches!(found.place, Place::Taken { .. }) {
        if let Some(own) = without_agent_lines(app, &found.text) {
            found.text = own;
        }
    }
    let form = found.form(&root);
    let (typed, attachments_lost) = if found.place == Place::Queued || form.1.is_empty() {
        (found.text, false)
    } else {
        match typed_text(app, &form, &root) {
            Some(typed) => (typed, false),
            None => (form.0.clone(), true),
        }
    };
    let (text, has_relative_refs) = absolute(&typed);
    Some(MovedPrompt {
        text,
        sent: Some(SentPrompt {
            session,
            host: app.selected_host(),
            form,
            root,
        }),
        attachments_lost,
        has_relative_refs,
    })
}

/// `project · label` of a session.
pub(crate) fn session_title(app: &App, s: &Session) -> String {
    let states = app.host_states();
    let roots: Vec<&str> = states
        .iter()
        .flat_map(|(_, st)| st.sessions.values().map(Session::project_root))
        .collect();
    format!(
        "{} · {}",
        project_name(s.project_root(), &roots),
        s.name_with_label()
    )
}

/// `→ project · label` of the session that gets what is typed, or nothing without one.
/// For `@peer text` and `#channel text` it names the peer or channel instead.
pub(crate) fn receiver_cue(app: &App) -> String {
    if app.mode == Mode::Prompt {
        if let Some(target) = crate::commands::bus_target_of_input(app) {
            return format!("→ {}", truncate_width(target, CUE_WIDTH));
        }
    }
    let receiver = match (&app.mode, &app.review_target) {
        (Mode::Review, Some((id, _))) => Some(id.clone()),
        _ => app.selected_id(),
    };
    receiver
        .and_then(|id| {
            let mut states = app.host_states().into_iter();
            states.find_map(|(_, st)| st.sessions.get(&id))
        })
        .map(|s| format!("→ {}", truncate_width(&session_title(app, s), CUE_WIDTH)))
        .unwrap_or_default()
}

/// Every live session except `source`, as `(label, id)` sorted by project and age.
fn targets(app: &App, source: Option<&str>) -> Vec<(String, String)> {
    let is_multi_host = app.has_multiple_hosts();
    let mut rows: Vec<(String, u64, String, String)> = Vec::new();
    for (host, state) in app.host_states() {
        for s in state.sessions.values() {
            if !s.status.is_live() || source == Some(s.id.as_str()) {
                continue;
            }
            let title = session_title(app, s);
            let model = s.model.as_deref().map(|m| format!(":{m}"));
            let mut label = format!(
                "{} {title}  {}{}",
                s.glyph(),
                s.kind.id(),
                model.unwrap_or_default()
            );
            if is_multi_host {
                label.push_str(&format!(" @{host}"));
            }
            let root = s.project_root().to_string();
            rows.push((root, s.created_ms, label, s.id.clone()));
        }
    }
    rows.sort();
    rows.into_iter().map(|(_, _, l, id)| (l, id)).collect()
}

/// Open the session list for the prompt to move, with `filter` already typed.
pub(crate) fn start(app: &mut App, filter: &str) {
    let Some(moved) = prompt_to_move(app) else {
        app.status = tr!("沒有可以移動的 prompt");
        return;
    };
    let items = targets(app, app.selected_id().as_deref());
    if items.is_empty() {
        app.status = tr!("沒有其他執行中的 session 可以移過去");
        return;
    }
    if moved.sent.is_none() {
        // `Esc` in the picker puts the draft back.
        app.pending_prompt_draft = Some((std::mem::take(&mut app.input), Vec::new()));
        app.input_cursor = 0;
    }
    let preview = truncate_width(moved.text.lines().next().unwrap_or(""), PREVIEW_WIDTH);
    let filter = filter.trim().to_string();
    app.picker = Some(Picker {
        resume_scope: Default::default(),
        title: tr!("移到哪個 session：{preview}", preview = preview),
        stage: PickStage::MovePrompt(moved),
        items,
        base_items: Vec::new(),
        search_root: PathBuf::new(),
        filter_cursor: filter.chars().count(),
        filter,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
}

/// How to take `sent` back, judged by where it is now rather than when the list was opened.
fn undo_for(app: &App, sent: &SentPrompt) -> Undo {
    let Some(state) = app.state_for_host(&sent.host) else {
        return Undo::Nothing;
    };
    let is_running = is_running(state, &sent.session);
    let Some(latest) = latest_prompt(state, &sent.session) else {
        return Undo::Nothing;
    };
    let form = latest.form(&sent.root);
    // The agent may have added indented lines since, which look like part of the prompt.
    let has_grown = matches!(latest.place, Place::Taken { .. })
        && form.1 == sent.form.1
        && starts_with_lines(&form.0, &sent.form.0);
    let is_same = form == sent.form || has_grown;
    match latest.place {
        _ if !is_same => Undo::Superseded,
        Place::Queued => Undo::PopQueue,
        Place::Pending => Undo::TooLate,
        Place::Taken { .. } if !is_running => Undo::Nothing,
        Place::Taken { is_last: true } if app.joined_turns.contains(&sent.session) => {
            Undo::JoinedTurn
        }
        Place::Taken { is_last: true } => Undo::CancelTurn,
        Place::Taken { is_last: false } => Undo::Superseded,
    }
}

/// Take the prompt back from where it was sent. Returns what to tell the user about it.
fn take_back(
    app: &mut App,
    writer: &mut HostRouter,
    sent: &SentPrompt,
) -> anyhow::Result<Option<String>> {
    let session = sent.session.clone();
    Ok(match undo_for(app, sent) {
        Undo::Nothing => None,
        Undo::PopQueue => {
            let text = app
                .state_for_host(&sent.host)
                .and_then(|st| latest_prompt(st, &session))
                .map(|p| p.text);
            crate::send(writer, &Request::QueuePop { session })?;
            app.taken_back = text;
            Some(tr!("已從原 session 的排隊取消"))
        }
        Undo::CancelTurn => {
            crate::send(writer, &Request::Cancel { session })?;
            Some(tr!("已中斷原 session"))
        }
        Undo::JoinedTurn => Some(tr!(
            "這則是在原 session 工作途中加入的，未中斷，要停止請到那裡按 x"
        )),
        Undo::TooLate => Some(tr!("無法收回，原 session 仍會處理這則")),
        Undo::Superseded => Some(tr!("原 session 有較新的 prompt，未中斷")),
    })
}

/// Take the prompt back and put it into the input box of `target`.
pub(crate) fn finish(app: &mut App, writer: &mut HostRouter, moved: MovedPrompt, target: &str) {
    let title = app
        .host_states()
        .into_iter()
        .find_map(|(_, st)| st.sessions.get(target))
        .filter(|s| s.status.is_live())
        .map(|s| session_title(app, s));
    let Some(title) = title else {
        app.status = tr!("這個 session 已結束，請選別的");
        return;
    };
    let undone = match &moved.sent {
        Some(sent) => match take_back(app, writer, sent) {
            Ok(note) => note,
            Err(e) => {
                // Nothing was moved yet: the list stays open.
                app.status = tr!("無法收回原本的 prompt：{e}", e = e);
                return;
            }
        },
        None => None,
    };
    app.picker = None;
    app.pending_prompt_draft = None;
    let is_focused = app.focus_session(target);
    writer.set_active(&app.active_host);
    let receiver = if is_focused {
        Some(target.to_string())
    } else {
        app.selected_id()
    };
    let displaced = crate::drafts::add(app, receiver, moved.text);
    app.start_prompt();
    let headline = if is_focused {
        tr!("已移到 {title}，按 Enter 送出", title = title)
    } else {
        tr!("無法切換到 {title}，內容留在輸入框", title = title)
    };
    let lost = moved
        .attachments_lost
        .then(|| tr!("附件沒有帶過來，請重新附加"));
    let relative = moved
        .has_relative_refs
        .then(|| tr!("@ 路徑仍相對於原專案，請確認"));
    let notes: Vec<String> = [Some(headline), displaced, undone, lost, relative]
        .into_iter()
        .flatten()
        .collect();
    app.status = notes.join(" · ");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        add_session, add_session_at, key, pair_writer, render_size, sample_app, sent_requests,
        temp_dir_with, two_host_app,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ertangle_core::PendingPrompt;

    fn ctrl_t(app: &mut App, w: &mut HostRouter) {
        let event = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        crate::input::handle_key(app, w, event).unwrap();
    }

    /// `ses_test` (`worker`, busy, selected) and `ses_other` (`other`) of another project.
    fn app_with(lines: &[&str]) -> App {
        let mut app = sample_app(lines);
        add_session(&mut app, "ses_other", "other", 2);
        let other = app.state.sessions.get_mut("ses_other").unwrap();
        other.cwd = "/work/else".into();
        select(&mut app, "ses_test");
        app
    }

    fn select(app: &mut App, id: &str) {
        app.selected = app
            .visible_sessions()
            .iter()
            .position(|(_, s)| s == id)
            .expect("listed");
    }

    fn set_status(app: &mut App, status: SessionStatus) {
        app.state.sessions.get_mut("ses_test").unwrap().status = status;
    }

    /// Open the list and take its first entry.
    fn move_to_first(app: &mut App) -> Vec<Request> {
        let (mut w, peer) = pair_writer();
        start(app, "");
        assert_eq!(app.mode, Mode::Pick, "{}", app.status);
        assert!(sent_requests(&peer).is_empty(), "nothing before the choice");
        key(app, &mut w, KeyCode::Enter);
        sent_requests(&peer)
    }

    fn assert_moved(app: &App, text: &str) {
        assert_eq!(app.selected_id().as_deref(), Some("ses_other"));
        assert_eq!(app.mode, Mode::Prompt);
        assert_eq!(app.input, text);
        assert_eq!(app.input_cursor, text.chars().count());
        assert!(app.picker.is_none());
        assert!(app.pending_prompt_draft.is_none());
    }

    #[test]
    fn a_running_prompt_is_moved_and_its_turn_cancelled() {
        for status in [SessionStatus::Busy, SessionStatus::WaitingApproval] {
            let mut app = app_with(&["❯ old", "done", "❯ line one", "  ", "  line two", "working"]);
            set_status(&mut app, status);
            let sent = move_to_first(&mut app);
            assert!(
                matches!(sent.as_slice(), [Request::Cancel { session }] if session == "ses_test"),
                "{sent:?}"
            );
            assert_moved(&app, "line one\n\nline two");
        }
    }

    #[test]
    fn a_finished_prompt_is_moved_without_stopping_anything() {
        let mut app = app_with(&["❯ fix it", "done"]);
        set_status(&mut app, SessionStatus::Idle);
        assert!(move_to_first(&mut app).is_empty());
        assert_moved(&app, "fix it");
    }

    #[test]
    fn a_turn_started_by_a_later_prompt_is_not_cancelled() {
        let mut app = app_with(&[
            "❯ fix it",
            "done",
            "» [ertangle] unread messages",
            "reading",
        ]);
        assert!(move_to_first(&mut app).is_empty());
        assert_moved(&app, "fix it");
        assert!(app.status.contains("較新"), "{}", app.status);
    }

    #[test]
    fn a_queued_prompt_is_popped_and_the_reply_keeps_the_status() {
        let mut app = app_with(&["❯ running"]);
        app.state
            .queues
            .insert("ses_test".into(), vec!["first".into(), "second".into()]);
        let sent = move_to_first(&mut app);
        assert!(
            matches!(sent.as_slice(), [Request::QueuePop { session }] if session == "ses_test"),
            "{sent:?}"
        );
        assert_moved(&app, "second");
        let status = app.status.clone();
        let reply = |note: &str| ertangle_protocol::Frame::Ok {
            note: Some(note.into()),
        };
        app.apply_host_frame("local", reply("second"));
        assert_eq!(app.status, status);
        app.apply_host_frame("local", reply("second"));
        assert_eq!(app.status, "second", "only the first reply is ours");
    }

    #[test]
    fn a_queue_that_changed_while_choosing_is_left_alone() {
        let mut app = app_with(&["❯ running"]);
        let (mut w, peer) = pair_writer();
        app.state
            .queues
            .insert("ses_test".into(), vec!["mine".into()]);
        start(&mut app, "");
        app.state
            .queues
            .insert("ses_test".into(), vec!["mine".into(), "newer".into()]);
        key(&mut app, &mut w, KeyCode::Enter);
        assert!(sent_requests(&peer).is_empty());
        assert_moved(&app, "mine");
        assert!(app.status.contains("較新"), "{}", app.status);
    }

    #[test]
    fn a_queued_prompt_that_started_while_choosing_is_cancelled() {
        let d = temp_dir_with(&[("a.txt", b"x")]);
        let mut app = app_with(&["❯ running"]);
        app.state.sessions.get_mut("ses_test").unwrap().cwd = d.display().to_string();
        let (mut w, peer) = pair_writer();
        app.state
            .queues
            .insert("ses_test".into(), vec!["read @a.txt".into()]);
        start(&mut app, "");
        app.state.queues.clear();
        let lines = app.state.transcripts.get_mut("ses_test").unwrap();
        lines.push_back("❯ read a.txt".into());
        lines.push_back("  📎 a.txt (text/plain, 1 KB)".into());
        key(&mut app, &mut w, KeyCode::Enter);
        let sent = sent_requests(&peer);
        assert!(
            matches!(sent.as_slice(), [Request::Cancel { .. }]),
            "{sent:?}"
        );
        assert_moved(&app, &format!("read @{}", d.join("a.txt").display()));
    }

    #[test]
    fn a_pending_prompt_is_copied_and_the_status_says_it_stays() {
        let mut app = app_with(&["❯ running"]);
        let pending = |text: &str, from: Option<&str>| PendingPrompt {
            text: text.into(),
            from: from.map(str::to_string),
            sent_ms: None,
        };
        app.state.pending_prompts.insert(
            "ses_test".into(),
            vec![pending("mine", None), pending("theirs", Some("ses_x"))],
        );
        assert!(move_to_first(&mut app).is_empty());
        assert_moved(&app, "mine");
        assert!(app.status.contains("無法收回"), "{}", app.status);
    }

    #[test]
    fn a_draft_is_moved_with_absolute_references_and_stops_nothing() {
        let d = temp_dir_with(&[("a.txt", b"x"), ("b c.txt", b"y")]);
        std::fs::create_dir(d.join("src")).unwrap();
        let mut app = app_with(&["❯ running"]);
        app.state.sessions.get_mut("ses_test").unwrap().cwd = d.display().to_string();
        app.start_prompt();
        app.input = "@a.txt, @\"b c.txt\" @src/ @\"a.txt\"的內容 @nobody a@b.com @...".into();
        let (mut w, peer) = pair_writer();
        ctrl_t(&mut app, &mut w);
        key(&mut app, &mut w, KeyCode::Enter);
        assert!(sent_requests(&peer).is_empty());
        let dir = d.display();
        assert_moved(
            &app,
            &format!(
                "@\"{dir}/a.txt\", @\"{dir}/b c.txt\" @{dir}/src/ @\"{dir}/a.txt\"的內容 @nobody a@b.com @..."
            ),
        );
    }

    #[test]
    fn esc_puts_the_draft_back_and_stops_nothing() {
        let mut app = app_with(&["❯ running"]);
        app.start_prompt();
        app.input = "my @draft".into();
        let (mut w, peer) = pair_writer();
        ctrl_t(&mut app, &mut w);
        assert!(app.input.is_empty());
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, "my @draft"));
        assert_eq!(app.selected_id().as_deref(), Some("ses_test"));

        // Without a draft there is nothing to put back.
        app.input.clear();
        ctrl_t(&mut app, &mut w);
        assert_eq!(app.mode, Mode::Pick);
        key(&mut app, &mut w, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        assert!(sent_requests(&peer).is_empty());
    }

    #[test]
    fn a_click_outside_the_list_puts_the_draft_back() {
        let mut app = app_with(&["❯ running"]);
        app.start_prompt();
        app.input = "my draft".into();
        let (mut w, peer) = pair_writer();
        ctrl_t(&mut app, &mut w);
        render_size(&mut app, 100, 30);
        let event = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        crate::mouse::handle_mouse(&mut app, &mut w, event).unwrap();
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, "my draft"));
        assert!(app.picker.is_none() && app.pending_prompt_draft.is_none());
        assert!(sent_requests(&peer).is_empty());
    }

    #[test]
    fn a_prompt_read_during_another_turn_does_not_stop_that_turn() {
        let mut app = app_with(&["❯ long task", "working"]);
        app.state.pending_prompts.insert(
            "ses_test".into(),
            vec![PendingPrompt {
                text: "wrong".into(),
                from: None,
                sent_ms: None,
            }],
        );
        apply(
            &mut app,
            Event::PromptDelivered {
                session: "ses_test".into(),
                text: "wrong".into(),
                new_turn: false,
            },
        );
        assert!(move_to_first(&mut app).is_empty());
        assert_moved(&app, "wrong");
        assert!(app.status.contains("工作途中"), "{}", app.status);

        // The next turn is the prompt's own again.
        for status in [SessionStatus::Idle, SessionStatus::Busy] {
            apply(
                &mut app,
                Event::SessionStatus {
                    session: "ses_test".into(),
                    status,
                },
            );
        }
        assert!(app.joined_turns.is_empty());
    }

    /// What the TUI does with an event of the shown daemon.
    fn apply(app: &mut App, event: Event) {
        track_joined_turns(&mut app.joined_turns, &app.state, &event);
        app.state.apply(&ertangle_core::Record {
            seq: app.state.seq + 1,
            ts: 1,
            event,
        });
    }

    #[test]
    fn shell_commands_are_skipped_and_agent_commands_are_moved() {
        let mut app = app_with(&["❯ long task", "working", "❯ ! git status", "❯ !! ls"]);
        assert!(matches!(
            move_to_first(&mut app).as_slice(),
            [Request::Cancel { .. }]
        ));
        assert_moved(&app, "long task");

        let mut app = app_with(&["❯ old", "done", "⌘ /review wrong", "working"]);
        assert!(matches!(
            move_to_first(&mut app).as_slice(),
            [Request::Cancel { .. }]
        ));
        assert_moved(&app, "/review wrong");
    }

    #[test]
    fn indented_agent_lines_do_not_count_as_the_prompt() {
        let mut app = app_with(&["❯ fix it", "  - indented agent text"]);
        app.prompt_history.push("fix it");
        app.prompt_history.push("fix");
        let (mut w, peer) = pair_writer();
        start(&mut app, "");
        // More of them while choosing.
        let lines = app.state.transcripts.get_mut("ses_test").unwrap();
        lines.push_back("  - more".into());
        key(&mut app, &mut w, KeyCode::Enter);
        assert!(matches!(
            sent_requests(&peer).as_slice(),
            [Request::Cancel { .. }]
        ));
        assert_moved(&app, "fix it");
    }

    #[test]
    fn a_path_of_a_project_on_another_machine_stays_relative_and_is_pointed_out() {
        // `src/` exists where the tests run, but not in the project of the session.
        let mut app = app_with(&["❯ running"]);
        app.state.sessions.get_mut("ses_test").unwrap().cwd = "/no/such/project".into();
        app.start_prompt();
        app.input = "refactor @src/".into();
        move_to_first(&mut app);
        assert_moved(&app, "refactor @src/");
        assert!(app.status.contains("相對於原專案"), "{}", app.status);
    }

    #[test]
    fn the_input_line_names_the_peer_or_channel_of_a_bus_message() {
        let mut app = app_with(&[]);
        app.start_prompt();
        for (input, cue) in [
            ("@nobody do it", "→ @nobody"),
            ("#ci red", "→ #ci"),
            ("do it", "→ else · other"),
        ] {
            select(&mut app, "ses_other");
            app.input = input.into();
            assert_eq!(receiver_cue(&app), cue);
        }
    }

    #[test]
    fn attachments_come_back_from_the_prompt_history() {
        let d = temp_dir_with(&[("a.txt", b"x")]);
        let sent_lines = [
            "❯ see a.txt now",
            "  📎 a.txt (text/plain, 1 KB)",
            "  output",
        ];
        let mut app = app_with(&sent_lines);
        app.state.sessions.get_mut("ses_test").unwrap().cwd = d.display().to_string();
        app.prompt_history.push("see @a.txt now");
        app.prompt_history.push("see @missing.txt now");
        move_to_first(&mut app);
        assert_moved(&app, &format!("see @{} now", d.join("a.txt").display()));
        assert!(!app.status.contains("附件"), "{}", app.status);

        // Sent from elsewhere: the text moves, and the user is told about the file.
        let mut app = app_with(&sent_lines);
        move_to_first(&mut app);
        assert_moved(&app, "see a.txt now");
        assert!(app.status.contains("附件沒有帶過來"), "{}", app.status);
    }

    #[test]
    fn nothing_to_move_or_nowhere_to_move_it_only_reports() {
        let mut app = app_with(&["no prompt here", "» [boss] do it"]);
        start(&mut app, "");
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.status.contains("沒有可以移動"), "{}", app.status);

        // What looks like a prompt in a terminal session is the shell's.
        let mut app = app_with(&["❯ ls"]);
        app.state.sessions.get_mut("ses_test").unwrap().transport = "pty".into();
        start(&mut app, "");
        assert!(app.status.contains("沒有可以移動"), "{}", app.status);

        let mut app = app_with(&["❯ fix it"]);
        app.state.sessions.get_mut("ses_other").unwrap().status = SessionStatus::Exited;
        app.start_prompt();
        app.input = "draft".into();
        start(&mut app, "");
        assert!(app.status.contains("沒有其他執行中"), "{}", app.status);
        assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, "draft"));
    }

    #[test]
    fn a_target_that_ended_while_choosing_stops_nothing() {
        let mut app = app_with(&["❯ fix it"]);
        let (mut w, peer) = pair_writer();
        start(&mut app, "");
        app.state.sessions.get_mut("ses_other").unwrap().status = SessionStatus::Exited;
        key(&mut app, &mut w, KeyCode::Enter);
        assert!(sent_requests(&peer).is_empty());
        assert_eq!(app.mode, Mode::Pick);
        assert_eq!(app.selected_id().as_deref(), Some("ses_test"));
    }

    #[test]
    fn the_list_is_filtered_by_project_and_a_miss_keeps_it_open() {
        let mut app = app_with(&["❯ fix it"]);
        let (mut w, _peer) = pair_writer();
        crate::commands::execute_command(&mut app, &mut w, "move else").unwrap();
        let picker = app.picker.as_ref().unwrap();
        assert_eq!(picker.filter, "else");
        assert_eq!(picker.visible().len(), 1);
        assert!(picker.visible()[0].0.contains("else · other"));
        for c in "zzz".chars() {
            key(&mut app, &mut w, KeyCode::Char(c));
        }
        key(&mut app, &mut w, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Pick);
    }

    #[test]
    fn a_target_outside_the_project_scope_is_shown() {
        let mut app = app_with(&["❯ fix it"]);
        app.home_project = "/tmp".into();
        app.scope_here = true;
        select(&mut app, "ses_test");
        assert_eq!(app.visible_sessions().len(), 1);
        move_to_first(&mut app);
        assert_moved(&app, "fix it");
    }

    #[test]
    fn a_target_on_another_host_is_focused_and_the_source_host_is_stopped() {
        let mut app = two_host_app();
        add_session_at(&mut app, "local", "ses_l2", "/work/app", 300);
        let id = "ses_local_1";
        for st in [
            &mut app.state,
            &mut app.hosts.get_mut("local").unwrap().state,
        ] {
            st.transcripts
                .insert(id.into(), ["❯ fix it".to_string()].into());
        }
        app.scope_here = false;
        app.project_scope = None;
        select(&mut app, id);
        app.sync_active_host_from_selection();
        assert_eq!(app.active_host, "local");
        let (mut w, peer) = pair_writer();
        w.update_from_app(&app);
        start(&mut app, "remote_api");
        key(&mut app, &mut w, KeyCode::Enter);
        let sent = sent_requests(&peer);
        assert!(
            matches!(sent.as_slice(), [Request::Cancel { session }] if session == id),
            "{sent:?}"
        );
        assert_eq!(app.active_host, "remote_box");
        assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
        assert_eq!(app.input, "fix it");
    }

    #[test]
    fn a_source_that_cannot_be_reached_keeps_the_list_open() {
        let mut app = app_with(&["❯ fix it"]);
        let mut w = HostRouter::new();
        start(&mut app, "");
        key(&mut app, &mut w, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Pick);
        assert!(app.status.contains("無法收回"), "{}", app.status);
    }

    #[test]
    fn the_input_line_names_the_receiver_even_when_narrow() {
        let mut app = app_with(&["hi"]);
        select(&mut app, "ses_other");
        for mode in [Mode::Prompt, Mode::Message, Mode::Review] {
            app.start_prompt();
            app.mode = mode;
            for text in ["", "typing"] {
                app.input = text.into();
                for width in [60, 160] {
                    let (_, screen) = render_size(&mut app, width, 30);
                    assert!(screen.contains("→ else · other"), "{mode:?} {width}");
                }
            }
        }
    }
}
