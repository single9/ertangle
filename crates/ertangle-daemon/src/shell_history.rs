//! Bounded in-memory history for user `!` / `!!` shell executions (T118).
//!
//! - Option A (on-demand pull): keeps up to [`SHELL_HISTORY_CAP`] recent executions with live
//!   tail capture while running and redacted output on completion, queryable via MCP.
//! - Option B (explicit push): queues bounded, redacted summaries for `!! <cmd>` executions to
//!   prepend to the target session's next user prompt.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use ertangle_core::{new_id, now_millis, redact_secrets, SessionId};
use ertangle_protocol::{ShellExecEntry, ShellExecStatus, ShellHistoryQuery};

/// Maximum number of shell execution records retained in memory across all sessions.
pub(crate) const SHELL_HISTORY_CAP: usize = 64;
/// Default and maximum number of entries returned by a history query.
pub(crate) const DEFAULT_HISTORY_LIMIT: usize = 10;
pub(crate) const MAX_HISTORY_LIMIT: usize = 50;
/// Default and maximum number of tail lines returned per entry.
pub(crate) const DEFAULT_TAIL_LINES: usize = 40;
pub(crate) const MAX_TAIL_LINES: usize = 200;
/// Maximum live-captured bytes kept in memory while a shell command is running.
const LIVE_CAPTURE_MAX_BYTES: usize = 64 * 1024;
/// Maximum pending `!!` attachments queued per session before oldest is evicted.
pub(crate) const MAX_PENDING_ATTACHMENTS: usize = 5;
/// Maximum tail lines and bytes per attached `!!` command summary.
const ATTACH_MAX_LINES: usize = 40;
const ATTACH_MAX_BYTES: usize = 4 * 1024;

/// Shared bounded byte buffer updated incrementally while a shell command is running.
#[derive(Clone, Default)]
pub(crate) struct LiveOutputBuffer {
    state: Arc<Mutex<LiveBytes>>,
}

#[derive(Default)]
struct LiveBytes {
    bytes: Vec<u8>,
    /// Set once leading bytes have been discarded, so the buffer may start inside a secret.
    head_cut: bool,
}

impl LiveOutputBuffer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Append a chunk of stdout/stderr bytes, keeping only the latest [`LIVE_CAPTURE_MAX_BYTES`].
    pub(crate) fn append(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if chunk.len() >= LIVE_CAPTURE_MAX_BYTES {
            let start = chunk.len().saturating_sub(LIVE_CAPTURE_MAX_BYTES);
            state.head_cut |= start > 0 || !state.bytes.is_empty();
            state.bytes.clear();
            if let Some(tail) = chunk.get(start..) {
                state.bytes.extend_from_slice(tail);
            }
            return;
        }
        let total = state.bytes.len().saturating_add(chunk.len());
        if total > LIVE_CAPTURE_MAX_BYTES {
            let drop_n = total.saturating_sub(LIVE_CAPTURE_MAX_BYTES);
            let drain_end = drop_n.min(state.bytes.len());
            state.bytes.drain(..drain_end);
            state.head_cut = true;
        }
        state.bytes.extend_from_slice(chunk);
    }

    /// Return the redacted tail (up to `tail_lines`) of the currently buffered output.
    pub(crate) fn snapshot_redacted_tail(&self, tail_lines: usize) -> String {
        if tail_lines == 0 {
            return String::new();
        }
        let (raw, head_cut) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                String::from_utf8_lossy(&state.bytes).into_owned(),
                state.head_cut,
            )
        };
        // A secret split by the byte cap loses its prefix and would escape redaction,
        // so drop the partial token at the head.
        let whole = if head_cut {
            raw.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        } else {
            raw.as_str()
        };
        tail_lines_str(&redact_secrets(whole), tail_lines)
    }
}

struct ShellExecRecord {
    id: String,
    session: SessionId,
    command: String,
    status: ShellExecStatus,
    exit_code: Option<i32>,
    started_at: u64,
    finished_at: Option<u64>,
    output: String,
    live_output: Option<LiveOutputBuffer>,
    attach_to_prompt: bool,
}

/// A completed, redacted `!!` command summary waiting to attach to the next user prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingShellAttachment {
    command: String,
    code: String,
    output: String,
}

/// Bounded in-memory ring buffer and pending `!!` prompt attachment store.
#[derive(Default)]
pub(crate) struct ShellHistory {
    entries: VecDeque<ShellExecRecord>,
    pending_attachments: HashMap<SessionId, VecDeque<PendingShellAttachment>>,
    /// `!!` commands whose `Running` record was evicted, keyed by execution id, so that
    /// [`ShellHistory::finish`] can still attach their output.
    evicted_attach: HashMap<String, (SessionId, String)>,
}

