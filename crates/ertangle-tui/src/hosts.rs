//! Multi-host connection management and request routing.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use ertangle_core::SessionId;
use ertangle_daemon::config::HostCfg;
use ertangle_daemon::{Client, ConnStream};
use ertangle_protocol::{Frame, Request};
use tr::tr;

use crate::app::App;

/// Host name used for the local daemon connection.
pub(crate) const LOCAL_HOST: &str = "local";

/// Host connection state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostStatus {
    Connected,
    Reconnecting(String),
    Disconnected,
}

/// Asynchronous events from each host.
pub(crate) enum HostEvent {
    Frame {
        host: String,
        frame: Frame,
    },
    /// The connection dropped; the thread is reconnecting.
    Disconnected {
        host: String,
    },
    Reconnected {
        host: String,
        writer: ConnStream,
    },
    /// A connection attempt failed; the next one starts after `retry_in`.
    ConnectFailed {
        host: String,
        error: String,
        retry_in: Duration,
    },
    /// The thread went idle after a manual disconnect.
    Stopped {
        host: String,
    },
}

impl std::fmt::Debug for HostEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostEvent::Frame { host, frame } => f
                .debug_struct("HostEvent::Frame")
                .field("host", host)
                .field("frame", frame)
                .finish(),
            HostEvent::Disconnected { host } => f
                .debug_struct("HostEvent::Disconnected")
                .field("host", host)
                .finish(),
            HostEvent::Reconnected { host, .. } => f
                .debug_struct("HostEvent::Reconnected")
                .field("host", host)
                .finish(),
            HostEvent::ConnectFailed {
                host,
                error,
                retry_in,
            } => f
                .debug_struct("HostEvent::ConnectFailed")
                .field("host", host)
                .field("error", error)
                .field("retry_in", retry_in)
                .finish(),
            HostEvent::Stopped { host } => f
                .debug_struct("HostEvent::Stopped")
                .field("host", host)
                .finish(),
        }
    }
}

/// Host connection specification.
#[derive(Clone)]
pub(crate) enum HostConnectSpec {
    Local,
    Tcp {
        /// `[remotes.<name>]`, whose pinned key selects IKpsk2 (T163).
        name: String,
        addr: String,
        token: Option<String>,
    },
    /// A paired host without an address, viewed through the local daemon.
    Proxy {
        host: String,
    },
}

/// Whether a `[hosts]` record can be viewed: by dialing its address, or else over the host
/// link of a paired host.
pub(crate) fn is_viewable(cfg: &HostCfg) -> bool {
    cfg.enabled && (!cfg.addr.is_empty() || cfg.public_key.is_some())
}

impl HostConnectSpec {
    /// How to reach the paired host `name`; an empty `addr` goes through the local daemon.
    pub fn paired(name: &str, addr: &str, token: Option<String>) -> Self {
        if addr.is_empty() {
            return Self::Proxy { host: name.into() };
        }
        Self::Tcp {
            name: name.into(),
            addr: addr.into(),
            token,
        }
    }

    pub fn connect(&self) -> Result<Client> {
        match self {
            HostConnectSpec::Local => Client::connect(),
            HostConnectSpec::Tcp { name, addr, token } => {
                Client::connect_remote(Some(name), addr, token.clone())
            }
            HostConnectSpec::Proxy { host } => Client::connect_proxy(host),
        }
    }
}

/// Multi-host request router (replaces the previous single `writer: ConnStream`).
pub(crate) struct HostRouter {
    writers: BTreeMap<String, ConnStream>,
    pub(crate) active_host: String,
    pub(crate) session_to_host: HashMap<SessionId, String>,
}

