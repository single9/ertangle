//! What happens when a session nears or reaches its cost / token limit: it is told to wrap up,
//! then stopped, and whoever waits for it (task creator or parent) is told why.

use std::path::Path;
use std::sync::Arc;

use ertangle_core::{
    Event, LimitHit, LimitKind, MsgKind, Role, Session, SessionId, SessionStatus, Target,
};
use tr::tr;

use crate::config::Config;
use crate::git::git_output;
use crate::{handlers, lock, Shared};

/// Sent to a session whose interrupted turn may go on (agent-facing, fixed English).
pub(crate) const LIMIT_RAISED_PROMPT: &str = "[ertangle] Your usage limit was raised. If your task is marked blocked, set it back to doing with ertangle_task_update, then resume where you left off.";

/// Name of the limit in agent-facing text (fixed English).
fn limit_name(kind: LimitKind) -> &'static str {
    match kind {
        LimitKind::Tokens => "token limit",
        LimitKind::Usd => "cost limit",
        LimitKind::TreeUsd => "cost limit shared by the session tree",
    }
}

/// Prompt asking a worker to save its work before the limit cuts it off.
pub(crate) fn limit_warn_prompt(hit: &LimitHit, pct: f64) -> String {
    format!(
        "[ertangle] LIMIT_WARN {pct:.0}% of this session's {} used ({}). ertangle stops this session at 100%. Commit your work now (a wip commit is fine), then finish the essential steps first and report.",
        limit_name(hit.kind),
        hit.usage()
    )
}

/// Files with uncommitted changes in `cwd`; `None` when git cannot tell.
fn uncommitted_files(cwd: &Path) -> Option<usize> {
    let out = git_output(cwd, &["status", "--porcelain"]).ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count()
    })
}

/// How to raise the limit that stopped `s`, for people.
pub(crate) fn limit_help(s: &Session) -> String {
    let label = &s.label;
    match s.limit_hit {
        Some(hit) if hit.kind == LimitKind::Tokens => tr!(
            "session {label} {what} (over_budget)；請用 `ertangle budget {label} --tokens <數量>` 或 TUI `:budget <數量>M` 調高後繼續",
            label = label,
            what = hit.describe()
        ),
        Some(hit) if hit.kind == LimitKind::TreeUsd => tr!(
            "session {label} {what} (over_budget)；請在設定面板或 config.toml 調高 `[limits] tree_usd` 後再試一次",
            label = label,
            what = hit.describe()
        ),
        _ => tr!(
            "session {label} 已超過成本上限 (over_budget)；請先用 `ertangle budget {label} <金額>` 或 TUI `:budget <金額>` 調高上限",
            label = label
        ),
    }
}

impl Shared {
    /// The token limit for `s`: its own when set by hand, otherwise the configured one.
    /// Records the value on the session when it changed, so clients can show usage against it.
    pub(crate) fn effective_token_limit(&self, s: &Session, cfg: &Config) -> Option<u64> {
        if s.token_limit_manual {
            return s.token_limit.filter(|&l| l > 0);
        }
        let limit = cfg.resolve_session_tokens(&s.role);
        if s.token_limit.unwrap_or(0) != limit.unwrap_or(0) {
            self.emit(Event::SessionTokenLimit {
                session: s.id.clone(),
                tokens: limit.unwrap_or(0),
                manual: false,
            });
        }
        limit
    }

    /// Usage crossed the warning threshold: notes it on the session and, while a worker is in a
    /// turn, tells it to save its work before it is cut off.
    pub(crate) fn warn_near_limit(self: &Arc<Self>, s: &Session, hit: &LimitHit, pct: f64) {
        let pct_text = format!("{pct:.0}");
        let usage = hit.usage();
        let note = match hit.kind {
            LimitKind::Tokens => tr!(
                "token 用量已達 {usage} ({pct}%)，接近上限",
                usage = usage,
                pct = pct_text
            ),
            LimitKind::Usd | LimitKind::TreeUsd => tr!(
                "成本已達 {usage} ({pct}%)，接近上限",
                usage = usage,
                pct = pct_text
            ),
        };
        self.emit(Event::SessionNote {
            session: s.id.clone(),
            note,
        });
        if pct >= 100.0 || s.role != Role::Worker || s.status != SessionStatus::Busy {
            return;
        }
        let sent = handlers::session::send_prompt(
            self,
            &s.id,
            &limit_warn_prompt(hit, pct),
            &[],
            Some(ertangle_core::PROMPT_FROM_ERTANGLE),
        );
        if let Err(e) = sent {
            tracing::warn!("送出用量上限提醒給 {} 失敗：{e}", s.id);
            return;
        }
        // ACP agents read a prompt only after the turn, which is the turn about to be cut off.
        if s.transport == "acp" {
            if let Some((_, ctl)) = self.control(&s.id) {
                if let Err(e) = ctl.send_now() {
                    tracing::warn!("立即送出用量上限提醒給 {} 失敗：{e}", s.id);
                }
            }
        }
    }

