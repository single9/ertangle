//! Notifications: alert away-from-screen users on turn completion, pending approval, failure, or quota exhaustion.
//!
//! Detection ([`notices_for`]) is pure; delivery supports terminal bell, OSC 9, and user custom commands.
//! Notifications are emitted by the TUI (the daemon may be remote or headless), so no TUI means no notifications.

use std::collections::HashMap;
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tr::tr;

use ertangle_core::{Event, Record, SessionId, SessionStatus, State};
use ertangle_daemon::config::TuiCfg;

/// Events with `ts` older than this threshold are treated as history (reconnect replay) and not notified.
pub(crate) const STALE_MS: u64 = 5_000;
/// Cooldown window within which the same (session, kind) only notifies once.
pub(crate) const DEBOUNCE: Duration = Duration::from_secs(3);
/// Default minimum turn duration (seconds) to trigger a "finished" notification.
pub(crate) const DEFAULT_MIN_TURN_SECS: u64 = 10;
/// Maximum notification text length (chars) to avoid overly long tool names or labels.
const TEXT_CAP: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NoticeKind {
    /// Turn finished (Busy -> Idle).
    Done,
    Failed,
    /// Waiting for approval.
    Approval,
    /// Quota exhausted.
    Limited,
}

impl NoticeKind {
    /// Value for `ERTANGLE_NOTIFY_KIND`.
    pub(crate) fn id(self) -> &'static str {
        match self {
            NoticeKind::Done => "done",
            NoticeKind::Failed => "failed",
            NoticeKind::Approval => "approval",
            NoticeKind::Limited => "limited",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Notice {
    pub(crate) kind: NoticeKind,
    pub(crate) session: SessionId,
    pub(crate) label: String,
    pub(crate) text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Bell,
    Osc9,
    Command,
}

impl Method {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bell" => Some(Method::Bell),
            "osc9" => Some(Method::Osc9),
            "command" => Some(Method::Command),
            _ => None,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Method::Bell => "bell",
            Method::Osc9 => "osc9",
            Method::Command => "command",
        }
    }
}

/// Filter context for [`notices_for`]; filled by the caller and directly constructible in tests.
pub(crate) struct NotifyCtx<'a> {
    /// Current time (ms, same epoch as `Record::ts`).
    pub(crate) now_ms: u64,
    pub(crate) now: Instant,
    pub(crate) min_turn: Duration,
    /// Start time of the current turn per session; sessions without a record are treated as long enough.
    pub(crate) turn_started: &'a HashMap<SessionId, Instant>,
    /// Whether the terminal has focus (`false` if terminal doesn't report).
    pub(crate) focused: bool,
    /// Currently selected session.
    pub(crate) selected: Option<&'a str>,
    pub(crate) scope_here: bool,
    pub(crate) home_project: &'a str,
    /// Last notification timestamp per `(session, kind)`.
    pub(crate) last_sent: &'a HashMap<(SessionId, NoticeKind), Instant>,
}

/// "Busy": a turn is in progress. Sleeping/Starting do not count, so waking (`Sleeping` -> `Idle`)
/// and startup completion (`Starting` -> `Idle`) are not treated as turn completion.
pub(crate) fn is_busy(status: SessionStatus) -> bool {
    matches!(status, SessionStatus::Busy | SessionStatus::WaitingApproval)
}

