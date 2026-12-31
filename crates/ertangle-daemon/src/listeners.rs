//! The daemon's listeners: the local socket, `--listen` / `[listen]` and `--web` / `[web]`.

use std::os::fd::AsFd;
use std::time::Instant;

use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};

use super::*;
use crate::config::Config;
use crate::instance::OwnSocket;
use crate::server::{handle_conn, resolve_listen_addr, validate_listen};

/// How often the local socket is checked for having been deleted or replaced.
const HEAL_INTERVAL: Duration = Duration::from_secs(2);
/// Pause after a failed accept, which would otherwise fail again at once.
pub(crate) const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

/// A listener other than the local socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Remote,
    Web,
}

impl Kind {
    fn key(self) -> &'static str {
        match self {
            Kind::Remote => "listen",
            Kind::Web => "web",
        }
    }

    fn name(self) -> String {
        match self {
            Kind::Remote => tr!("遠端監聽"),
            Kind::Web => tr!("Web 版"),
        }
    }
}

fn is_addr_in_use(e: &anyhow::Error) -> bool {
    e.chain()
        .filter_map(|c| c.downcast_ref::<std::io::Error>())
        .any(|io| io.kind() == std::io::ErrorKind::AddrInUse)
}

/// Why `kind` cannot listen on `addr`, with what to look for when the port is taken.
pub(crate) fn failure_text(kind: Kind, addr: &str, e: &anyhow::Error) -> String {
    let name = kind.name();
    if !is_addr_in_use(e) {
        return tr!(
            "{name}無法監聽 {addr}：{e}",
            name = name,
            addr = addr,
            e = e.root_cause()
        );
    }
    let port = addr.rsplit_once(':').map_or(addr, |(_, port)| port);
    tr!(
        "{name}的位址 {addr} 已被使用，可能仍有舊的 ertangle daemon 在執行 (用 `lsof -nP -iTCP:{port} -sTCP:LISTEN` 查詢)",
        name = name,
        addr = addr,
        port = port
    )
}

/// What the TCP listener needs besides its address.
#[derive(Debug, Clone)]
pub(crate) struct Remote {
    pub(crate) insecure_public: bool,
    pub(crate) has_token: bool,
    pub(crate) token_file: Option<PathBuf>,
}

/// Starts the TCP remote listener on the already resolved `addr`.
pub(crate) fn start_remote(shared: &Arc<Shared>, addr: &str, remote: &Remote) -> Result<()> {
    validate_listen(addr, remote.has_token, remote.insecure_public)?;
    let listener =
        TcpListener::bind(addr).with_context(|| tr!("綁定 TCP {addr} 失敗", addr = addr))?;
    // Report the real bound address (differs from the spec for port 0).
    let bound = listener
        .local_addr()
        .map_or_else(|_| addr.to_string(), |a| a.to_string());
    *lock(&shared.remote_bound) = (
        Some(bound),
        remote.token_file.as_ref().map(|p| p.display().to_string()),
    );
    tracing::info!("ertangle daemon 遠端監聽已啟動：tcp={addr}");
    eprintln!(
        "{}",
        tr!("ertangle daemon 遠端監聽已啟動：tcp={addr}", addr = addr)
    );
    let token_p = default_token_path();
    if token_p.exists() {
        eprintln!(
            "{}",
            tr!(
                "遠端認證 Token 檔案：{path}",
                path = format!("{:?}", token_p)
            )
        );
    }
    let shared = shared.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(s) => {
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        // Connection closure or errors are handled and logged inside `handle_conn`
                        let _ = handle_conn(shared, ConnStream::Tcp(s), true);
                    });
                }
                Err(e) => {
                    tracing::warn!("TCP accept 失敗：{e}");
                    std::thread::sleep(ACCEPT_RETRY_DELAY);
                }
            }
        }
    });
    Ok(())
}

/// Resolves a `[listen]` spec and starts listening on it.
pub(crate) fn start_remote_spec(shared: &Arc<Shared>, spec: &str, remote: &Remote) -> Result<()> {
    let (addr, _) = resolve_listen_addr(spec)?;
    start_remote(shared, &addr, remote)
}

