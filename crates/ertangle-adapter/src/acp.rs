//! Native Agent Client Protocol adapter.
//!
//! M0 used for OpenCode (`opencode acp`), which is the only one among four agents that provides a structured
//! protocol natively with zero extra dependencies, and was therefore implemented as the first structured adapter.
//!
//! ACP subset covered: `initialize`, `session/new`, `session/load` (resumption), `session/prompt`,
//! `session/cancel`,
//! as well as server→client `session/update` (streaming) and `session/request_permission` (approvals).

use crate::stream::StreamBuf;
use crate::{AgentControl, AgentEvent, SessionSpec};
use anyhow::{anyhow, bail, Context, Result};
use ertangle_core::{new_id, Decision, PermissionRequest, SessionStatus};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tr::tr;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(3600);
/// `session/load` must wait for the agent to replay the entire history, which takes longer than a normal call for long conversations.
const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
/// Some ACP agents (e.g. agy) keep streaming `session/load` history replay after the load response.
/// The replay is considered finished once no `session/update` has arrived for this long.
const REPLAY_QUIET: Duration = Duration::from_millis(800);
/// Upper bound on waiting for the post-load replay to go quiet.
const REPLAY_MAX_WAIT: Duration = Duration::from_secs(20);
/// A turn with no `session/update` for this long is reported as possibly stalled.
/// (agy has been observed accepting `session/prompt` and then never calling the model.)
const STALL_AFTER: Duration = Duration::from_secs(180);
/// How often the stall watchdog checks in-flight turns.
const STALL_POLL: Duration = Duration::from_secs(5);
/// If a native ACP question tool (e.g. `Run ask_question`) runs for this long without a matching
/// `elicitation/create`, warn the user immediately instead of waiting for `STALL_AFTER`.
const DANGLING_QUESTION_AFTER: Duration = Duration::from_secs(5);

/// Returns true when an ACP `tool_call` name refers to a native interactive question tool
/// (such as Antigravity's `Run ask_question`), excluding ertangle's own MCP `ertangle_question`.
fn is_native_acp_question_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let token = lower.split_whitespace().last().unwrap_or(&lower);
    let base = token
        .rsplit_once(':')
        .map(|(_, b)| b)
        .or_else(|| token.rsplit_once("__").map(|(_, b)| b))
        .unwrap_or(token);
    if matches!(base, "ertangle_question" | "ertangle_ask_question") {
        return false;
    }
    crate::question::is_question_tool(token)
}

/// Tracks in-flight `session/prompt` turns.
///
/// ACP agents such as agy accept a second `session/prompt` while one is still running and may
/// answer it immediately; status must only return to Idle once *every* turn has finished,
/// otherwise a hung first turn is hidden behind a false Idle.
#[derive(Debug, Default)]
struct TurnTracker {
    inflight: usize,
    /// When the oldest still-running turn started (reset when all turns finish).
    started: Option<Instant>,
    /// When the stall warning was last emitted for the current quiet period.
    warned_at: Option<Instant>,
}

/// A prompt waiting for its `session/prompt`: text and attachments.
type QueuedPrompt = (String, Vec<ertangle_core::Attachment>);

/// One `session/prompt` at a time per session. ACP allows a single active prompt, and agents
/// reject a second one (opencode: "Session already has an active ACP prompt"), which lost
/// messages sent while a turn ran. Later prompts wait here and go out when the turn ends.
#[derive(Default)]
struct PromptLine {
    running: bool,
    /// The user interrupted the running turn: the waiting prompts are dropped when it ends.
    cancelled: bool,
    waiting: std::collections::VecDeque<QueuedPrompt>,
}

/// How one `session/prompt` turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TurnEnd {
    Done,
    /// Failed for another reason (already reported on the transcript); the line goes on.
    Failed,
    /// Failed on a usage limit; carries the error text.
    Limited(String),
    /// The agent process is gone.
    Closed,
}

/// What [`PromptLine::finish`] decided after a turn.
#[derive(Debug, PartialEq)]
enum AfterTurn {
    /// Send this prompt next; the line stays busy.
    Next(QueuedPrompt),
    /// The line is free; `dropped` waiting prompts were discarded without being sent.
    Free { dropped: usize },
}

/// What the send loop reports to the session, in order.
#[derive(Debug, PartialEq)]
enum LineStep {
    /// This prompt's `session/prompt` is going out now.
    Taken(String),
    /// The same for a prompt that waited for the turn before it to end.
    NextTurn(String),
    /// Every prompt has finished: the session is idle.
    Idle,
    /// The last turn hit a usage limit.
    Limited(String),
    /// This many waiting prompts were never sent (interrupt or usage limit).
    Dropped(usize),
}

impl PromptLine {
    /// Returns the prompt to send now, or `None` when it was queued behind the running one.
    fn submit(&mut self, prompt: QueuedPrompt) -> Option<QueuedPrompt> {
        if self.running {
            self.waiting.push_back(prompt);
            return None;
        }
        self.running = true;
        self.cancelled = false;
        Some(prompt)
    }

    /// The user interrupted: once the running turn ends, the waiting prompts are not sent.
    fn cancel(&mut self) {
        if self.running {
            self.cancelled = true;
        }
    }

    /// The running prompt ended with `end`: what to send next. An interrupt, a usage limit or
    /// a closed agent drops the waiting prompts instead of sending them into a stopped turn.
    fn finish(&mut self, end: &TurnEnd) -> AfterTurn {
        let stop = self.cancelled || matches!(end, TurnEnd::Limited(_) | TurnEnd::Closed);
        self.cancelled = false;
        if stop {
            let dropped = self.waiting.len();
            self.clear();
            return AfterTurn::Free { dropped };
        }
        match self.waiting.pop_front() {
            Some(next) => AfterTurn::Next(next),
            None => {
                self.running = false;
                AfterTurn::Free { dropped: 0 }
            }
        }
    }

    fn clear(&mut self) {
        self.waiting.clear();
        self.running = false;
        self.cancelled = false;
    }
}

/// Sends `first` and then every prompt that queued up behind it, one turn at a time.
///
/// Reports [`LineStep::Taken`] as each prompt goes out (its pending row becomes a normal line)
/// and [`LineStep::Idle`] only once the line is drained, so the session does not look idle
/// (and the daemon does not run its turn-end work) between queued prompts. Steps after the
/// last turn are reported under the line lock, so a prompt submitted meanwhile starts after
/// the Idle instead of racing it.
fn drive_prompt_line(
    line: &Mutex<PromptLine>,
    first: QueuedPrompt,
    mut run_turn: impl FnMut(&QueuedPrompt) -> TurnEnd,
    mut out: impl FnMut(LineStep),
) {
    out(LineStep::Taken(first.0.clone()));
    let mut current = first;
    loop {
        let end = run_turn(&current);
        let mut guard = line.lock().unwrap_or_else(|e| e.into_inner());
        match guard.finish(&end) {
            AfterTurn::Next(next) => {
                out(LineStep::NextTurn(next.0.clone()));
                drop(guard);
                current = next;
            }
            AfterTurn::Free { dropped } => {
                match end {
                    TurnEnd::Closed => return,
                    // No `Idle` first: it would read as a finished turn.
                    TurnEnd::Limited(detail) => {
                        out(LineStep::Limited(detail));
                    }
                    TurnEnd::Done | TurnEnd::Failed => out(LineStep::Idle),
                }
                if dropped > 0 {
                    out(LineStep::Dropped(dropped));
                }
                return;
            }
        }
    }
}

impl TurnTracker {
    fn begin(&mut self, now: Instant) {
        if self.inflight == 0 {
            self.started = Some(now);
        }
        self.inflight = self.inflight.saturating_add(1);
    }

    /// Ends one turn. Returns `None` while other turns are still running, otherwise
    /// `Some(warned)` where `warned` tells whether a stall warning should be cleared.
    fn end(&mut self) -> Option<bool> {
        self.inflight = self.inflight.saturating_sub(1);
        if self.inflight > 0 {
            return None;
        }
        self.started = None;
        Some(self.warned_at.take().is_some())
    }

    fn clear(&mut self) {
        self.inflight = 0;
        self.started = None;
        self.warned_at = None;
    }

    /// Returns how long the agent has been silent if a turn is running, has been quiet for at
    /// least `threshold`, and no warning was issued yet for this quiet period.
    fn stalled(
        &mut self,
        now: Instant,
        last_update: Instant,
        threshold: Duration,
    ) -> Option<Duration> {
        let started = self.started?;
        let quiet_since = started.max(last_update);
        let quiet = now.saturating_duration_since(quiet_since);
        if quiet < threshold || self.warned_at.is_some_and(|w| w >= quiet_since) {
            return None;
        }
        self.warned_at = Some(now);
        Some(quiet)
    }
}

/// Collected answers for a multi-field elicitation: field key -> (multi-select, answers).
type ElicitationAnswers = Arc<Mutex<HashMap<String, (bool, Vec<String>)>>>;

/// Pending question state for ACP elicitation requests.
enum PendingAcpQuestion {
    Elicitation {
        rpc_id: Value,
        key: String,
        companion_key: Option<String>,
        multi_select: bool,
        total: usize,
        answers: ElicitationAnswers,
        /// Valid option labels for this field (used to distinguish predefined choices from custom input).
        option_labels: HashSet<String>,
        /// Maps a displayed option label back to the value required by the agent schema.
        option_values: HashMap<String, String>,
    },
}

/// Builds form content that conforms to the ACP elicitation schema.
///
/// Single-select fields carry a scalar string; only multi-select fields carry an array.
fn elicitation_accept_content(entries: &[(String, bool, Vec<String>)]) -> Value {
    let mut content = serde_json::Map::new();
    for (key, multi_select, answers) in entries {
        let value = if !multi_select && answers.len() == 1 {
            answers
                .first()
                .map(|a| json!(a))
                .unwrap_or_else(|| json!(""))
        } else {
            json!(answers)
        };
        content.insert(key.clone(), value);
    }
    Value::Object(content)
}

/// Builds the response for a completed elicitation. Skipped fields are omitted so a
/// companion "Other" field cannot discard a real selection; a fully skipped form is declined.
fn elicitation_response(entries: &[(String, bool, Vec<String>)]) -> Value {
    let answered: Vec<_> = entries
        .iter()
        .filter(|(_, _, answers)| !answers.is_empty())
        .cloned()
        .collect();
    if answered.is_empty() {
        return json!({ "action": "decline" });
    }
    json!({
        "action": "accept",
        "content": elicitation_accept_content(&answered)
    })
}

struct Conn {
    /// Agent ID represented by this adapter (`agent` field in quota events).
    agent: String,
    /// Quota marked as rate limited with `reached=true`, not yet cleared by a successful turn.
    limited: std::sync::atomic::AtomicBool,
    /// Quota query support (Antigravity `agy -p /quota`, Copilot `account.getQuota`): agent kind, executable and environment variables.
    quota_prog: Option<QuotaProg>,
    /// Prevents running multiple quota query background processes concurrently.
    quota_refreshing: std::sync::atomic::AtomicBool,
    /// Our own session ID (for event correlation).
    session_id: String,
    /// Agent's ACP session ID (for prompt / cancel).
    acp_session: Mutex<String>,
    stdin: Mutex<ChildStdin>,
    next_id: AtomicI64,
    pending: Mutex<HashMap<i64, Sender<Value>>>,
    /// Approvals: internal req id -> (JSON-RPC id, options)
    perms: Mutex<HashMap<String, (Value, Vec<Value>)>>,
    /// Interactive questions: internal qst id -> pending question state
    questions: Mutex<HashMap<String, PendingAcpQuestion>>,
    /// Tracks a native ACP question `tool_call` awaiting `elicitation/create`: `(started_at, warned)`.
    dangling_question: Mutex<Option<(std::time::Instant, bool)>>,
    /// Line buffer for streaming output (combines token-level chunks into complete lines).
    stream: Mutex<StreamBuf>,
    /// Notifies the idle-flush thread whenever a streaming chunk is buffered.
    stream_poke: Sender<()>,
    /// Collaboration instructions prepended to the first prompt, and again after a compaction.
    collab: Mutex<CollabPrefix>,
    /// Agent declared image block support during initialize (`promptCapabilities.image`).
    image_ok: std::sync::atomic::AtomicBool,
    /// `session/load` in progress: the agent replays history via `session/update`; updates during this period are discarded,
    /// otherwise the transcript would duplicate. Cleared once the replay has gone quiet after the load response
    /// (see [`wait_until_quiet`]), or at the latest when the next `session/prompt` is sent.
    loading: std::sync::atomic::AtomicBool,
    /// When the last `session/update` arrived (including discarded replay updates).
    last_update: Mutex<std::time::Instant>,
    /// In-flight prompt turns (see [`TurnTracker`]).
    turns: Mutex<TurnTracker>,
    /// Prompts waiting for the running turn to end (see [`PromptLine`]).
    prompt_line: Mutex<PromptLine>,
    /// Set once stdout reaches EOF so in-flight callers unblock and the stall watchdog stops.
    closed: std::sync::atomic::AtomicBool,
    /// Cumulative token/USD cost for this adapter instance.
    cost: Mutex<ertangle_core::Cost>,
    /// Turns the session-cumulative `cost.amount` of the agent into increments.
    cost_meter: Mutex<CostMeter>,
    /// Last observed `used` context tokens from `usage_update` (deduplicates consecutive identical updates).
    last_ctx_used: Mutex<Option<u64>>,
    /// Whether explicit token usage was already recorded in the current `session/prompt` turn.
    has_explicit_usage: AtomicBool,
    /// Whether this ACP connection has ever reported explicit token usage in any turn.
    /// Once set, the mid-turn `usage_update` context-only fallback goes to `Cost::pending_tokens`
    /// until turn end: token limits still see it, but `CR%` does not dip before `cachedReadTokens` arrives on `session/prompt` completion.
    ever_reported_explicit_usage: AtomicBool,
    /// Input and cache tokens estimated from `usage_update` context in the current turn
    /// (taken back if the turn's `session/prompt` result later returns explicit `usage`).
    turn_ctx_fallback: Mutex<ertangle_core::Cost>,
    /// Permission policy: directly auto-approved by adapter when `Auto` / `Bypass`.
    tx: Sender<AgentEvent>,
}

impl Conn {
    fn emit(&self, ev: AgentEvent) {
        // Write failure means the receiver channel is closed; nothing to do.
        let _ = self.tx.send(ev);
    }

    fn write(&self, v: &Value) -> Result<()> {
        let mut line = serde_json::to_string(v)?;
        line.push('\n');
        let mut w = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(line.as_bytes())?;
        w.flush()?;
        Ok(())
    }

    fn respond(&self, id: &Value, result: Value) {
        // Ignore response write errors if agent stdin is already closed.
        let _ = self.write(&json!({"jsonrpc":"2.0","id":id,"result":result}));
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str) {
        // Ignore response write errors if agent stdin is already closed.
        let _ = self.write(&json!({
            "jsonrpc":"2.0","id":id,
            "error":{"code":code,"message":message}
        }));
    }