    /// Stops a session at its limit. The first time, also tells whoever waits for it.
    pub(crate) fn stop_at_limit(self: &Arc<Self>, sid: &SessionId, hit: LimitHit) {
        let (already_over, interrupted) = {
            let inner = lock(&self.inner);
            let Some(s) = inner.state.sessions.get(sid) else {
                return;
            };
            (
                s.over_budget,
                matches!(
                    s.status,
                    SessionStatus::Busy | SessionStatus::WaitingApproval
                ),
            )
        };
        if let Some((_, ctl)) = self.control(sid) {
            // Ignore if the process has already exited.
            let _ = ctl.cancel();
        }
        if already_over {
            return;
        }
        self.emit(Event::SessionOverBudget {
            session: sid.clone(),
            spent: hit.spent,
            limit: hit.limit,
            limit_kind: hit.kind,
            interrupted,
        });
        self.report_stopped_at_limit(sid, &hit);
    }

    /// Blocks the session's running tasks and tells their creators; without such a task, tells the parent.
    fn report_stopped_at_limit(self: &Arc<Self>, sid: &SessionId, hit: &LimitHit) {
        let Some(s) = lock(&self.inner).state.sessions.get(sid).cloned() else {
            return;
        };
        // Runs git, so the state lock must not be held.
        let unsaved = s
            .branch
            .as_ref()
            .and_then(|_| uncommitted_files(Path::new(&s.cwd)))
            .filter(|&n| n > 0)
            .map(|n| format!("; {n} uncommitted file(s) in {}", s.cwd))
            .unwrap_or_default();
        let what = format!(
            "stopped at its {} ({}), not finished{unsaved}; tell the user, who can raise the limit to resume it, or take the work over",
            limit_name(hit.kind),
            hit.usage()
        );
        if self.block_tasks_stopped_at_limit(sid, &what) {
            return;
        }
        let Some(parent) = s.parent.clone() else {
            return;
        };
        // The parent may be gone; the session itself still shows the limit.
        let _ = self.deliver_message(
            Some(sid.clone()),
            Target::Direct(parent),
            MsgKind::Chat,
            format!("SESSION_STOPPED {sid} {} {what}", s.label),
            None,
        );
    }

    /// Clears a hit of a limit that was raised in the config since. Returns whether the session is
    /// still stopped.
    pub(crate) fn still_over_limit(&self, sid: &SessionId) -> bool {
        let Some(s) = lock(&self.inner).state.sessions.get(sid).cloned() else {
            return false;
        };
        if !s.over_budget {
            return false;
        }
        match s.limit_hit.map(|h| h.kind) {
            Some(LimitKind::Tokens) => {
                self.effective_token_limit(&s, &self.session_config(&s));
            }
            Some(LimitKind::TreeUsd) if self.tree_limit_lifted(&s) => {
                // Keeps the session's own limit, only clears the hit.
                self.emit(Event::SessionBudget {
                    session: s.id.clone(),
                    budget_usd: s.budget_usd,
                });
            }
            _ => {}
        }
        lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .is_some_and(|s| s.over_budget)
    }

    /// Whether the tree `s` belongs to is below its configured cost limit (again).
    pub(crate) fn tree_limit_lifted(&self, s: &Session) -> bool {
        let spent = lock(&self.inner).state.tree_cost_usd(&s.id);
        self.session_config(s)
            .limits
            .tree_usd
            .is_none_or(|limit| limit <= 0.0 || spent < limit)
    }

    /// After a limit was raised: resumes the turn it cut off, or else sends what waited meanwhile.
    pub(crate) fn resume_after_limit(self: &Arc<Self>, sid: &SessionId, hit: Option<LimitHit>) {
        let live = lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .is_some_and(|s| s.status.is_live());
        if live && hit.is_some_and(|h| h.interrupted) {
            match handlers::session::send_prompt(
                self,
                sid,
                LIMIT_RAISED_PROMPT,
                &[],
                Some(ertangle_core::PROMPT_FROM_ERTANGLE),
            ) {
                // Queued prompts and unread messages follow when this turn ends.
                Ok(()) => return,
                Err(e) => tracing::warn!("調高上限後接續 {sid} 失敗：{e}"),
            }
        }
        if !self.flush_queue_if_idle(sid) {
            self.nudge_unread_if_idle(sid);
        }
    }
}
