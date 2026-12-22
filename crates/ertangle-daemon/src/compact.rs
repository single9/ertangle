//! Auto-compact: when a session returns to idle and context usage exceeds the threshold, the daemon sends `/compact` on its behalf.
//!
//! Only applies to sessions whose agent declares support for the `compact` slash command (verified with Claude stream-json);
//! other agents are unaffected so `/compact` is not sent as plain text into the conversation.

use super::*;

/// Steering prompt sent mid-turn when context crosses the threshold (agent-facing protocol, kept in English).
pub(crate) fn checkpoint_prompt(used: u64) -> String {
    format!(
        "[ertangle] Context is at {used} tokens. Finish the current step, commit WIP, record progress with ertangle_status, then end your turn. ertangle will compact the context and resume you automatically."
    )
}

/// Prompt sent after the auto-compact turn finishes for a session that was checkpointed mid-turn.
pub(crate) const RESUME_PROMPT: &str =
    "[ertangle] Context compacted. Resume the task where you left off.";

/// Whether context usage is over the auto-compact threshold (percentage of window or absolute cap).
pub(crate) fn context_over_threshold(
    ctx: &ertangle_core::ContextUsage,
    cfg: &config::AutoCompactCfg,
) -> bool {
    let pct_due = ctx.window.filter(|w| *w > 0).is_some_and(|window| {
        ctx.used.saturating_mul(100) >= window.saturating_mul(u64::from(cfg.threshold_percent()))
    });
    let cap_due = cfg.max_tokens().is_some_and(|cap| ctx.used >= cap);
    pct_due || cap_due
}

fn supports_compact(s: &ertangle_core::Session) -> bool {
    s.slash_commands.iter().any(|c| c == "compact")
}

/// Determines whether this session should auto-compact right now (pure function for easy testing).
pub(crate) fn should_compact(
    s: &ertangle_core::Session,
    cfg: &config::AutoCompactCfg,
    already_compacting: bool,
) -> bool {
    if !cfg.enabled() || already_compacting {
        return false;
    }
    if s.status != SessionStatus::Idle || s.over_budget || !supports_compact(s) {
        return false;
    }
    s.context
        .is_some_and(|ctx| context_over_threshold(&ctx, cfg))
}

/// Longest backoff after a failed idle `/compact` send, instead of retrying every 60 s.
pub(crate) const IDLE_COMPACT_RETRY_DELAY_MS: u64 = 10 * 60_000;

/// Backoff after a failed idle `/compact` send: at most half of the time left until the prompt
/// cache expires, so that a late first attempt still gets a retry while the cache is warm.
pub(crate) fn idle_compact_retry_delay(last_turn_ms: Option<u64>, now_ms: u64) -> u64 {
    let idle_ms = last_turn_ms.map_or(0, |t| now_ms.saturating_sub(t));
    let warm_left = ertangle_core::CACHE_COLD_TTL_MS.saturating_sub(idle_ms);
    IDLE_COMPACT_RETRY_DELAY_MS.min(warm_left / 2)
}

/// Determines whether an idle session should receive a warm `/compact` before its
/// prompt cache expires (pure function for easy testing).
pub(crate) fn should_idle_compact(
    s: &ertangle_core::Session,
    cfg: &config::AutoCompactCfg,
    now_ms: u64,
    already_compacting: bool,
    already_idle_compacted: bool,
) -> bool {
    if !cfg.enabled() || already_compacting || already_idle_compacted {
        return false;
    }
    if s.status != SessionStatus::Idle || s.over_budget || !supports_compact(s) {
        return false;
    }
    if !cfg.idle_applies_to(&s.role) {
        return false;
    }
    let Some(mins) = cfg.idle_minutes() else {
        return false;
    };
    if !s.is_cache_cold(now_ms, mins.saturating_mul(60_000), cfg.idle_min_tokens()) {
        return false;
    }
    // Cache TTL for agents other than Claude Code is unconfirmed; use the same constant for all agents.
    s.last_turn_ms
        .is_some_and(|t| now_ms.saturating_sub(t) < ertangle_core::CACHE_COLD_TTL_MS)
}

