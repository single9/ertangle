//! Keyboard input, command-line editing, and clipboard paste.

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ertangle_core::{Decision, MsgKind, PermissionPolicy, Role, SessionStatus, Target};
use ertangle_protocol::Request;
use tr::tr;

use crate::app::{
    scroll_transcript, scroll_transcript_lines, toggle_long, toggle_thoughts, toggle_tools, App,
    CenterView, Mode,
};
use crate::clipboard::copy_main_pane;
use crate::commands::{
    discard_diff, execute_command, execute_jump, respond_permission, submit_prompt_or_route,
    submit_spawn,
};
use crate::diff::{jump_file, jump_hunk, toggle_collapse_current_file};
use crate::hosts::HostRouter;
use crate::{request_selected_diff, send, set_mouse_capture};

pub(crate) fn handle_key(app: &mut App, writer: &mut HostRouter, key: KeyEvent) -> Result<()> {
    if app.file_preview.is_some() {
        crate::preview::handle_preview_key(app, key);
        return Ok(());
    }
    match app.mode {
        Mode::Normal => {}
        Mode::Menu => return crate::menu::handle_menu_key(app, writer, key),
        Mode::Help => {
            crate::help::handle_help_key(app, key);
            return Ok(());
        }
        Mode::Settings => {
            crate::settings::handle_key(app, Some(writer), key);
            return Ok(());
        }
        Mode::Ps => return crate::ps::handle_key(app, Some(writer), key),
        Mode::Hosts => {
            crate::host_panel::handle_key(app, key);
            return Ok(());
        }
        Mode::Quota => {
            crate::quota::handle_key(app, key);
            return Ok(());
        }
        Mode::Qr => {
            match key.code {
                KeyCode::Char('c') | KeyCode::Char('y') => {
                    if let Some(modal) = app.qr_modal.as_mut() {
                        match crate::clipboard::write_clipboard(&modal.url) {
                            Ok(backend) => {
                                modal.copied = true;
                                app.status =
                                    tr!("已複製 Web 版網址 ({backend})", backend = backend);
                            }
                            Err(e) => {
                                app.status = tr!("複製網址失敗：{e}", e = e);
                            }
                        }
                    }
                }
                KeyCode::Char('r') => crate::commands::refresh_web_pair(app, writer)?,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char(' ') => {
                    app.mode = Mode::Normal;
                    app.qr_modal = None;
                }
                _ => {}
            }
            return Ok(());
        }
        Mode::Pick => return crate::menu::handle_pick_key(app, writer, key),
        Mode::Search => {
            crate::search::handle_search_key(app, key);
            return Ok(());
        }
        _ => return handle_input_mode(app, writer, key),
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) && handle_ctrl_key(app, key)? {
        return Ok(());
    }

    handle_normal_key(app, writer, key)
}