    /// Sends a request and waits for response.
    fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (s, r) = mpsc::channel();
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if self.closed.load(Ordering::SeqCst) {
                bail!("{}", tr!("`{method}` 連線已中斷", method = method));
            }
            pending.insert(id, s);
        }
        if let Err(e) =
            self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
        {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(e);
        }
        let msg = r.recv_timeout(timeout).map_err(|err| match err {
            mpsc::RecvTimeoutError::Disconnected => {
                anyhow!(tr!("`{method}` 連線已中斷", method = method))
            }
            mpsc::RecvTimeoutError::Timeout => anyhow!(tr!("`{method}` 逾時", method = method)),
        })?;
        if let Some(err) = msg.get("error") {
            bail!(
                "{}",
                tr!("`{method}` 失敗：{err}", method = method, err = err)
            );
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Sends a prompt and waits for the entire turn to complete.
    fn prompt(&self, text: &str, atts: &[ertangle_core::Attachment]) -> Result<()> {
        let sid = self
            .acp_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if sid.is_empty() {
            bail!("{}", tr!("session 尚未就緒"));
        }
        let effective = self
            .collab
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply(text);
        // Any session/update arriving before the first session/prompt on a resumed session is
        // asynchronous history replay from session/load; stop discarding only once we prompt.
        self.loading.store(false, Ordering::SeqCst);
        self.turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(Instant::now());
        self.begin_turn_usage();
        self.emit(AgentEvent::Status(SessionStatus::Busy));
        let res = self.call(
            "session/prompt",
            json!({ "sessionId": sid, "prompt": prompt_blocks(&effective, atts, self.image_ok.load(Ordering::SeqCst)) }),
            PROMPT_TIMEOUT,
        );
        let ended = self.turns.lock().unwrap_or_else(|e| e.into_inner()).end();
        if !self.closed.load(Ordering::SeqCst) {
            if let Some(warned) = ended {
                self.flush_stream();
                if warned {
                    self.emit(AgentEvent::Note(String::new()));
                }
                // Idle comes from `drive_prompt_line` once no prompt is waiting.
            }
        }
        if let Ok(ref val) = res {
            self.record_prompt_usage(val);
            if let Some(q) = recovered_quota(&self.agent, &self.limited) {
                self.emit(AgentEvent::Quota(q));
            }
        } else {
            self.flush_deferred_fallback();
        }
        res.map(|_| ())
    }

    /// Warns (once per quiet period) when a running turn has produced no `session/update` for
    /// [`STALL_AFTER`]. Skipped while waiting on the user for a permission or question.
    fn check_stall(&self, now: Instant) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let waiting_on_user = !self
            .perms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            || !self
                .questions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty();
        if waiting_on_user {
            return;
        }
        // Warn quickly when a native question tool (e.g. `Run ask_question`) never triggers `elicitation/create`.
        let dangling_warn = {
            let mut dg = self
                .dangling_question
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((started, warned)) = dg.as_mut() {
                if !*warned && now.saturating_duration_since(*started) >= DANGLING_QUESTION_AFTER {
                    *warned = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if dangling_warn {
            self.flush_stream();
            let note = tr!(
                "問答工具已啟動但未收到 agent 的互動請求 (elicitation/create)，可能與此版本不相容；可用 /cancel 中斷並改用 ertangle_question"
            );
            self.emit(AgentEvent::Output(format!("⚠ {note}\n")));
            self.emit(AgentEvent::Note(note));
            return;
        }
        let last = *self.last_update.lock().unwrap_or_else(|e| e.into_inner());
        let quiet = self
            .turns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stalled(now, last, STALL_AFTER);
        let Some(quiet) = quiet else { return };
        self.flush_stream();
        let note = tr!(
            "agent 已 {mins} 分鐘沒有任何回應，可能卡住；可用 /cancel 中斷本回合後重送",
            mins = quiet.as_secs() / 60
        );
        self.emit(AgentEvent::Output(format!("⚠ {note}\n")));
        self.emit(AgentEvent::Note(note));
    }

    /// If the error text indicates rate limiting, emits `reached=true` and sets flag (subsequent successful turns will clear it).
    fn report_rate_limit(&self, error_text: &str) {
        if let Some(q) = rate_limit_quota(&self.agent, error_text) {
            self.limited.store(true, Ordering::SeqCst);
            self.emit(AgentEvent::Quota(q));
        }
    }

    /// Asynchronously queries Antigravity quota (non-blocking), running at most one query at a time.
    fn refresh_quota_async(self: &Arc<Self>) {
        let Some((kind, prog, env)) = self.quota_prog.clone() else {
            return;
        };
        if self
            .quota_refreshing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let conn = self.clone();
        std::thread::spawn(move || {
            struct Guard<'a>(&'a std::sync::atomic::AtomicBool);
            // Safe Rust: atomic store is infallible, ensuring Drop cannot panic.
            impl Drop for Guard<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::SeqCst);
                }
            }
            let _guard = Guard(&conn.quota_refreshing);
            let quota = match kind {
                ertangle_core::AgentKind::Copilot => {
                    query_copilot_quota(&prog, &env).and_then(|raw| {
                        let reached = conn.limited.load(Ordering::SeqCst);
                        parse_copilot_quota_json(&raw, reached, ertangle_core::now_millis())
                    })
                }
                _ => query_agy_quota(&prog, &env).and_then(|raw| {
                    let reached = conn.limited.load(Ordering::SeqCst);
                    parse_agy_quota_json(&raw, reached)
                }),
            };
            if let Some(q) = quota {
                conn.emit(AgentEvent::Quota(q));
            }
        });
    }

    fn apply_cost_delta(&self, estimate: ertangle_core::Cost, delta: AcpUsage) {
        let valid_usd = delta.usd.is_finite() && delta.usd > 0.0;
        let reported = self
            .cost_meter
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last;
        let report_moved = {
            let mut cost = self.cost.lock().unwrap_or_else(|e| e.into_inner());
            reported.is_some_and(|total| {
                let moved = (total - cost.reported_usd).abs() >= USD_EPSILON;
                cost.reported_usd = total;
                moved
            })
        };
        if !report_moved
            && estimate == ertangle_core::Cost::default()
            && delta.input_tokens == 0
            && delta.output_tokens == 0
            && delta.cache_read_tokens == 0
            && delta.cache_write_tokens == 0
            && !valid_usd
        {
            return;
        }
        let updated = {
            let mut cost = self.cost.lock().unwrap_or_else(|e| e.into_inner());
            let taken_back = estimate.input_tokens.min(cost.input_tokens);
            cost.corrected_tokens = cost.corrected_tokens.saturating_add(taken_back);
            cost.input_tokens = (cost.input_tokens - taken_back).saturating_add(delta.input_tokens);
            cost.output_tokens = cost.output_tokens.saturating_add(delta.output_tokens);
            cost.cache_read_tokens = cost
                .cache_read_tokens
                .saturating_sub(estimate.cache_read_tokens)
                .saturating_add(delta.cache_read_tokens);
            cost.cache_write_tokens = cost
                .cache_write_tokens
                .saturating_sub(estimate.cache_write_tokens)
                .saturating_add(delta.cache_write_tokens);
            if valid_usd {
                cost.usd += delta.usd;
            }
            *cost
        };
        self.emit(AgentEvent::Cost(updated));
    }

    fn record_explicit_usage(&self, reported: AcpUsage) {
        let usage = AcpUsage {
            usd: self
                .cost_meter
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .increment(reported.usd),
            ..reported
        };
        if usage.input_tokens > 0 || usage.output_tokens > 0 {
            self.has_explicit_usage.store(true, Ordering::SeqCst);
            self.ever_reported_explicit_usage
                .store(true, Ordering::SeqCst);
            let fallback = std::mem::take(&mut *self.turn_fallback());
            self.take_pending_tokens();
            self.apply_cost_delta(fallback, usage);
        } else {
            // Cost-only update (no token fields): record USD without suppressing token fallback.
            self.apply_cost_delta(
                ertangle_core::Cost::default(),
                AcpUsage {
                    usd: usage.usd,
                    ..AcpUsage::default()
                },
            );
        }
    }

    fn turn_fallback(&self) -> std::sync::MutexGuard<'_, ertangle_core::Cost> {
        self.turn_ctx_fallback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn take_pending_tokens(&self) -> u64 {
        let mut cost = self.cost.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut cost.pending_tokens)
    }

    fn add_pending_tokens(&self, tokens: u64) {
        let updated = {
            let mut cost = self.cost.lock().unwrap_or_else(|e| e.into_inner());
            cost.pending_tokens = cost.pending_tokens.saturating_add(tokens);
            *cost
        };
        self.emit(AgentEvent::Cost(updated));
    }

    /// Resets the usage records of the last turn. An update that came after its end still counts.
    fn begin_turn_usage(&self) {
        self.flush_deferred_fallback();
        self.has_explicit_usage.store(false, Ordering::SeqCst);
        *self.turn_fallback() = ertangle_core::Cost::default();
    }

    fn flush_deferred_fallback(&self) {
        if self.has_explicit_usage.load(Ordering::SeqCst) {
            return;
        }
        let (settled, updated) = {
            let mut cost = self.cost.lock().unwrap_or_else(|e| e.into_inner());
            if cost.pending_tokens == 0 {
                return;
            }
            let settled = cost.settle_pending();
            (settled, *cost)
        };
        // Keep what was settled so a late explicit usage update can take it back.
        self.turn_fallback().accumulate(settled);
        self.emit(AgentEvent::Cost(updated));
    }

    fn record_prompt_usage(&self, val: &Value) {
        if !self.has_explicit_usage.load(Ordering::SeqCst) {
            if let Some(usage) = extract_acp_usage(val) {
                self.record_explicit_usage(usage);
            }
        }
        self.flush_deferred_fallback();
    }

    /// History replayed by `session/load` was already charged, so a cost in it only tells where
    /// the agent's counter stands.
    fn note_replayed_cost(&self, msg: &Value) {
        let Some(update) = msg.pointer("/params/update") else {
            return;
        };
        if update["sessionUpdate"].as_str() != Some("usage_update") {
            return;
        }
        if let Some(usage) = extract_acp_usage(update) {
            self.cost_meter
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_baseline(usage.usd);
        }
    }

    fn on_update(&self, msg: &Value) {
        let update = msg
            .get("params")
            .and_then(|p| p.get("update"))
            .unwrap_or(&Value::Null);
        let kind = update["sessionUpdate"].as_str().unwrap_or("");
        match kind {
            "session_info_update" => {
                if let Some(title) = update["title"].as_str().filter(|t| !t.is_empty()) {
                    self.emit(AgentEvent::Title(title.to_string()));
                }
            }
            "available_commands_update" => {
                let commands = update["availableCommands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        let name = c["name"].as_str()?.trim_start_matches('/');
                        Some(ertangle_core::CommandInfo::new(
                            name,
                            c.get("description")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                            c.pointer("/input/hint")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        ))
                    })
                    .collect();
                self.emit(AgentEvent::Commands(commands));
            }
            "usage_update" => {
                // ACP: `used` (current context tokens) and `size` (window size).
                let used = update["used"].as_u64();
                if let Some(u) = used {
                    self.collab
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .note_context(u);
                    self.emit(AgentEvent::Context {
                        used: u,
                        window: update["size"].as_u64(),
                    });
                }
                if !self.loading.load(Ordering::SeqCst) {
                    let mut recorded_explicit_tokens = false;
                    if let Some(usage) = extract_acp_usage(update) {
                        recorded_explicit_tokens =
                            usage.input_tokens > 0 || usage.output_tokens > 0;
                        self.record_explicit_usage(usage);
                    }
                    if !recorded_explicit_tokens && !self.has_explicit_usage.load(Ordering::SeqCst)
                    {
                        if let Some(u) = used.filter(|&u| u > 0) {
                            let should_add = {
                                let mut last =
                                    self.last_ctx_used.lock().unwrap_or_else(|e| e.into_inner());
                                if *last != Some(u) {
                                    *last = Some(u);
                                    true
                                } else {
                                    false
                                }
                            };
                            if should_add {
                                if self.ever_reported_explicit_usage.load(Ordering::SeqCst) {
                                    // Keeps CR% settled until explicit usage (including
                                    // cachedReadTokens) arrives, while token limits still apply.
                                    self.add_pending_tokens(u);
                                } else {
                                    // Accumulate context step as input tokens while keeping usd = 0.0 when unreported.
                                    let mut fallback = self.turn_fallback();
                                    fallback.input_tokens = fallback.input_tokens.saturating_add(u);
                                    drop(fallback);
                                    self.apply_cost_delta(
                                        ertangle_core::Cost::default(),
                                        AcpUsage {
                                            input_tokens: u,
                                            ..AcpUsage::default()
                                        },
                                    );
                                }
                            }
                        }
                    }
                }
            }
            "error" => {
                self.report_rate_limit(&update.to_string());
            }
            "agent_message_chunk" => {
                if let Some(t) = update
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(|t| t.as_str())
                {
                    let chunk = self
                        .stream
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_chunk("msg", t);
                    self.send_chunk(chunk);
                    // Ignore stream poke wakeup failure.
                    let _ = self.stream_poke.send(());
                }
            }
            "agent_thought_chunk" => {
                if let Some(t) = update
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(|t| t.as_str())
                {
                    let chunk = self
                        .stream
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_chunk("think", t);
                    self.send_chunk(chunk);
                    // Ignore stream poke wakeup failure.
                    let _ = self.stream_poke.send(());
                }
            }
            "tool_call" => {
                self.flush_stream();
                let name = tool_name(update);
                let input = update["rawInput"].to_string();
                if is_native_acp_question_tool(&name) {
                    *self
                        .dangling_question
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), false));
                }
                // Native ACP questions arrive via `elicitation/create` and MCP `ertangle_question`
                // emits its own `QuestionPending`; emitting here would duplicate the question.
                self.emit(AgentEvent::ToolCall {
                    name,
                    input,
                    ok: None,
                    output: None,
                });
            }
            "tool_call_update" => {
                // ACP reports the same tool incrementally with pending/in_progress; only completed/failed
                // is the final result. Previously "not completed" was treated as failure, causing successful
                // shell calls to emit an extra `✗ failed` line.
                let Some(ok) = tool_update_ok(update) else {
                    return;
                };
                let name = tool_name(update);
                if is_native_acp_question_tool(&name) {
                    *self
                        .dangling_question
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                }
                let output = tool_result_text(update);
                self.emit(AgentEvent::ToolCall {
                    name,
                    input: String::new(),
                    ok: Some(ok),
                    output,
                });
            }
            _ => {}
        }
    }

    /// Flushes remaining buffered lines (called before switching event types or tool calls).
    fn flush_stream(&self) {
        let chunk = self
            .stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .flush_chunk();
        self.send_chunk(chunk);
    }

    /// Flushes buffered text after a stream pause *without* a trailing newline, so the
    /// next chunk continues the same transcript line instead of splitting it mid-token.
    fn idle_flush_stream(&self) {
        let chunk = self
            .stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .idle_flush_chunk();
        self.send_chunk(chunk);
    }

    fn send_chunk(&self, chunk: crate::stream::Chunk) {
        if chunk.text.is_empty() {
            return;
        }
        let ev = if chunk.append {
            AgentEvent::OutputAppend(chunk.text)
        } else {
            AgentEvent::Output(chunk.text)
        };
        self.emit(ev);
    }

    fn on_permission(&self, msg: &Value) {
        let jid = extract_request_id(msg);
        let params = &msg["params"];
        let options = params["options"].as_array().cloned().unwrap_or_default();

        // Always forward to daemon: rule engine and session policy (auto/bypass auto-approval) are evaluated there.
        let req = new_id("perm");
        let title = params
            .get("toolCall")
            .and_then(|tc| tc.get("title"))
            .and_then(|t| t.as_str())
            .unwrap_or("permission")
            .to_string();
        let detail = params
            .get("toolCall")
            .and_then(|tc| tc.get("rawInput"))
            .map_or_else(String::new, |v| v.to_string());
        self.perms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req.clone(), (jid, options));
        self.emit(AgentEvent::Permission(PermissionRequest {
            req,
            session: self.session_id.clone(),
            title,
            detail,
            risks: Vec::new(),
            note: None,
            once_only: false,
        }));
    }

    fn resolve(&self, req: &str, decision: Decision) -> Result<()> {
        let entry = self
            .perms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(req);
        let Some((jid, options)) = entry else {
            bail!("{}", tr!("未知的核准請求：{req}", req = req));
        };
        self.respond(&jid, decision_result(decision, &options));
        Ok(())
    }

    fn on_elicitation(&self, msg: &Value) {
        *self
            .dangling_question
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let jid = extract_request_id(msg);
        let params = &msg["params"];
        let list =
            crate::question::parse_acp_elicitations_with_companions(&self.session_id, params);
        if list.is_empty() {
            tracing::warn!(
                session = %self.session_id,
                params = %params,
                "ACP elicitation/create rejected: invalid or empty params"
            );
            self.respond_error(&jid, -32602, "invalid elicitation params");
            return;
        }
        let total = list.len();
        let shared_answers = Arc::new(Mutex::new(HashMap::new()));
        let mut q_map = self.questions.lock().unwrap_or_else(|e| e.into_inner());
        for field in list {
            let option_labels = field
                .question
                .options
                .iter()
                .map(|opt| opt.label.clone())
                .collect();
            let option_values = field
                .question
                .options
                .iter()
                .filter_map(|opt| opt.value.clone().map(|value| (opt.label.clone(), value)))
                .collect();
            q_map.insert(
                field.question.id.clone(),
                PendingAcpQuestion::Elicitation {
                    rpc_id: jid.clone(),
                    key: field.key,
                    companion_key: field.companion_key,
                    multi_select: field.question.multi_select,
                    total,
                    answers: Arc::clone(&shared_answers),
                    option_labels,
                    option_values,
                },
            );
            self.emit(AgentEvent::Question(field.question));
        }
    }

    fn resolve_question(&self, id: &str, answers: &[String]) -> Result<()> {
        let entry = self
            .questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        let Some(pending) = entry else {
            bail!("{}", tr!("未知的問題請求：{id}", id = id));
        };
        match pending {
            PendingAcpQuestion::Elicitation {
                rpc_id,
                key,
                companion_key,
                multi_select,
                total,
                answers: shared_answers,
                option_labels,
                option_values,
            } => {
                // An empty answer means the human skipped this field, which is normal for
                // companion fields such as "Other". Keep it as an omitted field instead of
                // declining the whole form; a real selection in another field still wins.
                let is_custom_companion = companion_key.is_some()
                    && !answers.is_empty()
                    && answers
                        .iter()
                        .all(|a| !option_labels.contains(a) && !option_values.contains_key(a));
                let (target_key, target_multi, submitted): (String, bool, Vec<String>) =
                    if let (true, Some(other_key)) = (is_custom_companion, companion_key) {
                        (other_key, false, answers.to_vec())
                    } else {
                        let mapped = answers
                            .iter()
                            .map(|answer| {
                                option_values
                                    .get(answer)
                                    .cloned()
                                    .unwrap_or_else(|| answer.clone())
                            })
                            .collect();
                        (key, multi_select, mapped)
                    };
                let mut map = shared_answers.lock().unwrap_or_else(|e| e.into_inner());
                map.insert(target_key, (target_multi, submitted));
                if map.len() < total {
                    return Ok(());
                }
                let entries: Vec<(String, bool, Vec<String>)> = map
                    .iter()
                    .map(|(k, (multi, ans))| (k.clone(), *multi, ans.clone()))
                    .collect();
                drop(map);

                let mut q_map = self.questions.lock().unwrap_or_else(|e| e.into_inner());
                q_map.retain(|_, v| match v {
                    PendingAcpQuestion::Elicitation { rpc_id: r, .. } => r != &rpc_id,
                });
                drop(q_map);

                self.respond(&rpc_id, elicitation_response(&entries));
            }
        }
        Ok(())
    }
}

