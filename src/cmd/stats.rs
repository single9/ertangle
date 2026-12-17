//! Usage statistics CLI subcommand (`ertangle stats`): aggregates token, cache, and USD
//! metrics from `events.jsonl` by agent, role, or session.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use ertangle_core::{human_tokens, Cost, Event, Record};
use tr::tr;

/// Grouping dimension for `ertangle stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum StatsGroupBy {
    Agent,
    Role,
    Session,
}

impl StatsGroupBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Role => "role",
            Self::Session => "session",
        }
    }
}

#[derive(Debug, Clone)]
struct SessionStats {
    id: String,
    label: String,
    agent: String,
    role: String,
    model: Option<String>,
    cost: Cost,
    last_ts: u64,
}

/// Aggregated usage row for a single group (agent, role, or session).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StatsRow {
    pub group: String,
    pub sessions: usize,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_hit_percent: Option<f64>,
    pub output_tokens: u64,
    pub effective_tokens: u64,
    pub usd: f64,
}

impl StatsRow {
    fn empty(group: String) -> Self {
        Self {
            group,
            sessions: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_hit_percent: None,
            output_tokens: 0,
            effective_tokens: 0,
            usd: 0.0,
        }
    }

    fn add_cost(&mut self, cost: &Cost) {
        self.sessions += 1;
        self.input_tokens = self.input_tokens.saturating_add(cost.input_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(cost.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(cost.cache_write_tokens);
        self.output_tokens = self.output_tokens.saturating_add(cost.output_tokens);
        self.effective_tokens = self
            .effective_tokens
            .saturating_add(cost.effective_tokens());
        self.usd += cost.usd;
    }

    fn finalize(&mut self) {
        self.cache_hit_percent = if self.input_tokens > 0
            && (self.cache_read_tokens > 0 || self.cache_write_tokens > 0)
        {
            Some(self.cache_read_tokens as f64 * 100.0 / self.input_tokens as f64)
        } else {
            None
        };
    }

    fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "group": self.group,
            "sessions": self.sessions,
            "input_tokens": self.input_tokens,
            "cache_read_tokens": self.cache_read_tokens,
            "cache_write_tokens": self.cache_write_tokens,
            "cache_hit_percent": self.cache_hit_percent,
            "output_tokens": self.output_tokens,
            "effective_tokens": self.effective_tokens,
            "usd": self.usd,
        })
    }
}

/// Complete aggregated report produced by `ertangle stats`.
#[derive(Debug, Clone)]
pub(crate) struct StatsReport {
    pub group_by: String,
    pub since: Option<String>,
    pub log_path: PathBuf,
    pub rows: Vec<StatsRow>,
    pub totals: StatsRow,
    pub skipped_lines: usize,
}

impl StatsReport {
    fn to_json(&self) -> serde_json::Value {
        let rows: Vec<serde_json::Value> = self.rows.iter().map(StatsRow::to_json).collect();
        serde_json::json!({
            "group_by": self.group_by,
            "since": self.since,
            "log_path": self.log_path,
            "rows": rows,
            "totals": self.totals.to_json(),
            "skipped_lines": self.skipped_lines,
        })
    }
}

/// Parses a human duration string such as `24h`, `7d`, `30d`, `60m`, `300s`, or `1w` into milliseconds.
pub(crate) fn parse_duration_ms(raw: &str) -> Result<u64> {
    let s = raw.trim();
    if s.len() < 2 {
        bail!(
            "{}",
            tr!("無效的時間區間格式：{raw} (範例：24h、7d、30d)", raw = raw)
        );
    }
    let split_idx = s.len() - 1;
    let (num_str, unit) = s.split_at(split_idx);
    let value: u64 = num_str
        .parse()
        .with_context(|| tr!("無效的時間區間格式：{raw} (範例：24h、7d、30d)", raw = raw))?;
    if value == 0 {
        bail!("{}", tr!("時間區間必須大於 0：{raw}", raw = raw));
    }
    let factor_ms: u64 = match unit {
        "s" | "S" => 1_000,
        "m" | "M" => 60_000,
        "h" | "H" => 3_600_000,
        "d" | "D" => 86_400_000,
        "w" | "W" => 604_800_000,
        _ => bail!(
            "{}",
            tr!("不支援的時間單位 `{unit}` (支援 s/m/h/d/w)", unit = unit)
        ),
    };
    value
        .checked_mul(factor_ms)
        .with_context(|| tr!("時間區間數值過大：{raw}", raw = raw))
}

fn now_ms() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
}