/// Determines whether a busy session should receive the mid-turn checkpoint prompt (pure function).
/// `already_handled` is true when the session is already compacting or was nudged this turn.
/// Limited to Claude stream-json sessions: ACP agents compact natively and may reject prompts mid-turn,
/// and PTY sessions would get the text typed into the terminal.
pub(crate) fn should_checkpoint(
    s: &ertangle_core::Session,
    cfg: &config::AutoCompactCfg,
    already_handled: bool,
) -> bool {
    if !cfg.enabled() || !cfg.mid_turn() || already_handled {
        return false;
    }
    if s.kind != ertangle_core::AgentKind::ClaudeCode || s.transport == "pty" {
        return false;
    }
    if s.status != SessionStatus::Busy || s.over_budget || !supports_compact(s) {
        return false;
    }
    s.context
        .is_some_and(|ctx| context_over_threshold(&ctx, cfg))
}

impl Shared {
    /// Called on returning to `Idle`: if the just-finished turn was an auto-compact turn, just clear the flag; otherwise send `/compact` if usage exceeds threshold.
    /// Returns whether `/compact` was sent (callers skip queue draining and unread reminders accordingly).
    ///
    /// When the finished compact turn belongs to a mid-turn checkpoint, sends the resume prompt and returns `true`.
    pub(crate) fn auto_compact_if_needed(self: &Arc<Self>, sid: &SessionId) -> bool {
        if lock(&self.inner).auto_compacting.remove(sid) {
            return self.resume_if_checkpointed(sid);
        }
        let Some(cfg) = self.auto_compact_cfg(sid) else {
            return false;
        };
        {
            let mut inner = lock(&self.inner);
            let due = inner
                .state
                .sessions
                .get(sid)
                .is_some_and(|s| should_compact(s, &cfg, false));
            if !due {
                drop(inner);
                // The agent ended its turn expecting a resume, but compact is no longer due: resume anyway.
                return self.resume_if_checkpointed(sid);
            }
            inner.auto_compacting.insert(sid.clone());
        }
        match handlers::session::send_prompt(
            self,
            sid,
            "/compact",
            &[],
            Some(ertangle_core::PROMPT_FROM_ERTANGLE),
        ) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("自動 compact {sid} 失敗：{e}");
                lock(&self.inner).auto_compacting.remove(sid);
                false
            }
        }
    }

    /// Triggers warm `/compact` for idle sessions eligible under `[auto_compact] idle_minutes`.
    pub(crate) fn idle_compact_sweep(self: &Arc<Self>) {
        self.idle_compact_sweep_at(ertangle_core::now_millis());
    }

    pub(crate) fn idle_compact_sweep_at(self: &Arc<Self>, now_ms: u64) {
        let candidate_ids: Vec<SessionId> = lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|s| s.status == SessionStatus::Idle && !s.over_budget)
            .map(|s| s.id.clone())
            .collect();
        for sid in candidate_ids {
            let Some(cfg) = self.auto_compact_cfg(&sid) else {
                continue;
            };
            let due = {
                let mut inner = lock(&self.inner);
                let in_backoff = inner
                    .idle_compact_backoff_until
                    .get(&sid)
                    .is_some_and(|&until| now_ms < until);
                if in_backoff {
                    false
                } else {
                    let compacting = inner.auto_compacting.contains(&sid);
                    let idle_done = inner.idle_compacted.contains(&sid);
                    let eligible = inner.state.sessions.get(&sid).is_some_and(|s| {
                        should_idle_compact(s, &cfg, now_ms, compacting, idle_done)
                    });
                    if eligible {
                        inner.auto_compacting.insert(sid.clone());
                        inner.idle_compacted.insert(sid.clone());
                        inner.idle_compact_backoff_until.remove(&sid);
                    }
                    eligible
                }
            };
            if !due {
                continue;
            }
            if let Err(e) = handlers::session::send_prompt(
                self,
                &sid,
                "/compact",
                &[],
                Some(ertangle_core::PROMPT_FROM_ERTANGLE),
            ) {
                tracing::warn!("閒置自動 compact {sid} 失敗：{e}");
                let mut inner = lock(&self.inner);
                inner.auto_compacting.remove(&sid);
                inner.idle_compacted.remove(&sid);
                let last_turn_ms = inner.state.sessions.get(&sid).and_then(|s| s.last_turn_ms);
                let delay = idle_compact_retry_delay(last_turn_ms, now_ms);
                inner
                    .idle_compact_backoff_until
                    .insert(sid, now_ms.saturating_add(delay));
            }
        }
    }

    /// Periodically sweeps idle sessions for warm idle auto-compact (every 60s).
    pub(crate) fn spawn_idle_compact_sweeper(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(60));
            while let Some(sh) = weak.upgrade() {
                sh.idle_compact_sweep();
                drop(sh);
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        });
    }

    /// Called after each `SessionContext` event: while a session is busy and its context crosses the threshold,
    /// sends one steering prompt asking the agent to checkpoint and end its turn so compact can run at idle.
    /// Returns whether the prompt was sent.
    pub(crate) fn checkpoint_if_needed(self: &Arc<Self>, sid: &SessionId) -> bool {
        let Some(cfg) = self.auto_compact_cfg(sid) else {
            return false;
        };
        let used = {
            let mut inner = lock(&self.inner);
            let handled =
                inner.auto_compacting.contains(sid) || inner.checkpoint_nudged.contains(sid);
            let Some(s) = inner.state.sessions.get(sid) else {
                return false;
            };
            if !should_checkpoint(s, &cfg, handled) {
                return false;
            }
            let used = s.context.map(|c| c.used).unwrap_or_default();
            inner.checkpoint_nudged.insert(sid.clone());
            inner.resume_after_compact.insert(sid.clone());
            used
        };
        match handlers::session::send_prompt(
            self,
            sid,
            &checkpoint_prompt(used),
            &[],
            Some(ertangle_core::PROMPT_FROM_ERTANGLE),
        ) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("送出 checkpoint 提示給 {sid} 失敗：{e}");
                // Keep `checkpoint_nudged` so a failing session is not retried on every context event this turn.
                lock(&self.inner).resume_after_compact.remove(sid);
                false
            }
        }
    }

    /// If `sid` was checkpointed mid-turn, clears the flag and sends the resume prompt. Returns whether it was sent.
    fn resume_if_checkpointed(self: &Arc<Self>, sid: &SessionId) -> bool {
        if !lock(&self.inner).resume_after_compact.remove(sid) {
            return false;
        }
        match handlers::session::send_prompt(
            self,
            sid,
            RESUME_PROMPT,
            &[],
            Some(ertangle_core::PROMPT_FROM_ERTANGLE),
        ) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("送出 compact 後接續提示給 {sid} 失敗：{e}");
                false
            }
        }
    }

    /// Loads the effective `[auto_compact]` config for the session's cwd and role; `None` when the session is unknown.
    fn auto_compact_cfg(&self, sid: &SessionId) -> Option<config::AutoCompactCfg> {
        let (cwd, role) = lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .map(|s| (PathBuf::from(&s.cwd), s.role.clone()))?;
        Some(config::Config::load(&config_dir(), &cwd).resolve_auto_compact(&role))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{ContextUsage, Session};

    fn session(used: u64, window: Option<u64>, cmds: &[&str], status: SessionStatus) -> Session {
        let mut s = crate::tests::restart_session("s", status);
        s.context = Some(ContextUsage { used, window });
        s.slash_commands = cmds.iter().map(|c| c.to_string()).collect();
        s
    }

    #[test]
    fn threshold_defaults_and_clamps() {
        let cfg = config::AutoCompactCfg::default();
        assert!(cfg.enabled());
        assert_eq!(cfg.threshold_percent(), 80);
        assert_eq!(cfg.max_tokens(), None);
        let lo = config::AutoCompactCfg {
            threshold_percent: Some(0),
            max_tokens: Some(1_000),
            ..Default::default()
        };
        assert_eq!(lo.threshold_percent(), 10);
        assert_eq!(lo.max_tokens(), Some(config::AUTO_COMPACT_MIN_MAX_TOKENS));
        let hi = config::AutoCompactCfg {
            threshold_percent: Some(100),
            max_tokens: Some(300_000),
            ..Default::default()
        };
        assert_eq!(hi.threshold_percent(), 95);
        assert_eq!(hi.max_tokens(), Some(300_000));
        let disabled_cap = config::AutoCompactCfg {
            max_tokens: Some(0),
            ..Default::default()
        };
        assert_eq!(disabled_cap.max_tokens(), None);
    }

    #[test]
    fn compacts_only_when_over_threshold_idle_and_supported() {
        let cfg = config::AutoCompactCfg::default();
        let idle = SessionStatus::Idle;
        assert!(should_compact(
            &session(80, Some(100), &["compact"], idle),
            &cfg,
            false
        ));
        assert!(!should_compact(
            &session(79, Some(100), &["compact"], idle),
            &cfg,
            false
        ));
        assert!(!should_compact(
            &session(90, None, &["compact"], idle),
            &cfg,
            false
        ));
        assert!(!should_compact(
            &session(90, Some(100), &["model"], idle),
            &cfg,
            false
        ));
        assert!(!should_compact(
            &session(90, Some(100), &["compact"], SessionStatus::Busy),
            &cfg,
            false
        ));
        assert!(!should_compact(
            &session(90, Some(100), &["compact"], idle),
            &cfg,
            true
        ));
    }

    #[test]
    fn checkpoints_only_when_busy_over_threshold_supported_and_enabled() {
        let cfg = config::AutoCompactCfg::default();
        assert!(cfg.mid_turn());
        let busy = SessionStatus::Busy;
        assert!(should_checkpoint(
            &session(80, Some(100), &["compact"], busy),
            &cfg,
            false
        ));
        // Under threshold, idle, unsupported agent, already handled.
        assert!(!should_checkpoint(
            &session(79, Some(100), &["compact"], busy),
            &cfg,
            false
        ));
        assert!(!should_checkpoint(
            &session(90, Some(100), &["compact"], SessionStatus::Idle),
            &cfg,
            false
        ));
        assert!(!should_checkpoint(
            &session(90, Some(100), &["model"], busy),
            &cfg,
            false
        ));
        assert!(!should_checkpoint(
            &session(90, Some(100), &["compact"], busy),
            &cfg,
            true
        ));
        let mut acp = session(90, Some(100), &["compact"], busy);
        acp.kind = ertangle_core::AgentKind::Antigravity;
        acp.transport = "acp".into();
        assert!(!should_checkpoint(&acp, &cfg, false));
        let mut pty = session(90, Some(100), &["compact"], busy);
        pty.transport = "pty".into();
        assert!(!should_checkpoint(&pty, &cfg, false));
        let mut over = session(90, Some(100), &["compact"], busy);
        over.over_budget = true;
        assert!(!should_checkpoint(&over, &cfg, false));
        // Disabled globally or mid-turn only.
        let s = session(90, Some(100), &["compact"], busy);
        let off = config::AutoCompactCfg {
            enabled: Some(false),
            ..Default::default()
        };
        assert!(!should_checkpoint(&s, &off, false));
        let no_mid = config::AutoCompactCfg {
            mid_turn: Some(false),
            ..Default::default()
        };
        assert!(!no_mid.mid_turn());
        assert!(!should_checkpoint(&s, &no_mid, false));
        // Absolute cap applies mid-turn too.
        let capped = config::AutoCompactCfg {
            max_tokens: Some(150_000),
            ..Default::default()
        };
        assert!(should_checkpoint(
            &session(150_000, Some(1_048_576), &["compact"], busy),
            &capped,
            false
        ));
    }

    #[test]
    fn checkpoint_prompt_mentions_usage() {
        let text = checkpoint_prompt(218_000);
        assert!(text.starts_with("[ertangle] Context is at 218000 tokens."));
        assert!(text.contains("ertangle_status"));
    }

    #[test]
    fn custom_threshold_and_disable() {
        let s = session(50, Some(100), &["compact"], SessionStatus::Idle);
        let at50 = config::AutoCompactCfg {
            threshold_percent: Some(50),
            ..Default::default()
        };
        assert!(should_compact(&s, &at50, false));
        let off = config::AutoCompactCfg {
            enabled: Some(false),
            threshold_percent: Some(50),
            ..Default::default()
        };
        assert!(!should_compact(&s, &off, false));
    }

    #[test]
    fn max_tokens_cap_triggers_on_large_window_and_defaults_to_disabled() {
        let idle = SessionStatus::Idle;
        // Default (`max_tokens = None`) disables the absolute cap and uses percentage only.
        let default_cfg = config::AutoCompactCfg {
            threshold_percent: Some(60),
            ..Default::default()
        };
        assert_eq!(default_cfg.max_tokens(), None);
        assert!(!should_compact(
            &session(150_000, Some(1_048_576), &["compact"], idle),
            &default_cfg,
            false
        ));
        assert!(!should_compact(
            &session(150_000, None, &["compact"], idle),
            &default_cfg,
            false
        ));
        assert!(should_compact(
            &session(629_146, Some(1_048_576), &["compact"], idle),
            &default_cfg,
            false
        ));

        // Explicit `max_tokens = 150_000`: triggers at 150k even on 1M window (60% = 629,145).
        let capped = config::AutoCompactCfg {
            threshold_percent: Some(60),
            max_tokens: Some(150_000),
            ..Default::default()
        };
        assert!(!should_compact(
            &session(149_999, Some(1_048_576), &["compact"], idle),
            &capped,
            false
        ));
        assert!(should_compact(
            &session(150_000, Some(1_048_576), &["compact"], idle),
            &capped,
            false
        ));
        // 200k model: 60% (120,000) is lower than 150,000 cap, so percentage still triggers.
        assert!(should_compact(
            &session(120_000, Some(200_000), &["compact"], idle),
            &capped,
            false
        ));
        // Unknown window (`None`) still triggers when `max_tokens` cap is reached.
        assert!(should_compact(
            &session(150_000, None, &["compact"], idle),
            &capped,
            false
        ));
        // Explicit `max_tokens = 0` also disables the absolute cap.
        let no_cap = config::AutoCompactCfg {
            threshold_percent: Some(60),
            max_tokens: Some(0),
            ..Default::default()
        };
        assert_eq!(no_cap.max_tokens(), None);
        assert!(!should_compact(
            &session(150_000, Some(1_048_576), &["compact"], idle),
            &no_cap,
            false
        ));
        // Small `max_tokens` is clamped to `AUTO_COMPACT_MIN_MAX_TOKENS`.
        let small = config::AutoCompactCfg {
            max_tokens: Some(5_000),
            ..Default::default()
        };
        assert_eq!(
            small.max_tokens(),
            Some(config::AUTO_COMPACT_MIN_MAX_TOKENS)
        );
    }

    #[test]
    fn config_parses_auto_compact_section() {
        let c = config::Config::parse(
            "[auto_compact]\nenabled = false\nthreshold_percent = 65\nmax_tokens = 120000\nmid_turn = false\n",
        )
        .unwrap();
        assert!(!c.auto_compact.enabled());
        assert_eq!(c.auto_compact.threshold_percent(), 65);
        assert_eq!(c.auto_compact.max_tokens(), Some(120_000));
        assert!(!c.auto_compact.mid_turn());
    }

    #[test]
    fn should_idle_compact_matrix() {
        let mut s = session(160_000, Some(1_000_000), &["compact"], SessionStatus::Idle);
        s.role = ertangle_core::Role::Coordinator;
        s.last_turn_ms = Some(1_000_000);
        let cfg = config::AutoCompactCfg {
            idle_minutes: Some(45),
            ..Default::default()
        };
        let after_45m = 1_000_000 + 45 * 60_000;
        let before_45m = 1_000_000 + 45 * 60_000 - 1;

        assert!(should_idle_compact(&s, &cfg, after_45m, false, false));
        // Below idle_minutes.
        assert!(!should_idle_compact(&s, &cfg, before_45m, false, false));
        // Upper bound: still due just before TTL, not due at or after TTL.
        let just_before_ttl = 1_000_000 + ertangle_core::CACHE_COLD_TTL_MS - 1;
        let at_ttl = 1_000_000 + ertangle_core::CACHE_COLD_TTL_MS;
        assert!(should_idle_compact(&s, &cfg, just_before_ttl, false, false));
        assert!(!should_idle_compact(&s, &cfg, at_ttl, false, false));
        assert!(!should_idle_compact(
            &s,
            &cfg,
            at_ttl + 60_000,
            false,
            false
        ));
        // Configured idle_minutes at or above TTL is clamped to 59m so a warm window still exists.
        let clamped_cfg = config::AutoCompactCfg {
            idle_minutes: Some(90),
            ..Default::default()
        };
        assert!(should_idle_compact(
            &s,
            &clamped_cfg,
            just_before_ttl,
            false,
            false
        ));
        assert!(!should_idle_compact(&s, &clamped_cfg, at_ttl, false, false));
        // Already compacted this idle stretch or currently compacting.
        assert!(!should_idle_compact(&s, &cfg, after_45m, true, false));
        assert!(!should_idle_compact(&s, &cfg, after_45m, false, true));
        // Disabled when idle_minutes is None/0.
        assert!(!should_idle_compact(
            &s,
            &config::AutoCompactCfg::default(),
            after_45m,
            false,
            false
        ));
        // Below idle_min_tokens.
        s.context = Some(ContextUsage {
            used: 149_999,
            window: Some(1_000_000),
        });
        assert!(!should_idle_compact(&s, &cfg, after_45m, false, false));
        s.context = Some(ContextUsage {
            used: 160_000,
            window: Some(1_000_000),
        });
        // Non-matching role (worker excluded by default).
        s.role = ertangle_core::Role::Worker;
        assert!(!should_idle_compact(&s, &cfg, after_45m, false, false));
        s.role = ertangle_core::Role::Coordinator;
        // Over budget or missing compact command.
        s.over_budget = true;
        assert!(!should_idle_compact(&s, &cfg, after_45m, false, false));
        s.over_budget = false;
        s.slash_commands.clear();
        assert!(!should_idle_compact(&s, &cfg, after_45m, false, false));
    }

    #[test]
    fn resolve_auto_compact_triggers_differently_by_role() {
        let cfg = config::Config::parse(
            r#"
[auto_compact]
max_tokens = 300000

[roles.coordinator]
auto_compact_max_tokens = 120000

[roles.worker]
auto_compact_max_tokens = 250000
"#,
        )
        .unwrap();

        let mut coord = session(150_000, Some(1_000_000), &["compact"], SessionStatus::Idle);
        coord.role = ertangle_core::Role::Coordinator;
        let mut worker = session(150_000, Some(1_000_000), &["compact"], SessionStatus::Idle);
        worker.role = ertangle_core::Role::Worker;

        assert!(should_compact(
            &coord,
            &cfg.resolve_auto_compact(&coord.role),
            false,
        ));
        assert!(!should_compact(
            &worker,
            &cfg.resolve_auto_compact(&worker.role),
            false,
        ));
    }
}