impl HostRouter {
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "供單元測試或未來擴充之建構函式")
    )]
    pub fn new() -> Self {
        Self {
            writers: BTreeMap::new(),
            active_host: "local".into(),
            session_to_host: HashMap::new(),
        }
    }

    pub fn single(stream: ConnStream) -> Self {
        let mut writers = BTreeMap::new();
        writers.insert("local".into(), stream);
        Self {
            writers,
            active_host: "local".into(),
            session_to_host: HashMap::new(),
        }
    }

    pub fn set_writer(&mut self, host: &str, stream: ConnStream) {
        self.writers.insert(host.to_string(), stream);
    }

    pub fn set_active(&mut self, host: &str) {
        self.active_host = host.to_string();
    }

    #[expect(dead_code, reason = "供多主機拓撲路由擴充使用之方法")]
    pub fn map_session(&mut self, session: SessionId, host: String) {
        self.session_to_host.insert(session, host);
    }

    pub fn update_from_app(&mut self, app: &App) {
        self.active_host = app.active_host.clone();
        for (host_name, host_data) in &app.hosts {
            for sid in host_data
                .state
                .sessions
                .keys()
                .chain(host_data.state.archived_sessions.keys())
            {
                self.session_to_host.insert(sid.clone(), host_name.clone());
            }
        }
    }

    pub fn target_host(&self, req: &Request) -> &str {
        match req {
            // `[cross_host]` settings, trust and pairing are this machine's (T161).
            Request::XHostPair { .. } | Request::XHostConfig => LOCAL_HOST,
            Request::Prompt { session, .. }
            | Request::Cancel { session }
            | Request::SendNow { session }
            | Request::Kill { session }
            | Request::KillBgProc { session, .. }
            | Request::Resume { session, .. }
            | Request::Clear { session, .. }
            | Request::Sleep { session }
            | Request::Wake { session }
            | Request::SessionRemove { session, .. }
            | Request::SessionConfig { session, .. }
            | Request::SessionBudget { session, .. }
            | Request::SessionTokenLimit { session, .. }
            | Request::WorktreeDiff { session, .. }
            | Request::WorktreeDiscard { session, .. }
            | Request::WorktreeMerge { session, .. }
            | Request::WorktreePr { session, .. }
            | Request::QueuePop { session }
            | Request::QueueClear { session }
            | Request::Handoff { session, .. }
            | Request::Permission { session, .. }
            | Request::BusInbox { session, .. }
            | Request::ReviewComment { session, .. } => self
                .session_to_host
                .get(session)
                .map(|s| s.as_str())
                .unwrap_or(&self.active_host),
            _ => &self.active_host,
        }
    }

    pub fn send(&mut self, req: &Request) -> Result<()> {
        let host = self.target_host(req).to_string();
        // Never fall back to another host: a request meant for a disconnected host must
        // fail loudly instead of acting on a different machine.
        let Some(stream) = self.writers.get_mut(&host) else {
            bail!("{}", tr!("找不到主機 {host} 的連線", host = host));
        };
        ertangle_daemon::send_request(stream, req)
    }
}

/// Consecutive failed connection attempts before the local daemon is considered dead.
const LOCAL_RESTART_AFTER_FAILURES: u32 = 4;

/// Minimum interval between automatic local daemon restart attempts.
const LOCAL_RESTART_THROTTLE: Duration = Duration::from_secs(10);

/// Whether the reconnect loop should try to start the shared local daemon again.
///
/// The daemon can disappear while the TUI is still running (for example on macOS after the
/// machine sleeps or a network change, when the daemon process is gone but its socket is stale).
/// Reconnecting alone then never succeeds, so the status stays on "reconnecting" forever until
/// the TUI is restarted. Restarting the daemon from the reconnect loop mirrors what
/// [`run`](crate::run) does on startup.
fn should_restart_local_daemon(
    spec: &HostConnectSpec,
    failed_attempts: u32,
    last_restart: Option<Instant>,
    now: Instant,
) -> bool {
    matches!(spec, HostConnectSpec::Local)
        && failed_attempts >= LOCAL_RESTART_AFTER_FAILURES
        && last_restart.is_none_or(|t| now.saturating_duration_since(t) >= LOCAL_RESTART_THROTTLE)
}

/// Lifecycle commands sent from the UI thread to one host's connection thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostControl {
    /// Start connecting (no-op when already connecting or connected).
    Connect,
    /// Drop the connection and stay idle until the next `Connect` / `Retry`.
    Disconnect,
    /// Skip the remaining backoff wait and try to connect right now.
    Retry,
}

/// What the connection thread is doing between connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Manually disconnected (or `auto_connect = false`): wait for a command.
    Idle,
    /// Trying to connect, backing off between failed attempts.
    Connecting,
}

/// Phase after receiving `ctl` while not connected.
fn phase_after(ctl: HostControl) -> Phase {
    match ctl {
        HostControl::Disconnect => Phase::Idle,
        HostControl::Connect | HostControl::Retry => Phase::Connecting,
    }
}