fn handle_ctrl_key(app: &mut App, key: KeyEvent) -> Result<bool> {
    match key.code {
        KeyCode::Char('c') => {
            app.should_quit = true;
            Ok(true)
        }
        KeyCode::Char('p') => {
            app.open_command_line(String::new());
            Ok(true)
        }
        KeyCode::Char('k') => {
            app.mode = Mode::Jump;
            app.input.clear();
            app.input_cursor = 0;
            app.status = tr!("輸入關鍵字跳轉至匹配的 session (label / id / branch)");
            Ok(true)
        }
        KeyCode::Char('d') => {
            scroll_transcript(app, 1);
            Ok(true)
        }
        KeyCode::Char('u') => {
            scroll_transcript(app, -1);
            Ok(true)
        }
        KeyCode::Char('v') => {
            paste_clipboard_image(app, crate::clipboard_image::clipboard_image);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Insert the clipboard image as an `@path` reference. From `Normal` mode this opens the prompt
/// input, but only when an image was actually obtained; failures just report in the status line.
pub(crate) fn paste_clipboard_image(
    app: &mut App,
    source: impl FnOnce() -> Result<std::path::PathBuf, String>,
) {
    match source() {
        Ok(path) => {
            if app.mode == Mode::Normal {
                crate::drafts::open_at_end(app, Mode::Prompt);
            }
            insert_str_input(app, &crate::attach::file_ref(&path.to_string_lossy()));
            app.status = tr!("已貼上剪貼簿圖片");
        }
        Err(e) => app.status = e,
    }
}

/// Handles keys that only apply inside the Flow view; returns true when consumed.
fn handle_flow_key(app: &mut App, key: KeyEvent) -> bool {
    let step = |app: &mut App, delta: isize| {
        let n = crate::flow::build_flow_model(app, ertangle_core::now_millis())
            .nodes
            .len();
        let cur = app.flow_cursor.min(n.saturating_sub(1));
        app.flow_cursor = cur.saturating_add_signed(delta).min(n.saturating_sub(1));
    };
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => step(app, 1),
        KeyCode::Char('k') | KeyCode::Up => step(app, -1),
        KeyCode::Enter => {
            let model = crate::flow::build_flow_model(app, ertangle_core::now_millis());
            let idx = app.flow_cursor.min(model.nodes.len().saturating_sub(1));
            if let Some(node) = model.nodes.get(idx) {
                app.select_or_pend(&node.id);
            }
            app.view = CenterView::Transcript;
            app.selection = None;
        }
        KeyCode::Char('l') => app.flow_list = !app.flow_list,
        KeyCode::Esc => app.view = app.flow_return,
        KeyCode::Tab => {
            app.selection = None;
            app.view = CenterView::Transcript;
        }
        _ => return false,
    }
    true
}

fn handle_normal_key(app: &mut App, writer: &mut HostRouter, key: KeyEvent) -> Result<()> {
    if crate::approval::handle_key(app, key) {
        return Ok(());
    }
    if app.view == CenterView::Flow && handle_flow_key(app, key) {
        return Ok(());
    }
    if app.sidebar_focus.is_some() {
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right | KeyCode::Char('l') => {
                app.activate_sidebar_focus();
                app.sync_active_host_from_selection();
                writer.set_active(&app.active_host);
                if app.view == CenterView::Diff {
                    request_selected_diff(app, writer)?;
                }
                return Ok(());
            }
            KeyCode::Left | KeyCode::Char('h') => {
                app.collapse_sidebar_focus();
                return Ok(());
            }
            _ => {}
        }
    }
    match key.code {
        KeyCode::Char('q') => {
            app.should_quit = true;
        }
        KeyCode::Char('Q') => execute_command(app, writer, "shutdown")?,
        KeyCode::Char('H') => {
            app.cycle_host_filter();
            writer.set_active(&app.active_host);
        }
        KeyCode::Tab => {
            // The way back to Overview; every other view is opened by its key, menu or command.
            if app.view != CenterView::Transcript {
                app.selection = None;
                app.view = CenterView::Transcript;
            }
        }
        KeyCode::Char('g') => {
            app.selection = None;
            if app.view == CenterView::Diff {
                app.view = CenterView::Transcript;
            } else {
                app.view = CenterView::Diff;
                request_selected_diff(app, writer)?;
            }
        }
        KeyCode::Down => {
            if app.sidebar_focus.is_some() || app.session_ids().is_empty() {
                app.move_selection(1);
                app.sync_active_host_from_selection();
                writer.set_active(&app.active_host);
            } else {
                match app.view {
                    CenterView::Diff => {
                        app.diff_discard_armed = None;
                        if app.diff_cursor + 1 < app.diff_lines.len() {
                            app.diff_cursor += 1;
                        }
                    }
                    CenterView::Transcript => scroll_transcript_lines(app, 1),
                    CenterView::Tasks => crate::tasks::move_task_cursor(app, 1),
                    CenterView::Worktrees | CenterView::Grid | CenterView::Flow => {}
                }
            }
        }
        KeyCode::Up => {
            if app.sidebar_focus.is_some() || app.session_ids().is_empty() {
                app.move_selection(-1);
                app.sync_active_host_from_selection();
                writer.set_active(&app.active_host);
            } else {
                match app.view {
                    CenterView::Diff => {
                        app.diff_discard_armed = None;
                        app.diff_cursor = app.diff_cursor.saturating_sub(1);
                    }
                    CenterView::Transcript => scroll_transcript_lines(app, -1),
                    CenterView::Tasks => crate::tasks::move_task_cursor(app, -1),
                    CenterView::Worktrees | CenterView::Grid | CenterView::Flow => {}
                }
            }
        }
        KeyCode::Char('j') => {
            if app.view == CenterView::Diff {
                app.diff_discard_armed = None;
                if app.diff_cursor + 1 < app.diff_lines.len() {
                    app.diff_cursor += 1;
                }
            } else if app.view == CenterView::Tasks {
                crate::tasks::move_task_cursor(app, 1);
            } else {
                app.move_selection(1);
                app.sync_active_host_from_selection();
                writer.set_active(&app.active_host);
            }
        }
        KeyCode::Char('k') => {
            if app.view == CenterView::Diff {
                app.diff_discard_armed = None;
                app.diff_cursor = app.diff_cursor.saturating_sub(1);
            } else if app.view == CenterView::Tasks {
                crate::tasks::move_task_cursor(app, -1);
            } else {
                app.move_selection(-1);
                app.sync_active_host_from_selection();
                writer.set_active(&app.active_host);
            }
        }
        KeyCode::Char(']') => {
            if app.selected + 1 < app.session_ids().len() {
                app.selected += 1;
                app.sync_active_host_from_selection();
                writer.set_active(&app.active_host);
                if app.view == CenterView::Diff {
                    request_selected_diff(app, writer)?;
                }
            }
        }
        KeyCode::Char('[') => {
            app.selected = app.selected.saturating_sub(1);
            app.sync_active_host_from_selection();
            writer.set_active(&app.active_host);
            if app.view == CenterView::Diff {
                request_selected_diff(app, writer)?;
            }
        }
        KeyCode::Char('c') if app.view == CenterView::Diff => start_review_comment(app),
        KeyCode::Char('M') => {
            if let Some(id) = app.selected_id() {
                send(
                    writer,
                    &Request::WorktreeMerge {
                        session: id,
                        dry_run: false,
                        resolve: false,
                        auto_resolve: false,
                        requester: None,
                        strategy: None,
                    },
                )?;
            }
        }
        KeyCode::Char('G') => {
            send(
                writer,
                &Request::WorktreeGc {
                    session: None,
                    force: false,
                },
            )?;
        }
        KeyCode::Char('z') => {
            if let Some(id) = app.selected_id() {
                let is_sleeping = app
                    .state
                    .sessions
                    .get(&id)
                    .is_some_and(|s| s.status == SessionStatus::Sleeping);
                if is_sleeping {
                    send(writer, &Request::Wake { session: id })?;
                } else {
                    send(writer, &Request::Sleep { session: id })?;
                }
            }
        }
        KeyCode::Char(' ') => crate::menu::open_menu(app),
        KeyCode::Char('?') => crate::help::open_help(app),
        KeyCode::Char(':') => app.open_command_line(String::new()),
        KeyCode::Char('/') => {
            crate::drafts::open_line(app, '/');
            app.status = crate::commands::slash_line_status(app);
        }
        KeyCode::Char('!') => {
            crate::drafts::open_line(app, '!');
            app.status = tr!("在選取 session 的工作目錄執行 shell 命令 (!<命令>)");
        }
        KeyCode::Enter if app.view == CenterView::Grid => app.view = CenterView::Transcript,
        KeyCode::Char(c @ '1'..='4') if app.view == CenterView::Grid => {
            let slot = (c as usize) - ('1' as usize);
            if crate::project::select_grid_slot(app, slot) {
                writer.set_active(&app.active_host);
            }
        }
        KeyCode::Enter if app.view == CenterView::Tasks => crate::tasks::jump_to_assignee(app),
        KeyCode::Char('x') if app.view == CenterView::Tasks => {
            crate::tasks::delete_selected_task(app, writer)?;
        }
        KeyCode::Enter | KeyCode::Char('v') if app.view == CenterView::Diff => {
            toggle_collapse_current_file(app)
        }
        KeyCode::Char('X') if app.view == CenterView::Diff => discard_diff(app, writer, false)?,
        KeyCode::Char('e') if app.view == CenterView::Diff => {
            if let Some((rel, line)) = crate::diff::current_file_and_line(app) {
                let root = app.search_root();
                let full = root.join(&rel);
                if full.is_file() {
                    app.pending_editor = Some((full, line));
                } else {
                    app.status = tr!("找不到檔案：{path}", path = rel);
                }
            } else {
                app.status = tr!("目前位置沒有可編輯的檔案");
            }
        }
        KeyCode::Enter | KeyCode::Char('i') => {
            if let Some(q) = app.selected_question() {
                crate::menu::start_question_picker(app, &q);
            } else if !crate::menu::start_limit_picker(app) {
                app.start_prompt();
            }
        }
        KeyCode::Char('w') => {
            app.jump_to_pending();
            writer.set_active(&app.active_host);
        }
        KeyCode::Char('n') => crate::menu::start_spawn_picker(app),
        KeyCode::Char('f') => crate::search::open(app, None),
        KeyCode::Char('m') => {
            crate::drafts::open(app, Mode::Message);
            app.status = tr!("輸入要送給選取 session 的訊息");
        }
        KeyCode::Char('a') => respond_permission(app, writer, Decision::Allow)?,
        KeyCode::Char('A') => respond_permission(app, writer, Decision::AllowAlways)?,
        KeyCode::Char('d') => respond_permission(app, writer, Decision::Deny)?,
        KeyCode::Char('x') => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::Cancel { session: id })?;
                app.status = tr!("已送出中斷");
            }
        }
        KeyCode::Char('S') => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::SendNow { session: id })?;
                app.status = tr!("已要求立即送出等待中的提示詞");
            }
        }
        KeyCode::Char('K') => {
            if let Some(id) = app.selected_id() {
                send(writer, &Request::Kill { session: id })?;
                app.status = tr!("已送出結束");
            }
        }
        KeyCode::Char('r') => {
            send(writer, &Request::Snapshot)?;
            if app.view == CenterView::Diff {
                request_selected_diff(app, writer)?;
            } else if app.view == CenterView::Worktrees {
                send(writer, &Request::WorktreeList)?;
            }
            app.status = tr!("已要求重整");
        }
        KeyCode::Char('t') => {
            app.raw_md = !app.raw_md;
            app.md_cache = None;
            app.selection = None;
            app.status = if app.raw_md {
                tr!("逐字稿顯示：原始文字")
            } else {
                tr!("逐字稿顯示：Markdown 渲染")
            };
        }
        KeyCode::F(2) => {
            app.mouse_capture = !app.mouse_capture;
            set_mouse_capture(app.mouse_capture)?;
            app.status = if app.mouse_capture {
                tr!("滑鼠擷取：開 (可拖曳選取中央區塊並自動複製；Shift+拖曳可原生選取)")
            } else {
                tr!("滑鼠擷取：關 (可直接拖曳選取複製；滾輪用終端機 alternate scroll)")
            };
        }
        KeyCode::Char('T') => toggle_thoughts(app),
        KeyCode::Char('p') => app.toggle_projects_focus(),
        KeyCode::Char(c @ (',' | '.')) => {
            if crate::strip::cycle(app, if c == ',' { -1 } else { 1 }) {
                writer.set_active(&app.active_host);
            }
        }
        KeyCode::Char('P') => {
            crate::app::toggle_scope(app, None);
            writer.set_active(&app.active_host);
        }
        KeyCode::Char('E') => crate::app::toggle_ended(app, None),
        KeyCode::Char('O') => toggle_tools(app),
        KeyCode::Char('U') => toggle_long(app),
        KeyCode::Char('L') => app.cycle_layout(),
        KeyCode::Char('b') => app.toggle_bus(),
        KeyCode::Char('F') => crate::app::toggle_flow(app),
        KeyCode::Char('V') => crate::project::toggle_grid(app),
        KeyCode::Esc => {
            app.selection = None;
            app.sidebar_focus = None;
            app.bus_overlay = false;
            app.diff_discard_armed = None;
            app.status = tr!("已清除選取");
        }
        KeyCode::Char('Y') => copy_main_pane(app, None),
        KeyCode::PageUp => scroll_transcript(app, -1),
        KeyCode::PageDown => scroll_transcript(app, 1),
        KeyCode::Home => {
            if app.view == CenterView::Diff {
                app.diff_discard_armed = None;
                app.diff_cursor = 0;
            } else if app.view == CenterView::Tasks {
                app.task_cursor = 0;
            } else {
                app.transcript_scroll = Some(0);
            }
        }
        KeyCode::End => {
            if app.view == CenterView::Diff {
                app.diff_discard_armed = None;
                app.diff_cursor = app.diff_lines.len().saturating_sub(1);
            } else if app.view == CenterView::Tasks {
                crate::tasks::move_task_cursor(app, i32::MAX);
            } else {
                app.transcript_scroll = None;
            }
        }
        KeyCode::Char('{') => jump_hunk(app, false),
        KeyCode::Char('}') => jump_hunk(app, true),
        KeyCode::Char('(') | KeyCode::Char('<') => jump_file(app, false),
        KeyCode::Char(')') | KeyCode::Char('>') => jump_file(app, true),
        // Accidental typing in `Normal` mode: prompt to enter input mode instead of silently ignoring.
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
                && !c.is_control() =>
        {
            app.nudge_input();
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn handle_input_mode(
    app: &mut App,
    writer: &mut HostRouter,
    key: KeyEvent,
) -> Result<()> {
    // Any keystroke invalidates mouse selection (char indices have changed).
    app.input_sel = None;
    // A chosen row belongs to the name typed when it was chosen.
    let typed = crate::commands::slash_name(app).map(str::to_string);
    app.slash_sel = app
        .slash_sel
        .take()
        .filter(|(name, _)| Some(name) == typed.as_ref());
    // `@` file suggestions: reset selection index on query change; Up/Down/Ctrl-N/Ctrl-P move, Tab accepts.
    if let Some((start, cands)) = at_candidates(app) {
        let tok = at_token_text(app);
        if app.at_sel.0 != tok {
            app.at_sel = (tok, 0);
        }
        let n = cands.len();
        if let Some(row) = list_step(&key, app.at_sel.1, n) {
            app.at_sel.1 = row;
            return Ok(());
        }
        match key.code {
            KeyCode::Tab | KeyCode::Enter if key.modifiers.is_empty() => {
                if let Some(cand) = cands.get(app.at_sel.1.min(n.saturating_sub(1))) {
                    accept_at_candidate(app, start, cand);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    if let Some(list) = crate::commands::slash_list(app) {
        if let Some(row) = list_step(&key, list.selected, list.names.len()) {
            let typed = crate::commands::slash_name(app).unwrap_or_default();
            app.slash_sel = Some((typed.to_string(), row));
            return Ok(());
        }
        let picks = match key.code {
            KeyCode::Tab => key.modifiers.is_empty(),
            // A half-typed name is completed first, so `/cl` never runs `/clear` by itself.
            KeyCode::Enter => {
                !list.sends
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL)
            }
            _ => false,
        };
        if picks {
            if let Some(name) = list.names.get(list.selected) {
                accept_slash_command(app, name);
            }
            return Ok(());
        }
    }
    // Ahead of completion: an empty input has nothing to complete.
    if app.mode == Mode::Prompt
        && app.input.is_empty()
        && key.modifiers.is_empty()
        && matches!(key.code, KeyCode::Tab | KeyCode::Right)
    {
        if let Some(text) = crate::suggest::offered(app) {
            app.input_cursor = text.chars().count();
            app.input = text;
            return Ok(());
        }
    }
    match key.code {
        KeyCode::Esc => {
            app.slash_sel = None;
            if matches!(app.mode, Mode::Prompt | Mode::Message) {
                crate::drafts::leave(app);
            }
            app.mode = Mode::Normal;
            app.prompt_history.reset();
            app.command_history.reset();
            app.input.clear();
            app.input_cursor = 0;
            app.spawn_target = None;
            app.spawn_host = None;
            app.spawn_cwd = None;
            app.spawn_effort = None;
            app.spawn_variants.clear();
            app.pending_prompt_draft = None;
            app.pending_spawn_attachments.clear();
        }
        // Ctrl-W is bound to "delete previous word" (readline); worktree toggle uses Ctrl-T.
        KeyCode::Char('t')
            if key.modifiers.contains(KeyModifiers::CONTROL) && app.mode == Mode::Spawn =>
        {
            app.spawn_worktree = !app.spawn_worktree;
            app.status = tr!(
                "worktree = {state}",
                state = if app.spawn_worktree { "on" } else { "off" }
            );
        }
        KeyCode::Char('t')
            if key.modifiers.contains(KeyModifiers::CONTROL) && app.mode == Mode::Prompt =>
        {
            crate::redirect::start(app, "");
        }
        KeyCode::Char('o')
            if key.modifiers.contains(KeyModifiers::CONTROL) && app.mode == Mode::Spawn =>
        {
            if let Some(host) = app.cycle_spawn_host() {
                // A bypass confirmation was given for the previous host.
                app.spawn_bypass_armed = false;
                app.status = tr!("目標主機 = {host}", host = host);
            }
        }
        KeyCode::BackTab if app.mode == Mode::Spawn => {
            cycle_spawn_permission(app);
        }
        KeyCode::Char('f')
            if key.modifiers.contains(KeyModifiers::CONTROL) && app.mode == Mode::Spawn =>
        {
            // Effort is unspecified by default; Ctrl-F cycles default -> levels -> default.
            let levels: Vec<String> = if app.spawn_variants.is_empty() {
                ertangle_adapter::EFFORT_LEVELS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else {
                ertangle_adapter::EFFORT_LEVELS
                    .iter()
                    .filter(|l| app.spawn_variants.iter().any(|v| v == *l))
                    .map(|s| s.to_string())
                    .collect()
            };
            app.spawn_effort = match &app.spawn_effort {
                None => levels.first().cloned(),
                Some(cur) => levels
                    .iter()
                    .position(|l| l == cur)
                    .and_then(|i| levels.get(i + 1).cloned()),
            };
            app.status = tr!(
                "effort = {effort}",
                effort = app.spawn_effort.clone().unwrap_or_else(|| tr!("預設"))
            );
        }
        KeyCode::Char('r')
            if key.modifiers.contains(KeyModifiers::CONTROL) && app.mode == Mode::Spawn =>
        {
            app.spawn_role = match app.spawn_role {
                Role::Worker => Role::Coordinator,
                Role::Coordinator => Role::Reviewer,
                _ => Role::Worker,
            };
            app.status = tr!("角色 = {role}", role = app.spawn_role.id());
        }
        KeyCode::Tab if app.mode == Mode::Command => complete_command(app),
        // When input starts with `/`, submitting sends it as an agent slash command (`submit_prompt_or_route`), so Tab completes those.
        KeyCode::Tab if app.mode == Mode::Prompt && app.input.trim_start().starts_with('/') => {
            complete_command(app)
        }
        KeyCode::Tab if matches!(app.mode, Mode::Prompt | Mode::Spawn | Mode::Message) => {
            complete_attachment_path(app)
        }
        KeyCode::Char('v')
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(app.mode, Mode::Prompt | Mode::Spawn | Mode::Message) =>
        {
            paste_clipboard_image(app, crate::clipboard_image::clipboard_image);
        }
        KeyCode::Up | KeyCode::Down if is_multiline(app.mode) || app.mode == Mode::Command => {
            let up = key.code == KeyCode::Up;
            if !move_cursor_row(app, up) && matches!(app.mode, Mode::Prompt | Mode::Command) {
                recall_history(app, up);
            }
        }
        KeyCode::Enter
            if is_multiline(app.mode)
                && (key.modifiers.contains(KeyModifiers::SHIFT)
                    || key.modifiers.contains(KeyModifiers::CONTROL)) =>
        {
            insert_input(app, '\n');
        }
        KeyCode::Char('j')
            if key.modifiers.contains(KeyModifiers::CONTROL) && is_multiline(app.mode) =>
        {
            insert_input(app, '\n');
        }
        KeyCode::Char(c @ ('p' | 'n'))
            if key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(app.mode, Mode::Prompt | Mode::Command) =>
        {
            recall_history(app, c == 'p');
        }
        KeyCode::Backspace if key.modifiers.contains(KeyModifiers::SUPER) => {
            delete_to_line_start(app);
        }
        KeyCode::Backspace
            if key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            delete_word_back(app);
        }
        KeyCode::Backspace => backspace_input(app),
        KeyCode::Delete
            if key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            delete_word_forward(app);
        }
        KeyCode::Delete => delete_input(app),
        KeyCode::Left if key.modifiers.contains(KeyModifiers::SUPER) => {
            app.input_cursor = crate::inputbox::line_bounds(&app.input, app.input_cursor).0;
        }
        KeyCode::Left
            if key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            move_word_left(app);
        }
        KeyCode::Left => app.input_cursor = app.input_cursor.saturating_sub(1),
        KeyCode::Right if key.modifiers.contains(KeyModifiers::SUPER) => {
            app.input_cursor = crate::inputbox::line_bounds(&app.input, app.input_cursor).1;
        }
        KeyCode::Right
            if key.modifiers.contains(KeyModifiers::ALT)
                || key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            move_word_right(app);
        }
        KeyCode::Right => {
            let n = app.input.chars().count();
            app.input_cursor = (app.input_cursor + 1).min(n);
        }
        KeyCode::Home => {
            app.input_cursor = crate::inputbox::line_bounds(&app.input, app.input_cursor).0
        }
        KeyCode::End => {
            app.input_cursor = crate::inputbox::line_bounds(&app.input, app.input_cursor).1
        }
        KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.input_cursor = crate::inputbox::line_bounds(&app.input, app.input_cursor).0;
        }
        KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.input_cursor = crate::inputbox::line_bounds(&app.input, app.input_cursor).1;
        }
        KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::ALT) => {
            move_word_left(app);
        }
        KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::ALT) => {
            move_word_right(app);
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::ALT) => {
            delete_word_forward(app);
        }
        KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            delete_word_back(app);
        }
        KeyCode::Char('k') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            delete_to_line_end(app);
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            delete_to_line_start(app);
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
        {
            insert_input(app, c);
        }
        KeyCode::Enter => {
            let text = std::mem::take(&mut app.input);
            app.input_cursor = 0;
            let mode = app.mode;
            app.mode = Mode::Normal;
            let queue = key.modifiers.contains(KeyModifiers::ALT);
            match mode {
                Mode::Prompt => {
                    app.prompt_history.push(&text);
                    let session = app.selected_id();
                    let sent = if queue {
                        crate::commands::queue_prompt(app, writer, &text)
                    } else {
                        submit_prompt_or_route(app, writer, &text)
                    };
                    if sent.is_err() {
                        crate::drafts::put_back(app, session, text, mode);
                    }
                    sent?;
                }
                Mode::Spawn => submit_spawn(app, writer, &text)?,
                Mode::Message => {
                    let session = app.selected_id();
                    let sent = send_message(app, writer, &text);
                    if session.is_none() || sent.is_err() {
                        crate::drafts::put_back(app, session, text, mode);
                    }
                    sent?;
                }
                Mode::Review => send_review_comment(app, writer, text)?,
                Mode::PairCode => crate::xhost::submit_code(app, writer, &text)?,
                Mode::Command => {
                    app.command_history.push(&text);
                    execute_command(app, writer, &text)?;
                }
                Mode::Jump => execute_jump(app, writer, &text)?,
                Mode::Normal
                | Mode::Menu
                | Mode::Pick
                | Mode::Help
                | Mode::Search
                | Mode::Settings
                | Mode::Qr
                | Mode::Quota
                | Mode::Ps
                | Mode::Hosts => {}
            }
        }
        _ => {}
    }
    Ok(())
}

