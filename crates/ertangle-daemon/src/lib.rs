//! `ertangle-daemon` — resident state hub.
//!
//! Responsibilities:
//! * Holds agent child processes (via adapters) and their control handles;
//! * Normalizes adapter events, writes them to the append-only event log (with secret masking), and broadcasts to all clients;
//! * Exposes Unix socket and optional TCP (M5 remote) control interfaces ([`ertangle_protocol`]);
//! * Provides the inter-agent message bus, inbox / blocking wait, circuit breakers, and task board;
//! * Provides git worktree management, diff, inline review comments (review loop), merge, and PRs (M3);
//! * Provides the permission rule engine (`policy.toml`) and idle sleep/wake (M4);
//! * Provides the built-in stdio MCP server ([`mcp`]).

mod automerge;
pub mod autostart;
mod bus;
mod compact;
pub(crate) mod contract;
pub use bus::BusGuard;
use bus::*;
mod client;
pub mod collab;
pub mod config;
mod git;
mod handlers;
mod handoff;
mod instance;
mod limits;
mod listeners;
mod logwriter;
pub mod noise;
mod permission;
mod project_lists;
mod quota_resume;
mod quota_watch;
mod report_dedupe;
mod review_suggest;
mod scratch;
mod server;
mod session_end;
pub(crate) mod shell_history;
pub mod skill;
mod sweep;
mod title;
pub mod update;
mod util;
mod web_devices;
pub use web_devices::PAIR_TTL_MS as WEB_PAIR_TTL_MS;
mod xfer;
mod xfer_codec;
pub mod xhost;
pub(crate) mod xhost_link;
mod xhost_noise;
pub(crate) mod xhost_pake;
mod xhost_peers;
mod xhost_proxy;
mod xhost_reverse;
pub(crate) mod xhost_spawn;
mod xhost_workers;

pub mod async_net;
use logwriter::*;
pub use logwriter::{rotated_log_path, LogConfig};
use server::*;
pub use server::{
    detect_tailscale_ip, get_client_token, get_or_create_default_token, is_tailscale_ip,
    read_token_file, resolve_listen_addr, resolve_web_addr, run, run_remote, run_with_options,
    RemoteOptions,
};
mod paths;
pub mod power;
pub(crate) mod procs;
pub use client::{
    client_socket_path, ensure_daemon, is_running, outdated_daemon_version, query_older_daemon,
    remote_daemon_addr, send_request, Client, ConnStream,
};
pub use git::{
    compute_worktree_diff, compute_worktree_diff_with_options, is_generated_or_lock_file,
    DiffOptions,
};
pub use paths::{
    config_dir, default_token_path, log_path, noise_key_path, runtime_dir, socket_path, state_dir,
};
pub mod mcp;
pub use permission::{load_local_policy, load_policy, risk_for_people};
pub mod web;

use anyhow::{bail, Context, Result};
use ertangle_adapter::{AgentControl, AgentEvent};
pub(crate) use ertangle_core::{new_id, now_millis};
use ertangle_core::{
    redact_secrets, BusMessage, Decision, Event, MsgId, MsgKind, PolicyEngine, Record, Seq,
    Session, SessionId, SessionStatus, State, Target,
};
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tr::tr;

pub(crate) const VERSION: &str = ertangle_core::VERSION_WITH_HASH;
/// Maximum in-memory events retained (for client catch-up; beyond this, clients use snapshots).
const BACKLOG_CAP: usize = 4_000;
/// Maximum wait duration for `BusWait` (4 minutes, strictly below Anthropic's 5-minute prompt cache TTL).
const MAX_WAIT_MS: u64 = 240_000;
/// Maximum consecutive `BusWait` timeouts before rejecting further blocking waits until a message or prompt arrives.
pub(crate) const MAX_CONSECUTIVE_WAIT_TIMEOUTS: u32 = 3;
/// Maximum consecutive identical messages between a session pair (exceeding trips loop circuit breaker).
const LOOP_REPEAT_CAP: usize = 3;
/// Maximum messages per minute between a session pair.
const PAIR_RATE_CAP_PER_MIN: usize = 30;

/// Maximum queued unsent frames per client; exceeding marks the client as stuck and disconnects it.
const CLIENT_QUEUE_CAP: usize = 4096;
/// Maximum pending prompts queued per session.
pub(crate) const MAX_QUEUE_LEN: usize = 20;

pub(crate) struct QueuedPrompt {
    pub(crate) text: String,
    /// Who sent it; `None` for a person.
    pub(crate) from: Option<String>,
    pub(crate) attachments: Vec<ertangle_core::Attachment>,
    pub(crate) raw_text: String,
    /// When it was sent; `None` when an older daemon logged it without saying.
    pub(crate) sent_ms: Option<u64>,
}

/// Linux glibc malloc tuning of the daemon: prevents multi-arena heap hoarding across short-lived
/// client connection threads and returns large JSON/snapshot buffers immediately via `munmap`.
pub(crate) const DAEMON_MALLOC_ENV: &[(&str, &str)] =
    if cfg!(all(target_os = "linux", not(target_env = "musl"))) {
        &[
            ("MALLOC_ARENA_MAX", "2"),
            ("MALLOC_MMAP_THRESHOLD_", "131072"),
            ("MALLOC_TRIM_THRESHOLD_", "131072"),
        ]
    } else {
        &[]
    };

/// Applies [`DAEMON_MALLOC_ENV`] to a daemon `Command`, keeping the caller's own values.
pub(crate) fn apply_daemon_malloc_env(cmd: &mut Command) {
    for (k, v) in DAEMON_MALLOC_ENV {
        if std::env::var_os(k).is_none() {
            cmd.env(k, v);
        }
    }
}

/// Acquires the mutex; recovers inner data on poison so one panic does not bring down the entire daemon.
pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock()
        .unwrap_or_else(|e: PoisonError<MutexGuard<'_, T>>| {
            tracing::error!("鎖已中毒 (某執行緒 panic)，取回內部資料繼續");
            e.into_inner()
        })
}

/// The record text of an event log line. A power loss or full disk can leave NUL bytes, and a
/// record written after them starts on the same line.
pub fn log_record_text(line: &str) -> &str {
    line.trim_matches(|c: char| c == '\0' || c.is_whitespace())
}

/// Replays historical events from `events.jsonl` and returns the reconstructed `(State, Vec<Record>)`.
/// Reads only this file; rotated files start with a snapshot on line 1 as the initial state.
pub fn replay_log(path: &Path) -> Result<(State, Vec<Record>)> {
    replay_files(&[path.to_path_buf()])
}

/// Rotated log files (oldest to newest), excluding the current active file.
pub fn rotated_logs(path: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = (1..)
        .map(|n| rotated_log_path(path, n))
        .take_while(|p| p.is_file())
        .collect();
    out.reverse();
    out
}

/// Replays all rotated log files and the current file in order (`ertangle replay --all`).
pub fn replay_log_all(path: &Path) -> Result<(State, Vec<Record>)> {
    let mut files = rotated_logs(path);
    files.push(path.to_path_buf());
    replay_files(&files)
}

/// Streams `path` into a `State`, keeping only the last `backlog_cap` non-snapshot records.
///
/// Returns `(state, backlog, last_seq)`. Unlike [`replay_log`], never materializes the
/// full history in memory (used at daemon startup).
pub(crate) fn replay_log_bounded(
    path: &Path,
    backlog_cap: usize,
) -> Result<(State, VecDeque<Record>, u64)> {
    let mut state = State::new();
    let mut backlog = VecDeque::new();
    let mut last_seq = 0;
    if !path.is_file() {
        return Ok((state, backlog, last_seq));
    }
    let file =
        File::open(path).with_context(|| tr!("開啟 {path} 失敗", path = format!("{path:?}")))?;
    let mut bad = 0usize;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else {
            bad += 1;
            continue;
        };
        let line = log_record_text(&line);
        if line.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Record>(line) else {
            bad += 1;
            continue;
        };
        state.apply(&rec);
        last_seq = last_seq.max(rec.seq);
        if backlog_cap > 0 && !matches!(rec.event, Event::Snapshot { .. }) {
            backlog.push_back(rec);
            if backlog.len() > backlog_cap {
                backlog.pop_front();
            }
        }
    }
    if bad > 0 {
        tracing::warn!("replay_log：略過 {bad} 行無法解析的紀錄 ({path:?})");
    }
    Ok((state, backlog, last_seq))
}