/// Starts the Web server on `spec` and prints its address.
pub(crate) fn start_web(shared: &Arc<Shared>, spec: &str, insecure_public: bool) -> Result<()> {
    let url = shared.start_web(spec, insecure_public)?;
    eprintln!("{}", tr!("ertangle Web 版已啟動：{url}", url = url));
    Ok(())
}

/// For an address from the config: reports the failure and keeps trying, so that the daemon and
/// its local socket go on working. `attempt` returns `Ok` when there is nothing left to do, having
/// cleared the warning itself.
pub(crate) fn retry_in_background(
    shared: &Arc<Shared>,
    kind: Kind,
    addr: &str,
    error: &anyhow::Error,
    attempt: impl Fn(&Arc<Shared>) -> Result<()> + Send + 'static,
) {
    let text = tr!(
        "{reason}，背景重試中",
        reason = failure_text(kind, addr, error)
    );
    tracing::warn!("{text} ({error:#})");
    eprintln!("{text}");
    shared.set_listener_warning(kind.key(), Some(text));
    let shared = shared.clone();
    std::thread::spawn(move || {
        let mut delay = Duration::from_secs(1);
        loop {
            std::thread::sleep(delay);
            match attempt(&shared) {
                Ok(()) => return,
                Err(e) => tracing::debug!("{} 重試失敗：{e:#}", kind.key()),
            }
            delay = delay.saturating_mul(2).min(MAX_RETRY_DELAY);
        }
    });
}

/// Whether the config still asks for the `[listen]` address being retried.
fn still_configured(cfg: &Config, spec: &str) -> bool {
    cfg.listen.is_enabled() && cfg.listen.resolved_addr() == spec
}

impl Shared {
    /// Sets or clears the warning about a listener and tells the clients.
    pub(crate) fn set_listener_warning(&self, key: &str, warning: Option<String>) {
        let mut inner = lock(&self.inner);
        let warnings = &mut inner.state.listener_warnings;
        let changed = match warning {
            Some(text) => warnings.insert(key.to_string(), text.clone()) != Some(text),
            None => warnings.remove(key).is_some(),
        };
        if changed {
            let frame = Frame::Snapshot {
                state: Box::new(inner.state.clone()),
            };
            inner.clients.retain(|c| c.send_bounded(frame.clone()));
        }
    }

    /// One retry of a `[listen]` address. A config that no longer asks for it ends the retry:
    /// opening a remote port the user has turned off would be a surprise.
    pub(crate) fn retry_remote(self: &Arc<Self>, spec: &str, remote: &Remote) -> Result<()> {
        let cfg = Config::load(&config_dir(), &self.default_cwd());
        if still_configured(&cfg, spec) {
            start_remote_spec(self, spec, remote)?;
        }
        self.set_listener_warning(Kind::Remote.key(), None);
        Ok(())
    }

    /// Retries the Web server on `spec` until it starts or the user turns it on or off by hand.
    pub(crate) fn keep_retrying_web(
        self: &Arc<Self>,
        spec: String,
        insecure_public: bool,
        error: &anyhow::Error,
    ) {
        let generation = *lock(&self.web_retry);
        let addr = spec.clone();
        retry_in_background(self, Kind::Web, &addr, error, move |sh| {
            sh.retry_web(generation, &spec, insecure_public)
        });
    }

    fn retry_web(
        self: &Arc<Self>,
        generation: u64,
        spec: &str,
        insecure_public: bool,
    ) -> Result<()> {
        // Held while starting, so that `:web off` cannot be overtaken by a retry.
        let current = lock(&self.web_retry);
        if *current == generation {
            start_web(self, spec, insecure_public)?;
            self.set_listener_warning(Kind::Web.key(), None);
        }
        Ok(())
    }

    /// `:web on`: a start by hand replaces a pending retry, and a failed one retries the new
    /// address instead of giving up.
    pub(crate) fn web_on(self: &Arc<Self>, spec: &str) -> Result<String> {
        let mut generation = lock(&self.web_retry);
        let started = self.start_web(spec, false);
        let pending = lock(&self.inner)
            .state
            .listener_warnings
            .contains_key(Kind::Web.key());
        if started.is_ok() || pending {
            *generation = generation.wrapping_add(1);
        }
        drop(generation);
        match &started {
            Ok(_) => self.set_listener_warning(Kind::Web.key(), None),
            Err(e) if pending => self.keep_retrying_web(spec.to_string(), false, e),
            Err(_) => {}
        }
        started
    }

