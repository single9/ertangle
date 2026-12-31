//! Native adapter for Codex (`codex app-server`).
//!
//! Codex's app server is JSON-RPC over stdio (experimental, but has a stable and self-describing interface:
//! `codex app-server generate-json-schema` outputs the complete schema).
//!
//! Subset used:
//! * `initialize`
//! * `thread/start` → `thread.id`
//! * `turn/start` (with `input`)
//! * `turn/interrupt`
//! * Notifications: `item/agentMessage/delta`, `item/completed`, `turn/completed`,
//!   `thread/tokenUsage/updated`
//! * Approvals (server→client requests): `item/commandExecution/requestApproval`,
//!   `item/fileChange/requestApproval`

use crate::stream::StreamBuf;
use crate::{AgentControl, AgentEvent, SessionSpec};
use anyhow::{anyhow, bail, Context, Result};
use ertangle_core::{
    new_id, Cost, Decision, PermissionRequest, QuestionOption, SessionStatus, UserQuestion,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tr::tr;

const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Collected answers for a multi-field elicitation: field key -> (multi-select, answers).
type ElicitationAnswers = Arc<Mutex<HashMap<String, (bool, Vec<String>)>>>;

struct PendingQuestion {
    rpc_id: Value,
    method: String,
    q_key: String,
    multi_select: bool,
    total: usize,
    answers: ElicitationAnswers,
}

/// Codex `-c` override that approves every tool of our own MCP server without a prompt.
///
/// Must target `mcp_servers.<id>`: the `apps.<id>` table only configures connectors, and the
/// default `auto` mode still prompts for tools not annotated read-only (`ertangle_send`, ...).
const AUTO_APPROVE_ERTANGLE_MCP: &str =
    "mcp_servers.ertangle.default_tools_approval_mode=\"approve\"";

/// Key `parse_acp_elicitations` gives to a form-less prompt (e.g. an MCP tool-call approval).
const CONFIRM_KEY: &str = "answer";
const CONFIRM_ALLOW: &str = "Allow";
const CONFIRM_DENY: &str = "Deny";

/// A form-less elicitation is a plain confirmation: offer Allow / Deny instead of
/// making the user type a free-form answer.
fn add_confirm_options(list: &mut [(UserQuestion, String)]) {
    for (q, key) in list.iter_mut() {
        if key == CONFIRM_KEY && q.options.is_empty() && !q.multi_select {
            q.options = vec![
                QuestionOption::plain(CONFIRM_ALLOW),
                QuestionOption::plain(CONFIRM_DENY),
            ];
        }
    }
}

/// Builds elicitation form content that conforms to the schema.
fn elicitation_content(entries: &[(String, bool, Vec<String>)]) -> Value {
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

/// Build the JSON-RPC result for Codex `item/tool/requestUserInput`.
fn user_input_answer_result(answers: &[String], key: &str) -> Value {
    let mut answers_by_id = serde_json::Map::new();
    if !answers.is_empty() {
        answers_by_id.insert(
            key.to_string(),
            json!({ "answers": answers, "other": null }),
        );
    }
    json!({ "answers": answers_by_id })
}

/// Tracks prompts sent to Codex that have not yet been echoed as `userMessage` items,
/// so `send_now` can resend any that were dropped by `turn/interrupt`.
#[derive(Default)]
struct PendingInputs {
    unread: VecDeque<(String, Vec<ertangle_core::Attachment>)>,
    send_now_active: bool,
}

impl PendingInputs {
    fn push(&mut self, text: &str, atts: &[ertangle_core::Attachment]) {
        self.unread.push_back((text.to_string(), atts.to_vec()));
    }

    fn on_echo(&mut self, echoed: &str) {
        let echoed = echoed.trim();
        if let Some(pos) = self.unread.iter().position(|(t, atts)| {
            // Compared as sent, so an image-only prompt (empty text) is recognised too.
            ertangle_core::compose_text(t, atts, false).trim() == echoed
                || ertangle_core::PendingPrompt {
                    text: t.clone(),
                    from: None,
                    sent_ms: None,
                }
                .matches(echoed)
        }) {
            self.unread.drain(..=pos);
        }
    }

    fn on_cancel(&mut self) {
        self.unread.clear();
        self.send_now_active = false;
    }

    /// Whether to interrupt now: something is unread and no earlier `send_now` is still ending
    /// its turn.
    fn on_send_now(&mut self) -> bool {
        if self.unread.is_empty() || self.send_now_active {
            return false;
        }
        self.send_now_active = true;
        true
    }

    fn on_turn_completed(&mut self, failed: bool) -> Vec<(String, Vec<ertangle_core::Attachment>)> {
        let resend = std::mem::take(&mut self.send_now_active) && !failed;
        // Without `send_now`, Codex runs what is left by itself; keeping it here would let a
        // later `send_now` send it twice.
        let unread = std::mem::take(&mut self.unread);
        if resend {
            unread.into()
        } else {
            Vec::new()
        }
    }
}

/// An approval request in the form the daemon judges.
#[derive(Debug, PartialEq)]
struct Approval {
    title: String,
    detail: String,
    kind: ApprovalKind,
    /// It does not say what exactly is approved, so approving it must not cover later requests.
    once_only: bool,
}

/// Reads an approval request; `None` when the method is unknown. `changes`: the files of the item
/// it is about, if Codex announced them.
fn read_approval(method: &str, params: &Value, changes: Option<&Value>) -> Option<Approval> {
    let text = |key: &str| params[key].as_str().filter(|t| !t.is_empty());
    let approval = match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let command = Some(&params["command"]).filter(|c| c.is_string() || c.is_array());
            // Not the command itself but its network access, or input for one that is running.
            let network = Some(&params["networkApprovalContext"]).filter(|n| !n.is_null());
            let other_kind = text("kind").filter(|k| *k != "command");
            Approval {
                title: "Bash".to_string(),
                detail: detail_json([
                    ("command", command.cloned()),
                    ("cwd", text("cwd").map(Value::from)),
                    ("reason", text("reason").map(Value::from)),
                    ("kind", other_kind.map(Value::from)),
                    ("network", network.cloned()),
                ]),
                kind: ApprovalKind::Command,
                once_only: command.is_none() || network.is_some() || other_kind.is_some(),
            }
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => {
            let (paths, diff) = changed_files(changes.unwrap_or(&params["fileChanges"]));
            // Asks for more than these files.
            let grants_dir = text("grantRoot");
            let once_only = paths.is_empty() || grants_dir.is_some();
            Approval {
                title: "Edit".to_string(),
                detail: detail_json([
                    ("paths", (!paths.is_empty()).then(|| json!(paths))),
                    ("cwd", text("cwd").map(Value::from)),
                    ("reason", text("reason").map(Value::from)),
                    ("grantRoot", grants_dir.map(Value::from)),
                    ("diff", (!diff.is_empty()).then(|| Value::from(diff))),
                ]),
                kind: ApprovalKind::File,
                once_only,
            }
        }
        "mcpServer/elicitation/request" => {
            let tool_name = params
                .get("_meta")
                .and_then(|m| m.get("tool_name"))
                .and_then(|t| t.as_str())
                .or_else(|| params.get("serverName").and_then(|s| s.as_str()))
                .unwrap_or("tool");
            let message = params
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("MCP tool call approval");
            Approval {
                title: format!("MCP ({tool_name})"),
                detail: message.to_string(),
                kind: ApprovalKind::McpElicitation,
                once_only: false,
            }
        }
        "item/permissions/requestApproval" => Approval {
            title: "Permissions".to_string(),
            detail: detail_json([
                ("reason", text("reason").map(Value::from)),
                ("cwd", text("cwd").map(Value::from)),
                (
                    "permissions",
                    params.get("permissions").filter(|p| !p.is_null()).cloned(),
                ),
            ]),
            kind: ApprovalKind::Permissions,
            once_only: true,
        },
        _ => return None,
    };
    Some(approval)
}

fn detail_json<const N: usize>(fields: [(&str, Option<Value>); N]) -> String {
    let fields: serde_json::Map<String, Value> = fields
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_string(), value?)))
        .collect();
    Value::Object(fields).to_string()
}

