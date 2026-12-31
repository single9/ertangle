#![expect(unused_imports, reason = "內部模組共用之跨模組 re-export 項目")]
//! `ertangle-tui` — terminal-native async multi-agent dashboard.
//!
//! Provides a three-column (or adaptive two-column / tabbed) interactive UI:
//! * Left: session list, status symbols, and unread indicators;
//! * Center: transcript (with Markdown rendering), worktree diff, worktrees list, or tasks view;
//! * Right: bus messages, task board, and pending approvals.
//!
//! The transcript area supports Markdown rendering (see [`markdown`]), page scrolling, and "follow latest",
//! and can toggle between rendered and raw text with `t`.

mod app;
mod approval;
mod attach;
mod autostart;
mod clipboard;
mod clipboard_image;
mod columns;
mod commands;
mod diff;
mod drafts;
mod draw;
mod flow;
mod help;
mod highlighting;
mod hints;
mod history;
mod host_panel;
mod host_table;
mod hover;
mod hyperlink;
mod input;
mod inputbox;
mod logical;
mod markdown;
mod menu;
mod mouse;
mod notice;
mod notify;
mod passthrough;
mod paths;
mod preview;
mod project;
mod prompt_time;
mod ps;
mod quota;
mod quota_note;
mod redirect;
mod reload;
mod remote_tree;
mod search;
mod settings;
mod sidebar;
mod strip;
mod suggest;
mod tasks;
mod term_reply;
mod theme;
mod ui;
mod upgrade;
mod xhost;

pub(crate) use app::*;
pub(crate) use clipboard::*;
pub(crate) use commands::*;
pub(crate) use diff::*;
pub(crate) use draw::*;
pub(crate) use input::*;
pub(crate) use mouse::*;

pub(crate) use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
pub(crate) use ertangle_core::{
    now_millis, AgentKind, Artifact, BusMessage, Decision, MsgKind, PermissionPolicy, Role,
    Session, SessionId, SessionStatus, State, Target, WorktreeInfo,
};
pub(crate) use ratatui::layout::{Constraint, Direction, Layout, Rect};
pub(crate) use ratatui::style::{Color, Modifier, Style};
pub(crate) use ratatui::text::{Line, Span};
pub(crate) use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Wrap,
};
pub(crate) use ratatui::{Frame as TuiFrame, Terminal};
pub(crate) use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use anyhow::Result;
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event as CtEvent, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ertangle_daemon::Client;
use ertangle_protocol::Request;
use ratatui::backend::CrosstermBackend;
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tr::tr;

pub(crate) mod hosts;
pub use host_table::peer_table;
pub(crate) use hosts::*;

/// Launch the TUI (ensures the daemon is running first).
pub fn run(initial_project: Option<std::path::PathBuf>) -> Result<()> {
    if let Some(ref p) = initial_project {
        if !p.exists() || !p.is_dir() {
            anyhow::bail!("{}: {}", tr!("專案目錄不存在或不是目錄"), p.display());
        }
    }
    ertangle_daemon::ensure_daemon()?;

    let mut client = Client::connect()?;
    let client_token = ertangle_daemon::get_client_token();
    client.send(&Request::Hello {
        caps: vec![ertangle_protocol::CAP_EVENTS_V1_14.into()],
        client: "tui".into(),
        since: None,
        token: client_token,
        epoch: None,
    })?;
    let writer = client.try_clone_stream()?;
    let mut router = HostRouter::single(writer);

    let (tx, rx) = mpsc::channel::<HostEvent>();
    let mut hosts = HostManager::new(tx);
    hosts.add("local", HostConnectSpec::Local, Some(client), true);

    // One connection thread per viewable host.
    let global_dir = crate::paths::config_dir();
    let cwd = std::env::current_dir().unwrap_or_default();
    let cfg = ertangle_daemon::config::Config::load(&global_dir, &cwd);
    for (name, r) in cfg.hosts.iter().filter(|(_, r)| hosts::is_viewable(r)) {
        let spec = HostConnectSpec::paired(name, &r.addr, r.resolve_token());
        hosts.add(name, spec, None, true);
    }

    let binary = reload::BinaryStamp::current();
    let mut terminal = setup_terminal()?;
    let result = event_loop(
        &mut terminal,
        &mut router,
        rx,
        hosts,
        initial_project,
        binary.clone(),
    );
    restore_terminal(&mut terminal)?;
    let (reload, last_line) = result?;
    if let Some(line) = last_line {
        println!("{line}");
    }
    match (reload, binary) {
        (true, Some(binary)) => reexec(&binary.path),
        _ => {
            if ertangle_daemon::update::in_progress() {
                let log = ertangle_daemon::update::log_path().display().to_string();
                println!("{}", tr!("更新仍在背景進行，紀錄：{log}", log = log));
            }
            Ok(())
        }
    }
}

