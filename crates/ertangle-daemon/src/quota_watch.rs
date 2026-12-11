//! Quota warnings and auto-handoff: leaves a handoff suggestion on sessions nearing quota;
//! when quota is exhausted and `[handoff] auto = true`, automatically hands off to the first available agent in `fallback`.

use std::sync::Arc;
use tr::tr;

use ertangle_core::{is_third_party_model, now_millis, AgentKind, Event, Quota, SessionId};

use crate::config::Config;
use crate::paths::config_dir;
use crate::{client_channel, lock, Shared};

/// Default warning threshold (percentage).
pub(crate) const DEFAULT_WARN_PERCENT: f32 = 90.0;
/// Maximum chain depth for auto-handoff (prevents A -> B -> A infinite loops).
const MAX_HANDOFF_DEPTH: usize = 3;

/// Quota warning sent to agents (fixed English protocol format).
/// Early notice when the agent itself reports "approaching limit" (Claude `allowed_warning`): milder than `QUOTA_WARN`.
pub(crate) fn quota_notice_body(agent: &str, used: f32) -> String {
    format!(
        "QUOTA_NOTICE {agent} {used:.0}% (provider warning): avoid spawning new {agent} workers unless necessary (prefer other agents with available quota); finish current {agent} tasks and commit progress."
    )
}

pub(crate) fn quota_warn_body(agent: &str, used: f32) -> String {
    format!(
        "QUOTA_WARN {agent} {used:.0}%: stop spawning new {agent} workers (other agents with available quota may still be used); if you or your active workers run on {agent}, checkpoint/commit work now and report status."
    )
}

/// Appended to warnings that concern only Antigravity's third-party windows.
const THIRD_PARTY_SCOPE_NOTE: &str = " Applies to antigravity Claude/GPT models only.";

/// Whether `s` is metered by `agent`'s quota, limited to one model family when `third_party` is set.
fn draws_on_quota(s: &ertangle_core::Session, agent: &str, third_party: Option<bool>) -> bool {
    s.kind.id() == agent
        && third_party
            .is_none_or(|tp| ertangle_core::is_third_party_model(s.model.as_deref()) == tp)
}

/// Determines whether a session should receive a quota warning/notice for `agent`:
/// - Must be in a live state.
/// - When `only_coordinators = true` (for `QUOTA_NOTICE`), notify only Coordinators that either are `agent` themselves or have a live `agent` session in their subtree.
/// - When `only_coordinators = false` (for `QUOTA_WARN`), notify all live `agent` sessions and any Coordinator with a live `agent` session in its subtree.
pub(crate) fn should_notify_quota(
    s: &ertangle_core::Session,
    all_sessions: &std::collections::BTreeMap<SessionId, ertangle_core::Session>,
    agent: &str,
    third_party: Option<bool>,
    only_coordinators: bool,
) -> bool {
    if !s.status.is_live() {
        return false;
    }
    if only_coordinators && s.role != ertangle_core::Role::Coordinator {
        return false;
    }
    if draws_on_quota(s, agent, third_party) {
        return true;
    }
    if s.role == ertangle_core::Role::Coordinator {
        return all_sessions.values().any(|other| {
            if !other.status.is_live() || !draws_on_quota(other, agent, third_party) {
                return false;
            }
            // Walk up `parent` to check if this belongs to the coordinator's subtree
            let mut cur = other.parent.as_deref();
            let mut depth = 0;
            while let Some(pid) = cur {
                if pid == s.id {
                    return true;
                }
                cur = all_sessions.get(pid).and_then(|p| p.parent.as_deref());
                depth += 1;
                if depth > 32 {
                    break;
                }
            }
            false
        });
    }
    false
}

/// Quota check result before spawning a child agent.
#[derive(Debug, PartialEq)]
pub(crate) enum SpawnQuota {
    /// Allowed; includes a short summary (`None` when quota info is unavailable).
    Ok(Option<String>),
    /// Switch to another agent.
    Fallback(AgentKind, Option<String>, String),
    /// Rejected, with an English reason.
    Reject(String),
}