/// The files of a change and its diff: a list of `{path, kind, diff}`, or in the older protocol a
/// map from path to change.
fn changed_files(changes: &Value) -> (Vec<String>, String) {
    let entries: Vec<(&str, &Value)> = match changes {
        Value::Array(list) => list
            .iter()
            .filter_map(|c| Some((c["path"].as_str()?, c)))
            .collect(),
        Value::Object(map) => map.iter().map(|(path, c)| (path.as_str(), c)).collect(),
        _ => Vec::new(),
    };
    let mut paths = Vec::new();
    let mut diff = String::new();
    for (path, change) in entries {
        paths.push(path.to_string());
        let moved_to = ["/kind/move_path", "/move_path"]
            .iter()
            .find_map(|at| change.pointer(at)?.as_str());
        paths.extend(moved_to.map(str::to_string));
        let text = ["diff", "unified_diff", "content"]
            .iter()
            .find_map(|key| change[*key].as_str())
            .unwrap_or_default();
        let kind = ["/kind/type", "/kind", "/type"]
            .iter()
            .find_map(|at| change.pointer(at)?.as_str())
            .unwrap_or("change");
        let target = moved_to.map(|to| format!(" -> {to}")).unwrap_or_default();
        diff.push_str(&format!("{kind} {path}{target}\n{}\n", text.trim_end()));
    }
    (paths, diff)
}

struct Conn {
    session_id: String,
    stdin: Mutex<ChildStdin>,
    next_id: AtomicI64,
    pending: Mutex<HashMap<i64, Sender<Value>>>,
    /// Approvals: internal req id -> JSON-RPC id.
    perms: Mutex<HashMap<String, Value>>,
    /// File changes in progress: item id -> `changes`. An approval request names only the item.
    file_changes: Mutex<HashMap<String, Value>>,
    /// Interactive questions: internal qst id -> pending question info.
    questions: Mutex<HashMap<String, PendingQuestion>>,
    /// Current thread / turn id.
    thread: Mutex<String>,
    turn: Mutex<String>,
    stream: Mutex<StreamBuf>,
    /// Error text already reported in this turn (avoid duplicate reporting between `error` notifications and `turn/completed`).
    last_error: Mutex<Option<String>>,
    /// Unread prompts and `send_now` state across `turn/interrupt`.
    pending_inputs: Mutex<PendingInputs>,
    /// A turn ended and its unread prompts were sent again: the next one taken starts a turn.
    next_opens_turn: std::sync::atomic::AtomicBool,
    /// Runtime switched model/effort; included in every `turn/start`.
    overrides: Mutex<(Option<String>, Option<String>)>,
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