    /// `:web off`: ends a pending retry and stops the server. Returns whether one was running.
    pub(crate) fn web_off(&self) -> bool {
        let mut generation = lock(&self.web_retry);
        *generation = generation.wrapping_add(1);
        self.set_listener_warning(Kind::Web.key(), None);
        self.stop_web()
    }
}

/// Binds the socket again when its path no longer leads to it. Returns the new listener.
fn heal(shared: &Shared) -> Result<Option<UnixListener>> {
    let mut own = lock(&shared.own_socket);
    let Some(current) = own.as_ref().filter(|s| !s.is_intact()) else {
        return Ok(None);
    };
    let path = current.path().to_path_buf();
    // A live daemon there has another state directory: taking the path back would only make
    // the two take turns.
    if UnixStream::connect(&path).is_ok() {
        tracing::debug!("{path:?} 已由另一個 daemon 使用，不重新綁定");
        return Ok(None);
    }
    crate::server::prepare_socket_dir(&path)?;
    // Whatever is left there answers nobody.
    let _ = fs::remove_file(&path);
    let (listener, socket) = OwnSocket::bind(&path)?;
    listener.set_nonblocking(true)?;
    *own = Some(socket);
    tracing::warn!("socket {path:?} 已被刪除或取代，已重新綁定");
    Ok(Some(listener))
}

fn accept_pending(shared: &Arc<Shared>, listener: &UnixListener) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    // macOS hands the listener's non-blocking mode on to the connection.
                    let served = stream
                        .set_nonblocking(false)
                        .map_err(anyhow::Error::from)
                        .and_then(|()| handle_conn(shared, ConnStream::Unix(stream), false));
                    if let Err(e) = served {
                        tracing::debug!("client 連線結束：{e}");
                    }
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(e) => {
                tracing::warn!("accept 失敗：{e}");
                std::thread::sleep(ACCEPT_RETRY_DELAY);
                return;
            }
        }
    }
}