fn apply_record(sessions: &mut HashMap<String, SessionStats>, rec: &Record) {
    match &rec.event {
        Event::Snapshot { state } => {
            for (sid, s) in &state.sessions {
                let last_ts = if s.status.is_live() {
                    rec.ts.max(s.created_ms)
                } else {
                    s.ended_or_created_ms()
                };
                sessions.insert(
                    sid.clone(),
                    SessionStats {
                        id: sid.clone(),
                        label: s.label.clone(),
                        agent: s.kind.id().to_string(),
                        role: s.role.id().to_string(),
                        model: s.model.clone(),
                        cost: s.cost,
                        last_ts,
                    },
                );
            }
        }
        Event::SessionStarted { session } => {
            let last_ts = rec.ts.max(session.created_ms);
            sessions.insert(
                session.id.clone(),
                SessionStats {
                    id: session.id.clone(),
                    label: session.label.clone(),
                    agent: session.kind.id().to_string(),
                    role: session.role.id().to_string(),
                    model: session.model.clone(),
                    cost: session.cost,
                    last_ts,
                },
            );
        }
        Event::SessionModel { session, model } => {
            let entry = sessions
                .entry(session.clone())
                .or_insert_with(|| SessionStats {
                    id: session.clone(),
                    label: session.clone(),
                    agent: "unknown".to_string(),
                    role: "unknown".to_string(),
                    model: None,
                    cost: Cost::default(),
                    last_ts: rec.ts,
                });
            entry.model = Some(model.clone());
            entry.last_ts = entry.last_ts.max(rec.ts);
        }
        Event::Cost { session, cost } => {
            let entry = sessions
                .entry(session.clone())
                .or_insert_with(|| SessionStats {
                    id: session.clone(),
                    label: session.clone(),
                    agent: "unknown".to_string(),
                    role: "unknown".to_string(),
                    model: None,
                    cost: Cost::default(),
                    last_ts: rec.ts,
                });
            entry.cost = *cost;
            entry.last_ts = entry.last_ts.max(rec.ts);
        }
        _ => {}
    }
}

fn read_sessions_from_log(path: &Path) -> Result<(HashMap<String, SessionStats>, usize)> {
    let mut sessions = HashMap::new();
    let mut skipped_lines = 0usize;

    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((sessions, 0)),
        Err(e) => {
            return Err(e).with_context(|| {
                tr!(
                    "無法開啟事件紀錄檔：{path}",
                    path = path.display().to_string()
                )
            })
        }
    };

    let reader = BufReader::new(file);
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => {
                skipped_lines += 1;
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Record>(trimmed) {
            Ok(rec) => apply_record(&mut sessions, &rec),
            Err(_) => skipped_lines += 1,
        }
    }

    Ok((sessions, skipped_lines))
}

fn group_key(s: &SessionStats, by: StatsGroupBy) -> String {
    match by {
        StatsGroupBy::Agent => s.agent.clone(),
        StatsGroupBy::Role => s.role.clone(),
        StatsGroupBy::Session => {
            if s.label == s.id || s.label.is_empty() {
                s.id.clone()
            } else {
                format!("{} ({})", s.id, s.label)
            }
        }
    }
}

/// Builds a [`StatsReport`] from an `events.jsonl` file using an explicit `now_ms` reference.
pub(crate) fn build_stats_report(
    log_path: &Path,
    since: Option<&str>,
    by: StatsGroupBy,
    limit: Option<usize>,
    now_ms_ref: u64,
) -> Result<StatsReport> {
    let cutoff_ms = match since {
        Some(raw) => Some(now_ms_ref.saturating_sub(parse_duration_ms(raw)?)),
        None => None,
    };

    let (sessions, skipped_lines) = read_sessions_from_log(log_path)?;
    let mut grouped: BTreeMap<String, StatsRow> = BTreeMap::new();
    let mut totals = StatsRow::empty("Total".to_string());

    for s in sessions.values() {
        if let Some(cutoff) = cutoff_ms {
            if s.last_ts < cutoff {
                continue;
            }
        }
        let key = group_key(s, by);
        let row = grouped
            .entry(key.clone())
            .or_insert_with(|| StatsRow::empty(key));
        row.add_cost(&s.cost);
        totals.add_cost(&s.cost);
    }

    totals.finalize();
    let mut rows: Vec<StatsRow> = grouped
        .into_values()
        .map(|mut r| {
            r.finalize();
            r
        })
        .collect();

    rows.sort_by(|a, b| {
        b.total_tokens()
            .cmp(&a.total_tokens())
            .then_with(|| b.usd.total_cmp(&a.usd))
            .then_with(|| a.group.cmp(&b.group))
    });

    let effective_limit = match by {
        StatsGroupBy::Session => Some(limit.unwrap_or(20)),
        StatsGroupBy::Agent | StatsGroupBy::Role => limit,
    };
    if let Some(max_rows) = effective_limit {
        rows.truncate(max_rows);
    }

    Ok(StatsReport {
        group_by: by.as_str().to_string(),
        since: since.map(ToOwned::to_owned),
        log_path: log_path.to_path_buf(),
        rows,
        totals,
        skipped_lines,
    })
}

