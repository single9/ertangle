//! Native adapter for Claude Code (`--input-format stream-json --output-format stream-json`).
//!
//! This is bidirectional NDJSON: we write user messages to stdin, and Claude emits events on stdout.
//! Since Claude Code does not provide native ACP, this is its only structured interface with zero extra dependencies.
//!
//! Observed wire shape (claude 2.1.x):
//!
//! ```text
//! → {"type":"user","message":{"role":"user","content":[{"type":"text","text":"..."}]}}
//! ← {"type":"system","subtype":"init","session_id":...,"model":...,"tools":[...]}
//! ← {"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"..."}}}
//! ← {"type":"assistant","message":{"content":[{"type":"text","text":...},{"type":"tool_use","name":...,"input":...}]}}
//! ← {"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":...,"content":...,"is_error":false}]}}
//! ← {"type":"result","subtype":"success","total_cost_usd":...,"usage":{...},"is_error":false}
//! ```

use crate::stream::StreamBuf;
use crate::{AgentControl, AgentEvent, SessionSpec};
use anyhow::{bail, Context, Result};
use ertangle_core::CommandInfo;
use ertangle_core::{Cost, Decision, SessionStatus};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tr::tr;

/// Messages written to Claude's stdin that it has not read yet, oldest first.
///
/// Claude answers them by itself after an interrupt, so `send_now` never resends them; this only
/// decides when the session is really idle. Observed with Claude Code 2.1.347:
/// * prompts waiting together are replayed as one message, joined by newlines;
/// * local slash commands (`/context`, `/cost`, `/compact`) are not replayed, they only end in
///   their own `result`.
#[derive(Default)]
struct TurnQueueState {
    unread: VecDeque<String>,
    /// `send_now` interrupted a turn: hold back `Idle` until `unread` is empty.
    send_now_active: bool,
    /// An interrupt was requested and the turn it ends has not reported its `result` yet.
    interrupting: bool,
    /// A turn ended with messages still unread: the next one taken starts a turn of its own.
    next_opens_turn: bool,
}

impl TurnQueueState {
    fn on_send(&mut self, text: &str) {
        self.unread.push_back(text.trim().to_string());
    }

    /// The last message could not be written to stdin.
    fn on_send_failed(&mut self) {
        self.unread.pop_back();
    }

    /// Claude replayed `replayed`: removes and returns the messages it covers.
    fn on_taken(&mut self, replayed: &str) -> Vec<String> {
        let replayed = replayed.trim();
        // Commands ahead of the prompt were handled without a replay, so start at the match.
        let start = self
            .unread
            .iter()
            .position(|t| !t.is_empty() && starts_with_message(replayed, t));
        let Some(start) = start else {
            // Unknown wording: assume the oldest, so `Idle` can never be held back forever.
            return self.unread.pop_front().into_iter().collect();
        };
        let mut rest = replayed;
        let mut end = start;
        for text in self.unread.iter().skip(start) {
            if !starts_with_message(rest, text) {
                break;
            }
            rest = rest
                .strip_prefix(text.as_str())
                .unwrap_or(rest)
                .trim_start();
            end = end.saturating_add(1);
        }
        self.unread.drain(..end).collect()
    }

    fn on_cancel(&mut self) {
        self.next_opens_turn = false;
        self.unread.clear();
        self.send_now_active = false;
        self.interrupting = true;
    }

    /// Whether to interrupt now. Not when everything was read (the running turn is already the
    /// answer), nor while an earlier interrupt is still ending its turn.
    fn on_send_now(&mut self) -> bool {
        if self.unread.is_empty() || self.interrupting {
            return false;
        }
        self.send_now_active = true;
        self.interrupting = true;
        true
    }

    /// A turn ended. Returns whether the session is idle now.
    fn on_result(&mut self, is_interrupt: bool, is_error: bool) -> bool {
        let is_idle = self.end_turn(is_interrupt, is_error);
        self.next_opens_turn = !is_idle && !self.unread.is_empty();
        is_idle
    }

    fn end_turn(&mut self, is_interrupt: bool, is_error: bool) -> bool {
        self.interrupting = false;
        if is_error && !is_interrupt {
            self.unread.clear();
            self.send_now_active = false;
            return false;
        }
        if !is_interrupt && self.unread.front().is_some_and(|t| is_slash_command(t)) {
            self.unread.pop_front();
        }
        if self.send_now_active && !self.unread.is_empty() {
            return false;
        }
        self.send_now_active = false;
        true
    }
}

/// Whether `text` is `message`, or starts with it followed by another line.
fn starts_with_message(text: &str, message: &str) -> bool {
    text.strip_prefix(message)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['\n', '\r']))
}

/// Reads the running Claude event stream.
struct Conn {
    stdin: Mutex<ChildStdin>,
    stream: Mutex<StreamBuf>,
    /// Whether this message has already streamed via deltas (avoids duplicate output with the full assistant message).
    saw_delta: AtomicBool,
    /// Set by `cancel()` / `send_now()`: the next `error_during_execution` result is the user's interrupt, not a failure.
    interrupted: AtomicBool,
    /// Tracks unread prompts and `send_now` state across turns.
    turn_queue: Mutex<TurnQueueState>,
    /// Whether the turn in progress was started by a `/command`, so a synthetic reply is its output.
    command_turn: AtomicBool,
    /// Whether the last reported status is `Busy`, so a turn Claude starts by itself is noticed.
    in_turn: AtomicBool,
    /// Input tokens (including cache reads and writes) summed over every `result` of this process.
    input_total: AtomicU64,
    /// Output tokens summed over every `result` of this process.
    output_total: AtomicU64,
    /// Cache-write tokens summed over every `result` of this process.
    cache_write_total: AtomicU64,
    /// Cache-read tokens summed over every `result` of this process.
    cache_read_total: AtomicU64,
    tx: Sender<AgentEvent>,
}

impl Conn {
    fn emit(&self, ev: AgentEvent) {
        // Write failure means the receiver channel is closed; nothing to do.
        let _ = self.tx.send(ev);
    }

    /// Reports `status` and remembers whether a turn is running.
    fn set_status(&self, status: SessionStatus) {
        self.in_turn
            .store(status == SessionStatus::Busy, Ordering::SeqCst);
        self.emit(AgentEvent::Status(status));
    }

    fn send_raw(&self, v: &Value) -> Result<()> {
        let mut line = serde_json::to_string(v)?;
        line.push('\n');
        let mut w = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(line.as_bytes())?;
        w.flush()?;
        Ok(())
    }

    fn flush_stream(&self) {
        let text = self
            .stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .flush();
        if !text.is_empty() {
            self.emit(AgentEvent::Output(text));
        }
    }