/// Pending `!!` summaries taken for one prompt; hand back via
/// [`ShellHistory::restore_pending_prompt`] if the prompt is not accepted.
pub(crate) struct PendingPrompt {
    session: SessionId,
    items: VecDeque<PendingShellAttachment>,
}

impl PendingPrompt {
    /// Format the summaries as a prompt prefix.
    pub(crate) fn prefix(&self) -> String {
        let mut out = String::from("[Attached shell output]");
        for item in &self.items {
            out.push_str("\n$ ");
            out.push_str(&item.command);
            out.push_str(" [exit ");
            out.push_str(&item.code);
            out.push(']');
            if !item.output.trim().is_empty() {
                out.push_str("\n```text\n");
                out.push_str(&item.output);
                if !item.output.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("```");
            }
        }
        out
    }
}

impl ShellHistory {
    /// Record a newly started shell command as `Running` and return its id and live output buffer.
    pub(crate) fn start(
        &mut self,
        session: SessionId,
        command: &str,
        attach_to_prompt: bool,
    ) -> (String, LiveOutputBuffer) {
        if self.entries.len() >= SHELL_HISTORY_CAP {
            self.evict_one();
        }
        let id = new_id("sh");
        let live_buf = LiveOutputBuffer::new();
        self.entries.push_back(ShellExecRecord {
            id: id.clone(),
            session,
            command: redact_secrets(command),
            status: ShellExecStatus::Running,
            exit_code: None,
            started_at: now_millis(),
            finished_at: None,
            output: String::new(),
            live_output: Some(live_buf.clone()),
            attach_to_prompt,
        });
        (id, live_buf)
    }

    /// Drop the oldest finished record, or the oldest running one when none has finished.
    fn evict_one(&mut self) {
        let pos = self
            .entries
            .iter()
            .position(|r| r.status != ShellExecStatus::Running)
            .unwrap_or(0);
        let Some(rec) = self.entries.remove(pos) else {
            return;
        };
        if rec.status == ShellExecStatus::Running && rec.attach_to_prompt {
            self.evicted_attach
                .insert(rec.id, (rec.session, rec.command));
        }
    }

    /// Mark an execution finished with its redacted output; if `attach_to_prompt` was requested,
    /// queue a bounded redacted summary for the session's next user prompt.
    pub(crate) fn finish(
        &mut self,
        id: &str,
        status: ShellExecStatus,
        exit_code: Option<i32>,
        code_label: &str,
        raw_output: &str,
    ) {
        let redacted_output = redact_secrets(raw_output);
        let mut attach_info = self.evicted_attach.remove(id);
        if let Some(rec) = self.entries.iter_mut().find(|r| r.id == id) {
            rec.status = status;
            rec.exit_code = exit_code;
            rec.finished_at = Some(now_millis());
            rec.output = redacted_output.clone();
            rec.live_output = None;
            if rec.attach_to_prompt {
                attach_info = Some((rec.session.clone(), rec.command.clone()));
            }
        }
        if let Some((session, command)) = attach_info {
            let summary_output = clamp_tail_for_prompt(&redacted_output);
            let queue = self.pending_attachments.entry(session).or_default();
            queue.push_back(PendingShellAttachment {
                command,
                code: code_label.to_string(),
                output: summary_output,
            });
            trim_pending(queue);
        }
    }

    /// Query recent shell executions (newest first), optionally filtered by `session` and/or `id`.
    pub(crate) fn query(&self, query: &ShellHistoryQuery) -> Vec<ShellExecEntry> {
        let limit = query
            .limit
            .unwrap_or(DEFAULT_HISTORY_LIMIT)
            .clamp(1, MAX_HISTORY_LIMIT);
        let tail = query
            .tail_lines
            .unwrap_or(DEFAULT_TAIL_LINES)
            .min(MAX_TAIL_LINES);
        let session = query.session.as_deref();
        let id = query.id.as_deref();
        self.entries
            .iter()
            .rev()
            .filter(|rec| session.is_none_or(|s| rec.session == s))
            .filter(|rec| id.is_none_or(|want| rec.id == want))
            .take(limit)
            .map(|rec| {
                let output = if tail == 0 {
                    String::new()
                } else if rec.status == ShellExecStatus::Running {
                    rec.live_output
                        .as_ref()
                        .map(|buf| buf.snapshot_redacted_tail(tail))
                        .unwrap_or_default()
                } else {
                    tail_lines_str(&rec.output, tail)
                };
                ShellExecEntry {
                    id: rec.id.clone(),
                    session: rec.session.clone(),
                    command: rec.command.clone(),
                    status: rec.status,
                    exit_code: rec.exit_code,
                    started_at: rec.started_at,
                    finished_at: rec.finished_at,
                    output,
                    attach_to_prompt: rec.attach_to_prompt,
                }
            })
            .collect()
    }