/// Translates normalized [`Decision`] to ACP `outcome`.
fn decision_result(decision: Decision, options: &[Value]) -> Value {
    let wanted: &[&str] = match decision {
        Decision::Allow => &["allow_once", "allow_always"],
        Decision::AllowAlways => &["allow_always", "allow_once"],
        Decision::Deny => &["reject_once", "reject_always"],
    };
    let chosen = options
        .iter()
        .find(|o| wanted.contains(&o["kind"].as_str().unwrap_or("")))
        .or_else(|| options.first());

    match (decision, chosen) {
        (Decision::Deny, None) => json!({"outcome":{"outcome":"cancelled"}}),
        (_, Some(o)) => json!({"outcome":{"outcome":"selected","optionId": o["optionId"]}}),
        _ => json!({"outcome":{"outcome":"cancelled"}}),
    }
}

fn tool_name(update: &Value) -> String {
    update["title"]
        .as_str()
        .or_else(|| update["kind"].as_str())
        .or_else(|| update["toolCallId"].as_str())
        .unwrap_or("tool")
        .to_string()
}

/// Status of `tool_call_update`: `Some(true)` succeeded, `Some(false)` failed, `None` progress only.
fn tool_update_ok(update: &Value) -> Option<bool> {
    match update["status"].as_str().unwrap_or("") {
        "completed" => Some(true),
        "failed" => Some(false),
        _ => None,
    }
}

/// Extracts plain text from ACP `content` (`ToolCallContent::Content`) to avoid showing JSON envelopes in transcripts.
/// Falls back to `rawOutput` when no text content is available.
fn tool_result_text(update: &Value) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for item in update
        .get("content")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(t) = item
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
            .or_else(|| item.get("text").and_then(|t| t.as_str()))
            .filter(|t| !t.trim().is_empty())
        {
            parts.push(t);
        }
    }
    let text = if parts.is_empty() {
        match update.get("rawOutput") {
            Some(Value::Null) | None => return None,
            Some(v) => v.as_str().map_or_else(|| v.to_string(), str::to_string),
        }
    } else {
        parts.join("\n")
    };
    Some(truncate_chars(&text, 4000))
}

/// Truncates excessively long tool output to prevent transcripts and event logs from ballooning.
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// Whether error text indicates rate limiting / quota exhaustion (`RESOURCE_EXHAUSTED`, HTTP 429, `quota exceeded`, `rate limit`).
fn is_rate_limit_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.contains("resource_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
    {
        return true;
    }
    // Standalone `429` (surrounded by non-digits) to avoid matching `4290` etc.
    let b = lower.as_bytes();
    lower.match_indices("429").any(|(i, _)| {
        i.checked_sub(1)
            .and_then(|prev| b.get(prev))
            .is_none_or(|c| !c.is_ascii_digit())
            && b.get(i + 3).is_none_or(|c| !c.is_ascii_digit())
    })
}

/// Rate limit error -> "quota reached" `Quota` (no percentage, only `reached` flag); returns `None` for other errors.
fn rate_limit_quota(agent: &str, error_text: &str) -> Option<ertangle_core::Quota> {
    is_rate_limit_error(error_text).then(|| ertangle_core::Quota {
        agent: agent.to_string(),
        windows: Vec::new(),
        reached: true,
        warning: false,
        updated_ms: ertangle_core::now_millis(),
    })
}

/// After a successful turn: if previously rate-limited, emits recovered (`reached=false`) quota and clears flag; otherwise `None`.
fn recovered_quota(
    agent: &str,
    limited: &std::sync::atomic::AtomicBool,
) -> Option<ertangle_core::Quota> {
    limited
        .swap(false, Ordering::SeqCst)
        .then(|| ertangle_core::Quota {
            agent: agent.to_string(),
            windows: Vec::new(),
            reached: false,
            warning: false,
            updated_ms: ertangle_core::now_millis(),
        })
}

/// Safely extracts ID from a JSON-RPC message; returns safe fallback (`Value::Null`) if missing or null.
pub(crate) fn extract_request_id(msg: &Value) -> Value {
    match msg.get("id") {
        Some(id) if !id.is_null() => id.clone(),
        _ => Value::Null,
    }
}

fn reader_loop(conn: Arc<Conn>, stdout: impl BufRead) {
    for line in stdout.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg): Result<Value, _> = serde_json::from_str(&line) else {
            continue;
        };

        if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
            match msg.get("id") {
                Some(_) => match method {
                    "session/request_permission" => conn.on_permission(&msg),
                    "elicitation/create" => conn.on_elicitation(&msg),
                    _ => {
                        tracing::warn!(
                            session = %conn.session_id,
                            method,
                            "Unsupported ACP request method"
                        );
                        let id = extract_request_id(&msg);
                        conn.respond_error(&id, -32601, "not supported");
                    }
                },
                None if method == "session/update" => {
                    *conn.last_update.lock().unwrap_or_else(|e| e.into_inner()) =
                        std::time::Instant::now();
                    if conn.loading.load(Ordering::SeqCst) {
                        conn.note_replayed_cost(&msg);
                    } else {
                        conn.on_update(&msg);
                    }
                }
                None => {
                    tracing::debug!(
                        session = %conn.session_id,
                        method,
                        "Ignoring unknown ACP notification"
                    );
                }
            }
        } else if let Some(id) = msg.get("id").and_then(|v| v.as_i64()) {
            if let Some(s) = conn
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id)
            {
                // Ignore send result if the waiter already timed out and dropped.
                let _ = s.send(msg);
            }
        }
    }
    // Mark connection closed before draining pending callers so waiting `prompt()` threads
    // unblock immediately instead of hanging until PROMPT_TIMEOUT and firing stale stall warnings.
    conn.closed.store(true, Ordering::SeqCst);
    conn.flush_stream();
    conn.turns.lock().unwrap_or_else(|e| e.into_inner()).clear();
    conn.pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

struct AcpControl {
    conn: Arc<Conn>,
    child: Arc<Mutex<Child>>,
    /// Most recently reported `configOptions` (wrapped as `{"configOptions": [...]}`), used to validate and find configId during runtime switches.
    options: Mutex<Value>,
}

impl AcpControl {
    fn send_cancel_rpc(&self) -> Result<()> {
        let sid = self
            .conn
            .acp_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if sid.is_empty() {
            return Ok(());
        }
        self.conn.write(&json!({
            "jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}
        }))
    }
}

impl AgentControl for AcpControl {
    fn send_input(&self, text: &str) -> Result<()> {
        self.send_input_with(text, &[])
    }

    fn send_input_with(&self, text: &str, atts: &[ertangle_core::Attachment]) -> Result<()> {
        let first = self
            .conn
            .prompt_line
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .submit((text.to_string(), atts.to_vec()));
        // Queued behind the running turn; the thread below sends it when that turn ends.
        let Some(first) = first else {
            return Ok(());
        };
        let conn = self.conn.clone();
        std::thread::spawn(move || {
            drive_prompt_line(
                &conn.prompt_line,
                first,
                |(text, atts)| run_prompt(&conn, text, atts),
                |step| line_step(&conn, step),
            );
        });
        Ok(())
    }

    /// `session/set_config_option`; response includes complete `configOptions`, also updating the cache.
    fn set_config(&self, model: Option<&str>, effort: Option<&str>) -> Result<Option<String>> {
        let sid = self
            .conn
            .acp_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut applied = None;
        let mut jobs = Vec::new();
        {
            let opts = self.options.lock().unwrap_or_else(|e| e.into_inner());
            let mut effort = effort.map(str::to_string);
            if let Some(m) = model {
                let (m, suffix_effort) = split_model_effort(&opts, m);
                jobs.push(("model", pick_model_option(&opts, &m)?));
                if effort.is_none() && has_effort_option(&opts) {
                    effort = suffix_effort;
                }
            }
            if let Some(e) = effort {
                jobs.push(("effort", pick_effort_option(&opts, &e)?));
            }
        }
        for (what, (config_id, value)) in jobs {
            let r = self
                .conn
                .call(
                    "session/set_config_option",
                    json!({ "sessionId": sid, "configId": config_id, "value": value }),
                    CALL_TIMEOUT,
                )
                .with_context(|| tr!("設定 {what} `{value}` 失敗", what = what, value = value))?;
            if let Some(opts) = r.get("configOptions").filter(|co| co.is_array()) {
                *self.options.lock().unwrap_or_else(|e| e.into_inner()) =
                    json!({ "configOptions": opts });
            }
            if what == "model" {
                applied = Some(value);
            }
        }
        Ok(applied)
    }

    fn cancel(&self) -> Result<()> {
        self.conn
            .prompt_line
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
        self.send_cancel_rpc()
    }

    fn send_now(&self) -> Result<()> {
        let has_waiting = {
            let line = self
                .conn
                .prompt_line
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            line.running && !line.waiting.is_empty()
        };
        if !has_waiting {
            return Ok(());
        }
        self.send_cancel_rpc()
    }

    fn pid(&self) -> Option<u32> {
        Some(self.child.lock().unwrap_or_else(|e| e.into_inner()).id())
    }

    fn kill(&self) -> Result<()> {
        let pid = self.child.lock().unwrap_or_else(|e| e.into_inner()).id();
        // Terminate the process group or process, ignoring signal send errors.
        let _ = crate::signal_pgid(pid, "-KILL").or_else(|_| crate::signal_pid(pid, "-KILL"));
        self.child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill()
            .ok();
        Ok(())
    }

    fn sleep(&self) -> Result<()> {
        let pid = self.child.lock().unwrap_or_else(|e| e.into_inner()).id();
        crate::signal_pgid(pid, "-STOP").or_else(|_| crate::signal_pid(pid, "-STOP"))
    }

    fn wake(&self) -> Result<()> {
        let pid = self.child.lock().unwrap_or_else(|e| e.into_inner()).id();
        crate::signal_pgid(pid, "-CONT").or_else(|_| crate::signal_pid(pid, "-CONT"))
    }

    fn resolve_permission(&self, req: &str, decision: Decision) -> Result<()> {
        self.conn.resolve(req, decision)
    }

    fn resolve_question(&self, id: &str, answers: &[String]) -> Result<()> {
        self.conn.resolve_question(id, answers)
    }

    fn transport(&self) -> &'static str {
        "acp"
    }
}

/// Smallest context size whose sudden drop counts as a compaction.
const COMPACTION_MIN_TOKENS: u64 = 20_000;

/// Collaboration instructions placed in front of a prompt, for agents without a system prompt channel.
#[derive(Default)]
struct CollabPrefix {
    text: String,
    /// The next prompt should carry the instructions.
    due: bool,
    sent: bool,
    /// Largest context seen since the last compaction.
    peak_ctx: u64,
}

impl CollabPrefix {
    fn new(text: Option<&str>) -> Self {
        let text = text.unwrap_or_default().trim_end().to_string();
        Self {
            due: !text.is_empty(),
            text,
            ..Self::default()
        }
    }

    /// Returns the prompt to send, with the instructions in front when they are due.
    fn apply(&mut self, prompt: &str) -> String {
        // A repeat waits for the next ordinary prompt: a slash command only works at the start.
        let wait = self.sent && prompt.trim_start().starts_with('/');
        if !self.due || wait {
            return prompt.to_string();
        }
        self.due = false;
        self.sent = true;
        format!("{}\n\n{prompt}", self.text)
    }

    /// Context that shrinks to less than half means the agent compacted the conversation, which may
    /// have dropped the instructions.
    fn note_context(&mut self, used: u64) {
        if used == 0 {
            return;
        }
        if self.peak_ctx >= COMPACTION_MIN_TOKENS && used < self.peak_ctx / 2 {
            self.due = !self.text.is_empty();
            self.peak_ctx = used;
        } else {
            self.peak_ctx = self.peak_ctx.max(used);
        }
    }
}

/// Differences below this are rounding, not spending.
const USD_EPSILON: f64 = 1e-6;

/// ACP reports `cost.amount` as the running total of the whole session, so adding up the reports
/// would count earlier turns again. This keeps the last total and yields what each report adds.
#[derive(Debug, Default)]
struct CostMeter {
    /// Last total the agent reported to this connection.
    last: Option<f64>,
    /// USD recorded before this connection, for a resumed session.
    prior: f64,
    /// Total the agent reported to the previous connection; 0 when unknown.
    prior_reported: f64,
}

impl CostMeter {
    fn new(prior: f64, prior_reported: f64) -> Self {
        Self {
            last: None,
            prior,
            prior_reported,
        }
    }

    /// Records a total that is already accounted for.
    fn set_baseline(&mut self, total: f64) {
        if total > 0.0 {
            self.last = Some(total);
        }
    }