/// Decides which agent to use when an agent spawns a child: checks auth and quota, switching to `fallback` if needed or rejecting if none available.
pub(crate) fn check_spawn_quota(
    kind: &AgentKind,
    model: Option<&str>,
    quotas: &std::collections::BTreeMap<String, Quota>,
    auth_statuses: &std::collections::BTreeMap<String, ertangle_core::AuthStatus>,
    fallback: &[String],
    warn_percent: f32,
    now_ms: u64,
) -> SpawnQuota {
    if let Some(auth) = auth_statuses
        .get(kind.id())
        .filter(|a| !a.state.is_schedulable())
    {
        if let Some((k, m)) = pick_fallback(fallback, kind, model, quotas, auth_statuses, now_ms) {
            let note = format!(
                "auth for {} is {}; switched to {}",
                kind.id(),
                auth.state.id(),
                k.id()
            );
            return SpawnQuota::Fallback(k, m, note);
        }
        return SpawnQuota::Reject(format!(
            "auth for {} is {}; re-authenticate or switch agent",
            kind.id(),
            auth.state.id()
        ));
    }
    let Some(q) = quotas.get(kind.id()) else {
        return SpawnQuota::Ok(None);
    };
    if *kind == AgentKind::Antigravity
        && model.is_some_and(|m| !m.starts_with("gemini") && !is_third_party_model(Some(m)))
    {
        tracing::debug!(
            ?model,
            "unknown antigravity model family; using primary quota windows"
        );
    }
    let used = q.max_used_live_for(model, now_ms);
    let window = q
        .live_windows_for(model, now_ms)
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
        .map(|w| w.name.clone());
    let summary = match &window {
        Some(w) => format!("quota {} {used:.0}% ({w} window)", q.agent),
        None => format!("quota {} {used:.0}%", q.agent),
    };
    if !q.is_reached_for(model, now_ms) && used < warn_percent {
        return SpawnQuota::Ok(Some(summary));
    }
    if let Some((k, m)) = pick_fallback(fallback, kind, model, quotas, auth_statuses, now_ms) {
        let note = format!("{summary}; switched to {}", k.id());
        return SpawnQuota::Fallback(k, m, note);
    }
    let reset = q
        .live_windows_for(model, now_ms)
        .filter_map(|w| w.resets_at_ms)
        .min()
        .map(|r| {
            format!(
                " Resets in {}.",
                ertangle_core::format_remaining(r.saturating_sub(now_ms))
            )
        })
        .unwrap_or_default();
    SpawnQuota::Reject(format!(
        "{summary} is at/over the warn threshold ({warn_percent:.0}%) and no fallback agent is available. Do not spawn more workers: finish the work inline or wait for the quota reset.{reset}"
    ))
}

/// Parses a `handoff.fallback` entry (`"kind"` or `"kind:model"`) into `(AgentKind, Option<model>)`.
pub(crate) fn parse_fallback_entry(entry: &str) -> Option<(AgentKind, Option<String>)> {
    let (k, m) = match entry.split_once(':') {
        Some((k, m)) if !m.is_empty() => (k, Some(m.to_string())),
        _ => (entry, None),
    };
    let kind = AgentKind::parse(k)?;
    Some((kind, m))
}

/// Picks the first available handoff target from `fallback` (`kind[:model]`): must draw on a different quota from the source, have schedulable auth, and not be at full quota.
pub(crate) fn pick_fallback(
    fallback: &[String],
    source: &AgentKind,
    source_model: Option<&str>,
    quotas: &std::collections::BTreeMap<String, Quota>,
    auth_statuses: &std::collections::BTreeMap<String, ertangle_core::AuthStatus>,
    now_ms: u64,
) -> Option<(AgentKind, Option<String>)> {
    fallback.iter().find_map(|entry| {
        let (kind, m) = parse_fallback_entry(entry)?;
        let model = m.as_deref();
        // Switching models on the same agent usually shares the same account quota and does not help,
        // except across Antigravity's model families, which are metered separately.
        let other_family = kind == AgentKind::Antigravity
            && model.is_some()
            && is_third_party_model(model) != is_third_party_model(source_model);
        if kind.id() == source.id() && !other_family {
            return None;
        }
        let auth_blocked = auth_statuses
            .get(kind.id())
            .is_some_and(|a| !a.state.is_schedulable());
        let quota_blocked = quotas.get(kind.id()).is_some_and(|q| {
            // Same quota record as the source: only a separate set of windows can help.
            (kind.id() == source.id() && !q.splits_by_model_family())
                || q.is_reached_for(model, now_ms)
                || q.max_used_live_for(model, now_ms) >= 100.0
        });
        (!auth_blocked && !quota_blocked).then_some((kind, m))
    })
}

impl Shared {
    pub(crate) fn session_config(&self, s: &ertangle_core::Session) -> Config {
        let cwd = std::path::Path::new(&s.cwd);
        let root = std::path::Path::new(s.project_root());
        let def = self.default_cwd();
        let dir = if cwd.join(".ertangle").join("config.toml").is_file() {
            cwd
        } else if root.join(".ertangle").join("config.toml").is_file() {
            root
        } else if def.join(".ertangle").join("config.toml").is_file() {
            &def
        } else {
            cwd
        };
        Config::load(&config_dir(), dir)
    }

