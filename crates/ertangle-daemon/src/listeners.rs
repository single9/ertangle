//! The daemon's listeners: the local socket, `--listen` / `[listen]` and `--web` / `[web]`.

use std::os::fd::AsFd;
use std::time::Instant;

use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};

use super::*;
use crate::instance::OwnSocket;
use crate::server::{handle_conn, resolve_listen_addr, validate_listen};

/// How often the local socket is checked for having been deleted or replaced.
const HEAL_INTERVAL: Duration = Duration::from_secs(2);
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
                Err(e) => tracing::warn!("TCP accept 失敗：{e}"),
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
/// its local socket go on working. `attempt` returns `Ok(false)` to give up.
pub(crate) fn retry_in_background(
    shared: &Arc<Shared>,
    kind: Kind,
    addr: &str,
    error: &anyhow::Error,
    attempt: impl Fn(&Arc<Shared>) -> Result<bool> + Send + 'static,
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
                Ok(true) => {
                    shared.set_listener_warning(kind.key(), None);
                    return;
                }
                Ok(false) => return,
                Err(e) => tracing::debug!("{} 重試失敗：{e:#}", kind.key()),
            }
            delay = delay.saturating_mul(2).min(MAX_RETRY_DELAY);
        }
    });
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

    /// The user turned the Web server on or off by hand: stop retrying the configured address.
    pub(crate) fn cancel_web_retry(&self) {
        *lock(&self.web_retry_cancelled) = true;
        self.set_listener_warning(Kind::Web.key(), None);
    }

    /// One retry of the configured Web address; `Ok(false)` once cancelled.
    pub(crate) fn retry_web(self: &Arc<Self>, spec: &str, insecure_public: bool) -> Result<bool> {
        // Held while starting, so that `:web off` cannot be overtaken by a retry.
        let cancelled = lock(&self.web_retry_cancelled);
        if *cancelled {
            return Ok(false);
        }
        start_web(self, spec, insecure_public)?;
        Ok(true)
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
                std::thread::sleep(Duration::from_millis(100));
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

    #[test]
    fn turning_web_off_by_hand_ends_the_retry() {
        let shared = shared();
        shared.set_listener_warning("web", Some("busy".into()));
        shared.cancel_web_retry();
        assert!(shared.snapshot().listener_warnings.is_empty());
        assert!(!shared.retry_web("127.0.0.1:0", false).unwrap());
        assert_eq!(shared.web_info(), "off");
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