/// The row `key` moves to in an open suggestion list of `n` rows, wrapping around; `None` when
/// the key does not move in it.
fn list_step(key: &KeyEvent, row: usize, n: usize) -> Option<usize> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let down = match key.code {
        KeyCode::Down => true,
        KeyCode::Up => false,
        KeyCode::Char('n') if ctrl => true,
        KeyCode::Char('p') if ctrl => false,
        _ => return None,
    };
    let step = if down { 1 } else { n.saturating_sub(1) };
    row.saturating_add(step).checked_rem(n)
}

/// Puts `/name ` in the box, for its arguments or a second `Enter`.
fn accept_slash_command(app: &mut App, name: &str) {
    app.input = format!("/{name} ");
    app.input_cursor = app.input.chars().count();
    app.slash_sel = None;
}

/// Content of the current `@token` (without `@`).
fn at_token_text(app: &App) -> String {
    crate::attach::current_at_token(&app.input, app.input_cursor)
        .map(|(_, t)| t)
        .unwrap_or_default()
}

/// File browsing and fuzzy search suggestions when typing `@` or `@xxx` in Prompt / Spawn / Message.
pub(crate) fn at_candidates(app: &App) -> Option<(usize, Vec<String>)> {
    if !matches!(app.mode, Mode::Prompt | Mode::Spawn | Mode::Message) {
        return None;
    }
    let (start, tok) = crate::attach::current_at_token(&app.input, app.input_cursor)?;
    let c = crate::attach::suggestions(&app.search_root(), &tok, 100);
    (!c.is_empty()).then_some((start, c))
}