    /// Called by `ingest` after emitting `Event::Cost`: checks per-session and tree-wide budget limits.
    pub(crate) fn check_budget(self: &Arc<Self>, sid: &SessionId) {
        let Some(s) = lock(&self.inner).state.sessions.get(sid).cloned() else {
            return;
        };
        let cfg = self.session_config(&s);
        let warn_pct = cfg
            .limits
            .warn_percent
            .unwrap_or(crate::config::DEFAULT_BUDGET_WARN_PERCENT);

        // 1) Per-session limit: if no USD figure (usd == 0 with tokens present), check the role's
        //    token limit (built-in default for workers); otherwise check USD.
        let total_tokens = s.cost.input_tokens.saturating_add(s.cost.output_tokens);
        let usd_limit = s
            .budget_usd
            .or_else(|| cfg.resolve_budget_usd(&s.role, None));
        let tok_limit = cfg
            .resolve_session_tokens(&s.role)
            .filter(|_| s.cost.usd == 0.0 && total_tokens > 0);
        if let Some(tok_limit) = tok_limit {
            let pct = total_tokens as f64 * 100.0 / tok_limit as f64;
            if pct < warn_pct {
                lock_set(&self.budget_warned).remove(sid);
            } else if lock_set(&self.budget_warned).insert(sid.clone()) {
                self.emit(Event::SessionNote {
                    session: sid.clone(),
                    note: tr!(
                        "token 用量已達 {used}/{limit} ({pct}%)，接近上限",
                        used = ertangle_core::human_tokens(total_tokens),
                        limit = ertangle_core::human_tokens(tok_limit),
                        pct = format!("{pct:.0}")
                    ),
                });
            }
            if total_tokens >= tok_limit {
                if let Some((_, ctl)) = self.control(sid) {
                    // Cancel over-budget session; ignore if process has already exited
                    let _ = ctl.cancel();
                }
                self.emit(Event::SessionOverBudget {
                    session: sid.clone(),
                    spent: total_tokens as f64,
                    limit: tok_limit as f64,
                });
            }
        } else if let Some(limit) = usd_limit.filter(|&l| l > 0.0) {
            let spent = s.cost.usd;
            let pct = spent * 100.0 / limit;
            if pct < warn_pct {
                lock_set(&self.budget_warned).remove(sid);
            } else if lock_set(&self.budget_warned).insert(sid.clone()) {
                self.emit(Event::SessionNote {
                    session: sid.clone(),
                    note: tr!(
                        "成本已達 ${spent}/{limit} ({pct}%)，接近上限",
                        spent = format!("{spent:.2}"),
                        limit = ertangle_core::format_usd_limit(limit),
                        pct = format!("{pct:.0}")
                    ),
                });
            }
            if spent >= limit {
                if let Some((_, ctl)) = self.control(sid) {
                    // Cancel over-budget session; ignore if process has already exited
                    let _ = ctl.cancel();
                }
                self.emit(Event::SessionOverBudget {
                    session: sid.clone(),
                    spent,
                    limit,
                });
            }
        }

        // 2) Tree-wide limit (`tree_usd`): walk up from this session to the root, sum the entire tree, and cancel all live sessions in the tree if exceeded.
        if let Some(tree_limit) = cfg.limits.tree_usd.filter(|&l| l > 0.0) {
            let (tree_spent, to_stop) = {
                let inner = lock(&self.inner);
                let spent = inner.state.tree_cost_usd(sid);
                let mut targets = Vec::new();
                if spent >= tree_limit {
                    for tid in inner.state.tree_sessions(sid) {
                        if let Some(ts) = inner.state.sessions.get(&tid) {
                            if ts.status.is_live() {
                                let ctl = inner.sessions.get(&tid).map(|e| e.ctl.clone());
                                targets.push((tid, ts.over_budget, ctl));
                            }
                        }
                    }
                }
                (spent, targets)
            };
            for (tid, already_over, ctl) in to_stop {
                if let Some(ctl) = ctl {
                    // Cancel over-budget session; ignore if process has already exited
                    let _ = ctl.cancel();
                }
                if !already_over {
                    self.emit(Event::SessionOverBudget {
                        session: tid,
                        spent: tree_spent,
                        limit: tree_limit,
                    });
                }
            }
        }
    }

