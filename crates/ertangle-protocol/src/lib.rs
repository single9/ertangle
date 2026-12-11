//! `ertangle-protocol` — daemon <-> client control interface.
//!
//! Transport: Unix domain socket, **newline-delimited JSON** (one message per line).
//! Semantics: client sends [`Request`], daemon replies with [`Frame`] (including event streams and snapshots).
//!
//! This crate contains only wire types and codecs, with no I/O, making it easy to swap in TCP / JSON-RPC later.

pub use ertangle_core::{ActiveTool, BgProc};
use ertangle_core::{
    AgentKind, ArtifactKind, Attachment, BusMessage, Decision, MsgId, MsgKind, PermissionPolicy,
    Record, Role, Seq, SessionId, State, Target, TaskId, TaskStatus, WorktreeInfo,
};
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_wait_timeout() -> u64 {
    30_000
}

/// Transport mode used by a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// Use native structured protocol if available (ACP / stream-json / app-server), otherwise fall back to PTY.
    #[default]
    Auto,
    /// Force native structured protocol.
    #[serde(alias = "acp")]
    Structured,
    /// Force PTY passthrough (works for any CLI agent).
    Pty,
}

/// Parent session change during handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParentChange {
    Keep,
    None,
    Session(SessionId),
}

/// Request to spawn a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnRequest {
    /// `None` = decided by daemon from role / parent session / defaults (see `Config::resolve_kind`).
    #[serde(default)]
    pub kind: Option<AgentKind>,
    /// Working directory; `None` = daemon default (usually the daemon's cwd).
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub role: Option<Role>,
    /// Initial prompt sent immediately after startup.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Whether to create and work inside a git worktree.
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub transport: Transport,
    /// Unified permission policy.
    #[serde(default)]
    pub permission: Option<PermissionPolicy>,
    /// Spawning parent session (`None` if spawned by a human).
    #[serde(default)]
    pub parent: Option<SessionId>,
    /// Explicit model; falls back to `config.toml` if omitted.
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning effort (low / medium / high / xhigh / max); falls back to `config.toml` if omitted.
    #[serde(default)]
    pub effort: Option<String>,
    /// Attachments for the initial prompt.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Reuse that session's working directory, branch, and repo (for handoff, without creating a new worktree).
    #[serde(default)]
    pub inherit_from: Option<SessionId>,
    /// One-off extra CLI arguments (appended after configured args).
    #[serde(default)]
    pub args: Vec<String>,
    /// Per-session cost limit in USD; falls back to `config.toml` if omitted.
    #[serde(default)]
    pub budget_usd: Option<f64>,
    /// Bus channels to subscribe on startup (normalized names).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    /// Optional target project or cross-host address (`project@host`) (T154).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Run in a throwaway directory instead of a project (no worktree, branch or merge).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scratch: bool,
}

/// Strategy used when merging a worktree branch back into the main branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy {
    /// Standard merge preserving branch commit history (default).
    #[default]
    Merge,
    /// Squash all changes into a single commit on the main branch.
    Squash,
    /// Rebase the branch onto the main branch, then fast-forward main.
    Rebase,
}

impl std::fmt::Display for MergeStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        };
        f.write_str(name)
    }
}

impl std::str::FromStr for MergeStrategy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "merge" => Ok(Self::Merge),
            "squash" => Ok(Self::Squash),
            "rebase" => Ok(Self::Rebase),
            _ => Err(format!("unknown merge strategy: {s} (merge/squash/rebase)")),
        }
    }
}

/// Filters and bounds for [`Request::ShellHistory`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellHistoryQuery {
    /// Target session id or label; `None` queries all sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// Optional specific shell execution id (e.g. `sh_...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Maximum number of recent entries to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// Maximum number of tail lines of output per entry (`Some(0)` omits output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_lines: Option<usize>,
}

/// Capability: the peer accepts binary chunk frames on relay connections (T156).
pub const CAP_XFER_BIN: &str = "xfer-bin";
/// `Hello` capability of a relay connection whose dialer also serves requests sent back to it
/// ([`Frame::RelayRequest`]), so the receiver needs no listener to dial.
pub const CAP_REVERSE: &str = "reverse";