fn replay_files(paths: &[PathBuf]) -> Result<(State, Vec<Record>)> {
    let mut state = State::new();
    let mut records = Vec::new();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let file = File::open(path)
            .with_context(|| tr!("開啟 {path} 失敗", path = format!("{path:?}")))?;
        let mut bad = 0usize;
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else {
                bad += 1;
                continue;
            };
            let line = log_record_text(&line);
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<Record>(line) {
                Ok(rec) => {
                    state.apply(&rec);
                    records.push(rec);
                }
                Err(_) => bad += 1,
            }
        }
        if bad > 0 {
            tracing::warn!("replay_log：略過 {bad} 行無法解析的紀錄 ({path:?})");
        }
    }
    Ok((state, records))
}

// ---------------------------------------------------------------------------
// Daemon internal state
// ---------------------------------------------------------------------------

pub(crate) struct SessionEntry {
    pub(crate) ctl: Arc<dyn AgentControl>,
    /// ID of this process run: replaced on resume, used to ignore late events from the old process.
    pub(crate) run: String,
}

impl ConnStream {
    /// Shuts down both directions of the connection (used to kick stuck clients).
    pub fn shutdown(&self) {
        // Ignore error if connection is already closed or broken
        let _ = match self {
            ConnStream::Unix(u) => u.shutdown(std::net::Shutdown::Both),
            ConnStream::Tcp(t) => t.shutdown(std::net::Shutdown::Both),
            ConnStream::Noise(n) => n.shutdown(std::net::Shutdown::Both),
            ConnStream::Mux(s) => {
                s.abort();
                Ok(())
            }
        };
    }
}

/// Bounded queue sender to a single connection: replies are always sent, while broadcasts are capped at `CLIENT_QUEUE_CAP`.
#[derive(Clone)]
struct ClientTx {
    tx: Sender<Frame>,
    pending: Arc<AtomicUsize>,
    /// Used to close the underlying connection when the queue is full.
    closer: Option<Arc<ConnStream>>,
    /// Authenticated source host name for cross-host relay connections (T157).
    peer_host: Arc<Mutex<Option<String>>>,
    /// Who a Noise handshake showed this connection to be (T163).
    transport_identity: Arc<Mutex<Option<xhost_noise::Identity>>>,
    /// Whether the client can read the events added in v1.14.
    reads_v1_14_events: Arc<AtomicBool>,
}

struct ClientRx {
    rx: Receiver<Frame>,
    pending: Arc<AtomicUsize>,
}

pub(crate) fn client_channel(closer: Option<ConnStream>) -> (ClientTx, ClientRx) {
    let (tx, rx) = mpsc::channel();
    let pending = Arc::new(AtomicUsize::new(0));
    (
        ClientTx {
            tx,
            pending: pending.clone(),
            closer: closer.map(Arc::new),
            peer_host: Arc::new(Mutex::new(None)),
            transport_identity: Arc::new(Mutex::new(None)),
            reads_v1_14_events: Arc::new(AtomicBool::new(false)),
        },
        ClientRx { rx, pending },
    )
}

impl ClientTx {
    /// Shuts the underlying connection down; the server loop then ends it.
    pub(crate) fn disconnect(&self) {
        if let Some(c) = &self.closer {
            c.shutdown();
        }
    }

    /// Returns true when both handles point to the same underlying client connection channel.
    pub(crate) fn same_channel(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pending, &other.pending)
    }

    pub(crate) fn set_transport_identity(&self, identity: xhost_noise::Identity) {
        *lock(&self.transport_identity) = Some(identity);
    }

    pub(crate) fn transport_identity(&self) -> Option<xhost_noise::Identity> {
        lock(&self.transport_identity).clone()
    }

    /// Binds this connection to the authenticated cross-host peer name (T157).
    pub(crate) fn set_peer_host(&self, host: &str) {
        *lock(&self.peer_host) = Some(host.to_string());
    }

    /// Returns the authenticated cross-host peer name for this connection, if any (T157).
    pub(crate) fn peer_host(&self) -> Option<String> {
        lock(&self.peer_host).clone()
    }

    /// Notes what the client said in its `Hello` that it supports.
    pub(crate) fn set_caps(&self, caps: &[String]) {
        let reads = caps
            .iter()
            .any(|c| c == ertangle_protocol::CAP_EVENTS_V1_14);
        self.reads_v1_14_events.store(reads, Ordering::SeqCst);
    }

    /// Whether the frame would make the client take the connection for broken.
    fn is_unreadable(&self, frame: &Frame) -> bool {
        matches!(frame, Frame::Record { record } if record.event.is_unknown_to_v1_13())
            && !self.reads_v1_14_events.load(Ordering::SeqCst)
    }

    /// Sends a frame to the client, leaving out events it cannot read; returns `false` if the
    /// receiver has disconnected.
    fn send(&self, frame: Frame) -> bool {
        if self.is_unreadable(&frame) {
            return true;
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(frame).is_err() {
            // Write failure means the client channel is closed; just decrement the counter
            self.pending.fetch_sub(1, Ordering::SeqCst);
            false
        } else {
            true
        }
    }

    /// For broadcasts: returns `false` if the queue is full and closes the connection so the client reconnects and catches up.
    fn send_bounded(&self, frame: Frame) -> bool {
        if self.pending.load(Ordering::SeqCst) >= CLIENT_QUEUE_CAP {
            tracing::warn!("client 佇列已滿 ({CLIENT_QUEUE_CAP})，中斷連線");
            if let Some(c) = &self.closer {
                c.shutdown();
            }
            return false;
        }
        self.send(frame)
    }
}

impl ClientRx {
    fn note_taken(&self) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn try_iter(&self) -> impl Iterator<Item = Frame> + '_ {
        self.rx.try_iter().inspect(|_| self.note_taken())
    }
}

impl Iterator for ClientRx {
    type Item = Frame;
    fn next(&mut self) -> Option<Frame> {
        let f = self.rx.recv().ok()?;
        self.note_taken();
        Some(f)
    }
}

pub(crate) struct Inner {
    pub(crate) state: State,
    pub(crate) seq: Seq,
    pub(crate) backlog: VecDeque<Record>,
    pub(crate) sessions: HashMap<SessionId, SessionEntry>,
    /// Messages delivered while recipient was busy and thus not nudged (T25); merged into one reminder on `Idle`.
    pub(crate) pending_nudge: HashMap<SessionId, Vec<MsgId>>,
    /// Messages already injected into or read by a session; the unread reminder skips them (T191).
    pub(crate) delivered: HashMap<SessionId, HashSet<MsgId>>,
    /// Task reports that already woke their recipient (T191).
    pub(crate) report_wakes: report_dedupe::ReportWakes,
    /// Duplicate reports kept in the inbox only; `ertangle_wait` does not return them.
    pub(crate) quiet_messages: HashSet<MsgId>,
    /// Sessions where daemon sent auto `/compact` and the turn has not finished yet; removed on turn end to avoid retriggering.
    pub(crate) auto_compacting: HashSet<SessionId>,
    /// Sessions already compacted during their current idle stretch; cleared when a new non-compact turn starts.
    pub(crate) idle_compacted: HashSet<SessionId>,
    /// Earliest `now_ms` at which a failed idle `/compact` send may be retried for a session; cleared on new turn or exit.
    pub(crate) idle_compact_backoff_until: HashMap<SessionId, u64>,
    /// Sessions that already received the mid-turn checkpoint prompt this turn; cleared on `Idle`.
    pub(crate) checkpoint_nudged: HashSet<SessionId>,
    /// Sessions checkpointed mid-turn that should get a resume prompt once auto-compact finishes.
    pub(crate) resume_after_compact: HashSet<SessionId>,
    /// Sessions currently in the middle of a handoff; suppresses task-blocking on old session exit until transfer completes.
    pub(crate) handing_off: HashSet<SessionId>,
    /// Sessions that finished at least one turn since the daemon started (a later limit is not a bad pick).
    pub(crate) turn_completed: HashSet<SessionId>,
    /// Runtime state of automatic code review (T124).
    pub(crate) review: handlers::review::ReviewState,
    pub(crate) waiters: Vec<Waiter>,
    /// Consecutive `BusWait` timeout count per session (reset on message receipt, user prompt, or exit).
    pub(crate) consecutive_wait_timeouts: HashMap<SessionId, u32>,
    /// MCP approval requests waiting for human reply: req id -> decision channel.
    pub(crate) approval_waiters: HashMap<String, Sender<Decision>>,
    /// Pending interactive questions awaiting human answers: question id -> answer channel.
    pub(crate) question_waiters: HashMap<String, Sender<Vec<String>>>,
    /// Cancellable timeouts for pending questions: question id -> cancellation sender.
    pub(crate) question_timers: HashMap<String, Sender<()>>,
    pub(crate) bus_guard: BusGuard,
    /// The last rules that could be read; `None` when there never were any.
    pub(crate) policy: Option<PolicyEngine>,
    /// Where to reread `policy` from; `None` keeps it as given.
    pub(crate) policy_dir: Option<PathBuf>,
    /// Keeps `policy` across restarts, for a start with a broken file.
    pub(crate) policy_backup: Option<PathBuf>,
    /// How long a request waits for a person before it is denied.
    pub(crate) approval_timeout: Duration,
    /// What a person approved with "always", per session (see `ertangle_core::grant_keys`).
    pub(crate) grants: HashMap<SessionId, HashSet<String>>,
    pub(crate) default_cwd: PathBuf,
    pub(crate) clients: Vec<ClientTx>,
    /// Per-session pending prompt queue (including attachment payloads; kept in memory only).
    pub(crate) queues: HashMap<SessionId, VecDeque<QueuedPrompt>>,
}