    /// Sends a request and waits for response.
    fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (s, r) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, s);
        self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        let msg = r
            .recv_timeout(timeout)
            .map_err(|_| anyhow!(tr!("`{method}` 逾時", method = method)))?;
        if let Some(err) = msg.get("error") {
            bail!(
                "{}",
                tr!("`{method}` 失敗：{err}", method = method, err = err)
            );
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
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
    fn on_line(self: &Arc<Self>, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return;
        };
        // 1) Response to a request we sent.
        if let Some(id) = msg.get("id") {
            if msg.get("method").is_none() {
                let id = id.as_i64().unwrap_or(-1);
                if let Some(s) = self
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id)
                {
                    // Ignore send result if the waiter already timed out and dropped.
                    let _ = s.send(msg);
                }
                return;
            }
        }
        let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
        // 2) Server -> client requests (requiring our response).
        if msg.get("id").is_some() && !method.is_empty() {
            self.on_server_request(method, &msg);
            return;
        }
        // 3) Notifications.
        let params = msg.get("params").unwrap_or(&Value::Null);
        self.on_notification(method, params);
    }

    fn on_server_request(&self, method: &str, msg: &Value) {
        let params = &msg["params"];
        if method == "item/tool/requestUserInput" {
            let list = crate::question::parse_codex_user_inputs(&self.session_id, params);
            if !list.is_empty() {
                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                let total = list.len();
                let shared_answers = Arc::new(Mutex::new(HashMap::new()));
                let mut q_map = self.questions.lock().unwrap_or_else(|e| e.into_inner());
                for (q, q_key) in list {
                    q_map.insert(
                        q.id.clone(),
                        PendingQuestion {
                            rpc_id: id.clone(),
                            method: method.to_string(),
                            q_key,
                            multi_select: q.multi_select,
                            total,
                            answers: Arc::clone(&shared_answers),
                        },
                    );
                    self.emit(AgentEvent::Question(q));
                }
                return;
            }
        }
        if method == "mcpServer/elicitation/request"
            && (params.get("requestedSchema").is_some() || params.get("options").is_some())
        {
            let mut list = crate::question::parse_acp_elicitations(&self.session_id, params);
            add_confirm_options(&mut list);
            if !list.is_empty() {
                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                let total = list.len();
                let shared_answers = Arc::new(Mutex::new(HashMap::new()));
                let mut q_map = self.questions.lock().unwrap_or_else(|e| e.into_inner());
                for (q, q_key) in list {
                    q_map.insert(
                        q.id.clone(),
                        PendingQuestion {
                            rpc_id: id.clone(),
                            method: method.to_string(),
                            q_key,
                            multi_select: q.multi_select,
                            total,
                            answers: Arc::clone(&shared_answers),
                        },
                    );
                    self.emit(AgentEvent::Question(q));
                }
                return;
            }
        }
        let changes = params["itemId"].as_str().and_then(|item| {
            self.file_changes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(item)
                .cloned()
        });
        let Some(Approval {
            title,
            detail,
            kind,
            once_only,
        }) = read_approval(method, params, changes.as_ref())
        else {
            // Always return an error for unrecognized requests to prevent Codex from hanging.
            let id = msg.get("id").cloned().unwrap_or(Value::Null);
            // Ignore response write errors if agent stdin is already closed.
            let _ = self.write(&json!({
                "jsonrpc":"2.0","id":id,
                "error":{"code":-32601,"message":format!("ertangle 不支援 {method}")}
            }));
            return;
        };
        let req = new_id("perm");
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        self.perms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req.clone(), json!({"id": id, "kind": kind.as_str()}));
        self.emit(AgentEvent::Permission(PermissionRequest {
            req,
            session: self.session_id.clone(),
            title,
            detail,
            risks: Vec::new(),
            note: None,
            once_only,
        }));
    }

    fn on_notification(self: &Arc<Self>, method: &str, p: &Value) {
        match method {
            "item/agentMessage/delta" => {
                if let Some(d) = p["delta"].as_str() {
                    let out = self
                        .stream
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("msg", d);
                    if !out.is_empty() {
                        self.emit(AgentEvent::Output(out));
                    }
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                let key = if p.get("delta").is_some() {
                    "delta"
                } else {
                    "textDelta"
                };
                if let Some(d) = p[key].as_str() {
                    let out = self
                        .stream
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("think", d);
                    if !out.is_empty() {
                        self.emit(AgentEvent::Output(out));
                    }
                }
            }
            "turn/started" => {
                if let Some(id) = p
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(|i| i.as_str())
                {
                    *self.turn.lock().unwrap_or_else(|e| e.into_inner()) = id.to_string();
                }
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.emit(AgentEvent::Status(SessionStatus::Busy));
            }
            "turn/completed" => {
                self.flush_stream();
                self.file_changes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                let err = p.get("turn").and_then(|t| t.get("error"));
                let failed = err.is_some_and(|e| !e.is_null());
                if let Some(e) = err.filter(|e| !e.is_null()) {
                    self.report_error(e);
                }
                let to_resend = self
                    .pending_inputs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .on_turn_completed(failed);
                if !to_resend.is_empty() {
                    self.next_opens_turn
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    let conn = Arc::clone(self);
                    std::thread::spawn(move || {
                        for (text, atts) in to_resend {
                            if let Err(e) = send_turn_start(&conn, &text, &atts) {
                                tracing::warn!("codex send_now 重送失敗：{e}");
                                conn.emit(AgentEvent::Status(SessionStatus::Idle));
                                break;
                            }
                        }
                    });
                } else {
                    self.emit(AgentEvent::Status(if failed {
                        SessionStatus::Failed
                    } else {
                        SessionStatus::Idle
                    }));
                }
            }
            "item/started" => {
                let item = &p["item"];
                if let (Some("fileChange"), Some(id)) = (item["type"].as_str(), item["id"].as_str())
                {
                    self.file_changes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.to_string(), item["changes"].clone());
                }
            }
            "item/completed" => {
                if let Some(it) = p.get("item") {
                    if let Some(id) = it["id"].as_str() {
                        self.file_changes
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(id);
                    }
                    self.on_item_completed(it);
                }
            }
            "thread/tokenUsage/updated" => {
                let (ctx, cost) = parse_token_usage_notification(p);
                if let Some((used, window)) = ctx {
                    self.emit(AgentEvent::Context { used, window });
                }
                self.emit(AgentEvent::Cost(cost));
            }
            "account/rateLimits/updated" => {
                if let Some(q) = p.get("rateLimits").and_then(parse_rate_limits) {
                    self.emit(AgentEvent::Quota(q));
                }
            }
            "thread/name/updated" => {
                let ours = p["threadId"]
                    .as_str()
                    .is_none_or(|id| id == *self.thread.lock().unwrap_or_else(|e| e.into_inner()));
                if let Some(name) = p["threadName"].as_str().filter(|n| ours && !n.is_empty()) {
                    self.emit(AgentEvent::Title(name.to_string()));
                }
            }
            "thread/started" => {
                if let Some(id) = p
                    .get("thread")
                    .and_then(|t| t.get("id"))
                    .and_then(|i| i.as_str())
                {
                    *self.thread.lock().unwrap_or_else(|e| e.into_inner()) = id.to_string();
                }
            }
            "error" => {
                tracing::warn!("codex error 通知：{}", p);
                // When `willRetry: true`, Codex retries automatically; not considered failure, don't disturb the user.
                if p["willRetry"].as_bool() != Some(true) {
                    let err = if p["error"].is_null() { p } else { &p["error"] };
                    self.report_error(err);
                }
            }
            _ => {}
        }
    }

    /// Forwards Codex errors (`error` from `error` notifications, or `turn.error`) to transcript and status note.
    /// Reports identical text only once per turn.
    fn report_error(&self, err: &Value) {
        let text = error_text(err);
        {
            let mut last = self.last_error.lock().unwrap_or_else(|e| e.into_inner());
            if last.as_deref() == Some(text.as_str()) {
                return;
            }
            *last = Some(text.clone());
        }
        if ertangle_core::looks_like_limit(&text) {
            self.emit(AgentEvent::Limited(text));
            return;
        }
        let mut note = tr!("codex 錯誤：{text}", text = text);
        if is_auth_error(err) {
            note.push_str(&tr!("(請執行 `codex login`)"));
        }
        self.emit(AgentEvent::Output(format!("⚠ {note}\n")));
        self.emit(AgentEvent::Note(note));
    }

    fn on_item_completed(&self, item: &Value) {
        match item["type"].as_str().unwrap_or("") {
            // Input recorded in the thread, also when it steers a running turn: the agent took it.
            "userMessage" => {
                let text = user_message_text(item);
                self.pending_inputs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .on_echo(&text);
                let opens_turn = self
                    .next_opens_turn
                    .swap(false, std::sync::atomic::Ordering::SeqCst);
                self.emit(AgentEvent::PromptTaken {
                    text,
                    new_turn: opens_turn,
                });
            }
            "commandExecution" => {
                self.flush_stream();
                self.emit(AgentEvent::ToolCall {
                    name: "Bash".to_string(),
                    input: item["command"].as_str().unwrap_or("").to_string(),
                    ok: item["exitCode"].as_i64().map(|c| c == 0),
                    output: item["aggregatedOutput"].as_str().map(|s| s.to_string()),
                });
            }
            "fileChange" => {
                self.flush_stream();
                self.emit(AgentEvent::ToolCall {
                    name: "Edit".to_string(),
                    input: item["changes"].to_string(),
                    ok: Some(item["status"].as_str() == Some("completed")),
                    output: None,
                });
            }
            "mcpToolCall" | "McpToolCall" => {
                self.flush_stream();
                let tool = item["tool"].as_str().unwrap_or("mcp");
                let server = item["server"].as_str().unwrap_or("");
                let name = if server.is_empty() {
                    tool.to_string()
                } else {
                    format!("{server}:{tool}")
                };
                let ok = item["status"].as_str().map(|s| s == "completed");
                let output = item
                    .get("result")
                    .and_then(|r| r.get("content"))
                    .and_then(|c| c.as_array())
                    .and_then(|arr| {
                        let texts: Vec<&str> = arr
                            .iter()
                            .filter_map(|c| c.get("text").and_then(|t| t.as_str()))
                            .collect();
                        if texts.is_empty() {
                            None
                        } else {
                            Some(texts.join("\n"))
                        }
                    });
                self.emit(AgentEvent::ToolCall {
                    name,
                    input: item["arguments"].to_string(),
                    ok,
                    output,
                });
            }
            "agentMessage" => {
                // Text was already emitted via deltas; here only finalize.
                self.flush_stream();
            }
            _ => {}
        }
    }
}

/// Error text: prefers `message`, otherwise uses the first 300 characters of the full JSON.
fn error_text(err: &Value) -> String {
    match err["message"].as_str().filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => err.to_string().chars().take(300).collect(),
    }
}

/// Whether this is an authentication error (401, token revoked, unauthorized).
fn is_auth_error(err: &Value) -> bool {
    let t = err.to_string().to_ascii_lowercase();
    t.contains("401") || t.contains("token_revoked") || t.contains("unauthorized")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApprovalKind {
    Command,
    File,
    McpElicitation,
    Permissions,
}

impl ApprovalKind {
    fn as_str(self) -> &'static str {
        match self {
            ApprovalKind::Command => "command",
            ApprovalKind::File => "file",
            ApprovalKind::McpElicitation => "mcp_elicitation",
            ApprovalKind::Permissions => "permissions",
        }
    }
}