/// Replace `@token` before the cursor with the selected suggestion: directories append `/` to continue browsing, files append a space to finish.
fn accept_at_candidate(app: &mut App, start: usize, path: &str) {
    let is_dir = path.ends_with('/');
    let rep = if is_dir {
        if path.contains(char::is_whitespace) {
            format!("@\"{path}")
        } else {
            format!("@{path}")
        }
    } else if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    };
    let s = byte_index(&app.input, start);
    let e = byte_index(&app.input, app.input_cursor);
    app.input.replace_range(s..e, &rep);
    app.input_cursor = start + rep.chars().count();
    if is_dir {
        app.at_sel = (path.to_string(), 0);
        app.status = tr!("瀏覽 {path}", path = path);
    } else {
        app.status = tr!("已選 {path}", path = path);
    }
}

/// Tab-complete `@path` before the cursor: completes uniquely if one match, or to the common prefix while listing candidates.
fn complete_attachment_path(app: &mut App) {
    let chars: Vec<char> = app.input.chars().collect();
    let cur = app.input_cursor.min(chars.len());
    let before: String = chars.get(..cur).unwrap_or(&[]).iter().collect();
    let Some(at) = before.rfind('@') else { return };
    if at > 0 && !before[..at].ends_with(char::is_whitespace) {
        return;
    }
    let prefix = &before[at + 1..];
    if prefix.contains(char::is_whitespace) {
        return;
    }
    let cands = crate::attach::complete_path(prefix);
    if cands.is_empty() {
        app.status = tr!("沒有符合的路徑");
        return;
    }
    let common = crate::attach::common_prefix(&cands);
    let new_prefix = if cands.len() == 1 {
        cands.first().cloned().unwrap_or_default()
    } else {
        common
    };
    if new_prefix.len() > prefix.len() {
        let start = byte_index(&app.input, before[..at + 1].chars().count());
        let end = byte_index(&app.input, cur);
        app.input.replace_range(start..end, &new_prefix);
        app.input_cursor = before[..at + 1].chars().count() + new_prefix.chars().count();
    }
    if cands.len() > 1 {
        let shown: Vec<&str> = cands.iter().take(8).map(String::as_str).collect();
        app.status = tr!(
            "候選：{list}",
            list = format!(
                "{}{}",
                shown.join("  "),
                if cands.len() > 8 { " …" } else { "" }
            )
        );
    }
}