fn format_cache_pct(pct: Option<f64>) -> String {
    match pct {
        Some(p) => format!("{p:.1}%"),
        None => "-".to_string(),
    }
}

fn print_stats_table(report: &StatsReport) {
    if report.rows.is_empty() {
        println!("{}", tr!("找不到符合條件的使用量紀錄"));
        return;
    }

    let group_width = report
        .rows
        .iter()
        .map(|r| r.group.len())
        .chain(std::iter::once("Group".len()))
        .chain(std::iter::once(report.totals.group.len()))
        .max()
        .unwrap_or(10)
        .min(40);

    println!(
        "{:<width$}  {:>8}  {:>8}  {:>8}  {:>8}  {:>6}  {:>8}  {:>10}",
        "Group",
        "Sessions",
        "Input",
        "CacheR",
        "CacheW",
        "CR%",
        "Output",
        "USD",
        width = group_width
    );
    println!("{}", "-".repeat(group_width + 68));

    for row in &report.rows {
        println!(
            "{:<width$}  {:>8}  {:>8}  {:>8}  {:>8}  {:>6}  {:>8}  {:>10}",
            row.group,
            row.sessions,
            human_tokens(row.input_tokens),
            human_tokens(row.cache_read_tokens),
            human_tokens(row.cache_write_tokens),
            format_cache_pct(row.cache_hit_percent),
            human_tokens(row.output_tokens),
            format!("${:.4}", row.usd),
            width = group_width
        );
    }

    if report.rows.len() > 1 {
        println!("{}", "-".repeat(group_width + 68));
        println!(
            "{:<width$}  {:>8}  {:>8}  {:>8}  {:>8}  {:>6}  {:>8}  {:>10}",
            report.totals.group,
            report.totals.sessions,
            human_tokens(report.totals.input_tokens),
            human_tokens(report.totals.cache_read_tokens),
            human_tokens(report.totals.cache_write_tokens),
            format_cache_pct(report.totals.cache_hit_percent),
            human_tokens(report.totals.output_tokens),
            format!("${:.4}", report.totals.usd),
            width = group_width
        );
    }
}

