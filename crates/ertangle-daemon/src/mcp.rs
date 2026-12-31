//! `ertangle mcp` — built-in MCP (Model Context Protocol) stdio server.
//!
//! Every agent spawned by the daemon is automatically injected with this MCP server (`ertangle mcp --session <id>`),
//! allowing agents to use native tool calls to communicate with other agents, inspect the task board, report status,
//! and even spawn child agents via `ertangle_spawn`.
//!
//! Protocol: JSON-RPC 2.0 over stdio (newline-delimited JSON).

use crate::Client;
use anyhow::{bail, Context, Result};
use ertangle_core::{
    AgentKind, ArtifactKind, Decision, MsgKind, PermissionPolicy, ReviewVerdict, Role, SessionId,
    Target, TaskStatus,
};
use ertangle_protocol::{
    Frame, MergeStrategy, Request, ShellHistoryQuery, SpawnRequest, Transport,
};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Starts the stdio MCP server.
pub fn run(session_override: Option<String>) -> Result<()> {
    run_with_socket(session_override, None, true)
}

/// Starts the stdio MCP server (with a custom socket path). `with_instructions` is false when the
/// adapter already gave the agent its collaboration instructions, so they are not sent twice.
pub fn run_with_socket(
    session_override: Option<String>,
    socket_override: Option<std::path::PathBuf>,
    with_instructions: bool,
) -> Result<()> {
    if let Some(sock) = socket_override {
        std::env::set_var("ERTANGLE_SOCKET", sock);
    }
    // Everything this process says goes to the agent.
    let _english = ertangle_core::i18n::agent_scope();
    let session = session_override
        .or_else(|| ertangle_core::env_var("ERTANGLE_SESSION"))
        .unwrap_or_else(|| "human".to_string());

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("Content-Length:") {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_rpc_with(&session, &msg, with_instructions) {
            let mut out = serde_json::to_string(&resp)?;
            out.push('\n');
            stdout.write_all(out.as_bytes())?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// Handles a single JSON-RPC message; returns `None` for notifications (no `id`).
pub fn handle_rpc(session: &str, msg: &Value) -> Option<Value> {
    handle_rpc_with(session, msg, true)
}

/// Like [`handle_rpc`]; `with_instructions` controls whether `initialize` carries the collaboration instructions.
fn handle_rpc_with(session: &str, msg: &Value, with_instructions: bool) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg["method"].as_str().unwrap_or("");
    let params = &msg["params"];

    // Notifications (e.g. `notifications/initialized`) require no response.
    let id = id?;

    let result = match method {
        "initialize" => {
            let client_ver = params["protocolVersion"]
                .as_str()
                .unwrap_or(MCP_PROTOCOL_VERSION);
            let instructions = with_instructions
                .then(|| session_instructions(session))
                .flatten();
            Ok(initialize_result(client_ver, instructions))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": session_tool_definitions(session) })),
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let args = &params["arguments"];
            match call_tool(session, name, args) {
                Ok(val) => {
                    let text = if let Some(s) = val.as_str() {
                        s.to_string()
                    } else {
                        serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                    };
                    let text = ertangle_core::redact_secrets(&text);
                    Ok(json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }))
                }
                Err(e) => {
                    let err_msg = ertangle_core::redact_secrets(&format!("Error: {e}"));
                    Ok(json!({
                        "content": [{ "type": "text", "text": err_msg }],
                        "isError": true
                    }))
                }
            }
        }
        other => Err((-32601, format!("Unsupported MCP method: {other}"))),
    };

    Some(match result {
        Ok(res) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": res
        }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    })
}

/// Response for `initialize`; `instructions` provides collaboration guidelines to the model (optional field in the MCP spec).
fn initialize_result(client_ver: &str, instructions: Option<String>) -> Value {
    let mut res = json!({
        "protocolVersion": client_ver,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": "ertangle",
            "version": VERSION
        }
    });
    if let Some(text) = instructions {
        if let Some(obj) = res.as_object_mut() {
            obj.insert("instructions".to_string(), json!(text));
        }
    }
    res
}

/// Queries the daemon for this session and builds collaboration instructions; falls back to general guidelines if unreachable or not found.
fn session_instructions(session: &str) -> Option<String> {
    let state = match roundtrip(&Request::StateSummary) {
        Ok(Frame::Snapshot { state }) => state,
        _ => Box::default(),
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    crate::collab::for_session(&state, session, &crate::config_dir(), &cwd)
}

#[cfg(test)]
fn initialize_for_state(
    client_ver: &str,
    state: &ertangle_core::State,
    session: &str,
    global_dir: &std::path::Path,
    cwd: &std::path::Path,
) -> Value {
    initialize_result(
        client_ver,
        crate::collab::for_session(state, session, global_dir, cwd),
    )
}

/// Collaboration tool definitions exposed to agents, filtered by session role and agent kind.
///
/// Falls back to the full list when `role` or `kind` is `None` (unresolved session or human).
pub fn tool_definitions_for(role: Option<Role>, kind: Option<AgentKind>) -> Vec<Value> {
    const WORKER_EXCLUDED: &[&str] = &[
        "ertangle_spawn",
        "ertangle_merge",
        "ertangle_kill",
        "ertangle_diff",
        "ertangle_task_delete",
        "ertangle_review_submit",
    ];
    const REVIEWER_ALLOWED: &[&str] = &[
        "ertangle_whoami",
        "ertangle_peers",
        "ertangle_diff",
        "ertangle_review_submit",
        "ertangle_task_list",
        "ertangle_inbox",
        "ertangle_send",
        "ertangle_status",
        "ertangle_shell_history",
        "ertangle_approve",
    ];

    tool_definitions()
        .into_iter()
        .filter(|tool| {
            let Some(name) = tool["name"].as_str() else {
                return false;
            };
            if name == "ertangle_approve"
                && kind.as_ref().is_some_and(|k| *k != AgentKind::ClaudeCode)
            {
                return false;
            }
            if name == "ertangle_review_submit"
                && role.as_ref().is_some_and(|r| *r != Role::Reviewer)
            {
                return false;
            }
            match role.as_ref() {
                Some(Role::Worker) => !WORKER_EXCLUDED.contains(&name),
                Some(Role::Reviewer) => REVIEWER_ALLOWED.contains(&name),
                _ => true,
            }
        })
        .collect()
}

fn session_tool_definitions(session: &str) -> Vec<Value> {
    if session == "human" {
        return tool_definitions();
    }
    let Ok(Frame::Snapshot { state }) = roundtrip(&Request::StateSummary) else {
        return tool_definitions();
    };
    let found = state
        .resolve_session_id(session)
        .and_then(|sid| state.sessions.get(&sid));
    match found {
        Some(s) => tool_definitions_for(Some(s.role.clone()), Some(s.kind.clone())),
        None => tool_definitions(),
    }
}

/// Collaboration tool definitions exposed to agents.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "ertangle_whoami",
            "description": "Return your own session info (id, label, role, cwd, branch, status) plus a `quotas` array (per-agent used %, reached) to check before spawning.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "ertangle_peers",
            "description": "List agent sessions (defaults to live sessions in your current project) plus an `active_projects` summary.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project": {
                        "type": "string",
                        "description": "Optional: filter peers to a specific project (name, path, or suffix)"
                    },
                    "all_projects": {
                        "type": "boolean",
                        "description": "Include sessions from all projects (default: false)"
                    },
                    "include_ended": {
                        "type": "boolean",
                        "description": "Include ended sessions (default: false)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of peers to return (defaults to 20 when include_ended is true; unlimited for live-only)"
                    }
                }
            }
        }),
        json!({
            "name": "ertangle_send",
            "description": "Send a message to another session (by id or label), a channel (#topic), or broadcast (*). By default, *, #topic, and labels are scoped to your current project; use `project:target` (e.g. `ertangle:*`, `ertangle:#topic`, `ertangle:coordinator`, `ertangle:worker/impl`) or `project` for cross-project delivery. For another host use `project@host:target` (the receiver matches the project name against its own known projects and asks its user when the match is ambiguous), or reply to a remote sender with its `from` value (`label@host`). Idle or sleeping recipients are woken automatically; status and artifact messages only land in the inbox without waking them. The reply's `note` says whether a direct recipient on this host was woken or is told later.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": {
                        "type": "string",
                        "description": "Recipient: session id (ses_...), label (worker/impl), #topic, *, or cross-project project:target (e.g. ertangle:*, ertangle:#topic, ertangle:coordinator)"
                    },
                    "project": {
                        "type": "string",
                        "description": "Optional: target project name or path (overrides prefix in `to` if both are provided)"
                    },
                    "body": {
                        "type": "string",
                        "description": "Message body"
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["chat", "handoff", "question", "answer", "status", "artifact"],
                        "description": "Message kind (default: chat)"
                    },
                    "reply_to": {
                        "type": "string",
                        "description": "Optional: id of the message being replied to (msg_...)"
                    }
                },
                "required": ["to", "body"]
            }
        }),
        json!({
            "name": "ertangle_inbox",
            "description": "Read messages addressed to you (by default only unread ones, advancing the read cursor).",
            "annotations": { "readOnlyHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "unread_only": {
                        "type": "boolean",
                        "description": "Only fetch unread messages (default: true)"
                    },
                    "channel": {
                        "type": "string",
                        "description": "Optional: only fetch messages sent to this #topic channel"
                    }
                }
            }
        }),
        json!({
            "name": "ertangle_wait",
            "description": "Block until the next message addressed to you arrives (bounded by a timeout, never blocks forever).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout_ms": {
                        "type": "integer",
                        "description": "Timeout in milliseconds (default 30000, max 240000)"
                    },
                    "from": {
                        "type": "string",
                        "description": "Optional: only wait for messages from this peer (id or label)"
                    },
                    "channel": {
                        "type": "string",
                        "description": "Optional: only wait for messages on this #topic channel"
                    }
                }
            }
        }),
        json!({
            "name": "ertangle_subscribe",
            "description": "Subscribe your session to one or more #topic channels to receive channel messages.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channels": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Channel names to subscribe to (with or without leading #)"
                    }
                },
                "required": ["channels"]
            }
        }),
        json!({
            "name": "ertangle_unsubscribe",
            "description": "Unsubscribe your session from one or more #topic channels.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channels": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Channel names to unsubscribe from (with or without leading #)"
                    }
                },
                "required": ["channels"]
            }
        }),
        json!({
            "name": "ertangle_ask",
            "description": "Ask a peer a question and block until it replies (request/response handshake). If the peer is idle, the daemon wakes it automatically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "peer": {
                        "type": "string",
                        "description": "Session id or label of the peer; on another host `project@host:target`, or the `label@host` a remote message came from"
                    },
                    "question": {
                        "type": "string",
                        "description": "Question to ask"
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "description": "Timeout for the reply in milliseconds (default 60000)"
                    }
                },
                "required": ["peer", "question"]
            }
        }),
        json!({
            "name": "ertangle_task_list",
            "description": "List tasks on the shared task board. Defaults to non-done tasks in the current project. Each task carries `depends_on` (prerequisite task ids) and `waiting_on` (the prerequisites that are not done yet, with title, status and assignee); a `blocked` task with a non-empty `waiting_on` is unblocked automatically when they finish.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_done": {
                        "type": "boolean",
                        "description": "Include completed (`done`) tasks (default false)"
                    },
                    "all_projects": {
                        "type": "boolean",
                        "description": "Include tasks from all projects instead of only the current project (default false)"
                    },
                    "include_detail": {
                        "type": "boolean",
                        "description": "Include full task `detail` text (default: false; when false, returns single-line `detail_preview` <= 120 bytes)"
                    }
                }
            }
        }),
        json!({
            "name": "ertangle_task_create",
            "description": "Create a task on the shared task board. When an assignee is given, a handoff message is delivered and an idle assignee is woken. With `depends_on`, a task whose prerequisites are not all done is created as `blocked` and the assignee is NOT notified yet; once every prerequisite is done it turns `todo` and the assignee is notified and woken automatically, so you do not need to wait and re-send.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "description": "Task title"
                    },
                    "detail": {
                        "type": "string",
                        "description": "Task details"
                    },
                    "assignee": {
                        "type": "string",
                        "description": "Assignee (session id or label)"
                    },
                    "depends_on": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ids of prerequisite tasks (must exist). The task stays blocked until all of them are done."
                    },
                    "spawn": {
                        "type": "object",
                        "description": "Deferred spawn: the daemon starts a worker for this task once `when` holds and the normal spawn gate passes, then sends the creator `TASK_SPAWNED <id> <session>`. Survives daemon restarts. Pass `null` in ertangle_task_update to cancel.",
                        "properties": {
                            "kind": { "type": "string", "description": "Agent kind (default: `when.agent`)" },
                            "model": { "type": "string" },
                            "label": { "type": "string" },
                            "prompt": { "type": "string", "description": "Initial prompt of the worker" },
                            "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"] },
                            "when": {
                                "type": "object",
                                "properties": {
                                    "agent": { "type": "string", "description": "Agent whose quota is watched" },
                                    "max_used_percent": { "type": "number", "description": "Start at or below this usage (default 90)" }
                                },
                                "required": ["agent"]
                            }
                        },
                        "required": ["prompt", "when"]
                    },
                    "contract": {
                        "type": "object",
                        "description": "Optional deterministic completion contract enforced when transitioning to `review` or `done`.",
                        "properties": {
                            "allowed_paths": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Repo-relative glob patterns of allowed modified files (empty = unrestricted)"
                            },
                            "forbidden_paths": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Repo-relative glob patterns of forbidden modified files"
                            },
                            "verify_cmd": {
                                "type": "string",
                                "description": "Verification command (\"check\" / \"ertangle check\" for agents; custom shell commands restricted to human-created tasks)"
                            },
                            "max_diff_lines": {
                                "type": "integer",
                                "description": "Maximum allowed total changed lines (added + removed)"
                            },
                            "require_clean_tree": {
                                "type": "boolean",
                                "description": "Require clean git working tree (excluding .ertangle/)"
                            }
                        }
                    }
                },
                "required": ["title"]
            }
        }),
        json!({
            "name": "ertangle_task_update",
            "description": "Update a task's status, assignee, or details. Reassigning wakes the new assignee. Setting a task to `done` unblocks the tasks that depend on it and notifies their assignees. Pass `report` with `status: \"done\"` or `\"blocked\"` to atomically send `TASK_DONE <id> <report>` or `TASK_BLOCKED <id> <report>` to your parent session in the same call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Task id (task_...)"
                    },
                    "status": {
                        "type": "string",
                        "enum": ["todo", "doing", "blocked", "review", "done"],
                        "description": "New task status"
                    },
                    "assignee": {
                        "type": "string",
                        "description": "New assignee"
                    },
                    "detail": {
                        "type": "string",
                        "description": "New task details"
                    },
                    "amend": {
                        "type": "string",
                        "description": "Append a numbered amendment (A1, A2, ...) to the task and wake the assignee with `TASK_AMENDED <id> A<n>: <text>`. The assignee must acknowledge it before `review` / `done`."
                    },
                    "ack_amendments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Acknowledge amendments by id (e.g. [\"A1\"]) or [\"all\"]. Moving to `review` / `done` with open amendments is rejected; the task creator can force-close."
                    },
                    "spawn": {
                        "type": "object",
                        "description": "Deferred spawn: the daemon starts a worker for this task once `when` holds and the normal spawn gate passes, then sends the creator `TASK_SPAWNED <id> <session>`. Survives daemon restarts. Pass `null` in ertangle_task_update to cancel.",
                        "properties": {
                            "kind": { "type": "string", "description": "Agent kind (default: `when.agent`)" },
                            "model": { "type": "string" },
                            "label": { "type": "string" },
                            "prompt": { "type": "string", "description": "Initial prompt of the worker" },
                            "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh", "max"] },
                            "when": {
                                "type": "object",
                                "properties": {
                                    "agent": { "type": "string", "description": "Agent whose quota is watched" },
                                    "max_used_percent": { "type": "number", "description": "Start at or below this usage (default 90)" }
                                },
                                "required": ["agent"]
                            }
                        },
                        "required": ["prompt", "when"]
                    },
                    "report": {
                        "type": "string",
                        "description": "Optional concise summary: when status is `done` or `blocked`, automatically sends `TASK_DONE <id> <report>` or `TASK_BLOCKED <id> <report>` to your parent session; do not send it again with ertangle_send"
                    }
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "ertangle_task_delete",
            "description": "Delete a task from the shared task board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Task id (task_...)"
                    }
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": "ertangle_review_submit",
            "description": "Submit a code review verdict for a task or session (Reviewer sessions). `approve` releases a held task and the merge gate; `request_changes` sends it back to the worker; `comment` is advisory only. Pass task_id or session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "verdict": {
                        "type": "string",
                        "enum": ["approve", "request_changes", "comment"]
                    },
                    "summary": {
                        "type": "string",
                        "description": "Concise findings or reason"
                    },
                    "task_id": { "type": "string", "description": "Reviewed task id (task_...)" },
                    "session": { "type": "string", "description": "Reviewed session id or label" }
                },
                "required": ["verdict", "summary"]
            }
        }),
        json!({
            "name": "ertangle_spawn",
            "description": "Spawn a new child agent session (e.g. a coordinator spawning a worker into its own git worktree to implement in parallel). Costs tokens and quota: spawn only when parallelism is worth it, give a self-contained prompt, and check quota via ertangle_whoami first. Pass `task_id` or `task_title` to bind or create a board task in the same call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "description": "Agent kind: opencode | claude | codex | antigravity | copilot. Do not pass this unless the user explicitly named an agent. If omitted, ertangle uses [roles.<role>].agent, then for workers the first installed agent in [defaults].worker_order with available quota (skipping reached quotas and preferring agents below the QUOTA_WARN threshold), then your own kind (parent), [defaults].agent, and finally opencode. The model is not inherited."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Task prompt to run immediately after startup"
                    },
                    "label": {
                        "type": "string",
                        "description": "Human-readable label, e.g. worker/impl"
                    },
                    "role": {
                        "type": "string",
                        "description": "Role: coordinator | worker | reviewer (default: worker)"
                    },
                    "worktree": {
                        "type": "boolean",
                        "description": "Create a dedicated git worktree. Agent-spawned sessions use one by default (config [agent_spawn] worktree)"
                    },
                    "permission": {
                        "type": "string",
                        "enum": ["ask", "auto", "bypass"],
                        "description": "Permission policy (default from config.toml; never higher than the parent's)"
                    },
                    "effort": {
                        "type": "string",
                        "enum": ["low", "medium", "high", "xhigh", "max"],
                        "description": "Reasoning effort for the child agent (supported by claude, codex; others may reject it). Omit unless needed: efforts above the user's configured limit make the user confirm, and cost them money"
                    },
                    "model": {
                        "type": "string",
                        "description": "Model for the child agent. Omit to use the configured default; prefer cheaper models for workers. Models outside the user's allowed list make the user confirm, or be rejected"
                    },
                    "budget_usd": {
                        "type": "number",
                        "description": "Cost limit in USD for the child session (defaults to config.toml; never higher than the parent's remaining budget)"
                    },
                    "defer_until_quota": {
                        "type": "boolean",
                        "description": "If the spawn is refused for quota, store it on a task and start it automatically after the reset instead of failing"
                    },
                    "max_used_percent": {
                        "type": "number",
                        "description": "Usage threshold for `defer_until_quota` (default: the quota warn threshold)"
                    },
                    "task_id": {
                        "type": "string",
                        "description": "Optional existing task id (task_...) to automatically assign to the spawned session"
                    },
                    "task_title": {
                        "type": "string",
                        "description": "Optional title to atomically create a new task on the task board assigned to the spawned session"
                    },
                    "depends_on": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional prerequisite task ids when creating a task via `task_title`"
                    },
                    "channels": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional #topic channels to subscribe the spawned session to on startup"
                    },
                    "project": {
                        "type": "string",
                        "description": "Optional target project or cross-host address `project@host` (e.g. `api@gpu`) or `@host`. `@host` targets the project with the same name as the caller's project on that host. The receiver matches the project name against its known projects and asks its user when it is ambiguous; use `scratch@host` for a scratch workspace."
                    },
                    "scratch": {
                        "type": "boolean",
                        "description": "Run in a throwaway directory instead of a project, for tasks that need no checkout. No worktree, diff or merge; share results by message or file transfer. Combine with `project: \"@host\"` (or use `scratch@host`) to run on another host."
                    }
                },
                "required": ["prompt"]
            }
        }),
        json!({
            "name": "ertangle_artifact_share",
            "description": "Share an artifact (file path, git branch, or diff) on the bus and task board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "File path, branch name, or diff summary"
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["file", "branch", "diff"],
                        "description": "Artifact kind (default: file)"
                    },
                    "note": {
                        "type": "string",
                        "description": "Additional note"
                    }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "ertangle_approve",
            "description": "Internal: permission prompt tool used by Claude Code (--permission-prompt-tool). Forwards a tool-use approval request to ertangle and returns the decision.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool_name": { "type": "string" },
                    "input": { "type": "object" },
                    "tool_use_id": { "type": "string" }
                },
                "required": ["tool_name"]
            }
        }),
        json!({
            "name": "ertangle_status",
            "description": "Update your short progress status shown in the TUI, and optionally record structured handoff checkpoint fields.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Short progress text, e.g. \"running unit tests\""
                    },
                    "verified_facts": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Verified facts to record in the session checkpoint"
                    },
                    "ruled_out": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ruled-out hypotheses or dead ends to record in the session checkpoint"
                    },
                    "next_step": {
                        "type": "string",
                        "description": "Immediate next step for handoff continuity"
                    },
                    "replace_checkpoint": {
                        "type": "boolean",
                        "description": "If true, replace verified_facts/ruled_out lists instead of appending"
                    }
                },
                "required": ["text"]
            }
        }),
        json!({
            "name": "ertangle_question",
            "description": "Ask the user an interactive question with options or freeform text, and wait for their answer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "description": "The question to ask the user"
                    },
                    "header": {
                        "type": "string",
                        "description": "Short category or title for the question"
                    },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Available choices for the user to select from"
                    },
                    "multi_select": {
                        "type": "boolean",
                        "description": "Whether the user can select multiple choices (default false)"
                    }
                },
                "required": ["question"]
            }
        }),
        json!({
            "name": "ertangle_diff",
            "description": "Get the git diff of a session's workspace (for a coordinator or reviewer to inspect changes). Large lockfiles and generated designer/snapshot files are folded by default unless listed in `paths`.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": {
                        "type": "string",
                        "description": "Target session id or label (defaults to yourself)"
                    },
                    "stat_only": {
                        "type": "boolean",
                        "description": "If true, return only changed file paths and +added/-removed line counts without unified diff hunks"
                    },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of relative file or directory paths to filter the diff (also expands folded lock/generated files)"
                    },
                    "max_lines": {
                        "type": "integer",
                        "description": "Maximum number of lines to return (default 800; 0 for unlimited)"
                    }
                }
            }
        }),
        json!({
            "name": "ertangle_shell_history",
            "description": "Query recent user-invoked `!` / `!!` shell executions (newest first) with running/exited status, exit code, and secret-redacted tail output on demand.",
            "annotations": { "readOnlyHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": {
                        "type": "string",
                        "description": "Target session id or label (defaults to yourself; pass \"*\" for all sessions)"
                    },
                    "id": {
                        "type": "string",
                        "description": "Optional shell execution id (e.g. sh_...) to inspect a single command"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Maximum number of recent entries to return (default 10, max 50)"
                    },
                    "tail_lines": {
                        "type": "integer",
                        "description": "Maximum tail lines of output per entry (default 40, max 200; 0 omits output)"
                    }
                }
            }
        }),
        json!({
            "name": "ertangle_kill",
            "description": "Terminate a session you spawned (directly or through its descendants), including a worker on another host. Its worktree is removed when nothing in it is needed any more; otherwise the note says why it is kept.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": {
                        "type": "string",
                        "description": "Session id or label to terminate"
                    }
                },
                "required": ["session"]
            }
        }),
        json!({
            "name": "ertangle_merge",
            "description": "Merge a worker session's worktree branch back into the main workspace. Uncommitted changes there are fine unless they touch the same files; those are named in the error.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session": {
                        "type": "string",
                        "description": "Worker session id or label to merge"
                    },
                    "dry_run": {
                        "type": "boolean",
                        "description": "If true, only report files to commit and fast-forwardability without modifying the workspace"
                    },
                    "strategy": {
                        "type": "string",
                        "description": "Optional merge strategy override: merge | squash | rebase. Omit to use the configured git.merge_strategy default.",
                        "enum": ["merge", "squash", "rebase"]
                    },
                    "resolve": {
                        "type": "boolean",
                        "description": "On conflict, auto-resolve trivial hunks or hand the conflict to the worker (default: git.auto_resolve_conflicts, true). After a hand-off, wait for its TASK_DONE and merge again."
                    }
                },
                "required": ["session"]
            }
        }),
    ]
}