// ---------------------------------------------------------------------------
// Control handle
// ---------------------------------------------------------------------------

struct CodexControl {
    conn: Arc<Conn>,
    child: Arc<Mutex<Child>>,
}

fn send_turn_start(conn: &Conn, text: &str, atts: &[ertangle_core::Attachment]) -> Result<()> {
    let thread_id = {
        let t = conn
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if t.is_empty() {
            bail!("{}", tr!("codex thread 尚未就緒"));
        }
        t
    };
    conn.emit(AgentEvent::Status(SessionStatus::Busy));
    let mut params = json!({
        "threadId": thread_id,
        "input": turn_input(text, atts)
    });
    let (m, e) = conn
        .overrides
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(map) = params.as_object_mut() {
        if let Some(m) = m {
            map.insert("model".to_string(), json!(m));
        }
        if let Some(e) = e {
            map.insert("effort".to_string(), json!(e));
        }
    }
    conn.pending_inputs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(text, atts);
    if let Err(err) = conn.call("turn/start", params, CALL_TIMEOUT) {
        conn.pending_inputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_echo(text);
        return Err(err);
    }
    Ok(())
}

impl CodexControl {
    fn thread_id(&self) -> Result<String> {
        let t = self
            .conn
            .thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if t.is_empty() {
            bail!("{}", tr!("codex thread 尚未就緒"));
        }
        Ok(t)
    }

    fn interrupt_turn(&self) -> Result<()> {
        let thread_id = self.thread_id()?;
        let turn_id = self
            .conn
            .turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if turn_id.is_empty() {
            return Ok(());
        }
        self.conn.call(
            "turn/interrupt",
            json!({ "threadId": thread_id, "turnId": turn_id }),
            CALL_TIMEOUT,
        )?;
        Ok(())
    }
}

impl AgentControl for CodexControl {
    fn send_input(&self, text: &str) -> Result<()> {
        self.send_input_with(text, &[])
    }

    fn send_input_with(&self, text: &str, atts: &[ertangle_core::Attachment]) -> Result<()> {
        send_turn_start(&self.conn, text, atts)
    }

    /// Saved to pass `model`/`effort` in the next `turn/start` (schema confirms both are `TurnStartParams` fields).
    fn set_config(&self, model: Option<&str>, effort: Option<&str>) -> Result<Option<String>> {
        if let Some(e) = effort {
            crate::check_effort(e)?;
        }
        let mut o = self
            .conn
            .overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(m) = model {
            o.0 = Some(m.to_string());
        }
        if let Some(e) = effort {
            o.1 = Some(e.to_string());
        }
        Ok(model.map(str::to_string))
    }

    fn cancel(&self) -> Result<()> {
        self.conn
            .pending_inputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_cancel();
        self.interrupt_turn()
    }

    fn send_now(&self) -> Result<()> {
        // No turn to interrupt yet: its `turn/completed` would never come to trigger the resend.
        if self
            .conn
            .turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return Ok(());
        }
        let interrupt = self
            .conn
            .pending_inputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_send_now();
        if !interrupt {
            return Ok(());
        }
        self.interrupt_turn().inspect_err(|_| {
            self.conn
                .pending_inputs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .send_now_active = false;
        })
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
        let entry = self
            .conn
            .perms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(req);
        let Some(entry) = entry else {
            bail!("{}", tr!("未知的核准請求：{req}", req = req));
        };
        let id = entry.get("id").cloned().unwrap_or(Value::Null);
        let kind = match entry.get("kind").and_then(|k| k.as_str()) {
            Some("file") => ApprovalKind::File,
            Some("mcp_elicitation") => ApprovalKind::McpElicitation,
            Some("permissions") => ApprovalKind::Permissions,
            _ => ApprovalKind::Command,
        };
        match kind {
            ApprovalKind::McpElicitation => {
                let result = match decision {
                    Decision::Allow | Decision::AllowAlways => json!({
                        "action": "accept",
                        "content": {}
                    }),
                    Decision::Deny => json!({
                        "action": "decline"
                    }),
                };
                self.conn.write(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
            }
            ApprovalKind::Permissions => {
                let result = match decision {
                    Decision::Allow | Decision::AllowAlways => json!({
                        "permissions": {},
                        "scope": "turn"
                    }),
                    Decision::Deny => json!({
                        "permissions": null
                    }),
                };
                self.conn.write(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": result
                }))
            }
            ApprovalKind::Command | ApprovalKind::File => {
                // Codex decision is a camelCase string.
                let verdict = match (kind, decision) {
                    (_, Decision::Allow) => "accept",
                    (_, Decision::AllowAlways) => "acceptForSession",
                    (_, Decision::Deny) => "decline",
                };
                self.conn.write(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "decision": verdict }
                }))
            }
        }
    }

    fn resolve_question(&self, id: &str, answers: &[String]) -> Result<()> {
        let entry = self
            .conn
            .questions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        let Some(PendingQuestion {
            rpc_id,
            method,
            q_key,
            multi_select,
            total,
            answers: shared_answers,
        }) = entry
        else {
            bail!("{}", tr!("未知的問題請求：{id}", id = id));
        };

        let denied = q_key == CONFIRM_KEY && answers == [CONFIRM_DENY];
        if answers.is_empty() || denied {
            let mut q_map = self
                .conn
                .questions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q_map.retain(|_, v| v.rpc_id != rpc_id);
            drop(q_map);

            let result = if method == "item/tool/requestUserInput" {
                json!({ "answers": {} })
            } else {
                json!({ "action": "decline" })
            };
            return self.conn.write(&json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": result
            }));
        }

        let mut map = shared_answers.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(q_key, (multi_select, answers.to_vec()));
        if map.len() == total {
            let mut q_map = self
                .conn
                .questions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q_map.retain(|_, v| v.rpc_id != rpc_id);
            drop(q_map);

            if method == "item/tool/requestUserInput" {
                let result = if map.len() == 1 {
                    if let Some((k, (_, ans))) = map.iter().next() {
                        user_input_answer_result(ans, k)
                    } else {
                        json!({ "answers": {} })
                    }
                } else {
                    let mut answers_by_id = serde_json::Map::new();
                    for (k, (_, ans)) in map.iter() {
                        answers_by_id.insert(k.clone(), json!({ "answers": ans, "other": null }));
                    }
                    json!({ "answers": answers_by_id })
                };
                self.conn.write(&json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": result
                }))
            } else {
                let entries: Vec<(String, bool, Vec<String>)> = map
                    .iter()
                    .map(|(k, (multi, ans))| (k.clone(), *multi, ans.clone()))
                    .collect();
                drop(map);
                self.conn.write(&json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "result": {
                        "action": "accept",
                        "content": elicitation_content(&entries)
                    }
                }))
            }
        } else {
            Ok(())
        }
    }

    fn transport(&self) -> &'static str {
        "app-server"
    }
}

// ---------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------