/// Serves the local socket for the life of the process.
pub(crate) fn serve_local(shared: &Arc<Shared>, mut listener: UnixListener) -> Result<()> {
    listener.set_nonblocking(true)?;
    let timeout = PollTimeout::from(u16::try_from(HEAL_INTERVAL.as_millis()).unwrap_or(u16::MAX));
    let mut checked = Instant::now();
    loop {
        let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, timeout) {
            Ok(_) | Err(Errno::EINTR) => {}
            Err(e) => {
                tracing::warn!("poll 失敗：{e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        accept_pending(shared, &listener);
        if checked.elapsed() >= HEAL_INTERVAL {
            checked = Instant::now();
            match heal(shared) {
                Ok(Some(new)) => listener = new,
                Ok(None) => {}
                Err(e) => tracing::warn!("重新綁定 socket 失敗：{e:#}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    fn shared() -> Arc<Shared> {
        let dir = ertangle_test_support::temp_dir("ertangle-listeners");
        Shared::restore(&dir.join("events.jsonl"), None, dir, None).unwrap()
    }

    #[test]
    fn a_taken_port_names_the_command_that_finds_its_owner() {
        let taken = anyhow::Error::new(Error::from(ErrorKind::AddrInUse)).context("bind");
        let text = failure_text(Kind::Web, "127.0.0.1:7421", &taken);
        assert!(text.contains("-iTCP:7421 "), "{text}");
        let other = anyhow::Error::new(Error::from(ErrorKind::PermissionDenied)).context("bind");
        let text = failure_text(Kind::Remote, "127.0.0.1:1", &other);
        assert!(!text.contains("lsof"), "{text}");
    }

    #[test]
    fn warnings_are_set_and_cleared() {
        let shared = shared();
        shared.set_listener_warning("web", Some("busy".into()));
        assert_eq!(shared.snapshot().listener_warnings["web"], "busy");
        assert_eq!(shared.state_summary().listener_warnings["web"], "busy");
        shared.set_listener_warning("web", None);
        assert!(shared.snapshot().listener_warnings.is_empty());
    }

    fn warning(shared: &Shared) -> Option<String> {
        shared.snapshot().listener_warnings.get("web").cloned()
    }

    fn web_control(shared: &Arc<Shared>, enabled: bool, addr: &str) {
        let (tx, _rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::WebControl {
                enabled: Some(enabled),
                addr: Some(addr.into()),
            },
        );
    }

    #[test]
    fn a_failed_web_on_keeps_retrying_the_new_address_until_off() {
        let dir = ertangle_test_support::temp_dir("ertangle-web-retry");
        let shared =
            Shared::restore(&dir.join("events.jsonl"), None, dir, Some("t".into())).unwrap();
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap().to_string();

        web_control(&shared, true, &addr);
        assert_eq!(warning(&shared), None, "nothing was pending");

        shared.set_listener_warning("web", Some("older".into()));
        web_control(&shared, true, &addr);
        let text = warning(&shared).expect("still warned");
        assert!(text.contains(&addr), "{text}");

        web_control(&shared, false, &addr);
        assert_eq!(warning(&shared), None);
        drop(taken);
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(shared.web_info(), "off");
    }

    #[test]
    fn a_retry_started_by_web_on_opens_the_freed_port() {
        let dir = ertangle_test_support::temp_dir("ertangle-web-retry-on");
        let shared =
            Shared::restore(&dir.join("events.jsonl"), None, dir, Some("t".into())).unwrap();
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap().to_string();
        shared.set_listener_warning("web", Some("older".into()));
        web_control(&shared, true, &addr);
        drop(taken);
        let deadline = Instant::now() + Duration::from_secs(10);
        while shared.web_info() == "off" || warning(&shared).is_some() {
            assert!(Instant::now() < deadline, "the retry never started it");
            std::thread::sleep(Duration::from_millis(50));
        }
        shared.web_off();
    }

    #[test]
    fn listen_retry_needs_the_config_to_still_ask_for_the_address() {
        let cfg = |toml| Config::parse(toml).unwrap();
        let spec = "127.0.0.1:9";
        assert!(still_configured(
            &cfg("[listen]\naddr = \"127.0.0.1:9\"\n"),
            spec
        ));
        for gone in [
            "",
            "[listen]\nenabled = false\naddr = \"127.0.0.1:9\"\n",
            "[listen]\naddr = \"127.0.0.1:10\"\n",
        ] {
            assert!(!still_configured(&cfg(gone), spec), "{gone}");
        }
    }

    #[test]
    fn a_logged_snapshot_drops_and_forgets_listener_warnings() {
        let dir = ertangle_test_support::temp_dir("ertangle-warn-log");
        let log = dir.join("events.jsonl");
        let mut state = State::default();
        state.listener_warnings.insert("web".into(), "busy".into());
        assert!(crate::scratch::loggable(&state)
            .listener_warnings
            .is_empty());
        // As a log written before they were left out holds it.
        let record = ertangle_core::Record {
            seq: 1,
            ts: 0,
            event: Event::Snapshot {
                state: Box::new(state),
            },
        };
        fs::write(&log, encode_line(&record).unwrap()).unwrap();
        let shared = Shared::restore(&log, None, dir, None).unwrap();
        assert!(shared.snapshot().listener_warnings.is_empty());
    }

    #[test]
    fn a_socket_in_use_elsewhere_is_left_alone() {
        let shared = shared();
        let dir = ertangle_test_support::temp_dir("ertangle-heal-live");
        let path = dir.join("d.sock");
        let (_old, own) = OwnSocket::bind(&path).unwrap();
        *lock(&shared.own_socket) = Some(own);
        assert!(heal(&shared).unwrap().is_none(), "intact");
        fs::remove_file(&path).unwrap();
        let _other = UnixListener::bind(&path).unwrap();
        assert!(heal(&shared).unwrap().is_none());
    }

    #[test]
    fn nothing_is_bound_again_after_teardown() {
        assert!(heal(&shared()).unwrap().is_none());
    }
}