    /// Processes a single stdout line.
    fn on_line(&self, line: &str) {
        // Log only the size, never the line itself: it may hold conversation content.
        let msg = match serde_json::from_str::<Value>(line) {
            Ok(msg) => msg,
            Err(e) => {
                tracing::debug!("claude: ignored non-JSON line ({} bytes): {e}", line.len());
                return;
            }
        };
        let Some(kind) = msg.get("type").and_then(Value::as_str) else {
            tracing::debug!(
                "claude: ignored message without type ({} bytes)",
                line.len()
            );
            return;
        };
        match kind {
            "system" => self.on_system(&msg),
            "control_response" => self.on_control_response(&msg),
            "stream_event" => self.on_stream_event(&msg),
            "assistant" => self.on_assistant(&msg),
            "user" => self.on_user(&msg),
            "result" => self.on_result(&msg),
            "rate_limit_event" => {
                if let Some(q) = parse_rate_limit_event(&msg) {
                    self.emit(AgentEvent::Quota(q));
                }
            }
            "prompt_suggestion" => {
                let text = msg.get("suggestion").and_then(Value::as_str);
                if let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) {
                    self.emit(AgentEvent::PromptSuggestion(text.to_string()));
                }
            }
            // hook_started / hook_response / rate_limit_event / system.status…
            _ => {}
        }
    }

    fn on_system(&self, msg: &Value) {
        if msg["subtype"].as_str() == Some("init") {
            if let Some(model) = msg["model"].as_str() {
                self.emit(AgentEvent::Model(model.to_string()));
            }
            if let Some(cmds) = msg["slash_commands"].as_array() {
                let names = cmds.iter().filter_map(Value::as_str);
                self.emit_commands(names.map(|n| CommandInfo::new(n, "", "")));
            }
            // Send every time: after resuming the ID may change; the latest takes precedence.
            if let Some(id) = msg["session_id"].as_str().filter(|s| !s.is_empty()) {
                self.emit(AgentEvent::NativeId(id.to_string()));
            }
            // Every turn opens with `init`, also one Claude starts by itself without a prompt (a
            // background task finished), so report it as busy. Never Idle here: the daemon sets
            // Idle once startup completes and `result` restores it at the end of the turn.
            if !self.in_turn.load(Ordering::SeqCst) {
                self.set_status(SessionStatus::Busy);
            }
        }
    }

    /// Replies to our control requests; only `initialize` and the title carry something we use.
    fn on_control_response(&self, msg: &Value) {
        let request_id = msg.pointer("/response/request_id").and_then(Value::as_str);
        if request_id.is_some_and(|id| id.starts_with(TITLE_REQUEST_PREFIX)) {
            // Errors (e.g. an older CLI without the subtype) carry no title and are ignored.
            if let Some(title) = msg.pointer("/response/response/title") {
                if let Some(title) = title.as_str().filter(|t| !t.trim().is_empty()) {
                    self.emit(AgentEvent::Title(title.to_string()));
                }
            }
            return;
        }
        if request_id != Some(INIT_REQUEST_ID) {
            return;
        }
        let commands = msg.pointer("/response/response/commands");
        if let Some(cmds) = commands.and_then(Value::as_array) {
            self.emit_commands(cmds.iter().filter_map(|c| {
                let text = |key| c.get(key).and_then(Value::as_str).unwrap_or_default();
                let name = c.get("name")?.as_str()?;
                Some(CommandInfo::new(
                    name,
                    text("description"),
                    text("argumentHint"),
                ))
            }));
        }
    }

    fn emit_commands(&self, commands: impl Iterator<Item = CommandInfo>) {
        let commands: Vec<CommandInfo> = commands.collect();
        if !commands.is_empty() {
            self.emit(AgentEvent::Commands(commands));
        }
    }

    /// Word-by-word streaming (requires `--include-partial-messages`).
    fn on_stream_event(&self, msg: &Value) {
        let ev = &msg["event"];
        match ev["type"].as_str().unwrap_or("") {
            "message_start" => {
                self.saw_delta.store(false, Ordering::SeqCst);
            }
            "content_block_delta" => {
                let delta = &ev["delta"];
                match delta["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = delta["text"].as_str() {
                            self.saw_delta.store(true, Ordering::SeqCst);
                            let out = self
                                .stream
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push("msg", t);
                            if !out.is_empty() {
                                self.emit(AgentEvent::Output(out));
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta["thinking"].as_str() {
                            let out = self
                                .stream
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push("think", t);
                            if !out.is_empty() {
                                self.emit(AgentEvent::Output(out));
                            }
                        }
                    }
                    _ => {}
                }
            }
            // Finish text output when a tool call starts so the order is correct.
            "content_block_start"
                if ev
                    .get("content_block")
                    .and_then(|b| b.get("type"))
                    .and_then(|t| t.as_str())
                    == Some("tool_use") =>
            {
                self.flush_stream();
            }
            _ => {}
        }
    }

    /// Full assistant message: attaches tool calls and text (when partial messages are disabled).
    fn on_assistant(&self, msg: &Value) {
        // Local commands (`/context`, `/usage`…) reply with a synthetic message and no deltas, so
        // `saw_delta` from an earlier turn must not suppress it.
        if self.command_turn.load(Ordering::SeqCst) {
            if let Some(text) = synthetic_text(msg) {
                self.flush_stream();
                self.emit_command_output(&text);
                return;
            }
        }
        let content = msg
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        for block in &content {
            match block["type"].as_str().unwrap_or("") {
                "text" => {
                    // Do not output again if already streamed via delta.
                    if self.saw_delta.load(Ordering::SeqCst) {
                        self.flush_stream();
                    } else {
                        let text = block["text"].as_str().unwrap_or("");
                        if !text.is_empty() {
                            self.emit(AgentEvent::Output(format!("{text}\n")));
                        }
                    }
                }
                "tool_use" => {
                    self.flush_stream();
                    let name = block["name"].as_str().unwrap_or("tool").to_string();
                    let input = block["input"].to_string();
                    self.emit(AgentEvent::ToolCall {
                        name,
                        input,
                        ok: None,
                        output: None,
                    });
                }
                "thinking" => {}
                _ => {}
            }
        }
        // Context usage = input tokens for this assistant message (including cache); window size is only known at `result`.
        let u = msg.get("message").and_then(|m| m.get("usage"));
        if let Some(u) = u {
            if !u.is_null() {
                let used = u
                    .get("input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    .saturating_add(
                        u.get("cache_creation_input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                    )
                    .saturating_add(
                        u.get("cache_read_input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                    );
                if used > 0 {
                    self.emit(AgentEvent::Context { used, window: None });
                }
            }
        }
        // Do not emit per-message usage here: it only has tokens for a single message, which would overwrite
        // cumulative totals with smaller numbers causing costs and tokens to jump backward mid-turn. Cumulative values rely on `result`.
    }

    fn emit_command_output(&self, text: &str) {
        let out = command_output(text);
        if !out.is_empty() {
            self.emit(AgentEvent::Output(out));
        }
    }

    /// `user` messages carry tool results, and the output of local commands as tagged text.
    fn on_user(&self, msg: &Value) {
        match user_line(msg) {
            UserLine::CommandOutput(out) => {
                self.flush_stream();
                self.emit_command_output(&out);
            }
            UserLine::Taken(text) => {
                let (mut taken, mut opens_turn) = {
                    let mut queue = self.turn_queue.lock().unwrap_or_else(|e| e.into_inner());
                    let taken = queue.on_taken(&text);
                    (taken, std::mem::take(&mut queue.next_opens_turn))
                };
                // One event per prompt: a replay that joins several must settle every pending row.
                if taken.len() <= 1 {
                    taken = vec![text];
                }
                for t in taken {
                    self.emit(AgentEvent::PromptTaken {
                        text: t,
                        new_turn: std::mem::take(&mut opens_turn),
                    });
                }
                self.set_status(SessionStatus::Busy);
            }
            UserLine::ToolResults => self.on_tool_results(msg),
            UserLine::Ignore => {}
        }
    }

    /// Tool result (Claude reports this via a `user` message).
    fn on_tool_results(&self, msg: &Value) {
        let content = msg
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .cloned()
            .unwrap_or_default();
        for block in &content {
            if block["type"].as_str() != Some("tool_result") {
                continue;
            }
            let ok = !block["is_error"].as_bool().unwrap_or(false);
            let output = match &block["content"] {
                Value::String(s) => s.clone(),
                // MCP tool returns [{"type":"text","text":...}]: extract text, do not show JSON envelope.
                Value::Array(parts) if parts.iter().all(|p| p["text"].is_string()) => parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                other => other.to_string(),
            };
            self.emit(AgentEvent::ToolCall {
                name: String::new(),
                input: String::new(),
                ok: Some(ok),
                output: Some(truncate(&output, 4000)),
            });
        }
    }

    fn on_result(&self, msg: &Value) {
        self.flush_stream();
        self.command_turn.store(false, Ordering::SeqCst);
        if let Some(window) = msg["modelUsage"]
            .as_object()
            .and_then(|m| m.values().filter_map(|v| v["contextWindow"].as_u64()).max())
        {
            // Reuse usage from the latest assistant message; here only fill in the window size.
            self.emit(AgentEvent::Context {
                used: 0,
                window: Some(window),
            });
        }
        let prev = Cost {
            usd: 0.0,
            input_tokens: self.input_total.load(Ordering::SeqCst),
            output_tokens: self.output_total.load(Ordering::SeqCst),
            cache_write_tokens: self.cache_write_total.load(Ordering::SeqCst),
            cache_read_tokens: self.cache_read_total.load(Ordering::SeqCst),
            pending_tokens: 0,
            ..Default::default()
        };
        if let Some(cost) = result_cost(msg, prev) {
            self.input_total.store(cost.input_tokens, Ordering::SeqCst);
            self.output_total
                .store(cost.output_tokens, Ordering::SeqCst);
            self.cache_write_total
                .store(cost.cache_write_tokens, Ordering::SeqCst);
            self.cache_read_total
                .store(cost.cache_read_tokens, Ordering::SeqCst);
            self.emit(AgentEvent::Cost(cost));
        }
        let was_interrupted = self.interrupted.swap(false, Ordering::SeqCst);
        let is_interrupt = is_interrupt_result(msg, was_interrupted);
        let is_error = msg["is_error"].as_bool().unwrap_or(false);
        let emit_idle = self
            .turn_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_result(is_interrupt, is_error);
        if is_interrupt {
            // A user interrupt makes Claude report an errored result; the session itself is still healthy.
            if emit_idle {
                self.set_status(SessionStatus::Idle);
            }
        } else if is_error {
            let detail = msg["result"].as_str().unwrap_or("").to_string();
            if ertangle_core::looks_like_limit(&detail) {
                self.emit(AgentEvent::Limited(detail));
            } else if !detail.trim().is_empty() {
                let note = tr!("claude 錯誤：{detail}", detail = detail.trim());
                self.emit(AgentEvent::Output(format!("⚠ {note}\n")));
                self.emit(AgentEvent::Note(note));
            }
            self.set_status(SessionStatus::Failed);
        } else if emit_idle {
            self.set_status(SessionStatus::Idle);
        }
    }
}

/// Whether `text` starts with a `/name` token (a path such as `/tmp/x` is not one).
fn is_slash_command(text: &str) -> bool {
    text.strip_prefix('/')
        .and_then(|rest| rest.split_whitespace().next())
        .is_some_and(|name| !name.contains('/'))
}

/// Text of an assistant message Claude Code wrote itself (no model call).
fn synthetic_text(msg: &Value) -> Option<String> {
    if msg.pointer("/message/model").and_then(Value::as_str) != Some("<synthetic>") {
        return None;
    }
    let parts: Vec<&str> = msg
        .pointer("/message/content")?
        .as_array()?
        .iter()
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    Some(parts.join("\n"))
}

/// What a stream-json `user` message carries for the transcript.
#[derive(Debug, PartialEq)]
enum UserLine {
    /// Output of a local slash command (`/compact`, `/context`…).
    CommandOutput(String),
    /// `--replay-user-messages` echo: Claude took this prompt.
    Taken(String),
    ToolResults,
    Ignore,
}

fn user_line(msg: &Value) -> UserLine {
    let text = msg.pointer("/message/content").and_then(Value::as_str);
    // Checked before `isReplay`: Claude Code 2.1 marks `/compact`'s `<local-command-stdout>`
    // as a replay too, and it must still reach the transcript.
    if let Some(out) = text.and_then(local_command_output) {
        return UserLine::CommandOutput(out);
    }
    if msg["isReplay"].as_bool() == Some(true) {
        return UserLine::Taken(replayed_text(msg));
    }
    match text {
        Some(_) => UserLine::Ignore,
        None => UserLine::ToolResults,
    }
}

/// Contents of the `<local-command-stdout>` / `<local-command-stderr>` blocks in `text`, if any.
fn local_command_output(text: &str) -> Option<String> {
    let mut out = Vec::new();
    for tag in ["local-command-stdout", "local-command-stderr"] {
        let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
        let mut rest = text;
        while let Some((_, after)) = rest.split_once(&open) {
            let Some((body, tail)) = after.split_once(&close) else {
                break;
            };
            if !body.trim().is_empty() {
                out.push(body.trim_matches('\n').to_string());
            }
            rest = tail;
        }
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

/// Marks every line as command output so clients can tell it from the agent's reply.
fn command_output(text: &str) -> String {
    let text = text.trim_end();
    if text.is_empty() {
        return String::new();
    }
    text.split('\n')
        .map(|line| format!("{}{line}\n", ertangle_core::COMMAND_OUTPUT_MARK))
        .collect()
}

/// Whether `msg` is the errored `result` Claude emits after an interrupt we requested.
fn is_interrupt_result(msg: &Value, interrupted: bool) -> bool {
    interrupted
        && msg["is_error"].as_bool().unwrap_or(false)
        && msg["subtype"].as_str() == Some("error_during_execution")
}

/// Parses `rate_limit_event`: each window in `unifiedWindows` has `utilization` (0..1) and `resetsAt` (seconds).
pub(crate) fn parse_rate_limit_event(msg: &Value) -> Option<ertangle_core::Quota> {
    let info = &msg["rate_limit_info"];
    let mut windows: Vec<ertangle_core::QuotaWindow> = Vec::new();
    // `allowed_warning` (approaching limit warning) is still usable; only non-`allowed*` statuses like `rejected` count as exhausted.
    let blocked = |v: &Value| v.as_str().is_some_and(|s| !s.starts_with("allowed"));
    let mut reached = blocked(&info["status"]);
    let warns = |v: &Value| v.as_str() == Some("allowed_warning");
    let mut warning = warns(&info["status"]);
    if let Some(map) = info["unifiedWindows"].as_object() {
        for (key, w) in map {
            let name = match key.as_str() {
                "five_hour" => "5h".to_string(),
                "seven_day" => "7d".to_string(),
                // Only turns on a Fable model carry this window: its weekly allowance.
                ertangle_core::FABLE_WEEKLY_WINDOW_RAW => {
                    ertangle_core::FABLE_WEEKLY_WINDOW.to_string()
                }
                other => other.to_string(),
            };
            let used = w["utilization"].as_f64()? as f32 * 100.0;
            // An exhausted Fable allowance leaves the other models usable; `is_reached_for`
            // judges it by its usage for Fable models.
            if blocked(&w["status"]) && name != ertangle_core::FABLE_WEEKLY_WINDOW {
                reached = true;
            }
            warning |= warns(&w["status"]);
            windows.push(ertangle_core::QuotaWindow {
                name,
                used_percent: used,
                resets_at_ms: w["resetsAt"].as_u64().map(|s| s.saturating_mul(1000)),
            });
        }
    }
    if windows.is_empty() {
        return None;
    }
    windows.sort_by(|a, b| a.name.cmp(&b.name));
    Some(ertangle_core::Quota {
        agent: "claude".into(),
        windows,
        reached,
        warning,
        updated_ms: ertangle_core::now_millis(),
    })
}

/// Builds the cumulative cost of this process from a `result` message.
///
/// `total_cost_usd` is cumulative for the process (including in-process subagents and `/compact`
/// calls). When `modelUsage` is present and non-empty, its per-model entries are likewise
/// process-cumulative and include subagent/compaction usage, so we sum across models and clamp
/// with `prev` for monotonicity. Otherwise we fall back to adding the per-turn `usage` onto `prev`.
/// Input tokens count uncached input, cache reads, and cache writes, since all are billed input.
fn result_cost(msg: &Value, prev: Cost) -> Option<Cost> {
    let usd = msg["total_cost_usd"].as_f64()?;
    if let Some(models) = msg["modelUsage"].as_object().filter(|m| !m.is_empty()) {
        let mut uncached = 0_u64;
        let mut output = 0_u64;
        let mut cache_read = 0_u64;
        let mut cache_write = 0_u64;
        for entry in models.values() {
            uncached = uncached.saturating_add(entry["inputTokens"].as_u64().unwrap_or(0));
            output = output.saturating_add(entry["outputTokens"].as_u64().unwrap_or(0));
            cache_read =
                cache_read.saturating_add(entry["cacheReadInputTokens"].as_u64().unwrap_or(0));
            cache_write =
                cache_write.saturating_add(entry["cacheCreationInputTokens"].as_u64().unwrap_or(0));
        }
        let input = uncached
            .saturating_add(cache_read)
            .saturating_add(cache_write);
        return Some(Cost {
            usd,
            input_tokens: prev.input_tokens.max(input),
            output_tokens: prev.output_tokens.max(output),
            cache_write_tokens: prev.cache_write_tokens.max(cache_write),
            cache_read_tokens: prev.cache_read_tokens.max(cache_read),
            pending_tokens: 0,
            ..Default::default()
        });
    }
    let usage = &msg["usage"];
    let field = |k: &str| usage[k].as_u64().unwrap_or(0);
    let cache_read = field("cache_read_input_tokens");
    let cache_write = field("cache_creation_input_tokens");
    let turn_input = field("input_tokens")
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    Some(Cost {
        usd,
        input_tokens: prev.input_tokens.saturating_add(turn_input),
        output_tokens: prev.output_tokens.saturating_add(field("output_tokens")),
        cache_write_tokens: prev.cache_write_tokens.saturating_add(cache_write),
        cache_read_tokens: prev.cache_read_tokens.saturating_add(cache_read),
        pending_tokens: 0,
        ..Default::default()
    })
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Control handle
// ---------------------------------------------------------------------------

const INIT_REQUEST_ID: &str = "ertangle-init";

const TITLE_REQUEST_PREFIX: &str = "ertangle-title-";

/// Control message asking for a title of `description`, without adding it to the conversation.
fn title_request(description: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": format!("{TITLE_REQUEST_PREFIX}{}", std::process::id()),
        "request": {
            "subtype": "generate_session_title",
            "description": description,
            "persist": false
        }
    })
}

/// Control message whose reply lists the slash commands. `system/init` lists them too, but only
/// arrives after the first prompt.
fn initialize_request() -> Value {
    json!({
        "type": "control_request",
        "request_id": INIT_REQUEST_ID,
        "request": { "subtype": "initialize" }
    })
}

/// Control message for switching models.
fn set_model_request(model: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": format!("ertangle-model-{}", std::process::id()),
        "request": { "subtype": "set_model", "model": model }
    })
}

struct ClaudeControl {
    conn: Arc<Conn>,
    child: Arc<Mutex<Child>>,
}

impl ClaudeControl {
    fn send_interrupt(&self) -> Result<()> {
        self.conn.flush_stream();
        self.conn.interrupted.store(true, Ordering::SeqCst);
        self.conn.send_raw(&json!({
            "type": "control_request",
            "request_id": format!("ertangle-cancel-{}", std::process::id()),
            "request": { "subtype": "interrupt" }
        }))
    }
}

impl AgentControl for ClaudeControl {
    fn request_title(&self, description: &str) -> Result<()> {
        self.conn.send_raw(&title_request(description))
    }

    fn send_input(&self, text: &str) -> Result<()> {
        self.send_input_with(text, &[])
    }

    fn send_input_with(&self, text: &str, atts: &[ertangle_core::Attachment]) -> Result<()> {
        self.conn.set_status(SessionStatus::Busy);
        self.conn
            .command_turn
            .store(is_slash_command(text), Ordering::SeqCst);
        self.conn
            .turn_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_send(&ertangle_core::compose_text(text, atts, false));
        let res = self.conn.send_raw(&json!({
            "type": "user",
            "message": { "role": "user", "content": user_content(text, atts) }
        }));
        if res.is_err() {
            self.conn
                .turn_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .on_send_failed();
        }
        res
    }

    /// Sends an interrupt control message (best-effort; Claude has no public cancellation API).
    fn cancel(&self) -> Result<()> {
        self.conn
            .turn_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_cancel();
        self.send_interrupt()
    }

    /// Claude Code (`--input-format stream-json`) processes buffered stdin user messages by itself
    /// after `interrupt` without needing a resend; keep status `Busy` until they replay and finish.
    fn send_now(&self) -> Result<()> {
        let interrupt = self
            .conn
            .turn_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_send_now();
        if interrupt {
            self.send_interrupt()?;
        }
        Ok(())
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

    /// Claude's per-item permissions are handled by the daemon via `--permission-prompt-tool` (MCP `ertangle_approve`).
    fn resolve_permission(&self, _req: &str, _decision: Decision) -> Result<()> {
        bail!(
            "{}",
            tr!("claude 逐項核准已由 MCP (ertangle_approve) 轉發，此請求無效或已逾時")
        )
    }

    fn transport(&self) -> &'static str {
        "stream-json"
    }

    /// `control_request` for `set_model` (verified working) and `apply_flag_settings` (effortLevel).
    fn set_config(&self, model: Option<&str>, effort: Option<&str>) -> Result<Option<String>> {
        if let Some(e) = effort {
            crate::check_effort(e)?;
        }
        if let Some(m) = model {
            self.conn.send_raw(&set_model_request(m))?;
        }
        if let Some(e) = effort {
            self.conn.send_raw(&json!({
                "type": "control_request",
                "request_id": format!("ertangle-effort-{}", std::process::id()),
                "request": { "subtype": "apply_flag_settings", "settings": { "effortLevel": e } }
            }))?;
        }
        Ok(model.map(str::to_string))
    }
}

// ---------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------

/// Claude's user content: text (including inlined text files) plus base64 image blocks.
/// Text of a replayed user message (`--replay-user-messages`): a plain string or its text blocks.
fn replayed_text(msg: &Value) -> String {
    match msg.pointer("/message/content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn user_content(text: &str, atts: &[ertangle_core::Attachment]) -> Value {
    let mut blocks =
        vec![json!({ "type": "text", "text": ertangle_core::compose_text(text, atts, false) })];
    for a in atts.iter().filter(|a| a.is_image()) {
        if let Some(data) = &a.data {
            blocks.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": a.mime, "data": data }
            }));
        }
    }
    Value::Array(blocks)
}