/// Replaces this process with the installed binary, keeping the arguments. Only returns on
/// failure; the terminal must already be restored.
fn reexec(path: &std::path::Path) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let e = std::process::Command::new(path)
        .args(std::env::args_os().skip(1))
        .exec();
    anyhow::bail!("{}", tr!("無法重新啟動 TUI：{e}", e = e))
}

/// `ertangle - <project_root_name>`; falls back to `ertangle` if unavailable.
fn window_title(app: &App) -> String {
    let name = std::path::Path::new(&app.home_project)
        .file_name()
        .map(|n| n.to_string_lossy().replace(|c: char| c.is_control(), ""))
        .unwrap_or_default();
    if name.is_empty() {
        "ertangle".to_string()
    } else {
        format!("ertangle - {name}")
    }
}

/// Title prefix: `◆ ` if any host has pending approvals/questions (or a session waiting approval),
/// `● ` if any session is running, or empty when all idle.
pub(crate) fn status_prefix(app: &App) -> &'static str {
    use ertangle_core::SessionStatus as S;
    let mut busy = false;
    for (host, state) in app.host_states() {
        if !state.pending_permissions.is_empty() || !state.pending_questions.is_empty() {
            return "◆ ";
        }
        for sess in state.sessions.values() {
            if host == "local" && sess.project_root() != app.home_project {
                continue;
            }
            match sess.status {
                S::WaitingApproval => return "◆ ",
                S::Busy | S::Starting => busy = true,
                _ => {}
            }
        }
    }
    if busy {
        "● "
    } else {
        ""
    }
}

fn setup_terminal() -> Result<Terminal<CrosstermBackend<io::Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    enter_tui_modes(&mut stdout)?;
    let backend = CrosstermBackend::new(stdout);
    Ok(Terminal::new(backend)?)
}

/// Switches the terminal into the TUI's alternate screen and input modes (raw mode is handled by callers).
fn enter_tui_modes(stdout: &mut impl Write) -> io::Result<()> {
    // Capture mouse by default: allows drag-selecting the center pane with OSC 52 copy and wheel scrolling.
    // Press `F2` to disable capture for native terminal selection (Shift+drag also bypasses in most terminals).
    // Also keep DECSET 1007 so mouse wheel still maps to Up/Down to scroll the transcript when capture is off.
    // Emit Kitty keyboard enhancement (`\x1b[>1u`) directly without querying `supports_keyboard_enhancement()`:
    // unsupported terminals silently ignore the CSI sequence, whereas querying can return Device Attributes
    // (`\x1b[>64;...c`) late over SSH/tmux and leak into the input box.
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
        EnableMouseCapture,
        // Focus reporting: skip notifications for the focused, currently viewed session.
        EnableFocusChange
    )?;
    write!(stdout, "\x1b[?1007h")?;
    // tmux (3.2-3.4) with `extended-keys on` does not recognize Kitty `\x1b[>1u`,
    // and needs xterm modifyOtherKeys (`\x1b[>4;2m`) to enable extended-keys for that pane.
    if std::env::var_os("TMUX").is_some() {
        write!(stdout, "\x1b[>4;2m")?;
    }
    // Include project name in window title to identify the project in window managers.
    // Push (XTWINOPS 22) original title first, and pop on exit to restore.
    write!(stdout, "\x1b[22;0t\x1b]0;ertangle\x07")?;
    stdout.flush()
}