/// Notices that should be emitted for this event (before applying it to `before`).
pub(crate) fn notices_for(before: &State, record: &Record, ctx: &NotifyCtx) -> Vec<Notice> {
    if record.ts.saturating_add(STALE_MS) < ctx.now_ms {
        return Vec::new();
    }
    let (session, kind, extra) = match &record.event {
        Event::SessionStatus { session, status } => {
            let Some((prev, stopped)) = before
                .sessions
                .get(session)
                .map(|s| (s.status, s.over_budget))
            else {
                return Vec::new();
            };
            match status {
                // Cut off at its limit, which was notified already: not "done".
                SessionStatus::Idle if stopped => return Vec::new(),
                SessionStatus::Idle if is_busy(prev) => (session, NoticeKind::Done, String::new()),
                // `SessionLimited` already set status to Failed; don't double-notify on the immediately following Failed.
                SessionStatus::Failed if prev != SessionStatus::Failed => {
                    (session, NoticeKind::Failed, String::new())
                }
                _ => return Vec::new(),
            }
        }
        Event::PermissionRequested { request } => (
            &request.session,
            NoticeKind::Approval,
            request.title.clone(),
        ),
        Event::SessionLimited { session, .. } => (session, NoticeKind::Limited, String::new()),
        Event::QuotaWaitLong {
            session, until_ms, ..
        } => (
            session,
            NoticeKind::Limited,
            crate::quota_note::local_time(*until_ms, ctx.now_ms).unwrap_or_default(),
        ),
        Event::SessionOverBudget {
            session,
            spent,
            limit,
            limit_kind,
            interrupted,
        } => {
            let hit = ertangle_core::LimitHit {
                kind: *limit_kind,
                spent: *spent,
                limit: *limit,
                interrupted: *interrupted,
            };
            (session, NoticeKind::Limited, hit.describe())
        }
        _ => return Vec::new(),
    };
    let Some(s) = before.sessions.get(session) else {
        return Vec::new();
    };
    if ctx.scope_here
        && s.project_root() != ctx.home_project
        && !crate::app::spawned_from_another_host(s)
    {
        return Vec::new();
    }
    if ctx.focused && ctx.selected == Some(session.as_str()) {
        return Vec::new();
    }
    if kind == NoticeKind::Done {
        let short = ctx
            .turn_started
            .get(session)
            .is_some_and(|t| ctx.now.saturating_duration_since(*t) < ctx.min_turn);
        if short {
            return Vec::new();
        }
    }
    let recent = ctx
        .last_sent
        .get(&(session.clone(), kind))
        .is_some_and(|t| ctx.now.saturating_duration_since(*t) < DEBOUNCE);
    // A long wait is reported once, often right after the limit itself.
    let is_long_wait = matches!(record.event, Event::QuotaWaitLong { .. });
    if recent && !is_long_wait {
        return Vec::new();
    }
    let label = sanitize(&s.label);
    let extra = extra.trim();
    let what = match (kind, extra) {
        (NoticeKind::Done, _) => tr!("做完了"),
        (NoticeKind::Failed, _) => tr!("失敗"),
        (NoticeKind::Approval, "") => tr!("等待核准"),
        (NoticeKind::Approval, tool) => tr!("等待核准 {tool}", tool = tool),
        (NoticeKind::Limited, until) if is_long_wait => tr!(
            "額度用完，{time} 前不會繼續，可用 :handoff 交接",
            time = until
        ),
        (NoticeKind::Limited, "") => tr!("額度用完"),
        (NoticeKind::Limited, what) => tr!("{what}，已停止", what = what),
    };
    vec![Notice {
        kind,
        session: session.clone(),
        text: sanitize(&tr!(
            "{label}：{what}",
            label = s.display_name(),
            what = what
        )),
        label,
    }]
}

/// Strip control characters (including ESC, BEL, and C1) and cap length; required before writing into OSC sequences.
pub(crate) fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(TEXT_CAP)
        .collect()
}

/// Write bell / OSC 9 to the terminal. `text` is sanitized again.
pub(crate) fn write_escape(out: &mut impl Write, method: Method, text: &str) -> io::Result<()> {
    match method {
        Method::Bell => out.write_all(b"\x07"),
        Method::Osc9 => write!(out, "\x1b]9;{}\x07", sanitize(text)),
        Method::Command => Ok(()),
    }
}