pub(crate) use ertangle_core::extract_prefixed_id;

/// Injects `[Assigned task_id: <tid>]` at the beginning of an initial prompt if not already present.
pub(crate) fn prepend_assigned_task_id(prompt: &str, task_id: Option<&str>) -> String {
    if let Some(tid) = task_id {
        let trimmed_tid = tid.trim();
        if !trimmed_tid.is_empty() && !prompt.contains(trimmed_tid) {
            return format!("[Assigned task_id: {trimmed_tid}]\n\n{prompt}");
        }
    }
    prompt.to_string()
}

/// Default threshold of a deferred spawn that names no `max_used_percent`.
const DEFAULT_DEFER_PERCENT: f32 = crate::quota_watch::DEFAULT_WARN_PERCENT;

/// Parses the `spawn` parameter of the task tools; `requester` becomes the new session's parent.
fn parse_pending_spawn(v: &Value, requester: &str) -> Result<Box<ertangle_core::PendingSpawn>> {
    let text = |key: &str| {
        v[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let agent_kind =
        |s: &str| AgentKind::parse(s).with_context(|| format!("unknown agent kind: {s}"));
    let when = &v["when"];
    let agent = agent_kind(
        when["agent"]
            .as_str()
            .context("missing required parameter `spawn.when.agent`")?,
    )?;
    let max_used_percent = when["max_used_percent"]
        .as_f64()
        .map_or(DEFAULT_DEFER_PERCENT, |p| p as f32);
    Ok(Box::new(ertangle_core::PendingSpawn {
        kind: v["kind"].as_str().map(agent_kind).transpose()?,
        model: text("model"),
        label: text("label"),
        prompt: text("prompt").context("missing required parameter `spawn.prompt`")?,
        effort: text("effort"),
        role: v["role"].as_str().map(Role::parse),
        worktree: v["worktree"].as_bool().unwrap_or(false),
        permission: v["permission"].as_str().and_then(PermissionPolicy::parse),
        budget_usd: v["budget_usd"].as_f64(),
        channels: Vec::new(),
        requested_by: Some(requester.to_string()),
        permission_cap: None,
        when: ertangle_core::SpawnCondition {
            agent,
            max_used_percent,
        },
    }))
}

/// Formats an automatic parent report body for `ertangle_task_update` when `report` is provided (T99).
pub(crate) fn format_task_parent_report(
    task_id: &str,
    status: Option<TaskStatus>,
    report: Option<&str>,
) -> Option<String> {
    let summary = report?.trim();
    if summary.is_empty() {
        return None;
    }
    match status? {
        TaskStatus::Done => Some(format!("TASK_DONE {task_id} {summary}")),
        TaskStatus::Blocked => Some(format!("TASK_BLOCKED {task_id} {summary}")),
        _ => None,
    }
}

/// The `label@host` to report to when `task_id` is not on this board and `session` was spawned
/// from another host.
fn remote_parent_of_unknown_task(
    state: &ertangle_core::State,
    session: &str,
    task_id: &str,
) -> Option<String> {
    if state.tasks.contains_key(task_id) {
        return None;
    }
    let sid = state.resolve_session_id(session)?;
    let parent = state.sessions.get(&sid)?.remote_parent.as_ref()?;
    Some(parent.address())
}

/// Returns an advisory `REVIEW_SUGGESTED` line for a `Done` report when the task is not yet
/// approved and the worker's diff meets `[review.suggest]` thresholds (T202).
pub(crate) fn review_suggestion_for_task(
    state: &ertangle_core::State,
    session: &str,
    task_id: &str,
    status: Option<TaskStatus>,
) -> Option<String> {
    if status != Some(TaskStatus::Done) {
        return None;
    }
    if state
        .tasks
        .get(task_id)
        .is_some_and(|t| t.review_verdict == Some(ReviewVerdict::Approve))
    {
        return None;
    }
    let sid = state.resolve_session_id(session)?;
    let s = state.sessions.get(&sid)?;
    let cwd = std::path::Path::new(&s.cwd);
    let root = std::path::Path::new(s.project_root());
    let config_dir = if cwd.join(".ertangle").join("config.toml").is_file() {
        cwd
    } else {
        root
    };
    let cfg = crate::config::Config::load(&crate::paths::config_dir(), config_dir);
    let repo = crate::git::session_repo(root, s);
    crate::review_suggest::suggest_review(&repo, s, &cfg, task_id)
}

/// Appends the advisory `REVIEW_SUGGESTED` line to `report_body` when applicable (T202).
fn append_review_suggestion(
    state: &ertangle_core::State,
    session: &str,
    task_id: &str,
    status: Option<TaskStatus>,
    report_body: &mut String,
) {
    if let Some(hint) = review_suggestion_for_task(state, session, task_id, status) {
        report_body.push('\n');
        report_body.push_str(&hint);
    }
}

/// Returns `true` when a `Done` transition was held for review, so the parent report must wait.
pub(crate) fn should_defer_parent_report(
    state: &ertangle_core::State,
    task_id: &str,
    requested: Option<TaskStatus>,
) -> bool {
    requested == Some(TaskStatus::Done)
        && state
            .tasks
            .get(task_id)
            .is_some_and(|t| t.status == TaskStatus::Review && t.pending_done_after_review)
}

/// Extracts the `warning: ...` line a task handler appended to its reply note.
pub(crate) fn note_warning(note: &str) -> Option<&str> {
    note.lines()
        .find_map(|l| l.strip_prefix(crate::handlers::task::WARNING_PREFIX))
}

pub(crate) fn parse_merge_strategy(s: Option<&str>) -> Option<MergeStrategy> {
    s.and_then(|val| val.parse::<MergeStrategy>().ok())
}

fn roundtrip(req: &Request) -> Result<Frame> {
    let mut c = Client::connect()?;
    // Approval and question requests become cards a human reads; the rest answer the agent.
    match req {
        Request::McpPermission { .. } | Request::McpQuestion { .. } => c.send(req)?,
        _ => c.send_for_agent(req)?,
    }
    loop {
        match c.recv()? {
            Frame::Ready { .. } => continue,
            Frame::Error { message } => bail!(agent_error(message)),
            other => return Ok(other),
        }
    }
}

/// Replaces an old daemon's parse error with what the agent can act on.
fn agent_error(message: String) -> String {
    let Some(version) = crate::query_older_daemon(&message) else {
        return message;
    };
    older_daemon_message(&version, crate::remote_daemon_addr().as_deref())
}

fn older_daemon_message(version: &str, remote: Option<&str>) -> String {
    match remote {
        Some(host) => format!(
            "the ertangle daemon on {host} is still {version}; it has to be restarted on that host to use this"
        ),
        None => format!(
            "the ertangle daemon is still {version}; ask the user to restart it (`ertangle restart`) to use this"
        ),
    }
}

/// Whether `peer` has the `label@host` form of a session on another host.
pub fn is_remote_label(peer: &str) -> bool {
    peer.rsplit_once('@')
        .is_some_and(|(label, _)| !label.is_empty())
}

/// Whether `peer` is this session's spawner or worker on another host, so that its answer
/// arrives under a `label@host` name.
fn is_relayed_peer(session: &str, peer: &str) -> bool {
    matches!(
        roundtrip(&Request::StateSummary),
        Ok(Frame::Snapshot { state }) if relayed_peer_in(&state, session, peer)
    )
}

fn relayed_peer_in(state: &ertangle_core::State, session: &str, peer: &str) -> bool {
    if state.resolve_session_id(peer).is_some() {
        return false;
    }
    let is_spawner = state
        .resolve_session_id(session)
        .and_then(|sid| state.sessions.get(&sid)?.remote_parent.as_ref())
        .is_some_and(|p| peer == "parent" || peer == p.session);
    is_spawner
        || state
            .remote_workers
            .iter()
            .any(|w| w.session_id == peer || w.label == peer)
}

/// Response format required by Claude `--permission-prompt-tool` (returned as a JSON string).
fn approval_response(allowed: bool, input: &Value, reason: Option<&str>) -> Value {
    let v = if allowed {
        json!({ "behavior": "allow", "updatedInput": input })
    } else {
        json!({ "behavior": "deny", "message": reason.unwrap_or("Denied by ertangle") })
    };
    Value::String(v.to_string())
}

/// Collects answers for Claude's native question tool and returns an allowed tool response
/// whose `updatedInput` carries the `answers` map expected by Claude.
fn question_permission_response(session: &str, tool: &str, input: &Value) -> Result<Value> {
    let questions =
        ertangle_adapter::question::parse_tool_call_questions(session, tool, &input.to_string());
    let mut answers = serde_json::Map::new();
    for question in questions {
        let frame = roundtrip(&Request::McpQuestion {
            session: session.to_string(),
            question: question.question.clone(),
            header: question.header.clone(),
            options: question.options.iter().map(|o| o.label.clone()).collect(),
            multi_select: question.multi_select,
        })?;
        let Frame::QuestionAnswer { answers: selected } = frame else {
            bail!("failed to collect answer for {}", question.question);
        };
        if selected.is_empty() {
            return Ok(approval_response(
                false,
                input,
                Some("The user did not answer the question."),
            ));
        }
        let value = if question.multi_select {
            json!(selected)
        } else {
            json!(selected.first().cloned().unwrap_or_default())
        };
        answers.insert(question.question, value);
    }

    Ok(approval_response(
        true,
        &apply_question_answers(input, answers),
        None,
    ))
}

/// Merges collected answers into the original tool input for Claude's `updatedInput`.
fn apply_question_answers(input: &Value, answers: serde_json::Map<String, Value>) -> Value {
    let mut updated = input.clone();
    if !updated.is_object() {
        updated = json!({});
    }
    if let Some(obj) = updated.as_object_mut() {
        obj.insert("answers".to_string(), Value::Object(answers));
    }
    updated
}

fn whoami_payload(
    s: &ertangle_core::Session,
    state: &ertangle_core::State,
    now: u64,
) -> Result<Value> {
    let quotas: Vec<Value> = state
        .quotas
        .values()
        .map(|q| {
            let mut obj = json!({
                "agent": q.agent,
                "used_percent": q.max_used_live(now),
                "reached": q.is_reached(now),
                "summary": q.summary(now),
            });
            if q.splits_by_model_family() {
                // Claude / GPT models are metered separately from the figures above.
                let model = Some("claude-");
                if let Some(map) = obj.as_object_mut() {
                    map.insert(
                        "third_party_used_percent".into(),
                        json!(q.max_used_live_for(model, now)),
                    );
                    map.insert(
                        "third_party_reached".into(),
                        json!(q.is_reached_for(model, now)),
                    );
                }
            }
            obj
        })
        .collect();
    let auth: Vec<Value> = state
        .auth_statuses
        .values()
        .map(|a| {
            let mut obj = serde_json::Map::new();
            obj.insert("agent".into(), json!(a.agent));
            obj.insert("state".into(), json!(a.state));
            if a.state != ertangle_core::AuthState::Ready {
                if let Some(detail) = &a.detail {
                    obj.insert("detail".into(), json!(detail));
                }
                obj.insert("checked_ms".into(), json!(a.checked_ms));
            }
            Value::Object(obj)
        })
        .collect();
    Ok(json!({
        "id": s.id,
        "label": s.label,
        "kind": s.kind,
        "role": s.role,
        "model": s.model,
        "effort": s.effort,
        "cwd": s.cwd,
        "branch": s.branch,
        "parent": s.parent.clone().or_else(|| s.remote_parent.as_ref().map(|p| p.address())),
        "status": s.status,
        "status_note": s.status_note,
        "context": s.context,
        "cost": s.cost,
        "budget_usd": s.budget_usd,
        "over_budget": s.over_budget,
        "limit_hit": s.limit_hit,
        "token_limit": s.token_usage().map(|(_, limit)| limit),
        "channels": s.channels,
        "quotas": quotas,
        "auth": auth,
    }))
}

fn handle_ertangle_peers<F>(session: &str, args: &Value, mut roundtrip: F) -> Result<Value>
where
    F: FnMut(&Request) -> Result<Frame>,
{
    let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
        bail!("failed to fetch state snapshot");
    };
    let project_arg = args["project"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let all_projects = args["all_projects"].as_bool().unwrap_or(false);
    let include_ended = args["include_ended"].as_bool().unwrap_or(false);
    let limit = args["limit"]
        .as_u64()
        .map(|n| n as usize)
        .or(if include_ended { Some(20) } else { None });

    let mut project_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for s in state.sessions.values() {
        if s.status.is_live() {
            *project_counts
                .entry(s.project_root().to_string())
                .or_insert(0) += 1;
        }
    }
    let active_projects: Vec<Value> = project_counts
        .into_iter()
        .map(|(root, live_count)| {
            json!({
                "project": ertangle_core::State::project_name_of(&root),
                "project_root": root,
                "live_count": live_count,
            })
        })
        .collect();

    let filter_proj: Option<String> = if let Some(p) = project_arg {
        Some(
            state
                .resolve_project_root(p)
                .map_err(|e| anyhow::anyhow!(e))?,
        )
    } else if !all_projects {
        state
            .sessions
            .get(session)
            .map(|s| s.project_root().to_string())
    } else {
        None
    };

    let now = ertangle_core::now_millis();
    let mut matching: Vec<&ertangle_core::Session> = state
        .sessions_sorted()
        .into_iter()
        .filter(|s| include_ended || s.status.is_live())
        .filter(|s| filter_proj.as_deref().is_none_or(|p| s.project_root() == p))
        .collect();
    if include_ended {
        // Keep live sessions first, then sort ended sessions newest-first.
        matching.sort_by(|a, b| {
            let a_live = a.status.is_live();
            let b_live = b.status.is_live();
            b_live.cmp(&a_live).then_with(|| {
                if !a_live && !b_live {
                    let a_ts = a.ended_ms.unwrap_or(a.created_ms);
                    let b_ts = b.ended_ms.unwrap_or(b.created_ms);
                    b_ts.cmp(&a_ts).then_with(|| a.id.cmp(&b.id))
                } else {
                    a.id.cmp(&b.id)
                }
            })
        });
    }
    let truncated = limit.is_some_and(|max| matching.len() > max);
    if let Some(max) = limit {
        matching.truncate(max);
    }

    let peers: Vec<Value> = matching
        .into_iter()
        .map(|s| {
            let quota = state.quotas.get(s.kind.id());
            let model = s.model.as_deref();
            let quota_reached = quota.is_some_and(|q| {
                q.is_reached_for(model, now) || q.max_used_live_for(model, now) >= 100.0
            });
            let auth = state.auth_statuses.get(s.kind.id());
            let unavailable_reason = if let Some(a) = auth.filter(|a| !a.state.is_schedulable()) {
                Some(match a.state {
                    ertangle_core::AuthState::Expired => "auth expired",
                    ertangle_core::AuthState::Missing => "auth missing",
                    _ => "auth unavailable",
                })
            } else if quota_reached {
                Some("quota exhausted")
            } else if !s.status.is_live() {
                Some("session ended")
            } else {
                None
            };
            let mut obj = serde_json::Map::new();
            obj.insert("id".into(), json!(s.id));
            obj.insert("label".into(), json!(s.label));
            if s.display_name() != s.label {
                obj.insert("title".into(), json!(s.title));
            }
            obj.insert("kind".into(), json!(s.kind.id()));
            obj.insert("role".into(), json!(s.role.id()));
            obj.insert("status".into(), json!(s.status));
            if let Some(note) = &s.status_note {
                obj.insert("status_note".into(), json!(note));
            }
            obj.insert("cwd".into(), json!(s.cwd));
            if let Some(branch) = &s.branch {
                obj.insert("branch".into(), json!(branch));
            }
            if let Some(parent) = &s.parent {
                obj.insert("parent".into(), json!(parent));
            }
            if !s.channels.is_empty() {
                obj.insert("channels".into(), json!(s.channels));
            }
            obj.insert("quota_reached".into(), json!(quota_reached));
            obj.insert(
                "quota_used_percent".into(),
                json!(quota.map_or(0.0, |q| q.max_used_live_for(model, now))),
            );
            if let Some(a) = auth {
                obj.insert("auth_state".into(), json!(a.state.id()));
            }
            if let Some(reason) = unavailable_reason {
                obj.insert("unavailable_reason".into(), json!(reason));
            }
            Value::Object(obj)
        })
        .collect();
    let mut res = json!({ "self": session, "peers": peers, "active_projects": active_projects });
    if truncated {
        if let Some(obj) = res.as_object_mut() {
            obj.insert("truncated".into(), json!(true));
        }
    }
    Ok(res)
}

/// Executes a single MCP tool call.
pub fn call_tool(session: &str, name: &str, args: &Value) -> Result<Value> {
    call_tool_with(session, name, args, roundtrip)
}

pub(crate) fn call_tool_with<F>(
    session: &str,
    name: &str,
    args: &Value,
    mut roundtrip: F,
) -> Result<Value>
where
    F: FnMut(&Request) -> Result<Frame>,
{
    match name {
        "ertangle_whoami" => {
            let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
                bail!("failed to fetch state snapshot");
            };
            let resolved: SessionId = state
                .resolve_session_id(session)
                .unwrap_or_else(|| session.to_string());
            if let Some(s) = state.sessions.get(&resolved) {
                Ok(whoami_payload(s, &state, ertangle_core::now_millis())?)
            } else {
                Ok(json!({ "id": session, "role": "human" }))
            }
        }

        "ertangle_peers" => handle_ertangle_peers(session, args, &mut roundtrip),

        "ertangle_send" => {
            let to_str = args["to"]
                .as_str()
                .context("missing required parameter `to`")?;
            let body = args["body"]
                .as_str()
                .context("missing required parameter `body`")?
                .to_string();
            let kind = args["kind"]
                .as_str()
                .and_then(MsgKind::parse)
                .unwrap_or(MsgKind::Chat);
            let reply_to = args["reply_to"].as_str().map(|s| s.to_string());
            let (parsed_project, target) = Target::parse_scoped(to_str);
            let project = args["project"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or(parsed_project);
            let frame = roundtrip(&Request::BusSend {
                from: Some(session.to_string()),
                to: target,
                kind,
                body,
                reply_to,
                project,
            })?;
            let note = match frame {
                Frame::Ok { note } => note.unwrap_or_default(),
                _ => String::new(),
            };
            let id = extract_prefixed_id(&note, "msg_").unwrap_or(&note);
            let mut out = json!({ "ok": true, "id": id, "note": note });
            if let Some(w) = note_warning(&note) {
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("warning".to_string(), json!(w));
                }
            }
            Ok(out)
        }

        "ertangle_inbox" => {
            let unread_only = args["unread_only"].as_bool().unwrap_or(true);
            let channel = args["channel"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            match roundtrip(&Request::BusInbox {
                session: session.to_string(),
                unread_only,
                channel,
            })? {
                Frame::Messages { messages, .. } => Ok(json!({ "messages": messages })),
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_wait" => {
            let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(30_000);
            let from = args["from"].as_str().map(|s| s.to_string());
            let channel = args["channel"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            match roundtrip(&Request::BusWait {
                session: session.to_string(),
                from,
                reply_to: None,
                timeout_ms,
                channel,
            })? {
                Frame::Messages {
                    messages,
                    timed_out,
                } => {
                    if timed_out {
                        Ok(json!({
                            "messages": messages,
                            "timed_out": true,
                            "hint": "No message arrived. If waiting on a worker, end your turn (Idle) so ertangle daemon wakes you automatically at 0 token cost instead of looping on ertangle_wait."
                        }))
                    } else {
                        Ok(json!({ "messages": messages, "timed_out": false }))
                    }
                }
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_subscribe" | "ertangle_unsubscribe" => {
            let channels: Vec<String> = args["channels"]
                .as_array()
                .context("missing required parameter `channels`")?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let (add, remove) = if name == "ertangle_subscribe" {
                (channels, vec![])
            } else {
                (vec![], channels)
            };
            let frame = roundtrip(&Request::BusSubscribe {
                session: session.to_string(),
                add,
                remove,
            })?;
            let note = match frame {
                Frame::Ok { note } => note.unwrap_or_default(),
                _ => String::new(),
            };
            Ok(json!({ "ok": true, "note": note }))
        }

        "ertangle_ask" => {
            let peer = args["peer"]
                .as_str()
                .context("missing required parameter `peer`")?;
            let question = args["question"]
                .as_str()
                .context("missing required parameter `question`")?
                .to_string();
            let timeout_ms = args["timeout_ms"].as_u64().unwrap_or(60_000);

            // `project@host:target` peers go to another daemon (T152); the reply comes back as a
            // relayed message whose `reply_to` is our question id, so wait without a sender filter.
            let (scoped_project, scoped_target) = Target::parse_scoped(peer);
            let cross_project = scoped_project.filter(|p| p.contains('@'));
            let (to, project) = match &cross_project {
                Some(_) => (scoped_target, cross_project.clone()),
                None => (Target::Direct(peer.to_string()), None),
            };
            let send_frame = match roundtrip(&Request::BusSend {
                from: Some(session.to_string()),
                to,
                kind: MsgKind::Question,
                body: question,
                reply_to: None,
                project,
            }) {
                Ok(f) => f,
                Err(e) if cross_project.is_some() => {
                    return Ok(json!({
                        "question_id": "",
                        "reply": Value::Null,
                        "timed_out": true,
                        "reason": e.to_string()
                    }));
                }
                Err(e) => return Err(e),
            };
            let qid = match send_frame {
                Frame::Ok { note: Some(n) } => extract_prefixed_id(&n, "msg_")
                    .unwrap_or_default()
                    .to_string(),
                _ => String::new(),
            };

            match roundtrip(&Request::BusWait {
                session: session.to_string(),
                // A `label@host` peer is answered by a relayed message (or a system failure
                // notice), so only `reply_to` can identify it.
                from: if cross_project.is_some()
                    || is_remote_label(peer)
                    || is_relayed_peer(session, peer)
                {
                    None
                } else {
                    Some(peer.to_string())
                },
                reply_to: if qid.is_empty() {
                    None
                } else {
                    Some(qid.clone())
                },
                timeout_ms,
                channel: None,
            })? {
                Frame::Messages {
                    mut messages,
                    timed_out,
                } => {
                    let reply = messages.pop();
                    // A dropped cross-host connection surfaces as a synthetic message (T152b).
                    if let Some(m) = reply
                        .as_ref()
                        .filter(|m| m.from == crate::xhost::XHOST_SYSTEM_SENDER)
                    {
                        return Ok(json!({
                            "question_id": qid,
                            "reply": Value::Null,
                            "timed_out": true,
                            "reason": m.body
                        }));
                    }
                    Ok(json!({
                        "question_id": qid,
                        "reply": reply,
                        "timed_out": timed_out
                    }))
                }
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_task_list" => {
            let include_done = args["include_done"].as_bool().unwrap_or(false);
            let all_projects = args["all_projects"].as_bool().unwrap_or(false);
            let include_detail = args["include_detail"].as_bool().unwrap_or(false);
            let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
                bail!("failed to fetch state snapshot");
            };
            let caller_project = state
                .resolve_session_id(session)
                .and_then(|sid| state.sessions.get(&sid))
                .map(|s| s.project_root().to_string());
            Ok(task_list_json(
                &state,
                caller_project.as_deref(),
                include_done,
                all_projects,
                include_detail,
            ))
        }

        "ertangle_task_create" => {
            let title = args["title"]
                .as_str()
                .context("missing required parameter `title`")?
                .to_string();
            let detail = args["detail"].as_str().unwrap_or("").to_string();
            let assignee = args["assignee"].as_str().map(|s| s.to_string());
            let depends_on = args["depends_on"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let contract: Option<ertangle_core::TaskContract> = match args.get("contract") {
                Some(v) if !v.is_null() => Some(
                    serde_json::from_value(v.clone()).context("invalid `contract` parameter")?,
                ),
                _ => None,
            };
            let spawn = match args.get("spawn") {
                Some(v) if !v.is_null() => Some(parse_pending_spawn(v, session)?),
                _ => None,
            };
            if spawn.is_some() && assignee.is_some() {
                bail!("pass either `assignee` or `spawn`, not both");
            }

            let frame = roundtrip(&Request::TaskCreate {
                title,
                detail,
                assignee,
                created_by: Some(session.to_string()),
                depends_on,
                project_root: None,
                contract,
            })?;
            let note = match frame {
                Frame::Ok { note } => note.unwrap_or_default(),
                _ => String::new(),
            };
            let id = note
                .split_whitespace()
                .find(|t| t.starts_with("task_"))
                .unwrap_or(&note);
            if let Some(spawn) = spawn {
                let stored = roundtrip(&Request::TaskSetSpawn {
                    id: id.to_string(),
                    spawn: Some(spawn),
                });
                let failure = match stored {
                    Ok(Frame::Ok { .. }) => None,
                    Ok(other) => Some(anyhow::anyhow!("unexpected response: {other:?}")),
                    Err(e) => Some(e),
                };
                if let Some(e) = failure {
                    // Best effort: the task is useless without its spawn, so do not leave it.
                    let _ = roundtrip(&Request::TaskDelete { id: id.to_string() });
                    return Err(e);
                }
            }
            Ok(json!({ "ok": true, "id": id, "note": note }))
        }

        "ertangle_task_update" => {
            let id = args["id"]
                .as_str()
                .context("missing required parameter `id`")?
                .to_string();
            let status = match args.get("status").and_then(|v| v.as_str()) {
                Some(s) => Some(TaskStatus::parse(s).with_context(|| {
                    format!("unknown task status: {s} (todo/doing/blocked/review/done)")
                })?),
                None => None,
            };
            let assignee = args["assignee"].as_str().map(|s| s.to_string());
            let detail = args["detail"].as_str().map(|s| s.to_string());
            let report = args["report"].as_str();
            let amend = args["amend"].as_str().map(|s| s.to_string());
            let ack_amendments: Vec<String> = args["ack_amendments"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            // Absent = unchanged, `null` = cancel.
            let spawn = match args.get("spawn") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(v) => Some(Some(parse_pending_spawn(v, session)?)),
            };

            // A worker spawned from another host reports on a task that only exists there.
            if let Some(mut report_body) = format_task_parent_report(&id, status, report) {
                if let Ok(Frame::Snapshot { state }) = roundtrip(&Request::StateSummary) {
                    if let Some(parent) = remote_parent_of_unknown_task(&state, session, &id) {
                        append_review_suggestion(&state, session, &id, status, &mut report_body);
                        roundtrip(&Request::BusSend {
                            from: Some(session.to_string()),
                            to: Target::Direct(parent.clone()),
                            kind: MsgKind::Chat,
                            body: report_body,
                            reply_to: None,
                            project: None,
                        })?;
                        return Ok(json!({ "ok": true, "id": id, "reported_to": parent }));
                    }
                }
            }

            let frame = roundtrip(&Request::TaskUpdate {
                id: id.clone(),
                status,
                assignee,
                detail,
                amend,
                ack_amendments,
                actor: Some(session.to_string()),
            })?;
            if let Some(spawn) = spawn {
                match roundtrip(&Request::TaskSetSpawn {
                    id: id.clone(),
                    spawn,
                })? {
                    Frame::Ok { .. } => {}
                    other => bail!("unexpected response: {other:?}"),
                }
            }
            let mut out = json!({ "ok": true, "id": id });
            if let Frame::Ok { note: Some(note) } = &frame {
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("note".to_string(), json!(note));
                }
                if let Some(w) = note_warning(note) {
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("warning".to_string(), json!(w));
                    }
                }
            }
            if let Some(mut report_body) = format_task_parent_report(&id, status, report) {
                if let Ok(Frame::Snapshot { state }) = roundtrip(&Request::StateSummary) {
                    if should_defer_parent_report(&state, &id, status) {
                        if let Some(obj) = out.as_object_mut() {
                            obj.insert("held_for_review".to_string(), json!(true));
                        }
                    } else {
                        append_review_suggestion(&state, session, &id, status, &mut report_body);
                        let parent_id = state
                            .resolve_session_id(session)
                            .and_then(|sid| state.sessions.get(&sid))
                            .and_then(|s| {
                                s.parent
                                    .clone()
                                    .or_else(|| s.remote_parent.as_ref().map(|p| p.address()))
                            });
                        if let Some(pid) = parent_id {
                            if let Ok(send_frame) = roundtrip(&Request::BusSend {
                                from: Some(session.to_string()),
                                to: Target::Direct(pid.clone()),
                                kind: MsgKind::Chat,
                                body: report_body,
                                reply_to: None,
                                project: None,
                            }) {
                                if let Some(obj) = out.as_object_mut() {
                                    obj.insert("reported_to".to_string(), json!(pid));
                                }
                                if let Frame::Ok { note: Some(n) } = send_frame {
                                    if let Some(w) = note_warning(&n) {
                                        if let Some(obj) = out.as_object_mut() {
                                            obj.insert("report_warning".to_string(), json!(w));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(out)
        }

        "ertangle_task_delete" => {
            let id = args["id"]
                .as_str()
                .context("missing required parameter `id`")?
                .to_string();
            let frame = roundtrip(&Request::TaskDelete { id: id.clone() })?;
            let note = match frame {
                Frame::Ok { note } => note.unwrap_or_default(),
                _ => String::new(),
            };
            Ok(json!({ "ok": true, "id": id, "note": note }))
        }

        "ertangle_review_submit" => {
            let verdict = args["verdict"]
                .as_str()
                .and_then(ertangle_core::ReviewVerdict::parse)
                .context("`verdict` must be approve | request_changes | comment")?;
            let summary = args["summary"]
                .as_str()
                .context("missing required parameter `summary`")?
                .to_string();
            let text = |key: &str| {
                args[key]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            };
            let (task_id, target) = (text("task_id"), text("session"));
            if task_id.is_none() && target.is_none() {
                bail!("pass `task_id` or `session`");
            }
            if verdict == ertangle_core::ReviewVerdict::Approve {
                let Frame::Snapshot { state } = roundtrip(&Request::StateSummary)? else {
                    bail!("failed to fetch state snapshot");
                };
                let resolve =
                    |s: &str| state.resolve_session_id(s).unwrap_or_else(|| s.to_string());
                let me = resolve(session);
                let own_task = task_id
                    .as_ref()
                    .and_then(|t| state.tasks.get(t))
                    .and_then(|t| t.assignee.as_deref())
                    .is_some_and(|a| resolve(a) == me);
                if own_task || target.as_deref().is_some_and(|t| resolve(t) == me) {
                    bail!("cannot approve your own work");
                }
            }
            match roundtrip(&Request::ReviewSubmit {
                task_id,
                session: target,
                verdict,
                summary,
            })? {
                Frame::Ok { note } => Ok(json!({ "ok": true, "note": note })),
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_spawn" => {
            let kind = match args["kind"].as_str() {
                None => None,
                Some(kind_str) => Some(
                    AgentKind::parse(kind_str)
                        .with_context(|| format!("unknown agent kind: {kind_str}"))?,
                ),
            };
            let prompt = args["prompt"]
                .as_str()
                .context("missing required parameter `prompt`")?
                .to_string();
            let label = args["label"].as_str().map(|s| s.to_string());
            let role = args["role"].as_str().map(Role::parse);
            let worktree = args["worktree"].as_bool().unwrap_or(false);
            let permission = args["permission"]
                .as_str()
                .and_then(PermissionPolicy::parse);
            let task_id_arg = args["task_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let task_title_arg = args["task_title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let depends_on: Vec<String> = args["depends_on"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            let defer = args["defer_until_quota"].as_bool().unwrap_or(false);
            if defer && args["project"].as_str().is_some_and(|p| p.contains('@')) {
                bail!("`defer_until_quota` does not support cross-host `project`");
            }
            // A deferred spawn lives on a task, so one is needed even without `task_title`.
            let fallback_title = args["label"]
                .as_str()
                .or_else(|| prompt.lines().next())
                .map(|s| detail_preview(s, 80));
            let task_title_arg = task_title_arg
                .map(str::to_string)
                .or_else(|| fallback_title.filter(|_| defer));

            let mut bound_task_id = None;
            let mut created_new_task = false;
            if let Some(tid) = task_id_arg {
                bound_task_id = Some(tid.to_string());
            } else if let Some(title) = task_title_arg {
                if let Ok(Frame::Ok {
                    note: Some(task_note),
                }) = roundtrip(&Request::TaskCreate {
                    title,
                    detail: prompt.clone(),
                    assignee: None,
                    created_by: Some(session.to_string()),
                    depends_on: depends_on.clone(),
                    project_root: None,
                    contract: None,
                }) {
                    let tid = extract_prefixed_id(&task_note, "task_")
                        .unwrap_or(&task_note)
                        .to_string();
                    bound_task_id = Some(tid);
                    created_new_task = true;
                }
            }

            let spawn_prompt = prepend_assigned_task_id(&prompt, bound_task_id.as_deref());

            let request = SpawnRequest {
                kind,
                cwd: None,
                label,
                role,
                prompt: Some(spawn_prompt),
                worktree,
                transport: Transport::Auto,
                permission,
                parent: Some(session.to_string()),
                model: args["model"].as_str().map(|s| s.to_string()),
                effort: args["effort"].as_str().map(|s| s.to_string()),
                attachments: vec![],
                inherit_from: None,
                args: vec![],
                budget_usd: args["budget_usd"].as_f64(),
                channels: args["channels"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                project: args["project"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                scratch: args["scratch"].as_bool().unwrap_or(false),
            };
            let spawn_result = match bound_task_id.clone().filter(|_| defer) {
                Some(task_id) => roundtrip(&Request::SpawnDeferrable {
                    spawn: request,
                    task_id,
                    max_used_percent: args["max_used_percent"].as_f64().map(|p| p as f32),
                }),
                None if defer => Err(anyhow::anyhow!("could not create a task to defer on")),
                None => roundtrip(&Request::Spawn(request)),
            };
            let frame = match spawn_result {
                Ok(frame @ Frame::Ok { .. }) => frame,
                Ok(other) => {
                    if created_new_task {
                        if let Some(tid) = bound_task_id.as_deref() {
                            let _ = roundtrip(&Request::TaskDelete {
                                id: tid.to_string(),
                            });
                        }
                    }
                    bail!("unexpected response from spawn: {other:?}");
                }
                Err(err) => {
                    if created_new_task {
                        if let Some(tid) = bound_task_id.as_deref() {
                            let _ = roundtrip(&Request::TaskDelete {
                                id: tid.to_string(),
                            });
                        }
                    }
                    return Err(err);
                }
            };
            let note = match frame {
                Frame::Ok { note } => note.unwrap_or_default(),
                _ => String::new(),
            };
            if defer && extract_prefixed_id(&note, "ses_").is_none() {
                return Ok(
                    json!({ "ok": true, "deferred": true, "task_id": bound_task_id, "note": note }),
                );
            }
            let spawned_id = extract_prefixed_id(&note, "ses_")
                .unwrap_or(&note)
                .to_string();
            let mut out = json!({ "ok": true, "id": spawned_id, "note": note });

            if let Some(tid) = bound_task_id {
                let status = if depends_on.is_empty() {
                    Some(TaskStatus::Doing)
                } else {
                    None
                };
                if let Ok(reply) = roundtrip(&Request::TaskUpdate {
                    id: tid.clone(),
                    status,
                    assignee: Some(spawned_id.clone()),
                    detail: None,
                    amend: None,
                    ack_amendments: Vec::new(),
                    actor: None,
                }) {
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("task_id".to_string(), json!(tid));
                        // The new worker may already be gone (e.g. it hit a limit at once).
                        if let Frame::Ok { note: Some(n) } = &reply {
                            if let Some(w) = note_warning(n) {
                                obj.insert("warning".to_string(), json!(w));
                            }
                        }
                    }
                }
            }
            Ok(out)
        }

        "ertangle_artifact_share" => {
            let path = args["path"]
                .as_str()
                .context("missing required parameter `path`")?
                .to_string();
            let kind = args["kind"]
                .as_str()
                .and_then(ArtifactKind::parse)
                .unwrap_or(ArtifactKind::File);
            let note = args["note"].as_str().unwrap_or("").to_string();
            let frame = roundtrip(&Request::ArtifactShare {
                session: session.to_string(),
                kind,
                path,
                note,
            })?;
            let msg = match frame {
                Frame::Ok { note } => note.unwrap_or_default(),
                _ => String::new(),
            };
            Ok(json!({ "ok": true, "note": msg }))
        }

        "ertangle_approve" => {
            let tool = args["tool_name"]
                .as_str()
                .or_else(|| args["name"].as_str())
                .unwrap_or("tool")
                .to_string();
            let input = args["input"].clone();
            if ertangle_adapter::question::is_question_tool(&tool) {
                return question_permission_response(session, &tool, &input);
            }
            let frame = roundtrip(&Request::McpPermission {
                session: session.to_string(),
                title: tool,
                detail: input.to_string(),
            })?;
            let (allowed, reason) = match frame {
                Frame::PermissionDecision { decision, reason } => {
                    (decision != Decision::Deny, reason)
                }
                Frame::Ok { note: Some(n) } => (n == "allow", None),
                _ => (false, None),
            };
            Ok(approval_response(allowed, &input, reason.as_deref()))
        }

        "ertangle_status" => {
            let text = args["text"]
                .as_str()
                .context("missing required parameter `text`")?
                .to_string();
            roundtrip(&Request::SessionNote {
                session: session.to_string(),
                note: text,
            })?;

            let verified_facts: Option<Vec<String>> = args
                .get("verified_facts")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                });
            let ruled_out: Option<Vec<String>> =
                args.get("ruled_out").and_then(|v| v.as_array()).map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(ToString::to_string))
                        .collect()
                });
            let next_step: Option<String> = args
                .get("next_step")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let replace = args
                .get("replace_checkpoint")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            if verified_facts.is_some() || ruled_out.is_some() || next_step.is_some() || replace {
                roundtrip(&Request::CheckpointUpdate {
                    session: session.to_string(),
                    verified_facts,
                    ruled_out,
                    next_step,
                    replace,
                })?;
            }
            Ok(json!({ "ok": true }))
        }

        "ertangle_question" => {
            let question = args["question"]
                .as_str()
                .context("missing required parameter `question`")?
                .to_string();
            let header = args["header"].as_str().map(|s| s.to_string());
            let options: Vec<String> = args["options"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let multi_select = args["multi_select"].as_bool().unwrap_or(false);

            let frame = roundtrip(&Request::McpQuestion {
                session: session.to_string(),
                question,
                header,
                options,
                multi_select,
            })?;
            let answers = match frame {
                Frame::QuestionAnswer { answers } => answers,
                _ => Vec::new(),
            };
            Ok(json!({ "answers": answers }))
        }

        "ertangle_diff" => {
            let target = args["session"].as_str().unwrap_or(session).to_string();
            let stat_only = args["stat_only"].as_bool().unwrap_or(false);
            let paths: Vec<String> = args["paths"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let max_lines = match args["max_lines"].as_u64() {
                Some(0) => None,
                Some(n) => Some(n as usize),
                None => Some(800),
            };
            let fold_generated = paths.is_empty();
            match roundtrip(&Request::WorktreeDiff {
                session: target,
                stat_only,
                paths,
                max_lines,
                fold_generated,
            })? {
                Frame::Diff {
                    session,
                    branch,
                    cwd,
                    diff,
                } => Ok(json!({
                    "session": session,
                    "branch": branch,
                    "cwd": cwd,
                    "diff": ertangle_core::redact_secrets(&diff),
                })),
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_shell_history" => {
            match roundtrip(&Request::ShellHistory(parse_shell_history_query(
                args, session,
            )))? {
                Frame::ShellHistory { entries } => Ok(json!({ "entries": entries })),
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_kill" => {
            let target = args["session"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("missing required parameter `session`")?
                .to_string();
            match roundtrip(&Request::KillSpawned {
                caller: session.to_string(),
                session: target,
            })? {
                Frame::Ok { note } => Ok(json!({ "ok": true, "note": note })),
                other => bail!("unexpected response: {other:?}"),
            }
        }

        "ertangle_merge" => {
            let target = args["session"]
                .as_str()
                .context("missing required parameter `session`")?
                .to_string();
            let dry_run = args["dry_run"].as_bool().unwrap_or(false);
            let resolve = args["resolve"].as_bool();
            let strategy = parse_merge_strategy(args["strategy"].as_str());
            match roundtrip(&Request::WorktreeMerge {
                session: target,
                dry_run,
                resolve: resolve.unwrap_or(false),
                auto_resolve: resolve.is_none(),
                requester: Some(session.to_string()).filter(|s| !s.is_empty()),
                strategy,
            })? {
                Frame::Ok { note } => Ok(json!({ "ok": true, "note": note })),
                other => bail!("unexpected response: {other:?}"),
            }
        }

        other => bail!("unknown MCP tool: {other}"),
    }
}

/// Build the `ertangle_shell_history` query: `session` defaults to the caller, `"*"` means all.
fn parse_shell_history_query(args: &Value, own_session: &str) -> ShellHistoryQuery {
    let session = match args["session"].as_str() {
        Some("*") => None,
        Some(s) if !s.is_empty() => Some(s.to_string()),
        _ => Some(own_session.to_string()),
    };
    let id = args["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // Oversized values saturate; the daemon clamps both to its own maximums.
    let count = |key: &str| {
        args[key]
            .as_u64()
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
    };
    ShellHistoryQuery {
        session,
        id,
        limit: count("limit"),
        tail_lines: count("tail_lines"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_history_query_parses_session_scope_and_counts() {
        let own = parse_shell_history_query(&json!({}), "ses_me");
        assert_eq!(own.session.as_deref(), Some("ses_me"));
        assert_eq!((own.id, own.limit, own.tail_lines), (None, None, None));

        let empty = parse_shell_history_query(&json!({"session": "", "id": ""}), "ses_me");
        assert_eq!(empty.session.as_deref(), Some("ses_me"));
        assert_eq!(empty.id, None);

        let all = parse_shell_history_query(
            &json!({"session": "*", "id": "sh_1", "limit": 3, "tail_lines": 0}),
            "ses_me",
        );
        assert_eq!(all.session, None);
        assert_eq!(all.id.as_deref(), Some("sh_1"));
        assert_eq!((all.limit, all.tail_lines), (Some(3), Some(0)));

        let bad = parse_shell_history_query(&json!({"limit": -1, "tail_lines": "5"}), "ses_me");
        assert_eq!((bad.limit, bad.tail_lines), (None, None));
    }

    #[test]
    fn mcp_initialize_and_tools_list() {
        let init = handle_rpc(
            "ses_1",
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "ertangle");
        assert!(init["result"]["instructions"].is_string());

        let quiet = handle_rpc_with(
            "ses_1",
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            false,
        )
        .unwrap();
        assert_eq!(quiet["result"]["serverInfo"]["name"], "ertangle");
        assert!(quiet["result"].get("instructions").is_none(), "{quiet}");

        // Notifications must not produce a response.
        let notif = handle_rpc(
            "ses_1",
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }),
        );
        assert!(notif.is_none());

        let list = handle_rpc(
            "ses_1",
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            }),
        )
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "ertangle_whoami",
            "ertangle_peers",
            "ertangle_send",
            "ertangle_inbox",
            "ertangle_wait",
            "ertangle_ask",
            "ertangle_task_list",
            "ertangle_task_create",
            "ertangle_task_update",
            "ertangle_spawn",
            "ertangle_artifact_share",
            "ertangle_status",
            "ertangle_question",
            "ertangle_approve",
            "ertangle_shell_history",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }

        // Verify read-only tools have the readOnlyHint annotation
        for ro_tool in [
            "ertangle_whoami",
            "ertangle_peers",
            "ertangle_inbox",
            "ertangle_task_list",
            "ertangle_diff",
            "ertangle_shell_history",
        ] {
            let t = tools.iter().find(|t| t["name"] == ro_tool).unwrap();
            assert_eq!(
                t["annotations"]["readOnlyHint"], true,
                "tool {ro_tool} should have readOnlyHint: true"
            );
        }
    }

    #[test]
    fn mcp_initialize_includes_session_label_and_respects_disable_config() {
        use ertangle_core::{AgentKind, Role, Session, SessionStatus, State};

        let global = ertangle_test_support::temp_dir("mcp-g");
        let repo = ertangle_test_support::temp_dir("mcp-r");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(repo.join(".ertangle")).unwrap();

        let mut st = State::new();
        st.sessions.insert(
            "ses_42".into(),
            Session {
                title: None,
                remote_parent: None,
                last_turn_ms: None,
                quota_wait: None,
                quota_streak: None,
                prompt_suggestion: None,
                branch_merged: false,
                scratch: false,
                id: "ses_42".into(),
                kind: AgentKind::ClaudeCode,
                label: "worker/alpha".into(),
                cwd: repo.to_string_lossy().to_string(),
                branch: Some("ertangle/ses_42".into()),
                role: Role::Worker,
                status: SessionStatus::Idle,
                model: None,
                cost: Default::default(),
                parent: Some("ses_coord".into()),
                created_ms: 0,
                transport: "stream-json".into(),
                status_note: None,
                repo_root: None,
                permission: Default::default(),
                context: None,
                native_id: None,
                budget_usd: None,
                over_budget: false,
                limit_hit: None,
                token_limit: None,
                token_limit_manual: false,
                handed_off_to: None,
                effort: None,
                slash_commands: Vec::new(),
                command_info: Vec::new(),
                active_tools: Vec::new(),
                bg_procs: Vec::new(),
                tool_calls: 0,
                ended_ms: None,
                channels: Default::default(),
            },
        );

        let res = initialize_for_state("2024-11-05", &st, "ses_42", &global, &repo);
        let inst = res["instructions"].as_str().expect("應包含 instructions");
        assert!(
            inst.contains("worker/alpha") && inst.contains("ses_42"),
            "{inst}"
        );

        // When [collab] instructions = false, MCP initialize has no instructions and Claude args have no --append-system-prompt.
        std::fs::write(
            repo.join(".ertangle/config.toml"),
            "[collab]\ninstructions = false\n",
        )
        .unwrap();
        let res_off = initialize_for_state("2024-11-05", &st, "ses_42", &global, &repo);
        assert!(res_off.get("instructions").is_none(), "{res_off}");

        let sys_append = crate::collab::for_session(&st, "ses_42", &global, &repo);
        assert!(sys_append.is_none());
        let spec = ertangle_adapter::SessionSpec {
            id: "ses_42".into(),
            kind: AgentKind::ClaudeCode,
            cwd: repo,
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
            permission: Default::default(),
            mcp_exe: None,
            system_append: sys_append,
            initial_prompt: None,
            initial_attachments: vec![],
            resume: None,
            prompt_suggestions: false,
            prior_usd: 0.0,
            prior_reported_usd: 0.0,
            cols: 80,
            rows: 24,
        };
        let flags = ertangle_adapter::claude::permission_args(&spec);
        assert!(
            !flags.iter().any(|f| f == "--append-system-prompt"),
            "{flags:?}"
        );
    }
}

/// Collapses whitespace into a single line and truncates to at most `max_bytes` UTF-8 bytes.
fn detail_preview(detail: &str, max_bytes: usize) -> String {
    let single_line = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::handoff::truncate_utf8(&single_line, max_bytes)
}

/// Return payload for `ertangle_task_list`: enriches each task with `waiting_on` (unfinished prerequisites)
/// so agents can see why a task is blocked and whom to ask.
fn task_list_json(
    state: &ertangle_core::State,
    caller_project: Option<&str>,
    include_done: bool,
    all_projects: bool,
    include_detail: bool,
) -> Value {
    let tasks: Vec<Value> = state
        .tasks
        .values()
        .filter(|t| {
            if !include_done && t.status == TaskStatus::Done {
                return false;
            }
            if !all_projects {
                if let Some(proj) = caller_project {
                    let task_project = t.project_root.as_deref().or_else(|| {
                        t.assignee
                            .as_deref()
                            .and_then(|a| state.sessions.get(a))
                            .or_else(|| t.created_by.as_deref().and_then(|c| state.sessions.get(c)))
                            .map(|s| s.project_root())
                    });
                    if task_project != Some(proj) {
                        return false;
                    }
                }
            }
            true
        })
        .map(|t| {
            let mut v = serde_json::to_value(t).unwrap_or_else(|_| json!({}));
            let waiting: Vec<Value> = state
                .unfinished_deps(t)
                .iter()
                .map(|d| {
                    json!({
                        "id": d.id,
                        "title": d.title,
                        "status": d.status.id(),
                        "assignee": d.assignee,
                    })
                })
                .collect();
            let is_dead = |sid: Option<&str>| -> bool {
                sid.is_some_and(|id| state.sessions.get(id).is_none_or(|s| !s.status.is_live()))
            };
            let assignee_dead = is_dead(t.assignee.as_deref());
            let creator_dead = is_dead(t.created_by.as_deref());
            if let Some(obj) = v.as_object_mut() {
                if !include_detail {
                    obj.remove("detail");
                    if !t.detail.is_empty() {
                        obj.insert(
                            "detail_preview".to_string(),
                            Value::String(detail_preview(&t.detail, 120)),
                        );
                    }
                }
                if t.depends_on.is_empty() {
                    obj.remove("depends_on");
                }
                if let Some(spawn) = &t.spawn {
                    if !include_detail {
                        if let Some(p) = obj.get_mut("spawn").and_then(Value::as_object_mut) {
                            p.insert("prompt".into(), json!(detail_preview(&spawn.prompt, 120)));
                        }
                    }
                    let now = ertangle_core::now_millis();
                    if let Some(reset) = spawn.resets_at_ms(&state.quotas, now) {
                        obj.insert(
                            "spawn_resets_in".to_string(),
                            json!(ertangle_core::format_remaining(reset.saturating_sub(now))),
                        );
                    }
                }
                obj.insert("waiting_on".to_string(), Value::Array(waiting));
                obj.insert("assignee_dead".to_string(), Value::Bool(assignee_dead));
                obj.insert("creator_dead".to_string(), Value::Bool(creator_dead));
            }
            v
        })
        .collect();
    json!({ "tasks": tasks })
}

#[cfg(test)]
mod task_list_tests {
    use super::*;
    use ertangle_core::{State, Task};

    fn task(id: &str, status: TaskStatus, deps: &[&str]) -> Task {
        Task {
            id: id.into(),
            title: format!("title-{id}"),
            detail: String::new(),
            status,
            assignee: None,
            created_by: None,
            depends_on: deps.iter().map(|d| d.to_string()).collect(),
            project_root: None,
            contract: None,
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 0,
        }
    }

    #[test]
    fn task_list_reports_dependencies_and_unfinished_ones() {
        let mut state = State::default();
        for t in [
            task("task_a", TaskStatus::Done, &[]),
            task("task_b", TaskStatus::Doing, &[]),
            task("task_c", TaskStatus::Blocked, &["task_a", "task_b"]),
        ] {
            state.tasks.insert(t.id.clone(), t);
        }
        let out = task_list_json(&state, None, true, true, false);
        let c = out["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "task_c")
            .unwrap();
        assert_eq!(c["depends_on"], json!(["task_a", "task_b"]));
        let waiting = c["waiting_on"].as_array().unwrap();
        assert_eq!(waiting.len(), 1, "只列還沒完成的");
        assert_eq!(waiting[0]["id"], "task_b");
        assert_eq!(waiting[0]["status"], "doing");
        let a = out["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "task_a")
            .unwrap();
        assert_eq!(a["waiting_on"], json!([]));
    }

    #[test]
    fn task_list_flags_dead_assignee_and_creator() {
        use ertangle_core::SessionStatus;
        let mut state = State::default();
        let make_sess = |id: &str, status: SessionStatus| ertangle_core::Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            scratch: false,
            id: id.into(),
            label: id.into(),
            kind: ertangle_core::AgentKind::ClaudeCode,
            role: ertangle_core::Role::Worker,
            cwd: "/tmp".into(),
            branch: None,
            repo_root: None,
            parent: None,
            model: None,
            effort: None,
            permission: Default::default(),
            budget_usd: None,
            status,
            created_ms: 0,
            ended_ms: None,
            handed_off_to: None,
            transport: String::new(),
            native_id: None,
            status_note: None,
            cost: Default::default(),
            context: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            channels: Default::default(),
        };
        state.sessions.insert(
            "ses_live".into(),
            make_sess("ses_live", SessionStatus::Idle),
        );
        state.sessions.insert(
            "ses_dead".into(),
            make_sess("ses_dead", SessionStatus::Exited),
        );

        let mut t_live = task("t_live", TaskStatus::Doing, &[]);
        t_live.assignee = Some("ses_live".into());
        t_live.created_by = Some("ses_live".into());
        state.tasks.insert(t_live.id.clone(), t_live);

        let mut t_dead = task("t_dead", TaskStatus::Todo, &[]);
        t_dead.assignee = Some("ses_dead".into());
        t_dead.created_by = Some("ses_missing".into());
        state.tasks.insert(t_dead.id.clone(), t_dead);

        let t_none = task("t_none", TaskStatus::Todo, &[]);
        state.tasks.insert(t_none.id.clone(), t_none);

        let out = task_list_json(&state, None, true, true, false);
        let arr = out["tasks"].as_array().unwrap();
        let find = |id: &str| arr.iter().find(|t| t["id"] == id).unwrap();

        assert_eq!(find("t_live")["assignee_dead"], json!(false));
        assert_eq!(find("t_live")["creator_dead"], json!(false));
        assert_eq!(find("t_dead")["assignee_dead"], json!(true));
        assert_eq!(find("t_dead")["creator_dead"], json!(true));
        assert_eq!(find("t_none")["assignee_dead"], json!(false));
        assert_eq!(find("t_none")["creator_dead"], json!(false));
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    #[test]
    fn question_answers_are_merged_into_updated_input() {
        let input = json!({"questions": [{"question": "Which database?"}]});
        let answers =
            serde_json::Map::from_iter([("Which database?".to_string(), json!("Postgres"))]);
        let updated = apply_question_answers(&input, answers);
        assert_eq!(updated["answers"]["Which database?"], json!("Postgres"));
        assert_eq!(updated["questions"], input["questions"]);
    }

    #[test]
    fn approval_response_matches_claude_format() {
        let input = json!({"command": "ls"});
        let allow: Value =
            serde_json::from_str(approval_response(true, &input, None).as_str().unwrap()).unwrap();
        assert_eq!(allow["behavior"], "allow");
        assert_eq!(allow["updatedInput"], input);
        let deny: Value = serde_json::from_str(
            approval_response(false, &input, Some("why"))
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(deny["behavior"], "deny");
        assert_eq!(deny["message"], "why");
    }
}

#[cfg(test)]
mod merge_strategy_tests {
    use super::*;

    #[test]
    fn parse_merge_strategy_cases() {
        assert_eq!(parse_merge_strategy(None), None);
        assert_eq!(
            parse_merge_strategy(Some("merge")),
            Some(MergeStrategy::Merge)
        );
        assert_eq!(
            parse_merge_strategy(Some("squash")),
            Some(MergeStrategy::Squash)
        );
        assert_eq!(
            parse_merge_strategy(Some("SQUASH")),
            Some(MergeStrategy::Squash)
        );
        assert_eq!(
            parse_merge_strategy(Some("rebase")),
            Some(MergeStrategy::Rebase)
        );
        assert_eq!(
            parse_merge_strategy(Some("Rebase")),
            Some(MergeStrategy::Rebase)
        );
        assert_eq!(parse_merge_strategy(Some("invalid")), None);
    }

    #[test]
    fn mcp_tools_list_ertangle_merge_has_strategy_schema() {
        let tools = tool_definitions();
        let merge_tool = tools
            .iter()
            .find(|t| t["name"] == "ertangle_merge")
            .expect("ertangle_merge tool must exist");
        let props = &merge_tool["inputSchema"]["properties"];
        assert_eq!(props["strategy"]["type"], "string");
        assert_eq!(
            props["strategy"]["enum"],
            json!(["merge", "squash", "rebase"])
        );
    }

    #[test]
    fn ertangle_merge_exposes_resolve_and_forwards_requester() {
        let tools = tool_definitions();
        let resolve = tools
            .iter()
            .find(|t| t["name"] == "ertangle_merge")
            .map(|t| t["inputSchema"]["properties"]["resolve"]["type"].clone());
        assert_eq!(resolve, Some(json!("boolean")));

        for (args, want) in [
            (json!({ "session": "w" }), (false, true)),
            (json!({ "session": "w", "resolve": false }), (false, false)),
            (json!({ "session": "w", "resolve": true }), (true, false)),
        ] {
            let mut seen = None;
            call_tool_with("ses_me", "ertangle_merge", &args, |req: &Request| {
                if let Request::WorktreeMerge {
                    resolve,
                    auto_resolve,
                    requester,
                    ..
                } = req
                {
                    seen = Some((*resolve, *auto_resolve, requester.clone()));
                }
                Ok(Frame::Ok { note: None })
            })
            .expect("merge call");
            assert_eq!(seen, Some((want.0, want.1, Some("ses_me".to_string()))));
        }
    }

    #[test]
    fn only_a_worker_from_another_host_reports_on_a_task_it_does_not_have() {
        let mut state = ertangle_core::State::default();
        let mut worker: ertangle_core::Session = serde_json::from_value(json!({
            "id": "ses_1", "kind": "claude", "label": "w", "cwd": "/p", "branch": null,
            "role": "worker", "status": "idle", "model": null,
            "cost": ertangle_core::Cost::default(),
            "parent": null, "created_ms": 1, "transport": ""
        }))
        .unwrap();
        state.sessions.insert("ses_1".into(), worker.clone());
        assert_eq!(
            remote_parent_of_unknown_task(&state, "ses_1", "task_9"),
            None
        );

        worker.remote_parent = Some(ertangle_core::RemoteParent {
            host: "laptop".into(),
            session: "ses_boss".into(),
            label: "boss".into(),
            project: "/p".into(),
        });
        state.sessions.insert("ses_1".into(), worker);
        assert!(relayed_peer_in(&state, "ses_1", "parent"));
        assert!(!relayed_peer_in(&state, "ses_1", "ses_1"));
        assert!(!relayed_peer_in(&state, "ses_1", "ses_far"));
        state.remote_workers.push(ertangle_core::RemoteWorkerInfo {
            session_id: "ses_far".into(),
            host: "gpu".into(),
            label: "far".into(),
            parent: None,
            scratch: true,
        });
        assert!(relayed_peer_in(&state, "ses_1", "ses_far"));
        assert!(relayed_peer_in(&state, "ses_1", "far"));
        assert_eq!(
            remote_parent_of_unknown_task(&state, "ses_1", "task_9").as_deref(),
            Some("boss@laptop")
        );
    }

    #[test]
    fn extract_prefixed_id_and_parent_report_formatting() {
        assert_eq!(
            extract_prefixed_id(
                "已建立 session ses_7edf1ee5688a(quota codex 52% (30d window))",
                "ses_"
            ),
            Some("ses_7edf1ee5688a")
        );
        assert_eq!(
            extract_prefixed_id("已建立任務 task_4d70d961b275 (blocked)", "task_"),
            Some("task_4d70d961b275")
        );
        assert_eq!(extract_prefixed_id("no id here", "ses_"), None);

        assert_eq!(
            format_task_parent_report("task_1", Some(TaskStatus::Done), Some("all tests pass")),
            Some("TASK_DONE task_1 all tests pass".to_string())
        );
        assert_eq!(
            format_task_parent_report("task_1", Some(TaskStatus::Blocked), Some("missing API key")),
            Some("TASK_BLOCKED task_1 missing API key".to_string())
        );
        assert_eq!(
            format_task_parent_report("task_1", Some(TaskStatus::Doing), Some("working")),
            None
        );
        assert_eq!(
            format_task_parent_report("task_1", Some(TaskStatus::Done), Some("   ")),
            None
        );

        let mut state = ertangle_core::State::default();
        state.tasks.insert(
            "task_held".to_string(),
            ertangle_core::Task {
                id: "task_held".to_string(),
                title: "held".to_string(),
                detail: String::new(),
                status: TaskStatus::Review,
                assignee: Some("ses_w".to_string()),
                created_by: Some("ses_c".to_string()),
                updated_ms: 0,
                depends_on: Vec::new(),
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: true,
                spawn: None,
                amendments: Vec::new(),
            },
        );
        state.tasks.insert(
            "task_done".to_string(),
            ertangle_core::Task {
                id: "task_done".to_string(),
                title: "done".to_string(),
                detail: String::new(),
                status: TaskStatus::Done,
                assignee: Some("ses_w".to_string()),
                created_by: Some("ses_c".to_string()),
                updated_ms: 0,
                depends_on: Vec::new(),
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
            },
        );
        assert!(should_defer_parent_report(
            &state,
            "task_held",
            Some(TaskStatus::Done)
        ));
        assert!(!should_defer_parent_report(
            &state,
            "task_held",
            Some(TaskStatus::Blocked)
        ));
        assert!(!should_defer_parent_report(
            &state,
            "task_done",
            Some(TaskStatus::Done)
        ));
        assert!(!should_defer_parent_report(
            &state,
            "task_missing",
            Some(TaskStatus::Done)
        ));
    }

    #[test]
    fn ertangle_task_update_appends_review_suggestion_for_local_and_remote_parents() {
        let root = std::env::temp_dir().join(format!(
            "ertangle-mcp-rs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = root.join("repo");
        let wt = root.join("wt");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let run_git = |dir: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
        };
        run_git(&repo, &["init", "-q"]);
        run_git(&repo, &["config", "user.email", "test@example.com"]);
        run_git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "ertangle/ses_w",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::create_dir_all(wt.join(".ertangle")).unwrap();
        std::fs::write(
            wt.join(".ertangle/config.toml"),
            "[review.suggest]\nmin_lines = 5\npaths = [\"src/**\"]\n",
        )
        .unwrap();
        std::fs::write(wt.join("src/extra.rs"), "let a = 1;\n".repeat(6)).unwrap();

        let mk_worker = |cwd: &std::path::Path, parent: Option<&str>, remote: bool| {
            let mut s: ertangle_core::Session = serde_json::from_value(json!({
                "id": "ses_w",
                "kind": "claude",
                "label": "w",
                "cwd": cwd.to_string_lossy(),
                "repo_root": repo.to_string_lossy(),
                "branch": "ertangle/ses_w",
                "role": "worker",
                "status": "busy",
                "model": null,
                "cost": ertangle_core::Cost::default(),
                "parent": parent,
                "created_ms": 1,
                "transport": ""
            }))
            .unwrap();
            if remote {
                s.remote_parent = Some(ertangle_core::RemoteParent {
                    host: "laptop".into(),
                    session: "ses_boss".into(),
                    label: "boss".into(),
                    project: "/p".into(),
                });
            }
            s
        };

        let drive = |state: &ertangle_core::State,
                     task_id: &str,
                     status: &str|
         -> (Value, Vec<(Target, String)>) {
            let mut sent = Vec::new();
            let res = call_tool_with(
                "ses_w",
                "ertangle_task_update",
                &json!({ "id": task_id, "status": status, "report": "finished" }),
                |req: &Request| match req {
                    Request::StateSummary => Ok(Frame::Snapshot {
                        state: Box::new(state.clone()),
                    }),
                    Request::TaskUpdate { .. } => Ok(Frame::Ok { note: None }),
                    Request::BusSend { to, body, .. } => {
                        sent.push((to.clone(), body.clone()));
                        Ok(Frame::Ok { note: None })
                    }
                    other => bail!("unexpected request: {other:?}"),
                },
            )
            .expect("ertangle_task_update");
            (res, sent)
        };

        // 1. Local parent path: hint appended and exactly one BusSend.
        let mut st_local = ertangle_core::State::default();
        st_local
            .sessions
            .insert("ses_w".into(), mk_worker(&wt, Some("ses_c"), false));
        st_local.tasks.insert(
            "task_local".into(),
            ertangle_core::Task {
                id: "task_local".into(),
                title: "t".into(),
                detail: String::new(),
                status: TaskStatus::Done,
                assignee: Some("ses_w".into()),
                created_by: Some("ses_c".into()),
                updated_ms: 0,
                depends_on: Vec::new(),
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                spawn: None,
                amendments: Vec::new(),
            },
        );
        let (_, sent_local) = drive(&st_local, "task_local", "done");
        assert_eq!(sent_local.len(), 1);
        assert_eq!(sent_local[0].0, Target::Direct("ses_c".into()));
        assert_eq!(
            sent_local[0].1,
            "TASK_DONE task_local finished\nREVIEW_SUGGESTED task_local: 6 lines changed; touches src/**. Ask the user before merging."
        );

        // 2. Remote parent path (task unknown locally): hint appended and exactly one BusSend.
        let mut st_remote = ertangle_core::State::default();
        st_remote
            .sessions
            .insert("ses_w".into(), mk_worker(&wt, None, true));
        let (res_remote, sent_remote) = drive(&st_remote, "task_remote", "done");
        assert_eq!(res_remote["reported_to"], json!("boss@laptop"));
        assert_eq!(sent_remote.len(), 1);
        assert_eq!(sent_remote[0].0, Target::Direct("boss@laptop".into()));
        assert_eq!(
            sent_remote[0].1,
            "TASK_DONE task_remote finished\nREVIEW_SUGGESTED task_remote: 6 lines changed; touches src/**. Ask the user before merging."
        );

        // 3. Diff check fails (non-existent cwd): plain report sent, no hint.
        let mut st_err = st_local.clone();
        st_err.sessions.insert(
            "ses_w".into(),
            mk_worker(&root.join("missing-wt"), Some("ses_c"), false),
        );
        std::fs::create_dir_all(repo.join(".ertangle")).unwrap();
        std::fs::write(
            repo.join(".ertangle/config.toml"),
            "[review.suggest]\nmin_lines = 5\n",
        )
        .unwrap();
        let (_, sent_err) = drive(&st_err, "task_local", "done");
        assert_eq!(sent_err.len(), 1);
        assert_eq!(sent_err[0].1, "TASK_DONE task_local finished");

        // 4. Held for review: no BusSend sent.
        let mut st_held = st_local.clone();
        if let Some(t) = st_held.tasks.get_mut("task_local") {
            t.status = TaskStatus::Review;
            t.pending_done_after_review = true;
        }
        let (res_held, sent_held) = drive(&st_held, "task_local", "done");
        assert_eq!(res_held["held_for_review"], json!(true));
        assert!(sent_held.is_empty());

        // 5. Already approved: same worktree diff, but no REVIEW_SUGGESTED hint.
        let mut st_approved = st_local.clone();
        if let Some(t) = st_approved.tasks.get_mut("task_local") {
            t.review_verdict = Some(ReviewVerdict::Approve);
        }
        let (_, sent_approved) = drive(&st_approved, "task_local", "done");
        assert_eq!(sent_approved.len(), 1);
        assert_eq!(sent_approved[0].1, "TASK_DONE task_local finished");

        // 6. Non-Done status ("blocked"): same worktree diff, but no REVIEW_SUGGESTED hint.
        let (_, sent_blocked) = drive(&st_local, "task_local", "blocked");
        assert_eq!(sent_blocked.len(), 1);
        assert_eq!(sent_blocked[0].1, "TASK_BLOCKED task_local finished");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_tools_list_includes_t98_and_t99_schemas() {
        let tools = tool_definitions();
        let diff_tool = tools
            .iter()
            .find(|t| t["name"] == "ertangle_diff")
            .expect("ertangle_diff must exist");
        let diff_props = &diff_tool["inputSchema"]["properties"];
        assert_eq!(diff_props["stat_only"]["type"], "boolean");
        assert_eq!(diff_props["paths"]["type"], "array");
        assert_eq!(diff_props["max_lines"]["type"], "integer");

        let update_tool = tools
            .iter()
            .find(|t| t["name"] == "ertangle_task_update")
            .expect("ertangle_task_update must exist");
        assert_eq!(
            update_tool["inputSchema"]["properties"]["report"]["type"],
            "string"
        );

        let spawn_tool = tools
            .iter()
            .find(|t| t["name"] == "ertangle_spawn")
            .expect("ertangle_spawn must exist");
        let spawn_props = &spawn_tool["inputSchema"]["properties"];
        assert_eq!(spawn_props["task_id"]["type"], "string");
        assert_eq!(spawn_props["task_title"]["type"], "string");
    }

    #[test]
    fn test_prepend_assigned_task_id() {
        assert_eq!(
            prepend_assigned_task_id("fix the bug", Some("task_123")),
            "[Assigned task_id: task_123]\n\nfix the bug"
        );
        assert_eq!(
            prepend_assigned_task_id(
                "[Assigned task_id: task_123]\n\nfix the bug",
                Some("task_123")
            ),
            "[Assigned task_id: task_123]\n\nfix the bug"
        );
        assert_eq!(
            prepend_assigned_task_id("fix the bug (task_123)", Some("task_123")),
            "fix the bug (task_123)"
        );
        assert_eq!(prepend_assigned_task_id("fix the bug", None), "fix the bug");
        assert_eq!(
            prepend_assigned_task_id("fix the bug", Some("   ")),
            "fix the bug"
        );
    }

    #[test]
    fn mcp_tools_list_includes_t115_schemas() {
        let tools = tool_definitions();
        let list_tool = tools
            .iter()
            .find(|t| t["name"] == "ertangle_task_list")
            .expect("ertangle_task_list must exist");
        let list_props = &list_tool["inputSchema"]["properties"];
        assert_eq!(list_props["include_done"]["type"], "boolean");
        assert_eq!(list_props["all_projects"]["type"], "boolean");

        let delete_tool = tools
            .iter()
            .find(|t| t["name"] == "ertangle_task_delete")
            .expect("ertangle_task_delete must exist");
        assert_eq!(
            delete_tool["inputSchema"]["properties"]["id"]["type"],
            "string"
        );
        assert_eq!(delete_tool["inputSchema"]["required"], json!(["id"]));
    }

    #[test]
    fn ertangle_task_list_filters_by_project_and_done_status() {
        use ertangle_core::{AgentKind, PermissionPolicy, Role, Session, SessionStatus, State};

        let mut state = State::default();
        let make_session = |id: &str, cwd: &str| Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            scratch: false,
            id: id.into(),
            label: id.into(),
            kind: AgentKind::ClaudeCode,
            role: Role::Coordinator,
            status: SessionStatus::Idle,
            status_note: None,
            cwd: cwd.into(),
            branch: None,
            repo_root: Some(cwd.into()),
            parent: None,
            model: None,
            effort: None,
            permission: PermissionPolicy::Auto,
            cost: Default::default(),
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            budget_usd: None,
            created_ms: 0,
            ended_ms: None,
            transport: "acp".into(),
            context: None,
            native_id: None,
            handed_off_to: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            channels: Default::default(),
        };
        state
            .sessions
            .insert("ses_a".into(), make_session("ses_a", "/repo/a"));
        state
            .sessions
            .insert("ses_b".into(), make_session("ses_b", "/repo/b"));

        let mk_task = |id: &str,
                       status: TaskStatus,
                       project_root: Option<&str>,
                       assignee: Option<&str>,
                       created_by: Option<&str>| ertangle_core::Task {
            id: id.into(),
            title: id.into(),
            detail: String::new(),
            status,
            assignee: assignee.map(String::from),
            created_by: created_by.map(String::from),
            depends_on: Vec::new(),
            project_root: project_root.map(String::from),
            contract: None,
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 0,
        };

        for t in [
            mk_task("t_a_todo", TaskStatus::Todo, Some("/repo/a"), None, None),
            mk_task("t_a_done", TaskStatus::Done, Some("/repo/a"), None, None),
            mk_task("t_b_todo", TaskStatus::Todo, Some("/repo/b"), None, None),
            mk_task("t_legacy_a", TaskStatus::Doing, None, Some("ses_a"), None),
            mk_task(
                "t_legacy_orphan",
                TaskStatus::Todo,
                None,
                Some("ses_deleted"),
                None,
            ),
        ] {
            state.tasks.insert(t.id.clone(), t);
        }

        let ids = |v: Value| -> Vec<String> {
            v["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap().to_string())
                .collect()
        };

        // Default: current project (/repo/a), non-done only, excludes orphan legacy tasks
        let default_res = call_tool_with("ses_a", "ertangle_task_list", &json!({}), |_| {
            Ok(Frame::Snapshot {
                state: Box::new(state.clone()),
            })
        })
        .unwrap();
        assert_eq!(ids(default_res), vec!["t_a_todo", "t_legacy_a"]);

        // include_done: true
        let with_done = call_tool_with(
            "ses_a",
            "ertangle_task_list",
            &json!({ "include_done": true }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(state.clone()),
                })
            },
        )
        .unwrap();
        assert_eq!(ids(with_done), vec!["t_a_done", "t_a_todo", "t_legacy_a"]);

        // all_projects: true, include_done: true
        let all_res = call_tool_with(
            "ses_a",
            "ertangle_task_list",
            &json!({ "include_done": true, "all_projects": true }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(state.clone()),
                })
            },
        )
        .unwrap();
        assert_eq!(
            ids(all_res),
            vec![
                "t_a_done",
                "t_a_todo",
                "t_b_todo",
                "t_legacy_a",
                "t_legacy_orphan"
            ]
        );
    }

    #[test]
    fn ertangle_spawn_rolls_back_created_task_on_failure_but_keeps_existing_task_id() {
        // 1. Spawn fails with Err -> newly created task via task_title is deleted
        let mut recorded_err: Vec<String> = Vec::new();
        let err = call_tool_with(
            "ses_coord",
            "ertangle_spawn",
            &json!({ "prompt": "do work", "task_title": "new task" }),
            |req| match req {
                Request::TaskCreate { .. } => {
                    recorded_err.push("TaskCreate".into());
                    Ok(Frame::Ok {
                        note: Some("已建立任務 task_created_1".into()),
                    })
                }
                Request::Spawn(_) => {
                    recorded_err.push("Spawn".into());
                    anyhow::bail!("quota exhausted");
                }
                Request::TaskDelete { id } => {
                    recorded_err.push(format!("TaskDelete:{id}"));
                    Ok(Frame::Ok {
                        note: Some(format!("已刪除任務 {id}")),
                    })
                }
                other => anyhow::bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("quota exhausted"));
        assert_eq!(
            recorded_err,
            vec!["TaskCreate", "Spawn", "TaskDelete:task_created_1"]
        );

        // 2. Spawn returns non-Ok Frame -> newly created task via task_title is deleted
        let mut recorded_non_ok: Vec<String> = Vec::new();
        let err2 = call_tool_with(
            "ses_coord",
            "ertangle_spawn",
            &json!({ "prompt": "do work", "task_title": "new task" }),
            |req| match req {
                Request::TaskCreate { .. } => {
                    recorded_non_ok.push("TaskCreate".into());
                    Ok(Frame::Ok {
                        note: Some("已建立任務 task_created_2".into()),
                    })
                }
                Request::Spawn(_) => {
                    recorded_non_ok.push("Spawn".into());
                    Ok(Frame::Ready {
                        pid: 1,
                        version: "1".into(),
                        epoch: String::new(),
                        cold_hint_min_tokens: ertangle_core::CACHE_COLD_MIN_TOKENS,
                        cold_hint_by_project: Default::default(),
                    })
                }
                Request::TaskDelete { id } => {
                    recorded_non_ok.push(format!("TaskDelete:{id}"));
                    Ok(Frame::Ok {
                        note: Some(format!("已刪除任務 {id}")),
                    })
                }
                other => anyhow::bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap_err();
        assert!(err2.to_string().contains("unexpected response from spawn"));
        assert_eq!(
            recorded_non_ok,
            vec!["TaskCreate", "Spawn", "TaskDelete:task_created_2"]
        );

        // 3. Spawn fails when existing task_id was passed -> TaskDelete is NOT called
        let mut recorded_existing: Vec<String> = Vec::new();
        let err3 = call_tool_with(
            "ses_coord",
            "ertangle_spawn",
            &json!({ "prompt": "do work", "task_id": "task_existing_99" }),
            |req| match req {
                Request::Spawn(_) => {
                    recorded_existing.push("Spawn".into());
                    anyhow::bail!("worktree error");
                }
                Request::TaskDelete { id } => {
                    recorded_existing.push(format!("TaskDelete:{id}"));
                    Ok(Frame::Ok { note: None })
                }
                other => anyhow::bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap_err();
        assert!(err3.to_string().contains("worktree error"));
        assert_eq!(recorded_existing, vec!["Spawn"]);
    }

    #[test]
    fn ertangle_review_submit_validates_and_blocks_self_approval() {
        let call = |args: Value| {
            call_tool_with("ses_me", "ertangle_review_submit", &args, |req| match req {
                Request::StateSummary => Ok(Frame::Snapshot {
                    state: Default::default(),
                }),
                Request::ReviewSubmit { .. } => Ok(Frame::Ok { note: None }),
                other => anyhow::bail!("unexpected request: {other:?}"),
            })
        };
        assert!(call(json!({ "verdict": "approve", "summary": "s" })).is_err());
        assert!(call(json!({ "verdict": "x", "summary": "s", "task_id": "task_a" })).is_err());
        assert!(
            call(json!({ "verdict": "approve", "summary": "s", "session": "ses_me" })).is_err()
        );
        assert!(call(json!({ "verdict": "approve", "summary": "s", "session": "ses_o" })).is_ok());
        assert!(tool_definitions()
            .iter()
            .any(|t| t["name"] == "ertangle_review_submit"));
    }

    #[test]
    fn ertangle_task_delete_tool_sends_task_delete_request() {
        let mut deleted_id = None;
        let res = call_tool_with(
            "ses_coord",
            "ertangle_task_delete",
            &json!({ "id": "task_abc" }),
            |req| match req {
                Request::TaskDelete { id } => {
                    deleted_id = Some(id.clone());
                    Ok(Frame::Ok {
                        note: Some(format!("已刪除任務 {id}")),
                    })
                }
                other => anyhow::bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(deleted_id.as_deref(), Some("task_abc"));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["id"], json!("task_abc"));
    }

    #[test]
    fn ertangle_whoami_includes_auth_array_and_peers_surface_auth_state() {
        let mut st = ertangle_core::State::new();
        st.sessions.insert(
            "ses_1".into(),
            ertangle_core::Session {
                title: None,
                remote_parent: None,
                last_turn_ms: None,
                quota_wait: None,
                quota_streak: None,
                prompt_suggestion: None,
                branch_merged: false,
                scratch: false,
                id: "ses_1".into(),
                label: "coord".into(),
                kind: AgentKind::ClaudeCode,
                role: ertangle_core::Role::Coordinator,
                transport: "structured".into(),
                cwd: "/tmp".into(),
                repo_root: None,
                branch: None,
                parent: None,
                status: ertangle_core::SessionStatus::Idle,
                status_note: None,
                native_id: None,
                cost: Default::default(),
                context: None,
                model: None,
                effort: None,
                slash_commands: vec![],
                command_info: Vec::new(),
                active_tools: vec![],
                tool_calls: 0,
                bg_procs: vec![],
                permission: Default::default(),
                budget_usd: None,
                over_budget: false,
                limit_hit: None,
                token_limit: None,
                token_limit_manual: false,
                handed_off_to: None,
                created_ms: 0,
                ended_ms: None,
                channels: Default::default(),
            },
        );
        st.auth_statuses.insert(
            "claude".into(),
            ertangle_core::AuthStatus {
                agent: "claude".into(),
                state: ertangle_core::AuthState::Expired,
                detail: Some("token expired".into()),
                checked_ms: 42,
            },
        );

        let whoami = call_tool_with("ses_1", "ertangle_whoami", &json!({}), |_| {
            Ok(Frame::Snapshot {
                state: Box::new(st.clone()),
            })
        })
        .unwrap();
        let auth_arr = whoami["auth"].as_array().expect("auth array present");
        assert_eq!(auth_arr.len(), 1);
        assert_eq!(auth_arr[0]["agent"], "claude");
        assert_eq!(auth_arr[0]["state"], "expired");
        assert_eq!(auth_arr[0]["detail"], "token expired");
        assert_eq!(auth_arr[0]["checked_ms"], 42);

        let peers = call_tool_with("ses_1", "ertangle_peers", &json!({}), |_| {
            Ok(Frame::Snapshot {
                state: Box::new(st.clone()),
            })
        })
        .unwrap();
        assert_eq!(peers["peers"][0]["auth_state"], "expired");
        assert_eq!(peers["peers"][0]["unavailable_reason"], "auth expired");
    }

    #[test]
    fn ertangle_task_create_and_status_checkpoint_roundtrip_and_schema() {
        let tools = tool_definitions();
        let create_schema = tools
            .iter()
            .find(|t| t["name"] == "ertangle_task_create")
            .expect("ertangle_task_create schema");
        assert!(
            create_schema["inputSchema"]["properties"]
                .get("contract")
                .is_some(),
            "ertangle_task_create schema must expose contract"
        );
        let status_schema = tools
            .iter()
            .find(|t| t["name"] == "ertangle_status")
            .expect("ertangle_status schema");
        for field in [
            "verified_facts",
            "ruled_out",
            "next_step",
            "replace_checkpoint",
        ] {
            assert!(
                status_schema["inputSchema"]["properties"]
                    .get(field)
                    .is_some(),
                "ertangle_status schema must expose {field}"
            );
        }

        let mut captured_contract = None;
        let create_res = call_tool_with(
            "ses_coord",
            "ertangle_task_create",
            &json!({
                "title": "Contracted task",
                "contract": {
                    "allowed_paths": ["crates/ertangle-core/**"],
                    "forbidden_paths": ["**/secret*"],
                    "verify_cmd": "check",
                    "max_diff_lines": 120,
                    "require_clean_tree": true
                }
            }),
            |req| match req {
                Request::TaskCreate { contract, .. } => {
                    captured_contract = contract.clone();
                    Ok(Frame::Ok {
                        note: Some("已建立任務 task_c1".into()),
                    })
                }
                other => anyhow::bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(create_res["id"], json!("task_c1"));
        let c = captured_contract.expect("contract forwarded");
        assert_eq!(c.allowed_paths, vec!["crates/ertangle-core/**"]);
        assert_eq!(c.verify_cmd.as_deref(), Some("check"));
        assert_eq!(c.max_diff_lines, Some(120));
        assert!(c.require_clean_tree);

        let mut sent_note = None;
        let mut sent_checkpoint = None;
        let status_res = call_tool_with(
            "ses_worker",
            "ertangle_status",
            &json!({
                "text": "running tests",
                "verified_facts": ["core compiles"],
                "ruled_out": ["not a serde issue"],
                "next_step": "finish daemon tests",
                "replace_checkpoint": true
            }),
            |req| match req {
                Request::SessionNote { note, .. } => {
                    sent_note = Some(note.clone());
                    Ok(Frame::Ok { note: None })
                }
                Request::CheckpointUpdate {
                    verified_facts,
                    ruled_out,
                    next_step,
                    replace,
                    ..
                } => {
                    sent_checkpoint = Some((
                        verified_facts.clone(),
                        ruled_out.clone(),
                        next_step.clone(),
                        *replace,
                    ));
                    Ok(Frame::Ok { note: None })
                }
                other => anyhow::bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(status_res["ok"], json!(true));
        assert_eq!(sent_note.as_deref(), Some("running tests"));
        assert_eq!(
            sent_checkpoint,
            Some((
                Some(vec!["core compiles".into()]),
                Some(vec!["not a serde issue".into()]),
                Some("finish daemon tests".into()),
                true,
            ))
        );
    }

    #[test]
    fn ertangle_subscribe_unsubscribe_and_scoped_send_inbox_wait() {
        let tools = tool_definitions();
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"ertangle_subscribe"));
        assert!(names.contains(&"ertangle_unsubscribe"));

        let send_schema = tools.iter().find(|t| t["name"] == "ertangle_send").unwrap();
        assert!(send_schema["inputSchema"]["properties"]
            .get("project")
            .is_some());
        let spawn_schema = tools
            .iter()
            .find(|t| t["name"] == "ertangle_spawn")
            .unwrap();
        assert!(spawn_schema["inputSchema"]["properties"]
            .get("channels")
            .is_some());

        // Scoped send: proj-b:coordinator
        let mut captured_send = None;
        let sent = call_tool_with(
            "ses_a",
            "ertangle_send",
            &json!({ "to": "proj-b:coordinator", "body": "hi" }),
            |req| {
                captured_send = Some(req.clone());
                Ok(Frame::Ok {
                    note: Some("已送出訊息 msg_1(已喚醒收件者)".into()),
                })
            },
        )
        .unwrap();
        // The id is what `reply_to` takes; the note keeps the whole reply.
        assert_eq!(sent["id"], "msg_1");
        assert_eq!(sent["note"], "已送出訊息 msg_1(已喚醒收件者)");
        assert!(matches!(
            captured_send,
            Some(Request::BusSend {
                to: Target::Direct(ref t),
                project: Some(ref p),
                ..
            }) if t == "coordinator" && p == "proj-b"
        ));

        // An answer carries the real id in `reply_to`, so the wait must use it, whatever the
        // reply says after it.
        for note in [
            "Message msg_7 sent (recipient woken)",
            "已送出訊息 msg_7(已喚醒收件者)",
        ] {
            let mut waited_for = None;
            let asked = call_tool_with(
                "ses_a",
                "ertangle_ask",
                &json!({ "peer": "ses_b", "question": "?" }),
                |req| match req {
                    Request::BusWait { reply_to, .. } => {
                        waited_for = reply_to.clone();
                        Ok(Frame::Messages {
                            messages: Vec::new(),
                            timed_out: true,
                        })
                    }
                    _ => Ok(Frame::Ok {
                        note: Some(note.into()),
                    }),
                },
            )
            .unwrap();
            assert_eq!(waited_for.as_deref(), Some("msg_7"));
            assert_eq!(asked["question_id"], "msg_7");
        }

        // Scoped send: *:*
        call_tool_with(
            "ses_a",
            "ertangle_send",
            &json!({ "to": "*:*", "body": "global" }),
            |req| {
                captured_send = Some(req.clone());
                Ok(Frame::Ok {
                    note: Some("已送出訊息 msg_2".into()),
                })
            },
        )
        .unwrap();
        assert!(matches!(
            captured_send,
            Some(Request::BusSend {
                to: Target::Broadcast,
                project: Some(ref p),
                ..
            }) if p == "*"
        ));

        // Subscribe & unsubscribe
        let mut captured_sub = None;
        call_tool_with(
            "ses_a",
            "ertangle_subscribe",
            &json!({ "channels": ["#build", "alerts"] }),
            |req| {
                captured_sub = Some(req.clone());
                Ok(Frame::Ok {
                    note: Some("ok".into()),
                })
            },
        )
        .unwrap();
        assert!(matches!(
            captured_sub,
            Some(Request::BusSubscribe {
                ref add,
                ref remove,
                ..
            }) if add == &vec!["#build".to_string(), "alerts".to_string()] && remove.is_empty()
        ));

        call_tool_with(
            "ses_a",
            "ertangle_unsubscribe",
            &json!({ "channels": ["alerts"] }),
            |req| {
                captured_sub = Some(req.clone());
                Ok(Frame::Ok {
                    note: Some("ok".into()),
                })
            },
        )
        .unwrap();
        assert!(matches!(
            captured_sub,
            Some(Request::BusSubscribe {
                ref add,
                ref remove,
                ..
            }) if add.is_empty() && remove == &vec!["alerts".to_string()]
        ));

        // Inbox & wait with channel filter
        let mut captured_inbox = None;
        call_tool_with(
            "ses_a",
            "ertangle_inbox",
            &json!({ "channel": "build" }),
            |req| {
                captured_inbox = Some(req.clone());
                Ok(Frame::Messages {
                    messages: vec![],
                    timed_out: false,
                })
            },
        )
        .unwrap();
        assert!(matches!(
            captured_inbox,
            Some(Request::BusInbox {
                channel: Some(ref ch),
                ..
            }) if ch == "build"
        ));

        let mut captured_wait = None;
        let wait_res = call_tool_with(
            "ses_a",
            "ertangle_wait",
            &json!({ "channel": "alerts", "timeout_ms": 500 }),
            |req| {
                captured_wait = Some(req.clone());
                Ok(Frame::Messages {
                    messages: vec![],
                    timed_out: true,
                })
            },
        )
        .unwrap();
        assert_eq!(wait_res["timed_out"], true);
        assert!(
            wait_res["hint"]
                .as_str()
                .is_some_and(|h| h.contains("Idle") && h.contains("0 token cost")),
            "expected idle-wait hint on timeout: {wait_res}"
        );
        assert!(matches!(
            captured_wait,
            Some(Request::BusWait {
                channel: Some(ref ch),
                ..
            }) if ch == "alerts"
        ));
    }

    #[test]
    fn ertangle_peers_defaults_to_same_project_live_and_reports_active_projects() {
        let mut st = ertangle_core::State::new();
        let mk = |id: &str, label: &str, root: &str, status: ertangle_core::SessionStatus| {
            ertangle_core::Session {
                title: None,
                remote_parent: None,
                last_turn_ms: None,
                quota_wait: None,
                quota_streak: None,
                prompt_suggestion: None,
                branch_merged: false,
                scratch: false,
                id: id.into(),
                label: label.into(),
                kind: AgentKind::ClaudeCode,
                role: ertangle_core::Role::Worker,
                transport: "structured".into(),
                cwd: root.into(),
                repo_root: Some(root.into()),
                branch: None,
                parent: None,
                status,
                model: None,
                cost: Default::default(),
                created_ms: 0,
                status_note: None,
                context: None,
                native_id: None,
                permission: ertangle_core::PermissionPolicy::Auto,
                budget_usd: None,
                over_budget: false,
                limit_hit: None,
                token_limit: None,
                token_limit_manual: false,
                handed_off_to: None,
                effort: None,
                slash_commands: Vec::new(),
                command_info: Vec::new(),
                active_tools: Vec::new(),
                bg_procs: Vec::new(),
                tool_calls: 0,
                ended_ms: None,
                channels: Default::default(),
            }
        };
        st.sessions.insert(
            "ses_a1".into(),
            mk(
                "ses_a1",
                "a1",
                "/tmp/proj-a",
                ertangle_core::SessionStatus::Idle,
            ),
        );
        st.sessions.insert(
            "ses_a2".into(),
            mk(
                "ses_a2",
                "a2",
                "/tmp/proj-a",
                ertangle_core::SessionStatus::Exited,
            ),
        );
        st.sessions.insert(
            "ses_b1".into(),
            mk(
                "ses_b1",
                "b1",
                "/tmp/proj-b",
                ertangle_core::SessionStatus::Idle,
            ),
        );

        let default_res = call_tool_with("ses_a1", "ertangle_peers", &json!({}), |_| {
            Ok(Frame::Snapshot {
                state: Box::new(st.clone()),
            })
        })
        .unwrap();
        let peer_ids: Vec<&str> = default_res["peers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert_eq!(peer_ids, vec!["ses_a1"]);
        assert_eq!(default_res["active_projects"].as_array().unwrap().len(), 2);

        let proj_b_res = call_tool_with(
            "ses_a1",
            "ertangle_peers",
            &json!({ "project": "proj-b" }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(st.clone()),
                })
            },
        )
        .unwrap();
        let proj_b_ids: Vec<&str> = proj_b_res["peers"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_str())
            .collect();
        assert_eq!(proj_b_ids, vec!["ses_b1"]);

        let all_res = call_tool_with(
            "ses_a1",
            "ertangle_peers",
            &json!({ "all_projects": true, "include_ended": true }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(st.clone()),
                })
            },
        )
        .unwrap();
        assert_eq!(all_res["peers"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn tool_definitions_for_filters_by_role_and_kind() {
        let names = |role: Option<Role>, kind: Option<AgentKind>| -> Vec<String> {
            tool_definitions_for(role, kind)
                .into_iter()
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect()
        };

        let full = names(None, None);
        assert_eq!(full.len(), tool_definitions().len());

        let coord_claude = names(Some(Role::Coordinator), Some(AgentKind::ClaudeCode));
        assert!(coord_claude.iter().any(|n| n == "ertangle_spawn"));
        assert!(coord_claude.iter().any(|n| n == "ertangle_approve"));
        assert!(!coord_claude.iter().any(|n| n == "ertangle_review_submit"));

        let coord_agy = names(Some(Role::Coordinator), Some(AgentKind::Antigravity));
        assert!(coord_agy.iter().any(|n| n == "ertangle_spawn"));
        assert!(!coord_agy.iter().any(|n| n == "ertangle_approve"));
        assert!(!coord_agy.iter().any(|n| n == "ertangle_review_submit"));

        let worker_oc = names(Some(Role::Worker), Some(AgentKind::OpenCode));
        for forbidden in [
            "ertangle_spawn",
            "ertangle_merge",
            "ertangle_kill",
            "ertangle_diff",
            "ertangle_task_delete",
            "ertangle_review_submit",
            "ertangle_approve",
        ] {
            assert!(
                !worker_oc.iter().any(|n| n == forbidden),
                "worker should not see {forbidden}"
            );
        }
        assert!(worker_oc.iter().any(|n| n == "ertangle_task_update"));
        assert!(worker_oc.iter().any(|n| n == "ertangle_send"));

        let rev_codex = names(Some(Role::Reviewer), Some(AgentKind::Codex));
        assert_eq!(rev_codex.len(), 9);
        assert!(rev_codex.iter().any(|n| n == "ertangle_review_submit"));
        assert!(rev_codex.iter().any(|n| n == "ertangle_diff"));
        assert!(!rev_codex.iter().any(|n| n == "ertangle_approve"));
        assert!(!rev_codex.iter().any(|n| n == "ertangle_spawn"));

        let rev_claude = names(Some(Role::Reviewer), Some(AgentKind::ClaudeCode));
        assert_eq!(rev_claude.len(), 10);
        assert!(rev_claude.iter().any(|n| n == "ertangle_approve"));
    }

    #[test]
    fn whoami_payload_is_compact_and_omits_bloated_fields() {
        let mut st = ertangle_core::State::new();
        let mut s = ertangle_core::Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            branch_merged: false,
            scratch: false,
            id: "ses_1".into(),
            label: "coord".into(),
            kind: AgentKind::ClaudeCode,
            role: Role::Coordinator,
            transport: "structured".into(),
            cwd: "/tmp/proj".into(),
            repo_root: Some("/tmp/proj".into()),
            branch: Some("main".into()),
            parent: None,
            status: ertangle_core::SessionStatus::Idle,
            status_note: None,
            native_id: Some("native-123".into()),
            cost: Default::default(),
            context: None,
            model: Some("sonnet".into()),
            effort: None,
            slash_commands: (0..60).map(|i| format!("/cmd_{i}")).collect(),
            command_info: Vec::new(),
            active_tools: vec![],
            tool_calls: 42,
            bg_procs: vec![],
            permission: Default::default(),
            budget_usd: Some(5.0),
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: Some("ses_2".into()),
            created_ms: 100,
            ended_ms: None,
            channels: Default::default(),
        };
        s.slash_commands.push("/extra".into());
        st.sessions.insert("ses_1".into(), s);
        st.auth_statuses.insert(
            "claude".into(),
            ertangle_core::AuthStatus {
                agent: "claude".into(),
                state: ertangle_core::AuthState::Ready,
                detail: Some("authenticated".into()),
                checked_ms: 999,
            },
        );

        let whoami = call_tool_with("ses_1", "ertangle_whoami", &json!({}), |_| {
            Ok(Frame::Snapshot {
                state: Box::new(st.clone()),
            })
        })
        .unwrap();
        for dropped in [
            "slash_commands",
            "command_info",
            "active_tools",
            "bg_procs",
            "native_id",
            "transport",
            "created_ms",
            "ended_ms",
            "tool_calls",
            "repo_root",
            "handed_off_to",
        ] {
            assert!(whoami.get(dropped).is_none(), "should omit {dropped}");
        }
        assert_eq!(whoami["id"], "ses_1");
        assert_eq!(whoami["auth"][0]["state"], "ready");
        assert!(whoami["auth"][0].get("detail").is_none());
        assert!(whoami["auth"][0].get("checked_ms").is_none());
        let bytes = serde_json::to_string(&whoami).unwrap().len();
        assert!(bytes < 1024, "whoami payload too large: {bytes} bytes");
    }

    #[test]
    fn ertangle_task_list_defaults_to_detail_preview_and_respects_include_detail() {
        let mut st = ertangle_core::State::default();
        let long_detail = format!("Line 1\nLine 2 {}", "中文測試".repeat(30));
        st.tasks.insert(
            "t_long".into(),
            ertangle_core::Task {
                id: "t_long".into(),
                title: "Long detail task".into(),
                detail: long_detail.clone(),
                status: TaskStatus::Todo,
                assignee: None,
                created_by: None,
                depends_on: Vec::new(),
                project_root: None,
                contract: None,
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 0,
            },
        );

        let compact = call_tool_with("human", "ertangle_task_list", &json!({}), |_| {
            Ok(Frame::Snapshot {
                state: Box::new(st.clone()),
            })
        })
        .unwrap();
        let t0 = &compact["tasks"][0];
        assert!(t0.get("detail").is_none(), "detail should be omitted");
        assert!(
            t0.get("depends_on").is_none(),
            "empty depends_on should be omitted"
        );
        let preview = t0["detail_preview"].as_str().expect("detail_preview");
        assert!(!preview.contains('\n'), "preview must be single line");
        assert!(
            preview.len() <= 120,
            "preview must be <= 120 bytes, got {}",
            preview.len()
        );
        assert!(preview.ends_with('…'));

        let full = call_tool_with(
            "human",
            "ertangle_task_list",
            &json!({ "include_detail": true }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(st.clone()),
                })
            },
        )
        .unwrap();
        let tf = &full["tasks"][0];
        assert_eq!(tf["detail"], long_detail);
        assert!(tf.get("detail_preview").is_none());
    }

    #[test]
    fn ertangle_peers_caps_ended_sessions_and_omits_empty_fields() {
        let mut st = ertangle_core::State::new();
        let mk = |id: &str, status: ertangle_core::SessionStatus, ended_ms: Option<u64>| {
            ertangle_core::Session {
                title: None,
                remote_parent: None,
                last_turn_ms: None,
                quota_wait: None,
                quota_streak: None,
                prompt_suggestion: None,
                branch_merged: false,
                scratch: false,
                id: id.into(),
                label: id.into(),
                kind: AgentKind::ClaudeCode,
                role: Role::Worker,
                transport: "structured".into(),
                cwd: "/tmp/proj".into(),
                repo_root: Some("/tmp/proj".into()),
                branch: None,
                parent: None,
                status,
                model: None,
                cost: Default::default(),
                created_ms: ended_ms.unwrap_or(0),
                status_note: None,
                context: None,
                native_id: None,
                permission: ertangle_core::PermissionPolicy::Auto,
                budget_usd: None,
                over_budget: false,
                limit_hit: None,
                token_limit: None,
                token_limit_manual: false,
                handed_off_to: None,
                effort: None,
                slash_commands: Vec::new(),
                command_info: Vec::new(),
                active_tools: Vec::new(),
                bg_procs: Vec::new(),
                tool_calls: 0,
                ended_ms,
                channels: Default::default(),
            }
        };
        st.sessions.insert(
            "ses_live1".into(),
            mk("ses_live1", ertangle_core::SessionStatus::Idle, None),
        );
        for i in 1..=25u64 {
            let id = format!("ses_end_{i:02}");
            st.sessions.insert(
                id.clone(),
                mk(
                    &id,
                    ertangle_core::SessionStatus::Exited,
                    Some(1000 + i * 10),
                ),
            );
        }

        let res = call_tool_with(
            "ses_live1",
            "ertangle_peers",
            &json!({ "include_ended": true }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(st.clone()),
                })
            },
        )
        .unwrap();
        let peers = res["peers"].as_array().unwrap();
        assert_eq!(peers.len(), 20);
        assert_eq!(res["truncated"], true);
        assert_eq!(peers[0]["id"], "ses_live1");
        assert_eq!(peers[1]["id"], "ses_end_25");
        assert_eq!(peers[19]["id"], "ses_end_07");
        for omitted in [
            "branch",
            "parent",
            "status_note",
            "channels",
            "unavailable_reason",
        ] {
            assert!(peers[0].get(omitted).is_none(), "should omit {omitted}");
        }

        let custom = call_tool_with(
            "ses_live1",
            "ertangle_peers",
            &json!({ "include_ended": true, "limit": 3 }),
            |_| {
                Ok(Frame::Snapshot {
                    state: Box::new(st.clone()),
                })
            },
        )
        .unwrap();
        assert_eq!(custom["peers"].as_array().unwrap().len(), 3);
        assert_eq!(custom["truncated"], true);
    }

    #[test]
    fn deferred_spawn_tools_send_requests_and_report_deferral() {
        let sent = std::cell::RefCell::new(Vec::new());
        let reply = |req: &Request| {
            sent.borrow_mut().push(req.clone());
            Ok(Frame::ok_note(match req {
                Request::TaskCreate { .. } => "created task_x".to_string(),
                Request::SpawnDeferrable { .. } => "deferred task_x".to_string(),
                _ => "ok".to_string(),
            }))
        };
        let out = call_tool_with(
            "ses_a",
            "ertangle_spawn",
            &json!({ "prompt": "go", "defer_until_quota": true }),
            reply,
        )
        .unwrap();
        assert_eq!(out["deferred"], true);
        assert_eq!(out["task_id"], "task_x");
        assert_eq!(sent.borrow().len(), 2, "no assignment while deferred");

        sent.borrow_mut().clear();
        call_tool_with(
            "ses_a",
            "ertangle_task_update",
            &json!({ "id": "task_x", "spawn": null }),
            reply,
        )
        .unwrap();
        assert!(matches!(
            sent.borrow().last(),
            Some(Request::TaskSetSpawn { spawn: None, .. })
        ));
    }

    #[test]
    fn deferred_spawn_spec_rejects_bad_input() {
        let ok = json!({ "prompt": "go", "when": { "agent": "claude" } });
        let spec = parse_pending_spawn(&ok, "ses_a").unwrap();
        assert_eq!(spec.when.max_used_percent, DEFAULT_DEFER_PERCENT);
        assert_eq!(spec.requested_by.as_deref(), Some("ses_a"));
        for bad in [
            json!({ "prompt": "go" }),
            json!({ "when": { "agent": "claude" } }),
            json!({ "prompt": "go", "when": { "agent": "nope" } }),
        ] {
            assert!(parse_pending_spawn(&bad, "ses_a").is_err(), "{bad}");
        }
    }

    #[test]
    fn ertangle_task_update_forwards_daemon_note() {
        let out = call_tool_with(
            "ses_coord",
            "ertangle_task_update",
            &json!({ "id": "task_1", "assignee": "ses_large" }),
            |req| match req {
                Request::TaskUpdate { .. } => Ok(Frame::ok_note(
                    "已更新任務 task_1\nassignee context is 212k tokens: every call of this task re-reads it. For unrelated work a new worker is cheaper.",
                )),
                other => bail!("unexpected request: {other:?}"),
            },
        )
        .unwrap();
        let note = out["note"].as_str().expect("note in mcp response");
        assert!(note.contains("assignee context is 212k tokens"), "{note}");
    }
}

#[cfg(test)]
mod older_daemon_tests {
    use super::older_daemon_message;

    #[test]
    fn a_remote_daemon_is_named_and_not_restarted_from_here() {
        let text = older_daemon_message("1.0.0", Some("box:7000"));
        assert!(
            text.contains("box:7000") && text.contains("1.0.0"),
            "{text}"
        );
        assert!(!text.contains("ertangle restart"), "{text}");
        assert!(older_daemon_message("1.0.0", None).contains("ertangle restart"));
    }
}
