//! Usage statistics CLI subcommand (`ertangle stats`): aggregates token, cache, and USD
//! metrics from `events.jsonl` by agent, role, model, or session.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use ertangle_core::{
    human_tokens, now_millis, Cost, Event, Record, Session, SessionStatus, CACHE_COLD_TTL_MS,
};
use tr::tr;

/// A USD total that is lower by less than this differs by rounding; its counter did not restart.
const USD_EPSILON: f64 = 1e-6;

/// Grouping dimension for `ertangle stats`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum StatsGroupBy {
    Agent,
    Role,
    Model,
    Session,
}

impl StatsGroupBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Role => "role",
            Self::Model => "model",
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
    created_ms: u64,
    last_ts: u64,
    prev_cost: Cost,
    seg_start_in_range: Cost,
    seg_last_in_range: Option<Cost>,
    range_cost: Cost,
    idle_cache_write_tokens: u64,
    has_pre_range_baseline: bool,
    active_in_range: bool,
    partial: bool,
    last_turn_or_cost_ts: Option<u64>,
    /// Whether the running turn started after an idle gap; `None` when no turn is known to run.
    turn_is_cold: Option<bool>,
}

/// Aggregated usage row for a single group (agent, role, or session).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StatsRow {
    pub group: String,
    pub sessions: usize,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub idle_cache_write_tokens: u64,
    cache_reported_input_tokens: u64,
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
            idle_cache_write_tokens: 0,
            cache_reported_input_tokens: 0,
            cache_hit_percent: None,
            output_tokens: 0,
            effective_tokens: 0,
            usd: 0.0,
        }
    }

    fn add_cost(&mut self, cost: &Cost, idle_cache_write_tokens: u64) {
        self.sessions += 1;
        self.input_tokens = self.input_tokens.saturating_add(cost.input_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(cost.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(cost.cache_write_tokens);
        self.idle_cache_write_tokens = self
            .idle_cache_write_tokens
            .saturating_add(idle_cache_write_tokens);
        if cost.has_cache_metrics() {
            self.cache_reported_input_tokens = self
                .cache_reported_input_tokens
                .saturating_add(cost.input_tokens);
        }
        self.output_tokens = self.output_tokens.saturating_add(cost.output_tokens);
        self.effective_tokens = self
            .effective_tokens
            .saturating_add(cost.effective_tokens());
        self.usd += cost.usd;
    }

    fn finalize(&mut self) {
        self.cache_hit_percent = if self.cache_reported_input_tokens > 0
            && (self.cache_read_tokens > 0 || self.cache_write_tokens > 0)
        {
            Some(
                (self.cache_read_tokens as f64 * 100.0 / self.cache_reported_input_tokens as f64)
                    .min(100.0),
            )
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
            "idle_cache_write_tokens": self.idle_cache_write_tokens,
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
    pub partial: bool,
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
            "partial": self.partial,
        })
    }
}