/// Run the user's notification command via `sh -c`; content is passed only via env vars, never interpolated into the command string.
pub(crate) fn notify_command(command: &str, notice: &Notice) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .env("ERTANGLE_NOTIFY_KIND", notice.kind.id())
        .env("ERTANGLE_NOTIFY_SESSION", &notice.session)
        .env("ERTANGLE_NOTIFY_LABEL", &notice.label)
        .env("ERTANGLE_NOTIFY_TEXT", &notice.text)
        // Child process must not touch the terminal owned by the TUI.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// Notification config and runtime state (one instance held by `App`).
pub(crate) struct Notifier {
    /// Runtime toggle for `:notify on|off`.
    pub(crate) enabled: bool,
    pub(crate) methods: Vec<Method>,
    /// Unrecognized method names in config (listed by `:notify`).
    pub(crate) unknown: Vec<String>,
    pub(crate) command: Option<String>,
    pub(crate) min_turn: Duration,
    /// Whether the terminal has focus; assumed false until the first focus event arrives.
    pub(crate) focused: bool,
    pub(crate) turn_started: HashMap<SessionId, Instant>,
    pub(crate) last_sent: HashMap<(SessionId, NoticeKind), Instant>,
    /// Detected notices waiting to be delivered by the event loop.
    pub(crate) pending: Vec<Notice>,
}

impl Notifier {
    pub(crate) fn from_cfg(cfg: &TuiCfg) -> Self {
        let mut methods = Vec::new();
        let mut unknown = Vec::new();
        match &cfg.notify {
            None => methods.push(Method::Bell),
            Some(list) => {
                for name in list {
                    match Method::parse(name) {
                        Some(m) if !methods.contains(&m) => methods.push(m),
                        Some(_) => {}
                        None => unknown.push(name.clone()),
                    }
                }
            }
        }
        Notifier {
            enabled: true,
            methods,
            unknown,
            command: cfg.notify_command.clone().filter(|c| !c.trim().is_empty()),
            min_turn: Duration::from_secs(
                cfg.notify_min_turn_secs.unwrap_or(DEFAULT_MIN_TURN_SECS),
            ),
            focused: false,
            turn_started: HashMap::new(),
            last_sent: HashMap::new(),
            pending: Vec::new(),
        }
    }

    /// One-line summary of current status (shown by `:notify` and in status bar after toggling).
    pub(crate) fn describe(&self) -> String {
        let mut out = if self.methods.is_empty() {
            tr!("通知：關閉 (config.toml 的 [tui] notify 是空的)")
        } else {
            let names: Vec<&str> = self.methods.iter().map(|m| m.id()).collect();
            let methods = names.join(&tr!("列表分隔" => "、"));
            if self.enabled {
                tr!("通知：開 ({methods})", methods = methods)
            } else {
                tr!("通知：關 ({methods})", methods = methods)
            }
        };
        if self.methods.contains(&Method::Command) && self.command.is_none() {
            out.push_str(&tr!("；notify_command 未設定"));
        }
        if !self.unknown.is_empty() {
            out.push_str(&tr!(
                "；忽略未知方式：{methods}",
                methods = self.unknown.join(&tr!("列表分隔" => "、"))
            ));
        }
        out
    }

    /// Call **before** applying the event to `before`: detects notices and maintains turn start times.
    pub(crate) fn observe(
        &mut self,
        before: &State,
        record: &Record,
        selected: Option<&str>,
        scope_here: bool,
        home_project: &str,
        now_ms: u64,
    ) {
        let now = Instant::now();
        if self.enabled && !self.methods.is_empty() {
            let ctx = NotifyCtx {
                now_ms,
                now,
                min_turn: self.min_turn,
                turn_started: &self.turn_started,
                focused: self.focused,
                selected,
                scope_here,
                home_project,
                last_sent: &self.last_sent,
            };
            let found = notices_for(before, record, &ctx);
            for n in &found {
                self.last_sent.insert((n.session.clone(), n.kind), now);
            }
            self.pending.extend(found);
        }
        match &record.event {
            Event::SessionStatus { session, status } => {
                let prev = before.sessions.get(session).map(|s| s.status);
                if *status == SessionStatus::Busy {
                    // Returning to Busy after approval is still the same turn; do not reset start time.
                    if !prev.is_some_and(is_busy) {
                        self.turn_started.insert(session.clone(), now);
                    }
                } else if !is_busy(*status) {
                    self.turn_started.remove(session);
                }
            }
            Event::SessionRemoved { session } => {
                self.turn_started.remove(session);
                self.last_sent.retain(|(s, _), _| s != session);
            }
            _ => {}
        }
    }