/// client -> daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Greet and (optionally) replay events after `since`; remote connections may include `token`.
    Hello {
        client: String,
        #[serde(default)]
        since: Option<Seq>,
        #[serde(default)]
        token: Option<String>,
        /// Daemon epoch reported on the client's previous connection; if mismatched, daemon ignores `since` and sends a full snapshot.
        #[serde(default)]
        epoch: Option<String>,
        /// Optional capabilities the client supports (T156), e.g. [`CAP_XFER_BIN`]; peers that
        /// predate the field ignore it and never send it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caps: Vec<String>,
    },
    /// Request a full state snapshot.
    Snapshot,
    /// Request a state snapshot without session transcripts (lightweight summary for MCP/CLI).
    StateSummary,
    Spawn(SpawnRequest),
    /// Send a prompt / user input to a session.
    Prompt {
        session: SessionId,
        text: String,
        /// Attachments (files, images).
        #[serde(default)]
        attachments: Vec<Attachment>,
        /// If `true`: enqueue when the session is busy or the queue is non-empty, and send sequentially when idle.
        #[serde(default)]
        queue: bool,
    },
    /// Execute a shell command in the session's working directory (bypassing the agent), writing output to the transcript.
    Exec {
        session: SessionId,
        command: String,
        /// When `true` (`!! <cmd>`), attach a redacted output summary to the session's next user prompt.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        attach_to_prompt: bool,
    },
    /// Query bounded in-memory history of user `!` / `!!` shell executions (with redacted tail output).
    ShellHistory(ShellHistoryQuery),
    /// Clear a session's pending prompt queue.
    QueueClear {
        session: SessionId,
    },
    /// Pop (remove) the last entry from a session's pending prompt queue, returning its raw text via `Frame::Ok { note }`.
    QueuePop {
        session: SessionId,
    },
    /// Interrupt the current turn (without killing the process).
    Cancel {
        session: SessionId,
    },
    /// Remove an ended session from the list; for worktree branches behaves like gc (unmerged or uncommitted changes require `force`).
    SessionRemove {
        session: SessionId,
        #[serde(default)]
        force: bool,
    },
    /// Hand off a session's work to another agent: generates a handoff brief and reuses the same working directory.
    Handoff {
        session: SessionId,
        kind: AgentKind,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        /// Extra instructions for the incoming agent.
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        role: Option<Role>,
        #[serde(default)]
        parent: Option<ParentChange>,
        #[serde(default)]
        force: bool,
    },
    /// End the session and kill its process.
    Kill {
        session: SessionId,
    },
    /// Terminate background child processes of a session (`pid: None` cleans up all).
    KillBgProc {
        session: SessionId,
        #[serde(default)]
        pid: Option<u32>,
        #[serde(default)]
        force: bool,
    },
    /// Resume an ended session: reconnect to the original conversation using the agent's native conversation id (keeping the ertangle session id).
    Resume {
        session: SessionId,
        /// Prompt sent immediately after resuming succeeds.
        #[serde(default)]
        prompt: Option<String>,
    },
    /// Reset context while keeping identity: kill the agent process and restart with a fresh conversation
    /// (preserving ertangle session id, label, parent/child links, worktree, inbox, and tasks). Rejected while busy unless `force` interrupts first.
    Clear {
        session: SessionId,
        #[serde(default)]
        force: bool,
    },
    /// Pause an idle session's child process (SIGSTOP).
    Sleep {
        session: SessionId,
    },
    /// Wake a sleeping session's child process (SIGCONT).
    Wake {
        session: SessionId,
    },
    /// Switch a session's model and/or effort at runtime (takes effect on the next turn).
    SessionConfig {
        session: SessionId,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    /// Set or raise a session's cost limit (USD) and clear `over_budget`.
    SessionBudget {
        session: SessionId,
        budget_usd: f64,
    },
    /// Agent (via MCP `ertangle_approve`) requests approval and waits for the decision.
    McpPermission {
        session: SessionId,
        #[serde(alias = "tool")]
        title: String,
        #[serde(alias = "input")]
        detail: String,
    },
    /// Agent (via MCP `ertangle_approve`) requests approval and waits for the decision; `Ok` note is `allow` or `deny`.
    ApprovalAsk {
        session: SessionId,
        tool: String,
        /// Tool input (JSON string).
        input: String,
    },
    /// Reply to an approval request.
    Permission {
        session: SessionId,
        req: String,
        decision: Decision,
    },
    /// Agent asks a question through MCP `ertangle_question` and waits for the user's answer.
    McpQuestion {
        session: SessionId,
        question: String,
        #[serde(default)]
        header: Option<String>,
        #[serde(default)]
        options: Vec<String>,
        #[serde(default)]
        multi_select: bool,
    },
    /// Reply to an interactive question.
    AnswerQuestion {
        session: SessionId,
        id: String,
        #[serde(default)]
        answers: Vec<String>,
    },
    /// Send a message onto the bus (inter-agent communication).
    BusSend {
        #[serde(default)]
        from: Option<SessionId>,
        to: Target,
        #[serde(default)]
        kind: MsgKind,
        body: String,
        #[serde(default)]
        reply_to: Option<MsgId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Cross-host relay (T152): a message forwarded by another daemon. Only valid on a connection
    /// that said `Hello { client: "xhost-relay" }`, which may do nothing else (no spawn/approve).
    BusRelay {
        /// Sender daemon's own host name (`[cross_host].host_name`).
        origin_host: String,
        /// Sender session label on the origin host.
        from: String,
        /// Project root on this (receiving) host; must be in `[cross_host].allow_projects`.
        project_root: String,
        to: Target,
        #[serde(default)]
        kind: MsgKind,
        body: String,
        /// Message id assigned by the origin so `reply_to` correlation (ask) keeps working.
        id: MsgId,
        #[serde(default)]
        reply_to: Option<MsgId>,
        /// Hop count; the receiver drops the message above `[cross_host].max_hops`.
        #[serde(default)]
        hops: u32,
        /// Request id (T152b): the receiver answers with `Frame::RelayAck` carrying the same id so
        /// replies can be multiplexed on one long-lived connection. Absent = legacy `Ok`/`Error`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        req_id: Option<String>,
        /// Unresolved project name (basename or logical name) for receiver-side resolution (T160).
        /// Used when `project_root` is empty because the sender has no `[cross_host.project_map]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_name: Option<String>,
    },
    /// Heartbeat on a relay connection (T152b); answered with `Frame::RelayAck { ok: true }`.
    RelayPing {
        req_id: String,
    },
    /// Resumable bundle transfer step (T153), relay-connection only. `payload` is opaque to the
    /// protocol (encoded by the daemon's chunk codec); the answer is a `Frame::RelayAck` whose
    /// `message` carries the codec-encoded reply.
    XferRelay {
        origin_host: String,
        /// Project root on the receiving host; must be in `[cross_host].allow_projects`.
        project_root: String,
        req_id: String,
        payload: String,
        /// Binary chunk frame (T156, needs [`CAP_XFER_BIN`]): exactly this many raw bytes follow
        /// the request line. The receiver checks it against its maximum before reading.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blob_len: Option<u32>,
    },
    /// Start sending a committed branch of a local project to `target` (`project@host`) as a
    /// resumable git bundle (T153). Local clients only; relay connections cannot use it.
    XferStart {
        target: String,
        branch: String,
        /// Session to notify on completion or failure (default: broadcast).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<SessionId>,
    },
    /// Manually resume a failed transfer (T153).
    XferResume {
        xfer_id: String,
    },
    /// Cross-host worker spawn relay (T154), relay-connection only.
    XHostSpawnRelay {
        origin_host: String,
        origin_project: String,
        project_root: String,
        req_id: String,
        spawn: Box<SpawnRequest>,
        /// Unresolved project name (or empty string for `@host`) for receiver-side resolution (T160).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_name: Option<String>,
        /// `origin` URL of the sender's project (no credentials), so a receiver without the
        /// project can offer to clone it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git_remote: Option<String>,
        /// The spawning session on the origin host, so the worker can report back to it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_label: Option<String>,
    },
    /// Cross-host branch fetch relay (T154), relay-connection only.
    XHostFetchRelay {
        origin_host: String,
        project_root: String,
        req_id: String,
        payload: String,
    },
    /// Kill on behalf of the agent `caller`, limited to sessions it spawned (MCP `ertangle_kill`).
    KillSpawned {
        caller: SessionId,
        session: String,
    },
    /// Cross-host kill of a worker the origin host spawned, relay-connection only.
    XHostKillRelay {
        origin_host: String,
        req_id: String,
        session: String,
    },
    /// List or revoke trusted remote hosts allowed to spawn workers without confirmation (T154).
    XHostTrust {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revoke: Option<String>,
    },
    /// Cross-host pairing relay (T161), relay-connection only. Answered with a `Frame::RelayAck`
    /// whose `message` is a JSON [`PairBeginReply`] / [`PairSubmitReply`].
    XHostPairRelay {
        origin_host: String,
        req_id: String,
        /// Pairing step; named `pair_op` because the request enum's own tag is `op`.
        pair_op: PairOp,
    },
    /// Answer to a [`Frame::RelayRequest`], relay-connection only: what [`Frame::RelayAck`]
    /// carries in the other direction.
    RelayReply {
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Start pairing with a remote host (no `code`) or finish it (`pair_id` + `code`) (T161).
    /// Answered with [`Frame::XHostPair`].
    XHostPair {
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pair_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        /// `host:port` of a host to pair by PAKE (T162); `host` is then the name to save it as.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        addr: Option<String>,
    },
    /// Start PAKE pairing (T162). Besides `Hello` and `PairConfirm`, the only request a remote
    /// connection may send before authenticating. Answered with [`Frame::PairChallenge`].
    PairInit {
        origin_host: String,
    },
    /// Finish PAKE pairing on the connection that sent `PairInit` (T162): the sender's SPAKE2
    /// message and key-confirmation tag, both base64. Answered with [`Frame::PairResult`].
    PairConfirm {
        pair_id: String,
        spake_msg: String,
        confirm_tag: String,
        /// The sender's Noise static key (base64), covered by `confirm_tag` (T163).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        public_key: Option<String>,
        /// Where the receiver can reach the sender, so one pairing works both ways. Covered by
        /// `confirm_tag`; only sent to a receiver that advertised `symmetric`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listen_addr: Option<String>,
        /// Whether the sender lets the receiver have full control (with `listen_addr`).
        #[serde(default)]
        allow_full_control: bool,
        /// A has no listener but serves requests over the connection it dials (needs
        /// `PairChallenge.reverse_channel`); covered by the confirmation tags.
        #[serde(default)]
        reverse_channel: bool,
    },
    /// Sent by a token-authenticated Noise connection whose side has no pinned key for the
    /// other (T163). Answered with [`Frame::XHostKeyExchange`].
    XHostKeyExchange {
        public_key: String,
    },
    /// Read or change the local `[cross_host]` settings (T161). Answered with [`Frame::XHostStatus`].
    XHostConfig {
        /// Setting change; named `config_op` because the request enum's own tag is `op`.
        config_op: XHostConfigOp,
    },
    /// List or manage paired (inbound) hosts (T165). Answered with [`Frame::XHostPeers`].
    XHostPeers {
        /// Named `peers_op` because the request enum's own tag is `op`.
        peers_op: XHostPeersOp,
    },
    /// Read a session's inbox (by default unread only, advancing the cursor).
    BusInbox {
        session: SessionId,
        #[serde(default = "default_true")]
        unread_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
    },
    /// Block waiting for the next message in the inbox (optionally filtered by sender or `reply_to`).
    BusWait {
        session: SessionId,
        #[serde(default)]
        from: Option<SessionId>,
        #[serde(default)]
        reply_to: Option<MsgId>,
        #[serde(default = "default_wait_timeout")]
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
    },
    /// Update a session's subscribed bus channels.
    BusSubscribe {
        session: SessionId,
        #[serde(default)]
        add: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
    },
    TaskCreate {
        title: String,
        #[serde(default)]
        detail: String,
        #[serde(default)]
        assignee: Option<SessionId>,
        #[serde(default)]
        created_by: Option<SessionId>,
        #[serde(default)]
        depends_on: Vec<TaskId>,
        #[serde(default)]
        project_root: Option<String>,
        #[serde(default)]
        contract: Option<ertangle_core::TaskContract>,
    },
    TaskUpdate {
        id: TaskId,
        #[serde(default)]
        status: Option<TaskStatus>,
        #[serde(default)]
        assignee: Option<SessionId>,
        #[serde(default)]
        detail: Option<String>,
        /// Appends a numbered amendment and wakes the assignee.
        #[serde(default)]
        amend: Option<String>,
        /// Amendment ids (`A1`, or `all`) the assignee acknowledges.
        #[serde(default)]
        ack_amendments: Vec<String>,
        /// Session making the change; the creator may force-close open amendments.
        #[serde(default)]
        actor: Option<SessionId>,
    },
    TaskDelete {
        id: TaskId,
    },
    /// Stores (`Some`) or cancels (`None`) a task's deferred spawn.
    TaskSetSpawn {
        id: TaskId,
        #[serde(default)]
        spawn: Option<Box<ertangle_core::PendingSpawn>>,
    },
    /// `Spawn`, but a quota rejection stores the request on `task_id` to run after the reset.
    SpawnDeferrable {
        spawn: SpawnRequest,
        task_id: TaskId,
        #[serde(default)]
        max_used_percent: Option<f32>,
    },
    /// Submit a structured code review verdict for a task or session
    /// (corresponds to `ertangle_review_submit`).
    ReviewSubmit {
        #[serde(default)]
        task_id: Option<String>,
        #[serde(default)]
        session: Option<String>,
        verdict: ertangle_core::ReviewVerdict,
        summary: String,
    },
    /// Rename a session's display `label`.
    SessionLabel {
        session: SessionId,
        label: String,
    },
    /// Update a session's short status string (corresponds to `ertangle_status`).
    SessionNote {
        session: SessionId,
        note: String,
    },
    /// Update a session's structured handoff checkpoint.
    CheckpointUpdate {
        session: SessionId,
        #[serde(default)]
        verified_facts: Option<Vec<String>>,
        #[serde(default)]
        ruled_out: Option<Vec<String>>,
        #[serde(default)]
        next_step: Option<String>,
        #[serde(default)]
        replace: bool,
    },
    /// Share an artifact (file, branch, or diff).
    ArtifactShare {
        session: SessionId,
        #[serde(default)]
        kind: ArtifactKind,
        path: String,
        #[serde(default)]
        note: String,
    },
    /// List all managed worktrees.
    WorktreeList,
    /// Get `git diff` of a session's workspace (including untracked file summary).
    WorktreeDiff {
        session: SessionId,
        /// Return only changed file paths and line counts (`+N -M`), without unified diff hunks.
        #[serde(default)]
        stat_only: bool,
        /// Inspect only files matching the specified relative paths or prefixes.
        #[serde(default)]
        paths: Vec<String>,
        /// Maximum number of diff lines to return (truncates with an omission notice if exceeded).
        #[serde(default)]
        max_lines: Option<usize>,
        /// Automatically fold large lockfiles / generated files (`package-lock.json`, `*.Designer.cs`, etc.) into a single-line summary.
        #[serde(default)]
        fold_generated: bool,
    },
    /// Revert (discard) a single hunk or entire file change in a session's workspace.
    WorktreeDiscard {
        session: SessionId,
        file: String,
        #[serde(default)]
        patch: Option<String>,
    },
    /// Merge a session's worktree branch back into the main workspace.
    WorktreeMerge {
        session: SessionId,
        #[serde(default)]
        dry_run: bool,
        #[serde(default)]
        resolve: bool,
        /// Set by agent-facing clients (MCP, CLI): resolve if `[git] auto_resolve_conflicts` is on.
        #[serde(default)]
        auto_resolve: bool,
        /// Session that asked for the merge; the conflict resolver reports back to it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requester: Option<SessionId>,
        /// Merge strategy; falls back to daemon's global `[git] merge_strategy` (default `merge`) if omitted.
        #[serde(default)]
        strategy: Option<MergeStrategy>,
    },
    /// Create a Pull Request for a session's branch (via `gh`).
    WorktreePr {
        session: SessionId,
        title: String,
        #[serde(default)]
        body: String,
    },
    /// Clean up worktrees of ended sessions (or the specified `session` if given).
    WorktreeGc {
        #[serde(default)]
        session: Option<SessionId>,
        /// Also remove worktrees with unmerged or uncommitted changes.
        #[serde(default)]
        force: bool,
    },
    /// Archive every ended session that is merged or has no worktree, removing merged
    /// worktrees safely. Live sessions and unmerged work are never touched.
    Prune {
        /// Restrict to sessions of this project root (absolute path); `None` = all.
        #[serde(default)]
        project: Option<String>,
    },
    /// Leave a review comment on a session's diff line and send it back to the agent to fix.
    ReviewComment {
        session: SessionId,
        location: String,
        comment: String,
    },
    /// Control or query Web UI support.
    WebControl {
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        addr: Option<String>,
    },
    /// Issue a one-time Web pairing link (T176). Answered with [`Frame::WebPairLink`].
    WebPairLink,
    /// Revoke a paired Web device by id or name (T176).
    WebRevoke {
        target: String,
    },
    /// Toggle OS-level keep-awake at runtime (applied immediately by TUI settings).
    KeepAwake {
        enabled: bool,
    },
    /// List available models for an agent (built-in for Claude; queried from CLI for others, up to a few seconds).
    ListModels {
        /// Agent kind (`claude`, `codex`, `opencode`, `antigravity`).
        kind: String,
    },
    /// Re-probe local authentication status for all installed agents and broadcast
    /// `Event::AuthUpdated` for any change (e.g. after a native `:login` flow).
    RefreshAuth,
    /// Request the daemon to shut down.
    Shutdown,
    /// Request the daemon to restart with the same binary (re-exec); running sessions resume automatically.
    Restart,
    /// Ask which remote endpoints the daemon actually bound (answered with `Frame::RemoteInfo`).
    RemoteInfo,
}

/// Endpoints a running daemon actually bound (reflects `--listen` / `--web` flags, not just the config).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteInfo {
    /// Bound `host:port` of the remote TCP listener, if listening.
    pub listen: Option<String>,
    /// Bound `host:port` of the web companion, if running.
    pub web: Option<String>,
    /// Token file the daemon authenticates with; `None` when the token came from the environment or a flag.
    pub token_file: Option<String>,
}

/// Cross-host pairing step (T161).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PairOp {
    /// Ask the receiver for a fresh 6-digit code and a pairing id.
    Begin,
    /// Submit the code shown on the receiver for `pair_id`.
    Submit { pair_id: String, code: String },
}