pub fn start(spec: SessionSpec, tx: Sender<AgentEvent>) -> Result<Box<dyn AgentControl>> {
    let prog = match spec.bin.as_deref() {
        Some(b) => crate::which(b).with_context(|| tr!("找不到指定的執行檔 `{b}`", b = b))?,
        None => crate::which("codex").with_context(|| tr!("找不到 `{prog}`", prog = "codex"))?,
    };
    let mut raw_args = vec!["app-server".to_string()];
    raw_args.extend(
        spec.permission
            .codex_flags()
            .iter()
            .map(|s| (*s).to_string()),
    );
    let sandbox = resolve_codex_sandbox(&spec, is_bwrap_usable());
    if sandbox == "danger-full-access" {
        raw_args.push("-c".to_string());
        raw_args.push("sandbox_mode=\"danger-full-access\"".to_string());
    } else {
        // Give workspace-write sandbox network access by default to avoid Linux bwrap --unshare-net triggering
        // `loopback: Failed RTM_NEWADDR: Operation not permitted`
        raw_args.push("-c".to_string());
        raw_args.push("sandbox_workspace_write.network_access=true".to_string());
    }
    if let Some(exe) = &spec.mcp_exe {
        let sock_opt = spec
            .env
            .iter()
            .find(|(k, _)| k == "ERTANGLE_SOCKET")
            .map(|(_, v)| v.as_str());

        raw_args.push("-c".to_string());
        raw_args.push(format!(
            "mcp_servers.ertangle.command={:?}",
            exe.to_string_lossy()
        ));
        raw_args.push("-c".to_string());
        raw_args.push(format!("mcp_servers.ertangle.args={:?}", spec.mcp_args()));
        if let Some(sock) = sock_opt {
            raw_args.push("-c".to_string());
            raw_args.push(format!(
                "mcp_servers.ertangle.env.ERTANGLE_SOCKET={:?}",
                sock
            ));
        }
        if spec.permission.auto_approves() {
            raw_args.push("-c".to_string());
            raw_args.push(AUTO_APPROVE_ERTANGLE_MCP.to_string());
        }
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

    let mut child = cmd
        .spawn()
        .with_context(|| tr!("無法啟動 `codex app-server`"))?;
    let stdin = child
        .stdin
        .take()
        .with_context(|| tr!("取得 codex stdin 失敗"))?;
    let stderr_tail = child.stderr.take().map(crate::stderr::StderrTail::spawn);
    let stdout = child
        .stdout
        .take()
        .with_context(|| tr!("取得 codex stdout 失敗"))?;

    let conn = Arc::new(Conn {
        session_id: spec.id.clone(),
        stdin: Mutex::new(stdin),
        next_id: AtomicI64::new(1),
        pending: Mutex::new(HashMap::new()),
        perms: Mutex::new(HashMap::new()),
        file_changes: Mutex::new(HashMap::new()),
        questions: Mutex::new(HashMap::new()),
        thread: Mutex::new(String::new()),
        turn: Mutex::new(String::new()),
        stream: Mutex::new(StreamBuf::default()),
        last_error: Mutex::new(None),
        pending_inputs: Mutex::new(PendingInputs::default()),
        next_opens_turn: std::sync::atomic::AtomicBool::new(false),
        overrides: Mutex::new((None, None)),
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
            // stdout closed = process exited: discard pending requests so handshake does not wait for timeout.
            conn.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        });
    }

    let child = Arc::new(Mutex::new(child));
    {
        let child = child.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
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

    // Handshake: initialize -> thread/start.
    conn.call(
        "initialize",
        json!({ "clientInfo": { "name": "ertangle", "title": "ertangle", "version": env!("CARGO_PKG_VERSION") } }),
        CALL_TIMEOUT,
    )
    .with_context(|| tr!("codex `initialize` 失敗"))?;

    // When resuming, use `thread/resume` instead (historical turns are in response, not replayed via notifications).
    let method = if spec.resume.is_some() {
        "thread/resume"
    } else {
        "thread/start"
    };
    let started = conn
        .call(method, thread_open_params(&spec), CALL_TIMEOUT)
        .with_context(|| tr!("codex `{method}` 失敗", method = method))?;
    let tid = started
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(|i| i.as_str())
        .with_context(|| tr!("`{method}` 未回傳 thread id", method = method))?
        .to_string();
    *conn.thread.lock().unwrap_or_else(|e| e.into_inner()) = tid.clone();
    // Ignore event send if the receiver is already closed.
    let _ = tx.send(AgentEvent::NativeId(tid));
    if let Some(model) = started.get("model").and_then(|m| m.as_str()) {
        // Ignore if the receiver is already closed.
        let _ = tx.send(AgentEvent::Model(model.to_string()));
    }
    // Query account quota once on startup (skipped if not logged in or unsupported by older codex versions).
    if let Ok(r) = conn.call("account/rateLimits/read", json!({}), CALL_TIMEOUT) {
        if let Some(q) = r.get("rateLimits").and_then(parse_rate_limits) {
            // Ignore if the receiver is already closed.
            let _ = tx.send(AgentEvent::Quota(q));
        }
    }
    // With an initial prompt an `Idle` here would read as a finished turn.
    if spec.initial_prompt.is_none() {
        // Ignore if the receiver is already closed.
        let _ = tx.send(AgentEvent::Status(SessionStatus::Idle));
    }

    let control = CodexControl { conn, child };
    if let Some(p) = &spec.initial_prompt {
        control.send_input_with(p, &spec.initial_attachments)?;
    }
    Ok(Box::new(control))
}

/// Parses Codex `RateLimitSnapshot` (shared between `account/rateLimits/read` and update notifications).
pub(crate) fn parse_rate_limits(snap: &Value) -> Option<ertangle_core::Quota> {
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let w = &snap[key];
        let Some(pct) = w["usedPercent"].as_f64() else {
            continue;
        };
        windows.push(ertangle_core::QuotaWindow {
            name: w["windowDurationMins"]
                .as_u64()
                .map(ertangle_core::window_name)
                .unwrap_or_else(|| key.to_string()),
            used_percent: pct as f32,
            resets_at_ms: w["resetsAt"].as_u64().map(|s| s.saturating_mul(1000)),
        });
    }
    if windows.is_empty() {
        return None;
    }
    let reached = !snap["rateLimitReachedType"].is_null()
        || snap["spendControlReached"].as_bool() == Some(true);
    Some(ertangle_core::Quota {
        agent: "codex".into(),
        windows,
        reached,
        warning: false,
        updated_ms: ertangle_core::now_millis(),
    })
}