    /// On full snapshot: start turn timing from now for currently busy sessions.
    pub(crate) fn observe_snapshot(&mut self, state: &State) {
        let now = Instant::now();
        self.turn_started
            .retain(|id, _| state.sessions.get(id).is_some_and(|s| is_busy(s.status)));
        for s in state.sessions.values().filter(|s| is_busy(s.status)) {
            self.turn_started.entry(s.id.clone()).or_insert(now);
        }
    }

    /// Deliver queued notices. Returns an error string for the status bar (`None` if ok).
    pub(crate) fn flush(&mut self, out: &mut impl Write) -> Option<String> {
        let mut error = None;
        for notice in std::mem::take(&mut self.pending) {
            if let Err(e) = self.deliver(out, &notice) {
                error = Some(e);
            }
        }
        error
    }

    fn deliver(&self, out: &mut impl Write, notice: &Notice) -> Result<(), String> {
        let mut result = Ok(());
        for method in &self.methods {
            match method {
                Method::Bell | Method::Osc9 => {
                    if let Err(e) =
                        write_escape(out, *method, &notice.text).and_then(|()| out.flush())
                    {
                        result = Err(tr!("通知寫入終端機失敗：{e}", e = e));
                    }
                }
                Method::Command => match &self.command {
                    None => result = Err(tr!("通知：notify_command 未設定")),
                    Some(command) => match notify_command(command, notice).spawn() {
                        // Don't wait for exit; reap child on a separate thread to avoid zombies.
                        Ok(mut child) => {
                            std::thread::spawn(move || {
                                // Reap child process, ignoring result.
                                let _ = child.wait();
                            });
                        }
                        Err(e) => result = Err(tr!("通知命令執行失敗：{e}", e = e)),
                    },
                },
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{AgentKind, Cost, PermissionRequest, Role, Session};

    const NOW_MS: u64 = 1_000_000;

    fn state_with(status: SessionStatus) -> State {
        let mut st = State::new();
        for (id, label, cwd) in [
            ("s1", "worker/a", "/work/alpha"),
            ("s2", "w2", "/work/beta"),
        ] {
            st.sessions.insert(
                id.into(),
                Session {
                    title: None,
                    remote_parent: None,
                    last_turn_ms: None,
                    quota_wait: None,
                    quota_streak: None,
                    prompt_suggestion: None,
                    branch_merged: false,
                    id: id.into(),
                    kind: AgentKind::ClaudeCode,
                    label: label.into(),
                    cwd: cwd.into(),
                    branch: None,
                    role: Role::Worker,
                    status,
                    model: None,
                    cost: Cost::default(),
                    parent: None,
                    created_ms: 1,
                    transport: "stream-json".into(),
                    status_note: None,
                    repo_root: None,
                    permission: Default::default(),
                    context: None,
                    native_id: None,
                    budget_usd: None,
                    over_budget: false,
                    limit_hit: None,
                    token_limit: None,
                    token_limit_manual: false,
                    handed_off_to: None,
                    scratch: false,
                    effort: None,
                    slash_commands: Vec::new(),
                    command_info: Vec::new(),
                    active_tools: Vec::new(),
                    bg_procs: Vec::new(),
                    tool_calls: 0,
                    ended_ms: None,
                    channels: Default::default(),
                },
            );
        }
        st
    }

    fn rec(event: Event) -> Record {
        Record {
            seq: 1,
            ts: NOW_MS,
            event,
        }
    }

    fn status(session: &str, status: SessionStatus) -> Record {
        rec(Event::SessionStatus {
            session: session.into(),
            status,
        })
    }

    fn approval(session: &str, title: &str) -> Record {
        rec(Event::PermissionRequested {
            request: PermissionRequest {
                req: "r1".into(),
                session: session.into(),
                title: title.into(),
                detail: "rm -rf x".into(),
                risks: Vec::new(),
                note: None,
                once_only: false,
            },
        })
    }

    /// Mutable test scenario; `ctx()` borrows [`NotifyCtx`].
    struct Env {
        now: Instant,
        turn_started: HashMap<SessionId, Instant>,
        last_sent: HashMap<(SessionId, NoticeKind), Instant>,
        focused: bool,
        selected: Option<&'static str>,
        scope_here: bool,
    }

    impl Env {
        fn new() -> Self {
            Env {
                // Shift forward by 1 hour so subtracting "past" timestamps stays safe.
                now: Instant::now() + Duration::from_secs(3600),
                turn_started: HashMap::new(),
                last_sent: HashMap::new(),
                focused: false,
                selected: None,
                scope_here: false,
            }
        }
        fn ago(&self, secs: u64) -> Instant {
            self.now - Duration::from_secs(secs)
        }
        fn ctx(&self) -> NotifyCtx<'_> {
            NotifyCtx {
                now_ms: NOW_MS,
                now: self.now,
                min_turn: Duration::from_secs(10),
                turn_started: &self.turn_started,
                focused: self.focused,
                selected: self.selected,
                scope_here: self.scope_here,
                home_project: "/work/alpha",
                last_sent: &self.last_sent,
            }
        }
    }

    #[test]
    fn busy_to_idle_notifies_once_and_idle_to_idle_does_not() {
        let env = Env::new();
        let got = notices_for(
            &state_with(SessionStatus::Busy),
            &status("s1", SessionStatus::Idle),
            &env.ctx(),
        );
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, NoticeKind::Done);
        assert_eq!(got[0].session, "s1");
        assert_eq!(got[0].text, "worker/a：做完了");

        for prev in [
            SessionStatus::Idle,
            // Wake and startup completion are not turn completion.
            SessionStatus::Sleeping,
            SessionStatus::Starting,
        ] {
            let got = notices_for(
                &state_with(prev),
                &status("s1", SessionStatus::Idle),
                &env.ctx(),
            );
            assert!(got.is_empty(), "{prev:?} → Idle 不該通知");
        }
        // Finishing right after approval also counts as turn completion.
        let got = notices_for(
            &state_with(SessionStatus::WaitingApproval),
            &status("s1", SessionStatus::Idle),
            &env.ctx(),
        );
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn permission_failed_and_limited_notify() {
        let env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let got = notices_for(&busy, &approval("s1", "Bash"), &env.ctx());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, NoticeKind::Approval);
        assert_eq!(got[0].text, "worker/a：等待核准 Bash");

        let got = notices_for(&busy, &status("s1", SessionStatus::Failed), &env.ctx());
        assert_eq!(got[0].kind, NoticeKind::Failed);

        let limited = rec(Event::SessionLimited {
            session: "s1".into(),
            detail: "usage limit".into(),
            wait: false,
        });
        let got = notices_for(&busy, &limited, &env.ctx());
        assert_eq!(got[0].text, "worker/a：額度用完");

        // Claude also emits Failed after Limited: status is already Failed after Limited, so don't duplicate.
        let mut after = busy.clone();
        after.apply(&limited);
        let got = notices_for(&after, &status("s1", SessionStatus::Failed), &env.ctx());
        assert!(got.is_empty());
    }

    #[test]
    fn a_long_quota_wait_notifies_despite_the_limit_notice() {
        let env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let sent: HashMap<_, _> = [(("s1".to_string(), NoticeKind::Limited), env.now)].into();
        let long = rec(Event::QuotaWaitLong {
            session: "s1".into(),
            until_ms: 1,
            tasks: vec![],
        });
        let mut ctx = env.ctx();
        ctx.last_sent = &sent;

        let got = notices_for(&busy, &long, &ctx);

        let time = crate::quota_note::local_time(1, ctx.now_ms).expect("local time");
        assert_eq!(
            got[0].text,
            format!("worker/a：額度用完，{time} 前不會繼續，可用 :handoff 交接")
        );
    }

    #[test]
    fn reaching_a_limit_notifies_once_and_not_as_done() {
        let env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let over = rec(Event::SessionOverBudget {
            session: "s1".into(),
            spent: 30_100_000.0,
            limit: 30_000_000.0,
            limit_kind: ertangle_core::LimitKind::Tokens,
            interrupted: true,
        });
        let got = notices_for(&busy, &over, &env.ctx());
        assert_eq!(got[0].kind, NoticeKind::Limited);
        assert_eq!(got[0].text, "worker/a：已達 token 上限 30.1M/30M，已停止");
        let mut after = busy;
        after.apply(&over);
        assert!(notices_for(&after, &status("s1", SessionStatus::Idle), &env.ctx()).is_empty());
    }

    #[test]
    fn stale_records_are_history() {
        let env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let mut old = status("s1", SessionStatus::Idle);
        old.ts = NOW_MS - STALE_MS - 1;
        assert!(notices_for(&busy, &old, &env.ctx()).is_empty());
        let mut old = approval("s1", "Bash");
        old.ts = NOW_MS - 60_000;
        assert!(notices_for(&busy, &old, &env.ctx()).is_empty());
        // Exactly at the threshold still notifies.
        let mut edge = status("s1", SessionStatus::Idle);
        edge.ts = NOW_MS - STALE_MS;
        assert_eq!(notices_for(&busy, &edge, &env.ctx()).len(), 1);
    }

    #[test]
    fn short_turns_are_quiet_but_approval_and_failure_are_not() {
        let mut env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        env.turn_started.insert("s1".into(), env.ago(3));
        let idle = status("s1", SessionStatus::Idle);
        assert!(notices_for(&busy, &idle, &env.ctx()).is_empty());
        assert_eq!(
            notices_for(&busy, &approval("s1", "Edit"), &env.ctx()).len(),
            1
        );
        assert_eq!(
            notices_for(&busy, &status("s1", SessionStatus::Failed), &env.ctx()).len(),
            1
        );
        // Long enough turn notifies.
        env.turn_started.insert("s1".into(), env.ago(30));
        assert_eq!(notices_for(&busy, &idle, &env.ctx()).len(), 1);
    }

    #[test]
    fn focused_selected_session_is_quiet_until_focus_is_lost() {
        let mut env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let idle = status("s1", SessionStatus::Idle);
        env.focused = true;
        env.selected = Some("s1");
        assert!(notices_for(&busy, &idle, &env.ctx()).is_empty());
        assert!(notices_for(&busy, &approval("s1", "Bash"), &env.ctx()).is_empty());
        // Focused, but a different session is selected: still notifies.
        assert_eq!(
            notices_for(&busy, &status("s2", SessionStatus::Idle), &env.ctx()).len(),
            1
        );
        env.focused = false;
        assert_eq!(notices_for(&busy, &idle, &env.ctx()).len(), 1);
    }

    #[test]
    fn other_projects_are_quiet_when_scoped_here() {
        let mut env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let other = status("s2", SessionStatus::Idle);
        env.scope_here = true;
        assert!(notices_for(&busy, &other, &env.ctx()).is_empty());
        assert_eq!(
            notices_for(&busy, &status("s1", SessionStatus::Idle), &env.ctx()).len(),
            1
        );
        env.scope_here = false;
        assert_eq!(notices_for(&busy, &other, &env.ctx()).len(), 1);
    }

    #[test]
    fn repeats_within_three_seconds_are_debounced() {
        let mut env = Env::new();
        let busy = state_with(SessionStatus::Busy);
        let idle = status("s1", SessionStatus::Idle);
        env.last_sent
            .insert(("s1".into(), NoticeKind::Done), env.ago(1));
        assert!(notices_for(&busy, &idle, &env.ctx()).is_empty());
        // Different kind or different session is unaffected.
        assert_eq!(
            notices_for(&busy, &approval("s1", "Bash"), &env.ctx()).len(),
            1
        );
        assert_eq!(
            notices_for(&busy, &status("s2", SessionStatus::Idle), &env.ctx()).len(),
            1
        );
        env.last_sent
            .insert(("s1".into(), NoticeKind::Done), env.ago(4));
        assert_eq!(notices_for(&busy, &idle, &env.ctx()).len(), 1);
    }

    fn bell_notifier() -> Notifier {
        let mut n = Notifier::from_cfg(&TuiCfg::default());
        n.min_turn = Duration::ZERO;
        n
    }

    #[test]
    fn notifier_debounces_and_tracks_turns() {
        let mut n = bell_notifier();
        let mut st = state_with(SessionStatus::Idle);
        let feed = |n: &mut Notifier, st: &mut State, r: Record| {
            n.observe(st, &r, None, false, "/work/alpha", NOW_MS);
            st.apply(&r);
        };
        feed(&mut n, &mut st, status("s1", SessionStatus::Busy));
        assert!(n.turn_started.contains_key("s1"));
        feed(&mut n, &mut st, status("s1", SessionStatus::Idle));
        assert!(!n.turn_started.contains_key("s1"));
        // Finished again within 3s: only one notice.
        feed(&mut n, &mut st, status("s1", SessionStatus::Busy));
        feed(&mut n, &mut st, status("s1", SessionStatus::Idle));
        assert_eq!(n.pending.len(), 1);

        let mut out = Vec::new();
        assert_eq!(n.flush(&mut out), None);
        assert_eq!(out, b"\x07");
        assert!(n.pending.is_empty());
    }

    #[test]
    fn notifier_respects_min_turn_and_runtime_switch() {
        let mut n = Notifier::from_cfg(&TuiCfg::default());
        assert_eq!(n.min_turn, Duration::from_secs(DEFAULT_MIN_TURN_SECS));
        let mut st = state_with(SessionStatus::Idle);
        for s in [SessionStatus::Busy, SessionStatus::Idle] {
            let r = status("s1", s);
            n.observe(&st, &r, None, false, "/work/alpha", NOW_MS);
            st.apply(&r);
        }
        assert!(n.pending.is_empty(), "剛開始就結束的回合不通知");

        n.enabled = false;
        let r = approval("s1", "Bash");
        n.observe(&st, &r, None, false, "/work/alpha", NOW_MS);
        assert!(n.pending.is_empty());
        n.enabled = true;
        n.observe(&st, &r, None, false, "/work/alpha", NOW_MS);
        assert_eq!(n.pending.len(), 1);
    }

    #[test]
    fn config_selects_methods() {
        let n = Notifier::from_cfg(&TuiCfg::default());
        assert_eq!(n.methods, vec![Method::Bell]);
        let cfg = TuiCfg {
            notify: Some(vec!["osc9".into(), "Command".into(), "toast".into()]),
            notify_command: Some("true".into()),
            notify_min_turn_secs: Some(2),
            ..Default::default()
        };
        let n = Notifier::from_cfg(&cfg);
        assert_eq!(n.methods, vec![Method::Osc9, Method::Command]);
        assert_eq!(n.unknown, vec!["toast".to_string()]);
        assert_eq!(n.min_turn, Duration::from_secs(2));
        assert!(n.describe().contains("toast"));
        // Empty array = disabled.
        let off = Notifier::from_cfg(&TuiCfg {
            notify: Some(vec![]),
            ..Default::default()
        });
        assert!(off.methods.is_empty());
        let mut off = off;
        let st = state_with(SessionStatus::Busy);
        off.observe(&st, &approval("s1", "Bash"), None, false, "/", NOW_MS);
        assert!(off.pending.is_empty());
    }

    #[test]
    fn osc_sequence_has_no_control_characters_from_the_message() {
        let mut st = state_with(SessionStatus::Busy);
        st.sessions.get_mut("s1").unwrap().label = "wor\x1b]52;c;AAAA\x07ker\n".into();
        let env = Env::new();
        let got = notices_for(&st, &approval("s1", "Ba\x07sh\x1b[31m\u{9b}\r"), &env.ctx());
        let mut out = Vec::new();
        write_escape(&mut out, Method::Osc9, &got[0].text).unwrap();
        let s = String::from_utf8(out).unwrap();
        let body = s
            .strip_prefix("\x1b]9;")
            .and_then(|r| r.strip_suffix('\x07'))
            .expect("OSC 9 框架");
        assert!(!body.chars().any(char::is_control), "{body:?}");
        assert_eq!(body, "wor]52;c;AAAAker：等待核准 Bash[31m");

        // Same when given unsanitized text directly.
        let mut out = Vec::new();
        write_escape(&mut out, Method::Osc9, "a\x07b\x1bc").unwrap();
        assert_eq!(out, b"\x1b]9;abc\x07");
    }

    #[test]
    fn command_gets_notice_via_environment_only() {
        let notice = Notice {
            kind: NoticeKind::Approval,
            session: "s1".into(),
            label: "worker/a".into(),
            text: "worker/a：等待核准 $(touch /tmp/x)".into(),
        };
        let cmd = notify_command("notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\"", &notice);
        let args: Vec<_> = cmd.get_args().map(|a| a.to_owned()).collect();
        assert_eq!(args[0], "-c");
        // Command string is untouched; notice content is not interpolated into it.
        assert_eq!(args[1], "notify-send ertangle \"$ERTANGLE_NOTIFY_TEXT\"");
        let env: HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(env["ERTANGLE_NOTIFY_KIND"], "approval");
        assert_eq!(env["ERTANGLE_NOTIFY_SESSION"], "s1");
        assert_eq!(env["ERTANGLE_NOTIFY_LABEL"], "worker/a");
        assert_eq!(env["ERTANGLE_NOTIFY_TEXT"], notice.text);
    }

    #[test]
    fn command_runs_and_missing_command_is_reported() {
        let dir = ertangle_test_support::temp_dir("ertangle-notify");
        let file = dir.join("out");
        let cfg = TuiCfg {
            notify: Some(vec!["command".into()]),
            notify_command: Some(format!(
                "printf '%s|%s' \"$ERTANGLE_NOTIFY_KIND\" \"$ERTANGLE_NOTIFY_TEXT\" > '{}'",
                file.display()
            )),
            ..Default::default()
        };
        let mut n = Notifier::from_cfg(&cfg);
        let st = state_with(SessionStatus::Busy);
        n.observe(&st, &approval("s1", "Bash"), None, false, "/", NOW_MS);
        let mut out = Vec::new();
        assert_eq!(n.flush(&mut out), None);
        assert!(out.is_empty(), "command 不寫終端機");
        let mut got = String::new();
        for _ in 0..100 {
            got = std::fs::read_to_string(&file).unwrap_or_default();
            if got.ends_with("Bash") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(got, "approval|worker/a：等待核准 Bash");

        let mut n = Notifier::from_cfg(&TuiCfg {
            notify: Some(vec!["command".into()]),
            ..Default::default()
        });
        n.observe(&st, &approval("s1", "Bash"), None, false, "/", NOW_MS);
        assert!(n.flush(&mut out).unwrap().contains("notify_command"));
    }
}