/// Delay before the next attempt after `failures` consecutive failed attempts.
///
/// Remote hosts back off `5s → 15s → 60s` (capped) so an unreachable machine does not spam
/// connection attempts. The local daemon keeps a short schedule because the TUI is useless
/// without it and [`should_restart_local_daemon`] counts on quick consecutive failures.
pub(crate) fn reconnect_backoff(spec: &HostConnectSpec, failures: u32) -> Duration {
    match spec {
        HostConnectSpec::Local => match failures {
            0 | 1 => Duration::from_millis(200),
            2 => Duration::from_millis(500),
            3 => Duration::from_secs(1),
            4 => Duration::from_secs(2),
            _ => Duration::from_secs(5),
        },
        HostConnectSpec::Tcp { .. } | HostConnectSpec::Proxy { .. } => match failures {
            0 | 1 => Duration::from_secs(5),
            2 => Duration::from_secs(15),
            _ => Duration::from_secs(60),
        },
    }
}

/// Shut down both directions of `stream` so a reader blocked on a clone of it wakes up.
pub(crate) fn shutdown_stream(stream: &ConnStream) {
    // The peer may already have closed the socket, which is the state we want.
    stream.shutdown();
}

impl HostRouter {
    /// Forget and close the writer for `host` (manual disconnect from `:remotes`).
    pub fn drop_writer(&mut self, host: &str) {
        if let Some(stream) = self.writers.remove(host) {
            shutdown_stream(&stream);
        }
    }
}

/// Connection parameters and shared resume state for one host thread.
struct HostWorker {
    host: String,
    spec: HostConnectSpec,
    tx: mpsc::Sender<HostEvent>,
    ctl: mpsc::Receiver<HostControl>,
    shared_seq: Arc<AtomicU64>,
    shared_epoch: Arc<Mutex<Option<String>>>,
}

/// Outcome of waiting on the control channel.
enum Wait {
    Elapsed,
    Control(HostControl),
    /// The UI dropped the control sender: the TUI is exiting.
    Closed,
}

impl HostWorker {
    fn wait(&self, timeout: Option<Duration>) -> Wait {
        let res = match timeout {
            Some(t) => self.ctl.recv_timeout(t),
            None => self
                .ctl
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match res {
            Ok(c) => Wait::Control(c),
            Err(mpsc::RecvTimeoutError::Timeout) => Wait::Elapsed,
            Err(mpsc::RecvTimeoutError::Disconnected) => Wait::Closed,
        }
    }

    fn emit(&self, event: HostEvent) -> bool {
        self.tx.send(event).is_ok()
    }

    /// One connection attempt including the `Hello` handshake.
    fn try_connect(&self) -> Result<Client> {
        let mut client = self.spec.connect()?;
        let seq = self.shared_seq.load(Ordering::Relaxed);
        let epoch = self
            .shared_epoch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let token = match &self.spec {
            HostConnectSpec::Local => ertangle_daemon::get_client_token(),
            HostConnectSpec::Tcp { token, .. } => token.clone(),
            // The host link already proved who we are.
            HostConnectSpec::Proxy { .. } => None,
        };
        client.send(&Request::Hello {
            caps: vec![ertangle_protocol::CAP_EVENTS_V1_14.into()],
            client: "tui".into(),
            since: if seq > 0 { Some(seq) } else { None },
            token,
            epoch,
        })?;
        Ok(client)
    }

    /// Connect with backoff until success; `None` when told to go idle or to exit
    /// (`exit` is set for the latter).
    fn connect_loop(&self, exit: &mut bool) -> Option<Client> {
        let mut failures: u32 = 0;
        let mut last_restart: Option<Instant> = None;
        loop {
            match self.try_connect().and_then(|c| {
                let w = c.try_clone_stream()?;
                Ok((c, w))
            }) {
                Ok((client, writer)) => {
                    *exit = !self.emit(HostEvent::Reconnected {
                        host: self.host.clone(),
                        writer,
                    });
                    return Some(client);
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    let now = Instant::now();
                    if should_restart_local_daemon(&self.spec, failures, last_restart, now) {
                        last_restart = Some(now);
                        // The shared daemon died or its socket is stale; start it again so the
                        // next attempt can reconnect. A failure surfaces on the next attempt.
                        let _ = ertangle_daemon::ensure_daemon();
                    }
                    let delay = reconnect_backoff(&self.spec, failures);
                    if !self.emit(HostEvent::ConnectFailed {
                        host: self.host.clone(),
                        error: format!("{e:#}"),
                        retry_in: delay,
                    }) {
                        *exit = true;
                        return None;
                    }
                    match self.wait(Some(delay)) {
                        Wait::Elapsed => {}
                        Wait::Control(c) => {
                            if phase_after(c) == Phase::Idle {
                                return None;
                            }
                        }
                        Wait::Closed => {
                            *exit = true;
                            return None;
                        }
                    }
                }
            }
        }
    }

    /// Forward frames until the connection drops. Returns `false` when the UI is gone.
    fn read_loop(&self, client: &mut Client) -> bool {
        loop {
            match client.recv() {
                Ok(frame) => {
                    if !self.emit(HostEvent::Frame {
                        host: self.host.clone(),
                        frame,
                    }) {
                        return false;
                    }
                }
                // EOF / read error: the connection is gone either way.
                Err(_) => return true,
            }
        }
    }

    /// Drain pending commands after a connection drop; the last one wins.
    fn pending_phase(&self) -> Option<Phase> {
        let mut out = None;
        while let Ok(c) = self.ctl.try_recv() {
            out = Some(phase_after(c));
        }
        out
    }

    fn run(self, initial_client: Option<Client>, start: Phase) {
        let mut phase = start;
        let mut current = initial_client;
        loop {
            let mut client = match current.take() {
                Some(c) => c,
                None => match phase {
                    Phase::Idle => match self.wait(None) {
                        Wait::Control(c) => {
                            phase = phase_after(c);
                            continue;
                        }
                        Wait::Elapsed => continue,
                        Wait::Closed => return,
                    },
                    Phase::Connecting => {
                        let mut exit = false;
                        match self.connect_loop(&mut exit) {
                            Some(c) => c,
                            None if exit => return,
                            None => {
                                phase = Phase::Idle;
                                if !self.emit(HostEvent::Stopped {
                                    host: self.host.clone(),
                                }) {
                                    return;
                                }
                                continue;
                            }
                        }
                    }
                },
            };
            if !self.read_loop(&mut client) {
                return;
            }
            drop(client);
            // A manual `Disconnect` shuts the socket down from the UI side; distinguish it
            // from a real drop so the host goes idle instead of reconnecting.
            phase = self.pending_phase().unwrap_or(Phase::Connecting);
            let event = match phase {
                Phase::Idle => HostEvent::Stopped {
                    host: self.host.clone(),
                },
                Phase::Connecting => HostEvent::Disconnected {
                    host: self.host.clone(),
                },
            };
            if !self.emit(event) {
                return;
            }
        }
    }
}

/// Handle to control one host's connection thread.
pub(crate) struct HostHandle {
    ctl: mpsc::Sender<HostControl>,
    pub(crate) sync: HostSync,
}

/// Resume cursor (`seq`, daemon epoch) shared between the UI and a host thread.
pub(crate) type HostSync = (Arc<AtomicU64>, Arc<Mutex<Option<String>>>);

/// Owns every host connection thread and routes lifecycle commands to them.
pub(crate) struct HostManager {
    tx: mpsc::Sender<HostEvent>,
    handles: BTreeMap<String, HostHandle>,
}

impl HostManager {
    pub(crate) fn new(tx: mpsc::Sender<HostEvent>) -> Self {
        Self {
            tx,
            handles: BTreeMap::new(),
        }
    }