/// Tab-complete `:` command line: completes if the first word matches a single command; otherwise completes to the common prefix and lists candidates.
#[cfg(test)]
pub(crate) fn complete_command_for_test(app: &mut App) {
    complete_command(app)
}

fn complete_command(app: &mut App) {
    // Matches the hint overlay (`line_hints`): ignore leading whitespace and `/` or `:` prefixes,
    // and offer only the active side's commands (ertangle for `:`, the agent's for `/`). Keep the original prefix intact.
    let body = app.input.trim_start().trim_start_matches(['/', ':']);
    if body.contains(char::is_whitespace) {
        if !app.on_slash_side() {
            complete_arg(app);
        }
        return;
    }
    let lead = app.input[..app.input.len() - body.len()].to_string();
    let cands: Vec<String> = crate::commands::line_hints(app)
        .into_iter()
        .map(|(n, _)| n)
        .filter(|n| !n.is_empty() && n.starts_with(body))
        .collect();
    match cands.len() {
        0 => {}
        1 => {
            let cand = cands.first().map_or("", |s| s.as_str());
            app.input = format!("{lead}{cand} ");
            app.input_cursor = app.input.chars().count();
        }
        _ => {
            app.input = format!("{lead}{}", crate::attach::common_prefix(&cands));
            app.input_cursor = app.input.chars().count();
            app.status = tr!("候選：{list}", list = cands.join(" "));
        }
    }
}

