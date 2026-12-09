//! Multi-host connection management and request routing.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use ertangle_core::SessionId;
use ertangle_daemon::{Client, ConnStream};
use ertangle_protocol::{Frame, Request};
use tr::tr;

use crate::app::App;

/// Host connection state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HostStatus {
    Connected,
    Reconnecting(String),
    Disconnected,
}

/// Asynchronous events from each host.
pub(crate) enum HostEvent {
    Frame { host: String, frame: Frame },
    Disconnected { host: String },
    Reconnected { host: String, writer: ConnStream },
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
        }
    }
}

/// Host connection specification.
#[derive(Clone)]
pub(crate) enum HostConnectSpec {
    Local,
    Tcp { addr: String, token: Option<String> },
}

impl HostConnectSpec {
    pub fn connect(&self) -> Result<Client> {
        match self {
            HostConnectSpec::Local => Client::connect(),
            HostConnectSpec::Tcp { addr, token } => Client::connect_tcp(addr, token.clone()),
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
    #[expect(dead_code, reason = "供單元測試或未來擴充之建構函式")]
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
            Request::Prompt { session, .. }
            | Request::Cancel { session }
            | Request::Kill { session }
            | Request::KillBgProc { session, .. }
            | Request::Resume { session, .. }
            | Request::Clear { session, .. }
            | Request::Sleep { session }
            | Request::Wake { session }
            | Request::SessionRemove { session, .. }
            | Request::SessionConfig { session, .. }
            | Request::SessionBudget { session, .. }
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

/// Spawn the async connect / read / reconnect thread for a single host.
pub(crate) fn spawn_host_thread(
    host_name: String,
    initial_client: Option<Client>,
    spec: HostConnectSpec,
    tx: mpsc::Sender<HostEvent>,
    shared_seq: Arc<AtomicU64>,
    shared_epoch: Arc<Mutex<Option<String>>>,
    running: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut current_client = initial_client;
        while running.load(Ordering::Relaxed) {
            let mut client = match current_client.take() {
                Some(c) => c,
                None => {
                    let mut backoff = Duration::from_millis(200);
                    let max_backoff = Duration::from_secs(5);
                    let mut connected_client = None;
                    let mut failed_attempts: u32 = 0;
                    let mut last_restart: Option<Instant> = None;

                    while running.load(Ordering::Relaxed) {
                        let start = std::time::Instant::now();
                        while start.elapsed() < backoff {
                            if !running.load(Ordering::Relaxed) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if !running.load(Ordering::Relaxed) {
                            break;
                        }

                        if let Ok(mut new_client) = spec.connect() {
                            // The daemon is reachable, so do not try to restart it.
                            failed_attempts = 0;
                            let seq = shared_seq.load(Ordering::Relaxed);
                            let epoch = shared_epoch
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            let token = match &spec {
                                HostConnectSpec::Local => ertangle_daemon::get_client_token(),
                                HostConnectSpec::Tcp { token, .. } => token.clone(),
                            };

                            let hello = Request::Hello {
                                client: "tui".into(),
                                since: if seq > 0 { Some(seq) } else { None },
                                token,
                                epoch,
                            };
                            if new_client.send(&hello).is_ok() {
                                if let Ok(new_writer) = new_client.try_clone_stream() {
                                    // Ignore if the receiver is already closed.
                                    let _ = tx.send(HostEvent::Reconnected {
                                        host: host_name.clone(),
                                        writer: new_writer,
                                    });
                                    connected_client = Some(new_client);
                                    break;
                                }
                            }
                        } else {
                            failed_attempts = failed_attempts.saturating_add(1);
                            let now = Instant::now();
                            if should_restart_local_daemon(
                                &spec,
                                failed_attempts,
                                last_restart,
                                now,
                            ) {
                                last_restart = Some(now);
                                // The shared daemon died or its socket is stale; start it again
                                // so the next attempt can reconnect instead of retrying forever.
                                let _ = ertangle_daemon::ensure_daemon();
                            }
                        }

                        backoff = match backoff.as_millis() {
                            200 => Duration::from_millis(500),
                            500 => Duration::from_millis(1000),
                            1000 => Duration::from_millis(2000),
                            _ => (backoff * 2).min(max_backoff),
                        };
                    }

                    match connected_client {
                        Some(c) => c,
                        None => break,
                    }
                }
            };

            loop {
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                match client.recv() {
                    Ok(frame) => {
                        if tx
                            .send(HostEvent::Frame {
                                host: host_name.clone(),
                                frame,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(_) => {
                        // Ignore if the receiver is already closed.
                        let _ = tx.send(HostEvent::Disconnected {
                            host: host_name.clone(),
                        });
                        break;
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> HostConnectSpec {
        HostConnectSpec::Local
    }

    fn remote() -> HostConnectSpec {
        HostConnectSpec::Tcp {
            addr: "127.0.0.1:1".into(),
            token: None,
        }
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
    fn local_restart_is_throttled() {
        let now = Instant::now();
        let recent = now - Duration::from_secs(5);
        assert!(!should_restart_local_daemon(&local(), 4, Some(recent), now));
        let old = now - Duration::from_secs(11);
        assert!(should_restart_local_daemon(&local(), 4, Some(old), now));
    }
}
