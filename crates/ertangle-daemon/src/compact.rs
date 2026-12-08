//! Auto-compact: when a session returns to idle and context usage exceeds the threshold, the daemon sends `/compact` on its behalf.
//!
//! Only applies to sessions whose agent declares support for the `compact` slash command (verified with Claude stream-json);
//! other agents are unaffected so `/compact` is not sent as plain text into the conversation.

use super::*;

/// Determines whether this session should auto-compact right now (pure function for easy testing).
pub(crate) fn should_compact(
    s: &ertangle_core::Session,
    cfg: &config::AutoCompactCfg,
    already_compacting: bool,
) -> bool {
    if !cfg.enabled() || already_compacting {
        return false;
    }
    if s.status != SessionStatus::Idle || s.over_budget {
        return false;
    }
    if !s.slash_commands.iter().any(|c| c == "compact") {
        return false;
    }
    let Some(ctx) = s.context else {
        return false;
    };
    let pct_due = ctx.window.filter(|w| *w > 0).is_some_and(|window| {
        ctx.used.saturating_mul(100) >= window.saturating_mul(u64::from(cfg.threshold_percent()))
    });
    let cap_due = cfg.max_tokens().is_some_and(|cap| ctx.used >= cap);
    pct_due || cap_due
}

impl Shared {
    /// Called on returning to `Idle`: if the just-finished turn was an auto-compact turn, just clear the flag; otherwise send `/compact` if usage exceeds threshold.
    /// Returns whether `/compact` was sent (callers skip queue draining and unread reminders accordingly).
    pub(crate) fn auto_compact_if_needed(self: &Arc<Self>, sid: &SessionId) -> bool {
        if lock(&self.inner).auto_compacting.remove(sid) {
            return false;
        }
        let Some(cwd) = lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .map(|s| PathBuf::from(&s.cwd))
        else {
            return false;
        };
        let cfg = config::Config::load(&config_dir(), &cwd).auto_compact;
        {
            let mut inner = lock(&self.inner);
            let due = inner
                .state
                .sessions
                .get(sid)
                .is_some_and(|s| should_compact(s, &cfg, false));
            if !due {
                return false;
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
            "[auto_compact]\nenabled = false\nthreshold_percent = 65\nmax_tokens = 120000\n",
        )
        .unwrap();
        assert!(!c.auto_compact.enabled());
        assert_eq!(c.auto_compact.threshold_percent(), 65);
        assert_eq!(c.auto_compact.max_tokens(), Some(120_000));
    }
}