/// Tab-complete command arguments: completes uniquely (with a trailing space if more args can follow), or completes to common prefix and lists candidates.
fn complete_arg(app: &mut App) {
    let Some((cur, cands)) = crate::commands::arg_candidates(app, &app.input) else {
        return;
    };
    let names: Vec<&str> = cands.iter().map(|(v, _)| v.as_str()).collect();
    let Some(first) = names.first().copied() else {
        return;
    };
    // Use char-boundary-aware common_prefix to avoid splitting CJK paths mid-UTF-8 sequence.
    let owned: Vec<String> = names.iter().map(|v| (*v).to_string()).collect();
    let common = crate::attach::common_prefix(&owned);
    let head_len = app.input.len().saturating_sub(cur.len());
    let mut next = app.input.get(..head_len).unwrap_or_default().to_string();
    if names.len() == 1 {
        next.push_str(first);
        next.push(' ');
    } else {
        // Fuzzy-matched candidates may not start with `cur`; preserve user input instead of overwriting with a common prefix.
        if !common.is_empty() && names.iter().all(|n| n.starts_with(cur.as_str())) {
            next.push_str(&common);
        } else {
            next.push_str(&cur);
        }
        app.status = format!("候選：{}", names.join(" "));
    }
    app.input = next;
    app.input_cursor = app.input.chars().count();
}

