//! Cost statistics and event replay subcommands (cost, replay).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{bail, Result};
use ertangle_protocol::{Frame, Request};
use tr::tr;

use super::roundtrip;

pub(crate) fn cmd_quota(json: bool) -> Result<()> {
    let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
        bail!("{}", tr!("未取得快照"));
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&state.quotas)?);
        return Ok(());
    }
    if state.quotas.is_empty() {
        println!("{}", tr!("(尚無額度資料：agent 執行過一個回合後才會回報)"));
        return Ok(());
    }
    let now = ertangle_core::now_millis();
    for q in state.quotas.values() {
        println!(
            "{}",
            tr!(
                "{summary}   ({age} 前更新)",
                summary = q.summary(now),
                age = ertangle_core::format_remaining(now.saturating_sub(q.updated_ms))
            )
        );
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
struct ProjectCost {
    project: String,
    sessions: usize,
    usd: f64,
    input_tokens: u64,
    output_tokens: u64,
    cache_write_tokens: u64,
    cache_read_tokens: u64,
    max_context_used: u64,
    agents: BTreeMap<String, usize>,
}

impl ProjectCost {
    fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "project": self.project,
            "sessions": self.sessions,
            "usd": self.usd,
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_write_tokens": self.cache_write_tokens,
            "cache_read_tokens": self.cache_read_tokens,
            "max_context_used": self.max_context_used,
            "agents": self.agents,
        })
    }
}

fn aggregate_by_project<'a, I>(sessions: I) -> Vec<ProjectCost>
where
    I: IntoIterator<Item = &'a ertangle_core::Session>,
{
    let mut map: BTreeMap<String, ProjectCost> = BTreeMap::new();
    for s in sessions {
        let project = s.project_root().to_string();
        let entry = map.entry(project.clone()).or_insert_with(|| ProjectCost {
            project,
            sessions: 0,
            usd: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_write_tokens: 0,
            cache_read_tokens: 0,
            max_context_used: 0,
            agents: BTreeMap::new(),
        });
        entry.sessions += 1;
        entry.usd += s.cost.usd;
        entry.input_tokens = entry.input_tokens.saturating_add(s.cost.input_tokens);
        entry.output_tokens = entry.output_tokens.saturating_add(s.cost.output_tokens);
        entry.cache_write_tokens = entry
            .cache_write_tokens
            .saturating_add(s.cost.cache_write_tokens);
        entry.cache_read_tokens = entry
            .cache_read_tokens
            .saturating_add(s.cost.cache_read_tokens);
        if let Some(ctx) = s.context {
            entry.max_context_used = entry.max_context_used.max(ctx.used);
        }
        *entry.agents.entry(s.kind.id().to_string()).or_insert(0) += 1;
    }
    let mut list: Vec<ProjectCost> = map.into_values().collect();
    list.sort_by(|a, b| {
        b.total_tokens()
            .cmp(&a.total_tokens())
            .then_with(|| b.usd.total_cmp(&a.usd))
            .then_with(|| a.project.cmp(&b.project))
    });
    list
}

fn format_cache_write_share(cache_write: u64, input_tokens: u64) -> String {
    if input_tokens == 0 || cache_write == 0 {
        "-".to_string()
    } else {
        format!("{:.1}%", cache_write as f64 * 100.0 / input_tokens as f64)
    }
}

fn format_context_col(ctx: Option<ertangle_core::ContextUsage>) -> String {
    let Some(c) = ctx.filter(|c| c.used > 0) else {
        return String::new();
    };
    let label = match c.window {
        Some(w) if w > 0 => format!(
            "ctx {}/{}",
            ertangle_core::human_tokens(c.used),
            ertangle_core::human_tokens(w)
        ),
        _ => format!("ctx {}", ertangle_core::human_tokens(c.used)),
    };
    if c.used >= 200_000 {
        format!("  \x1b[31m{label}\x1b[0m")
    } else if c.used >= 150_000 {
        format!("  \x1b[33m{label}\x1b[0m")
    } else {
        format!("  {label}")
    }
}