/// Command-line arguments related to permissions and system prompt (read-only, allowed/disallowed tools, fixed ertangle MCP tools, appended system prompt).
pub fn permission_args(spec: &SessionSpec) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(e) = &spec.effort {
        out.extend(["--effort".to_string(), e.clone()]);
    }
    if let Some(s) = spec.system_append.as_deref().filter(|s| !s.is_empty()) {
        out.extend(["--append-system-prompt".to_string(), s.to_string()]);
    }
    if spec.read_only {
        out.extend(["--permission-mode".into(), "plan".into()]);
    } else {
        out.extend(spec.permission.claude_flags().into_iter().map(String::from));
    }
    // When not bypass, tool calls requiring approval are deferred to ertangle (rule engine / user).
    if spec.mcp_exe.is_some() && spec.permission != ertangle_core::PermissionPolicy::Bypass {
        out.extend([
            "--permission-prompt-tool".into(),
            "mcp__ertangle__ertangle_approve".into(),
            "--permission-prompts".into(),
            "host".into(),
        ]);
    }
    let mut allowed = spec.allowed_tools.clone();
    if spec.mcp_exe.is_some() && spec.permission.auto_approves() {
        allowed.push("mcp__ertangle__*".into());
    }
    if !allowed.is_empty() {
        out.push(format!("--allowedTools={}", allowed.join(",")));
    }
    if !spec.disallowed_tools.is_empty() {
        out.push(format!(
            "--disallowedTools={}",
            spec.disallowed_tools.join(",")
        ));
    }
    out
}