    /// Called by `ingest` after a quota event.
    pub(crate) fn react_to_quota(self: &Arc<Self>, event: &Event) {
        match event {
            Event::QuotaUpdated { quota } => {
                self.warn_if_quota_high(quota);
                self.trigger_deferred_spawns();
            }
            Event::SessionLimited { session, .. } => self.maybe_auto_handoff(session),
            _ => {}
        }
    }

    fn handoff_cfg(&self, cwd: &std::path::Path) -> crate::config::HandoffCfg {
        Config::load(&config_dir(), cwd).handoff
    }

    /// Leaves a handoff suggestion on running sessions of `quota.agent` when usage crosses the threshold (notifies once per crossing).
    fn warn_if_quota_high(self: &Arc<Self>, quota: &Quota) {
        if quota.splits_by_model_family() {
            self.warn_for_family(quota, Some(false));
            self.warn_for_family(quota, Some(true));
        } else {
            self.warn_for_family(quota, None);
        }
    }

    /// `third_party` selects one model family of a split quota; `None` covers the whole agent.
    fn warn_for_family(self: &Arc<Self>, quota: &Quota, third_party: Option<bool>) {
        // Any third-party id selects the `3p-*` windows.
        let model = (third_party == Some(true)).then_some("claude-");
        let key = match third_party {
            Some(true) => format!("{}:3p", quota.agent),
            _ => quota.agent.clone(),
        };
        let scope = match third_party {
            Some(true) => THIRD_PARTY_SCOPE_NOTE,
            _ => "",
        };
        let now = now_millis();
        let cwd = self.default_cwd();
        let threshold = self
            .handoff_cfg(&cwd)
            .warn_percent
            .unwrap_or(DEFAULT_WARN_PERCENT);
        let used = quota.max_used_live_for(model, now);
        let notice_key = format!("{key}:notice");
        if used < threshold && !quota.is_reached_for(model, now) {
            lock_set(&self.quota_warned).remove(&key);
            if !quota.warning {
                lock_set(&self.quota_warned).remove(&notice_key);
                return;
            }
            // Below threshold, but agent reports approaching limit: notify coordinator once, leave other sessions alone.
            if !lock_set(&self.quota_warned).insert(notice_key) {
                return;
            }
            let coordinators: Vec<SessionId> = {
                let inner = lock(&self.inner);
                inner
                    .state
                    .sessions
                    .values()
                    .filter(|s| {
                        should_notify_quota(
                            s,
                            &inner.state.sessions,
                            &quota.agent,
                            third_party,
                            true,
                        )
                    })
                    .map(|s| s.id.clone())
                    .collect()
            };
            let body = quota_notice_body(&quota.agent, used) + scope;
            for rid in coordinators {
                // Ignore quota notice delivery failure (e.g. target no longer exists)
                let _ = self.deliver_message(
                    Some("ertangle".into()),
                    ertangle_core::Target::Direct(rid),
                    ertangle_core::MsgKind::Chat,
                    body.clone(),
                    None,
                );
            }
            return;
        }
        if !lock_set(&self.quota_warned).insert(key) {
            return;
        }
        let live: Vec<SessionId> = lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|s| draws_on_quota(s, &quota.agent, third_party) && s.status.is_live())
            .map(|s| s.id.clone())
            .collect();
        // Immediate notification: sessions of this agent and related coordinators (via bus, capable of waking `ertangle_wait`).
        let recipients: Vec<SessionId> = {
            let inner = lock(&self.inner);
            inner
                .state
                .sessions
                .values()
                .filter(|s| {
                    should_notify_quota(s, &inner.state.sessions, &quota.agent, third_party, false)
                })
                .map(|s| s.id.clone())
                .collect()
        };
        let body = quota_warn_body(&quota.agent, used) + scope;
        for rid in recipients {
            // Ignore quota notice delivery failure (e.g. target no longer exists)
            let _ = self.deliver_message(
                Some("ertangle".into()),
                ertangle_core::Target::Direct(rid),
                ertangle_core::MsgKind::Chat,
                body.clone(),
                None,
            );
        }
        for sid in live {
            self.emit(Event::SessionNote {
                session: sid,
                note: tr!(
                    "{agent} 額度已用 {used}%，快用完了；需要時用 :handoff 交接給其他 agent",
                    agent = quota.agent,
                    used = format!("{used:.0}")
                ),
            });
        }
    }

    /// Automatically hands off when quota is exhausted and `[handoff] auto = true`.
    fn maybe_auto_handoff(self: &Arc<Self>, sid: &SessionId) {
        let Some(src) = lock(&self.inner).state.sessions.get(sid).cloned() else {
            return;
        };
        let cfg = self.handoff_cfg(std::path::Path::new(&src.cwd));
        if cfg.auto != Some(true) {
            return;
        }
        if src.label.matches('→').count() >= MAX_HANDOFF_DEPTH {
            tracing::warn!(
                "{} 已連續交接 {MAX_HANDOFF_DEPTH} 次，不再自動交接",
                src.label
            );
            return;
        }
        let (quotas, auth_statuses) = {
            let g = lock(&self.inner);
            (g.state.quotas.clone(), g.state.auth_statuses.clone())
        };
        let fallback =
            self.session_config(&src)
                .fallback_with_models(&cfg.fallback, &src.role, None);
        let Some((kind, model)) = pick_fallback(
            &fallback,
            &src.kind,
            src.model.as_deref(),
            &quotas,
            &auth_statuses,
            now_millis(),
        ) else {
            self.emit(Event::SessionNote {
                session: sid.clone(),
                note: tr!("額度用完，但 [handoff] fallback 沒有可用的 agent；請手動 :handoff"),
            });
            return;
        };
        let shared = self.clone();
        let sid = sid.clone();
        // Suppress task-blocking on the old session's exit until auto-handoff transfers tasks.
        lock(&self.inner).handing_off.insert(sid.clone());
        // Handoff spawns a new process; do not block the ingest thread.
        std::thread::spawn(move || {
            let (tx, _rx) = client_channel(None);
            crate::handlers::session::handle_handoff(
                &shared,
                &tx,
                sid,
                kind,
                model,
                None,
                Some("auto handoff: the previous agent ran out of quota".into()),
                None,
                None,
                false,
            );
        });
    }
}