/// Payload of a successful `PairOp::Begin`, carried as JSON in `Frame::RelayAck.message` (T161).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairBeginReply {
    /// Pairing id the sender submits the code with.
    pub pair_id: String,
    /// Seconds the code stays valid (the receiver rejects it afterwards).
    pub expires_in_secs: u64,
}

/// Payload of a `PairOp::Submit`, carried as JSON in `Frame::RelayAck.message` (T161).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSubmitReply {
    /// Whether the receiver recorded this host as paired.
    pub ok: bool,
    /// Stable machine-readable reason on failure (`invalid_code`, `expired`, `unknown_pair`, `origin_mismatch`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Human-readable explanation or hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Local `[cross_host]` change requested by `Request::XHostConfig` (T161).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum XHostConfigOp {
    /// Read the current settings without changing them.
    Status,
    /// Set `[cross_host].allow_spawn`.
    SetAllowSpawn { enabled: bool },
    /// Append `path` to `[cross_host].allow_projects` (no duplicates).
    AllowProject { path: String },
    /// Remove `path` from `[cross_host].allow_projects`.
    DenyProject { path: String },
    /// Set `[cross_host].max_spawn_permission` (`bypass` is rejected).
    SetMaxSpawnPermission { permission: PermissionPolicy },
    /// Set `[cross_host].pair_full_control` (T164).
    SetPairFullControl { enabled: bool },
    /// Set `[cross_host.peers.<host>].full_control` (T164); fails for an unknown host.
    SetPeerFullControl { host: String, enabled: bool },
    /// Set `[remote].require_encryption` (T163).
    SetRequireEncryption { enabled: bool },
}