    /// Take the pending `!!` shell summaries for `session`, to attach to a prompt.
    pub(crate) fn take_pending_prompt(&mut self, session: &str) -> Option<PendingPrompt> {
        let (session, items) = self.pending_attachments.remove_entry(session)?;
        (!items.is_empty()).then_some(PendingPrompt { session, items })
    }

    /// Put summaries of a rejected prompt back, ahead of any queued since they were taken.
    pub(crate) fn restore_pending_prompt(&mut self, pending: PendingPrompt) {
        let queue = self.pending_attachments.entry(pending.session).or_default();
        for item in pending.items.into_iter().rev() {
            queue.push_front(item);
        }
        trim_pending(queue);
    }
}

/// Discard the oldest attachments beyond [`MAX_PENDING_ATTACHMENTS`].
fn trim_pending(queue: &mut VecDeque<PendingShellAttachment>) {
    let excess = queue.len().saturating_sub(MAX_PENDING_ATTACHMENTS);
    queue.drain(..excess);
}

/// Return at most the last `max_lines` lines of `text`, prepending a truncation notice when lines are omitted.
pub(crate) fn tail_lines_str(text: &str, max_lines: usize) -> String {
    if max_lines == 0 || text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max_lines {
        return text.to_string();
    }
    let start = lines.len().saturating_sub(max_lines);
    let tail = lines.get(start..).map(|s| s.join("\n")).unwrap_or_default();
    format!("...({start} earlier lines omitted)\n{tail}")
}