impl Inner {
    /// `Sleeping` without an agent process: it has to be resumed, not just signalled.
    pub(crate) fn is_dormant(&self, s: &Session) -> bool {
        s.status == SessionStatus::Sleeping && !self.sessions.contains_key(&s.id)
    }

    /// Whether the session runs in another process than `run`, so what `run` reports is outdated.
    fn is_replaced_run(&self, sid: &str, run: &str) -> bool {
        self.sessions.get(sid).is_some_and(|e| e.run != run)
    }

    /// Whether `event` is a live status or the start of a quota wait for a session that was
    /// already stopped: the adapter thread of a killed agent can still deliver one, which would
    /// bring the session back.
    fn is_late_status(&self, event: &Event) -> bool {
        if let Event::SessionLimited {
            session,
            wait: true,
            ..
        } = event
        {
            // The handle is registered before the first event is read, and a kill drops it before
            // it marks the session exited.
            return !self.sessions.contains_key(session);
        }
        let Event::SessionStatus { session, status } = event else {
            return false;
        };
        status.is_live()
            && !self.sessions.contains_key(session)
            && self
                .state
                .sessions
                .get(session)
                .is_some_and(|s| !s.status.is_live())
    }
}

pub(crate) struct WebServerState {
    pub(crate) running: Arc<AtomicBool>,
    pub(crate) addr: String,
}

/// The address a phone can use for a Web server bound to `addr`: a wildcard host is replaced
/// by the Tailscale address, or loopback without one.
fn reachable_web_addr(addr: &str) -> String {
    let Some((host, port)) = addr.rsplit_once(':') else {
        return addr.to_string();
    };
    if !matches!(host, "0.0.0.0" | "[::]" | "::") {
        return addr.to_string();
    }
    let host = detect_tailscale_ip()
        .ok()
        .map_or_else(|| "127.0.0.1".to_string(), |ip| ip.to_string());
    format!("{host}:{port}")
}

#[cfg(test)]
pub(crate) type TestResumer = fn(&Arc<Shared>, &str) -> anyhow::Result<()>;

pub(crate) struct Shared {
    pub(crate) inner: Mutex<Inner>,
    pub(crate) log_tx: Mutex<Sender<LogMsg>>,
    /// Whether the log is currently writable (`false` indicates write failure).
    pub(crate) log_ok: Arc<AtomicBool>,
    /// Set by the log writer when the event log exceeds its rotation threshold.
    pub(crate) log_rotation_due: Arc<AtomicBool>,
    pub(crate) auth_token: Mutex<Option<String>>,
    /// Web syntax highlight requests being parsed right now.
    pub(crate) web_highlights: std::sync::atomic::AtomicUsize,
    /// Generation ID for this daemon startup.
    pub(crate) epoch: String,
    /// Agents already warned about approaching quota (re-warned only after dropping below threshold).
    pub(crate) quota_warned: Mutex<std::collections::HashSet<String>>,
    /// Held while deferred spawns run, so each fires once.
    pub(crate) deferred_run: Mutex<()>,
    /// Sessions already warned about approaching budget (re-warned only after dropping below threshold or raising limit).
    pub(crate) budget_warned: Mutex<std::collections::HashSet<SessionId>>,
    pub(crate) web_server: Mutex<Option<WebServerState>>,
    /// Bumped when the user turns the Web server on or off, ending the retry in progress.
    pub(crate) web_retry: Mutex<u64>,
    /// The local socket once it is being served; taken on the way out, which removes the file.
    pub(crate) own_socket: Mutex<Option<instance::OwnSocket>>,
    /// Remote TCP listener address and token file the daemon actually bound (set once at startup).
    pub(crate) remote_bound: Mutex<(Option<String>, Option<String>)>,
    /// OS keep-awake lock; held for daemon lifetime and released on teardown (`process::exit` skips `Drop`).
    pub(crate) wake_lock: Mutex<power::WakeLock>,
    /// Bounded in-memory history of user `!` / `!!` shell executions and pending `!!` prompt attachments.
    pub(crate) shell_history: Mutex<shell_history::ShellHistory>,
    /// Cross-host forwarding state: rate limiters and hop memory (T152).
    pub(crate) xhost: Mutex<xhost::Runtime>,
    /// Orders [`Shared::publish_remote_workers`] calls.
    pub(crate) remote_workers_publish: Mutex<()>,
    /// `<state dir>/scratch`; `None` until [`Shared::init_scratch`].
    pub(crate) scratch_root: Mutex<Option<std::path::PathBuf>>,
    /// Scratch sessions being spawned or resumed, counted against `scratch_max_sessions`.
    pub(crate) scratch_reserved: Mutex<std::collections::HashSet<SessionId>>,
    /// Held while a dormant session is resumed, so concurrent wakers start one process.
    pub(crate) resume_lock: Mutex<()>,
    /// Stands in for the real resume of a dormant session.
    #[cfg(test)]
    pub(crate) test_resumer: Mutex<Option<TestResumer>>,
}

impl Shared {
    /// [`Shared::restore_with`] with the default log settings, for tests.
    #[cfg(test)]
    fn restore(
        log_file: &Path,
        policy: impl Into<Option<PolicyEngine>>,
        default_cwd: PathBuf,
        auth_token: Option<String>,
    ) -> Result<Arc<Shared>> {
        Self::restore_with(
            log_file,
            policy,
            default_cwd,
            auth_token,
            LogConfig::from_env(),
            false,
        )
    }