    /// Start the thread for `name`. With `connect = false` (and no `initial_client`) the
    /// host stays idle until a [`HostControl::Connect`] arrives.
    pub(crate) fn add(
        &mut self,
        name: &str,
        spec: HostConnectSpec,
        initial_client: Option<Client>,
        connect: bool,
    ) {
        let (ctl_tx, ctl_rx) = mpsc::channel();
        let sync: HostSync = (Arc::new(AtomicU64::new(0)), Arc::new(Mutex::new(None)));
        let worker = HostWorker {
            host: name.to_string(),
            spec,
            tx: self.tx.clone(),
            ctl: ctl_rx,
            shared_seq: sync.0.clone(),
            shared_epoch: sync.1.clone(),
        };
        let start = if connect {
            Phase::Connecting
        } else {
            Phase::Idle
        };
        std::thread::spawn(move || worker.run(initial_client, start));
        self.handles
            .insert(name.to_string(), HostHandle { ctl: ctl_tx, sync });
    }

    /// Stop the thread of `name` and forget it: it goes idle, then exits once its control channel closes.
    pub(crate) fn remove(&mut self, name: &str) -> bool {
        match self.handles.remove(name) {
            Some(h) => {
                // Ignore a send error: the thread may already have ended.
                let _ = h.ctl.send(HostControl::Disconnect);
                true
            }
            None => false,
        }
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.handles.contains_key(name)
    }

    pub(crate) fn sync(&self, name: &str) -> Option<&HostSync> {
        self.handles.get(name).map(|h| &h.sync)
    }