/// Get the byte offset for a Unicode char index (returns string length if out of bounds).
pub(crate) fn byte_index(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

pub(crate) fn insert_input(app: &mut App, c: char) {
    let b = byte_index(&app.input, app.input_cursor);
    app.input.insert(b, c);
    app.input_cursor += 1;
}

pub(crate) fn insert_str_input(app: &mut App, s: &str) {
    if s.is_empty() {
        return;
    }
    let b = byte_index(&app.input, app.input_cursor);
    app.input.insert_str(b, s);
    app.input_cursor += s.chars().count();
}

pub(crate) fn backspace_input(app: &mut App) {
    if app.input_cursor == 0 {
        return;
    }
    let b = byte_index(&app.input, app.input_cursor - 1);
    app.input.remove(b);
    app.input_cursor -= 1;
}

pub(crate) fn delete_input(app: &mut App) {
    let n = app.input.chars().count();
    if app.input_cursor >= n {
        return;
    }
    let b = byte_index(&app.input, app.input_cursor);
    app.input.remove(b);
}

/// Previous word boundary (char index) before `cur`: skip spaces/newlines, then the word.
fn prev_word_start(chars: &[char], cur: usize) -> usize {
    let mut i = cur.min(chars.len());
    while i > 0 && chars.get(i - 1).is_some_and(|c| c.is_whitespace()) {
        i -= 1;
    }
    while i > 0 && chars.get(i - 1).is_some_and(|c| !c.is_whitespace()) {
        i -= 1;
    }
    i
}

/// Next word boundary (char index) after `cur`: skip spaces/newlines, then the word.
fn next_word_end(chars: &[char], cur: usize) -> usize {
    let mut i = cur.min(chars.len());
    while i < chars.len() && chars.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    while i < chars.len() && chars.get(i).is_some_and(|c| !c.is_whitespace()) {
        i += 1;
    }
    i
}

pub(crate) fn move_word_left(app: &mut App) {
    let chars: Vec<char> = app.input.chars().collect();
    app.input_cursor = prev_word_start(&chars, app.input_cursor);
}

pub(crate) fn move_word_right(app: &mut App) {
    let chars: Vec<char> = app.input.chars().collect();
    app.input_cursor = next_word_end(&chars, app.input_cursor);
}

pub(crate) fn delete_word_back(app: &mut App) {
    let chars: Vec<char> = app.input.chars().collect();
    let start = prev_word_start(&chars, app.input_cursor);
    if app.input_cursor > start {
        let b_start = byte_index(&app.input, start);
        let b_end = byte_index(&app.input, app.input_cursor);
        app.input.drain(b_start..b_end);
        app.input_cursor = start;
    }
}

pub(crate) fn delete_word_forward(app: &mut App) {
    let chars: Vec<char> = app.input.chars().collect();
    let end = next_word_end(&chars, app.input_cursor);
    if end > app.input_cursor {
        let b_start = byte_index(&app.input, app.input_cursor);
        let b_end = byte_index(&app.input, end);
        app.input.drain(b_start..b_end);
    }
}

pub(crate) fn delete_to_line_start(app: &mut App) {
    let (start, _) = crate::inputbox::line_bounds(&app.input, app.input_cursor);
    if app.input_cursor > start {
        let b_start = byte_index(&app.input, start);
        let b_end = byte_index(&app.input, app.input_cursor);
        app.input.drain(b_start..b_end);
        app.input_cursor = start;
    }
}

pub(crate) fn delete_to_line_end(app: &mut App) {
    let (_, end) = crate::inputbox::line_bounds(&app.input, app.input_cursor);
    if end > app.input_cursor {
        let b_start = byte_index(&app.input, app.input_cursor);
        let b_end = byte_index(&app.input, end);
        app.input.drain(b_start..b_end);
    } else {
        let total = app.input.chars().count();
        if app.input_cursor < total {
            delete_input(app);
        }
    }
}

/// Paste (bracketed paste): inserts only into the active input box; converts newlines to spaces for single-line inputs.
pub(crate) fn handle_paste(app: &mut App, text: &str) {
    handle_paste_with(app, text, crate::clipboard_image::clipboard_image);
}

/// [`handle_paste`] with an injectable clipboard image source.
pub(crate) fn handle_paste_with(
    app: &mut App,
    text: &str,
    image: impl FnOnce() -> Result<std::path::PathBuf, String>,
) {
    // Some terminals send an empty bracketed paste (Ctrl+Shift+V / Cmd+V) when the clipboard holds an image.
    if text.is_empty() && matches!(app.mode, Mode::Prompt | Mode::Spawn | Mode::Message) {
        paste_clipboard_image(app, image);
        return;
    }
    if app.mode == Mode::Pick && crate::menu::paste_custom(app, text) {
        return;
    }
    if app.mode == Mode::Hosts {
        crate::host_panel::paste(app, text);
        return;
    }
    // Switch directly into input mode when pasting in `Normal` mode; otherwise text would go into the hidden
    // input box and look unresponsive.
    if app.mode == Mode::Normal && !text.trim().is_empty() {
        crate::drafts::open_at_end(app, Mode::Prompt);
        app.status = tr!("已切換到輸入模式");
    }
    // Dropping a file into the terminal pastes its path: convert to an `@path` attachment reference.
    if matches!(app.mode, Mode::Prompt | Mode::Spawn | Mode::Message) {
        if let Some(r) = crate::attach::pasted_file_ref(text) {
            insert_str_input(app, &r);
            app.status = "已加入附件引用 (送出時一併附上)".into();
            return;
        }
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let sanitized = if is_multiline(app.mode) {
        normalized
    } else {
        normalized.replace('\n', " ")
    };
    insert_str_input(app, &sanitized);
    if app.mode == Mode::Search {
        crate::search::query_changed(app);
    }
}

/// Up/Down input history recall (Prompt and Command each keep their own history).
pub(crate) fn recall_history(app: &mut App, older: bool) {
    let cur = app.input.clone();
    let hist = if app.mode == Mode::Command {
        &mut app.command_history
    } else {
        &mut app.prompt_history
    };
    let got = if older { hist.prev(&cur) } else { hist.next() };
    if let Some(t) = got {
        app.input_cursor = t.chars().count();
        app.input = t;
    }
}

/// Modes whose input box supports multiline text (Ctrl-J / Shift-Enter inserts newline; paste preserves newlines).
pub(crate) fn is_multiline(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Prompt | Mode::Spawn | Mode::Message | Mode::Review
    )
}

/// Move cursor vertically within multiline content; returns `false` at the top/bottom row (or single row) to delegate to history.
pub(crate) fn move_cursor_row(app: &mut App, up: bool) -> bool {
    if !is_multiline(app.mode) {
        return false;
    }
    let rows = crate::inputbox::rows(&app.input, app.input_inner_w);
    let (r, col) = crate::inputbox::cursor_pos(&app.input, &rows, app.input_cursor);
    let target = if up {
        match r.checked_sub(1) {
            Some(t) => t,
            None => return false,
        }
    } else if r + 1 < rows.len() {
        r + 1
    } else {
        return false;
    };
    app.input_cursor = crate::inputbox::index_at(&app.input, &rows, target, col);
    true
}

/// Cycle `app.spawn_permission` through `None -> Ask -> Auto -> Bypass -> None` and reset `spawn_bypass_armed`.
fn cycle_spawn_permission(app: &mut App) {
    app.spawn_permission = match app.spawn_permission {
        None => Some(PermissionPolicy::Ask),
        Some(PermissionPolicy::Ask) => Some(PermissionPolicy::Auto),
        Some(PermissionPolicy::Auto) => Some(PermissionPolicy::Bypass),
        Some(PermissionPolicy::Bypass) => None,
    };
    app.spawn_bypass_armed = false;
    app.status = tr!(
        "權限 = {permission}",
        permission = app
            .spawn_permission
            .map_or_else(|| tr!("預設(config)"), |p| p.id().to_string())
    );
}

/// Open the review comment input for the diff line under the cursor (`c` in the Diff view).
pub(crate) fn start_review_comment(app: &mut App) {
    app.mode = Mode::Review;
    app.input.clear();
    app.input_cursor = 0;
    let loc = app.current_diff_location();
    app.review_target = app.selected_id().map(|id| (id, loc.clone()));
    app.status = tr!("對 `{loc}` 留下審查註解 (Enter 送回 agent)", loc = loc);
}

/// Send the comment to the session and line it was opened for, whatever is selected now. The input
/// history keeps a comment that cannot be sent.
fn send_review_comment(app: &mut App, writer: &mut HostRouter, comment: String) -> Result<()> {
    let target = app.review_target.take();
    let Some((session, location)) = target.filter(|(id, _)| app.session_host(id).is_some()) else {
        app.prompt_history.push_unsent(&comment);
        app.status = tr!("沒有 session 可以收，註解在輸入紀錄 (輸入 prompt 時按 ↑ 取回)");
        return Ok(());
    };
    let request = Request::ReviewComment {
        session,
        location,
        comment: comment.clone(),
    };
    let sent = send(writer, &request);
    if sent.is_err() {
        app.prompt_history.push_unsent(&comment);
    }
    sent
}

/// Send `text` to the selected session as a bus message.
fn send_message(app: &mut App, writer: &mut HostRouter, text: &str) -> Result<()> {
    let Some(id) = app.selected_id() else {
        app.status = tr!("沒有選取的 session");
        return Ok(());
    };
    send(
        writer,
        &Request::BusSend {
            from: None,
            to: Target::Direct(id),
            kind: MsgKind::Chat,
            body: text.to_string(),
            reply_to: None,
            project: None,
        },
    )?;
    app.status = tr!("已送出訊息");
    Ok(())
}