const SUGGESTIONS_FLAG: &str = "--prompt-suggestions";
const SUGGESTIONS_ARG: &str = "--prompt-suggestions=true";
/// Longest wait for `--help` when probing what a `claude` binary supports.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether `prog` knows [`SUGGESTIONS_FLAG`]; an older CLI would exit on it. Answers are cached
/// per binary for the life of the process, failed probes are not.
fn supports_prompt_suggestions(prog: &Path, env: &[(String, String)]) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let lock = || cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(known) = lock().get(prog) {
        return *known;
    }
    let Some(help) = help_output(prog, env) else {
        return false;
    };
    let is_supported = help.contains(SUGGESTIONS_FLAG);
    lock().insert(prog.to_path_buf(), is_supported);
    is_supported
}

/// What `prog --help` prints, or `None` when it fails or takes too long.
fn help_output(prog: &Path, env: &[(String, String)]) -> Option<String> {
    let mut child = Command::new(prog)
        .arg("--help")
        .env_remove("CLAUDECODE")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    // Read while it runs, so a long help text cannot fill the pipe and stall it.
    std::thread::spawn(move || {
        let mut text = String::new();
        let read = stdout.read_to_string(&mut text).map(|_| text);
        // The receiver is gone only after a timeout.
        let _ = tx.send(read);
    });
    let text = rx.recv_timeout(PROBE_TIMEOUT);
    if text.is_err() {
        // Already exited is fine.
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    status.success().then(|| text.ok()?.ok()).flatten()
}

/// Fixed stream-json arguments plus model and resume (`--resume <id>`: reconnects to original conversation; verified ID does not change).
fn base_args(spec: &SessionSpec) -> Vec<String> {
    let mut out: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // Echoes each stdin user message once Claude takes it (`isReplay`), mid-turn included.
        "--replay-user-messages",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if let Some(m) = &spec.model {
        out.extend(["--model".to_string(), m.clone()]);
    }
    if let Some(id) = &spec.resume {
        out.extend(["--resume".to_string(), id.clone()]);
    }
    if spec.prompt_suggestions {
        // `=true`: the value is optional, so a bare flag could take the next argument.
        out.push(SUGGESTIONS_ARG.to_string());
    }
    out
}

pub fn start(mut spec: SessionSpec, tx: Sender<AgentEvent>) -> Result<Box<dyn AgentControl>> {
    let prog = match spec.bin.as_deref() {
        Some(b) => crate::which(b).with_context(|| tr!("找不到指定的執行檔 `{b}`", b = b))?,
        None => crate::agent_bin("claude", "ERTANGLE_CLAUDE_BIN")
            .with_context(|| tr!("找不到 `{prog}`", prog = "claude"))?,
    };
    spec.prompt_suggestions =
        spec.prompt_suggestions && supports_prompt_suggestions(&prog, &spec.env);
    let mut raw_args = base_args(&spec);
    raw_args.extend(permission_args(&spec));
    if let Some(exe) = &spec.mcp_exe {
        let mcp_cfg = json!({
            "mcpServers": {
                "ertangle": {
                    "command": exe.to_string_lossy(),
                    "args": spec.mcp_args()
                }
            }
        });
        raw_args.push(format!("--mcp-config={mcp_cfg}"));
    }
    raw_args.extend(spec.args.iter().cloned());
    let (wrapped_prog, wrapped_args) = crate::sandbox::maybe_wrap_command(
        &prog.to_string_lossy(),
        raw_args,
        spec.outer_sandbox.as_ref(),
    )?;
    let mut cmd = Command::new(&wrapped_prog);
    cmd.args(&wrapped_args);
    cmd.current_dir(&spec.cwd)
        .env_remove("CLAUDECODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().with_context(|| tr!("無法啟動 `claude`"))?;
    let stdin = child
        .stdin
        .take()
        .with_context(|| tr!("取得 claude stdin 失敗"))?;
    let stderr_tail = child.stderr.take().map(crate::stderr::StderrTail::spawn);
    let stdout = child
        .stdout
        .take()
        .with_context(|| tr!("取得 claude stdout 失敗"))?;

    let conn = Arc::new(Conn {
        stdin: Mutex::new(stdin),
        stream: Mutex::new(StreamBuf::default()),
        interrupted: AtomicBool::new(false),
        turn_queue: Mutex::new(TurnQueueState::default()),
        command_turn: AtomicBool::new(false),
        in_turn: AtomicBool::new(false),
        input_total: AtomicU64::new(0),
        output_total: AtomicU64::new(0),
        cache_write_total: AtomicU64::new(0),
        cache_read_total: AtomicU64::new(0),
        saw_delta: AtomicBool::new(false),
        tx: tx.clone(),
    });

    {
        let conn = conn.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) => conn.on_line(&l),
                    Err(_) => break,
                }
            }
        });
    }

    let child = Arc::new(Mutex::new(child));
    {
        let child = child.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            // Poll with try_wait: do not hold lock during blocking wait, otherwise kill() will deadlock.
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

    let control = ClaudeControl { conn, child };
    // Best-effort: without it the commands still arrive after the first prompt.
    if let Err(e) = control.conn.send_raw(&initialize_request()) {
        tracing::debug!("claude initialize: {e:#}");
    }
    if let Some(p) = &spec.initial_prompt {
        control.send_input_with(p, &spec.initial_attachments)?;
    }
    Ok(Box::new(control))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn command_output_comes_from_synthetic_and_tagged_messages() {
        assert!(is_slash_command("/context"));
        assert!(!is_slash_command("/tmp/x is broken"));
        assert!(!is_slash_command("hello"));
        let synthetic = json!({"message":{"model":"<synthetic>",
            "content":[{"type":"text","text":"## Context\n| a |"}]}});
        let text = synthetic_text(&synthetic).unwrap();
        assert_eq!(command_output(&text), "⎿ ## Context\n⎿ | a |\n");
        assert_eq!(
            synthetic_text(&json!({"message":{"model":"claude-x","content":[]}})),
            None
        );
        let tagged = "<local-command-stdout>Compacted\n</local-command-stdout>\
                      <local-command-stderr>oops</local-command-stderr>";
        assert_eq!(
            local_command_output(tagged).as_deref(),
            Some("Compacted\noops")
        );
        assert_eq!(
            local_command_output("<command-name>/x</command-name>"),
            None
        );
        assert_eq!(
            local_command_output("<local-command-stdout></local-command-stdout>"),
            None
        );
        assert_eq!(command_output("\n"), "");
    }

    #[test]
    fn parses_result_cost() {
        let msg = json!({
            "type":"result","subtype":"success","is_error":false,
            "total_cost_usd":0.5,
            "usage":{"input_tokens":10,"cache_read_input_tokens":5,"output_tokens":20}
        });
        let c = result_cost(&msg, Cost::default()).unwrap();
        assert_eq!(c.input_tokens, 15);
        assert_eq!(c.output_tokens, 20);
        assert_eq!(c.cache_write_tokens, 0);
        assert_eq!(c.cache_read_tokens, 5);
        assert!((c.usd - 0.5).abs() < 1e-9);
    }

    #[test]
    fn result_cost_accumulates_turns_and_counts_cache_writes() {
        let msg = json!({
            "type":"result","subtype":"success","is_error":false,
            "total_cost_usd":1.25,
            "usage":{"input_tokens":3,"cache_read_input_tokens":100,
                     "cache_creation_input_tokens":40,"output_tokens":7}
        });
        let prev = Cost {
            usd: 0.5,
            input_tokens: 1000,
            output_tokens: 50,
            cache_write_tokens: 200,
            cache_read_tokens: 700,
            pending_tokens: 0,
            ..Default::default()
        };
        let c = result_cost(&msg, prev).unwrap();
        assert_eq!(c.input_tokens, 1143);
        assert_eq!(c.output_tokens, 57);
        assert_eq!(c.cache_write_tokens, 240);
        assert_eq!(c.cache_read_tokens, 800);
        assert!((c.usd - 1.25).abs() < 1e-9);
        assert!(result_cost(&json!({"type":"result"}), prev).is_none());
    }

    #[test]
    fn result_cost_uses_model_usage_across_models() {
        let msg = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "total_cost_usd": 2.5,
            "usage": {
                "input_tokens": 5,
                "cache_read_input_tokens": 100,
                "cache_creation_input_tokens": 20,
                "output_tokens": 10
            },
            "modelUsage": {
                "claude-sonnet-4-6": {
                    "inputTokens": 10,
                    "outputTokens": 200,
                    "cacheReadInputTokens": 1000,
                    "cacheCreationInputTokens": 300,
                    "costUSD": 2.0,
                    "contextWindow": 200000
                },
                "claude-haiku-4-5": {
                    "inputTokens": 40,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 500,
                    "cacheCreationInputTokens": 100,
                    "costUSD": 0.5,
                    "contextWindow": 200000
                }
            }
        });
        let c = result_cost(&msg, Cost::default()).unwrap();
        // input_tokens = (10 + 40) + (1000 + 500) + (300 + 100) = 1950
        assert_eq!(c.input_tokens, 1950);
        assert_eq!(c.output_tokens, 250);
        assert_eq!(c.cache_read_tokens, 1500);
        assert_eq!(c.cache_write_tokens, 400);
        assert!((c.usd - 2.5).abs() < 1e-9);
    }

    #[test]
    fn result_cost_model_usage_is_monotonic_and_empty_falls_back() {
        let prev = Cost {
            usd: 1.0,
            input_tokens: 5000,
            output_tokens: 500,
            cache_write_tokens: 1000,
            cache_read_tokens: 3000,
            pending_tokens: 0,
            ..Default::default()
        };
        let smaller = json!({
            "type": "result",
            "total_cost_usd": 1.1,
            "modelUsage": {
                "claude-haiku-4-5": {
                    "inputTokens": 10,
                    "outputTokens": 20,
                    "cacheReadInputTokens": 100,
                    "cacheCreationInputTokens": 50
                }
            }
        });
        let c = result_cost(&smaller, prev).unwrap();
        assert_eq!(c.input_tokens, 5000);
        assert_eq!(c.output_tokens, 500);
        assert_eq!(c.cache_write_tokens, 1000);
        assert_eq!(c.cache_read_tokens, 3000);

        let empty_mu = json!({
            "type": "result",
            "total_cost_usd": 1.2,
            "usage": {
                "input_tokens": 3,
                "cache_read_input_tokens": 10,
                "cache_creation_input_tokens": 2,
                "output_tokens": 4
            },
            "modelUsage": {}
        });
        let c2 = result_cost(&empty_mu, prev).unwrap();
        assert_eq!(c2.input_tokens, 5015);
        assert_eq!(c2.output_tokens, 504);
        assert_eq!(c2.cache_write_tokens, 1002);
        assert_eq!(c2.cache_read_tokens, 3010);
    }

    #[test]
    fn interrupt_result_is_not_a_failure() {
        let err = json!({"type":"result","subtype":"error_during_execution","is_error":true});
        assert!(is_interrupt_result(&err, true));
        assert!(!is_interrupt_result(&err, false));
        let ok = json!({"type":"result","subtype":"success","is_error":false});
        assert!(!is_interrupt_result(&ok, true));
        let other = json!({"type":"result","subtype":"error_max_turns","is_error":true});
        assert!(!is_interrupt_result(&other, true));
    }

    fn spec_for_args() -> SessionSpec {
        SessionSpec {
            id: "s".into(),
            kind: ertangle_core::AgentKind::ClaudeCode,
            cwd: std::env::temp_dir(),
            transport: ertangle_protocol::Transport::Structured,
            bin: None,
            args: vec![],
            model: None,
            effort: None,
            allowed_tools: vec!["Read".into(), "Grep".into()],
            disallowed_tools: vec!["Bash".into()],
            read_only: false,
            sandbox: None,
            outer_sandbox: None,
            env: vec![],
            permission: ertangle_core::PermissionPolicy::Auto,
            mcp_exe: Some("/bin/ertangle".into()),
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

    #[test]
    fn prompt_suggestions_flag_follows_the_spec() {
        let mut spec = spec_for_args();
        let flag = SUGGESTIONS_ARG.to_string();
        assert!(!base_args(&spec).contains(&flag));
        spec.prompt_suggestions = true;
        assert!(base_args(&spec).contains(&flag));
    }

    #[test]
    fn permission_args_merge_allowed_tools_with_mcp() {
        let a = permission_args(&spec_for_args());
        assert!(
            a.contains(&"--allowedTools=Read,Grep,mcp__ertangle__*".to_string()),
            "{a:?}"
        );
        assert!(a.contains(&"--disallowedTools=Bash".to_string()));
        let mut s = spec_for_args();
        s.read_only = true;
        let a = permission_args(&s);
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "plan"]));
    }

    #[test]
    fn user_content_adds_image_block_and_embeds_text_files() {
        let atts = vec![
            ertangle_core::Attachment {
                name: "p.png".into(),
                mime: "image/png".into(),
                data: Some("QUJD".into()),
                ..Default::default()
            },
            ertangle_core::Attachment {
                name: "n.txt".into(),
                mime: "text/plain".into(),
                text: Some("hi".into()),
                ..Default::default()
            },
        ];
        let c = user_content("看", &atts);
        let arr = c.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(arr[0]["text"].as_str().unwrap().contains("hi"));
        assert_eq!(arr[1]["type"], "image");
        assert_eq!(arr[1]["source"]["media_type"], "image/png");
        assert_eq!(arr[1]["source"]["data"], "QUJD");
    }

    #[test]
    fn parses_real_rate_limit_event() {
        let msg: Value = serde_json::from_str(
            r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1794543000,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.39,"resetsAt":1794543000,"status":"allowed"},"seven_day":{"utilization":0.22,"resetsAt":1795042800,"status":"allowed"}}}}"#,
        )
        .unwrap();
        let q = parse_rate_limit_event(&msg).unwrap();
        assert_eq!(q.agent, "claude");
        assert_eq!(q.windows.len(), 2);
        let h5 = q.windows.iter().find(|w| w.name == "5h").unwrap();
        assert!((h5.used_percent - 39.0).abs() < 0.01);
        assert_eq!(h5.resets_at_ms, Some(1794543000 * 1000));
        assert!(!q.reached);
        let blocked = serde_json::json!({"rate_limit_info":{"status":"rejected","unifiedWindows":{"five_hour":{"utilization":1.0,"resetsAt":1,"status":"rejected"}}}});
        assert!(parse_rate_limit_event(&blocked).unwrap().reached);
        let warning = serde_json::json!({"rate_limit_info":{"status":"allowed_warning","unifiedWindows":{"seven_day":{"utilization":0.76,"resetsAt":1,"status":"allowed_warning"}}}});
        let wq = parse_rate_limit_event(&warning).unwrap();
        assert!(!wq.reached && wq.warning);
        assert!(!q.warning);
    }

    #[test]
    fn fable_turns_report_their_weekly_window_under_a_readable_name() {
        let msg = serde_json::json!({"rate_limit_info":{"status":"allowed","unifiedWindows":{
            "five_hour":{"utilization":0.02,"resetsAt":1797114600,"status":"allowed"},
            "seven_day":{"utilization":0.14,"resetsAt":1797462000,"status":"allowed"},
            "seven_day_overage_included":{"utilization":0.03,"resetsAt":1797462000,"status":"allowed"}}}});
        let q = parse_rate_limit_event(&msg).unwrap();
        let fable = q
            .windows
            .iter()
            .find(|w| w.name == ertangle_core::FABLE_WEEKLY_WINDOW)
            .unwrap();
        assert!((fable.used_percent - 3.0).abs() < 0.01);
        assert_eq!(q.windows.len(), 3);
    }

    #[test]
    fn replayed_user_messages_are_requested_and_read() {
        assert!(base_args(&spec_for_args())
            .iter()
            .any(|a| a == "--replay-user-messages"));
        // As echoed by Claude Code 2.1 once it takes a message sent mid-turn.
        let blocks = json!({"type":"user","isReplay":true,"message":{"role":"user",
            "content":[{"type":"text","text":"SECOND"},{"type":"image","source":{}}]}});
        assert_eq!(replayed_text(&blocks), "SECOND");
        let plain = json!({"type":"user","isReplay":true,"message":{"content":"/context"}});
        assert_eq!(replayed_text(&plain), "/context");
        assert_eq!(replayed_text(&json!({"type":"user"})), "");
    }

    #[test]
    fn replayed_local_command_output_still_reaches_the_transcript() {
        // Shape seen live from Claude Code 2.1.346 after `/compact` with --replay-user-messages.
        let compact = json!({"type":"user","isReplay":true,"message":{"role":"user",
            "content":"<local-command-stdout>Compacted </local-command-stdout>"}});
        assert_eq!(
            user_line(&compact),
            UserLine::CommandOutput("Compacted ".into())
        );
        let prompt = json!({"type":"user","isReplay":true,"message":{"role":"user",
            "content":[{"type":"text","text":"reply with hi"}]}});
        assert_eq!(user_line(&prompt), UserLine::Taken("reply with hi".into()));
        let tools = json!({"type":"user","message":{"content":[{"type":"tool_result"}]}});
        assert_eq!(user_line(&tools), UserLine::ToolResults);
        let plain = json!({"type":"user","message":{"content":"summary"}});
        assert_eq!(user_line(&plain), UserLine::Ignore);
    }

    #[test]
    fn resume_flag_added_only_when_resuming() {
        let mut s = spec_for_args();
        assert!(!base_args(&s).iter().any(|a| a == "--resume"));
        s.resume = Some("abc-123".into());
        let a = base_args(&s);
        assert!(a.windows(2).any(|w| w == ["--resume", "abc-123"]), "{a:?}");
    }

    #[test]
    fn effort_flag_added() {
        let mut s = spec_for_args();
        s.effort = Some("high".into());
        let a = permission_args(&s);
        assert!(a.windows(2).any(|w| w == ["--effort", "high"]), "{a:?}");
    }

    #[test]
    fn system_append_flag_added_only_when_present() {
        let s = spec_for_args();
        let a = permission_args(&s);
        assert!(!a.iter().any(|x| x == "--append-system-prompt"), "{a:?}");

        let mut s2 = spec_for_args();
        s2.system_append = Some("collab text".into());
        let a2 = permission_args(&s2);
        assert!(
            a2.windows(2)
                .any(|w| w == ["--append-system-prompt", "collab text"]),
            "{a2:?}"
        );
    }

    #[test]
    fn prompt_tool_flag_added_unless_bypass() {
        let a = permission_args(&spec_for_args());
        assert!(a.windows(2).any(|w| w
            == [
                "--permission-prompt-tool",
                "mcp__ertangle__ertangle_approve"
            ]));
        assert!(a.windows(2).any(|w| w == ["--permission-prompts", "host"]));
        let mut s = spec_for_args();
        s.permission = ertangle_core::PermissionPolicy::Bypass;
        assert!(!permission_args(&s)
            .iter()
            .any(|x| x.contains("permission-prompt-tool")));
        assert!(!permission_args(&s)
            .iter()
            .any(|x| x.contains("permission-prompts")));
    }

    #[test]
    fn truncates_long_tool_output() {
        let s = "x".repeat(10);
        assert_eq!(truncate(&s, 4), "xxxx…");
        assert_eq!(truncate("abc", 4), "abc");
    }

    #[test]
    fn set_model_request_shape() {
        let v = set_model_request("opus");
        assert_eq!(v["type"], "control_request");
        assert_eq!(v["request"]["subtype"], "set_model");
        assert_eq!(v["request"]["model"], "opus");
    }

    fn busy_queue(unread: &[&str]) -> TurnQueueState {
        let mut q = TurnQueueState::default();
        q.on_send("first");
        assert_eq!(q.on_taken("first"), ["first"]);
        for t in unread {
            q.on_send(t);
        }
        q
    }

    #[test]
    fn send_now_holds_idle_until_a_joined_replay_is_answered() {
        let mut q = busy_queue(&["a\nsecond line", "b"]);
        assert!(q.on_send_now());
        assert!(
            !q.on_result(true, true),
            "no Idle after the interrupted turn"
        );
        // Claude 2.1.347 replays prompts that waited together as one message.
        assert_eq!(q.on_taken("a\nsecond line\nb"), ["a\nsecond line", "b"]);
        assert!(q.on_result(false, false));
    }

    #[test]
    fn send_now_holds_idle_across_separate_replays() {
        let mut q = busy_queue(&["a", "ab"]);
        assert!(q.on_send_now());
        assert!(!q.on_result(true, true));
        assert_eq!(q.on_taken("a"), ["a"]);
        assert!(!q.on_result(false, false), "the second is still unread");
        assert_eq!(q.on_taken("ab"), ["ab"]);
        assert!(q.on_result(false, false));
    }

    #[test]
    fn slash_commands_without_a_replay_do_not_hold_idle_forever() {
        let mut q = TurnQueueState::default();
        q.on_send("/context");
        assert!(q.on_result(false, false));
        assert!(q.unread.is_empty());

        let mut q = busy_queue(&["/context", "c"]);
        assert!(q.on_send_now());
        assert!(!q.on_result(true, true));
        assert!(!q.on_result(false, false), "/context ended, c is unread");
        assert_eq!(q.on_taken("c"), ["c"]);
        assert!(q.on_result(false, false));
    }

    #[test]
    fn an_unrecognised_replay_still_lets_the_session_go_idle() {
        let mut q = busy_queue(&["a"]);
        assert!(q.on_send_now());
        assert!(!q.on_result(true, true));
        assert_eq!(q.on_taken("reworded"), ["a"]);
        assert!(q.on_result(false, false));
    }

    #[test]
    fn send_now_interrupts_only_once_and_only_for_unread_prompts() {
        let mut q = busy_queue(&[]);
        assert!(!q.on_send_now(), "nothing is waiting");
        q.on_send("a");
        q.on_send("b");
        assert!(q.on_send_now());
        assert!(!q.on_send_now(), "the first interrupt is still running");
        assert!(!q.on_result(true, true));
        q.on_taken("a");
        assert!(q.on_send_now(), "b can still be hurried later");
    }

    #[test]
    fn a_message_left_unread_by_a_turn_starts_the_next_one() {
        let mut q = TurnQueueState::default();
        q.on_send("a");
        assert_eq!(q.on_taken("a"), ["a"]);
        assert!(!q.next_opens_turn);
        q.on_send("b");
        assert!(q.on_send_now());
        assert!(!q.on_result(true, false));
        assert!(q.next_opens_turn);
        q.next_opens_turn = false;
        assert_eq!(q.on_taken("b"), ["b"]);
        assert!(q.on_result(false, false));
        assert!(!q.next_opens_turn);
    }

    /// A `Conn` writing to `cat`, which only has to swallow what is sent.
    fn conn() -> (Conn, mpsc::Receiver<AgentEvent>, std::process::Child) {
        let mut child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let conn = Conn {
            stdin: Mutex::new(stdin),
            stream: Mutex::new(StreamBuf::default()),
            saw_delta: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            turn_queue: Mutex::new(TurnQueueState::default()),
            command_turn: AtomicBool::new(false),
            in_turn: AtomicBool::new(false),
            input_total: AtomicU64::new(0),
            output_total: AtomicU64::new(0),
            cache_write_total: AtomicU64::new(0),
            cache_read_total: AtomicU64::new(0),
            tx,
        };
        (conn, rx, child)
    }

    fn taken(rx: &mpsc::Receiver<AgentEvent>) -> Vec<(String, bool)> {
        rx.try_iter()
            .filter_map(|ev| match ev {
                AgentEvent::PromptTaken { text, new_turn } => Some((text, new_turn)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn only_the_first_of_joined_prompts_opens_the_next_turn() {
        let (conn, rx, mut child) = conn();
        {
            let mut q = conn.turn_queue.lock().unwrap();
            q.on_send("a");
            q.on_send("b");
            q.on_send("c");
        }
        let replay = |text: &str| {
            let line = json!({"type":"user","isReplay":true,
                "message":{"role":"user","content":text}});
            conn.on_line(&line.to_string());
        };
        replay("a");
        assert_eq!(taken(&rx), [("a".to_string(), false)]);
        assert!(conn.turn_queue.lock().unwrap().on_send_now());
        conn.interrupted.store(true, Ordering::SeqCst);
        conn.on_line(
            &json!({"type":"result","subtype":"error_during_execution","is_error":true})
                .to_string(),
        );
        replay("b\nc");
        assert_eq!(
            taken(&rx),
            [("b".to_string(), true), ("c".to_string(), false)]
        );
        drop(conn);
        child.wait().unwrap();
    }

    #[test]
    fn cancel_after_send_now_and_failures_do_not_hold_idle() {
        let mut q = busy_queue(&["a"]);
        assert!(q.on_send_now());
        q.on_cancel();
        assert!(q.on_result(true, true));

        let mut q = busy_queue(&["a"]);
        assert!(q.on_send_now());
        assert!(!q.on_result(false, true), "reported as Failed, not Idle");
        assert!(q.unread.is_empty() && !q.send_now_active);
    }
}