/// Clamp a redacted output string to both [`ATTACH_MAX_LINES`] (tail) and [`ATTACH_MAX_BYTES`].
fn clamp_tail_for_prompt(redacted: &str) -> String {
    let tailed = tail_lines_str(redacted, ATTACH_MAX_LINES);
    if tailed.len() <= ATTACH_MAX_BYTES {
        return tailed;
    }
    let mut start = tailed.len().saturating_sub(ATTACH_MAX_BYTES);
    while start < tailed.len() && !tailed.is_char_boundary(start) {
        start = start.saturating_add(1);
    }
    let suffix = tailed.get(start..).unwrap_or("");
    format!("...(truncated)\n{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(id: Option<&str>, limit: usize, tail_lines: usize) -> ShellHistoryQuery {
        ShellHistoryQuery {
            session: Some("ses_1".into()),
            id: id.map(str::to_string),
            limit: Some(limit),
            tail_lines: Some(tail_lines),
        }
    }

    fn finish_ok(hist: &mut ShellHistory, id: &str, output: &str) {
        hist.finish(id, ShellExecStatus::Exited, Some(0), "0", output);
    }

    #[test]
    fn evicted_running_double_bang_still_attaches_on_finish() {
        let mut hist = ShellHistory::default();
        let (first, _) = hist.start("ses_1".into(), "slow", true);
        for i in 0..SHELL_HISTORY_CAP {
            hist.start("ses_1".into(), &format!("busy {i}"), false);
        }
        assert!(hist.query(&q(Some(&first), 1, 1)).is_empty());
        finish_ok(&mut hist, &first, "late-output");
        let prefix = hist
            .take_pending_prompt("ses_1")
            .expect("evicted !! command must still attach")
            .prefix();
        assert!(prefix.contains("$ slow"), "{prefix}");
        assert!(prefix.contains("late-output"), "{prefix}");
        assert!(hist.evicted_attach.is_empty());
    }

    #[test]
    fn restored_attachments_keep_order_and_cap() {
        let mut hist = ShellHistory::default();
        let (old, _) = hist.start("ses_1".into(), "old", true);
        finish_ok(&mut hist, &old, "");
        let taken = hist.take_pending_prompt("ses_1").expect("pending");
        let (new, _) = hist.start("ses_1".into(), "new", true);
        finish_ok(&mut hist, &new, "");
        hist.restore_pending_prompt(taken);
        let prefix = hist.take_pending_prompt("ses_1").expect("pending").prefix();
        assert!(prefix.find("$ old") < prefix.find("$ new"), "{prefix}");

        for i in 0..MAX_PENDING_ATTACHMENTS {
            let (id, _) = hist.start("ses_1".into(), &format!("a{i}"), true);
            finish_ok(&mut hist, &id, "");
        }
        let taken = hist.take_pending_prompt("ses_1").expect("pending");
        let (id, _) = hist.start("ses_1".into(), "latest", true);
        finish_ok(&mut hist, &id, "");
        hist.restore_pending_prompt(taken);
        let prefix = hist.take_pending_prompt("ses_1").expect("pending").prefix();
        assert!(!prefix.contains("$ a0 "), "{prefix}");
        assert!(prefix.contains("$ latest"), "{prefix}");
    }

    #[test]
    fn live_buffer_drops_secret_split_by_byte_cap() {
        let buf = LiveOutputBuffer::new();
        let line = concat!("gh", "p_", "QQQQQQQQQQQQQQQQQQ", "\n");
        buf.append(line.as_bytes());
        // Overflow by 6 bytes so the cut falls inside the token, past its prefix.
        let filler = LIVE_CAPTURE_MAX_BYTES - line.len() + 6;
        buf.append(&vec![b'.'; filler]);
        let tail = buf.snapshot_redacted_tail(MAX_TAIL_LINES);
        assert!(!tail.contains("QQQ"), "secret fragment leaked");
        assert!(tail.contains("..."));
    }

    #[test]
    fn ring_buffer_evicts_oldest_finished_before_running() {
        let mut hist = ShellHistory::default();
        let (running_id, _buf) = hist.start("ses_1".into(), "sleep 10", false);
        for i in 0..SHELL_HISTORY_CAP {
            let (id, _) = hist.start("ses_1".into(), &format!("echo {i}"), false);
            hist.finish(&id, ShellExecStatus::Exited, Some(0), "0", &format!("{i}"));
        }
        let all = hist.query(&q(None, MAX_HISTORY_LIMIT, 10));
        assert_eq!(all.len(), MAX_HISTORY_LIMIT);
        let running = hist.query(&q(Some(&running_id), 10, 10));
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].status, ShellExecStatus::Running);
    }

    #[test]
    fn live_buffer_captures_tail_and_redacts_secrets() {
        let mut hist = ShellHistory::default();
        let (id, buf) = hist.start("ses_1".into(), "curl -H sk-1234567890abcdefghij", false);
        buf.append(b"line1\nsecret ghp_1234567890abcdefghij\nline3\n");
        let entries = hist.query(&q(Some(&id), 10, 2));
        assert_eq!(entries.len(), 1);
        assert!(entries[0].command.contains("sk-<REDACTED>"));
        assert!(!entries[0].command.contains("1234567890abcdefghij"));
        assert!(entries[0].output.contains("ghp_<REDACTED>"));
        assert!(!entries[0].output.contains("1234567890abcdefghij"));
        assert!(entries[0].output.contains("earlier lines omitted"));
        assert!(entries[0].output.contains("line3"));
    }

    #[test]
    fn tail_lines_zero_omits_output() {
        let mut hist = ShellHistory::default();
        let (id, _) = hist.start("ses_1".into(), "echo hi", false);
        hist.finish(&id, ShellExecStatus::Exited, Some(0), "0", "hi\n");
        let entries = hist.query(&q(Some(&id), 10, 0));
        assert_eq!(entries.len(), 1);
        assert!(entries[0].output.is_empty());
    }

    #[test]
    fn pending_attachments_redact_cap_and_drain_once() {
        let mut hist = ShellHistory::default();
        for i in 0..=MAX_PENDING_ATTACHMENTS {
            let (id, _) = hist.start("ses_1".into(), &format!("cmd_{i}"), true);
            hist.finish(
                &id,
                ShellExecStatus::Exited,
                Some(0),
                "0",
                &format!("out_{i} token=AIza123456789012345"),
            );
        }
        let prefix = hist
            .take_pending_prompt("ses_1")
            .expect("should have pending attachment")
            .prefix();
        assert!(prefix.contains("[Attached shell output]"));
        assert!(!prefix.contains("cmd_0"), "oldest item should be evicted");
        assert!(prefix.contains("cmd_1"));
        assert!(prefix.contains(&format!("cmd_{MAX_PENDING_ATTACHMENTS}")));
        assert!(prefix.contains("AIza<REDACTED>"));
        assert!(!prefix.contains("AIza123456789012345"));
        assert!(
            hist.take_pending_prompt("ses_1").is_none(),
            "drain must clear pending attachments"
        );
    }

    #[test]
    fn live_buffer_keeps_latest_bytes_on_overflow() {
        let buf = LiveOutputBuffer::new();
        let big = vec![b'a'; LIVE_CAPTURE_MAX_BYTES + 100];
        buf.append(&big);
        buf.append(b"\ntail-marker");
        let tail = buf.snapshot_redacted_tail(5);
        assert!(tail.contains("tail-marker"), "{tail}");
    }
}