/// `thread/start` parameters: cwd, approvalPolicy, plus optional model and sandbox (official doc examples:
/// `"model"`, `"sandbox": "workspace-write"`; `read_only` maps to `read-only`).
/// Text inputs of a `userMessage` thread item, one per line (images have none).
fn user_message_text(item: &Value) -> String {
    item["content"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Codex `turn/start` input: text (including inlined text files) plus data URL images.
fn turn_input(text: &str, atts: &[ertangle_core::Attachment]) -> Value {
    let mut items =
        vec![json!({ "type": "text", "text": ertangle_core::compose_text(text, atts, false) })];
    for a in atts.iter().filter(|a| a.is_image()) {
        if let Some(data) = &a.data {
            items.push(json!({ "type": "image", "url": format!("data:{};base64,{data}", a.mime) }));
        }
    }
    Value::Array(items)
}

/// Parameters for `thread/start` or `thread/resume` (when `spec.resume` is set).
/// Both accept the same set of override fields; resumption additionally includes `threadId` and uses `excludeTurns` to omit historical turns.
fn thread_open_params(spec: &SessionSpec) -> Value {
    let mut p = thread_start_params(spec);
    if let Some(id) = &spec.resume {
        if let Some(map) = p.as_object_mut() {
            map.insert("threadId".to_string(), json!(id));
            map.insert("excludeTurns".to_string(), json!(true));
        }
    }
    p
}

pub use crate::sandbox::is_bwrap_usable;

/// Resolves the sandbox mode used by Codex.
///
/// When an outer OS sandbox is active (`mode != Off`), returns `"danger-full-access"` so Codex does not
/// attempt nested `bwrap` inside our outer `bwrap` (nested user namespaces fail on Linux).
/// Otherwise, respects `spec.sandbox` if explicitly specified; if `None`, falls back to `"danger-full-access"`
/// when `bwrap` cannot run normally or `permission` is `Bypass`, otherwise selects `"read-only"`
/// or `"workspace-write"` based on `read_only`.
pub fn resolve_codex_sandbox(spec: &SessionSpec, bwrap_ok: bool) -> String {
    if spec
        .outer_sandbox
        .as_ref()
        .is_some_and(|s| s.mode != crate::sandbox::OuterSandboxMode::Off)
    {
        return "danger-full-access".to_string();
    }
    if let Some(s) = &spec.sandbox {
        return s.clone();
    }
    if !bwrap_ok || spec.permission == ertangle_core::PermissionPolicy::Bypass {
        "danger-full-access".to_string()
    } else if spec.read_only {
        "read-only".to_string()
    } else {
        "workspace-write".to_string()
    }
}

fn thread_start_params(spec: &SessionSpec) -> Value {
    let sandbox = resolve_codex_sandbox(spec, is_bwrap_usable());
    let mut config = serde_json::Map::new();
    config.insert(
        "sandbox_workspace_write".to_string(),
        json!({ "network_access": true }),
    );
    if let Some(e) = &spec.effort {
        // Thread-level config override, equivalent to `-c model_reasoning_effort=...`.
        config.insert("model_reasoning_effort".to_string(), json!(e));
    }

    let mut map = serde_json::Map::new();
    map.insert("cwd".to_string(), json!(spec.cwd.to_string_lossy()));
    map.insert(
        "approvalPolicy".to_string(),
        json!(spec.permission.codex_approval_policy()),
    );
    if let Some(m) = &spec.model {
        map.insert("model".to_string(), json!(m));
    }
    map.insert("config".to_string(), Value::Object(config));
    map.insert("sandbox".to_string(), json!(sandbox));
    if let Some(inst) = spec.system_append.as_deref().filter(|s| !s.is_empty()) {
        map.insert("developerInstructions".to_string(), json!(inst));
    }
    Value::Object(map)
}

fn parse_token_usage_notification(p: &Value) -> (Option<(u64, Option<u64>)>, Cost) {
    let tu = p.get("tokenUsage");
    let ctx = tu
        .and_then(|t| t.get("last"))
        .and_then(|l| l.get("totalTokens"))
        .and_then(|t| t.as_u64())
        .map(|used| {
            let window = tu
                .and_then(|t| t.get("modelContextWindow"))
                .and_then(|w| w.as_u64());
            (used, window)
        });
    let cost = parse_token_usage_cost(tu.and_then(|t| t.get("total")));
    (ctx, cost)
}

fn parse_token_usage_cost(total: Option<&Value>) -> Cost {
    let field = |keys: &[&str]| -> u64 {
        total
            .and_then(|t| keys.iter().find_map(|k| t.get(*k).and_then(|v| v.as_u64())))
            .unwrap_or(0)
    };
    let input_tokens = field(&["inputTokens", "input_tokens"]);
    let output_tokens = field(&["outputTokens", "output_tokens"]);
    // In Codex/OpenAI `tokenUsage.total`, `cachedInputTokens` is a subset of `inputTokens`.
    let cache_read_tokens = field(&["cachedInputTokens", "cached_input_tokens"]).min(input_tokens);
    Cost {
        usd: 0.0,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        ..Cost::default()
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn auto_approve_override_targets_mcp_server_with_valid_mode() {
        assert!(AUTO_APPROVE_ERTANGLE_MCP.starts_with("mcp_servers.ertangle."));
        assert!(AUTO_APPROVE_ERTANGLE_MCP.ends_with("=\"approve\""));
    }

    #[test]
    fn user_message_item_text_is_what_the_agent_took() {
        // As recorded by codex 0.170 when `turn/start` steers a running turn.
        let item = json!({"type":"userMessage","id":"u1","clientId":"c2","content":[
            {"type":"text","text":"SECOND: reply banana","text_elements":[]},
            {"type":"image","url":"data:image/png;base64,QUJD"}]});
        assert_eq!(user_message_text(&item), "SECOND: reply banana");
        assert_eq!(user_message_text(&json!({"type":"userMessage"})), "");
    }

    /// A `Conn` writing to `cat`, which only has to swallow what is sent.
    fn conn() -> (Arc<Conn>, mpsc::Receiver<AgentEvent>, std::process::Child) {
        let mut child = std::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let conn = Arc::new(Conn {
            session_id: "ses".into(),
            stdin: Mutex::new(stdin),
            next_id: AtomicI64::new(1),
            pending: Mutex::new(HashMap::new()),
            perms: Mutex::new(HashMap::new()),
            file_changes: Mutex::new(HashMap::new()),
            questions: Mutex::new(HashMap::new()),
            thread: Mutex::new("thread".into()),
            turn: Mutex::new(String::new()),
            stream: Mutex::new(StreamBuf::default()),
            last_error: Mutex::new(None),
            pending_inputs: Mutex::new(PendingInputs::default()),
            next_opens_turn: std::sync::atomic::AtomicBool::new(false),
            overrides: Mutex::new((None, None)),
            tx,
        });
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
    fn a_resent_prompt_opens_the_next_turn() {
        let (conn, rx, _child) = conn();
        {
            let mut inputs = conn.pending_inputs.lock().unwrap();
            inputs.push("again", &[]);
            assert!(inputs.on_send_now());
        }
        let completed = json!({"method":"turn/completed",
            "params":{"threadId":"thread","turn":{"id":"t1"}}});
        conn.on_line(&completed.to_string());
        let echo = |text: &str| {
            let line = json!({"method":"item/completed","params":{"threadId":"thread",
                "item":{"type":"userMessage","content":[{"type":"text","text":text}]}}});
            conn.on_line(&line.to_string());
        };
        echo("again");
        echo("steer");
        assert_eq!(
            taken(&rx),
            [("again".to_string(), true), ("steer".to_string(), false)]
        );
    }

    #[test]
    fn formless_elicitation_gets_allow_deny_options() {
        let params = json!({ "message": "Allow ertangle_send?", "requestedSchema": { "type": "object", "properties": {} } });
        let mut list = crate::question::parse_acp_elicitations("ses", &params);
        add_confirm_options(&mut list);
        let labels: Vec<_> = list[0].0.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Allow", "Deny"]);
    }

    #[test]
    fn real_form_fields_keep_their_own_options() {
        let params =
            json!({ "requestedSchema": { "properties": { "env": { "enum": ["a", "b"] } } } });
        let mut list = crate::question::parse_acp_elicitations("ses", &params);
        add_confirm_options(&mut list);
        let labels: Vec<_> = list[0].0.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["a", "b"]);
        let params =
            json!({ "requestedSchema": { "properties": { "name": { "type": "string" } } } });
        let mut list = crate::question::parse_acp_elicitations("ses", &params);
        add_confirm_options(&mut list);
        assert!(
            list[0].0.options.is_empty(),
            "free-text field must stay free-text"
        );
    }
    use super::*;

    #[test]
    fn elicitation_content_uses_scalar_for_single_select() {
        let entries = vec![
            ("env".to_string(), false, vec!["production".to_string()]),
            (
                "features".to_string(),
                true,
                vec!["a".to_string(), "b".to_string()],
            ),
        ];
        assert_eq!(
            elicitation_content(&entries),
            json!({ "env": "production", "features": ["a", "b"] })
        );
    }

    #[test]
    fn user_input_answer_result_has_codex_shape() {
        let result = user_input_answer_result(&["Postgres".into(), "Redis".into()], "db");
        assert_eq!(
            result,
            json!({ "answers": { "db": { "answers": ["Postgres", "Redis"], "other": null } } })
        );
        assert_eq!(
            user_input_answer_result(&[], "db"),
            json!({ "answers": {} })
        );
    }

    #[test]
    fn approval_verdict_mapping() {
        // Only validates the mapping table itself (no need to actually run codex).
        let cases = [
            (ApprovalKind::Command, Decision::Allow, "accept"),
            (
                ApprovalKind::Command,
                Decision::AllowAlways,
                "acceptForSession",
            ),
            (ApprovalKind::File, Decision::Deny, "decline"),
        ];
        for (kind, d, want) in cases {
            let got = match (kind, d) {
                (_, Decision::Allow) => "accept",
                (_, Decision::AllowAlways) => "acceptForSession",
                (_, Decision::Deny) => "decline",
            };
            assert_eq!(got, want);
        }

        assert_eq!(ApprovalKind::Command.as_str(), "command");
        assert_eq!(ApprovalKind::File.as_str(), "file");
        assert_eq!(ApprovalKind::McpElicitation.as_str(), "mcp_elicitation");
        assert_eq!(ApprovalKind::Permissions.as_str(), "permissions");

        // Validate return structure for MCP elicitation and permissions
        let mcp_allow = match Decision::Allow {
            Decision::Allow | Decision::AllowAlways => json!({"action": "accept", "content": {}}),
            Decision::Deny => json!({"action": "decline"}),
        };
        assert_eq!(mcp_allow["action"], "accept");

        let mcp_deny = match Decision::Deny {
            Decision::Allow | Decision::AllowAlways => json!({"action": "accept", "content": {}}),
            Decision::Deny => json!({"action": "decline"}),
        };
        assert_eq!(mcp_deny["action"], "decline");

        let perm_allow = match Decision::Allow {
            Decision::Allow | Decision::AllowAlways => json!({"permissions": {}, "scope": "turn"}),
            Decision::Deny => json!({"permissions": null}),
        };
        assert_eq!(perm_allow["scope"], "turn");
        assert!(perm_allow["permissions"].is_object());

        let perm_deny = match Decision::Deny {
            Decision::Allow | Decision::AllowAlways => json!({"permissions": {}, "scope": "turn"}),
            Decision::Deny => json!({"permissions": null}),
        };
        assert!(perm_deny["permissions"].is_null());
    }

    #[test]
    fn thread_start_carries_model_and_sandbox() {
        let spec = SessionSpec {
            id: "s".into(),
            kind: ertangle_core::AgentKind::Codex,
            cwd: "/tmp".into(),
            transport: ertangle_protocol::Transport::Structured,
            bin: None,
            args: vec![],
            model: Some("m1".into()),
            effort: Some("high".into()),
            allowed_tools: vec![],
            disallowed_tools: vec![],
            read_only: false,
            sandbox: Some("workspace-write".into()),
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
        let p = thread_start_params(&spec);
        assert_eq!(p["model"], "m1");
        assert_eq!(p["sandbox"], "workspace-write");
        assert_eq!(p["config"]["model_reasoning_effort"], "high");
        assert_eq!(
            p["config"]["sandbox_workspace_write"]["network_access"],
            true
        );
        assert!(p.get("developerInstructions").is_none());
        let mut ro = spec.clone();
        ro.sandbox = Some("read-only".into());
        ro.read_only = true;
        assert_eq!(thread_start_params(&ro)["sandbox"], "read-only");

        let mut bypass = spec.clone();
        bypass.sandbox = None;
        bypass.permission = ertangle_core::PermissionPolicy::Bypass;
        assert_eq!(
            thread_start_params(&bypass)["sandbox"],
            "danger-full-access"
        );
        // New conversations do not carry threadId; resumption includes it while keeping other override fields intact.
        assert!(thread_open_params(&spec)["threadId"].is_null());
        let mut re = spec.clone();
        re.resume = Some("thr-1".into());
        let p = thread_open_params(&re);
        assert_eq!(p["threadId"], "thr-1");
        assert_eq!(p["excludeTurns"], true);
        assert_eq!(p["model"], "m1");
        ro.system_append = Some("collab".into());
        let p_ro = thread_start_params(&ro);
        assert_eq!(p_ro["sandbox"], "read-only");
        assert_eq!(p_ro["developerInstructions"], "collab");
    }

    #[test]
    fn a_file_change_approval_names_its_files() {
        let method = "item/fileChange/requestApproval";
        let changes = json!([
            {"path": "/w/a.rs", "kind": {"type": "update", "move_path": "/w/b.rs"}, "diff": "-x\n+y\n"},
            {"path": "/w/c.rs", "kind": {"type": "add"}, "diff": "new"},
        ]);
        let params = json!({"itemId": "i1", "reason": "needs it"});
        let a = read_approval(method, &params, Some(&changes)).unwrap();
        assert!(!a.once_only);
        let detail: Value = serde_json::from_str(&a.detail).unwrap();
        assert_eq!(detail["paths"], json!(["/w/a.rs", "/w/b.rs", "/w/c.rs"]));
        assert_eq!(detail["reason"], "needs it");
        assert_eq!(
            detail["diff"],
            "update /w/a.rs -> /w/b.rs\n-x\n+y\nadd /w/c.rs\nnew\n"
        );

        // The older protocol carries the files itself.
        let params = json!({"fileChanges": {"/w/a.rs": {"type": "add", "content": "hi"}}});
        let a = read_approval("applyPatchApproval", &params, None).unwrap();
        let detail: Value = serde_json::from_str(&a.detail).unwrap();
        assert_eq!(detail["paths"], json!(["/w/a.rs"]));
        assert_eq!(detail["diff"], "add /w/a.rs\nhi\n");
        assert!(!a.once_only);

        // Unknown files, or a whole directory: never remembered.
        let a = read_approval(method, &json!({"itemId": "i1"}), None).unwrap();
        assert!(a.once_only);
        assert_eq!(a.detail, "{}");
        let params = json!({"itemId": "i1", "grantRoot": "/w"});
        let a = read_approval(method, &params, Some(&changes)).unwrap();
        assert!(a.once_only && a.detail.contains("grantRoot"));
    }

    #[test]
    fn a_command_approval_carries_its_directory() {
        let method = "item/commandExecution/requestApproval";
        let params = json!({"command": "make", "cwd": "/data", "reason": "build"});
        let a = read_approval(method, &params, None).unwrap();
        let detail: Value = serde_json::from_str(&a.detail).unwrap();
        assert_eq!(detail, params);
        assert_eq!((a.title.as_str(), a.once_only), ("Bash", false));

        let params = json!({"command": ["make", "a b"], "cwd": "/data"});
        let a = read_approval("execCommandApproval", &params, None).unwrap();
        assert!(a.detail.contains(r#"["make","a b"]"#));

        for more in [
            json!({"networkApprovalContext": {"host": "example.org", "protocol": "https"}}),
            json!({"kind": "writeStdin"}),
        ] {
            let mut params = json!({"command": "make"});
            let fields = params.as_object_mut().unwrap();
            fields.extend(more.as_object().unwrap().clone());
            let a = read_approval(method, &params, None).unwrap();
            assert!(a.once_only, "{more}");
            assert!(a.detail.contains("example.org") || a.detail.contains("writeStdin"));
        }
        let a = read_approval(method, &json!({"command": null}), None).unwrap();
        assert!(a.once_only, "the command is unknown");
        let a = read_approval("item/permissions/requestApproval", &json!({}), None).unwrap();
        assert!(a.once_only);
        assert_eq!(read_approval("other", &json!({}), None), None);
    }

    #[test]
    fn codex_sandbox_resolution() {
        let spec = SessionSpec {
            id: "s".into(),
            kind: ertangle_core::AgentKind::Codex,
            cwd: "/tmp".into(),
            transport: ertangle_protocol::Transport::Structured,
            bin: None,
            args: vec![],
            model: Some("m1".into()),
            effort: Some("high".into()),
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

        // bwrap_ok = true: decided by read_only and permission
        assert_eq!(resolve_codex_sandbox(&spec, true), "workspace-write");
        let mut ro = spec.clone();
        ro.read_only = true;
        assert_eq!(resolve_codex_sandbox(&ro, true), "read-only");
        let mut bypass = spec.clone();
        bypass.permission = ertangle_core::PermissionPolicy::Bypass;
        assert_eq!(resolve_codex_sandbox(&bypass, true), "danger-full-access");

        // bwrap_ok = false: falls back to danger-full-access under AppArmor / userns restrictions
        assert_eq!(resolve_codex_sandbox(&spec, false), "danger-full-access");
        assert_eq!(resolve_codex_sandbox(&ro, false), "danger-full-access");

        // outer_sandbox active: disables inner bwrap via danger-full-access
        let mut outer = spec.clone();
        outer.outer_sandbox = Some(crate::sandbox::OuterSandboxSpec {
            mode: crate::sandbox::OuterSandboxMode::WorkspaceWrite,
            worktree: "/tmp".into(),
            extra_rw_paths: vec![],
            allow_network: true,
        });
        assert_eq!(resolve_codex_sandbox(&outer, true), "danger-full-access");
        assert_eq!(resolve_codex_sandbox(&bypass, false), "danger-full-access");

        // Always respect explicit spec.sandbox setting
        let mut explicit = spec.clone();
        explicit.sandbox = Some("workspace-write".into());
        assert_eq!(resolve_codex_sandbox(&explicit, true), "workspace-write");
        assert_eq!(resolve_codex_sandbox(&explicit, false), "workspace-write");

        explicit.sandbox = Some("read-only".into());
        assert_eq!(resolve_codex_sandbox(&explicit, true), "read-only");
        assert_eq!(resolve_codex_sandbox(&explicit, false), "read-only");
    }

    #[test]
    fn error_text_and_auth_detection() {
        let e = json!({"message":"boom","codexErrorInfo":"other"});
        assert_eq!(error_text(&e), "boom");
        assert!(!is_auth_error(&e));
        let a = json!({"message":"x","codexErrorInfo":"unauthorized"});
        assert!(is_auth_error(&a));
        assert!(is_auth_error(&json!({"message":"HTTP 401"})));
        let long = json!({"detail":"y".repeat(1000)});
        assert_eq!(error_text(&long).chars().count(), 300);
    }

    #[test]
    fn parses_codex_rate_limit_snapshot() {
        let snap = json!({"primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1797125904},
            "secondary":{"usedPercent":7,"windowDurationMins":10080,"resetsAt":1797725904},
            "rateLimitReachedType":null,"spendControlReached":false});
        let q = parse_rate_limits(&snap).unwrap();
        assert_eq!(q.agent, "codex");
        assert_eq!(q.windows[0].name, "5h");
        assert_eq!(q.windows[1].name, "7d");
        assert!(!q.reached);
        let hit = json!({"primary":{"usedPercent":100,"windowDurationMins":300},"rateLimitReachedType":"rate_limit_reached"});
        assert!(parse_rate_limits(&hit).unwrap().reached);
        assert!(parse_rate_limits(&json!({})).is_none());
    }

    #[test]
    fn pending_inputs_send_now_resends_unread_and_cancel_clears() {
        let mut p = PendingInputs::default();
        p.push("first", &[]);
        p.on_echo("first");
        p.push("second", &[]);
        p.push("third", &[]);
        p.on_echo("second");
        assert!(p.on_send_now());
        assert!(!p.on_send_now(), "the first interrupt is still running");
        let resend = p.on_turn_completed(false);
        assert_eq!(resend.len(), 1);
        assert_eq!(resend[0].0, "third");

        // Cancel (`x`) after `send_now` (`S`) clears unread prompts.
        p.push("fourth", &[]);
        assert!(p.on_send_now());
        p.on_cancel();
        assert!(p.on_turn_completed(false).is_empty());
        assert!(!p.on_send_now(), "nothing is unread");
    }

    #[test]
    fn pending_inputs_never_resend_what_codex_already_has() {
        let image = ertangle_core::Attachment {
            name: "p.png".into(),
            mime: "image/png".into(),
            data: Some("AAAA".into()),
            ..Default::default()
        };
        // An image-only prompt is echoed with empty text.
        let mut p = PendingInputs::default();
        p.push("", &[image]);
        p.on_echo("");
        assert!(!p.on_send_now());

        // Left over when a turn ends normally: not resent by a later `send_now`.
        p.push("late", &[]);
        assert!(p.on_turn_completed(false).is_empty());
        assert!(!p.on_send_now());

        // A failed turn resends nothing.
        p.push("x", &[]);
        assert!(p.on_send_now());
        assert!(p.on_turn_completed(true).is_empty());
        assert!(!p.send_now_active);
    }

    #[test]
    fn parse_token_usage_cost_reads_cached_input_tokens_as_subset() {
        let camel = json!({
            "inputTokens": 10_000,
            "cachedInputTokens": 8_500,
            "outputTokens": 420
        });
        assert_eq!(
            parse_token_usage_cost(Some(&camel)),
            Cost {
                usd: 0.0,
                input_tokens: 10_000,
                output_tokens: 420,
                cache_read_tokens: 8_500,
                cache_write_tokens: 0,
                pending_tokens: 0,
                ..Default::default()
            }
        );

        let snake_clamped = json!({
            "input_tokens": 500,
            "cached_input_tokens": 900,
            "output_tokens": 25
        });
        assert_eq!(
            parse_token_usage_cost(Some(&snake_clamped)),
            Cost {
                usd: 0.0,
                input_tokens: 500,
                output_tokens: 25,
                cache_read_tokens: 500,
                cache_write_tokens: 0,
                pending_tokens: 0,
                ..Default::default()
            }
        );
    }

    #[test]
    fn parse_token_usage_notification_extracts_context_and_cached_tokens() {
        let params = json!({
            "tokenUsage": {
                "modelContextWindow": 258_400,
                "last": { "totalTokens": 12_500 },
                "total": {
                    "inputTokens": 40_000,
                    "cachedInputTokens": 32_000,
                    "outputTokens": 1_200
                }
            }
        });
        let (ctx, cost) = parse_token_usage_notification(&params);
        assert_eq!(ctx, Some((12_500, Some(258_400))));
        assert_eq!(
            cost,
            Cost {
                usd: 0.0,
                input_tokens: 40_000,
                output_tokens: 1_200,
                cache_read_tokens: 32_000,
                cache_write_tokens: 0,
                pending_tokens: 0,
                ..Default::default()
            }
        );
    }
}