    /// Returns what `total` adds to the previous report; 0 means the report has no cost.
    ///
    /// A total below the previous one means that the agent restarted its counter. The same rule
    /// applies to the first report after a resume, because agents differ in whether they restore
    /// the total of the earlier process. A session with USD but no recorded report was written
    /// by a version that summed the reports, so its first report only sets the baseline.
    fn increment(&mut self, total: f64) -> f64 {
        if total <= 0.0 {
            return 0.0;
        }
        let base = self.last.replace(total).unwrap_or({
            if self.prior_reported > 0.0 {
                self.prior_reported
            } else if self.prior > 0.0 {
                total
            } else {
                0.0
            }
        });
        if total + USD_EPSILON < base {
            total
        } else {
            (total - base).max(0.0)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct AcpUsage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    /// Total cost of the session as the agent reported it (see [`CostMeter`]); 0 when absent.
    usd: f64,
}

/// Extracts explicit token and cost usage from an ACP `usage_update` or
/// `session/prompt` result object, if any usage or cost fields are present.
fn extract_acp_usage(val: &Value) -> Option<AcpUsage> {
    let usage = val.get("usage").unwrap_or(val);
    let first_u64 = |keys: &[&str]| keys.iter().find_map(|k| usage.get(*k)?.as_u64());
    let input_opt = first_u64(&["inputTokens", "input_tokens"]);
    let cache_read_opt = first_u64(&[
        "cachedReadTokens",
        "cached_read_tokens",
        "cache_read_input_tokens",
    ]);
    let cache_write_opt = first_u64(&[
        "cachedWriteTokens",
        "cached_write_tokens",
        "cache_creation_input_tokens",
    ]);
    let output_opt = first_u64(&["outputTokens", "output_tokens"]);
    // `currency` may be another currency or a unit such as "credits", which must not count as USD.
    let cost_obj = val.get("cost").filter(|c| {
        c.get("currency")
            .and_then(Value::as_str)
            .is_none_or(|unit| unit.eq_ignore_ascii_case("usd"))
    });
    let usd = cost_obj
        .and_then(|c| c.get("amount").or_else(|| c.get("usd")))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);

    let has_usage = val.get("usage").is_some()
        || [input_opt, cache_read_opt, cache_write_opt, output_opt]
            .into_iter()
            .any(|opt| opt.is_some());
    if !has_usage && cost_obj.is_none() {
        return None;
    }
    let (cache_read, cache_write) = (cache_read_opt.unwrap_or(0), cache_write_opt.unwrap_or(0));
    let total_input = input_opt
        .unwrap_or(0)
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    let output = output_opt.unwrap_or(0);
    if total_input == 0 && output == 0 && usd == 0.0 {
        return None;
    }
    Some(AcpUsage {
        input_tokens: total_input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        usd,
    })
}

/// Runs one prompt turn, reporting a non-limit failure on the transcript instead of dropping
/// it silently. A usage limit is returned for [`drive_prompt_line`] to report after the Idle.
fn run_prompt(conn: &Arc<Conn>, text: &str, atts: &[ertangle_core::Attachment]) -> TurnEnd {
    let res = conn.prompt(text, atts);
    if conn.closed.load(Ordering::SeqCst) {
        if let Err(e) = &res {
            tracing::debug!("ACP prompt 中斷 (處理程序已結束)：{e}");
        }
        return TurnEnd::Closed;
    }
    let end = match res {
        Ok(()) => TurnEnd::Done,
        Err(e) => {
            tracing::warn!("ACP prompt 失敗：{e}");
            let err = e.to_string();
            conn.report_rate_limit(&err);
            if ertangle_core::looks_like_limit(&err) {
                TurnEnd::Limited(err)
            } else {
                // Otherwise the failure is only in the daemon log and the turn looks silently dropped.
                let note = tr!("ACP prompt 失敗：{err}", err = err);
                conn.emit(AgentEvent::Output(format!("⚠ {note}\n")));
                conn.emit(AgentEvent::Note(note));
                TurnEnd::Failed
            }
        }
    };
    conn.refresh_quota_async();
    end
}

/// Turns a send-loop step into session events.
fn line_step(conn: &Conn, step: LineStep) {
    match step {
        LineStep::Taken(text) => conn.emit(AgentEvent::PromptTaken {
            text,
            new_turn: false,
        }),
        LineStep::NextTurn(text) => conn.emit(AgentEvent::PromptTaken {
            text,
            new_turn: true,
        }),
        LineStep::Idle => conn.emit(AgentEvent::Status(SessionStatus::Idle)),
        LineStep::Limited(detail) => conn.emit(AgentEvent::Limited(detail)),
        LineStep::Dropped(n) => {
            let note = tr!(
                "{n} 則排隊中的訊息未送出 (已中斷或達到用量上限)，需要的話請重新送出",
                n = n
            );
            conn.emit(AgentEvent::Output(format!("⚠ {note}\n")));
            conn.emit(AgentEvent::Note(note));
        }
    }
}

/// ACP prompt blocks: text (including inlined text files); adds image blocks if agent supports images, otherwise describes images as a text line.
fn prompt_blocks(text: &str, atts: &[ertangle_core::Attachment], image_ok: bool) -> Value {
    let mut blocks =
        vec![json!({ "type": "text", "text": ertangle_core::compose_text(text, atts, !image_ok) })];
    if image_ok {
        for a in atts.iter().filter(|a| a.is_image()) {
            if let Some(data) = &a.data {
                blocks.push(json!({ "type": "image", "data": data, "mimeType": a.mime }));
            }
        }
    }
    Value::Array(blocks)
}

/// Returns true when `session/new` / `session/load` `configOptions` includes a model selector.
fn has_model_option(new: &Value) -> bool {
    new["configOptions"].as_array().is_some_and(|opts| {
        opts.iter()
            .any(|o| o["category"] == "model" || o["id"] == "model")
    })
}

/// Returns true when `session/new` / `session/load` `configOptions` includes an effort selector.
fn has_effort_option(new: &Value) -> bool {
    let is_effort = |s: &str| {
        let s = s.to_ascii_lowercase();
        s.contains("effort") || s.contains("reasoning") || s.contains("thought")
    };
    new["configOptions"].as_array().is_some_and(|opts| {
        opts.iter().any(|o| {
            is_effort(o["id"].as_str().unwrap_or(""))
                || is_effort(o["category"].as_str().unwrap_or(""))
        })
    })
}

/// Values of a select option; options may be flat `[{value,name}]` or grouped `[{options:[...]}]`.
fn option_values(opt: &Value) -> Vec<String> {
    let mut values = Vec::new();
    for o in opt["options"].as_array().into_iter().flatten() {
        if let Some(v) = o["value"].as_str() {
            values.push(v.to_string());
        }
        for g in o["options"].as_array().into_iter().flatten() {
            if let Some(v) = g["value"].as_str() {
                values.push(v.to_string());
            }
        }
    }
    values
}

/// Effort suffixes that `agy models` appends to model ids (`claude-sonnet-5-5-high`).
const EFFORT_SUFFIXES: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Splits a `<model>-<effort>` id into the bare model and its effort.
///
/// `agy models` lists combined ids, while ACP `configOptions` offers the bare model and a separate
/// effort option, so a combined id copied from the CLI would otherwise be rejected as unknown.
/// Returns `(wanted, None)` unchanged when `wanted` is itself offered or does not match.
fn split_model_effort(new: &Value, wanted: &str) -> (String, Option<String>) {
    let values = new["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["category"] == "model" || o["id"] == "model")
        .map(option_values)
        .unwrap_or_default();
    if values.iter().any(|v| v == wanted) {
        return (wanted.to_string(), None);
    }
    match wanted.rsplit_once('-') {
        Some((base, suffix))
            if EFFORT_SUFFIXES.contains(&suffix) && values.iter().any(|v| v == base) =>
        {
            (base.to_string(), Some(suffix.to_string()))
        }
        _ => (wanted.to_string(), None),
    }
}

/// Finds model option from `session/new` response `configOptions` and validates `wanted`.
/// Returns `(configId, value)`; returns a clear error if the agent reported no model options or the value is not in the list.
fn pick_model_option(new: &Value, wanted: &str) -> Result<(String, String)> {
    let opts = new["configOptions"].as_array().cloned().unwrap_or_default();
    let opt = opts
        .iter()
        .find(|o| o["category"] == "model" || o["id"] == "model")
        .ok_or_else(|| {
            anyhow!(tr!(
                "此 agent 沒有回報可選的 model (configOptions 無 model 項)"
            ))
        })?;
    let id = opt["id"].as_str().unwrap_or("model").to_string();
    let values = option_values(opt);
    if !values.is_empty() && !values.iter().any(|v| v == wanted) {
        bail!(
            "{}",
            tr!(
                "未知的 model `{wanted}`；可用：{list}",
                wanted = wanted,
                list = values.join(", ")
            )
        );
    }
    Ok((id, wanted.to_string()))
}

/// Finds reasoning effort option from `session/new` `configOptions` (id or category containing effort/reasoning/thought).
fn pick_effort_option(new: &Value, wanted: &str) -> Result<(String, String)> {
    let opts = new["configOptions"].as_array().cloned().unwrap_or_default();
    let is_effort = |s: &str| {
        let s = s.to_ascii_lowercase();
        s.contains("effort") || s.contains("reasoning") || s.contains("thought")
    };
    let opt = opts
        .iter()
        .find(|o| {
            is_effort(o["id"].as_str().unwrap_or(""))
                || is_effort(o["category"].as_str().unwrap_or(""))
        })
        .ok_or_else(|| {
            anyhow!(tr!(
                "此 agent 沒有回報可設定的 effort (configOptions 無相關項)"
            ))
        })?;
    let id = opt["id"].as_str().unwrap_or("effort").to_string();
    let values: Vec<String> = opt["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["value"].as_str().map(str::to_string))
        .collect();
    if !values.is_empty() && !values.iter().any(|v| v == wanted) {
        bail!(
            "{}",
            tr!(
                "effort `{wanted}` 不在可用清單：{list}",
                wanted = wanted,
                list = values.join(", ")
            )
        );
    }
    Ok((id, wanted.to_string()))
}

/// Extra CLI flags passed to `copilot --acp` on fresh session startup.
///
/// Copilot CLI rejects `--model auto` unless `--reasoning-effort none` is also set
/// (it otherwise applies a default reasoning effort and fails `session/new`).
fn copilot_cli_args(spec: &SessionSpec) -> Vec<String> {
    if spec.kind != ertangle_core::AgentKind::Copilot || spec.resume.is_some() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(m) = &spec.model {
        out.push("--model".to_string());
        out.push(m.clone());
    }
    if spec.model.as_deref() == Some("auto") {
        out.push("--reasoning-effort".to_string());
        out.push("none".to_string());
    } else if let Some(e) = &spec.effort {
        out.push("--reasoning-effort".to_string());
        out.push(e.clone());
    }
    out
}

/// Env var OpenCode reads as an inline JSON config layer on top of its config files.
const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// `mcpServers` sent in ACP `session/new` / `session/load`.
///
/// OpenCode gets an empty list: dynamically registered ACP MCP servers are dropped when
/// OpenCode evicts idle location services and never come back, so `ertangle` is injected
/// through [`OPENCODE_CONFIG_ENV`] instead (see [`opencode_env_config`]). Listing it here
/// as well would spawn a duplicate `ertangle mcp` child.
fn acp_mcp_servers(spec: &SessionSpec) -> Value {
    if matches!(spec.kind, ertangle_core::AgentKind::OpenCode) {
        return json!([]);
    }
    match &spec.mcp_exe {
        Some(exe) => json!([{
            "name": "ertangle",
            "command": exe.to_string_lossy(),
            "args": spec.mcp_args(),
            "env": []
        }]),
        None => json!([]),
    }
}

/// Value for [`OPENCODE_CONFIG_ENV`] on an OpenCode session with an MCP executable, or `None`.
///
/// The pre-existing value is taken from `spec.env` (last entry wins) or else the inherited
/// process env, so user overrides survive. Config files under `~/.config/opencode/` are
/// merged by OpenCode itself and never touched here.
fn opencode_env_config(spec: &SessionSpec) -> Option<String> {
    if !matches!(spec.kind, ertangle_core::AgentKind::OpenCode) {
        return None;
    }
    let exe = spec.mcp_exe.as_ref()?;
    let existing = spec
        .env
        .iter()
        .rev()
        .find(|(k, _)| k == OPENCODE_CONFIG_ENV)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(OPENCODE_CONFIG_ENV).ok());
    let mut command = vec![exe.to_string_lossy().into_owned()];
    command.extend(spec.mcp_args());
    Some(opencode_config_content(existing.as_deref(), command))
}

/// Deep-merges an `mcp.servers.ertangle` local server entry into an OpenCode JSON config.
///
/// An unparsable or non-object `existing` value is replaced, because OpenCode would reject
/// it anyway and losing the `ertangle` server is worse.
fn opencode_config_content(existing: Option<&str>, command: Vec<String>) -> String {
    let mut base = existing
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let overlay = json!({
        "mcp": {
            "servers": {
                "ertangle": {
                    "type": "local",
                    "command": command,
                    "enabled": true
                }
            }
        }
    });
    merge_json(&mut base, overlay);
    base.to_string()
}

/// Recursively merges `overlay` into `base`; objects merge key by key, anything else is replaced.
fn merge_json(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(slot) => merge_json(slot, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

pub fn start(spec: SessionSpec, tx: Sender<AgentEvent>) -> Result<Box<dyn AgentControl>> {
    let (default_prog, args) = spec
        .kind
        .acp_command()
        .with_context(|| tr!("此 agent 不支援原生結構化協定"))?;
    let prog = match spec.bin.as_deref() {
        Some(b) => crate::which(b).with_context(|| tr!("找不到指定的執行檔 `{b}`", b = b))?,
        None => crate::which(default_prog)
            .with_context(|| tr!("找不到 `{prog}`", prog = default_prog))?,
    };

    let mut raw_args: Vec<String> = args.into_iter().map(str::to_string).collect();
    raw_args.extend(copilot_cli_args(&spec));
    raw_args.extend(spec.args.iter().cloned());
    let (wrapped_prog, wrapped_args) = crate::sandbox::maybe_wrap_command(
        &prog.to_string_lossy(),
        raw_args,
        spec.outer_sandbox.as_ref(),
    )?;
    let mut cmd = Command::new(&wrapped_prog);
    cmd.args(&wrapped_args)
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for k in crate::env_removals(&spec.kind) {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    if let Some(content) = opencode_env_config(&spec) {
        cmd.env(OPENCODE_CONFIG_ENV, content);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| tr!("無法啟動 `{prog} acp`", prog = prog.display()))?;

    let stdin = child.stdin.take().with_context(|| tr!("取得 stdin 失敗"))?;
    let stderr_tail = child.stderr.take().map(crate::stderr::StderrTail::spawn);
    let stdout = child
        .stdout
        .take()
        .with_context(|| tr!("取得 stdout 失敗"))?;

    let quota_prog = if matches!(
        spec.kind,
        ertangle_core::AgentKind::Antigravity | ertangle_core::AgentKind::Copilot
    ) {
        Some((spec.kind.clone(), prog.clone(), spec.env.clone()))
    } else {
        None
    };

    let (stream_poke, stream_rx) = mpsc::channel();
    let conn = Arc::new(Conn {
        agent: spec.kind.id().to_string(),
        limited: std::sync::atomic::AtomicBool::new(false),
        quota_prog,
        quota_refreshing: std::sync::atomic::AtomicBool::new(false),
        session_id: spec.id.clone(),
        acp_session: Mutex::new(String::new()),
        stdin: Mutex::new(stdin),
        next_id: AtomicI64::new(1),
        pending: Mutex::new(HashMap::new()),
        perms: Mutex::new(HashMap::new()),
        questions: Mutex::new(HashMap::new()),
        dangling_question: Mutex::new(None),
        stream: Mutex::new(StreamBuf::default()),
        stream_poke,
        collab: Mutex::new(CollabPrefix::new(
            spec.system_append
                .as_deref()
                .filter(|_| !spec.instructions_via_mcp()),
        )),
        image_ok: std::sync::atomic::AtomicBool::new(false),
        loading: std::sync::atomic::AtomicBool::new(false),
        last_update: Mutex::new(std::time::Instant::now()),
        turns: Mutex::new(TurnTracker::default()),
        prompt_line: Mutex::new(PromptLine::default()),
        closed: std::sync::atomic::AtomicBool::new(false),
        cost: Mutex::new(ertangle_core::Cost {
            reported_usd: spec.prior_reported_usd,
            ..ertangle_core::Cost::default()
        }),
        cost_meter: Mutex::new(CostMeter::new(spec.prior_usd, spec.prior_reported_usd)),
        last_ctx_used: Mutex::new(None),
        has_explicit_usage: AtomicBool::new(false),
        ever_reported_explicit_usage: AtomicBool::new(false),
        turn_ctx_fallback: Mutex::new(ertangle_core::Cost::default()),
        tx: tx.clone(),
    });

    {
        let weak = Arc::downgrade(&conn);
        std::thread::spawn(move || {
            // Exits once the connection is dropped (session ended).
            loop {
                std::thread::sleep(STALL_POLL);
                let Some(c) = weak.upgrade() else { return };
                c.check_stall(Instant::now());
            }
        });
    }

    {
        let weak = Arc::downgrade(&conn);
        std::thread::spawn(move || {
            // Flush trailing partial lines after 250ms of stream silence so internal
            // background-task turns without `conn.prompt()` don't leak into the next prompt.
            while stream_rx.recv().is_ok() {
                loop {
                    match stream_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(()) => continue,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(c) = weak.upgrade() {
                                c.idle_flush_stream();
                            }
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        });
    }

    {
        let conn = conn.clone();
        std::thread::spawn(move || reader_loop(conn, BufReader::new(stdout)));
    }

    let child = Arc::new(Mutex::new(child));
    {
        let child = child.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            // Poll with try_wait (rather than blocking wait) to avoid holding the lock indefinitely, which would deadlock `kill()`.
            let code = loop {
                let status = {
                    let mut c = child.lock().unwrap_or_else(|e| e.into_inner());
                    c.try_wait()
                };
                match status {
                    Ok(Some(s)) => break s.code(),
                    Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                    Err(_) => break None,
                }
            };
            if let Some(t) = &stderr_tail {
                t.report_exit(code, &tx);
            }
            // Ignore exit event if the receiver is already closed.
            let _ = tx.send(AgentEvent::Exited(code));
        });
    }

    // Handshake.
    let init = conn.call(
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientInfo": {
                "name": "ertangle",
                "version": env!("CARGO_PKG_VERSION")
            },
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "elicitation": { "form": {} }
            }
        }),
        CALL_TIMEOUT,
    )?;
    tracing::debug!("ACP initialize: {init}");
    conn.image_ok.store(
        init.get("agentCapabilities")
            .and_then(|ac| ac.get("promptCapabilities"))
            .and_then(|pc| pc.get("image"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        Ordering::SeqCst,
    );

    let mcp_servers = acp_mcp_servers(&spec);
    // Only agents declaring `loadSession` can be reconnected later.
    let can_load = init
        .get("agentCapabilities")
        .and_then(|ac| ac.get("loadSession"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let (sid, new) = match &spec.resume {
        Some(id) => {
            if !can_load {
                bail!(
                    "{}",
                    tr!(
                        "{kind} 沒有宣告 loadSession，無法接續對話",
                        kind = spec.kind
                    )
                );
            }
            conn.loading.store(true, Ordering::SeqCst);
            let loaded = conn.call(
                "session/load",
                json!({ "sessionId": id, "cwd": spec.cwd.to_string_lossy(), "mcpServers": mcp_servers }),
                LOAD_TIMEOUT,
            );
            // Some ACP agents (e.g. agy) stream `session/load` replay updates after returning the response.
            // Keep discarding until the replay goes quiet; otherwise it lands after the initial prompt
            // and buries the user's message under the old conversation.
            *conn.last_update.lock().unwrap_or_else(|e| e.into_inner()) = std::time::Instant::now();
            wait_until_quiet(
                || *conn.last_update.lock().unwrap_or_else(|e| e.into_inner()),
                REPLAY_QUIET,
                REPLAY_MAX_WAIT,
            );
            conn.loading.store(false, Ordering::SeqCst);
            // Flush buffer after replay ends; ignore if empty.
            let _ = conn
                .stream
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .flush();
            (id.clone(), loaded?)
        }
        None => {
            let new = conn.call(
                "session/new",
                json!({ "cwd": spec.cwd.to_string_lossy(), "mcpServers": mcp_servers }),
                CALL_TIMEOUT,
            )?;
            let sid = new
                .get("sessionId")
                .and_then(|v| v.as_str())
                .with_context(|| tr!("`session/new` 未回傳 sessionId"))?
                .to_string();
            (sid, new)
        }
    };
    *conn.acp_session.lock().unwrap_or_else(|e| e.into_inner()) = sid.clone();
    if can_load {
        // Ignore event send if the receiver is already closed.
        let _ = tx.send(AgentEvent::NativeId(sid.clone()));
    }
    // When resuming, model/effort already exist in agent conversation; do not reset if response lacks configOptions.
    let has_options =
        spec.resume.is_none() || new.get("configOptions").is_some_and(|co| co.is_array());
    let is_copilot = spec.kind == ertangle_core::AgentKind::Copilot;
    let mut effort = spec.effort.clone();
    if let Some(wanted) = spec.model.as_ref().filter(|_| has_options) {
        if !is_copilot || has_model_option(&new) {
            let (wanted, suffix_effort) = split_model_effort(&new, wanted);
            if effort.is_none() && has_effort_option(&new) {
                effort = suffix_effort;
            }
            let (config_id, value) = pick_model_option(&new, &wanted)?;
            conn.call(
                "session/set_config_option",
                json!({ "sessionId": sid, "configId": config_id, "value": value }),
                CALL_TIMEOUT,
            )
            .with_context(|| tr!("設定 model `{value}` 失敗", value = value))?;
            // Ignore event send if the receiver is already closed.
            let _ = tx.send(AgentEvent::Model(value));
        } else if spec.resume.is_none() {
            // Copilot received `--model` on the CLI when configOptions omitted `model`.
            let _ = tx.send(AgentEvent::Model(wanted.clone()));
        }
    }
    if let Some(e) = effort.as_ref().filter(|_| has_options) {
        if !is_copilot || has_effort_option(&new) {
            let (config_id, value) = pick_effort_option(&new, e)?;
            conn.call(
                "session/set_config_option",
                json!({ "sessionId": sid, "configId": config_id, "value": value }),
                CALL_TIMEOUT,
            )
            .with_context(|| tr!("設定 effort `{value}` 失敗", value = value))?;
        }
    }
    let has_initial_prompt = spec
        .initial_prompt
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty());
    // Ignore event send if the receiver is already closed.
    let _ = tx.send(AgentEvent::Status(if has_initial_prompt {
        SessionStatus::Busy
    } else {
        SessionStatus::Idle
    }));
    conn.refresh_quota_async();

    let control = AcpControl {
        conn,
        child,
        options: Mutex::new(
            json!({ "configOptions": new.get("configOptions").cloned().unwrap_or(Value::Null) }),
        ),
    };

    if let Some(p) = &spec.initial_prompt {
        control.send_input_with(p, &spec.initial_attachments)?;
    }

    Ok(Box::new(control))
}

/// Blocks until `last_activity()` is at least `quiet` old, or `max` has elapsed in total.
fn wait_until_quiet(
    last_activity: impl Fn() -> std::time::Instant,
    quiet: Duration,
    max: Duration,
) {
    let start = std::time::Instant::now();
    loop {
        let idle = last_activity().elapsed();
        let waited = start.elapsed();
        if idle >= quiet || waited >= max {
            return;
        }
        std::thread::sleep((quiet - idle).min(max - waited));
    }
}

#[cfg(test)]
mod turn_tracker_tests {
    use super::*;

    const T: Duration = Duration::from_secs(180);

    #[test]
    fn idle_only_after_last_concurrent_turn_ends() {
        let mut t = TurnTracker::default();
        let now = Instant::now();
        t.begin(now);
        t.begin(now);
        assert_eq!(
            t.end(),
            None,
            "second turn finishing early must not report Idle"
        );
        assert_eq!(t.end(), Some(false));
    }

    #[test]
    fn end_without_begin_does_not_underflow() {
        let mut t = TurnTracker::default();
        assert_eq!(t.end(), Some(false));
    }

    #[test]
    fn no_stall_when_no_turn_running() {
        let mut t = TurnTracker::default();
        let now = Instant::now();
        assert_eq!(t.stalled(now + T * 2, now, T), None);
    }

    #[test]
    fn warns_once_per_quiet_period_and_rearms_after_activity() {
        let mut t = TurnTracker::default();
        let start = Instant::now();
        t.begin(start);
        assert_eq!(t.stalled(start + T / 2, start, T), None);
        assert_eq!(t.stalled(start + T, start, T), Some(T));
        assert_eq!(t.stalled(start + T * 2, start, T), None, "already warned");
        let activity = start + T * 3;
        assert_eq!(t.stalled(activity + T, activity, T), Some(T));
        assert_eq!(t.end(), Some(true), "warning must be cleared on Idle");
    }

    #[test]
    fn quiet_period_counts_from_turn_start_not_stale_update() {
        let mut t = TurnTracker::default();
        let old_update = Instant::now();
        let start = old_update + T * 5;
        t.begin(start);
        assert_eq!(t.stalled(start + T / 2, old_update, T), None);
    }
}

#[cfg(test)]
mod replay_wait_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn returns_once_activity_goes_quiet() {
        let start = Instant::now();
        // Activity keeps arriving for the first 150ms, then stops.
        let last = || {
            let now = Instant::now();
            if now.duration_since(start) < Duration::from_millis(150) {
                now
            } else {
                start + Duration::from_millis(150)
            }
        };
        wait_until_quiet(last, Duration::from_millis(100), Duration::from_secs(5));
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(250),
            "returned too early: {took:?}"
        );
        assert!(took < Duration::from_secs(2), "waited too long: {took:?}");
    }

    #[test]
    fn gives_up_after_max_wait_when_activity_never_stops() {
        let start = Instant::now();
        wait_until_quiet(
            Instant::now,
            Duration::from_millis(100),
            Duration::from_millis(200),
        );
        let took = start.elapsed();
        assert!(
            took >= Duration::from_millis(200),
            "returned too early: {took:?}"
        );
        assert!(took < Duration::from_secs(2), "waited too long: {took:?}");
    }

    #[test]
    fn returns_immediately_when_already_quiet() {
        let past = Instant::now() - Duration::from_secs(1);
        let start = Instant::now();
        wait_until_quiet(|| past, Duration::from_millis(100), Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_millis(50));
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    #[test]
    fn elicitation_content_uses_scalar_for_single_select() {
        let entries = vec![
            ("strategy".to_string(), false, vec!["balanced".to_string()]),
            (
                "tags".to_string(),
                true,
                vec!["api".to_string(), "ui".to_string()],
            ),
        ];
        assert_eq!(
            elicitation_accept_content(&entries),
            json!({ "strategy": "balanced", "tags": ["api", "ui"] })
        );
        assert_eq!(
            elicitation_accept_content(&[("custom".to_string(), false, Vec::new())]),
            json!({ "custom": [] })
        );
    }

    #[test]
    fn elicitation_response_keeps_selection_when_other_field_is_skipped() {
        let entries = vec![
            ("A1".to_string(), false, vec!["Postgres".to_string()]),
            ("A2".to_string(), false, Vec::new()),
        ];
        assert_eq!(
            elicitation_response(&entries),
            json!({ "action": "accept", "content": { "A1": "Postgres" } })
        );
        assert_eq!(
            elicitation_response(&[("A2".to_string(), false, Vec::new())]),
            json!({ "action": "decline" })
        );
    }

    pub(super) fn test_conn() -> (Conn, mpsc::Receiver<AgentEvent>, Child) {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn cat");
        let child_stdin = child.stdin.take().expect("child stdin");
        let (tx, rx) = mpsc::channel();
        let (poke_tx, _) = mpsc::channel();
        let conn = Conn {
            agent: "antigravity".into(),
            limited: std::sync::atomic::AtomicBool::new(false),
            quota_prog: None,
            quota_refreshing: std::sync::atomic::AtomicBool::new(false),
            session_id: "ses_test".into(),
            acp_session: Mutex::new("acp_1".into()),
            stdin: Mutex::new(child_stdin),
            next_id: AtomicI64::new(1),
            pending: Mutex::new(HashMap::new()),
            perms: Mutex::new(HashMap::new()),
            questions: Mutex::new(HashMap::new()),
            dangling_question: Mutex::new(None),
            stream: Mutex::new(StreamBuf::default()),
            stream_poke: poke_tx,
            collab: Mutex::new(CollabPrefix::default()),
            image_ok: std::sync::atomic::AtomicBool::new(false),
            loading: std::sync::atomic::AtomicBool::new(false),
            last_update: Mutex::new(Instant::now()),
            turns: Mutex::new(TurnTracker::default()),
            prompt_line: Mutex::new(PromptLine::default()),
            closed: std::sync::atomic::AtomicBool::new(false),
            cost: Mutex::new(ertangle_core::Cost::default()),
            cost_meter: Mutex::new(CostMeter::default()),
            last_ctx_used: Mutex::new(None),
            has_explicit_usage: AtomicBool::new(false),
            ever_reported_explicit_usage: AtomicBool::new(false),
            turn_ctx_fallback: Mutex::new(ertangle_core::Cost::default()),
            tx,
        };
        (conn, rx, child)
    }

    #[test]
    fn reader_loop_eof_unblocks_pending_calls_and_disables_stall_watchdog() {
        let (conn, rx, mut child) = super::model_tests::test_conn();
        let conn = Arc::new(conn);
        let now = Instant::now();
        conn.turns.lock().unwrap().begin(now);
        let (pend_tx, pend_rx) = mpsc::channel();
        conn.pending.lock().unwrap().insert(42, pend_tx);

        // Empty reader triggers immediate EOF in reader_loop.
        reader_loop(conn.clone(), std::io::Cursor::new(Vec::<u8>::new()));

        assert!(conn.closed.load(Ordering::SeqCst));
        assert!(
            matches!(pend_rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)),
            "pending RPC waiter must unblock immediately on EOF"
        );
        // Stall check long after STALL_AFTER must not emit any warning on a closed connection.
        conn.check_stall(now + STALL_AFTER + Duration::from_secs(60));
        assert!(
            rx.try_recv().is_err(),
            "closed connection must not emit stall warning or duplicate Exited(None)"
        );
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn tool_call_ask_question_does_not_emit_duplicate_question_event() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "title": "ask_question",
                    "rawInput": {
                        "question": "Which DB?",
                        "options": [{"label": "Postgres"}, {"label": "Redis"}]
                    }
                }
            }
        }));

        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Question(_))),
            "tool_call must not emit AgentEvent::Question in ACP"
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolCall { name, .. } if name == "ask_question")));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn dangling_native_ask_question_warns_after_grace_period_and_clears_on_finish() {
        assert!(is_native_acp_question_tool("Run ask_question"));
        assert!(is_native_acp_question_tool("ask_question"));
        assert!(!is_native_acp_question_tool("ertangle_question"));
        assert!(!is_native_acp_question_tool(
            "mcp__ertangle__ertangle_question"
        ));

        let (conn, rx, mut child) = super::model_tests::test_conn();
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "title": "Run ask_question",
                    "rawInput": {"questions": [{"question": "Q1?"}]}
                }
            }
        }));
        let _ = rx.try_iter().count();

        let later = Instant::now() + DANGLING_QUESTION_AFTER + Duration::from_secs(1);
        conn.check_stall(later);
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::Note(n) if n.contains("elicitation/create"))),
            "expected dangling question warning, got {events:?}"
        );

        // Warning fires at most once per dangling tool call.
        conn.check_stall(later + Duration::from_secs(5));
        assert!(rx.try_recv().is_err());

        // Completing the tool clears dangling state.
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "title": "Run ask_question",
                    "status": "failed"
                }
            }
        }));
        assert!(conn.dangling_question.lock().unwrap().is_none());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn elicitation_routes_custom_answer_to_companion_other_field() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        conn.on_elicitation(&json!({
            "id": 7,
            "params": {
                "mode": "form",
                "message": "Pick a database",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "A1": {
                            "type": "string",
                            "title": "Database",
                            "oneOf": [
                                {"const": "1", "title": "Postgres"},
                                {"const": "2", "title": "Redis"}
                            ]
                        },
                        "A2": {
                            "type": "string",
                            "title": "Other (please specify)"
                        }
                    }
                }
            }
        }));

        let emitted: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                AgentEvent::Question(q) => Some(q),
                _ => None,
            })
            .collect();
        assert_eq!(emitted.len(), 1, "companion Other field must be folded");
        let qid = emitted.first().map(|q| q.id.clone()).unwrap_or_default();
        assert!(conn.resolve_question(&qid, &["SQLite".to_string()]).is_ok());
        assert!(conn
            .questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty());
        drop(conn);
        let mut out = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        }
        let _ = child.wait();
        let line: Value = serde_json::from_str(out.trim()).expect("valid json-rpc response");
        assert_eq!(line["id"], 7);
        assert_eq!(
            line["result"],
            json!({ "action": "accept", "content": { "A2": "SQLite" } })
        );
    }

    #[test]
    fn extracts_request_id_with_safe_fallback() {
        assert_eq!(extract_request_id(&json!({"id": 123})), json!(123));
        assert_eq!(extract_request_id(&json!({"id": "req-1"})), json!("req-1"));
        assert_eq!(extract_request_id(&json!({"id": null})), Value::Null);
        assert_eq!(
            extract_request_id(&json!({"method": "session/update"})),
            Value::Null
        );
        assert_eq!(extract_request_id(&json!(42)), Value::Null);
        assert_eq!(extract_request_id(&json!([])), Value::Null);
    }

    #[test]
    fn splits_agy_model_effort_suffix_only_for_offered_bare_models() {
        let new = json!({"sessionId":"x","configOptions":[
            {"id":"model","category":"model","options":[
                {"value":"claude-sonnet-5-5"},{"value":"gemini-4-neon"},{"value":"odd-high"}]},
            {"id":"thought_level","category":"thought_level","options":[{"value":"high"}]}]});
        assert_eq!(
            split_model_effort(&new, "claude-sonnet-5-5-high"),
            ("claude-sonnet-5-5".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            split_model_effort(&new, "gemini-4-neon-xhigh"),
            ("gemini-4-neon".to_string(), Some("xhigh".to_string()))
        );
        // An offered id is kept even if it happens to end in an effort word.
        assert_eq!(
            split_model_effort(&new, "odd-high"),
            ("odd-high".to_string(), None)
        );
        // Bare model, unknown suffix, or unknown base: unchanged (validation reports the error).
        assert_eq!(
            split_model_effort(&new, "claude-sonnet-5-5"),
            ("claude-sonnet-5-5".to_string(), None)
        );
        assert_eq!(
            split_model_effort(&new, "claude-sonnet-5-5-turbo"),
            ("claude-sonnet-5-5-turbo".to_string(), None)
        );
        assert_eq!(
            split_model_effort(&new, "nope-high"),
            ("nope-high".to_string(), None)
        );
        assert_eq!(
            split_model_effort(&json!({"sessionId":"x"}), "m-high"),
            ("m-high".to_string(), None)
        );
    }

    #[test]
    fn picks_model_option_and_validates() {
        let new = json!({"sessionId":"x","configOptions":[
            {"id":"mode","category":"mode","options":[{"value":"a"}]},
            {"id":"model","category":"model","type":"select","options":[
                {"value":"p/m1","name":"M1"},{"value":"p/m2","name":"M2"}]}]});
        assert_eq!(pick_model_option(&new, "p/m2").unwrap().1, "p/m2");
        let e = pick_model_option(&new, "zzz").unwrap_err().to_string();
        assert!(e.contains("p/m1") && e.contains("zzz"));
        assert!(pick_model_option(&json!({"sessionId":"x"}), "a").is_err());

        let copilot_new = json!({"sessionId":"x","configOptions":[
            {"id":"mode","category":"mode"},
            {"id":"allow_all","category":"permissions"}
        ]});
        assert!(!has_model_option(&copilot_new));
        assert!(!has_effort_option(&copilot_new));
        assert!(has_model_option(&new));
    }

    #[test]
    fn copilot_cli_args_forces_reasoning_effort_none_for_auto_model() {
        let base = SessionSpec {
            id: "s".into(),
            kind: ertangle_core::AgentKind::Copilot,
            cwd: std::env::temp_dir(),
            transport: ertangle_protocol::Transport::Structured,
            bin: None,
            args: vec![],
            model: None,
            effort: None,
            allowed_tools: vec![],
            disallowed_tools: vec![],
            read_only: false,
            sandbox: None,
            outer_sandbox: None,
            env: vec![],
            permission: ertangle_core::PermissionPolicy::Auto,
            mcp_exe: None,
            system_append: None,
            initial_prompt: None,
            initial_attachments: vec![],
            resume: None,
            prompt_suggestions: false,
            prior_usd: 0.0,
            prior_reported_usd: 0.0,
            cols: 80,
            rows: 24,
        };

        assert!(copilot_cli_args(&base).is_empty());

        let auto_no_effort = SessionSpec {
            model: Some("auto".into()),
            ..base.clone()
        };
        assert_eq!(
            copilot_cli_args(&auto_no_effort),
            vec!["--model", "auto", "--reasoning-effort", "none"]
        );

        let auto_with_effort = SessionSpec {
            model: Some("auto".into()),
            effort: Some("medium".into()),
            ..base.clone()
        };
        assert_eq!(
            copilot_cli_args(&auto_with_effort),
            vec!["--model", "auto", "--reasoning-effort", "none"]
        );

        let explicit_model = SessionSpec {
            model: Some("claude-sonnet-4.5".into()),
            effort: Some("high".into()),
            ..base.clone()
        };
        assert_eq!(
            copilot_cli_args(&explicit_model),
            vec!["--model", "claude-sonnet-4.5", "--reasoning-effort", "high"]
        );

        let resumed = SessionSpec {
            model: Some("auto".into()),
            resume: Some("prev".into()),
            ..base
        };
        assert!(copilot_cli_args(&resumed).is_empty());
    }

    fn mcp_spec(kind: ertangle_core::AgentKind, env: Vec<(String, String)>) -> SessionSpec {
        SessionSpec {
            id: "ses-x".into(),
            kind,
            cwd: std::env::temp_dir(),
            transport: ertangle_protocol::Transport::Structured,
            bin: None,
            args: vec![],
            model: None,
            effort: None,
            allowed_tools: vec![],
            disallowed_tools: vec![],
            read_only: false,
            sandbox: None,
            outer_sandbox: None,
            env,
            permission: ertangle_core::PermissionPolicy::Auto,
            mcp_exe: Some("/opt/ertangle".into()),
            system_append: None,
            initial_prompt: None,
            initial_attachments: vec![],
            resume: None,
            prompt_suggestions: false,
            prior_usd: 0.0,
            prior_reported_usd: 0.0,
            cols: 80,
            rows: 24,
        }
    }

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap_or(Value::Null)
    }

    #[test]
    fn opencode_gets_empty_acp_mcp_servers() {
        let spec = mcp_spec(ertangle_core::AgentKind::OpenCode, vec![]);
        assert_eq!(acp_mcp_servers(&spec), json!([]));
    }

    #[test]
    fn other_acp_agents_keep_ertangle_mcp_server() {
        for kind in [
            ertangle_core::AgentKind::Antigravity,
            ertangle_core::AgentKind::Copilot,
        ] {
            let spec = mcp_spec(kind, vec![("ERTANGLE_SOCKET".into(), "/tmp/sock".into())]);
            assert_eq!(
                acp_mcp_servers(&spec),
                json!([{
                    "name": "ertangle",
                    "command": "/opt/ertangle",
                    "args": ["mcp", "--session", "ses-x", "--socket", "/tmp/sock"],
                    "env": []
                }])
            );
            assert_eq!(opencode_env_config(&spec), None);
        }
    }

    #[test]
    fn opencode_env_config_injects_ertangle_server() {
        let spec = mcp_spec(
            ertangle_core::AgentKind::OpenCode,
            vec![("ERTANGLE_SOCKET".into(), "/tmp/sock".into())],
        );
        let cfg = parse(&opencode_env_config(&spec).unwrap_or_default());
        assert_eq!(
            cfg.pointer("/mcp/servers/ertangle"),
            Some(&json!({
                "type": "local",
                "command": ["/opt/ertangle", "mcp", "--session", "ses-x", "--socket", "/tmp/sock"],
                "enabled": true
            }))
        );
    }

    #[test]
    fn mcp_server_skips_instructions_the_adapter_already_sends() {
        let mut spec = mcp_spec(ertangle_core::AgentKind::Antigravity, vec![]);
        let flag = "--no-instructions".to_string();
        assert!(!spec.mcp_args().contains(&flag));
        spec.system_append = Some("  ".into());
        assert!(!spec.mcp_args().contains(&flag));
        spec.system_append = Some("rules".into());
        assert_eq!(spec.mcp_args().last(), Some(&flag));

        // OpenCode reads them from the MCP server, so they must stay there.
        spec.kind = ertangle_core::AgentKind::OpenCode;
        assert!(spec.instructions_via_mcp());
        assert!(!spec.mcp_args().contains(&flag));
        spec.mcp_exe = None;
        assert!(!spec.instructions_via_mcp());
    }

    #[test]
    fn opencode_env_config_requires_mcp_exe() {
        let spec = SessionSpec {
            mcp_exe: None,
            ..mcp_spec(ertangle_core::AgentKind::OpenCode, vec![])
        };
        assert_eq!(opencode_env_config(&spec), None);
    }

    #[test]
    fn opencode_env_config_merges_existing_spec_env_value() {
        let existing = json!({
            "model": "x/y",
            "mcp": { "servers": {
                "sast": { "type": "local", "command": ["sast"] },
                "ertangle": { "type": "local", "command": ["stale"], "environment": { "A": "1" } }
            } }
        });
        let spec = mcp_spec(
            ertangle_core::AgentKind::OpenCode,
            vec![(OPENCODE_CONFIG_ENV.into(), existing.to_string())],
        );
        let cfg = parse(&opencode_env_config(&spec).unwrap_or_default());
        assert_eq!(cfg.get("model"), Some(&json!("x/y")));
        assert_eq!(
            cfg.pointer("/mcp/servers/sast"),
            Some(&json!({ "type": "local", "command": ["sast"] }))
        );
        assert_eq!(
            cfg.pointer("/mcp/servers/ertangle/command"),
            Some(&json!(["/opt/ertangle", "mcp", "--session", "ses-x"]))
        );
        assert_eq!(
            cfg.pointer("/mcp/servers/ertangle/environment"),
            Some(&json!({ "A": "1" }))
        );
    }

    #[test]
    fn opencode_config_content_replaces_invalid_or_non_object_json() {
        for bad in [Some("not json"), Some("[1,2]"), None] {
            let cfg = parse(&opencode_config_content(bad, vec!["e".into()]));
            assert_eq!(
                cfg,
                json!({ "mcp": { "servers": { "ertangle": {
                    "type": "local", "command": ["e"], "enabled": true
                } } } })
            );
        }
    }

    #[test]
    fn collab_prefix_applies_only_to_first_prompt() {
        let mut p = CollabPrefix::new(Some("[rules]\nbody\n"));
        assert_eq!(p.apply("task A"), "[rules]\nbody\n\ntask A");
        assert_eq!(p.apply("task B"), "task B");
        for empty in [None, Some(" \n")] {
            assert_eq!(CollabPrefix::new(empty).apply("task"), "task");
        }
    }

    #[test]
    fn collab_prefix_returns_after_a_compaction() {
        let mut p = CollabPrefix::new(Some("rules"));
        p.apply("first");
        // Growth and small drops are not compactions.
        for used in [5_000, 1_000, 90_000, 60_000, 0] {
            p.note_context(used);
            assert_eq!(p.apply("go on"), "go on", "{used}");
        }
        p.note_context(12_000);
        // A slash command keeps its leading slash, the next prompt gets the instructions once.
        assert_eq!(p.apply("/help"), "/help");
        assert_eq!(p.apply("next"), "rules\n\nnext");
        p.note_context(14_000);
        assert_eq!(p.apply("more"), "more");
    }

    #[test]
    fn tool_updates_only_report_final_states() {
        assert_eq!(tool_update_ok(&json!({"status":"pending"})), None);
        assert_eq!(tool_update_ok(&json!({"status":"in_progress"})), None);
        assert_eq!(tool_update_ok(&json!({})), None);
        assert_eq!(tool_update_ok(&json!({"status":"completed"})), Some(true));
        assert_eq!(tool_update_ok(&json!({"status":"failed"})), Some(false));
    }

    #[test]
    fn tool_result_text_unwraps_acp_content() {
        let u = json!({"content":[{"type":"content","content":{"type":"text","text":"a\nb"}}]});
        assert_eq!(tool_result_text(&u).as_deref(), Some("a\nb"));

        let u = json!({"content":[
            {"type":"content","content":{"type":"text","text":"x"}},
            {"type":"content","content":{"type":"text","text":"y"}}]});
        assert_eq!(tool_result_text(&u).as_deref(), Some("x\ny"));

        assert_eq!(tool_result_text(&json!({})), None);
        // Diff content has no plain text: do not print raw JSON.
        assert_eq!(
            tool_result_text(&json!({"content":[{"type":"diff","path":"a.rs"}]})),
            None
        );
        // Fall back to rawOutput when content is absent.
        assert_eq!(
            tool_result_text(&json!({"rawOutput":{"exit":0}})).as_deref(),
            Some("{\"exit\":0}")
        );
    }

    #[test]
    fn long_tool_output_is_truncated() {
        let s = "x".repeat(10);
        assert_eq!(truncate_chars(&s, 4), "xxxx…");
        assert_eq!(truncate_chars("abc", 4), "abc");
    }
}