    /// Restores state by replaying existing log and constructs `Shared`; sessions still live in the log are marked lost.
    fn restore_with(
        log_file: &Path,
        policy: impl Into<Option<PolicyEngine>>,
        default_cwd: PathBuf,
        auth_token: Option<String>,
        log_cfg: LogConfig,
        restarted: bool,
    ) -> Result<Arc<Shared>> {
        let (mut state, backlog, seq) = replay_log_bounded(log_file, BACKLOG_CAP)?;
        // Snapshots written before they were left out of the log.
        state.listener_warnings.clear();
        let (health_tx, health_rx) = mpsc::channel();
        let (log_tx, log_ok, log_rotation_due) =
            spawn_log_writer(log_file.to_path_buf(), log_cfg, Some(health_tx));
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                state,
                seq,
                backlog,
                sessions: HashMap::new(),
                pending_nudge: HashMap::new(),
                delivered: HashMap::new(),
                report_wakes: HashMap::new(),
                quiet_messages: HashSet::new(),
                auto_compacting: HashSet::new(),
                idle_compacted: HashSet::new(),
                idle_compact_backoff_until: HashMap::new(),
                checkpoint_nudged: HashSet::new(),
                resume_after_compact: HashSet::new(),
                handing_off: HashSet::new(),
                turn_completed: HashSet::new(),
                review: Default::default(),
                waiters: Vec::new(),
                consecutive_wait_timeouts: HashMap::new(),
                approval_waiters: HashMap::new(),
                question_waiters: HashMap::new(),
                question_timers: HashMap::new(),
                bus_guard: BusGuard::default(),
                policy: policy.into(),
                policy_dir: None,
                policy_backup: None,
                approval_timeout: handlers::session::APPROVAL_TIMEOUT,
                grants: HashMap::new(),
                default_cwd,
                clients: Vec::new(),
                queues: HashMap::new(),
            }),
            log_tx: Mutex::new(log_tx),
            log_ok,
            log_rotation_due,
            auth_token: Mutex::new(auth_token),
            epoch: new_id("ep"),
            quota_warned: Default::default(),
            deferred_run: Default::default(),
            budget_warned: Default::default(),
            web_server: Mutex::new(None),
            web_retry: Mutex::new(0),
            own_socket: Mutex::new(None),
            web_highlights: Default::default(),
            remote_bound: Mutex::new((None, None)),
            wake_lock: Mutex::new(power::WakeLock::disabled()),
            shell_history: Mutex::new(shell_history::ShellHistory::default()),
            xhost: Mutex::new(xhost::Runtime::default()),
            remote_workers_publish: Mutex::new(()),
            scratch_root: Mutex::new(None),
            scratch_reserved: Mutex::default(),
            resume_lock: Mutex::new(()),
            #[cfg(test)]
            test_resumer: Mutex::new(None),
        });

        let weak_shared = Arc::downgrade(&shared);
        std::thread::spawn(move || {
            while let Ok(ok) = health_rx.recv() {
                if let Some(sh) = weak_shared.upgrade() {
                    sh.set_log_health(ok);
                } else {
                    break;
                }
            }
        });

        let weak_for_procs = Arc::downgrade(&shared);
        std::thread::spawn(move || {
            while let Some(sh) = weak_for_procs.upgrade() {
                sh.scan_all_bg_procs();
                std::thread::sleep(Duration::from_secs(3));
            }
        });

        // Child processes are no longer managed after restart: converge still-live sessions so state matches the log.
        // Sessions actively running a turn at restart are auto-resumed (`[agent_spawn] auto_resume`), idle
        // resumable ones sleep, and others only get a note.
        let orphans: Vec<Orphan> = {
            // Load config before locking: `default_cwd()` also locks `inner`.
            let cfg = config::Config::load(&config_dir(), &shared.default_cwd());
            let now = ertangle_core::now_millis();
            let inner = lock(&shared.inner);
            inner
                .state
                .sessions
                .values()
                .filter(|s| s.status.is_live())
                .map(|s| {
                    let wanted = restarted || cfg.agent_spawn.auto_resume();
                    let auto = wanted && auto_resume_eligible(s, &inner.state.quotas, now);
                    Orphan {
                        sid: s.id.clone(),
                        is_mid_turn: matches!(
                            s.status,
                            SessionStatus::Busy | SessionStatus::WaitingApproval
                        ),
                        is_resumable: s.native_id.is_some(),
                        sleeps: s.sleeps_through_restart(),
                        auto,
                        is_quota_blocked: wanted
                            && !auto
                            && auto_resume_eligible(s, &Default::default(), now),
                    }
                })
                .collect()
        };
        let mut orphan_ids = HashSet::new();
        let mut to_resume = Vec::new();
        for orphan in orphans {
            // Skipped only because the quota is full: wait for the reset, if it may.
            let waits = orphan.is_quota_blocked && shared.should_wait_for_quota(&orphan.sid);
            let Orphan {
                sid,
                is_resumable: resumable,
                sleeps,
                auto,
                is_mid_turn,
                ..
            } = orphan;
            orphan_ids.insert(sid.clone());
            // Before any status below, which would time the turn up to the restart. Live clients
            // of an older version break on an unknown event, so this may only be emitted here,
            // during restore, before any client connects.
            if is_mid_turn {
                shared.emit(Event::TurnLost {
                    session: sid.clone(),
                });
            }
            // An idle session lost nothing: it sleeps until a message or prompt resumes it.
            if sleeps {
                shared.emit(Event::SessionStatus {
                    session: sid,
                    status: SessionStatus::Sleeping,
                });
                continue;
            }
            if waits {
                // Before `Failed`, which would otherwise file the pending prompts as delivered.
                shared.emit(Event::QuotaWaitStarted {
                    session: sid.clone(),
                });
            }
            shared.emit(Event::SessionStatus {
                session: sid.clone(),
                status: SessionStatus::Failed,
            });
            if waits {
                shared.enter_quota_wait(&sid);
            } else if auto {
                to_resume.push(sid);
            } else {
                shared.block_tasks_for_ended_session(&sid, "failed");
                if resumable {
                    shared.emit(Event::SessionNote {
                        session: sid,
                        note: tr!("daemon 重啟，可用 :resume 接續"),
                    });
                }
            }
        }
        if !to_resume.is_empty() {
            let sh = shared.clone();
            std::thread::spawn(move || {
                // Wait for the socket to start listening so the agent's MCP subprocess can connect.
                std::thread::sleep(Duration::from_secs(1));
                for sid in to_resume {
                    auto_resume_orphan(&sh, &sid);
                }
            });
        }
        // In-memory `QueuedPrompt`s are gone on daemon restart; clear stale queue state left in the old log.
        let stale_queues: Vec<SessionId> = {
            let inner = lock(&shared.inner);
            inner.state.queues.keys().cloned().collect()
        };
        for sid in stale_queues {
            shared.emit(Event::QueueChanged {
                session: sid,
                items: Vec::new(),
            });
        }
        shared.prune_ended_sessions(now_millis(), &orphan_ids);
        shared.spawn_sweeper();
        shared.spawn_idle_compact_sweeper();
        shared.spawn_deferred_runner();
        Ok(shared)
    }

    /// Probes local authentication status for all installed agents and emits [`Event::AuthUpdated`]
    /// only when state or detail changed.
    pub(crate) fn refresh_auth_statuses(&self) {
        let probed = ertangle_adapter::auth::probe_all_installed();
        let mut inner = lock(&self.inner);
        for auth in probed {
            let changed = inner
                .state
                .auth_statuses
                .get(&auth.agent)
                .is_none_or(|prev| prev.state != auth.state || prev.detail != auth.detail);
            if changed {
                self.emit_locked(&mut inner, Event::AuthUpdated { auth });
            }
        }
    }

    /// Whether another still-running session is using this working directory (e.g. old and new sessions sharing a worktree after handoff).
    /// Labels of other unremoved sessions (regardless of status) sharing the same worktree as `s`.
    pub(crate) fn cwd_shared_with(&self, s: &Session) -> Vec<String> {
        lock(&self.inner)
            .state
            .sessions
            .values()
            .filter(|o| o.id != s.id && o.cwd == s.cwd)
            .map(|o| o.label.clone())
            .collect()
    }

    /// Another session that is live, or waits to be resumed, in the same directory.
    pub(crate) fn cwd_in_use_by_other(&self, s: &Session) -> Option<String> {
        lock(&self.inner)
            .state
            .sessions
            .values()
            .find(|o| {
                o.id != s.id && o.cwd == s.cwd && (o.status.is_live() || o.quota_wait.is_some())
            })
            .map(|o| o.label.clone())
    }

    /// Like [`Self::cwd_in_use_by_other`], ignoring dormant sessions, which have no process.
    pub(crate) fn cwd_running_by_other(&self, s: &Session) -> Option<String> {
        let inner = lock(&self.inner);
        inner
            .state
            .sessions
            .values()
            .find(|o| o.id != s.id && o.cwd == s.cwd && o.status.is_live() && !inner.is_dormant(o))
            .map(|o| o.label.clone())
    }

    pub(crate) fn set_log_health(&self, ok: bool) {
        let mut inner = lock(&self.inner);
        if inner.state.log_ok == ok {
            return;
        }
        inner.state.log_ok = ok;
        let snap = inner.state.clone();
        let frame = Frame::Snapshot {
            state: Box::new(snap),
        };
        inner.clients.retain(|c| c.send_bounded(frame.clone()));
    }

    /// Broadcasts an event: updates state, writes log (masking secrets first), and pushes to all clients.
    pub(crate) fn emit(&self, event: Event) {
        let mut inner = lock(&self.inner);
        self.emit_locked(&mut inner, event);
    }

    /// Advances a session's persisted inbox cursor (no-op if unchanged).
    /// Callers already holding the `inner` lock pass it in to avoid deadlock.
    pub(crate) fn advance_inbox_cursor(&self, inner: &mut Inner, session: &SessionId, msg: &str) {
        if inner.state.inbox_cursors.get(session).map(String::as_str) == Some(msg) {
            return;
        }
        self.emit_locked(
            inner,
            Event::InboxRead {
                session: session.clone(),
                msg: msg.to_string(),
            },
        );
    }

    /// Advances the inbox cursor after a filtered `ertangle_wait` took `msg`, but only
    /// when `msg` is the oldest unread message. Otherwise earlier unread messages
    /// (e.g. from other senders) would be silently marked as read; `msg` then stays
    /// unread instead, which is safer than losing the others.
    pub(crate) fn advance_inbox_cursor_if_oldest(
        &self,
        inner: &mut Inner,
        session: &SessionId,
        msg: &str,
    ) {
        let after = inner.state.inbox_cursors.get(session).cloned();
        let oldest_unread = inner.state.inbox_for(session, after.as_deref());
        if oldest_unread.first().is_some_and(|m| m.id == msg) {
            self.advance_inbox_cursor(inner, session, msg);
        }
    }

    /// `emit` for callers that already hold the `inner` lock.
    pub(crate) fn emit_locked(&self, inner: &mut Inner, event: Event) {
        inner.seq += 1;
        let rec = Record {
            seq: inner.seq,
            ts: now_millis(),
            event,
        };
        if let Event::TaskChanged { task } = &rec.event {
            if let Some(prev) = inner.state.tasks.get(&task.id) {
                report_dedupe::on_task_changed(&mut inner.report_wakes, prev, task);
            }
        }
        inner.state.apply(&rec);

        match &rec.event {
            Event::QuestionResolved { id, .. } => {
                inner.question_timers.remove(id);
            }
            Event::SessionExited { session, .. } | Event::SessionRemoved { session } => {
                inner.consecutive_wait_timeouts.remove(session);
                inner.grants.remove(session);
                let q_ids: Vec<String> = inner
                    .state
                    .pending_questions
                    .values()
                    .filter(|q| &q.session == session)
                    .map(|q| q.id.clone())
                    .collect();
                for q_id in q_ids {
                    inner.question_timers.remove(&q_id);
                }
            }
            _ => {}
        }

        // Serialization, masking, and file writes all happen in the log writer thread; send under lock so order matches `seq`.
        // What a scratch session said and did stays in memory only.
        if !scratch::is_scratch_content(&inner.state, &rec.event) {
            let _ = lock(&self.log_tx).send(LogMsg::Rec(Box::new(rec.clone())));
        }
        if self.log_rotation_due.swap(false, Ordering::AcqRel) {
            // Still under `inner`: the snapshot's seq equals the last queued record's seq.
            // Ignore send failure: writer thread is gone (shutdown), nothing to rotate.
            let _ =
                lock(&self.log_tx).send(LogMsg::Rotate(Box::new(scratch::loggable(&inner.state))));
        }

        inner.backlog.push_back(rec.clone());
        while inner.backlog.len() > BACKLOG_CAP {
            inner.backlog.pop_front();
        }

        let finished_turn = match &rec.event {
            Event::SessionStatus {
                session,
                status: SessionStatus::Idle,
            } => Some(session.clone()),
            _ => None,
        };
        let frame = Frame::Record {
            record: Box::new(rec),
        };
        inner.clients.retain(|c| c.send_bounded(frame.clone()));

        if let Some(session) = finished_turn {
            clear_auto_resumed_note(self, inner, session);
        }
    }

    /// [`Self::ingest_from`] for an event that is not tied to a process.
    #[cfg(test)]
    pub(crate) fn ingest(self: &Arc<Self>, sid: &SessionId, ev: AgentEvent) {
        self.ingest_from(sid, None, ev);
    }

    /// Translates adapter events into core events, settling approval requests by rule first.
    /// `run` is the process that reports, as in [`SessionEntry::run`].
    pub(crate) fn ingest_from(
        self: &Arc<Self>,
        sid: &SessionId,
        run: Option<&str>,
        ev: AgentEvent,
    ) {
        if let AgentEvent::Permission(ref p) = ev {
            let ruling = self.auto_decision(sid, p);
            let ctl = lock(&self.inner).sessions.get(sid).map(|e| e.ctl.clone());
            if let Some((ruling, ctl)) = ruling.zip(ctl) {
                if ctl.resolve_permission(&p.req, ruling.decision).is_ok() {
                    self.emit_ruling(sid, &p.req, &ruling);
                    return;
                }
            }
        }

        let event = match ev {
            AgentEvent::Status(s) => Event::SessionStatus {
                session: sid.clone(),
                status: s,
            },
            AgentEvent::Output(t) => Event::Output {
                session: sid.clone(),
                text: t,
            },
            AgentEvent::OutputAppend(t) => Event::OutputAppend {
                session: sid.clone(),
                text: t,
            },
            AgentEvent::ToolCall {
                name,
                input,
                ok,
                output,
            } => Event::ToolCall {
                session: sid.clone(),
                name,
                input,
                ok,
                output,
            },
            AgentEvent::Permission(p) => return self.request_approval(p),
            AgentEvent::Question(q) => {
                let sh = self.clone();
                let q_id = q.id.clone();
                let sid_c = sid.clone();
                let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
                lock(&self.inner)
                    .question_timers
                    .insert(q_id.clone(), cancel_tx);
                std::thread::spawn(move || {
                    match cancel_rx.recv_timeout(std::time::Duration::from_secs(300)) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            let is_pending = {
                                let mut inner = lock(&sh.inner);
                                inner.question_timers.remove(&q_id);
                                inner.state.pending_questions.contains_key(&q_id)
                            };
                            if is_pending {
                                if let Some((_sid, ctl)) = sh.control(&sid_c) {
                                    let _ = ctl.resolve_question(&q_id, &[]);
                                }
                                sh.emit(Event::QuestionResolved {
                                    session: sid_c,
                                    id: q_id,
                                    answers: Vec::new(),
                                });
                            }
                        }
                        _ => {
                            // Cancelled by question resolution or session exit - thread terminates immediately.
                        }
                    }
                });
                Event::QuestionRequested { question: q }
            }
            AgentEvent::Cost(c) => Event::Cost {
                session: sid.clone(),
                cost: c,
            },
            AgentEvent::Model(m) => Event::SessionModel {
                session: sid.clone(),
                model: m,
            },
            AgentEvent::Commands(reported) => Event::SessionCommands {
                session: sid.clone(),
                commands: reported.iter().map(|c| c.name.clone()).collect(),
                details: reported.into_iter().filter(|c| c.is_described()).collect(),
            },
            AgentEvent::NativeId(native_id) => Event::SessionNativeId {
                session: sid.clone(),
                native_id,
            },
            AgentEvent::Title(title) => match self.agent_title(sid, &title) {
                Some(event) => event,
                None => return,
            },
            AgentEvent::PromptSuggestion(text) => match self.agent_suggestion(sid, &text) {
                Some(event) => event,
                None => return,
            },
            AgentEvent::Context { used, window } => Event::SessionContext {
                session: sid.clone(),
                used,
                window,
            },
            AgentEvent::Quota(quota) => Event::QuotaUpdated { quota },
            AgentEvent::Limited(detail) => Event::SessionLimited {
                session: sid.clone(),
                detail,
                wait: self.should_wait_for_quota(sid),
            },
            AgentEvent::Note(note) => Event::SessionNote {
                session: sid.clone(),
                note,
            },
            AgentEvent::Exited(code) => Event::SessionExited {
                session: sid.clone(),
                code,
            },
            // Agents echo every message they take; only one that ends a pending prompt is logged.
            AgentEvent::PromptTaken { text, new_turn } => {
                let ends_pending = lock(&self.inner)
                    .state
                    .pending_prompts
                    .get(sid)
                    .is_some_and(|list| list.iter().any(|p| p.matches(&text)));
                if !ends_pending {
                    return;
                }
                Event::PromptDelivered {
                    session: sid.clone(),
                    text,
                    new_turn,
                }
            }
        };
        if self.is_from_stopped_agent(sid, &event) {
            return;
        }
        let starts_wait = matches!(event, Event::SessionLimited { wait: true, .. });
        let is_limited = matches!(event, Event::SessionLimited { wait: false, .. });
        let exited = matches!(event, Event::SessionExited { .. });
        let is_cost = matches!(event, Event::Cost { .. });
        let is_context = matches!(event, Event::SessionContext { .. });
        let became_busy = matches!(
            event,
            Event::SessionStatus {
                status: SessionStatus::Busy,
                ..
            }
        );
        let became_idle = matches!(
            event,
            Event::SessionStatus {
                status: SessionStatus::Idle,
                ..
            }
        );
        let end_reason = match &event {
            Event::SessionExited { .. } => Some("exited"),
            Event::SessionLimited { .. } => Some("limited"),
            Event::SessionStatus {
                status: SessionStatus::Exited,
                ..
            } => Some("exited"),
            Event::SessionStatus {
                status: SessionStatus::Failed,
                ..
            } => Some("failed"),
            _ => None,
        };
        let limit_detail = match &event {
            Event::SessionLimited { detail, .. } => Some(detail.clone()),
            _ => None,
        };
        if became_busy {
            let mut inner = lock(&self.inner);
            if !inner.auto_compacting.contains(sid) {
                inner.idle_compacted.remove(sid);
                inner.idle_compact_backoff_until.remove(sid);
            }
        }
        if became_idle {
            let mut inner = lock(&self.inner);
            if inner
                .state
                .sessions
                .get(sid)
                .is_some_and(|s| s.status == SessionStatus::Busy)
            {
                inner.turn_completed.insert(sid.clone());
            }
        }
        let watch = matches!(
            event,
            Event::QuotaUpdated { .. } | Event::SessionLimited { .. }
        )
        .then(|| event.clone());
        {
            let mut inner = lock(&self.inner);
            // Checked under the lock that emits, so a kill or a resume cannot slip in between.
            if inner.is_late_status(&event)
                || run.is_some_and(|run| inner.is_replaced_run(sid, run))
            {
                return;
            }
            self.emit_locked(&mut inner, event);
            if exited {
                // Under the same lock: a resume may register its new process right after.
                inner.sessions.remove(sid);
                inner.pending_nudge.remove(sid);
            }
        }
        if became_idle || end_reason.is_some() {
            self.recheck_merged_branch(sid);
        }
        if starts_wait {
            self.forget_turn_state(sid);
            self.enter_quota_wait(sid);
            return;
        }
        if is_limited {
            self.note_resume_gave_up(sid);
        }
        if is_cost {
            self.check_budget(sid);
        }
        if is_context {
            self.checkpoint_if_needed(sid);
        }
        if let Some(ev) = watch {
            self.react_to_quota(&ev);
        }
        if let Some(reason) = end_reason {
            self.forget_turn_state(sid);
            self.clear_queue_for_ended(sid, false);
            match &limit_detail {
                Some(detail) => self.block_tasks_for_limited_session(sid, detail),
                None => self.block_tasks_for_ended_session(sid, reason),
            }
            handlers::review::on_reviewer_ended(self, sid, reason);
        } else if became_idle {
            self.scan_bg_procs_for_session(sid);
            // A new turn may be checkpointed again; the nudge's own turn ends here and compact runs below.
            lock(&self.inner).checkpoint_nudged.remove(sid);
            // Compact first when context is nearly full (queued prompts wait until compact finishes).
            if self.auto_compact_if_needed(sid) {
                return;
            }
            // User-queued prompts are explicit instructions; send first. Only nudge unread messages if queue sent nothing (T25).
            if !self.flush_queue_if_idle(sid)
                && !handlers::review::maybe_archive_ephemeral_reviewer(self, sid)
            {
                handlers::review::on_turn_with_diff(self, sid);
                self.nudge_unread_if_idle(sid);
            }
        }
    }

    /// Drops what was tracked for the turn or process that just ended.
    ///
    /// Unread messages are still announced after a failed turn or a quota wait, so `pending_nudge` goes
    /// only when the process exits.
    fn forget_turn_state(&self, sid: &SessionId) {
        let mut inner = lock(&self.inner);
        inner.auto_compacting.remove(sid);
        inner.idle_compacted.remove(sid);
        inner.idle_compact_backoff_until.remove(sid);
        inner.checkpoint_nudged.remove(sid);
        inner.resume_after_compact.remove(sid);
    }

    /// When a session returns to `Idle` and has queued prompts, pops and sends the first one (one at a time).
    /// Returns whether a prompt was actually sent.
    pub(crate) fn flush_queue_if_idle(self: &Arc<Self>, sid: &SessionId) -> bool {
        let popped = {
            let mut inner = lock(&self.inner);
            let is_idle = inner
                .state
                .sessions
                .get(sid)
                .is_some_and(|s| s.status == SessionStatus::Idle && !s.over_budget);
            // When over budget (T17), keep queue without sending; re-triggered by `handle_budget` after raising the limit.
            if !is_idle {
                return false;
            }
            let item = inner.queues.get_mut(sid).and_then(|q| q.pop_front());
            if inner.queues.get(sid).is_some_and(|q| q.is_empty()) {
                inner.queues.remove(sid);
            }
            item
        };
        let Some(item) = popped else {
            return false;
        };
        match handlers::session::send_prompt_sent_at(
            self,
            sid,
            &item.text,
            &item.attachments,
            item.from.as_deref(),
            item.sent_ms,
        ) {
            Ok(()) => {
                let items: Vec<String> = {
                    let inner = lock(&self.inner);
                    inner
                        .queues
                        .get(sid)
                        .map(|q| q.iter().map(|p| p.raw_text.clone()).collect())
                        .unwrap_or_default()
                };
                self.emit(Event::QueueChanged {
                    session: sid.clone(),
                    items,
                });
                true
            }
            Err(e) => {
                {
                    let mut inner = lock(&self.inner);
                    inner
                        .queues
                        .entry(sid.clone())
                        .or_default()
                        .push_front(item);
                }
                self.emit(Event::SessionNote {
                    session: sid.clone(),
                    note: tr!("排隊 prompt 送出失敗：{e}", e = e),
                });
                false
            }
        }
    }

    /// Clears the pending queue when a session ends or is removed, and broadcasts `QueueChanged` (with exit note).
    pub(crate) fn clear_queue_for_ended(&self, sid: &SessionId, is_removed: bool) {
        let (dropped, had_state) = {
            let mut inner = lock(&self.inner);
            let dropped = inner.queues.remove(sid).map_or(0, |q| q.len());
            let had_state = inner.state.queues.contains_key(sid);
            (dropped, had_state)
        };
        if dropped == 0 && !had_state {
            return;
        }
        self.emit(Event::QueueChanged {
            session: sid.clone(),
            items: Vec::new(),
        });
        if !is_removed && dropped > 0 {
            self.emit(Event::SessionNote {
                session: sid.clone(),
                note: tr!(
                    "session 已結束，丟棄 {dropped} 則排隊 prompt",
                    dropped = dropped
                ),
            });
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn log_healthy(&self) -> bool {
        self.log_ok.load(Ordering::SeqCst)
    }

    /// Waits for the log writer thread to flush all currently queued events.
    ///
    /// If the flushed writes crossed the rotation threshold, also rotates (with an
    /// exact-`seq` snapshot) and flushes again, so bursts rotate deterministically.
    fn flush_log(&self) {
        if !self.flush_log_once() || !self.log_rotation_due.swap(false, Ordering::AcqRel) {
            return;
        }
        {
            let inner = lock(&self.inner);
            // Send under `inner` so no `Rec` can be queued between the snapshot and the rotation.
            // Ignore send failure: writer thread is gone (shutdown), nothing to rotate.
            let _ =
                lock(&self.log_tx).send(LogMsg::Rotate(Box::new(scratch::loggable(&inner.state))));
        }
        self.flush_log_once();
    }

    /// Sends one `Flush` and waits (bounded) for the writer to acknowledge it.
    fn flush_log_once(&self) -> bool {
        let (tx, rx) = mpsc::channel();
        if lock(&self.log_tx).send(LogMsg::Flush(tx)).is_err() {
            return false;
        }
        rx.recv_timeout(Duration::from_secs(5)).is_ok()
    }

    pub(crate) fn snapshot(&self) -> State {
        let mut st = lock(&self.inner).state.clone();
        st.log_ok = self.log_ok.load(Ordering::SeqCst);
        st
    }

    /// Like [`Shared::snapshot`] but without session transcripts (for `Request::StateSummary`).
    pub(crate) fn state_summary(&self) -> State {
        let mut st = lock(&self.inner).state.clone_without_transcripts();
        st.log_ok = self.log_ok.load(Ordering::SeqCst);
        st
    }

    pub(crate) fn default_cwd(&self) -> PathBuf {
        lock(&self.inner).default_cwd.clone()
    }

    pub(crate) fn auth_token(&self) -> Option<String> {
        lock(&self.auth_token).clone()
    }

    /// Authenticates a `Request::Hello` token against the daemon's shared `auth_token`. Paired
    /// hosts never use it: they prove their pinned key over Noise (`authenticate_noise`).
    pub(crate) fn authenticate_hello(&self, given: Option<&str>) -> AuthResult {
        let shared_ok = lock(&self.auth_token)
            .as_deref()
            .is_some_and(|expected| token_matches(given, expected));
        if shared_ok {
            AuthResult::SharedToken
        } else {
            AuthResult::Rejected { revoked_host: None }
        }
    }

    pub(crate) fn ensure_auth_token(&self) -> Result<String> {
        let mut tok_guard = lock(&self.auth_token);
        if let Some(t) = tok_guard.as_ref() {
            return Ok(t.clone());
        }
        let tok = crate::server::get_or_create_default_token()?;
        *tok_guard = Some(tok.clone());
        Ok(tok)
    }

    /// Endpoints currently bound, for `Request::RemoteInfo`.
    pub(crate) fn remote_info(&self) -> ertangle_protocol::RemoteInfo {
        let (listen, token_file) = lock(&self.remote_bound).clone();
        let web = lock(&self.web_server)
            .as_ref()
            .filter(|s| s.running.load(Ordering::Relaxed))
            .map(|s| s.addr.clone());
        ertangle_protocol::RemoteInfo {
            listen,
            web,
            token_file,
        }
    }

    pub(crate) fn web_info(&self) -> String {
        let web_lock = lock(&self.web_server);
        if let Some(state) = web_lock.as_ref() {
            if state.running.load(Ordering::Relaxed) {
                return format!("http://{}/", state.addr);
            }
        }
        "off".to_string()
    }

    /// A one-time pairing URL for the running Web server (T176). It carries a secret.
    pub(crate) fn web_pair_link(&self) -> Result<String> {
        let addr = {
            let web_lock = lock(&self.web_server);
            web_lock
                .as_ref()
                .filter(|s| s.running.load(Ordering::Relaxed))
                .map(|s| s.addr.clone())
        };
        let Some(addr) = addr else {
            anyhow::bail!(tr!("Web 版未在執行，請先執行 :web on"));
        };
        let addr = reachable_web_addr(&addr);
        let secret = self.issue_web_pair_secret()?;
        Ok(format!("http://{addr}/#pair={secret}"))
    }

    pub(crate) fn stop_web(&self) -> bool {
        let mut web_lock = lock(&self.web_server);
        if let Some(state) = web_lock.take() {
            state.running.store(false, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub(crate) fn start_web(
        self: &Arc<Self>,
        addr_spec: &str,
        insecure_public: bool,
    ) -> Result<String> {
        let (resolved, _) = crate::server::resolve_web_addr(addr_spec)?;
        let token = self.ensure_auth_token().ok();
        crate::server::validate_listen(&resolved, token.is_some(), insecure_public)?;

        let mut web_lock = lock(&self.web_server);
        if let Some(state) = web_lock.as_ref() {
            if state.running.load(Ordering::Relaxed) && state.addr == resolved {
                return Ok(format!("http://{resolved}/"));
            }
            state.running.store(false, Ordering::Relaxed);
        }

        let running = Arc::new(AtomicBool::new(true));
        crate::web::start_web_server(self.clone(), &resolved, running.clone())?;
        *web_lock = Some(WebServerState {
            running,
            addr: resolved.clone(),
        });
        tracing::info!("ertangle Web 版已啟動：http://{resolved}");
        Ok(format!("http://{resolved}/"))
    }

    /// Shuts down: terminates all agent child processes, removes the socket, and exits.
    pub(crate) fn shutdown(self: &Arc<Self>) {
        self.teardown();
        std::process::exit(0);
    }

    /// Restarts: same teardown as `shutdown`, then `exec`s into the new daemon binary (preserving PID).
    /// The new daemon receives `ERTANGLE_RESTARTED=1` and automatically resumes running sessions on startup.
    pub(crate) fn restart(self: &Arc<Self>) {
        instance::mark_restarting(&state_dir());
        self.teardown();
        let exe = match current_exe_path() {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("重啟失敗：找不到執行檔 ({e})");
                instance::take_restart(&state_dir());
                std::process::exit(1);
            }
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(std::env::args_os().skip(1))
            .env(RESTARTED_ENV, "1");
        apply_daemon_malloc_env(&mut cmd);
        let err = cmd.exec();
        tracing::error!("重啟失敗：exec {} 錯誤 ({err})", exe.display());
        instance::take_restart(&state_dir());
        std::process::exit(1);
    }

    /// Terminates all agent child processes, flushes logs, and removes our socket.
    fn teardown(self: &Arc<Self>) {
        self.stop_web();
        lock(&self.wake_lock).release();
        let ctls: Vec<Arc<dyn AgentControl>> = {
            let mut inner = lock(&self.inner);
            inner.sessions.drain().map(|(_, e)| e.ctl).collect()
        };
        for ctl in ctls {
            let _ = ctl.kill();
        }
        self.flush_log();
        // Removes the socket file if it is still ours.
        lock(&self.own_socket).take();
    }

    pub(crate) fn resolve_session(&self, id_or_label: &str) -> SessionId {
        lock(&self.inner)
            .state
            .resolve_session_id(id_or_label)
            .unwrap_or_else(|| id_or_label.to_string())
    }

    pub(crate) fn control(&self, id_or_label: &str) -> Option<(SessionId, Arc<dyn AgentControl>)> {
        let inner = lock(&self.inner);
        let sid = inner
            .state
            .resolve_session_id(id_or_label)
            .unwrap_or_else(|| id_or_label.to_string());
        inner.sessions.get(&sid).map(|e| (sid, e.ctl.clone()))
    }

    /// Whether the session is `Sleeping` with no agent process, as a daemon restart leaves idle ones.
    pub(crate) fn is_dormant(&self, sid: &str) -> bool {
        let inner = lock(&self.inner);
        inner
            .state
            .sessions
            .get(sid)
            .is_some_and(|s| inner.is_dormant(s))
    }

    /// Resumes a dormant session's native conversation; does nothing for any other session.
    /// A failure ends the session, as a failed auto-resume does.
    pub(crate) fn wake_dormant(self: &Arc<Self>, sid: &str) -> anyhow::Result<()> {
        if !self.is_dormant(sid) {
            return Ok(());
        }
        let _guard = lock(&self.resume_lock);
        if !self.is_dormant(sid) {
            return Ok(());
        }
        let result = self.resume_dormant(sid);
        if let Err(e) = &result {
            self.emit(Event::SessionStatus {
                session: sid.to_string(),
                status: SessionStatus::Failed,
            });
            self.block_tasks_for_ended_session(sid, "failed");
            self.emit(Event::SessionNote {
                session: sid.to_string(),
                note: tr!("喚醒時接續失敗：{e}", e = e),
            });
        }
        result
    }

    fn resume_dormant(self: &Arc<Self>, sid: &str) -> anyhow::Result<()> {
        #[cfg(test)]
        {
            let hook = *lock(&self.test_resumer);
            if let Some(hook) = hook {
                return hook(self, sid);
            }
        }
        // The caller (`wake_dormant`) holds `resume_lock`.
        let resumed = handlers::session::resume_session_locked(
            self,
            sid,
            None,
            None,
            ertangle_core::ResumeKind::Manual,
        )?;
        self.deliver_resumed(resumed);
        Ok(())
    }

    /// If the session is `Sleeping`, wakes it automatically before sending input.
    pub(crate) fn wake_if_sleeping(&self, sid: &SessionId, ctl: &Arc<dyn AgentControl>) {
        let is_sleeping = lock(&self.inner)
            .state
            .sessions
            .get(sid)
            .is_some_and(|s| s.status == SessionStatus::Sleeping);
        if is_sleeping && ctl.wake().is_ok() {
            self.emit(Event::SessionStatus {
                session: sid.clone(),
                status: SessionStatus::Idle,
            });
        }
    }

    /// Probes descendant background processes for a single session and emits `Event::SessionBgProcs` on change.
    pub(crate) fn scan_bg_procs_for_session(&self, sid: &SessionId) {
        let (root_pid, is_busy, old_procs) = {
            let mut inner = lock(&self.inner);
            let Some(s) = inner.state.sessions.get(sid) else {
                return;
            };
            if !s.status.is_live() {
                // Ended before the list was cleared on end (an older state): nothing to scan.
                if !s.bg_procs.is_empty() {
                    let session = sid.clone();
                    self.emit_locked(
                        &mut inner,
                        Event::SessionBgProcs {
                            session,
                            procs: Vec::new(),
                        },
                    );
                }
                return;
            }
            let is_busy = s.status == SessionStatus::Busy;
            let old_procs = s.bg_procs.clone();
            let root_pid = inner.sessions.get(sid).and_then(|e| e.ctl.pid());
            (root_pid, is_busy, old_procs)
        };

        let Some(pid) = root_pid else {
            return;
        };

        let new_procs = procs::scan_session_procs(pid, is_busy);
        if new_procs != old_procs {
            self.emit(Event::SessionBgProcs {
                session: sid.clone(),
                procs: new_procs,
            });
        }
    }

    /// Probes descendant background processes for all active sessions.
    pub(crate) fn scan_all_bg_procs(&self) {
        let live_sids: Vec<SessionId> = {
            let inner = lock(&self.inner);
            inner
                .state
                .sessions
                .iter()
                .filter(|(_, s)| s.status.is_live() || !s.bg_procs.is_empty())
                .map(|(sid, _)| sid.clone())
                .collect()
        };
        for sid in live_sids {
            self.scan_bg_procs_for_session(&sid);
        }
    }

    // -----------------------------------------------------------------------
    // Request handling
    // -----------------------------------------------------------------------

    fn handle(self: &Arc<Self>, reply: &ClientTx, req: Request) {
        handlers::dispatch(self, reply, req);
    }
}

/// Outcome of authenticating a `Request::Hello` token (T157).
pub(crate) enum AuthResult {
    /// Matched the daemon's shared auth token.
    SharedToken,
    /// A paired, non-revoked host that proved its pinned key over `Noise_IKpsk2`.
    Peer { host: String },
    /// Authentication failed; `revoked_host` is `Some` when the token belonged to a revoked peer.
    Rejected { revoked_host: Option<String> },
}

#[cfg(test)]
mod tests;

/// A session that was still live when the previous daemon stopped.
struct Orphan {
    is_mid_turn: bool,
    sid: SessionId,
    is_resumable: bool,
    sleeps: bool,
    auto: bool,
    is_quota_blocked: bool,
}

/// Prompt sent to agents when auto-resumed after a daemon restart (in English to save tokens).
pub(crate) const AUTO_RESUME_PROMPT: &str = "The ertangle daemon restarted and interrupted your turn. Your work so far is intact in your working directory. Recover context with `git status` / `git diff` instead of re-exploring the repository, then continue the task you were working on and report as instructed.";

/// Attempts to auto-resume an orphaned session after daemon restart; on failure, blocks its `Doing` tasks.
pub(crate) fn auto_resume_orphan(shared: &Arc<Shared>, sid: &str) {
    let prompt = Some(AUTO_RESUME_PROMPT.to_string());
    let note = match handlers::session::resume_session(
        shared,
        sid,
        prompt,
        Some(ertangle_core::PROMPT_FROM_ERTANGLE.to_string()),
    ) {
        Ok(_) => auto_resumed_note(),
        Err(e) => {
            shared.block_tasks_for_ended_session(sid, "failed");
            tr!("daemon 重啟後自動接續失敗：{e}", e = e)
        }
    };
    shared.emit(Event::SessionNote {
        session: sid.to_string(),
        note,
    });
}

/// Note left on a session after auto-resume; seeing it on the next restart means no progress was made since the last resume.
pub(crate) fn auto_resumed_note() -> String {
    tr!("daemon 重啟，已自動接續")
}

/// Clears the "auto-resumed" note once the resumed session finishes a turn.
///
/// The note guards against resume loops when the daemon keeps crashing, so it must only
/// mean "no progress since the last auto-resume". Leaving it in place after the session
/// went idle blocked every later restart from auto-resuming that session.
fn clear_auto_resumed_note(shared: &Shared, inner: &mut Inner, session: SessionId) {
    let has_note = inner
        .state
        .sessions
        .get(&session)
        .and_then(|s| s.status_note.as_deref())
        == Some(auto_resumed_note().as_str());
    if has_note {
        shared.emit_locked(
            inner,
            Event::SessionNote {
                session,
                note: String::new(),
            },
        );
    }
}

/// Whether this session should auto-resume on restart: running a turn, has a native conversation ID, agent quota is not full,
/// and made progress since the last auto-resume (prevents infinite resume loops on repeated daemon crashes).
/// Env var set by the old daemon for the new daemon on restart.
const RESTARTED_ENV: &str = "ERTANGLE_RESTARTED";

/// Env var set for a daemon or update started by a TUI, see [`detach_if_requested`]. Not a flag, because a restart passes the
/// arguments on and an older binary would reject one it does not know.
pub(crate) const DETACH_ENV: &str = "ERTANGLE_DETACH";

/// Leaves the terminal of the TUI that started this daemon or update, so that closing it does not
/// end this process. Does nothing when started by hand. Call it before starting any thread.
pub fn detach_if_requested() {
    let requested = std::env::var_os(DETACH_ENV).is_some();
    // Agents inherit the environment and may start daemons of their own.
    std::env::remove_var(DETACH_ENV);
    // v1.16 and older did not ask for it, but gave the daemons they started no stdin.
    let restarted = std::env::var_os(RESTARTED_ENV).is_some()
        && !std::io::IsTerminal::is_terminal(&std::io::stdin());
    if requested || restarted {
        // The only error is that this process already leads its session or process group.
        let _ = nix::unistd::setsid();
    }
}

/// Whether this daemon was started by a restart. Removes the variable, so that agents do not
/// pass it on to daemons of their own. Call it after [`detach_if_requested`] and before starting
/// any thread.
pub(crate) fn take_restarted_env() -> bool {
    let restarted = std::env::var_os(RESTARTED_ENV).is_some();
    std::env::remove_var(RESTARTED_ENV);
    restarted
}

/// Path to our own executable; strips the ` (deleted)` suffix after binary replacement (upgrade) so child processes
/// (agent MCP servers, background daemon) can still locate the new binary.
pub fn current_exe_path() -> std::io::Result<std::path::PathBuf> {
    std::env::current_exe().map(|p| strip_deleted_suffix(&p))
}

/// On Linux, `current_exe()` carries a ` (deleted)` suffix after binary replacement; strip it to locate the new binary.
fn strip_deleted_suffix(p: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    const SUFFIX: &[u8] = b" (deleted)";
    let bytes = p.as_os_str().as_bytes();
    match bytes.strip_suffix(SUFFIX) {
        Some(rest) => std::path::PathBuf::from(std::ffi::OsString::from_vec(rest.to_vec())),
        None => p.to_path_buf(),
    }
}

pub(crate) fn auto_resume_eligible(
    s: &Session,
    quotas: &std::collections::BTreeMap<String, ertangle_core::Quota>,
    now_ms: u64,
) -> bool {
    matches!(
        s.status,
        SessionStatus::Busy | SessionStatus::WaitingApproval | SessionStatus::Starting
    ) && s.native_id.is_some()
        && !quotas
            .get(s.kind.id())
            .is_some_and(|q| q.is_reached_for(s.model.as_deref(), now_ms))
        && s.status_note.as_deref() != Some(auto_resumed_note().as_str())
}