pub(crate) fn cmd_stats(
    since: Option<String>,
    by: StatsGroupBy,
    limit: Option<usize>,
    json: bool,
    log: Option<PathBuf>,
) -> Result<()> {
    let path = log.unwrap_or_else(|| ertangle_daemon::state_dir().join("events.jsonl"));
    let report = build_stats_report(&path, since.as_deref(), by, limit, now_ms())?;

    if json {
        println!("{}", serde_json::to_string_pretty(&report.to_json())?);
    } else {
        print_stats_table(&report);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ertangle_core::{AgentKind, Role, Session, SessionStatus};

    fn make_session(
        id: &str,
        label: &str,
        kind: AgentKind,
        role: Role,
        created_ms: u64,
    ) -> Session {
        Session {
            remote_parent: None,
            id: id.into(),
            kind,
            label: label.into(),
            cwd: "/tmp/proj".into(),
            branch: None,
            role,
            status: SessionStatus::Exited,
            model: None,
            cost: Cost::default(),
            parent: None,
            created_ms,
            transport: "acp".into(),
            status_note: None,
            repo_root: None,
            context: None,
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
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: Some(created_ms + 1_000),
            last_turn_ms: None,
            channels: Default::default(),
        }
    }

    fn write_fixture(name: &str, lines: &[String]) -> PathBuf {
        let dir = ertangle_test_support::temp_dir(name);
        let path = dir.join("events.jsonl");
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        path
    }

    fn rec_line(seq: u64, ts: u64, event: Event) -> String {
        serde_json::to_string(&Record { seq, ts, event }).unwrap()
    }

    #[test]
    fn parse_duration_ms_handles_units_and_rejects_invalid() {
        assert_eq!(parse_duration_ms("30s").unwrap(), 30_000);
        assert_eq!(parse_duration_ms("5m").unwrap(), 300_000);
        assert_eq!(parse_duration_ms("24h").unwrap(), 86_400_000);
        assert_eq!(parse_duration_ms("7d").unwrap(), 604_800_000);
        assert_eq!(parse_duration_ms("1w").unwrap(), 604_800_000);
        assert!(parse_duration_ms("").is_err());
        assert!(parse_duration_ms("0h").is_err());
        assert!(parse_duration_ms("10x").is_err());
        assert!(parse_duration_ms("abch").is_err());
    }

    #[test]
    fn stats_aggregates_by_agent_role_session_since_and_skips_malformed() {
        let now = 1_000_000_000u64;
        let recent = now - 3_600_000; // 1h ago
        let old = now - 10 * 86_400_000; // 10d ago

        let s1 = make_session(
            "ses_1",
            "coord",
            AgentKind::ClaudeCode,
            Role::Coordinator,
            recent,
        );
        let s2 = make_session("ses_2", "w1", AgentKind::Antigravity, Role::Worker, recent);
        let s3 = make_session("ses_3", "w2", AgentKind::ClaudeCode, Role::Worker, old);

        let lines = vec![
            rec_line(1, recent, Event::SessionStarted { session: s1 }),
            "{not valid json!!!".to_string(),
            rec_line(
                2,
                recent + 500,
                Event::Cost {
                    session: "ses_1".into(),
                    cost: Cost {
                        usd: 1.25,
                        input_tokens: 100_000,
                        output_tokens: 10_000,
                        cache_read_tokens: 80_000,
                        cache_write_tokens: 10_000,
                    },
                },
            ),
            rec_line(3, recent, Event::SessionStarted { session: s2 }),
            rec_line(
                4,
                recent + 100,
                Event::SessionModel {
                    session: "ses_2".into(),
                    model: "gemini-4-hydrogen".into(),
                },
            ),
            rec_line(
                5,
                recent + 600,
                Event::Cost {
                    session: "ses_2".into(),
                    cost: Cost {
                        usd: 0.0,
                        input_tokens: 20_000_000,
                        output_tokens: 500_000,
                        cache_read_tokens: 19_000_000,
                        cache_write_tokens: 0,
                    },
                },
            ),
            rec_line(6, old, Event::SessionStarted { session: s3 }),
            rec_line(
                7,
                old + 500,
                Event::Cost {
                    session: "ses_3".into(),
                    cost: Cost {
                        usd: 2.0,
                        input_tokens: 50_000,
                        output_tokens: 5_000,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    },
                },
            ),
        ];

        let path = write_fixture("ertangle-stats-fixture", &lines);

        // --by agent (all entries): 2 claude, 1 antigravity, 1 malformed line skipped.
        let by_agent = build_stats_report(&path, None, StatsGroupBy::Agent, None, now).unwrap();
        assert_eq!(by_agent.skipped_lines, 1);
        assert_eq!(by_agent.rows.len(), 2);
        assert_eq!(by_agent.rows[0].group, "antigravity");
        assert_eq!(by_agent.rows[0].sessions, 1);
        assert_eq!(by_agent.rows[0].cache_hit_percent, Some(95.0));
        assert_eq!(by_agent.rows[1].group, "claude");
        assert_eq!(by_agent.rows[1].sessions, 2);
        assert_eq!(by_agent.rows[1].input_tokens, 150_000);
        assert!((by_agent.rows[1].usd - 3.25).abs() < 1e-9);

        // --by role --since 24h: excludes s3 (10d ago).
        let by_role =
            build_stats_report(&path, Some("24h"), StatsGroupBy::Role, None, now).unwrap();
        assert_eq!(by_role.rows.len(), 2);
        assert_eq!(by_role.totals.sessions, 2);
        let coord = by_role
            .rows
            .iter()
            .find(|r| r.group == "coordinator")
            .unwrap();
        assert_eq!(coord.sessions, 1);
        assert_eq!(coord.cache_hit_percent, Some(80.0));

        // --by session --limit 1: top 1 session by total tokens (ses_2).
        let by_session =
            build_stats_report(&path, None, StatsGroupBy::Session, Some(1), now).unwrap();
        assert_eq!(by_session.rows.len(), 1);
        assert_eq!(by_session.rows[0].group, "ses_2 (w1)");

        // JSON serialization works and includes expected fields.
        let json_str = serde_json::to_string(&by_agent.to_json()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["group_by"], "agent");
        assert_eq!(parsed["skipped_lines"], 1);
        assert_eq!(parsed["rows"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn stats_missing_file_returns_empty_report() {
        let missing = PathBuf::from("/tmp/ertangle-does-not-exist-stats.jsonl");
        let report = build_stats_report(&missing, None, StatsGroupBy::Agent, None, 1_000).unwrap();
        assert!(report.rows.is_empty());
        assert_eq!(report.totals.sessions, 0);
        assert_eq!(report.skipped_lines, 0);
    }
}