/// Paired-host operation requested by `Request::XHostPeers` (T165). Full control is changed
/// with [`XHostConfigOp::SetPeerFullControl`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum XHostPeersOp {
    /// Read the paired hosts without changing them.
    List,
    /// Reject the host and drop its live connections.
    Revoke { host: String },
    /// Accept a revoked host again.
    Unrevoke { host: String },
    /// Delete the host's record and key; it has to pair again.
    Forget { host: String },
    /// Change the local alias of a paired host; its key, and so the pairing, stays.
    Rename { host: String, new_name: String },
}

/// One paired (inbound) host as returned by `Frame::XHostPeers` (T165).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeerInfo {
    pub host: String,
    /// Whether its key grants more than cross-host relaying.
    pub full_control: bool,
    pub revoked: bool,
    /// Whether it may spawn without the pairing prompt.
    pub trusted: bool,
    /// `false` for hosts that authenticate with the daemon's shared token.
    pub has_token: bool,
    /// Whether a live connection from this host exists right now.
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_ms: Option<u64>,
    /// Pairing time in milliseconds; unknown for migrated and hand-written entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<u64>,
    /// How the record was created (`pairing`, `migrated`); `None` for hand-written entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Display name of a Web device (`source = "web-device"`, `host = "web:<id>"`; T176).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the host currently calls itself (`host` is the local alias).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub announced_name: Option<String>,
    /// Short digest of the host's pinned public key, its actual identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

/// `PeerInfo::source` of a paired Web / phone device (T176).
pub const WEB_DEVICE_SOURCE: &str = "web-device";

impl PeerInfo {
    /// Whether this record is a paired Web / phone device rather than a host.
    pub fn is_web_device(&self) -> bool {
        self.source.as_deref() == Some(WEB_DEVICE_SOURCE)
    }
}

/// One host in `[cross_host.peers]` (T164).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XHostPeerStatus {
    pub host: String,
    /// Whether its key grants more than cross-host relaying.
    #[serde(default)]
    pub full_control: bool,
}

/// Current `[cross_host]` settings and trusted hosts, as returned by `Frame::XHostStatus` (T161).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XHostStatus {
    /// Whether paired hosts may spawn without asking each time.
    pub allow_spawn: bool,
    /// Effective permission cap for remotely spawned workers (`bypass` never appears here).
    pub max_spawn_permission: PermissionPolicy,
    /// Project roots remote hosts may address.
    pub allow_projects: Vec<String>,
    /// Hosts recorded as paired, so they never see the first-spawn prompt.
    pub trusted_hosts: Vec<String>,
    /// Whether a new pairing grants full control (T164); `false` from older daemons.
    #[serde(default)]
    pub pair_full_control: bool,
    /// Hosts holding their own key, with the access it grants (T164).
    #[serde(default)]
    pub peers: Vec<XHostPeerStatus>,
    /// Whether plaintext remote connections are refused (T163).
    #[serde(default)]
    pub require_encryption: bool,
    /// This daemon's Noise static key (base64); `None` from older daemons (T163).
    #[serde(default)]
    pub public_key: Option<String>,
    /// Names of paired, non-revoked Web / phone devices (T176); empty from older daemons.
    #[serde(default)]
    pub web_devices: Vec<String>,
}

/// daemon -> client.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum Frame {
    /// Connection established.
    Ready {
        pid: u32,
        version: String,
        /// Daemon startup generation id; clients discard local state if the log was replaced or deleted.
        #[serde(default)]
        epoch: String,
    },
    /// Answer to `Request::WebPairLink`. `url` carries a single-use secret: never log it.
    WebPairLink {
        url: String,
    },
    /// Reply to `Request::RemoteInfo`.
    RemoteInfo {
        info: RemoteInfo,
    },
    /// Full state (on initial connection or when Snapshot is requested).
    Snapshot {
        state: Box<State>,
    },
    /// Single event.
    Record {
        record: Box<Record>,
    },
    /// Inbox or wait result.
    Messages {
        messages: Vec<BusMessage>,
        #[serde(default)]
        timed_out: bool,
    },
    /// `git diff` of a session's workspace.
    Diff {
        session: SessionId,
        #[serde(default)]
        branch: Option<String>,
        cwd: String,
        diff: String,
    },
    /// List of all managed worktrees.
    Worktrees {
        worktrees: Vec<WorktreeInfo>,
    },
    /// Approval decision reply (for MCP `ertangle_approve` or client).
    PermissionDecision {
        decision: Decision,
    },
    /// Interactive question answer (for MCP `ertangle_question` or a client).
    QuestionAnswer {
        answers: Vec<String>,
    },
    /// Operation succeeded (with optional note).
    Ok {
        #[serde(default)]
        note: Option<String>,
    },
    Error {
        message: String,
    },
    /// Answer to a `BusRelay` / `RelayPing` that carried a request id (T152b).
    /// A request the receiver of a relay connection sends back to its dialer (which advertised
    /// [`CAP_REVERSE`]); answered with [`Request::RelayReply`].
    RelayRequest {
        request: Box<Request>,
    },
    RelayAck {
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Capabilities of the answering daemon (T156); empty from peers that predate the field.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caps: Vec<String>,
    },
    /// Answer to `Request::XHostPair` (T161): a pairing id on begin, or the submit result.
    XHostPair {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pair_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Set after a pairing by address that granted this daemon full control (T164).
        #[serde(default)]
        full_control: bool,
    },
    /// Answer to `Request::PairInit` (T162): the receiver's host name and SPAKE2 message (base64).
    PairChallenge {
        pair_id: String,
        host_name: String,
        spake_msg: String,
        expires_in_secs: u64,
        /// The receiver's Noise static key (base64), covered by both confirmation tags (T163).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        public_key: Option<String>,
        /// The receiver understands `PairConfirm.listen_addr`.
        #[serde(default)]
        symmetric: bool,
        /// The receiver can send requests back over a connection the sender dials.
        #[serde(default)]
        reverse_channel: bool,
    },
    /// Answer to `Request::XHostKeyExchange`: the receiver's static key, or `None` when the
    /// connection is not a paired host or a different key is already pinned for it (T163).
    XHostKeyExchange {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        public_key: Option<String>,
    },
    /// Answer to `Request::PairInit` (refusal) or `Request::PairConfirm` (T162).
    PairResult {
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirm_tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        /// Whether the receiver granted the new key full control (T164).
        #[serde(default)]
        full_control: bool,
    },
    /// Answer to `Request::XHostConfig` with the current `[cross_host]` state (T161).
    XHostStatus {
        status: XHostStatus,
    },
    /// Answer to `Request::XHostPeers` with every paired host (T165).
    XHostPeers {
        #[serde(default)]
        peers: Vec<PeerInfo>,
    },
    /// One-line transfer progress for the TUI (T153).
    XferProgress {
        text: String,
    },
    /// Reply to `ListModels`: empty `id` means "use config default".
    Models {
        kind: String,
        models: Vec<ModelInfo>,
        /// Problem encountered while querying CLI (e.g., not logged in); list may be incomplete when set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    /// Reply to `ShellHistory`: recent user `!` / `!!` shell executions (newest first).
    ShellHistory {
        entries: Vec<ShellExecEntry>,
    },
}

/// Lifecycle status of a user-invoked `!` / `!!` shell execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellExecStatus {
    Running,
    Exited,
    TimedOut,
    Failed,
}

/// A bounded, secret-redacted record of a user-invoked `!` / `!!` shell execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellExecEntry {
    pub id: String,
    pub session: SessionId,
    pub command: String,
    pub status: ShellExecStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub attach_to_prompt: bool,
}

/// An available model option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
}

impl Frame {
    /// A relay acknowledgement that advertises this daemon's capabilities (T156).
    pub fn relay_ack(req_id: String, ok: bool, message: Option<String>) -> Self {
        Frame::RelayAck {
            req_id,
            ok,
            message,
            caps: vec![CAP_XFER_BIN.to_string()],
        }
    }
    pub fn ok() -> Self {
        Frame::Ok { note: None }
    }
    pub fn ok_note(note: impl Into<String>) -> Self {
        Frame::Ok {
            note: Some(note.into()),
        }
    }
    pub fn error(message: impl Into<String>) -> Self {
        Frame::Error {
            message: message.into(),
        }
    }
}