/// Agent kind, executable and environment used for quota queries.
type QuotaProg = (
    ertangle_core::AgentKind,
    std::path::PathBuf,
    Vec<(String, String)>,
);

const QUOTA_QUERY_TIMEOUT: Duration = Duration::from_secs(15);

/// Executes `agy --output-format json -p /quota` to obtain raw JSON; returns `None` on failure or timeout.
fn query_agy_quota(prog: &std::path::Path, env: &[(String, String)]) -> Option<String> {
    let mut cmd = Command::new(prog);
    cmd.args(["--output-format", "json", "-p", "/quota"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for k in crate::env_removals(&ertangle_core::AgentKind::Antigravity) {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().ok()?;
    let deadline = std::time::Instant::now() + QUOTA_QUERY_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                // Force-kill and reap the child process on quota query timeout, ignoring errors.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    if let Some(mut so) = child.stdout.take() {
        use std::io::Read;
        so.read_to_string(&mut out).ok()?;
    }
    Some(out)
}

/// Reads one `Content-Length` framed message body from `r`.
fn read_lsp_frame<R: std::io::BufRead>(r: &mut R) -> Option<String> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().ok();
            }
        }
    }
    let mut buf = vec![0u8; len?];
    r.read_exact(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

/// Queries Copilot `account.getQuota` over `copilot --headless --no-auto-update --stdio`; returns the raw JSON-RPC response.
fn query_copilot_quota(prog: &std::path::Path, env: &[(String, String)]) -> Option<String> {
    use std::io::Write;
    let mut cmd = Command::new(prog);
    cmd.args(["--headless", "--no-auto-update", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for k in crate::env_removals(&ertangle_core::AgentKind::Copilot) {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().ok()?;
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"account.getQuota","params":{}}"#;
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let sent = stdin.as_mut().is_some_and(|si| {
        write!(si, "Content-Length: {}\r\n\r\n{body}", body.len())
            .and_then(|()| si.flush())
            .is_ok()
    });
    let result = match (sent, stdout) {
        (true, Some(so)) => {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut r = std::io::BufReader::new(so);
                // Receiver may have timed out and gone away; nothing to do then.
                let _ = tx.send(read_lsp_frame(&mut r));
            });
            rx.recv_timeout(QUOTA_QUERY_TIMEOUT).ok().flatten()
        }
        _ => None,
    };
    // Force-kill and reap so the process never lingers, ignoring errors.
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Parses a Copilot `account.getQuota` response into `Quota`.
pub(crate) fn parse_copilot_quota_json(
    raw: &str,
    reached: bool,
    now_ms: u64,
) -> Option<ertangle_core::Quota> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let snaps = v
        .get("result")
        .and_then(|r| r.get("quotaSnapshots"))
        .or_else(|| v.get("quotaSnapshots"))
        .and_then(|s| s.as_object())?;
    let mut windows = Vec::new();
    let mut exhausted = false;
    for (name, b) in snaps {
        let unlimited = b["isUnlimitedEntitlement"].as_bool() == Some(true);
        if b["hasQuota"].as_bool() == Some(false)
            || (!unlimited && b["entitlementRequests"].as_f64().unwrap_or(0.0) <= 0.0)
        {
            continue;
        }
        let used_percent = if unlimited {
            0.0
        } else {
            let remaining = b["remainingPercentage"].as_f64().unwrap_or(100.0);
            (100.0 - remaining).clamp(0.0, 100.0) as f32
        };
        if !unlimited
            && used_percent >= 100.0
            && b["usageAllowedWithExhaustedQuota"].as_bool() != Some(true)
        {
            exhausted = true;
        }
        // `account.getQuota` may return the snapshot time itself, so only keep future resets.
        let resets_at_ms = b["resetDate"]
            .as_str()
            .and_then(parse_rfc3339_utc_ms)
            .filter(|&ms| ms > now_ms);
        windows.push(ertangle_core::QuotaWindow {
            name: name.clone(),
            used_percent,
            resets_at_ms,
        });
    }
    if windows.is_empty() {
        return None;
    }
    windows.sort_by_key(|w| {
        let rank = match w.name.as_str() {
            "premium_interactions" => 0,
            "chat" => 1,
            "completions" => 2,
            _ => 3,
        };
        (rank, w.name.clone())
    });
    Some(ertangle_core::Quota {
        agent: "copilot".into(),
        windows,
        reached: reached || exhausted,
        warning: false,
        updated_ms: now_ms,
    })
}

/// Parses output of `agy --output-format json -p /quota` into `Quota`.
pub(crate) fn parse_agy_quota_json(raw: &str, reached: bool) -> Option<ertangle_core::Quota> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let groups = v
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .and_then(|g| g.as_array())?;
    let mut windows = Vec::new();
    for g in groups {
        let group_name = g["name"].as_str().unwrap_or("");
        let Some(buckets) = g["buckets"].as_array() else {
            continue;
        };
        for b in buckets {
            let Some(remaining) = b["remaining_fraction"].as_f64() else {
                continue;
            };
            let id = b["id"].as_str().unwrap_or("");
            let win_raw = b["window"].as_str().unwrap_or("");
            let name = agy_window_name(group_name, id, win_raw);
            let used_percent = ((1.0 - remaining) * 100.0).clamp(0.0, 100.0) as f32;
            let resets_at_ms = b["reset_time"].as_str().and_then(parse_rfc3339_utc_ms);
            windows.push(ertangle_core::QuotaWindow {
                name,
                used_percent,
                resets_at_ms,
            });
        }
    }
    if windows.is_empty() {
        return None;
    }
    windows.sort_by_key(|w| {
        let rank = match w.name.as_str() {
            "5h" => 0,
            "7d" => 1,
            n if n.starts_with("argon") => 2,
            "3p-5h" => 3,
            "3p-7d" => 4,
            _ => 5,
        };
        (rank, w.name.clone())
    });
    let primary_exhausted = windows
        .iter()
        .any(|w| matches!(w.name.as_str(), "5h" | "7d") && w.used_percent >= 100.0);
    Some(ertangle_core::Quota {
        agent: "antigravity".into(),
        windows,
        reached: reached || primary_exhausted,
        warning: false,
        updated_ms: ertangle_core::now_millis(),
    })
}