pub(crate) fn cmd_cost(json: bool, by_project: bool) -> Result<()> {
    let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
        bail!("{}", tr!("未取得快照"));
    };
    let total = state.total_cost();
    if by_project {
        let projects = aggregate_by_project(state.sessions.values());
        if json {
            let projects_json: Vec<_> = projects.iter().map(ProjectCost::to_json).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "total": total,
                    "projects": projects_json,
                }))?
            );
            return Ok(());
        }
        for p in &projects {
            let max_ctx = if p.max_context_used > 0 {
                ertangle_core::human_tokens(p.max_context_used)
            } else {
                "-".to_string()
            };
            let agents: Vec<String> = p.agents.iter().map(|(k, v)| format!("{k}:{v}")).collect();
            println!(
                "{}  {}  ${:.4}  ({} in / {} out)  cw={}  ctx_max={}  [{}]",
                p.project,
                tr!("{n} 個 session", n = p.sessions),
                p.usd,
                ertangle_core::human_tokens(p.input_tokens),
                ertangle_core::human_tokens(p.output_tokens),
                format_cache_write_share(p.cache_write_tokens, p.input_tokens),
                max_ctx,
                agents.join(", "),
            );
        }
        println!(
            "total: ${:.4}  ({} input tokens / {} output tokens, cw {})",
            total.usd,
            total.input_tokens,
            total.output_tokens,
            format_cache_write_share(total.cache_write_tokens, total.input_tokens),
        );
        return Ok(());
    }
    if json {
        let per_session: Vec<_> = state
            .sessions_sorted()
            .into_iter()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "label": s.label,
                    "kind": s.kind.id(),
                    "project": s.project_root(),
                    "usd": s.cost.usd,
                    "budget_usd": s.budget_usd,
                    "over_budget": s.over_budget,
                    "limit_hit": s.limit_hit,
                    "token_limit": s.token_usage().map(|(_, limit)| limit),
                    "input_tokens": s.cost.input_tokens,
                    "output_tokens": s.cost.output_tokens,
                    "cache_write_tokens": s.cost.cache_write_tokens,
                    "cache_read_tokens": s.cost.cache_read_tokens,
                    "context_used": s.context.map(|c| c.used),
                    "context_window": s.context.and_then(|c| c.window),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "total": total,
                "sessions": per_session,
            }))?
        );
        return Ok(());
    }
    for s in state.sessions_sorted() {
        let cost_col = match (s.budget_usd, s.format_budget()) {
            (Some(limit), Some(bstr)) => {
                if s.over_budget || s.cost.usd >= limit {
                    format!("\x1b[31m{bstr} {}\x1b[0m", tr!("[超過上限]"))
                } else if limit > 0.0 && s.cost.usd * 100.0 / limit >= 80.0 {
                    format!("\x1b[33m{bstr}\x1b[0m")
                } else {
                    bstr
                }
            }
            _ => format!("${:.4}", s.cost.usd),
        };
        let cost_col = match (s.token_usage(), s.limit_usage()) {
            (Some(_), Some((usage, _))) if s.over_budget => {
                format!("\x1b[31m{usage} {}\x1b[0m", tr!("[超過上限]"))
            }
            (Some(_), Some((usage, pct))) if pct >= 80.0 => format!("\x1b[33m{usage}\x1b[0m"),
            (Some(_), Some((usage, _))) => usage,
            _ => cost_col,
        };
        let cw_col = if s.cost.cache_write_tokens > 0 && s.cost.input_tokens > 0 {
            format!(
                "  cw {}",
                format_cache_write_share(s.cost.cache_write_tokens, s.cost.input_tokens)
            )
        } else {
            String::new()
        };
        let ctx_col = format_context_col(s.context);
        println!(
            "{}  {:<20} {:<10} {}  ({} in / {} out){}{}",
            s.id,
            s.label,
            s.kind.id(),
            cost_col,
            s.cost.input_tokens,
            s.cost.output_tokens,
            cw_col,
            ctx_col,
        );
    }
    println!(
        "total: ${:.4}  ({} input tokens / {} output tokens, cw {})",
        total.usd,
        total.input_tokens,
        total.output_tokens,
        format_cache_write_share(total.cache_write_tokens, total.input_tokens),
    );
    Ok(())
}