/// Encode a message as a single JSON line (with trailing `\n`).
pub fn encode_line<T: Serialize>(value: &T) -> std::io::Result<String> {
    let mut s = serde_json::to_string(value)?;
    s.push('\n');
    Ok(s)
}

/// Decode a single JSON line.
pub fn decode_line<T: for<'de> Deserialize<'de>>(line: &str) -> serde_json::Result<T> {
    serde_json::from_str(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_summary_request_serde_roundtrip() {
        let json = serde_json::to_string(&Request::StateSummary).unwrap();
        assert_eq!(json, r#"{"op":"state_summary"}"#);
        assert!(matches!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::StateSummary
        ));
    }

    #[test]
    fn review_submit_request_serde_roundtrip() {
        let json = serde_json::to_string(&Request::ReviewSubmit {
            task_id: Some("task_1".into()),
            session: None,
            verdict: ertangle_core::ReviewVerdict::RequestChanges,
            summary: "fix tests".into(),
        })
        .unwrap();
        let Request::ReviewSubmit {
            task_id,
            session,
            verdict,
            summary,
        } = serde_json::from_str(&json).unwrap()
        else {
            panic!("expected ReviewSubmit")
        };
        assert_eq!(task_id.as_deref(), Some("task_1"));
        assert_eq!(session, None);
        assert_eq!(verdict, ertangle_core::ReviewVerdict::RequestChanges);
        assert_eq!(summary, "fix tests");

        let minimal = r#"{"op":"review_submit","verdict":"approve","summary":"ok"}"#;
        assert!(matches!(
            serde_json::from_str::<Request>(minimal).unwrap(),
            Request::ReviewSubmit {
                task_id: None,
                session: None,
                ..
            }
        ));
    }

    #[test]
    fn remote_info_serde_roundtrip() {
        assert_eq!(
            serde_json::to_string(&Request::RemoteInfo).unwrap(),
            r#"{"op":"remote_info"}"#
        );
        let frame = Frame::RemoteInfo {
            info: RemoteInfo {
                listen: Some("1.2.3.4:7420".into()),
                web: None,
                token_file: Some("/t".into()),
            },
        };
        let json = serde_json::to_string(&frame).unwrap();
        let Frame::RemoteInfo { info } = serde_json::from_str(&json).unwrap() else {
            panic!("expected RemoteInfo");
        };
        assert_eq!(info.listen.as_deref(), Some("1.2.3.4:7420"));
    }

    #[test]
    fn restart_request_serde_roundtrip() {
        let json = serde_json::to_string(&Request::Restart).unwrap();
        assert_eq!(json, r#"{"op":"restart"}"#);
        assert!(matches!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::Restart
        ));
    }

    #[test]
    fn refresh_auth_request_serde_roundtrip() {
        let json = serde_json::to_string(&Request::RefreshAuth).unwrap();
        assert_eq!(json, r#"{"op":"refresh_auth"}"#);
        assert!(matches!(
            serde_json::from_str::<Request>(&json).unwrap(),
            Request::RefreshAuth
        ));
    }

    #[test]
    fn clear_request_serde_defaults_force_false() {
        let req: Request = serde_json::from_str(r#"{"op":"clear","session":"ses_1"}"#).unwrap();
        assert!(matches!(
            req,
            Request::Clear { ref session, force: false } if session == "ses_1"
        ));
    }

    #[test]
    fn exec_request_serde_roundtrip() {
        let line = encode_line(&Request::Exec {
            session: "ses_1".into(),
            command: "echo \"hello world\"".into(),
            attach_to_prompt: false,
        })
        .unwrap();
        assert_eq!(
            line.trim(),
            r#"{"op":"exec","session":"ses_1","command":"echo \"hello world\""}"#
        );
        let back: Request = decode_line(line.trim()).unwrap();
        let Request::Exec {
            session,
            command,
            attach_to_prompt,
        } = back
        else {
            panic!("expected Exec")
        };
        assert_eq!(session, "ses_1");
        assert_eq!(command, "echo \"hello world\"");
        assert!(!attach_to_prompt);

        let attached_line = encode_line(&Request::Exec {
            session: "ses_1".into(),
            command: "cargo test".into(),
            attach_to_prompt: true,
        })
        .unwrap();
        let back_attached: Request = decode_line(attached_line.trim()).unwrap();
        assert!(matches!(
            back_attached,
            Request::Exec {
                ref session,
                ref command,
                attach_to_prompt: true
            } if session == "ses_1" && command == "cargo test"
        ));
    }

    #[test]
    fn shell_history_request_and_frame_serde_roundtrip() {
        let query = ShellHistoryQuery {
            session: Some("ses_1".into()),
            id: Some("sh_abc".into()),
            limit: Some(5),
            tail_lines: Some(20),
        };
        let line = encode_line(&Request::ShellHistory(query.clone())).unwrap();
        // The wire format must stay flat so older clients and daemons interoperate.
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(line.trim()).unwrap(),
            serde_json::json!({
                "op": "shell_history",
                "session": "ses_1",
                "id": "sh_abc",
                "limit": 5,
                "tail_lines": 20,
            })
        );
        match decode_line::<Request>(line.trim()).unwrap() {
            Request::ShellHistory(back) => assert_eq!(back, query),
            other => panic!("expected ShellHistory request, got {other:?}"),
        }
        match decode_line::<Request>(r#"{"op":"shell_history"}"#).unwrap() {
            Request::ShellHistory(back) => assert_eq!(back, ShellHistoryQuery::default()),
            other => panic!("expected ShellHistory request, got {other:?}"),
        }

        let entry = ShellExecEntry {
            id: "sh_abc".into(),
            session: "ses_1".into(),
            command: "echo hi".into(),
            status: ShellExecStatus::Exited,
            exit_code: Some(0),
            started_at: 1000,
            finished_at: Some(1200),
            output: "hi".into(),
            attach_to_prompt: true,
        };
        let frame_line = encode_line(&Frame::ShellHistory {
            entries: vec![entry.clone()],
        })
        .unwrap();
        let back_frame: Frame = decode_line(frame_line.trim()).unwrap();
        match back_frame {
            Frame::ShellHistory { entries } => assert_eq!(entries, vec![entry]),
            other => panic!("expected ShellHistory frame, got {other:?}"),
        }
    }

    #[test]
    fn merge_strategy_parses_and_request_defaults_to_none() {
        assert_eq!(
            "merge".parse::<MergeStrategy>().unwrap(),
            MergeStrategy::Merge
        );
        assert_eq!(
            "SQUASH".parse::<MergeStrategy>().unwrap(),
            MergeStrategy::Squash
        );
        assert_eq!(
            "rebase".parse::<MergeStrategy>().unwrap(),
            MergeStrategy::Rebase
        );
        assert!("bogus".parse::<MergeStrategy>().is_err());
        assert_eq!(MergeStrategy::default(), MergeStrategy::Merge);
        assert_eq!(MergeStrategy::Squash.to_string(), "squash");

        let line = encode_line(&Request::WorktreeMerge {
            session: "s1".into(),
            dry_run: false,
            resolve: false,
            auto_resolve: false,
            requester: None,
            strategy: Some(MergeStrategy::Rebase),
        })
        .unwrap();
        let back: Request = decode_line(line.trim()).unwrap();
        let Request::WorktreeMerge { strategy, .. } = back else {
            panic!("expected WorktreeMerge")
        };
        assert_eq!(strategy, Some(MergeStrategy::Rebase));

        let legacy = r#"{"op":"worktree_merge","session":"s1"}"#;
        let back: Request = decode_line(legacy).unwrap();
        let Request::WorktreeMerge { strategy, .. } = back else {
            panic!("expected WorktreeMerge")
        };
        assert_eq!(strategy, None);
    }

    #[test]
    fn keep_awake_request_serde_roundtrip() {
        let line = encode_line(&Request::KeepAwake { enabled: true }).unwrap();
        assert_eq!(line.trim(), r#"{"op":"keep_awake","enabled":true}"#);
        let back: Request = decode_line(line.trim()).unwrap();
        let Request::KeepAwake { enabled } = back else {
            panic!("expected KeepAwake")
        };
        assert!(enabled);
    }

    #[test]
    fn request_roundtrip() {
        let req = Request::Spawn(SpawnRequest {
            kind: Some(AgentKind::OpenCode),
            cwd: Some("/tmp".into()),
            label: Some("worker".into()),
            role: Some(Role::Worker),
            prompt: Some("hi".into()),
            worktree: false,
            transport: Transport::Auto,
            permission: None,
            parent: None,
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            args: vec![],
            budget_usd: None,
            channels: vec![],
            project: None,
            scratch: false,
        });
        let line = encode_line(&req).unwrap();
        assert!(line.ends_with('\n'));
        let back: Request = decode_line(line.trim()).unwrap();
        match back {
            Request::Spawn(s) => assert_eq!(s.kind, Some(AgentKind::OpenCode)),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn frame_tag_is_ev() {
        let f = Frame::ok_note("done");
        let v: serde_json::Value =
            serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert_eq!(v["ev"], "ok");
    }

    #[test]
    fn transport_accepts_acp_alias() {
        let t: Transport = serde_json::from_str("\"acp\"").unwrap();
        assert_eq!(t, Transport::Structured);
        let t: Transport = serde_json::from_str("\"structured\"").unwrap();
        assert_eq!(t, Transport::Structured);
        assert_eq!(
            serde_json::to_string(&Transport::Structured).unwrap(),
            "\"structured\""
        );
    }

    #[test]
    fn old_spawn_json_without_model_still_parses() {
        let req: Request = serde_json::from_str(r#"{"op":"spawn","kind":"claude_code"}"#).unwrap();
        let Request::Spawn(s) = req else { panic!() };
        assert!(
            s.model.is_none() && s.args.is_empty() && s.budget_usd.is_none() && s.role.is_none()
        );
    }

    #[test]
    fn handoff_json_roundtrip_and_defaults() {
        let req: Request =
            serde_json::from_str(r#"{"op":"handoff","session":"s1","kind":"claude_code"}"#)
                .unwrap();
        let Request::Handoff {
            session,
            role,
            parent,
            force,
            ..
        } = req
        else {
            panic!()
        };
        assert_eq!(session, "s1");
        assert!(role.is_none());
        assert!(parent.is_none());
        assert!(!force);

        let req_with_fields = Request::Handoff {
            session: "s1".into(),
            kind: AgentKind::ClaudeCode,
            model: Some("opus".into()),
            effort: None,
            note: None,
            role: Some(Role::Coordinator),
            parent: Some(ParentChange::None),
            force: true,
        };
        let line = encode_line(&req_with_fields).unwrap();
        let back: Request = decode_line(line.trim()).unwrap();
        let Request::Handoff {
            role,
            parent,
            force,
            ..
        } = back
        else {
            panic!()
        };
        assert_eq!(role, Some(Role::Coordinator));
        assert_eq!(parent, Some(ParentChange::None));
        assert!(force);
    }

    #[test]
    fn web_answer_question_wire_shape() {
        let req: Request = decode_line(
            r#"{"op":"answer_question","session":"ses_1","id":"qst_1","answers":["Option A"]}"#,
        )
        .unwrap();
        let Request::AnswerQuestion {
            session,
            id,
            answers,
        } = req
        else {
            panic!("expected AnswerQuestion")
        };
        assert_eq!(session, "ses_1");
        assert_eq!(id, "qst_1");
        assert_eq!(answers, vec!["Option A"]);
    }

    #[test]
    fn question_protocol_roundtrip() {
        let req = Request::AnswerQuestion {
            session: "ses_1".into(),
            id: "qst_1".into(),
            answers: vec!["Option A".into(), "Option B".into()],
        };
        let line = encode_line(&req).unwrap();
        let back: Request = decode_line(line.trim()).unwrap();
        let Request::AnswerQuestion {
            session,
            id,
            answers,
        } = back
        else {
            panic!()
        };
        assert_eq!(session, "ses_1");
        assert_eq!(id, "qst_1");
        assert_eq!(answers, vec!["Option A", "Option B"]);

        let frame = Frame::QuestionAnswer {
            answers: vec!["Accepted".into()],
        };
        let f_line = encode_line(&frame).unwrap();
        let f_back: Frame = decode_line(f_line.trim()).unwrap();
        let Frame::QuestionAnswer { answers: f_ans } = f_back else {
            panic!()
        };
        assert_eq!(f_ans, vec!["Accepted"]);
    }

    #[test]
    fn web_spawn_handoff_permission_and_task_wire_shapes() {
        // Web UI sends kind: "claude", optional null prompt/role, and PascalCase/alias enum strings.
        let req: Request = decode_line(
            r#"{"op":"spawn","cwd":null,"kind":"claude","label":null,"model":null,"effort":null,"permission":"auto","budget_usd":null,"worktree":false,"prompt":null,"role":null,"transport":"auto"}"#,
        )
        .unwrap();
        let Request::Spawn(sp) = req else {
            panic!("expected Spawn")
        };
        assert_eq!(sp.kind, Some(AgentKind::ClaudeCode));
        assert!(sp.prompt.is_none());
        assert!(sp.role.is_none());

        let req_oc: Request = decode_line(
            r#"{"op":"spawn","cwd":null,"kind":"opencode","label":null,"model":null,"effort":null,"permission":"auto","budget_usd":null,"worktree":false,"prompt":null,"role":null,"transport":"auto"}"#,
        )
        .unwrap();
        let Request::Spawn(sp_oc) = req_oc else {
            panic!("expected Spawn")
        };
        assert_eq!(sp_oc.kind, Some(AgentKind::OpenCode));

        let req_open_code: Request = decode_line(
            r#"{"op":"spawn","cwd":null,"kind":"open_code","label":null,"model":null,"effort":null,"permission":"auto","budget_usd":null,"worktree":false,"prompt":null,"role":null,"transport":"auto"}"#,
        )
        .unwrap();
        let Request::Spawn(sp_open_code) = req_open_code else {
            panic!("expected Spawn")
        };
        assert_eq!(sp_open_code.kind, Some(AgentKind::OpenCode));

        let handoff: Request =
            decode_line(r#"{"op":"handoff","session":"ses_1","kind":"claude","note":null}"#)
                .unwrap();
        let Request::Handoff { kind, .. } = handoff else {
            panic!("expected Handoff")
        };
        assert_eq!(kind, AgentKind::ClaudeCode);

        for (raw, expected) in [
            ("allow", Decision::Allow),
            ("Allow", Decision::Allow),
            ("allow_always", Decision::AllowAlways),
            ("Always", Decision::AllowAlways),
            ("deny", Decision::Deny),
            ("Deny", Decision::Deny),
        ] {
            let perm: Request = decode_line(&format!(
                r#"{{"op":"permission","session":"ses_1","req":"perm_1","decision":"{raw}"}}"#
            ))
            .unwrap();
            let Request::Permission { decision, .. } = perm else {
                panic!("expected Permission")
            };
            assert_eq!(decision, expected);
        }

        for (raw, expected) in [
            ("todo", TaskStatus::Todo),
            ("Todo", TaskStatus::Todo),
            ("doing", TaskStatus::Doing),
            ("Doing", TaskStatus::Doing),
            ("done", TaskStatus::Done),
            ("Done", TaskStatus::Done),
        ] {
            let tu: Request = decode_line(&format!(
                r#"{{"op":"task_update","id":"task_1","status":"{raw}"}}"#
            ))
            .unwrap();
            let Request::TaskUpdate { status, .. } = tu else {
                panic!("expected TaskUpdate")
            };
            assert_eq!(status, Some(expected));
        }
    }

    #[test]
    fn task_update_amendment_fields_are_additive() {
        // Old clients omit the T168 fields entirely.
        let old: Request =
            decode_line(r#"{"op":"task_update","id":"task_1","status":"done"}"#).unwrap();
        let Request::TaskUpdate {
            amend,
            ack_amendments,
            actor,
            ..
        } = old
        else {
            panic!("expected TaskUpdate")
        };
        assert!(amend.is_none() && ack_amendments.is_empty() && actor.is_none());

        let new: Request = decode_line(
            r#"{"op":"task_update","id":"task_1","amend":"use X","ack_amendments":["A1"],"actor":"ses_a"}"#,
        )
        .unwrap();
        let Request::TaskUpdate {
            amend,
            ack_amendments,
            actor,
            ..
        } = new
        else {
            panic!("expected TaskUpdate")
        };
        assert_eq!(amend.as_deref(), Some("use X"));
        assert_eq!(ack_amendments, ["A1"]);
        assert_eq!(actor.as_deref(), Some("ses_a"));
    }

    #[test]
    fn scoped_bus_and_subscribe_protocol_roundtrip() {
        let send = Request::BusSend {
            from: Some("ses_1".into()),
            to: Target::Channel("ci".into()),
            kind: MsgKind::Chat,
            body: "build green".into(),
            reply_to: None,
            project: Some("proj-b".into()),
        };
        let line = encode_line(&send).unwrap();
        let back: Request = decode_line(line.trim()).unwrap();
        match back {
            Request::BusSend { project, to, .. } => {
                assert_eq!(project.as_deref(), Some("proj-b"));
                assert_eq!(to, Target::Channel("ci".into()));
            }
            other => panic!("expected BusSend, got {other:?}"),
        }

        let inbox = Request::BusInbox {
            session: "ses_1".into(),
            unread_only: true,
            channel: Some("ci".into()),
        };
        let back: Request = decode_line(encode_line(&inbox).unwrap().trim()).unwrap();
        match back {
            Request::BusInbox { channel, .. } => assert_eq!(channel.as_deref(), Some("ci")),
            other => panic!("expected BusInbox, got {other:?}"),
        }

        let wait = Request::BusWait {
            session: "ses_1".into(),
            from: None,
            reply_to: None,
            timeout_ms: 5000,
            channel: Some("alerts".into()),
        };
        let back: Request = decode_line(encode_line(&wait).unwrap().trim()).unwrap();
        match back {
            Request::BusWait { channel, .. } => assert_eq!(channel.as_deref(), Some("alerts")),
            other => panic!("expected BusWait, got {other:?}"),
        }

        let sub = Request::BusSubscribe {
            session: "ses_1".into(),
            add: vec!["ci".into()],
            remove: vec!["old".into()],
        };
        let back: Request = decode_line(encode_line(&sub).unwrap().trim()).unwrap();
        match back {
            Request::BusSubscribe {
                session,
                add,
                remove,
            } => {
                assert_eq!(session, "ses_1");
                assert_eq!(add, vec!["ci".to_string()]);
                assert_eq!(remove, vec!["old".to_string()]);
            }
            other => panic!("expected BusSubscribe, got {other:?}"),
        }

        // Legacy BusInbox without `channel` still deserializes.
        let legacy: Request =
            decode_line(r#"{"op":"bus_inbox","session":"ses_1","unread_only":false}"#).unwrap();
        match legacy {
            Request::BusInbox { channel, .. } => assert_eq!(channel, None),
            other => panic!("expected BusInbox, got {other:?}"),
        }
    }

    #[test]
    fn xhost_project_name_is_additive_and_backward_compatible() {
        // Legacy BusRelay without `project_name` deserializes with `project_name: None`.
        let legacy_bus: Request = decode_line(
            r#"{"op":"bus_relay","origin_host":"a","from":"w","project_root":"/srv/api","to":{"direct":"p"},"body":"hi","id":"msg_1"}"#,
        )
        .unwrap();
        match legacy_bus {
            Request::BusRelay { project_name, .. } => assert_eq!(project_name, None),
            other => panic!("expected BusRelay, got {other:?}"),
        }

        // New BusRelay with `project_name` roundtrips cleanly.
        let bus = Request::BusRelay {
            origin_host: "a".into(),
            from: "w".into(),
            project_root: String::new(),
            to: Target::Direct("p".into()),
            kind: MsgKind::Chat,
            body: "hi".into(),
            id: "msg_2".into(),
            reply_to: None,
            hops: 1,
            req_id: Some("r1".into()),
            project_name: Some("api".into()),
        };
        let back: Request = decode_line(encode_line(&bus).unwrap().trim()).unwrap();
        match back {
            Request::BusRelay {
                project_root,
                project_name,
                ..
            } => {
                assert!(project_root.is_empty());
                assert_eq!(project_name.as_deref(), Some("api"));
            }
            other => panic!("expected BusRelay, got {other:?}"),
        }

        // Legacy XHostSpawnRelay without `project_name` deserializes with `project_name: None`.
        let legacy_spawn: Request = decode_line(
            r#"{"op":"x_host_spawn_relay","origin_host":"a","origin_project":"/a","project_root":"/srv/api","req_id":"r1","spawn":{"prompt":"go"}}"#,
        )
        .unwrap();
        match legacy_spawn {
            Request::XHostSpawnRelay { project_name, .. } => assert_eq!(project_name, None),
            other => panic!("expected XHostSpawnRelay, got {other:?}"),
        }
    }

    #[test]
    fn xhost_kill_relay_roundtrips() {
        let kill = Request::XHostKillRelay {
            origin_host: "laptop".into(),
            req_id: "r1".into(),
            session: "ses_1".into(),
        };
        let line = encode_line(&kill).unwrap();
        assert!(line.contains(r#""op":"x_host_kill_relay""#), "{line}");
        match decode_line::<Request>(line.trim()).unwrap() {
            Request::XHostKillRelay {
                origin_host,
                req_id,
                session,
            } => {
                assert_eq!(origin_host, "laptop");
                assert_eq!(req_id, "r1");
                assert_eq!(session, "ses_1");
            }
            other => panic!("expected XHostKillRelay, got {other:?}"),
        }
    }

    #[test]
    fn xhost_pair_and_config_requests_roundtrip() {
        let begin = Request::XHostPairRelay {
            origin_host: "laptop".into(),
            req_id: "r1".into(),
            pair_op: PairOp::Begin,
        };
        let line = encode_line(&begin).unwrap();
        assert!(line.contains(r#""op":"begin""#), "{line}");
        let back: Request = decode_line(line.trim()).unwrap();
        assert_eq!(back_xhost_pair_op(&back), Some(PairOp::Begin));

        let submit = Request::XHostPairRelay {
            origin_host: "laptop".into(),
            req_id: "r2".into(),
            pair_op: PairOp::Submit {
                pair_id: "pair_1".into(),
                code: "123456".into(),
            },
        };
        let back: Request = decode_line(encode_line(&submit).unwrap().trim()).unwrap();
        assert_eq!(
            back_xhost_pair_op(&back),
            Some(PairOp::Submit {
                pair_id: "pair_1".into(),
                code: "123456".into(),
            })
        );

        let local = Request::XHostPair {
            host: "gpu".into(),
            pair_id: None,
            code: None,
            addr: None,
        };
        let back: Request = decode_line(encode_line(&local).unwrap().trim()).unwrap();
        let Request::XHostPair {
            host,
            pair_id,
            code,
            ..
        } = back
        else {
            panic!("expected XHostPair");
        };
        assert_eq!(host, "gpu");
        assert!(pair_id.is_none() && code.is_none());

        // Optional fields default when an older client omits them.
        let legacy: Request = decode_line(r#"{"op":"x_host_pair","host":"gpu"}"#).unwrap();
        let Request::XHostPair { pair_id, code, .. } = legacy else {
            panic!("expected XHostPair");
        };
        assert!(pair_id.is_none() && code.is_none());

        let cfg = Request::XHostConfig {
            config_op: XHostConfigOp::SetMaxSpawnPermission {
                permission: PermissionPolicy::Ask,
            },
        };
        let back: Request = decode_line(encode_line(&cfg).unwrap().trim()).unwrap();
        assert_eq!(
            back_xhost_config_op(&back),
            Some(XHostConfigOp::SetMaxSpawnPermission {
                permission: PermissionPolicy::Ask
            })
        );
    }

    fn back_xhost_pair_op(req: &Request) -> Option<PairOp> {
        match req {
            Request::XHostPairRelay { pair_op, .. } => Some(pair_op.clone()),
            _ => None,
        }
    }

    fn back_xhost_config_op(req: &Request) -> Option<XHostConfigOp> {
        match req {
            Request::XHostConfig { config_op } => Some(config_op.clone()),
            _ => None,
        }
    }

    /// T163 fields are additive: older peers omit them and still parse.
    #[test]
    fn noise_fields_are_backward_compatible() -> Result<(), serde_json::Error> {
        let confirm: Request = serde_json::from_str(
            r#"{"op":"pair_confirm","pair_id":"p","spake_msg":"m","confirm_tag":"t"}"#,
        )?;
        assert!(matches!(
            confirm,
            Request::PairConfirm {
                public_key: None,
                ..
            }
        ));
        let challenge: Frame = serde_json::from_str(
            r#"{"ev":"pair_challenge","pair_id":"p","host_name":"h","spake_msg":"m","expires_in_secs":1}"#,
        )?;
        assert!(matches!(
            challenge,
            Frame::PairChallenge {
                public_key: None,
                ..
            }
        ));
        let status: XHostStatus = serde_json::from_str(
            r#"{"allow_spawn":false,"max_spawn_permission":"auto","allow_projects":[],"trusted_hosts":[]}"#,
        )?;
        assert!(!status.require_encryption && status.public_key.is_none());
        let exchange = Request::XHostKeyExchange {
            public_key: "k".into(),
        };
        let back: Request = serde_json::from_str(&serde_json::to_string(&exchange)?)?;
        assert!(matches!(back, Request::XHostKeyExchange { public_key } if public_key == "k"));
        Ok(())
    }

    #[test]
    fn xhost_pair_and_status_frames_roundtrip() {
        let begin = Frame::XHostPair {
            ok: true,
            pair_id: Some("pair_1".into()),
            message: None,
            full_control: false,
        };
        let line = encode_line(&begin).unwrap();
        assert!(line.contains(r#""ev":"x_host_pair""#), "{line}");
        let back: Frame = decode_line(line.trim()).unwrap();
        let Frame::XHostPair { ok, pair_id, .. } = back else {
            panic!("expected XHostPair frame");
        };
        assert!(ok);
        assert_eq!(pair_id.as_deref(), Some("pair_1"));

        let status = Frame::XHostStatus {
            status: XHostStatus {
                require_encryption: true,
                public_key: Some("k".into()),
                allow_spawn: true,
                max_spawn_permission: PermissionPolicy::Ask,
                allow_projects: vec!["/srv/api".into()],
                trusted_hosts: vec!["laptop".into()],
                pair_full_control: true,
                peers: vec![XHostPeerStatus {
                    host: "laptop".into(),
                    full_control: true,
                }],
                web_devices: vec!["iPhone".into()],
            },
        };
        let back: Frame = decode_line(encode_line(&status).unwrap().trim()).unwrap();
        let Frame::XHostStatus { status } = back else {
            panic!("expected XHostStatus frame");
        };
        assert!(status.allow_spawn);
        assert_eq!(status.max_spawn_permission, PermissionPolicy::Ask);
        assert_eq!(status.allow_projects, vec!["/srv/api"]);
        assert_eq!(status.trusted_hosts, vec!["laptop"]);

        let begin_reply = PairBeginReply {
            pair_id: "pair_1".into(),
            expires_in_secs: 60,
        };
        let back: PairBeginReply = decode_line(encode_line(&begin_reply).unwrap().trim()).unwrap();
        assert_eq!(back, begin_reply);

        let submit_reply = PairSubmitReply {
            ok: false,
            reason: Some("invalid_code".into()),
            message: None,
        };
        let back: PairSubmitReply =
            decode_line(encode_line(&submit_reply).unwrap().trim()).unwrap();
        assert_eq!(back.reason.as_deref(), Some("invalid_code"));
    }

    #[test]
    fn pake_pairing_messages_roundtrip() {
        let init = Request::PairInit {
            origin_host: "laptop".into(),
        };
        let line = encode_line(&init).unwrap();
        assert!(matches!(
            decode_line::<Request>(line.trim()).unwrap(),
            Request::PairInit { origin_host } if origin_host == "laptop"
        ));
        let confirm = Request::PairConfirm {
            public_key: None,
            pair_id: "p".into(),
            spake_msg: "m".into(),
            confirm_tag: "t".into(),
            listen_addr: None,
            allow_full_control: false,
            reverse_channel: false,
        };
        let line = encode_line(&confirm).unwrap();
        assert!(matches!(
            decode_line::<Request>(line.trim()).unwrap(),
            Request::PairConfirm { confirm_tag, .. } if confirm_tag == "t"
        ));
        let challenge = Frame::PairChallenge {
            public_key: None,
            pair_id: "p".into(),
            host_name: "gpu".into(),
            spake_msg: "m".into(),
            expires_in_secs: 60,
            symmetric: false,
            reverse_channel: false,
        };
        let line = encode_line(&challenge).unwrap();
        assert!(matches!(
            decode_line::<Frame>(line.trim()).unwrap(),
            Frame::PairChallenge { host_name, .. } if host_name == "gpu"
        ));
        let refused = decode_line::<Frame>(r#"{"ev":"pair_result","ok":false}"#).unwrap();
        assert!(matches!(
            refused,
            Frame::PairResult {
                ok: false,
                confirm_tag: None,
                message: None,
                full_control: false
            }
        ));
    }

    #[test]
    fn full_control_fields_default_for_older_peers() {
        let status: Frame = decode_line(
            r#"{"ev":"x_host_status","status":{"allow_spawn":false,"max_spawn_permission":"auto","allow_projects":[],"trusted_hosts":[]}}"#,
        )
        .unwrap();
        assert!(matches!(
            status,
            Frame::XHostStatus { status } if !status.pair_full_control && status.peers.is_empty()
        ));
        let pair: Frame = decode_line(r#"{"ev":"x_host_pair","ok":true}"#).unwrap();
        assert!(matches!(
            pair,
            Frame::XHostPair {
                full_control: false,
                ..
            }
        ));
        for op in [
            XHostConfigOp::SetPairFullControl { enabled: false },
            XHostConfigOp::SetPeerFullControl {
                host: "gpu".into(),
                enabled: true,
            },
        ] {
            let req = Request::XHostConfig {
                config_op: op.clone(),
            };
            let back: Request = decode_line(encode_line(&req).unwrap().trim()).unwrap();
            assert_eq!(back_xhost_config_op(&back), Some(op));
        }
    }

    #[test]
    fn xhost_pair_without_addr_stays_compatible() {
        let legacy = r#"{"op":"x_host_pair","host":"gpu"}"#;
        let line = encode_line(&Request::XHostPair {
            host: "gpu".into(),
            pair_id: None,
            code: None,
            addr: None,
        })
        .unwrap();
        assert!(!line.contains("addr"), "{line}");
        let tagged = if line.contains("x_host_pair") {
            legacy.to_string()
        } else {
            line
        };
        assert!(matches!(
            decode_line::<Request>(tagged.trim()).unwrap(),
            Request::XHostPair { addr: None, .. }
        ));
    }

    #[test]
    fn xhost_peers_request_and_frame_roundtrip() {
        for peers_op in [
            XHostPeersOp::List,
            XHostPeersOp::Revoke { host: "a".into() },
            XHostPeersOp::Unrevoke { host: "a".into() },
            XHostPeersOp::Forget { host: "a".into() },
        ] {
            let req = Request::XHostPeers {
                peers_op: peers_op.clone(),
            };
            let line = serde_json::to_string(&req).expect("encode");
            let back: Request = serde_json::from_str(&line).expect("decode");
            assert!(matches!(back, Request::XHostPeers { peers_op: p } if p == peers_op));
        }
        let info = PeerInfo {
            host: "laptop".into(),
            full_control: true,
            connected: true,
            last_seen_ms: Some(5),
            paired_at: Some(1),
            source: Some("pairing".into()),
            ..Default::default()
        };
        let line = serde_json::to_string(&Frame::XHostPeers {
            peers: vec![info.clone()],
        })
        .expect("encode");
        let back: Frame = serde_json::from_str(&line).expect("decode");
        assert!(matches!(back, Frame::XHostPeers { peers } if peers == vec![info]));
    }

    #[test]
    fn xhost_peers_frame_tolerates_missing_fields() {
        let empty: Frame = serde_json::from_str(r#"{"ev":"x_host_peers"}"#).expect("decode");
        assert!(matches!(empty, Frame::XHostPeers { peers } if peers.is_empty()));
        let info: PeerInfo = serde_json::from_str(r#"{"host":"a"}"#).expect("decode");
        assert_eq!(info.host, "a");
        assert!(!info.connected && info.last_seen_ms.is_none());
    }
}