/// Parses a human duration string such as `24h`, `7d`, `30d`, `60m`, `300s`, or `1w` into milliseconds.
pub(crate) fn parse_duration_ms(raw: &str) -> Result<u64> {
    let s = raw.trim();
    let Some((split_idx, _)) = s.char_indices().next_back() else {
        bail!(
            "{}",
            tr!("無效的時間區間格式：{raw} (範例：24h、7d、30d)", raw = raw)
        );
    };
    if split_idx == 0 {
        bail!(
            "{}",
            tr!("無效的時間區間格式：{raw} (範例：24h、7d、30d)", raw = raw)
        );
    }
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

impl SessionStats {
    fn placeholder(id: &str, last_ts: u64) -> Self {
        Self {
            id: id.to_string(),
            label: id.to_string(),
            agent: "unknown".to_string(),
            role: "unknown".to_string(),
            model: None,
            created_ms: 0,
            last_ts,
            prev_cost: Cost::default(),
            seg_start_in_range: Cost::default(),
            seg_last_in_range: None,
            range_cost: Cost::default(),
            idle_cache_write_tokens: 0,
            has_pre_range_baseline: false,
            active_in_range: false,
            partial: false,
            last_turn_or_cost_ts: None,
            turn_is_cold: None,
        }
    }

    fn update_metadata(&mut self, s: &Session, last_ts: u64) {
        self.label = s.label.clone();
        self.agent = s.kind.id().to_string();
        self.role = s.role.id().to_string();
        if s.model.is_some() {
            self.model = s.model.clone();
        }
        self.created_ms = s.created_ms;
        self.last_ts = self.last_ts.max(last_ts);
    }

    fn has_prior_usage(&self) -> bool {
        self.prev_cost.input_tokens > 0
            || self.prev_cost.cache_read_tokens > 0
            || self.prev_cost.cache_write_tokens > 0
    }

    fn is_after_idle_gap(&self, ts: u64) -> bool {
        self.has_prior_usage()
            && self
                .last_turn_or_cost_ts
                .is_some_and(|prev| ts.saturating_sub(prev) >= CACHE_COLD_TTL_MS)
    }

    /// A turn reports its start several times (prompt, delivery, busy status): the first one counts.
    fn note_turn_start(&mut self, ts: u64) {
        if self.turn_is_cold.is_none() {
            self.turn_is_cold = Some(self.is_after_idle_gap(ts));
        }
    }

    /// Moves the idle clock only when a turn was running: a session also becomes idle when it is
    /// resumed.
    fn note_turn_end(&mut self, ts: u64) {
        if self.turn_is_cold.take().is_some() {
            self.last_turn_or_cost_ts = Some(self.last_turn_or_cost_ts.map_or(ts, |t| t.max(ts)));
        }
    }

    /// Takes over a session whose earlier events are not in the log.
    fn start_from(&mut self, s: &Session, ts: u64, cutoff_ms: Option<u64>) {
        let cost = s.cost;
        self.prev_cost = cost;
        self.last_turn_or_cost_ts = Some(ts);
        if cutoff_ms.is_some_and(|c| ts < c) {
            self.has_pre_range_baseline = true;
            self.seg_start_in_range = cost;
        } else if cost == Cost::default() {
            // Whatever follows belongs to the range. An old session with a turn in the range was
            // cleared, and what it used before that is not in the log.
            self.has_pre_range_baseline = true;
            self.partial =
                cutoff_ms.is_some_and(|c| self.created_ms < c && s.last_turn_ms >= Some(c));
            self.active_in_range = self.partial;
        } else {
            self.active_in_range = true;
            self.seg_last_in_range = Some(cost);
            self.partial = cutoff_ms.is_some_and(|c| self.created_ms < c);
        }
    }

    fn flush_segment(&mut self) {
        if let Some(last) = self.seg_last_in_range.take() {
            let seg_delta = Cost {
                usd: (last.usd - self.seg_start_in_range.usd).max(0.0),
                input_tokens: last
                    .input_tokens
                    .saturating_sub(self.seg_start_in_range.input_tokens),
                output_tokens: last
                    .output_tokens
                    .saturating_sub(self.seg_start_in_range.output_tokens),
                cache_write_tokens: last
                    .cache_write_tokens
                    .saturating_sub(self.seg_start_in_range.cache_write_tokens),
                cache_read_tokens: last
                    .cache_read_tokens
                    .saturating_sub(self.seg_start_in_range.cache_read_tokens),
                ..Cost::default()
            };
            self.range_cost.accumulate(seg_delta);
        }
        self.seg_start_in_range = Cost::default();
    }

    fn reset_segment(&mut self, ts: u64, cutoff_ms: Option<u64>) {
        if cutoff_ms.is_none_or(|c| ts >= c) {
            self.flush_segment();
        } else {
            self.seg_start_in_range = Cost::default();
            self.seg_last_in_range = None;
            self.has_pre_range_baseline = true;
        }
        self.prev_cost = Cost::default();
        self.turn_is_cold = None;
    }

    fn add_cost_delta(&mut self, new_cost: Cost, ts: u64, cutoff_ms: Option<u64>) {
        let prev_total = self
            .prev_cost
            .input_tokens
            .saturating_add(self.prev_cost.output_tokens);
        let new_total = new_cost.input_tokens.saturating_add(new_cost.output_tokens);
        // The agent's own figures may replace a larger context estimate, which lowers the total.
        // `corrected_tokens` holds what was taken back, so only a restarted counter drops both.
        let tokens_reset = new_total < prev_total
            && new_total.saturating_add(new_cost.corrected_tokens)
                < prev_total.saturating_add(self.prev_cost.corrected_tokens);
        let usd_reset = new_cost.usd + USD_EPSILON < self.prev_cost.usd;
        let reset = tokens_reset || usd_reset;
        // Older logs hold token counters that restarted while the USD total went on.
        let segment_start = Cost {
            usd: if usd_reset { 0.0 } else { self.prev_cost.usd },
            ..Cost::default()
        };

        let cw_delta = if reset {
            new_cost.cache_write_tokens
        } else {
            new_cost
                .cache_write_tokens
                .saturating_sub(self.prev_cost.cache_write_tokens)
        };

        // Cost may arrive only at the end of a long turn, so the gap before the turn decides. The
        // gap before the report is the fallback for logs without the start of the turn.
        let cold_gap = self
            .turn_is_cold
            .unwrap_or_else(|| self.is_after_idle_gap(ts));

        self.prev_cost = new_cost;
        self.last_turn_or_cost_ts = Some(self.last_turn_or_cost_ts.map_or(ts, |t| t.max(ts)));

        if cutoff_ms.is_none_or(|c| ts >= c) {
            if let Some(c) = cutoff_ms {
                if !self.has_pre_range_baseline && self.created_ms < c {
                    self.partial = true;
                }
            }
            self.active_in_range = true;
            if reset {
                self.flush_segment();
                self.seg_start_in_range = segment_start;
            }
            self.seg_last_in_range = Some(new_cost);
            if cold_gap && cw_delta > 0 {
                self.idle_cache_write_tokens =
                    self.idle_cache_write_tokens.saturating_add(cw_delta);
            }
        } else {
            self.has_pre_range_baseline = true;
            if reset {
                self.seg_last_in_range = None;
            }
            self.seg_start_in_range = new_cost;
        }
    }

    fn finish_range_cost(&mut self) -> Cost {
        self.flush_segment();
        self.range_cost
    }
}

fn entry_or_placeholder<'a>(
    sessions: &'a mut HashMap<String, SessionStats>,
    session: &str,
    ts: u64,
) -> &'a mut SessionStats {
    let entry = sessions
        .entry(session.to_string())
        .or_insert_with(|| SessionStats::placeholder(session, ts));
    entry.last_ts = entry.last_ts.max(ts);
    entry
}

fn snapshot_session_ts(s: &Session) -> u64 {
    if s.status.is_live() {
        s.last_turn_ms.unwrap_or(s.created_ms)
    } else {
        s.ended_or_created_ms()
    }
}

/// Merges the full state of a session. The log may already know it (rotation snapshot, resumed
/// archived session), in which case its cost continues from there instead of counting again.
fn observe_session(
    sessions: &mut HashMap<String, SessionStats>,
    s: &Session,
    ts: u64,
    cutoff_ms: Option<u64>,
) {
    if let Some(existing) = sessions.get_mut(&s.id) {
        existing.update_metadata(s, ts);
        if s.cost != existing.prev_cost {
            existing.add_cost_delta(s.cost, ts, cutoff_ms);
        }
        return;
    }
    let mut entry = SessionStats::placeholder(&s.id, ts);
    entry.update_metadata(s, ts);
    entry.start_from(s, ts, cutoff_ms);
    sessions.insert(s.id.clone(), entry);
}