/// RAII guard that hands the real terminal to a foreground child process (T141).
///
/// Creation leaves the alternate screen and disables raw mode; dropping it always re-enables raw
/// mode, re-enters the alternate screen, and clears the screen for a full redraw, so the TUI
/// recovers even when the child fails to start, exits non-zero, or is interrupted by Ctrl-C.
/// While suspended, SIGINT/SIGQUIT are caught by a no-op flag handler so Ctrl-C reaches only the
/// child (handlers are reset to default on `exec`) instead of killing the TUI.
struct SuspendGuard<'a> {
    terminal: &'a mut Terminal<CrosstermBackend<io::Stdout>>,
    signal_ids: Vec<signal_hook::SigId>,
}

impl<'a> SuspendGuard<'a> {
    fn suspend(terminal: &'a mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<Self> {
        let mut guard = SuspendGuard {
            terminal,
            signal_ids: Vec::new(),
        };
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGQUIT] {
            // A missing handler only means Ctrl-C may also stop the TUI; still allow the passthrough.
            if let Ok(id) = signal_hook::flag::register(sig, Arc::new(AtomicBool::new(false))) {
                guard.signal_ids.push(id);
            }
        }
        // On failure the guard is dropped here, which restores the TUI modes.
        restore_terminal(guard.terminal)?;
        Ok(guard)
    }
}

impl Drop for SuspendGuard<'_> {
    fn drop(&mut self) {
        // Drop cannot propagate errors; restoring as much as possible keeps the TUI usable.
        if let Err(e) = resume_terminal(self.terminal) {
            eprintln!("ertangle: failed to restore terminal: {e}");
        }
        for id in self.signal_ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

fn resume_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> io::Result<()> {
    enable_raw_mode()?;
    enter_tui_modes(terminal.backend_mut())?;
    terminal.hide_cursor()?;
    terminal.clear()
}

/// Suspends the TUI, runs `program args` in the foreground with inherited stdio, and restores the TUI.
///
/// The outer `Result` reports suspend failures; the inner one is the child's launch/exit result.
fn run_foreground(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    program: &str,
    args: &[String],
) -> Result<io::Result<std::process::ExitStatus>> {
    let _guard = SuspendGuard::suspend(terminal)?;
    Ok(std::process::Command::new(program).args(args).status())
}

/// Runs a queued `:login` / `:shell` / `:interactive` command and reports the outcome in the status bar.
fn launch_interactive(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    writer: &mut HostRouter,
    cmd: &passthrough::InteractiveCommand,
) -> Result<()> {
    let res = run_foreground(terminal, &cmd.program, &cmd.args)?;
    app.status = match res {
        Ok(st) if st.success() => tr!("已結束 {program}，回到 TUI", program = cmd.program),
        Ok(st) => tr!("{program} 結束：{code}", program = cmd.program, code = st),
        Err(e) => tr!("無法啟動 {program}：{e}", program = cmd.program, e = e),
    };
    if cmd.refresh_auth {
        send(writer, &Request::RefreshAuth)?;
    }
    Ok(())
}

/// Clears the whole screen and resets ratatui's diff baseline so the next `draw` repaints every cell.
///
/// Unlike `Terminal::clear`, this never queries the cursor position (CSI 6n): crossterm waits up to
/// 2 s for that reply and swallows pending input meanwhile, which stalls the UI on terminals that
/// don't answer DSR.
fn force_full_repaint(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> io::Result<()> {
    execute!(
        terminal.backend_mut(),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::All)
    )?;
    // The current buffer is already blank after the last draw; swapping makes it the diff baseline.
    terminal.swap_buffers();
    Ok(())
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
    let backend = terminal.backend_mut();
    if std::env::var_os("TMUX").is_some() {
        write!(backend, "\x1b[>4;0m")?;
    }
    write!(backend, "\x1b[?1007l\x1b[23;0t")?;
    execute!(
        backend,
        PopKeyboardEnhancementFlags,
        DisableBracketedPaste,
        DisableMouseCapture,
        DisableFocusChange,
        LeaveAlternateScreen
    )?;
    disable_raw_mode()?;
    terminal.show_cursor()?;
    Ok(())
}

/// Toggle full mouse capture (wheel events and clicking sessions); disabling restores native selection.
pub(crate) fn set_mouse_capture(on: bool) -> Result<()> {
    let mut out = io::stdout();
    if on {
        execute!(out, EnableMouseCapture)?;
    } else {
        execute!(out, DisableMouseCapture)?;
    }
    Ok(())
}

pub(crate) fn send(writer: &mut HostRouter, req: &Request) -> Result<()> {
    writer.send(req)
}

/// Skip an ANSI/VT escape sequence after consuming `\x1b`.
fn skip_escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.peek().copied() {
        // CSI sequence: ESC [ ... <0x40..=0x7E>
        Some('[') => {
            chars.next();
            for nc in chars.by_ref() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
        }
        // String-terminated sequences: OSC (]), DCS (P), SOS (X), PM (^), APC (_).
        Some(']' | 'P' | 'X' | '^' | '_') => {
            let allow_bel = chars.peek() == Some(&']');
            chars.next();
            while let Some(nc) = chars.next() {
                if (allow_bel && nc == '\x07') || nc == '\u{009c}' {
                    break;
                }
                if nc == '\x1b' && chars.peek() == Some(&'\\') {
                    chars.next();
                    break;
                }
            }
        }
        // nF / 2-byte ESC sequence: optional intermediate bytes 0x20..=0x2F, then final 0x30..=0x7E.
        Some(_) => {
            while let Some(&nc) = chars.peek() {
                chars.next();
                if ('0'..='~').contains(&nc) {
                    break;
                }
            }
        }
        None => {}
    }
}