fn agy_window_name(group_name: &str, id: &str, window: &str) -> String {
    if id == "gemini-5h" || (group_name == "Gemini Models" && window == "5h") {
        return "5h".into();
    }
    if id == "gemini-weekly" || (group_name == "Gemini Models" && window == "weekly") {
        return "7d".into();
    }
    if id.contains("argon") || group_name.contains("Argon") {
        return match window {
            "5h" => "argon-5h".into(),
            "weekly" => "argon-7d".into(),
            other if !other.is_empty() => format!("argon-{other}"),
            _ => "argon".into(),
        };
    }
    if id.starts_with("3p-") || group_name.contains("Claude") {
        return match window {
            "5h" => "3p-5h".into(),
            "weekly" => "3p-7d".into(),
            _ => id.into(),
        };
    }
    match window {
        "weekly" => "7d".into(),
        other if !other.is_empty() => other.into(),
        _ => id.into(),
    }
}

/// Parses UTC RFC 3339 timestamp string (`YYYY-MM-DDTHH:MM:SSZ` or with fractional seconds) to epoch milliseconds.
pub(crate) fn parse_rfc3339_utc_ms(s: &str) -> Option<u64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let hms = time.split('.').next()?;
    let mut tp = hms.split(':');
    let hh: i64 = tp.next()?.parse().ok()?;
    let mm: i64 = tp.next()?.parse().ok()?;
    let ss: i64 = tp.next()?.parse().ok()?;
    if tp.next().is_some()
        || !(0..=23).contains(&hh)
        || !(0..=59).contains(&mm)
        || !(0..=60).contains(&ss)
    {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse: convert to days since Unix epoch.
    let y_adj = y - if m <= 2 { 1 } else { 0 };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hh.checked_mul(3_600)?)?
        .checked_add(mm.checked_mul(60)?)?
        .checked_add(ss)?;
    u64::try_from(secs).ok()?.checked_mul(1_000)
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;

    #[test]
    fn detects_rate_limit_errors() {
        let samples = [
            r#"`session/prompt` 失敗：{"code":-32000,"message":"RESOURCE_EXHAUSTED: Quota exceeded for metric"}"#,
            r#"{"code":429,"message":"Too Many Requests"}"#,
            r#"{"message":"You have hit the rate limit"}"#,
            r#"{"sessionUpdate":"error","error":{"message":"HTTP 429"}}"#,
        ];
        for s in samples {
            let q = rate_limit_quota("antigravity", s).expect(s);
            assert!(q.reached);
            assert_eq!(q.agent, "antigravity");
            assert!(q.windows.is_empty());
        }
    }

    #[test]
    fn recovery_clears_limit_once() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        assert!(recovered_quota("antigravity", &flag).is_none());
        flag.store(true, Ordering::SeqCst);
        let q = recovered_quota("antigravity", &flag).expect("reset");
        assert!(!q.reached && !q.warning && q.windows.is_empty());
        assert_eq!(q.agent, "antigravity");
        assert!(recovered_quota("antigravity", &flag).is_none());
    }

    #[test]
    fn ignores_other_errors() {
        for s in [
            r#"{"code":-32603,"message":"internal error"}"#,
            r#"{"message":"tokens used: 14290"}"#,
            r#"{"message":"invalid params"}"#,
        ] {
            assert!(rate_limit_quota("antigravity", s).is_none(), "{s}");
        }
    }

    #[test]
    fn parses_rfc3339_utc_ms() {
        assert_eq!(parse_rfc3339_utc_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc_ms("2026-11-19T15:43:56Z"),
            Some(1_795_103_036_000)
        );
        assert_eq!(
            parse_rfc3339_utc_ms("2026-11-19T15:43:56.123Z"),
            Some(1_795_103_036_000)
        );
        assert!(parse_rfc3339_utc_ms("2026-11-19T15:43:56+08:00").is_none());
    }

    #[test]
    fn parses_agy_quota_json_sample() {
        let sample = r#"{
            "conversation_id": "",
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.39, "reset_time": "2026-11-25T13:49:39Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.93, "reset_time": "2026-11-19T15:43:56Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.10, "reset_time": "2026-11-26T10:58:54Z"},
                                {"id": "3p-5h", "window": "5h", "remaining_fraction": 1, "reset_time": "2026-11-19T15:58:54Z"}
                            ]
                        },
                        {
                            "name": "Gemini 4 Argon",
                            "buckets": [
                                {"id": "gemini-argon-wtu-weekly", "window": "weekly", "remaining_fraction": 0.78, "reset_time": "2026-11-25T13:41:45Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let q = parse_agy_quota_json(sample, false).expect("valid agy quota");
        assert_eq!(q.agent, "antigravity");
        assert!(!q.reached);
        assert_eq!(q.windows.len(), 5);
        assert_eq!(q.windows[0].name, "5h");
        assert!((q.windows[0].used_percent - 7.0).abs() < 0.01);
        assert_eq!(q.windows[1].name, "7d");
        assert!((q.windows[1].used_percent - 61.0).abs() < 0.01);
        assert_eq!(q.windows[2].name, "argon-7d");
        assert_eq!(q.windows[3].name, "3p-5h");
        assert_eq!(q.windows[4].name, "3p-7d");
        assert_eq!(q.windows[0].resets_at_ms, Some(1_795_103_036_000));
        assert_eq!(q.max_used(), 61.0);
        assert_eq!(q.max_used_live(0), 61.0);
        assert!(!q.reached);
    }

    #[test]
    fn marks_reached_when_primary_window_exhausted() {
        let sample = r#"{"command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.0}]}]}}}"#;
        let q = parse_agy_quota_json(sample, false).expect("exhausted");
        assert!(q.reached);
        assert!((q.windows[0].used_percent - 100.0).abs() < 0.01);
        assert!(parse_agy_quota_json("not json", false).is_none());
    }

    #[test]
    fn copilot_quota_skips_inactive_and_not_reached() {
        let sample = r#"{"result":{"quotaSnapshots":{
            "chat":{"hasQuota":true,"entitlementRequests":100,"remainingPercentage":99.8,"resetDate":"2026-11-19T15:43:56Z"},
            "completions":{"hasQuota":true,"entitlementRequests":100,"remainingPercentage":100},
            "premium_interactions":{"hasQuota":false,"entitlementRequests":0,"remainingPercentage":0}}}}"#;
        let q = parse_copilot_quota_json(sample, false, 0).expect("valid");
        assert_eq!(q.agent, "copilot");
        assert!(!q.reached);
        let names: Vec<_> = q.windows.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["chat", "completions"]);
        assert!((q.windows[0].used_percent - 0.2).abs() < 0.01);
    }

    #[test]
    fn copilot_quota_exhausted_sets_reached() {
        let sample = r#"{"quotaSnapshots":{"premium_interactions":{"hasQuota":true,"entitlementRequests":100,"remainingPercentage":0,"usageAllowedWithExhaustedQuota":false}}}"#;
        let q = parse_copilot_quota_json(sample, false, 0).expect("exhausted");
        assert!(q.reached);
        let ok = r#"{"quotaSnapshots":{"premium_interactions":{"hasQuota":true,"entitlementRequests":100,"remainingPercentage":0,"usageAllowedWithExhaustedQuota":true}}}"#;
        assert!(!parse_copilot_quota_json(ok, false, 0).expect("ok").reached);
    }

    #[test]
    fn copilot_quota_unlimited_and_reset_filtering() {
        let sample = r#"{"result":{"quotaSnapshots":{
            "chat":{"isUnlimitedEntitlement":true,"remainingPercentage":0,"resetDate":"2026-11-19T15:43:56Z"},
            "completions":{"entitlementRequests":10,"remainingPercentage":50,"resetDate":"2026-11-19T15:43:56Z"}}}}"#;
        let past = parse_copilot_quota_json(sample, false, 1_795_103_036_000).expect("past");
        assert_eq!(past.windows[0].used_percent, 0.0);
        assert!(!past.reached);
        assert!(past.windows.iter().all(|w| w.resets_at_ms.is_none()));
        let future = parse_copilot_quota_json(sample, false, 1_795_103_035_999).expect("future");
        assert_eq!(future.windows[1].resets_at_ms, Some(1_795_103_036_000));
    }

    #[test]
    fn copilot_quota_invalid_json_is_none() {
        assert!(parse_copilot_quota_json("not json", false, 0).is_none());
    }

    #[test]
    fn extract_acp_usage_parses_camel_and_snake_case_and_cost() {
        let camel = json!({
            "usage": {
                "inputTokens": 1200,
                "cachedReadTokens": 800,
                "cachedWriteTokens": 200,
                "outputTokens": 350
            },
            "cost": { "amount": 0.0125 }
        });
        assert_eq!(
            extract_acp_usage(&camel),
            Some(AcpUsage {
                input_tokens: 2200,
                output_tokens: 350,
                cache_read_tokens: 800,
                cache_write_tokens: 200,
                usd: 0.0125,
            })
        );

        let snake = json!({
            "usage": {
                "input_tokens": 500,
                "cached_read_tokens": 300,
                "cached_write_tokens": 50,
                "output_tokens": 100
            },
            "cost": { "usd": 0.005 }
        });
        assert_eq!(
            extract_acp_usage(&snake),
            Some(AcpUsage {
                input_tokens: 850,
                output_tokens: 100,
                cache_read_tokens: 300,
                cache_write_tokens: 50,
                usd: 0.005,
            })
        );

        let anthropic_names = json!({
            "usage": {
                "input_tokens": 100,
                "cache_read_input_tokens": 900,
                "cache_creation_input_tokens": 400,
                "output_tokens": 50
            }
        });
        assert_eq!(
            extract_acp_usage(&anthropic_names),
            Some(AcpUsage {
                input_tokens: 1400,
                output_tokens: 50,
                cache_read_tokens: 900,
                cache_write_tokens: 400,
                usd: 0.0,
            })
        );

        let context_only = json!({
            "sessionUpdate": "usage_update",
            "used": 180000,
            "size": 1048576
        });
        assert_eq!(extract_acp_usage(&context_only), None);
    }

    #[test]
    fn usage_update_fallback_reconciles_with_cache_tokens() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        // Context-only update records 4000 fallback input tokens.
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 4000,
                    "size": 100000
                }
            }
        }));
        // Explicit prompt usage reconciles fallback and preserves cache read/write counts.
        conn.record_prompt_usage(&json!({
            "usage": {
                "inputTokens": 1000,
                "cachedReadTokens": 8000,
                "cachedWriteTokens": 500,
                "outputTokens": 250
            },
            "cost": { "amount": 0.02 }
        }));

        let _ = child.kill();
        drop(conn);
        let costs: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        let last = costs.last().expect("expected final cost event");
        assert_eq!(last.input_tokens, 9500);
        assert_eq!(last.output_tokens, 250);
        assert_eq!(last.cache_read_tokens, 8000);
        assert_eq!(last.cache_write_tokens, 500);
        assert!((last.usd - 0.02).abs() < 1e-9);
    }

    #[test]
    fn a_session_info_update_carries_the_title() {
        let (conn, rx, mut child) = super::model_tests::test_conn();
        for title in ["", "修正登入"] {
            conn.on_update(&json!({
                "params": { "update": { "sessionUpdate": "session_info_update", "title": title } }
            }));
        }
        let _ = child.kill();
        let _ = child.wait();
        let titles: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                AgentEvent::Title(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["修正登入"]);
    }

    #[test]
    fn available_commands_carry_their_description_and_input_hint() {
        let (conn, rx, mut child) = super::model_tests::test_conn();
        conn.on_update(&json!({
            "params": { "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "/review", "description": "Review changes", "input": { "hint": "path" } },
                    { "name": "init" },
                ]
            } }
        }));
        let _ = child.kill();
        let _ = child.wait();
        let commands = rx.try_iter().find_map(|e| match e {
            AgentEvent::Commands(c) => Some(c),
            _ => None,
        });
        assert_eq!(
            commands,
            Some(vec![
                ertangle_core::CommandInfo::new("review", "Review changes", "path"),
                ertangle_core::CommandInfo::new("init", "", ""),
            ])
        );
    }

    #[test]
    fn usage_update_accumulates_steps_dedups_identical_used_and_keeps_usd_zero() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        // First usage_update with used=10000 -> emits Context + Cost(input=10000, usd=0.0)
        conn.on_update(&json!({
            "params": { "update": { "sessionUpdate": "usage_update", "used": 10000, "size": 1048576 } }
        }));
        // Identical consecutive used=10000 -> emits Context only, does NOT double-count Cost
        conn.on_update(&json!({
            "params": { "update": { "sessionUpdate": "usage_update", "used": 10000, "size": 1048576 } }
        }));
        // Next step with used=25000 -> accumulates 10000 + 25000 = 35000
        conn.on_update(&json!({
            "params": { "update": { "sessionUpdate": "usage_update", "used": 25000, "size": 1048576 } }
        }));

        let _ = child.kill();
        let _ = child.wait();
        let costs: Vec<_> = rx
            .try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(costs.len(), 2);
        assert_eq!(costs[0].input_tokens, 10000);
        assert_eq!(costs[0].output_tokens, 0);
        assert_eq!(costs[0].usd, 0.0);
        assert_eq!(costs[1].input_tokens, 35000);
        assert_eq!(costs[1].output_tokens, 0);
        assert_eq!(costs[1].usd, 0.0);
    }

    #[test]
    fn record_prompt_usage_avoids_double_counting_when_explicit_usage_seen() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 5000,
                    "usage": { "inputTokens": 4000, "outputTokens": 200 }
                }
            }
        }));
        // Same turn's session/prompt result also carries usage -> should not double-count
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 4000, "outputTokens": 200 }
        }));

        let _ = child.kill();
        let _ = child.wait();
        let costs: Vec<_> = rx
            .try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(costs.len(), 1);
        assert_eq!(costs[0].input_tokens, 4000);
        assert_eq!(costs[0].output_tokens, 200);
        assert_eq!(costs[0].usd, 0.0);
    }

    #[test]
    fn record_prompt_usage_reconciles_context_fallback_without_double_counting() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        // Mid-turn usage_update with context only (no explicit usage) -> fallback accumulates 5000
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 5000,
                    "size": 200_000
                }
            }
        }));
        // Turn-end session/prompt carries authoritative explicit usage -> replaces fallback
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 4800, "outputTokens": 250 }
        }));

        let _ = child.kill();
        let _ = child.wait();
        let costs: Vec<_> = rx
            .try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(costs.len(), 2);
        assert_eq!(costs[0].input_tokens, 5000);
        assert_eq!(costs[1].input_tokens, 4800);
        assert_eq!(costs[1].output_tokens, 250);
    }

    #[test]
    fn subsequent_turn_keeps_context_fallback_pending_until_turn_end() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        // Turn 1 settles with explicit usage including cache_read_tokens (500 uncached + 9,500 cached = 10,000, 95% CR%).
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 500, "outputTokens": 200, "cachedReadTokens": 9_500 }
        }));
        let _ = rx.try_iter().count();

        // Turn 2 starts: per-turn flags reset, ever_reported_explicit_usage stays true.
        conn.has_explicit_usage
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *conn.turn_fallback() = ertangle_core::Cost::default();

        // Mid-turn context-only updates count against token limits but do not dip CR%.
        for used in [12_000_u64, 15_000] {
            conn.on_update(&json!({
                "params": {
                    "update": { "sessionUpdate": "usage_update", "used": used, "size": 200_000 }
                }
            }));
        }
        let mid_events: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            mid_events
                .iter()
                .filter(|e| matches!(e, AgentEvent::Context { .. }))
                .count(),
            2
        );
        let pending: Vec<_> = mid_events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Cost(c) => Some((c.input_tokens, c.pending_tokens)),
                _ => None,
            })
            .collect();
        assert_eq!(pending, [(10_000, 12_000), (10_000, 27_000)]);
        assert_eq!(conn.cost.lock().unwrap().cache_hit_percent(), Some(95));

        // Turn 2 ends with explicit usage (1,000 uncached + 25,000 cached = 26,000) -> deferred fallback discarded.
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 1_000, "outputTokens": 500, "cachedReadTokens": 25_000 }
        }));
        let end_costs: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(end_costs.len(), 1);
        assert_eq!(end_costs[0].input_tokens, 36_000);
        assert_eq!(end_costs[0].pending_tokens, 0);
        assert_eq!(end_costs[0].cache_read_tokens, 34_500);
        assert_eq!(end_costs[0].output_tokens, 700);

        // Turn 3 ends without explicit usage -> deferred fallback flushes once.
        conn.has_explicit_usage
            .store(false, std::sync::atomic::Ordering::SeqCst);
        conn.on_update(&json!({
            "params": {
                "update": { "sessionUpdate": "usage_update", "used": 18_000, "size": 200_000 }
            }
        }));
        let _ = rx.try_iter().count();
        conn.record_prompt_usage(&json!({}));
        conn.flush_deferred_fallback();
        let fallback_costs: Vec<_> = rx
            .try_iter()
            .filter_map(|e| match e {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(fallback_costs.len(), 1);
        assert_eq!(fallback_costs[0].input_tokens, 54_000);
        assert_eq!(fallback_costs[0].pending_tokens, 0);

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn usage_after_the_end_of_a_turn_is_counted_once_by_the_next_turn() {
        let (conn, _rx, mut child) = super::model_tests::test_conn();
        let context_only = |used: u64| {
            json!({ "params": { "update": {
                "sessionUpdate": "usage_update", "used": used, "size": 200_000
            } } })
        };
        let totals = || {
            let cost = conn.cost.lock().unwrap();
            (cost.input_tokens, cost.pending_tokens)
        };

        conn.begin_turn_usage();
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 500, "outputTokens": 200, "cachedReadTokens": 9_500 }
        }));

        // The figures of the finished turn already cover a late update.
        conn.on_update(&context_only(11_000));
        assert_eq!(totals(), (10_000, 0));

        // A turn without figures settles at its end; a late update waits for the next turn.
        conn.begin_turn_usage();
        conn.on_update(&context_only(12_000));
        conn.record_prompt_usage(&json!({}));
        assert_eq!(totals(), (22_000, 0));
        conn.on_update(&context_only(13_000));
        assert_eq!(totals(), (22_000, 13_000));
        conn.begin_turn_usage();
        assert_eq!(totals(), (35_000, 0));
        conn.begin_turn_usage();
        assert_eq!(totals(), (35_000, 0));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn late_explicit_usage_after_flush_deferred_fallback_does_not_double_count() {
        let (conn, _rx, mut child) = super::model_tests::test_conn();
        let totals = || {
            let cost = conn.cost.lock().unwrap();
            (cost.input_tokens, cost.output_tokens, cost.pending_tokens)
        };

        // Turn 1 establishes explicit usage so subsequent turns defer fallback into pending_tokens.
        conn.begin_turn_usage();
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 500, "outputTokens": 200, "cachedReadTokens": 9_500 }
        }));
        assert_eq!(totals(), (10_000, 200, 0));

        // Turn 2 gets a mid-turn context-only update, then ends without explicit usage.
        conn.begin_turn_usage();
        conn.on_update(&json!({
            "params": {
                "update": { "sessionUpdate": "usage_update", "used": 18_000, "size": 200_000 }
            }
        }));
        conn.record_prompt_usage(&json!({}));
        assert_eq!(totals(), (28_000, 200, 0));

        // Explicit usage for turn 2 arrives late: the 18,000 settled fallback must be replaced,
        // not added on top of 28,000.
        conn.record_explicit_usage(super::AcpUsage {
            input_tokens: 18_500,
            output_tokens: 400,
            ..super::AcpUsage::default()
        });
        assert_eq!(totals(), (28_500, 600, 0));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn late_explicit_usage_takes_back_the_settled_cache_tokens_too() {
        let (conn, _rx, mut child) = super::model_tests::test_conn();
        let usage = json!({ "usage": {
            "inputTokens": 500, "outputTokens": 200,
            "cachedReadTokens": 8_500, "cachedWriteTokens": 1_000
        } });
        conn.begin_turn_usage();
        conn.record_prompt_usage(&usage);
        conn.begin_turn_usage();
        conn.on_update(&json!({ "params": { "update": {
            "sessionUpdate": "usage_update", "used": 20_000, "size": 200_000
        } } }));
        conn.record_prompt_usage(&json!({}));
        // The same figures as the first turn arrive late and replace the settled estimate.
        conn.record_explicit_usage(super::AcpUsage {
            input_tokens: 10_000,
            output_tokens: 200,
            cache_read_tokens: 8_500,
            cache_write_tokens: 1_000,
            ..super::AcpUsage::default()
        });
        let cost = *conn.cost.lock().unwrap();
        assert_eq!(cost.input_tokens, 20_000);
        assert_eq!(cost.cache_read_tokens, 17_000);
        assert_eq!(cost.cache_write_tokens, 2_000);
        assert_eq!(cost.corrected_tokens, 20_000);

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn mid_turn_explicit_usage_reconciles_prior_context_fallback() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        // First usage_update has context only -> fallback records 5000.
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 5000,
                    "size": 200_000
                }
            }
        }));
        // Later mid-turn usage_update has explicit usage -> subtracts 5000 fallback, no double count.
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 5200,
                    "usage": { "inputTokens": 4900, "outputTokens": 300 }
                }
            }
        }));

        let _ = child.kill();
        let _ = child.wait();
        let costs: Vec<_> = rx
            .try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(costs.len(), 2);
        assert_eq!(costs[0].input_tokens, 5000);
        assert_eq!(costs[1].input_tokens, 4900);
        assert_eq!(costs[1].corrected_tokens, 5000);
        assert_eq!(costs[1].output_tokens, 300);
    }

    #[test]
    fn a_total_inflated_by_an_old_version_is_not_a_restarted_counter() {
        // Recorded 0.06 while the agent's own total was 0.03 at the end of the last process.
        let mut meter = super::CostMeter::new(0.06, 0.0);
        assert_eq!(meter.increment(0.04), 0.0);
        assert!((meter.increment(0.05) - 0.01).abs() < 1e-9);
    }

    #[test]
    fn a_resumed_session_persists_the_total_the_agent_reported() {
        let (conn, rx, mut child) = super::model_tests::test_conn();
        *conn.cost_meter.lock().unwrap() = super::CostMeter::new(0.06, 0.0);
        let report = |amount: f64| {
            conn.on_update(&json!({ "params": { "update": {
                "sessionUpdate": "usage_update", "cost": { "amount": amount }
            } } }));
        };
        let costs = || {
            rx.try_iter()
                .filter_map(|e| match e {
                    AgentEvent::Cost(c) => Some((c.usd, c.reported_usd)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // Charges nothing, but the baseline must reach the log for the next resume.
        report(0.04);
        assert_eq!(costs(), [(0.0, 0.04)]);
        report(0.04);
        assert!(costs().is_empty());

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn cost_meter_yields_increments_of_a_session_total() {
        let sum = |meter: &mut super::CostMeter, totals: &[f64]| -> f64 {
            totals.iter().map(|t| meter.increment(*t)).sum()
        };
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;

        let mut fresh = super::CostMeter::new(0.0, 0.0);
        assert!(close(sum(&mut fresh, &[0.01, 0.02, 0.02, 0.0, 0.03]), 0.03));
        // The counter restarted.
        assert!(close(fresh.increment(0.005), 0.005));

        // Resumed, and the agent restored the earlier total (rounding aside).
        let mut restored = super::CostMeter::new(1.0, 1.0);
        assert_eq!(restored.increment(1.0 - 1e-9), 0.0);
        assert!((restored.increment(1.25) - 0.25).abs() < 1e-6);
        // Resumed, and the agent counts from 0 again.
        let mut restarted = super::CostMeter::new(1.0, 1.0);
        assert!(close(sum(&mut restarted, &[0.1, 0.3]), 0.3));
        // The replayed total is a better baseline than the recorded one.
        let mut replayed = super::CostMeter::new(1.0, 1.0);
        replayed.set_baseline(3.0);
        assert!(close(replayed.increment(3.5), 0.5));
    }

    #[test]
    fn repeated_session_totals_are_not_added_up() {
        let (conn, rx, mut child) = super::model_tests::test_conn();
        let report = |amount: f64, currency: &str| {
            conn.on_update(&json!({
                "params": { "update": {
                    "sessionUpdate": "usage_update",
                    "cost": { "amount": amount, "currency": currency }
                } }
            }));
        };
        for amount in [0.01, 0.02, 0.03] {
            report(amount, "USD");
        }
        report(40.0, "credits");

        let _ = child.kill();
        let _ = child.wait();
        let last = rx
            .try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .last()
            .expect("cost event");
        assert!((last.usd - 0.03).abs() < 1e-9, "{}", last.usd);
    }

    #[test]
    fn cost_only_usage_update_does_not_suppress_token_accounting() {
        let (conn, rx, mut child) = super::model_tests::test_conn();

        // usage_update has `used` + `cost` but no inputTokens/outputTokens.
        conn.on_update(&json!({
            "params": {
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": 3000,
                    "size": 200_000,
                    "cost": { "amount": 0.02 }
                }
            }
        }));
        // Turn-end session/prompt provides authoritative tokens -> replaces 3000 fallback and keeps USD.
        conn.record_prompt_usage(&json!({
            "usage": { "inputTokens": 2800, "outputTokens": 150 }
        }));

        let _ = child.kill();
        let _ = child.wait();
        let costs: Vec<_> = rx
            .try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::Cost(c) => Some(c),
                _ => None,
            })
            .collect();
        let last = costs.last().expect("at least one cost event");
        assert_eq!(last.input_tokens, 2800);
        assert_eq!(last.output_tokens, 150);
        assert!((last.usd - 0.02).abs() < 1e-9);
    }
}

#[cfg(test)]
mod prompt_line_tests {
    use super::*;

    fn p(text: &str) -> QueuedPrompt {
        (text.to_string(), Vec::new())
    }

    #[test]
    fn prompts_sent_during_a_turn_wait_for_it_in_order() {
        let mut line = PromptLine::default();
        assert_eq!(line.submit(p("a")).map(|x| x.0), Some("a".into()));
        // While `a` runs, `b` and `c` wait instead of being rejected by the agent.
        assert!(line.submit(p("b")).is_none());
        assert!(line.submit(p("c")).is_none());
        assert_eq!(line.finish(&TurnEnd::Done), AfterTurn::Next(p("b")));
        assert_eq!(line.finish(&TurnEnd::Failed), AfterTurn::Next(p("c")));
        assert_eq!(line.finish(&TurnEnd::Done), AfterTurn::Free { dropped: 0 });
        // Free again: the next prompt goes out at once.
        assert_eq!(line.submit(p("d")).map(|x| x.0), Some("d".into()));
        assert!(line.submit(p("e")).is_none());
        line.clear();
        assert_eq!(line.submit(p("f")).map(|x| x.0), Some("f".into()));
    }

    #[test]
    fn a_cancel_on_a_free_line_does_not_drop_the_next_prompts() {
        let mut line = PromptLine::default();
        line.cancel();
        assert!(line.submit(p("a")).is_some());
        assert!(line.submit(p("b")).is_none());
        assert_eq!(line.finish(&TurnEnd::Done), AfterTurn::Next(p("b")));
    }

    /// Runs the send loop with scripted turn results; prompts listed in `queued_during_first`
    /// are submitted while the first turn runs, and `cancel_during` cancels during that turn.
    fn drive(
        results: &[TurnEnd],
        queued_during_first: &[&str],
        cancel_during: Option<&str>,
    ) -> (Vec<String>, Vec<LineStep>) {
        let line = Mutex::new(PromptLine::default());
        let first = line.lock().unwrap().submit(p("a")).unwrap();
        let mut results = results.iter().cloned();
        let mut sent = Vec::new();
        let mut steps = Vec::new();
        drive_prompt_line(
            &line,
            first,
            |(text, _)| {
                sent.push(text.clone());
                if text == "a" {
                    for q in queued_during_first {
                        assert!(line.lock().unwrap().submit(p(q)).is_none());
                    }
                }
                if cancel_during == Some(text.as_str()) {
                    line.lock().unwrap().cancel();
                }
                results.next().unwrap_or(TurnEnd::Done)
            },
            |step| steps.push(step),
        );
        assert!(!line.lock().unwrap().running, "the line is free afterwards");
        (sent, steps)
    }

    fn taken(t: &str) -> LineStep {
        LineStep::Taken(t.into())
    }

    fn next(t: &str) -> LineStep {
        LineStep::NextTurn(t.into())
    }

    #[test]
    fn queued_prompts_drain_with_one_idle_at_the_end() {
        let (sent, steps) = drive(&[], &["b", "c"], None);
        assert_eq!(sent, ["a", "b", "c"]);
        // No Idle between the turns; each prompt is reported as taken when it goes out.
        assert_eq!(steps, [taken("a"), next("b"), next("c"), LineStep::Idle]);
    }

    #[test]
    fn an_interrupt_drops_the_waiting_prompts_and_says_how_many() {
        let (sent, steps) = drive(&[], &["b", "c"], Some("a"));
        assert_eq!(sent, ["a"]);
        assert_eq!(steps, [taken("a"), LineStep::Idle, LineStep::Dropped(2)]);
    }

    #[test]
    fn a_plain_failure_goes_on_with_the_next_prompt() {
        let (sent, steps) = drive(&[TurnEnd::Failed], &["b"], None);
        assert_eq!(sent, ["a", "b"]);
        assert_eq!(steps, [taken("a"), next("b"), LineStep::Idle]);
    }

    #[test]
    fn a_usage_limit_reports_once_and_drops_the_rest() {
        let (sent, steps) = drive(&[TurnEnd::Limited("429".into())], &["b", "c"], None);
        assert_eq!(sent, ["a"]);
        assert_eq!(
            steps,
            [
                taken("a"),
                LineStep::Limited("429".into()),
                LineStep::Dropped(2)
            ]
        );
    }

    #[test]
    fn a_closed_agent_stops_quietly() {
        let (sent, steps) = drive(&[TurnEnd::Closed], &["b"], None);
        assert_eq!(sent, ["a"]);
        assert_eq!(steps, [taken("a")]);
    }

    #[test]
    fn send_now_keeps_order_with_no_dropped_and_no_idle_between() {
        // Interrupting without `PromptLine::cancel()` (i.e. `send_now`) lets waiting prompts run in order.
        let (sent, steps) = drive(&[TurnEnd::Done], &["b", "c"], None);
        assert_eq!(sent, ["a", "b", "c"]);
        assert_eq!(steps, [taken("a"), next("b"), next("c"), LineStep::Idle]);
    }

    #[test]
    fn cancel_after_send_now_drops_waiting_prompts() {
        let line = Mutex::new(PromptLine::default());
        let first = line.lock().unwrap().submit(p("a")).unwrap();
        assert!(line.lock().unwrap().submit(p("b")).is_none());
        assert!(line.lock().unwrap().submit(p("c")).is_none());
        let mut sent = Vec::new();
        let mut steps = Vec::new();
        drive_prompt_line(
            &line,
            first,
            |q| {
                sent.push(q.0.clone());
                // Simulate `send_now` (no `cancel()`), then `x` (`cancel()`) before turn ends.
                line.lock().unwrap().cancel();
                TurnEnd::Done
            },
            |s| steps.push(s),
        );
        assert_eq!(sent, ["a"]);
        assert_eq!(steps, [taken("a"), LineStep::Idle, LineStep::Dropped(2)]);
    }
}