fn apply_record(
    sessions: &mut HashMap<String, SessionStats>,
    rec: &Record,
    cutoff_ms: Option<u64>,
) {
    match &rec.event {
        Event::Snapshot { state } => {
            for s in state
                .archived_sessions
                .values()
                .chain(state.sessions.values())
            {
                observe_session(sessions, s, snapshot_session_ts(s), cutoff_ms);
            }
        }
        Event::SessionStarted { session } => {
            let ts = rec.ts.max(session.created_ms);
            observe_session(sessions, session, ts, cutoff_ms);
            // Also emitted when an archived session is resumed: its old turn is over.
            if let Some(entry) = sessions.get_mut(&session.id) {
                entry.turn_is_cold = None;
            }
        }
        Event::SessionModel { session, model } => {
            entry_or_placeholder(sessions, session, rec.ts).model = Some(model.clone());
        }
        Event::SessionLabel { session, label } => {
            entry_or_placeholder(sessions, session, rec.ts).label = label.clone();
        }
        Event::SessionCleared { session } => {
            entry_or_placeholder(sessions, session, rec.ts).reset_segment(rec.ts, cutoff_ms);
        }
        Event::SessionStatus { session, status } => {
            let entry = entry_or_placeholder(sessions, session, rec.ts);
            if *status == SessionStatus::Busy {
                entry.note_turn_start(rec.ts);
            } else if *status == SessionStatus::Idle {
                entry.note_turn_end(rec.ts);
            } else if *status != SessionStatus::WaitingApproval {
                // Sleeping, or failed: possibly noticed long after the turn stopped.
                entry.turn_is_cold = None;
            }
        }
        Event::SessionExited { session, .. } => {
            entry_or_placeholder(sessions, session, rec.ts).turn_is_cold = None;
        }
        Event::UserPrompt { session, .. } | Event::PromptDelivered { session, .. } => {
            entry_or_placeholder(sessions, session, rec.ts).note_turn_start(rec.ts);
        }
        Event::Cost { session, cost } => {
            entry_or_placeholder(sessions, session, rec.ts)
                .add_cost_delta(*cost, rec.ts, cutoff_ms);
        }
        _ => {}
    }
}

fn read_log_file(
    path: &Path,
    sessions: &mut HashMap<String, SessionStats>,
    skipped_lines: &mut usize,
    cutoff_ms: Option<u64>,
) -> Result<()> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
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
                *skipped_lines += 1;
                continue;
            }
        };
        let trimmed = ertangle_daemon::log_record_text(&line);
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Record>(trimmed) {
            Ok(rec) => apply_record(sessions, &rec, cutoff_ms),
            Err(_) => *skipped_lines += 1,
        }
    }
    Ok(())
}

fn read_sessions_from_log(
    path: &Path,
    cutoff_ms: Option<u64>,
) -> Result<(HashMap<String, SessionStats>, usize)> {
    let mut sessions = HashMap::new();
    let mut skipped_lines = 0usize;

    for rotated in ertangle_daemon::rotated_logs(path) {
        read_log_file(&rotated, &mut sessions, &mut skipped_lines, cutoff_ms)?;
    }
    read_log_file(path, &mut sessions, &mut skipped_lines, cutoff_ms)?;

    Ok((sessions, skipped_lines))
}

fn group_key(s: &SessionStats, by: StatsGroupBy) -> String {
    match by {
        StatsGroupBy::Agent => s.agent.clone(),
        StatsGroupBy::Role => s.role.clone(),
        StatsGroupBy::Model => s
            .model
            .as_deref()
            .filter(|m| !m.is_empty())
            .unwrap_or("unknown")
            .to_string(),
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

    let (mut sessions, skipped_lines) = read_sessions_from_log(log_path, cutoff_ms)?;
    let mut grouped: BTreeMap<String, StatsRow> = BTreeMap::new();
    let mut totals = StatsRow::empty("Total".to_string());
    let mut partial = false;

    for s in sessions.values_mut() {
        if cutoff_ms.is_some() && !s.active_in_range {
            continue;
        }
        if s.partial {
            partial = true;
        }
        let range_cost = s.finish_range_cost();
        let key = group_key(s, by);
        let row = grouped
            .entry(key.clone())
            .or_insert_with(|| StatsRow::empty(key));
        row.add_cost(&range_cost, s.idle_cache_write_tokens);
        totals.add_cost(&range_cost, s.idle_cache_write_tokens);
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
        StatsGroupBy::Agent | StatsGroupBy::Role | StatsGroupBy::Model => limit,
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
        partial,
    })
}

fn format_cache_pct(pct: Option<f64>) -> String {
    match pct {
        Some(p) => format!("{p:.1}%"),
        None => "-".to_string(),
    }
}