/// Optional cross-host audit filter for `ertangle replay` (T155).
#[derive(Default)]
pub(crate) struct XhostFilter {
    enabled: bool,
    host: Option<String>,
    project: Option<String>,
}

impl XhostFilter {
    /// `--host` / `--project` imply `--xhost`.
    pub(crate) fn new(xhost: bool, host: Option<String>, project: Option<String>) -> Self {
        Self {
            enabled: xhost || host.is_some() || project.is_some(),
            host,
            project,
        }
    }

    /// Whether `event` passes: always when disabled, else only matching audit entries.
    fn matches(&self, event: &ertangle_core::Event) -> bool {
        if !self.enabled {
            return true;
        }
        let ertangle_core::Event::XHostAudit { audit } = event else {
            return false;
        };
        self.host.as_deref().is_none_or(|h| audit.host == h)
            && self
                .project
                .as_deref()
                .is_none_or(|p| audit.project == p || audit.project.ends_with(&format!("/{p}")))
    }
}

pub(crate) fn cmd_replay(
    since: u64,
    file: Option<PathBuf>,
    all: bool,
    json: bool,
    filter: XhostFilter,
) -> Result<()> {
    let path = file.unwrap_or_else(ertangle_daemon::log_path);
    let (state, records) = if all {
        ertangle_daemon::replay_log_all(&path)?
    } else {
        let older = ertangle_daemon::rotated_logs(&path);
        if !older.is_empty() {
            eprintln!(
                "{}",
                tr!(
                    "提示：另有 {count} 份較舊的輪替檔，加 --all 可一併讀取",
                    count = older.len()
                )
            );
        }
        ertangle_daemon::replay_log(&path)?
    };
    let filtered: Vec<_> = records
        .into_iter()
        .filter(|r| {
            r.seq > since
                && !matches!(r.event, ertangle_core::Event::Snapshot { .. })
                && filter.matches(&r.event)
        })
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "log_path": path,
                "records_count": filtered.len(),
                "last_seq": state.seq,
                "records": filtered,
            }))?
        );
        return Ok(());
    }
    println!(
        "{}",
        tr!(
            "重播 {path}：共 {count} 筆事件 (最新 seq={seq}，sessions={sessions}，tasks={tasks}，messages={messages})",
            path = format!("{path:?}"),
            count = filtered.len(),
            seq = state.seq,
            sessions = state.sessions.len(),
            tasks = state.tasks.len(),
            messages = state.messages.len()
        )
    );
    for r in filtered.iter().rev().take(30).rev() {
        println!("#{:>5}  ts={}  {:?}", r.seq, r.ts, r.event);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audit_event(host: &str, project: &str) -> ertangle_core::Event {
        ertangle_core::Event::XHostAudit {
            audit: ertangle_core::XHostAudit {
                op: "msg_send".into(),
                host: host.into(),
                project: project.into(),
                target: "peer".into(),
                outcome: "ok".into(),
                reason: None,
                size: Some(3),
                sha256: None,
                id: None,
            },
        }
    }

    #[test]
    fn xhost_filter_selects_audit_events_by_host_and_project() {
        let ev = audit_event("gpu", "/w/api");
        assert!(XhostFilter::default().matches(&ev), "disabled passes all");
        assert!(XhostFilter::new(true, None, None).matches(&ev));
        assert!(!XhostFilter::new(true, None, None)
            .matches(&ertangle_core::Event::LogHealth { ok: true }));
        assert!(XhostFilter::new(false, Some("gpu".into()), None).matches(&ev));
        assert!(!XhostFilter::new(false, Some("nas".into()), None).matches(&ev));
        assert!(XhostFilter::new(false, None, Some("api".into())).matches(&ev));
        assert!(!XhostFilter::new(false, None, Some("web".into())).matches(&ev));
    }
    use ertangle_core::{AgentKind, ContextUsage, Cost, Role, Session, SessionStatus};

    fn make_session(
        id: &str,
        kind: AgentKind,
        cwd: &str,
        repo_root: Option<&str>,
        cost: Cost,
        context: Option<ContextUsage>,
    ) -> Session {
        Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            id: id.into(),
            kind,
            label: id.into(),
            cwd: cwd.into(),
            branch: None,
            role: Role::Worker,
            status: SessionStatus::Idle,
            model: None,
            cost,
            parent: None,
            created_ms: 1000,
            transport: "acp".into(),
            status_note: None,
            repo_root: repo_root.map(String::from),
            context,
            native_id: None,
            permission: Default::default(),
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
        }
    }

    #[test]
    fn aggregate_by_project_groups_worktrees_and_sorts_descending() {
        let s1 = make_session(
            "s1",
            AgentKind::Antigravity,
            "/repo/.ertangle/wt/s1",
            Some("/repo"),
            Cost {
                usd: 0.0,
                input_tokens: 500_000,
                output_tokens: 10_000,
                ..Cost::default()
            },
            Some(ContextUsage {
                used: 180_000,
                window: Some(1_048_576),
            }),
        );
        let s2 = make_session(
            "s2",
            AgentKind::ClaudeCode,
            "/repo",
            Some("/repo"),
            Cost {
                usd: 1.5,
                input_tokens: 200_000,
                output_tokens: 5_000,
                cache_write_tokens: 50_000,
                cache_read_tokens: 140_000,
                pending_tokens: 0,
                ..Default::default()
            },
            Some(ContextUsage {
                used: 90_000,
                window: Some(200_000),
            }),
        );
        let s3 = make_session(
            "s3",
            AgentKind::Codex,
            "/other",
            None,
            Cost {
                usd: 2.0,
                input_tokens: 100_000,
                output_tokens: 2_000,
                ..Cost::default()
            },
            None,
        );

        let grouped = aggregate_by_project([&s1, &s2, &s3]);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].project, "/repo");
        assert_eq!(grouped[0].sessions, 2);
        assert_eq!(grouped[0].input_tokens, 700_000);
        assert_eq!(grouped[0].output_tokens, 15_000);
        assert_eq!(grouped[0].cache_write_tokens, 50_000);
        assert_eq!(grouped[0].cache_read_tokens, 140_000);
        assert!((grouped[0].usd - 1.5).abs() < 1e-9);
        assert_eq!(grouped[0].max_context_used, 180_000);
        assert_eq!(grouped[0].agents.get("antigravity"), Some(&1));
        assert_eq!(grouped[0].agents.get("claude"), Some(&1));
        let json = grouped[0].to_json();
        assert_eq!(json["cache_write_tokens"], 50_000);
        assert_eq!(json["cache_read_tokens"], 140_000);

        assert_eq!(grouped[1].project, "/other");
        assert_eq!(grouped[1].sessions, 1);
        assert_eq!(grouped[1].max_context_used, 0);
    }

    #[test]
    fn format_cache_write_share_formats_percentage_or_dash() {
        assert_eq!(format_cache_write_share(0, 0), "-");
        assert_eq!(format_cache_write_share(0, 1000), "-");
        assert_eq!(format_cache_write_share(100, 0), "-");
        assert_eq!(format_cache_write_share(250, 1000), "25.0%");
    }

    #[test]
    fn format_context_col_highlights_thresholds() {
        assert_eq!(format_context_col(None), "");
        assert_eq!(
            format_context_col(Some(ContextUsage {
                used: 0,
                window: Some(1_000_000)
            })),
            ""
        );
        let normal = format_context_col(Some(ContextUsage {
            used: 50_000,
            window: Some(1_000_000),
        }));
        assert!(normal.contains("ctx 50k/1M"));
        assert!(!normal.contains("\x1b["));

        let warn = format_context_col(Some(ContextUsage {
            used: 160_000,
            window: Some(1_000_000),
        }));
        assert!(warn.contains("\x1b[33m"));

        let crit = format_context_col(Some(ContextUsage {
            used: 220_000,
            window: Some(1_000_000),
        }));
        assert!(crit.contains("\x1b[31m"));
    }
}