/// Strip ANSI escape sequences and C0/C1 control characters, and expand tabs to 4-column stops,
/// so rendered cells never desynchronize Ratatui's buffer from the terminal cursor/SGR state.
pub(crate) fn sanitize_display_text(s: &str) -> std::borrow::Cow<'_, str> {
    // `0xc2` is the UTF-8 lead byte for C1 controls (`U+0080..=U+009F`), so normal ASCII + CJK take the fast path.
    if !s.bytes().any(|b| b < 0x20 || b == 0x7f || b == 0xc2) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut col = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            skip_escape_sequence(&mut chars);
        } else if c == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                out.push(' ');
            }
            col = col.saturating_add(spaces);
        } else if !c.is_control() {
            out.push(c);
            let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            col = col.saturating_add(w);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Execute host lifecycle actions queued by the UI (`:hosts`).
fn apply_host_requests(app: &mut App, router: &mut HostRouter, hosts: &mut HostManager) {
    for req in std::mem::take(&mut app.host_requests) {
        match req {
            host_panel::HostRequest::Control { host, ctl } => {
                if !hosts.control(&host, ctl) {
                    app.status = tr!("找不到主機 {host} 的連線", host = host);
                    continue;
                }
                match ctl {
                    HostControl::Disconnect => {
                        // Closing the socket wakes the reader thread, which then goes idle.
                        router.drop_writer(&host);
                        app.set_host_status(&host, HostStatus::Disconnected);
                    }
                    HostControl::Connect | HostControl::Retry => {
                        if app.hosts.get(&host).map(|h| &h.status) != Some(&HostStatus::Connected) {
                            if let Some(h) = app.hosts.get_mut(&host) {
                                h.next_retry = None;
                            }
                            app.set_host_status(&host, HostStatus::Reconnecting(tr!("連線中")));
                        }
                    }
                }
            }
            host_panel::HostRequest::Remove { name } => {
                hosts.remove(&name);
                router.drop_writer(&name);
                if app.active_host == name {
                    router.set_active("local");
                }
                app.remove_remote_host(&name);
            }
            host_panel::HostRequest::Add { name, addr, token } => {
                if hosts.contains(&name) {
                    continue;
                }
                let spec = HostConnectSpec::paired(&name, &addr, token);
                hosts.add(&name, spec, None, true);
            }
        }
    }
}

/// Apply one event from a host connection thread.
fn apply_host_event(app: &mut App, router: &mut HostRouter, hosts: &HostManager, event: HostEvent) {
    match event {
        HostEvent::Frame { host, frame } => {
            let local_snapshot =
                host == "local" && matches!(frame, ertangle_protocol::Frame::Snapshot { .. });
            app.apply_host_frame(&host, frame);
            if local_snapshot && app.startup_project_check.is_some() {
                let cfg = ertangle_daemon::config::Config::load(
                    &crate::paths::config_dir(),
                    &app.active_project,
                );
                app.check_startup_project(&cfg.tui.projects);
            }
            router.update_from_app(app);
            if let (Some((seq_arc, epoch_arc)), Some(h)) = (hosts.sync(&host), app.hosts.get(&host))
            {
                seq_arc.store(h.state.seq, Ordering::Relaxed);
                *epoch_arc.lock().unwrap_or_else(|e| e.into_inner()) = h.daemon_epoch.clone();
            }
        }
        HostEvent::Disconnected { host } => {
            app.set_host_status(&host, HostStatus::Reconnecting(tr!("重連中")));
            if host == app.active_host {
                app.disconnected = true;
                app.status = tr!("與 {host} 連線中斷，正在重連…", host = host);
            }
        }
        HostEvent::Reconnected {
            host,
            writer: new_stream,
        } => {
            router.set_writer(&host, new_stream);
            if host == "local" {
                app.local_reconnected = true;
            }
            app.set_host_status(&host, HostStatus::Connected);
            if host == app.active_host {
                app.disconnected = false;
                app.status = tr!("已重新連線至 {host}", host = host);
            }
        }
        HostEvent::ConnectFailed {
            host,
            error,
            retry_in,
        } => app.set_host_error(&host, &error, retry_in),
        HostEvent::Stopped { host } => {
            router.drop_writer(&host);
            app.set_host_status(&host, HostStatus::Disconnected);
        }
    }
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    writer: &mut HostRouter,
    rx: Receiver<HostEvent>,
    mut hosts: HostManager,
    initial_project: Option<std::path::PathBuf>,
    binary: Option<reload::BinaryStamp>,
) -> Result<(bool, Option<String>)> {
    highlighting::start();
    let mut app = App::with_project(initial_project);
    app.binary = binary;
    app.osc8 = crate::hyperlink::Osc8::detect();
    app.prompt_history = history::History::load(Some(history::history_path("prompt")));
    app.command_history = history::History::load(Some(history::history_path("command")));
    strip::load_seen_failures(&mut app, paths::state_dir().join("tui-seen-failures.json"));
    let mut dirty = true;
    let mut last_draw = std::time::Instant::now();
    let mut last_title = String::new();
    let mut prev_snapshot: Option<crate::app::RenderSnapshot> = None;

    loop {
        loop {
            match rx.try_recv() {
                Ok(event) => {
                    apply_host_event(&mut app, writer, &hosts, event);
                    dirty = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if !app.disconnected {
                        app.disconnected = true;
                        app.status =
                            tr!("daemon 連線已中斷 (可能被關閉了)。畫面是最後的狀態，按 q 離開後重新啟動");
                        dirty = true;
                    }
                    break;
                }
            }
        }

        drafts::sync(&mut app);

        if let Some(stamp) = &app.binary {
            app.upgrader.watch(stamp);
            app.upgrader.check_releases(stamp);
        }
        let (line, changed) = app.upgrader.poll();
        if let Some(line) = line {
            app.status = line;
        }
        dirty |= changed;
        if let Some(line) = app.autostart.poll() {
            app.status = line;
            if let Some(settings) = app.settings.as_mut() {
                settings.autostart = autostart::enabled();
            }
            dirty = true;
        }

        // Leave before reading more input, which the new process would not get.
        if app.reload_requested {
            break;
        }

        // Write notifications directly to stdout between draws (same approach as OSC 52 copy).
        if !app.notify.pending.is_empty() {
            if let Some(err) = app.notify.flush(&mut io::stdout().lock()) {
                app.status = err;
            }
        }

        let title = format!("{}{}", status_prefix(&app), window_title(&app));
        if title != last_title {
            // Update terminal title; ignore if unsupported or stdout is closed.
            let _ = write!(io::stdout(), "\x1b]0;{title}\x07");
            let _ = io::stdout().flush();
            last_title = title;
        }

        let was_picking = app.picker.is_some();
        dirty |= crate::menu::reconcile_question_picker(&mut app);
        xhost::flush_refresh(&mut app, writer);
        let mode_before = app.mode;
        xhost::auto_open_pair_prompt(&mut app);
        dirty |= app.mode != mode_before;
        app.auto_open_question();
        dirty |= app.picker.is_some() != was_picking;
        dirty |= app.rebuild_pending;
        dirty |= highlighting::take_progress();
        // Redraw only on state/input changes so idling costs no CPU. While any session
        // is busy, redraw every 120ms to animate the thinking spinner.
        let any_busy = app
            .state
            .sessions
            .values()
            .any(|s| s.status == SessionStatus::Busy);
        // T77: a message packet is travelling across the Flow graph; animate it smoothly.
        let flow_motion = (app.view == crate::app::CenterView::Flow || app.bus_visible)
            && !app.flow_list
            && app.state.messages.last().is_some_and(|m| {
                ertangle_core::now_millis().saturating_sub(m.ts) < crate::flow::FLOW_PACKET_MS
            });
        let redraw_interval = if flow_motion {
            Duration::from_millis(60)
        } else if any_busy {
            Duration::from_millis(120)
        } else {
            Duration::from_secs(1)
        };
        if dirty || last_draw.elapsed() >= redraw_interval {
            last_draw = std::time::Instant::now();
            let size = terminal.size()?;
            let term_size = (size.width, size.height);
            let snap = app.render_snapshot(term_size);
            let needs_clear = prev_snapshot.as_ref() != Some(&snap);
            // DEC 2026 synchronized update is optional; ignore write errors on unsupported/closing terminals.
            let _ = execute!(
                terminal.backend_mut(),
                crossterm::terminal::BeginSynchronizedUpdate
            );
            let clear_res = if needs_clear {
                force_full_repaint(terminal)
            } else {
                Ok(())
            };
            let draw_err = match clear_res {
                Ok(()) => terminal.draw(|f| draw(f, &mut app)).err(),
                Err(e) => Some(e),
            };
            // Always close synchronized update even if clear/draw failed so the terminal isn't left buffered.
            let _ = execute!(
                terminal.backend_mut(),
                crossterm::terminal::EndSynchronizedUpdate
            );
            if let Some(e) = draw_err {
                return Err(e.into());
            }
            prev_snapshot = Some(app.render_snapshot(term_size));
            dirty = false;
        }

        if event::poll(Duration::from_millis(60))? {
            // Drain all events from the same read together to detect and drop leaked terminal responses.
            let mut batch = vec![event::read()?];
            while batch.len() < 256 && event::poll(Duration::ZERO)? {
                batch.push(event::read()?);
            }
            dirty |= handle_batch(&mut app, writer, term_reply::strip_terminal_replies(batch))?;
        }

        if !app.host_requests.is_empty() {
            apply_host_requests(&mut app, writer, &mut hosts);
            dirty = true;
        }

        if let Some(cmd) = app.pending_interactive.take() {
            launch_interactive(terminal, &mut app, writer, &cmd)?;
            dirty = true;
        }

        if let Some((path, line)) = app.pending_editor.take() {
            launch_external_editor(terminal, &mut app, &path, line)?;
            if app.view == crate::app::CenterView::Diff {
                let _ = request_selected_diff(&mut app, writer);
            }
            dirty = true;
        }

        if app.should_quit {
            break;
        }
    }
    let unfinished = app.autostart.finish(Duration::from_secs(5));
    Ok((app.reload_requested, unfinished))
}

/// Suspends the TUI, runs `$VISUAL` / `$EDITOR` / `vi` on `path` (at `line`), and restores the TUI (T106).
fn launch_external_editor(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
    path: &std::path::Path,
    line: Option<usize>,
) -> Result<()> {
    restore_terminal(terminal)?;
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".to_string());
    let mut parts = editor.split_whitespace();
    let bin = parts.next().unwrap_or("vi");
    let mut cmd = std::process::Command::new(bin);
    cmd.args(parts);
    if let Some(n) = line {
        let base = std::path::Path::new(bin)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if base.starts_with("code") {
            cmd.arg("--goto").arg(format!("{}:{n}", path.display()));
        } else {
            cmd.arg(format!("+{n}")).arg(path);
        }
    } else {
        cmd.arg(path);
    }
    let res = cmd.status();
    *terminal = setup_terminal()?;
    terminal.clear()?;
    match res {
        Ok(st) if st.success() => {
            app.status = tr!("已關閉編輯器");
        }
        Ok(st) => {
            app.status = tr!("編輯器退出碼：{code}", code = st);
        }
        Err(e) => {
            app.status = tr!("啟動編輯器失敗：{e}", e = e);
        }
    }
    Ok(())
}

/// Handle the events of one read. Returns true when the screen needs a redraw, which pointer moves
/// only do when the hovered link changes.
fn handle_batch(app: &mut App, writer: &mut HostRouter, events: Vec<CtEvent>) -> Result<bool> {
    let is_move = |ev: &CtEvent| matches!(ev, CtEvent::Mouse(m) if m.kind == MouseEventKind::Moved);
    let mut dirty = false;
    let mut events = events.into_iter().peekable();
    while let Some(ev) = events.next() {
        match ev {
            CtEvent::Mouse(m) if m.kind == MouseEventKind::Moved => {
                // Only the last of a run of moves matters.
                if !events.peek().is_some_and(is_move) {
                    dirty |= hover::on_move(app, m.column, m.row);
                }
            }
            ev => {
                if matches!(
                    ev,
                    CtEvent::Mouse(_) | CtEvent::Resize(..) | CtEvent::FocusLost
                ) {
                    hover::clear(app);
                }
                if let (CtEvent::Resize(..), Some(p)) = (&ev, app.file_preview.as_mut()) {
                    p.refresh_cell_size(preview::window_cell_size());
                }
                dirty = true;
                handle_event(app, writer, ev);
                if app.should_quit {
                    break;
                }
            }
        }
    }
    Ok(dirty)
}

/// Handle a single crossterm event. A failed action is reported and leaves the TUI running, as
/// quitting would lose the drafts.
fn handle_event(app: &mut App, writer: &mut HostRouter, ev: CtEvent) {
    let opened = overlay_in_use(app);
    let status = app.status.clone();
    let result = match ev {
        CtEvent::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            handle_key(app, writer, key)
        }
        CtEvent::Mouse(mouse) => handle_mouse(app, writer, mouse),
        CtEvent::Paste(text) => {
            handle_paste(app, &text);
            Ok(())
        }
        CtEvent::FocusGained => {
            app.notify.focused = true;
            Ok(())
        }
        CtEvent::FocusLost => {
            app.notify.focused = false;
            Ok(())
        }
        _ => Ok(()),
    };
    if let Err(e) = result {
        app.status = if app.disconnected {
            tr!("連線中斷中，正在重連；請稍候")
        } else {
            tr!("操作失敗：{e}", e = e)
        };
    }
    clear_stale_status(app, opened, &status);
    drafts::sync(app);
}

/// The overlay or typing mode in use, `None` in the plain view.
fn overlay_in_use(app: &App) -> Option<(std::mem::Discriminant<app::Mode>, bool)> {
    let previewing = app.file_preview.is_some();
    (app.mode != app::Mode::Normal || previewing)
        .then(|| (std::mem::discriminant(&app.mode), previewing))
}

/// A message left over from before would hide the keys of what was just opened. One that the
/// opening itself set stays.
fn clear_stale_status(
    app: &mut App,
    before: Option<(std::mem::Discriminant<app::Mode>, bool)>,
    status: &str,
) {
    let now = overlay_in_use(app);
    if now.is_some() && now != before && app.status == status {
        app.status.clear();
    }
}

pub(crate) fn request_selected_diff(app: &mut App, writer: &mut HostRouter) -> Result<()> {
    if let Some(id) = app.selected_id() {
        send(
            writer,
            &Request::WorktreeDiff {
                session: id,
                stat_only: false,
                paths: Vec::new(),
                max_lines: None,
                fold_generated: false,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod copy_tests;
#[cfg(test)]
mod demo_video;
#[cfg(test)]
mod screenshots;
#[cfg(test)]
mod tests;