fn lock_set(
    m: &std::sync::Mutex<std::collections::HashSet<String>>,
) -> std::sync::MutexGuard<'_, std::collections::HashSet<String>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::QuotaWindow;
    use std::collections::BTreeMap;

    fn q(agent: &str, pct: f32, reached: bool, resets: Option<u64>) -> Quota {
        Quota {
            agent: agent.into(),
            windows: vec![QuotaWindow {
                name: "5h".into(),
                used_percent: pct,
                resets_at_ms: resets,
            }],
            reached,
            warning: false,
            updated_ms: 0,
        }
    }

    #[test]
    fn pressure_ignores_reset_windows() {
        assert_eq!(q("claude", 95.0, false, Some(5)).max_used_live(10), 0.0);
        assert_eq!(q("claude", 95.0, false, Some(50)).max_used_live(10), 95.0);
    }

    #[test]
    fn antigravity_third_party_pressure_does_not_block_spawn() {
        let mut quota = q("antigravity", 61.0, false, None);
        quota.windows.push(QuotaWindow {
            name: "3p-7d".into(),
            used_percent: 90.33,
            resets_at_ms: Some(100),
        });
        let quotas = BTreeMap::from([("antigravity".into(), quota)]);

        let empty_auth = BTreeMap::new();
        assert_eq!(
            check_spawn_quota(
                &AgentKind::Antigravity,
                None,
                &quotas,
                &empty_auth,
                &[],
                90.0,
                0
            ),
            SpawnQuota::Ok(Some("quota antigravity 61% (5h window)".into()))
        );
    }

    #[test]
    fn fallback_skips_same_agent_and_exhausted_ones() {
        let fb = vec![
            "claude:sonnet".to_string(),
            "codex".to_string(),
            "opencode".to_string(),
        ];
        let mut quotas = BTreeMap::new();
        let empty_auth = BTreeMap::new();
        let src = AgentKind::ClaudeCode;
        assert_eq!(
            pick_fallback(&fb, &src, None, &quotas, &empty_auth, 0)
                .unwrap()
                .0
                .id(),
            "codex"
        );
        quotas.insert("codex".into(), q("codex", 100.0, true, None));
        assert_eq!(
            pick_fallback(&fb, &src, None, &quotas, &empty_auth, 0)
                .unwrap()
                .0
                .id(),
            "opencode"
        );
        assert!(
            pick_fallback(&["claude".to_string()], &src, None, &quotas, &empty_auth, 0).is_none()
        );
        assert!(
            pick_fallback(&["bogus".to_string()], &src, None, &quotas, &empty_auth, 0).is_none()
        );
    }

    #[test]
    fn spawn_and_fallback_allow_agent_after_exhausted_window_resets() {
        let claude = AgentKind::ClaudeCode;
        let mut quotas = BTreeMap::new();
        let empty_auth = BTreeMap::new();
        let quota = Quota {
            agent: "claude".into(),
            windows: vec![
                QuotaWindow {
                    name: "5h".into(),
                    used_percent: 100.0,
                    resets_at_ms: Some(100),
                },
                QuotaWindow {
                    name: "7d".into(),
                    used_percent: 51.0,
                    resets_at_ms: Some(500),
                },
            ],
            reached: true,
            warning: false,
            updated_ms: 0,
        };
        quotas.insert("claude".into(), quota.clone());

        // At now_ms = 50: 5h not reset -> rejected or fallback triggered.
        assert!(matches!(
            check_spawn_quota(&claude, None, &quotas, &empty_auth, &[], 90.0, 50),
            SpawnQuota::Reject(_)
        ));
        assert!(pick_fallback(
            &["claude".to_string()],
            &AgentKind::Codex,
            None,
            &quotas,
            &empty_auth,
            50
        )
        .is_none());

        // At now_ms = 150: 5h has reset, 7d is 51% < 90% -> allowed.
        assert!(matches!(
            check_spawn_quota(&claude, None, &quotas, &empty_auth, &[], 90.0, 150),
            SpawnQuota::Ok(_)
        ));
        assert!(pick_fallback(
            &["claude".to_string()],
            &AgentKind::Codex,
            None,
            &quotas,
            &empty_auth,
            150
        )
        .is_some());

        // If 7d is 100%: still blocked even after 5h reset.
        let mut quota_full = quota;
        quota_full.windows[1].used_percent = 100.0;
        quotas.insert("claude".into(), quota_full);
        assert!(matches!(
            check_spawn_quota(&claude, None, &quotas, &empty_auth, &[], 90.0, 150),
            SpawnQuota::Reject(_)
        ));
        assert!(pick_fallback(
            &["claude".to_string()],
            &AgentKind::Codex,
            None,
            &quotas,
            &empty_auth,
            150
        )
        .is_none());
    }

    #[test]
    fn spawn_quota_ok_fallback_reject() {
        let claude = AgentKind::ClaudeCode;
        let mut quotas = BTreeMap::new();
        let empty_auth = BTreeMap::new();
        // No quota data: allow with no summary.
        assert_eq!(
            check_spawn_quota(&claude, None, &quotas, &empty_auth, &[], 90.0, 0),
            SpawnQuota::Ok(None)
        );
        quotas.insert("claude".into(), q("claude", 72.0, false, None));
        match check_spawn_quota(&claude, None, &quotas, &empty_auth, &[], 90.0, 0) {
            SpawnQuota::Ok(Some(n)) => assert_eq!(n, "quota claude 72% (5h window)"),
            o => panic!("{o:?}"),
        }
        // Tight quota with fallback available: switch agent.
        quotas.insert("claude".into(), q("claude", 95.0, false, None));
        let fb = vec!["codex".to_string()];
        match check_spawn_quota(&claude, None, &quotas, &empty_auth, &fb, 90.0, 0) {
            SpawnQuota::Fallback(k, _, n) => {
                assert_eq!(k.id(), "codex");
                assert!(n.contains("switched to codex"), "{n}");
            }
            o => panic!("{o:?}"),
        }
        // No fallback: reject with reset time.
        quotas.insert("claude".into(), q("claude", 100.0, true, Some(3_600_000)));
        match check_spawn_quota(&claude, None, &quotas, &empty_auth, &[], 90.0, 0) {
            SpawnQuota::Reject(e) => {
                assert!(e.contains("inline") && e.contains("Resets in 1h00m"), "{e}")
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn spawn_quota_skips_expired_and_missing_auth() {
        let claude = AgentKind::ClaudeCode;
        let quotas = BTreeMap::new();
        let mut auth = BTreeMap::new();
        auth.insert(
            "claude".into(),
            ertangle_core::AuthStatus {
                agent: "claude".into(),
                state: ertangle_core::AuthState::Expired,
                detail: None,
                checked_ms: 0,
            },
        );
        auth.insert(
            "codex".into(),
            ertangle_core::AuthStatus {
                agent: "codex".into(),
                state: ertangle_core::AuthState::Missing,
                detail: None,
                checked_ms: 0,
            },
        );
        let fb = vec!["codex".to_string(), "opencode".to_string()];
        // codex has Missing auth, so fallback skips codex and picks opencode
        match check_spawn_quota(&claude, None, &quotas, &auth, &fb, 90.0, 0) {
            SpawnQuota::Fallback(k, _, note) => {
                assert_eq!(k.id(), "opencode");
                assert!(note.contains("auth for claude is expired"));
            }
            o => panic!("{o:?}"),
        }
        // No schedulable fallback -> Reject with actionable English error
        match check_spawn_quota(&claude, None, &quotas, &auth, &["codex".into()], 90.0, 0) {
            SpawnQuota::Reject(e) => {
                assert!(e.contains("auth for claude is expired"), "{e}");
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn quota_notice_body_is_softer_than_warn() {
        let b = quota_notice_body("claude", 77.0);
        assert!(b.starts_with("QUOTA_NOTICE claude 77%"), "{b}");
        assert!(!b.contains("stop spawning"));
    }

    #[test]
    fn quota_warn_body_format() {
        assert_eq!(
            quota_warn_body("claude", 91.4),
            "QUOTA_WARN claude 91%: stop spawning new claude workers (other agents with available quota may still be used); if you or your active workers run on claude, checkpoint/commit work now and report status."
        );
    }

    fn make_sess(
        id: &str,
        kind: AgentKind,
        role: ertangle_core::Role,
        parent: Option<&str>,
        live: bool,
    ) -> ertangle_core::Session {
        ertangle_core::Session {
            remote_parent: None,
            id: id.into(),
            kind,
            label: id.into(),
            cwd: "/tmp".into(),
            branch: None,
            role,
            status: if live {
                ertangle_core::SessionStatus::Idle
            } else {
                ertangle_core::SessionStatus::Exited
            },
            model: None,
            cost: Default::default(),
            parent: parent.map(|s| s.into()),
            created_ms: 0,
            transport: String::new(),
            status_note: None,
            repo_root: None,
            permission: Default::default(),
            context: None,
            native_id: None,
            budget_usd: None,
            over_budget: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
        }
    }

    #[test]
    fn should_notify_quota_filters_unrelated_coordinators() {
        use ertangle_core::Role;

        let mut all_sessions = BTreeMap::new();

        // 1. A claude worker and a claude coordinator
        let claude_worker = make_sess("ses_cw", AgentKind::ClaudeCode, Role::Worker, None, true);
        let claude_coord = make_sess(
            "ses_cc",
            AgentKind::ClaudeCode,
            Role::Coordinator,
            None,
            true,
        );
        all_sessions.insert(claude_worker.id.clone(), claude_worker.clone());
        all_sessions.insert(claude_coord.id.clone(), claude_coord.clone());

        // Both match QUOTA_WARN (only_coordinators = false)
        assert!(should_notify_quota(
            &claude_worker,
            &all_sessions,
            "claude",
            None,
            false
        ));
        assert!(should_notify_quota(
            &claude_coord,
            &all_sessions,
            "claude",
            None,
            false
        ));
        // QUOTA_NOTICE (only_coordinators = true): only coordinator matches
        assert!(!should_notify_quota(
            &claude_worker,
            &all_sessions,
            "claude",
            None,
            true
        ));
        assert!(should_notify_quota(
            &claude_coord,
            &all_sessions,
            "claude",
            None,
            true
        ));

        // 2. An antigravity coordinator with a live claude child worker
        let agy_coord_with_claude = make_sess(
            "ses_ac1",
            AgentKind::Antigravity,
            Role::Coordinator,
            None,
            true,
        );
        let child_claude_worker = make_sess(
            "ses_ccw",
            AgentKind::ClaudeCode,
            Role::Worker,
            Some("ses_ac1"),
            true,
        );
        all_sessions.insert(
            agy_coord_with_claude.id.clone(),
            agy_coord_with_claude.clone(),
        );
        all_sessions.insert(child_claude_worker.id.clone(), child_claude_worker.clone());

        assert!(should_notify_quota(
            &agy_coord_with_claude,
            &all_sessions,
            "claude",
            None,
            false
        ));
        assert!(should_notify_quota(
            &agy_coord_with_claude,
            &all_sessions,
            "claude",
            None,
            true
        ));

        // 3. An antigravity coordinator with only antigravity child workers, or no workers, or exited claude worker
        let agy_coord_solo = make_sess(
            "ses_ac2",
            AgentKind::Antigravity,
            Role::Coordinator,
            None,
            true,
        );
        all_sessions.insert(agy_coord_solo.id.clone(), agy_coord_solo.clone());
        assert!(!should_notify_quota(
            &agy_coord_solo,
            &all_sessions,
            "claude",
            None,
            false
        ));
        assert!(!should_notify_quota(
            &agy_coord_solo,
            &all_sessions,
            "claude",
            None,
            true
        ));

        let agy_child_worker = make_sess(
            "ses_aw",
            AgentKind::Antigravity,
            Role::Worker,
            Some("ses_ac2"),
            true,
        );
        all_sessions.insert(agy_child_worker.id.clone(), agy_child_worker.clone());
        assert!(!should_notify_quota(
            &agy_coord_solo,
            &all_sessions,
            "claude",
            None,
            false
        ));
        assert!(!should_notify_quota(
            &agy_coord_solo,
            &all_sessions,
            "claude",
            None,
            true
        ));

        // Exited claude worker under agy_coord_solo
        let exited_claude = make_sess(
            "ses_ex_c",
            AgentKind::ClaudeCode,
            Role::Worker,
            Some("ses_ac2"),
            false,
        );
        all_sessions.insert(exited_claude.id.clone(), exited_claude.clone());
        assert!(!should_notify_quota(
            &agy_coord_solo,
            &all_sessions,
            "claude",
            None,
            false
        ));
        assert!(!should_notify_quota(
            &agy_coord_solo,
            &all_sessions,
            "claude",
            None,
            true
        ));
    }

    fn split_quota(gemini: f32, third_party: f32) -> Quota {
        let w = |name: &str, used_percent| QuotaWindow {
            name: name.into(),
            used_percent,
            resets_at_ms: Some(3_600_000),
        };
        Quota {
            agent: "antigravity".into(),
            windows: vec![w("7d", gemini), w("3p-7d", third_party)],
            reached: false,
            warning: false,
            updated_ms: 0,
        }
    }

    const CLAUDE_MODEL: Option<&str> = Some("claude-sonnet-5-5-high");

    #[test]
    fn spawn_gate_uses_the_window_set_of_the_model() {
        let kind = AgentKind::Antigravity;
        let auth = BTreeMap::new();
        let check = |quota: Quota, model| {
            let quotas = BTreeMap::from([("antigravity".into(), quota)]);
            check_spawn_quota(&kind, model, &quotas, &auth, &[], 90.0, 0)
        };

        assert_eq!(
            check(split_quota(99.0, 0.0), CLAUDE_MODEL),
            SpawnQuota::Ok(Some("quota antigravity 0% (3p-7d window)".into()))
        );
        let SpawnQuota::Reject(reason) = check(split_quota(0.0, 95.0), CLAUDE_MODEL) else {
            panic!("third-party model must be rejected");
        };
        assert!(
            reason.contains("95% (3p-7d window)") && reason.contains("Resets in 1h00m"),
            "{reason}"
        );
        for model in [None, Some("gemini-3-pro"), Some("mystery-1")] {
            assert!(matches!(
                check(split_quota(99.0, 0.0), model),
                SpawnQuota::Reject(_)
            ));
            assert!(matches!(
                check(split_quota(0.0, 95.0), model),
                SpawnQuota::Ok(_)
            ));
        }
    }

    #[test]
    fn fallback_can_switch_antigravity_model_family() {
        let auth = BTreeMap::new();
        let fb = vec!["antigravity:claude-sonnet-5-5-high".to_string()];
        let pick = |quota: Quota, source: AgentKind, source_model| {
            let quotas = BTreeMap::from([("antigravity".into(), quota)]);
            pick_fallback(&fb, &source, source_model, &quotas, &auth, 0)
        };
        let agy = AgentKind::Antigravity;

        assert!(pick(split_quota(100.0, 0.0), agy.clone(), None).is_some());
        assert!(pick(split_quota(100.0, 0.0), AgentKind::Codex, None).is_some());
        assert!(pick(split_quota(0.0, 100.0), AgentKind::Codex, None).is_none());
        assert!(pick(split_quota(100.0, 0.0), agy.clone(), CLAUDE_MODEL).is_none());
        // Without separate `3p-*` windows both families share one quota.
        assert!(pick(q("antigravity", 10.0, false, None), agy, None).is_none());
    }

    #[test]
    fn quota_warning_recipients_follow_the_model_family() {
        let mut s = make_sess(
            "agy-worker",
            AgentKind::Antigravity,
            ertangle_core::Role::Worker,
            None,
            true,
        );
        s.model = CLAUDE_MODEL.map(str::to_string);
        let all = BTreeMap::from([(s.id.clone(), s.clone())]);
        assert!(should_notify_quota(
            &s,
            &all,
            "antigravity",
            Some(true),
            false
        ));
        assert!(!should_notify_quota(
            &s,
            &all,
            "antigravity",
            Some(false),
            false
        ));
        s.model = None;
        assert!(!should_notify_quota(
            &s,
            &all,
            "antigravity",
            Some(true),
            false
        ));
        assert!(should_notify_quota(
            &s,
            &all,
            "antigravity",
            Some(false),
            false
        ));
    }
}