fn print_stats_row(row: &StatsRow, group_width: usize) {
    println!(
        "{:<width$}  {:>8}  {:>8}  {:>8}  {:>8}  {:>8}  {:>6}  {:>8}  {:>10}",
        row.group,
        row.sessions,
        human_tokens(row.input_tokens),
        human_tokens(row.cache_read_tokens),
        human_tokens(row.cache_write_tokens),
        human_tokens(row.idle_cache_write_tokens),
        format_cache_pct(row.cache_hit_percent),
        human_tokens(row.output_tokens),
        format!("${:.4}", row.usd),
        width = group_width
    );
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
        "{:<width$}  {:>8}  {:>8}  {:>8}  {:>8}  {:>8}  {:>6}  {:>8}  {:>10}",
        "Group",
        "Sessions",
        "Input",
        "CacheR",
        "CacheW",
        "IdleCW",
        "CR%",
        "Output",
        "USD",
        width = group_width
    );
    println!("{}", "-".repeat(group_width + 78));

    for row in &report.rows {
        print_stats_row(row, group_width);
    }

    if report.rows.len() > 1 {
        println!("{}", "-".repeat(group_width + 78));
        print_stats_row(&report.totals, group_width);
    }

    if report.partial {
        println!(
            "{}",
            tr!(
                "注意：部分總計為不完整數值，因紀錄輪替後缺少部分 session 在時間範圍前的起始基準。"
            )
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
    let report = build_stats_report(&path, since.as_deref(), by, limit, now_millis())?;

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
            title: None,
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
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: Some(created_ms + 1_000),
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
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
        assert!(parse_duration_ms("2小時").is_err());
        assert!(parse_duration_ms(&format!("{}w", u64::MAX)).is_err());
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
                        pending_tokens: 0,
                        ..Default::default()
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
                        pending_tokens: 0,
                        ..Default::default()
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
                        pending_tokens: 0,
                        ..Default::default()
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
        // Non-reporting session s3 (50k input, no cache metrics) must not dilute claude or totals CR%.
        assert_eq!(by_agent.rows[1].cache_hit_percent, Some(80.0));
        assert!((by_agent.rows[1].usd - 3.25).abs() < 1e-9);
        let expected_total_cr = 19_080_000.0 * 100.0 / 20_100_000.0;
        assert!(by_agent
            .totals
            .cache_hit_percent
            .is_some_and(|p| (p - expected_total_cr).abs() < 1e-9));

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

        // --by model: groups by SessionStats.model, falling back to "unknown" when unset.
        let by_model = build_stats_report(&path, None, StatsGroupBy::Model, None, now).unwrap();
        assert_eq!(by_model.rows.len(), 2);
        assert_eq!(by_model.rows[0].group, "gemini-4-hydrogen");
        assert_eq!(by_model.rows[0].sessions, 1);
        assert_eq!(by_model.rows[1].group, "unknown");
        assert_eq!(by_model.rows[1].sessions, 2);

        // JSON serialization works and includes expected fields.
        let json_str = serde_json::to_string(&by_agent.to_json()).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["group_by"], "agent");
        assert_eq!(parsed["skipped_lines"], 1);
        assert_eq!(parsed["rows"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn stats_snapshot_excludes_old_idle_session_with_since() {
        let now = 1_000_000_000u64;
        let old = now - 10 * 86_400_000;
        let recent = now - 60_000;

        let mut old_idle = make_session(
            "ses_old_idle",
            "old-idle",
            AgentKind::ClaudeCode,
            Role::Coordinator,
            old,
        );
        old_idle.status = SessionStatus::Idle;
        old_idle.ended_ms = None;
        old_idle.last_turn_ms = Some(old + 1_000);
        old_idle.cost.input_tokens = 1_000;

        let mut fresh_idle = make_session(
            "ses_fresh",
            "fresh",
            AgentKind::ClaudeCode,
            Role::Worker,
            recent,
        );
        fresh_idle.status = SessionStatus::Idle;
        fresh_idle.ended_ms = None;
        fresh_idle.last_turn_ms = Some(recent + 500);
        fresh_idle.cost.input_tokens = 2_000;

        let mut state = ertangle_core::State::default();
        state.sessions.insert(old_idle.id.clone(), old_idle);
        state.sessions.insert(fresh_idle.id.clone(), fresh_idle);

        let lines = vec![rec_line(
            1,
            now,
            Event::Snapshot {
                state: Box::new(state),
            },
        )];
        let path = write_fixture("ertangle-stats-snapshot-since", &lines);

        let report =
            build_stats_report(&path, Some("24h"), StatsGroupBy::Session, None, now).unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].group, "ses_fresh (fresh)");
        assert_eq!(report.totals.sessions, 1);
    }

    #[test]
    fn stats_missing_file_returns_empty_report() {
        let missing = PathBuf::from("/tmp/ertangle-does-not-exist-stats.jsonl");
        let report = build_stats_report(&missing, None, StatsGroupBy::Agent, None, 1_000).unwrap();
        assert!(report.rows.is_empty());
        assert_eq!(report.totals.sessions, 0);
        assert_eq!(report.skipped_lines, 0);
        assert!(!report.partial);
    }

    #[test]
    fn stats_since_7d_subtracts_pre_range_cost_reproducing_41_8m_vs_82_6m() {
        let day = 86_400_000u64;
        let now = 20 * day;
        let t_start = now - 10 * day;
        let t_before_cutoff = now - 8 * day;
        let t_in_range = now - 2 * day;

        let s = make_session(
            "ses_long",
            "long-worker",
            AgentKind::Antigravity,
            Role::Worker,
            t_start,
        );

        let lines = vec![
            rec_line(1, t_start, Event::SessionStarted { session: s }),
            rec_line(
                2,
                t_before_cutoff,
                Event::Cost {
                    session: "ses_long".into(),
                    cost: Cost {
                        usd: 4.0,
                        input_tokens: 40_800_000,
                        output_tokens: 400_000,
                        cache_read_tokens: 35_000_000,
                        cache_write_tokens: 1_000_000,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            rec_line(
                3,
                t_in_range,
                Event::Cost {
                    session: "ses_long".into(),
                    cost: Cost {
                        usd: 9.0,
                        input_tokens: 82_600_000,
                        output_tokens: 900_000,
                        cache_read_tokens: 75_000_000,
                        cache_write_tokens: 2_500_000,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
        ];

        let path = write_fixture("ertangle-stats-since-7d", &lines);
        let report =
            build_stats_report(&path, Some("7d"), StatsGroupBy::Session, None, now).unwrap();
        assert!(!report.partial);
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].input_tokens, 41_800_000);
        assert_eq!(report.rows[0].output_tokens, 500_000);
        assert_eq!(report.rows[0].cache_read_tokens, 40_000_000);
        assert_eq!(report.rows[0].cache_write_tokens, 1_500_000);
        assert!((report.rows[0].usd - 5.0).abs() < 1e-9);
    }

    #[test]
    fn stats_handles_counter_resets_and_session_cleared() {
        let hour = 3_600_000u64;
        let now = 100 * hour;
        let t0 = now - 30 * hour;

        let s = make_session(
            "ses_reset",
            "acp-reset",
            AgentKind::Antigravity,
            Role::Worker,
            t0,
        );

        let lines = vec![
            rec_line(1, t0, Event::SessionStarted { session: s }),
            // Before 24h cutoff: 8.4M input
            rec_line(
                2,
                now - 26 * hour,
                Event::Cost {
                    session: "ses_reset".into(),
                    cost: Cost {
                        usd: 5.0,
                        input_tokens: 8_400_000,
                        output_tokens: 100_000,
                        cache_read_tokens: 7_000_000,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Inside 24h window: pre-T223 ACP process restart dropped counter to 166k
            rec_line(
                3,
                now - 12 * hour,
                Event::Cost {
                    session: "ses_reset".into(),
                    cost: Cost {
                        usd: 0.1,
                        input_tokens: 166_000,
                        output_tokens: 2_000,
                        cache_read_tokens: 100_000,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Cumulative growth in new segment: 166k -> 500k (+334k)
            rec_line(
                4,
                now - 6 * hour,
                Event::Cost {
                    session: "ses_reset".into(),
                    cost: Cost {
                        usd: 0.5,
                        input_tokens: 500_000,
                        output_tokens: 10_000,
                        cache_read_tokens: 400_000,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Explicit context clear resets counter
            rec_line(
                5,
                now - 3 * hour,
                Event::SessionCleared {
                    session: "ses_reset".into(),
                },
            ),
            // New segment after clear: +200k
            rec_line(
                6,
                now - hour,
                Event::Cost {
                    session: "ses_reset".into(),
                    cost: Cost {
                        usd: 0.2,
                        input_tokens: 200_000,
                        output_tokens: 5_000,
                        cache_read_tokens: 150_000,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
        ];

        let path = write_fixture("ertangle-stats-resets", &lines);

        // Lifetime: 8.4M + 500k + 200k = 9.1M; USD: 5.0 + 0.5 + 0.2 = 5.7
        let all = build_stats_report(&path, None, StatsGroupBy::Session, None, now).unwrap();
        assert_eq!(all.rows[0].input_tokens, 9_100_000);
        assert_eq!(all.rows[0].output_tokens, 115_000);
        assert!((all.rows[0].usd - 5.7).abs() < 1e-9);

        // Since 24h: 166k + 334k + 200k = 700k; USD: 0.1 + 0.4 + 0.2 = 0.7
        let since_24h =
            build_stats_report(&path, Some("24h"), StatsGroupBy::Session, None, now).unwrap();
        assert!(!since_24h.partial);
        assert_eq!(since_24h.rows[0].input_tokens, 700_000);
        assert_eq!(since_24h.rows[0].output_tokens, 15_000);
        assert!((since_24h.rows[0].usd - 0.7).abs() < 1e-9);
    }

    #[test]
    fn stats_rotated_log_includes_archived_sessions_and_flags_partial() {
        let day = 86_400_000u64;
        let now = 20 * day;
        let old = now - 5 * day;
        let recent = now - 3_600_000;

        // Archived session active in the 24h window.
        let mut arch = make_session(
            "ses_arch",
            "archived",
            AgentKind::ClaudeCode,
            Role::Worker,
            recent,
        );
        arch.ended_ms = Some(recent + 10_000);
        arch.cost = Cost {
            usd: 1.5,
            input_tokens: 300_000,
            output_tokens: 20_000,
            cache_read_tokens: 250_000,
            cache_write_tokens: 30_000,
            pending_tokens: 0,
            ..Default::default()
        };

        // Session that existed before cutoff (5d ago) and was active recently, with no pre-range
        // baseline in the log -> report must be flagged partial.
        let mut spanning = make_session(
            "ses_span",
            "spanning",
            AgentKind::ClaudeCode,
            Role::Worker,
            old,
        );
        spanning.status = SessionStatus::Idle;
        spanning.ended_ms = None;
        spanning.last_turn_ms = Some(recent);
        spanning.cost.input_tokens = 500_000;

        let mut state = ertangle_core::State::default();
        state.archived_sessions.insert(arch.id.clone(), arch);
        state.sessions.insert(spanning.id.clone(), spanning);

        let lines = vec![rec_line(
            10,
            now,
            Event::Snapshot {
                state: Box::new(state),
            },
        )];
        let path = write_fixture("ertangle-stats-rotated-partial", &lines);

        let report =
            build_stats_report(&path, Some("24h"), StatsGroupBy::Session, None, now).unwrap();
        assert!(report.partial);
        assert_eq!(report.rows.len(), 2);
        assert!(report
            .rows
            .iter()
            .any(|r| r.group == "ses_arch (archived)" && r.input_tokens == 300_000));
    }

    #[test]
    fn stats_tracks_idle_gap_cache_writes() {
        let now = 10_000_000_000u64;
        let t0 = now - 5 * CACHE_COLD_TTL_MS;
        let s = make_session("ses_idle_cw", "cw", AgentKind::ClaudeCode, Role::Worker, t0);

        let lines = vec![
            rec_line(1, t0, Event::SessionStarted { session: s }),
            // Turn 1: initial cache write (10k)
            rec_line(
                2,
                t0 + 10_000,
                Event::Cost {
                    session: "ses_idle_cw".into(),
                    cost: Cost {
                        usd: 0.5,
                        input_tokens: 20_000,
                        output_tokens: 1_000,
                        cache_read_tokens: 0,
                        cache_write_tokens: 10_000,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Turn 2 after 10m (< CACHE_COLD_TTL_MS): warm cache write (5k)
            rec_line(
                3,
                t0 + 610_000,
                Event::Cost {
                    session: "ses_idle_cw".into(),
                    cost: Cost {
                        usd: 0.7,
                        input_tokens: 40_000,
                        output_tokens: 2_000,
                        cache_read_tokens: 15_000,
                        cache_write_tokens: 15_000,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Turn 3 after idle gap > CACHE_COLD_TTL_MS: cold cache write (+30k)
            rec_line(
                4,
                t0 + 610_000 + CACHE_COLD_TTL_MS + 60_000,
                Event::UserPrompt {
                    session: "ses_idle_cw".into(),
                    text: "resume".into(),
                    from: None,
                    pending: false,
                    sent_ms: None,
                    shell: false,
                },
            ),
            rec_line(
                5,
                t0 + 610_000 + CACHE_COLD_TTL_MS + 70_000,
                Event::Cost {
                    session: "ses_idle_cw".into(),
                    cost: Cost {
                        usd: 1.2,
                        input_tokens: 80_000,
                        output_tokens: 3_000,
                        cache_read_tokens: 20_000,
                        cache_write_tokens: 45_000,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
        ];

        let path = write_fixture("ertangle-stats-idle-cw", &lines);
        let report = build_stats_report(&path, None, StatsGroupBy::Session, None, now).unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].cache_write_tokens, 45_000);
        assert_eq!(report.rows[0].idle_cache_write_tokens, 30_000);
        assert_eq!(report.totals.idle_cache_write_tokens, 30_000);
    }

    #[test]
    fn stats_reconciliation_does_not_trigger_reset_and_real_reset_sums_segments() {
        let now = 100_000_000u64;
        let t0 = now - 3_600_000;
        let s = make_session(
            "ses_reconcile",
            "reconcile",
            AgentKind::Antigravity,
            Role::Worker,
            t0,
        );

        let lines = vec![
            rec_line(1, t0, Event::SessionStarted { session: s }),
            // Context fallback: 33815 input, 0 output
            rec_line(
                2,
                t0 + 1_000,
                Event::Cost {
                    session: "ses_reconcile".into(),
                    cost: Cost {
                        usd: 0.1,
                        input_tokens: 33_815,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Reconciliation: input drops by 422, output rises by 422 (sum stays 33815) -> same segment
            rec_line(
                3,
                t0 + 2_000,
                Event::Cost {
                    session: "ses_reconcile".into(),
                    cost: Cost {
                        usd: 0.1,
                        input_tokens: 33_393,
                        output_tokens: 422,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Next turn fallback
            rec_line(
                4,
                t0 + 3_000,
                Event::Cost {
                    session: "ses_reconcile".into(),
                    cost: Cost {
                        usd: 0.5,
                        input_tokens: 160_781,
                        output_tokens: 422,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Reconciliation: input drops by 3353, output rises by 3353 -> same segment
            rec_line(
                5,
                t0 + 4_000,
                Event::Cost {
                    session: "ses_reconcile".into(),
                    cost: Cost {
                        usd: 0.5,
                        input_tokens: 157_428,
                        output_tokens: 3_775,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
            // Real reset (e.g. process restart, usd drops 0.5 -> 0.05): new segment starts at 166000/0
            rec_line(
                6,
                t0 + 5_000,
                Event::Cost {
                    session: "ses_reconcile".into(),
                    cost: Cost {
                        usd: 0.05,
                        input_tokens: 166_000,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        pending_tokens: 0,
                        ..Default::default()
                    },
                },
            ),
        ];

        let path = write_fixture("ertangle-stats-reconcile", &lines);
        let report = build_stats_report(&path, None, StatsGroupBy::Session, None, now).unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].input_tokens, 157_428 + 166_000);
        assert_eq!(report.rows[0].output_tokens, 3_775);
        assert!((report.rows[0].usd - 0.55).abs() < 1e-9);
    }

    fn cost_line(seq: u64, ts: u64, session: &str, usd: f64, input: u64, cache_w: u64) -> String {
        let cost = Cost {
            usd,
            input_tokens: input,
            cache_write_tokens: cache_w,
            ..Cost::default()
        };
        rec_line(
            seq,
            ts,
            Event::Cost {
                session: session.into(),
                cost,
            },
        )
    }

    fn status_line(seq: u64, ts: u64, session: &str, status: SessionStatus) -> String {
        rec_line(
            seq,
            ts,
            Event::SessionStatus {
                session: session.into(),
                status,
            },
        )
    }

    #[test]
    fn stats_resumed_archived_session_keeps_its_baseline_and_segments() {
        let hour = 3_600_000u64;
        let now = 1_000 * hour;
        let start = now - 200 * hour;
        let mut s = make_session("ses_r", "r", AgentKind::ClaudeCode, Role::Worker, start);
        let first = rec_line(1, start, Event::SessionStarted { session: s.clone() });
        // What a resume emits: the same session with the cost it already had.
        s.cost.usd = 50.0;
        s.cost.input_tokens = 40_000_000;
        let lines = vec![
            first,
            cost_line(2, start + hour, "ses_r", 7.0, 3_000_000, 0),
            rec_line(
                3,
                start + 2 * hour,
                Event::SessionCleared {
                    session: "ses_r".into(),
                },
            ),
            cost_line(4, now - 192 * hour, "ses_r", 50.0, 40_000_000, 0),
            rec_line(5, now - 2 * hour, Event::SessionStarted { session: s }),
            cost_line(6, now - hour, "ses_r", 51.0, 41_000_000, 0),
        ];
        let path = write_fixture("ertangle-stats-resume", &lines);

        let day = build_stats_report(&path, Some("24h"), StatsGroupBy::Session, None, now).unwrap();
        assert!(!day.partial);
        assert_eq!(day.totals.input_tokens, 1_000_000);
        assert!((day.totals.usd - 1.0).abs() < 1e-9);

        let all = build_stats_report(&path, None, StatsGroupBy::Session, None, now).unwrap();
        assert_eq!(all.totals.input_tokens, 44_000_000);
        assert!((all.totals.usd - 58.0).abs() < 1e-9);
    }

    #[test]
    fn stats_token_reset_does_not_count_a_continuing_usd_total_again() {
        let t0 = 1_000_000_000u64;
        let s = make_session("ses_u", "u", AgentKind::ClaudeCode, Role::Worker, t0);
        let lines = vec![
            rec_line(1, t0, Event::SessionStarted { session: s }),
            cost_line(2, t0 + 1_000, "ses_u", 1.5, 2_000_000, 0),
            cost_line(3, t0 + 2_000, "ses_u", 1.9, 700_000, 0),
            cost_line(4, t0 + 3_000, "ses_u", 2.1, 800_000, 0),
            cost_line(5, t0 + 4_000, "ses_u", 2.1 - 1e-12, 800_000, 0),
        ];
        let path = write_fixture("ertangle-stats-token-reset", &lines);
        let all = build_stats_report(&path, None, StatsGroupBy::Session, None, t0 + 9_000).unwrap();
        assert_eq!(all.totals.input_tokens, 2_800_000);
        assert!((all.totals.usd - 2.1).abs() < 1e-9, "{}", all.totals.usd);
    }

    #[test]
    fn stats_idle_cache_writes_depend_on_when_the_turn_started() {
        let min = 60_000u64;
        let t0 = 1_000_000_000u64;
        let s = make_session("ses_t", "t", AgentKind::ClaudeCode, Role::Worker, t0);
        let idle_cw = |name: &str, tail: Vec<String>| {
            let mut lines = vec![
                rec_line(1, t0, Event::SessionStarted { session: s.clone() }),
                status_line(2, t0, "ses_t", SessionStatus::Busy),
                cost_line(3, t0 + min, "ses_t", 0.1, 20_000, 10_000),
                status_line(4, t0 + min, "ses_t", SessionStatus::Idle),
            ];
            lines.extend(tail);
            let path = write_fixture(name, &lines);
            build_stats_report(&path, None, StatsGroupBy::Session, None, t0 + 999 * min)
                .unwrap()
                .totals
                .idle_cache_write_tokens
        };

        // Started a minute after the last turn, ran for more than an hour, paused for approval.
        let long_turn = vec![
            status_line(5, t0 + 2 * min, "ses_t", SessionStatus::Busy),
            status_line(6, t0 + 63 * min, "ses_t", SessionStatus::WaitingApproval),
            status_line(7, t0 + 64 * min, "ses_t", SessionStatus::Busy),
            cost_line(8, t0 + 70 * min, "ses_t", 0.9, 200_000, 90_000),
        ];
        assert_eq!(idle_cw("ertangle-stats-long-turn", long_turn), 0);

        // Falling asleep, or becoming idle after a resume, does not make the cache warm again.
        let after_sleep = vec![
            status_line(5, t0 + 50 * min, "ses_t", SessionStatus::Sleeping),
            status_line(6, t0 + 90 * min, "ses_t", SessionStatus::Idle),
            status_line(7, t0 + 91 * min, "ses_t", SessionStatus::Busy),
            cost_line(8, t0 + 92 * min, "ses_t", 0.9, 200_000, 90_000),
        ];
        assert_eq!(idle_cw("ertangle-stats-after-sleep", after_sleep), 80_000);

        // The turn was cut off, and the session went on hours later with the cost it had.
        let mut resumed_session = s.clone();
        resumed_session.cost = Cost {
            usd: 0.1,
            input_tokens: 20_000,
            cache_write_tokens: 10_000,
            ..Cost::default()
        };
        let resumed = |end: String| {
            vec![
                status_line(5, t0 + 2 * min, "ses_t", SessionStatus::Busy),
                end,
                rec_line(
                    7,
                    t0 + 300 * min,
                    Event::SessionStarted {
                        session: resumed_session.clone(),
                    },
                ),
                status_line(8, t0 + 301 * min, "ses_t", SessionStatus::Idle),
                status_line(9, t0 + 302 * min, "ses_t", SessionStatus::Busy),
                cost_line(10, t0 + 303 * min, "ses_t", 0.9, 200_000, 90_000),
            ]
        };
        let exited = rec_line(
            6,
            t0 + 3 * min,
            Event::SessionExited {
                session: "ses_t".into(),
                code: None,
            },
        );
        let failed = status_line(6, t0 + 299 * min, "ses_t", SessionStatus::Failed);
        for (name, end) in [("exited", exited), ("failed", failed)] {
            let mut tail = resumed(end);
            // Without the start event too: a prompt may directly follow the end.
            assert_eq!(
                idle_cw(&format!("ertangle-stats-{name}"), tail.clone()),
                80_000
            );
            tail.drain(2..4);
            assert_eq!(
                idle_cw(&format!("ertangle-stats-{name}-direct"), tail),
                80_000
            );
        }
    }

    #[test]
    fn stats_flags_a_snapshot_of_a_session_cleared_in_the_range() {
        let hour = 3_600_000u64;
        let now = 1_000 * hour;
        let partial = |name: &str, last_turn_ms: Option<u64>| {
            let mut s = make_session(
                "ses_c",
                "c",
                AgentKind::ClaudeCode,
                Role::Worker,
                now - 240 * hour,
            );
            s.status = SessionStatus::Idle;
            s.ended_ms = None;
            s.last_turn_ms = last_turn_ms;
            let mut state = ertangle_core::State::default();
            state.sessions.insert(s.id.clone(), s);
            let lines = vec![
                rec_line(
                    1,
                    now - 2 * hour,
                    Event::Snapshot {
                        state: Box::new(state),
                    },
                ),
                cost_line(2, now - hour, "ses_c", 1.0, 100, 0),
            ];
            let path = write_fixture(name, &lines);
            build_stats_report(&path, Some("24h"), StatsGroupBy::Session, None, now)
                .unwrap()
                .partial
        };
        assert!(partial("ertangle-stats-cleared", Some(now - 3 * hour)));
        assert!(!partial(
            "ertangle-stats-cleared-old",
            Some(now - 200 * hour)
        ));
        assert!(!partial("ertangle-stats-never-used", None));
    }

    #[test]
    fn stats_reads_rotated_files_oldest_first() {
        let hour = 3_600_000u64;
        let now = 1_000 * hour;
        let start = now - 100 * hour;
        let s = make_session("ses_rot", "rot", AgentKind::ClaudeCode, Role::Worker, start);
        let current = write_fixture(
            "ertangle-stats-rotated-files",
            &[cost_line(4, now - hour, "ses_rot", 6.0, 600, 0)],
        );
        let rotated = |n: u32| current.with_file_name(format!("events.jsonl.{n}"));
        let oldest = [
            rec_line(1, start, Event::SessionStarted { session: s }),
            cost_line(2, start + hour, "ses_rot", 1.0, 100, 0),
        ];
        std::fs::write(rotated(2), oldest.join("\n") + "\n").unwrap();
        let middle = cost_line(3, now - 50 * hour, "ses_rot", 4.0, 400, 0);
        std::fs::write(rotated(1), middle + "\n").unwrap();
        assert_eq!(ertangle_daemon::rotated_logs(&current).len(), 2);

        let all = build_stats_report(&current, None, StatsGroupBy::Session, None, now).unwrap();
        assert_eq!(all.totals.input_tokens, 600);
        let day =
            build_stats_report(&current, Some("24h"), StatsGroupBy::Session, None, now).unwrap();
        assert!(!day.partial);
        assert_eq!(day.totals.input_tokens, 200);
        assert!((day.totals.usd - 2.0).abs() < 1e-9);
    }

    fn corrected_line(seq: u64, ts: u64, input: u64, output: u64, corrected: u64) -> String {
        let cost = Cost {
            input_tokens: input,
            output_tokens: output,
            corrected_tokens: corrected,
            ..Cost::default()
        };
        let session = "s1".into();
        rec_line(seq, ts, Event::Cost { session, cost })
    }

    #[test]
    fn stats_does_not_take_a_corrected_estimate_for_a_counter_restart() {
        let path = write_fixture(
            "stats-corrected.jsonl",
            &[
                corrected_line(1, 1_000, 50_000, 0, 0),
                // The agent's own figures replace the 50k estimate with less.
                corrected_line(2, 2_000, 30_000, 1_000, 50_000),
                corrected_line(3, 3_000, 40_000, 2_000, 50_000),
            ],
        );
        let report = build_stats_report(&path, None, StatsGroupBy::Session, None, 10_000).unwrap();
        assert_eq!(report.totals.input_tokens, 40_000);
        assert_eq!(report.totals.output_tokens, 2_000);
    }

    #[test]
    fn stats_range_stays_right_when_a_correction_falls_inside_it() {
        let path = write_fixture(
            "stats-corrected-range.jsonl",
            &[
                corrected_line(1, 1_000, 50_000, 0, 0),
                corrected_line(2, 100_000, 60_000, 1_000, 50_000),
            ],
        );
        let report =
            build_stats_report(&path, Some("10s"), StatsGroupBy::Session, None, 105_000).unwrap();
        assert_eq!(report.totals.input_tokens, 10_000);
        assert_eq!(report.totals.output_tokens, 1_000);
    }

    #[test]
    fn stats_keeps_the_idle_clock_when_a_prompt_was_not_sent() {
        let hour = 3_600_000;
        let status = |seq, ts, status| status_line(seq, ts, "s1", status);
        let path = write_fixture(
            "stats-failed-send.jsonl",
            &[
                cost_line(1, 1_000, "s1", 0.0, 1_000, 100),
                status(2, 2 * hour, SessionStatus::Busy),
                status(3, 2 * hour, SessionStatus::Starting),
                status(4, 2 * hour, SessionStatus::Idle),
                cost_line(5, 2 * hour + 1_000, "s1", 0.0, 2_000, 300),
            ],
        );
        let report =
            build_stats_report(&path, None, StatsGroupBy::Session, None, 3 * hour).unwrap();
        assert_eq!(report.totals.idle_cache_write_tokens, 200);
    }

    #[test]
    fn stats_recovers_records_glued_behind_nul_bytes() {
        let line = cost_line(1, 1_000, "s1", 0.5, 10, 0);
        let path = write_fixture("stats-nul.jsonl", &[format!("\0\0{line}")]);
        let report = build_stats_report(&path, None, StatsGroupBy::Session, None, 2_000).unwrap();
        assert_eq!(report.totals.input_tokens, 10);
        assert_eq!(report.skipped_lines, 0);
    }
}