    /// Send `ctl` to the thread of `name`; `false` if the host is unknown or its thread ended.
    pub(crate) fn control(&self, name: &str, ctl: HostControl) -> bool {
        self.handles
            .get(name)
            .is_some_and(|h| h.ctl.send(ctl).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> HostConnectSpec {
        HostConnectSpec::Local
    }

    fn remote() -> HostConnectSpec {
        HostConnectSpec::Tcp {
            name: "gpu".into(),
            addr: "127.0.0.1:1".into(),
            token: None,
        }
    }

    #[test]
    fn a_host_without_an_address_is_viewed_through_the_local_daemon() {
        let spec = HostConnectSpec::paired("laptop", "", Some("t".into()));
        assert!(matches!(&spec, HostConnectSpec::Proxy { host } if host == "laptop"));
        assert!(matches!(
            HostConnectSpec::paired("gpu", "127.0.0.1:1", None),
            HostConnectSpec::Tcp { .. }
        ));
        // Same schedule as a remote host, and the local daemon is not restarted for it.
        assert_eq!(reconnect_backoff(&spec, 1), reconnect_backoff(&remote(), 1));
        assert!(!should_restart_local_daemon(
            &spec,
            99,
            None,
            Instant::now()
        ));

        let mut cfg = HostCfg {
            enabled: true,
            ..Default::default()
        };
        assert!(!is_viewable(&cfg));
        cfg.public_key = Some("key".into());
        assert!(is_viewable(&cfg));
        cfg.enabled = false;
        assert!(!is_viewable(&cfg));
    }

    #[test]
    fn send_to_missing_host_errors_instead_of_falling_back_to_active() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut router = HostRouter::single(ertangle_daemon::ConnStream::Unix(a));
        router
            .session_to_host
            .insert("s-remote".into(), "gpu".into());
        let req = Request::Kill {
            session: "s-remote".into(),
        };
        assert_eq!(router.target_host(&req), "gpu");
        assert!(router.send(&req).is_err());
        // Requests targeting the connected active host still go through.
        assert!(router.send(&Request::WorktreeList).is_ok());
    }

    #[test]
    fn local_daemon_restarts_only_after_repeated_local_failures() {
        let now = Instant::now();
        assert!(!should_restart_local_daemon(&local(), 0, None, now));
        assert!(!should_restart_local_daemon(&local(), 3, None, now));
        assert!(should_restart_local_daemon(&local(), 4, None, now));
    }

    #[test]
    fn remote_hosts_never_restart_the_local_daemon() {
        let now = Instant::now();
        assert!(!should_restart_local_daemon(&remote(), 100, None, now));
    }

    #[test]
    fn remote_backoff_grows_5_15_60_and_caps() {
        let secs = |n| reconnect_backoff(&remote(), n).as_secs();
        assert_eq!(secs(1), 5);
        assert_eq!(secs(2), 15);
        assert_eq!(secs(3), 60);
        assert_eq!(secs(50), 60);
    }

    #[test]
    fn local_backoff_stays_short() {
        assert!(reconnect_backoff(&local(), 1) < Duration::from_secs(1));
        assert_eq!(reconnect_backoff(&local(), 99), Duration::from_secs(5));
    }

    #[test]
    fn disconnect_goes_idle_and_connect_or_retry_resumes() {
        assert_eq!(phase_after(HostControl::Disconnect), Phase::Idle);
        assert_eq!(phase_after(HostControl::Connect), Phase::Connecting);
        assert_eq!(phase_after(HostControl::Retry), Phase::Connecting);
    }

    #[test]
    fn idle_host_connects_on_command_and_reports_failure_reason() {
        let (tx, rx) = mpsc::channel();
        let mut mgr = HostManager::new(tx);
        // Port 1 on loopback refuses connections, so the attempt fails fast.
        mgr.add("dead", remote(), None, false);
        assert!(mgr.contains("dead"));
        // Idle: no attempt until told to connect.
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(mgr.control("dead", HostControl::Connect));
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(HostEvent::ConnectFailed {
                host,
                error,
                retry_in,
            }) => {
                assert_eq!(host, "dead");
                assert!(!error.is_empty());
                assert_eq!(retry_in, Duration::from_secs(5));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        // Disconnect during the backoff wait parks the thread again.
        assert!(mgr.control("dead", HostControl::Disconnect));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(HostEvent::Stopped { .. })
        ));
        assert!(!mgr.control("missing", HostControl::Retry));
    }

    #[test]
    fn local_restart_is_throttled() {
        let now = Instant::now();
        let recent = now - Duration::from_secs(5);
        assert!(!should_restart_local_daemon(&local(), 4, Some(recent), now));
        let old = now - Duration::from_secs(11);
        assert!(should_restart_local_daemon(&local(), 4, Some(old), now));
    }
}
