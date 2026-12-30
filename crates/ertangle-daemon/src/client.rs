//! Connection transport (Unix socket / TCP) and client side.

use super::*;
use crate::async_net::StreamHandle;
use crate::noise::{connect_ik, connect_nn, derive_psk, HandshakeError, NoiseStream, StaticKey};
use tr::tr;

// ---------------------------------------------------------------------------
// Dual-mode connection transport (Unix Socket + M5 TCP Remote)
// ---------------------------------------------------------------------------

pub enum ConnStream {
    Unix(UnixStream),
    Tcp(TcpStream),
    /// A TCP connection inside a Noise session (T163).
    Noise(NoiseStream),
    /// One multiplexed stream of a host-to-host link (T189).
    Mux(Arc<StreamHandle>),
}

impl ConnStream {
    pub fn try_clone(&self) -> std::io::Result<ConnStream> {
        match self {
            ConnStream::Unix(u) => Ok(ConnStream::Unix(u.try_clone()?)),
            ConnStream::Tcp(t) => Ok(ConnStream::Tcp(t.try_clone()?)),
            ConnStream::Noise(n) => Ok(ConnStream::Noise(n.try_clone()?)),
            ConnStream::Mux(s) => Ok(ConnStream::Mux(Arc::clone(s))),
        }
    }

    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            ConnStream::Unix(u) => u.set_read_timeout(timeout),
            ConnStream::Tcp(t) => t.set_read_timeout(timeout),
            ConnStream::Noise(n) => n.set_read_timeout(timeout),
            ConnStream::Mux(s) => {
                s.set_read_timeout(timeout);
                Ok(())
            }
        }
    }

    pub(crate) fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            ConnStream::Unix(u) => u.set_write_timeout(timeout),
            ConnStream::Tcp(t) => t.set_write_timeout(timeout),
            ConnStream::Noise(n) => n.set_write_timeout(timeout),
            ConnStream::Mux(s) => {
                s.set_write_timeout(timeout);
                Ok(())
            }
        }
    }

    /// The remote address of a TCP connection; `None` for the Unix socket.
    pub(crate) fn peer_ip(&self) -> Option<std::net::IpAddr> {
        match self {
            ConnStream::Unix(_) => None,
            ConnStream::Tcp(t) => t.peer_addr().ok().map(|a| a.ip()),
            ConnStream::Noise(n) => n.peer_addr().ok().map(|a| a.ip()),
            // Only unpaired peers need an address (pairing), and a link is paired.
            ConnStream::Mux(_) => None,
        }
    }
}

impl Read for ConnStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            ConnStream::Unix(u) => u.read(buf),
            ConnStream::Tcp(t) => t.read(buf),
            ConnStream::Noise(n) => n.read(buf),
            ConnStream::Mux(s) => Ok(s.recv(buf)?),
        }
    }
}

impl Write for ConnStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            ConnStream::Unix(u) => u.write(buf),
            ConnStream::Tcp(t) => t.write(buf),
            ConnStream::Noise(n) => n.write(buf),
            ConnStream::Mux(s) => {
                s.send(buf)?;
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            ConnStream::Unix(u) => u.flush(),
            ConnStream::Tcp(t) => t.flush(),
            ConnStream::Noise(n) => n.flush(),
            ConnStream::Mux(_) => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// Dialing (T163)
// ---------------------------------------------------------------------------

/// Opens an encrypted connection to a remote daemon: IKpsk2 when its key is pinned, otherwise
/// NNpsk0 with the token. There is no plaintext fallback.
pub(crate) fn dial(
    connect: impl Fn() -> std::result::Result<TcpStream, String>,
    token: Option<&str>,
    pinned: Option<&[u8; 32]>,
    local_key: Option<&StaticKey>,
) -> std::result::Result<ConnStream, String> {
    let token = token.ok_or_else(|| tr!("加密連線需要 token，請先設定或配對"))?;
    let psk = derive_psk(token).map_err(|e| e.to_string())?;
    let tcp = connect()?;
    let handshake = match pinned {
        Some(remote) => {
            let local = local_key.ok_or_else(|| tr!("無法讀取本機 Noise 金鑰"))?;
            connect_ik(tcp, local, remote, &psk)
        }
        None => connect_nn(tcp, &psk),
    };
    match handshake {
        Ok(stream) => Ok(ConnStream::Noise(stream)),
        Err(HandshakeError::Legacy) => Err(tr!("對端不支援加密連線，本機拒絕以明文傳送")),
        Err(e) => Err(tr!("加密交握失敗：{e}", e = e)),
    }
}

/// Request field set by [`Client::send_for_agent`].
const FOR_AGENT: &str = "for_agent";

/// Whether the request line carries the agent marker.
pub(crate) fn is_for_agent(line: &str) -> bool {
    line.contains(FOR_AGENT)
        && serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|v| v.get(FOR_AGENT).and_then(serde_json::Value::as_bool) == Some(true))
}

fn auth_hello(token: Option<String>) -> Request {
    Request::Hello {
        caps: Vec::new(),
        epoch: None,
        client: "auth".into(),
        since: None,
        token,
    }
}

// ---------------------------------------------------------------------------
// Client (for TUI / CLI / MCP)
// ---------------------------------------------------------------------------

pub struct Client {
    pub(crate) stream: ConnStream,
    reader: BufReader<ConnStream>,
}

impl Client {
    /// Connects to the daemon: uses TCP if `ERTANGLE_REMOTE=<host:port>` is set, otherwise uses the local Unix socket.
    pub fn connect() -> Result<Client> {
        if let Some(remote) = ertangle_core::env_var("ERTANGLE_REMOTE") {
            return Self::connect_remote(None, remote.trim(), get_client_token());
        }
        let unix = connect_local().with_context(|| {
            tr!(
                "無法連線 daemon ({path})",
                path = format!("{:?}", socket_path())
            )
        })?;
        let mut client = Self::over(ConnStream::Unix(unix))?;
        // If a remote token is available, automatically send Hello authentication before the first request.
        if let Some(token) = get_client_token() {
            client.send(&auth_hello(Some(token)))?;
        }
        Ok(client)
    }

    fn over(stream: ConnStream) -> Result<Client> {
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Client { stream, reader })
    }

    /// Connects to the paired host `host` through the local daemon, over the host link between
    /// the two daemons.
    pub fn connect_proxy(host: &str) -> Result<Client> {
        let unix = connect_local().with_context(|| {
            tr!(
                "無法連線 daemon ({path})",
                path = format!("{:?}", socket_path())
            )
        })?;
        let mut client = Self::over(ConnStream::Unix(unix))?;
        if let Some(token) = get_client_token() {
            client.send(&auth_hello(Some(token)))?;
        }
        client.send(&Request::ProxyHost { host: host.into() })?;
        match client.recv()? {
            Frame::Ok { .. } => {}
            Frame::Error { message, .. } => anyhow::bail!(message),
            _ => anyhow::bail!(tr!("daemon 回覆非預期的訊框")),
        }
        // Greets the host's daemon; the link already proved who we are.
        client.send(&auth_hello(None))?;
        Ok(client)
    }

    /// Connects to a remote daemon at the specified TCP address.
    pub fn connect_tcp(addr: &str, token: Option<String>) -> Result<Client> {
        Self::connect_remote(None, addr.trim(), token)
    }

    /// Connects to a remote daemon over Noise (T163). `name` is its `[hosts.<name>]` record,
    /// whose pinned key selects IKpsk2.
    pub fn connect_remote(name: Option<&str>, addr: &str, token: Option<String>) -> Result<Client> {
        let config_path = config_dir().join("config.toml");
        let config = crate::config::Config::load_file(&config_path);
        let pinned = name
            .and_then(|n| config.hosts.get(n))
            .and_then(|r| r.public_key.as_deref())
            .and_then(crate::noise::decode_public_key);
        // Only touched when needed, so a plain token connection creates no key file.
        let local_key = pinned
            .map(|_| crate::noise::StaticKey::load_or_create(&noise_key_path()))
            .transpose()?;
        let dialed = dial(
            || TcpStream::connect(addr).map_err(|e| e.to_string()),
            token.as_deref(),
            pinned.as_ref(),
            local_key.as_ref(),
        )
        .map_err(|e| {
            anyhow::anyhow!(tr!("無法連線遠端 daemon ({addr}): {e}", addr = addr, e = e))
        })?;
        let mut client = Self::over(dialed)?;
        // The handshake already proved the token.
        client.send(&auth_hello(None))?;
        Ok(client)
    }

    pub fn send(&mut self, req: &Request) -> Result<()> {
        let line = encode_line(req)?;
        self.stream.write_all(line.as_bytes())?;
        self.stream.flush()?;
        Ok(())
    }

    /// [`Self::send`] for a request an agent made, so the daemon answers it in English. The
    /// marker is an extra field, which an older daemon ignores.
    pub(crate) fn send_for_agent(&mut self, req: &Request) -> Result<()> {
        let mut value = serde_json::to_value(req)?;
        if let Some(map) = value.as_object_mut() {
            map.insert(FOR_AGENT.into(), true.into());
        }
        let line = encode_line(&value)?;
        self.stream.write_all(line.as_bytes())?;
        self.stream.flush()?;
        Ok(())
    }

    /// Obtains an independently writable stream (for clients that need concurrent read and write, e.g. TUI).
    pub fn try_clone_stream(&self) -> Result<ConnStream> {
        Ok(self.stream.try_clone()?)
    }

    /// Asks the daemon for its version. Only a `Hello` is answered with the `ready` frame, so
    /// this greets the daemon and the connection should be dropped afterwards.
    pub fn daemon_version(&mut self) -> Result<String> {
        self.stream.set_read_timeout(Some(VERSION_QUERY_TIMEOUT))?;
        self.send(&Request::Hello {
            caps: Vec::new(),
            epoch: None,
            client: "version".into(),
            since: None,
            token: get_client_token(),
        })?;
        loop {
            match self.recv()? {
                Frame::Ready { version, .. } => return Ok(version),
                Frame::Error { message, .. } => bail!(message),
                _ => {}
            }
        }
    }

    pub fn recv(&mut self) -> Result<Frame> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("{}", tr!("daemon 已關閉連線"));
        }
        Ok(decode_line(line.trim())?)
    }
}

/// How long to wait for the daemon to say which version it is.
const VERSION_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// The part of a daemon's parse error that serde writes, so it is never translated.
const UNKNOWN_REQUEST_MARKER: &str = "unknown variant";

/// The semver triple of a version string, ignoring the build hash and pre-release tag.
fn release_triple(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['+', '-']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// The daemon's version (without the build hash) when `error` says it did not recognise a
/// request and it is older than `client_version`. `None` keeps the original error.
pub fn outdated_daemon_version(
    error: &str,
    client_version: &str,
    daemon_version: &str,
) -> Option<String> {
    if !error.contains(UNKNOWN_REQUEST_MARKER)
        || release_triple(daemon_version)? >= release_triple(client_version)?
    {
        return None;
    }
    daemon_version.split('+').next().map(str::to_string)
}

/// [`outdated_daemon_version`] for the daemon [`Client::connect`] reaches, asked only when the
/// error is about an unknown request.
pub fn query_older_daemon(error: &str) -> Option<String> {
    query_older_daemon_with(error, || {
        Client::connect().and_then(|mut c| c.daemon_version())
    })
}

fn query_older_daemon_with(
    error: &str,
    daemon_version: impl FnOnce() -> Result<String>,
) -> Option<String> {
    if !error.contains(UNKNOWN_REQUEST_MARKER) {
        return None;
    }
    let version = daemon_version().ok()?;
    outdated_daemon_version(error, env!("CARGO_PKG_VERSION"), &version)
}

/// The `ERTANGLE_REMOTE` address when the daemon in use is on another host.
pub fn remote_daemon_addr() -> Option<String> {
    ertangle_core::env_var("ERTANGLE_REMOTE").map(|r| r.trim().to_string())
}

/// Connects to the local daemon's socket. When the default path leads nowhere (deleted, or
/// another `TMPDIR` than the daemon's), uses the one the lock holder recorded.
pub(crate) fn connect_local() -> std::io::Result<UnixStream> {
    connect_at(
        &socket_path(),
        ertangle_core::env_var_os("ERTANGLE_SOCKET").is_none(),
        state_dir,
    )
}

fn connect_at(
    path: &Path,
    may_look_up: bool,
    state_dir: impl FnOnce() -> PathBuf,
) -> std::io::Result<UnixStream> {
    UnixStream::connect(path).or_else(|e| {
        let recorded = may_look_up
            .then(|| instance::holder(&state_dir())?.socket)
            .flatten();
        match recorded {
            Some(other) if other != path => UnixStream::connect(other),
            _ => Err(e),
        }
    })
}

/// The path of the local daemon's socket as a client finds it, for display.
pub fn client_socket_path() -> PathBuf {
    let path = socket_path();
    if ertangle_core::env_var_os("ERTANGLE_SOCKET").is_some() || UnixStream::connect(&path).is_ok()
    {
        return path;
    }
    instance::holder(&state_dir())
        .and_then(|h| h.socket)
        .unwrap_or(path)
}

/// Waits while a daemon holds the lock, or is restarting, without answering yet. `Ok(true)` when
/// it answered; `Ok(false)` when there is none to wait for.
fn wait_for_existing() -> Result<bool> {
    let dir = state_dir();
    for _ in 0..START_POLLS {
        if instance::holder(&dir).is_none() && !instance::restart_pending(&dir) {
            return Ok(false);
        }
        std::thread::sleep(START_POLL);
        if is_running() {
            return Ok(true);
        }
        if let Some(e) = instance::holder(&dir).and_then(|h| listening_elsewhere(&h)) {
            return Err(e);
        }
    }
    match instance::holder(&dir) {
        Some(holder) => Err(unresponsive(&holder)),
        None => Ok(false),
    }
}

/// The error for a healthy daemon this process cannot reach because `ERTANGLE_SOCKET` points
/// elsewhere: it must not be told to kill it.
pub(crate) fn listening_elsewhere(holder: &instance::Holder) -> Option<anyhow::Error> {
    let wanted = ertangle_core::env_var_os("ERTANGLE_SOCKET")?;
    let socket = holder.socket.as_ref()?;
    let same = std::path::absolute(&wanted).is_ok_and(|w| &w == socket);
    if same || UnixStream::connect(socket).is_err() {
        return None;
    }
    Some(anyhow::anyhow!(tr!(
        "daemon (pid {pid}) 正在 {sock} 監聽，與 ERTANGLE_SOCKET ({wanted}) 不同，請改用該路徑或取消 ERTANGLE_SOCKET",
        pid = holder.pid_text(),
        sock = format!("{socket:?}"),
        wanted = format!("{wanted:?}")
    )))
}

fn unresponsive(holder: &instance::Holder) -> anyhow::Error {
    anyhow::anyhow!(tr!(
        "daemon (pid {pid}) 仍在執行但沒有回應，確認後可用 `kill {pid}` 結束它再重試",
        pid = holder.pid_text()
    ))
}

const START_POLL: Duration = Duration::from_millis(50);
const START_POLLS: u32 = 120;

/// Whether the daemon is running.
pub fn is_running() -> bool {
    Client::connect().is_ok()
}

/// Sends a request to a stream (for clients holding the write half).
pub fn send_request(stream: &mut ConnStream, req: &Request) -> Result<()> {
    let line = encode_line(req)?;
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    Ok(())
}

/// Ensures the daemon is running; if not, starts it in the background and waits for the socket to be ready.
pub fn ensure_daemon() -> Result<()> {
    if is_running() {
        return Ok(());
    }
    if ertangle_core::env_var_os("ERTANGLE_REMOTE").is_some() {
        bail!(
            "{}",
            tr!("無法連線至 ERTANGLE_REMOTE 指定的遠端 daemon (請確認對方 daemon 以 --listen 或 [listen] 開啟遠端監聽，且位址與 token 正確)")
        );
    }
    if wait_for_existing()? {
        return Ok(());
    }
    let sock = socket_path();
    if let Some(dir) = sock.parent() {
        if dir == runtime_dir() {
            crate::server::ensure_private_dir(dir)?;
        }
    }
    let exe = crate::current_exe_path().with_context(|| tr!("取得自身執行檔路徑失敗"))?;
    let log_dir = state_dir();
    // Create the log directory; if it already exists or creation fails, it will be handled when opening the log file
    let _ = fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("daemon.log");
    let err_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path);
    let mut cmd = Command::new(exe);
    cmd.arg("daemon")
        .env(crate::DETACH_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    crate::apply_daemon_malloc_env(&mut cmd);
    if let Ok(f) = err_file {
        cmd.stderr(f);
    } else {
        cmd.stderr(Stdio::null());
    }
    let mut child = cmd.spawn().with_context(|| tr!("無法啟動 daemon"))?;
    let mut exited = false;
    for _ in 0..START_POLLS {
        std::thread::sleep(START_POLL);
        if is_running() {
            return Ok(());
        }
        if exited {
            continue;
        }
        if let Ok(Some(status)) = child.try_wait() {
            // Lost to a daemon someone else started at the same moment: wait for that one.
            if instance::holder(&state_dir()).is_some() {
                exited = true;
                continue;
            }
            let detail = fs::read_to_string(&log_path)
                .ok()
                .and_then(|s| {
                    s.lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            if detail.is_empty() {
                bail!("{}", tr!("daemon 異常退出 ({status})", status = status));
            } else {
                bail!("{}", tr!("daemon 啟動失敗：{detail}", detail = detail));
            }
        }
    }
    if let Some(holder) = instance::holder(&state_dir()) {
        return Err(unresponsive(&holder));
    }
    bail!(
        "{}",
        tr!(
            "daemon 啟動逾時 ({path})",
            path = format!("{:?}", socket_path())
        )
    )
}

#[cfg(test)]
mod connect_tests {
    use super::connect_at;
    use crate::instance;
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    #[test]
    fn the_recorded_socket_is_used_only_when_allowed_and_held() {
        let dir = ertangle_test_support::temp_dir("ertangle-connect");
        let (missing, real) = (dir.join("missing.sock"), dir.join("real.sock"));
        let _listener = UnixListener::bind(&real).unwrap();
        let connect = |may| connect_at(&missing, may, || dir.clone());
        assert!(connect(true).is_err(), "no lock");
        let lock = instance::try_lock(&dir, Duration::ZERO).unwrap().unwrap();
        lock.record(&real).unwrap();
        assert!(connect(true).is_ok());
        assert!(connect(false).is_err(), "ERTANGLE_SOCKET was set");
        drop(lock);
        assert!(connect(true).is_err(), "the recorded path is stale");
    }
}

#[cfg(test)]
mod version_tests {
    use super::{outdated_daemon_version, query_older_daemon_with};

    const UNKNOWN: &str = "無法解析請求：unknown variant `frob`, expected one of `hello`";

    #[test]
    fn an_older_daemon_is_reported_without_its_build_hash() {
        assert_eq!(
            outdated_daemon_version(UNKNOWN, "1.17.0", "1.16.0+abc1234").as_deref(),
            Some("1.16.0")
        );
        assert_eq!(
            outdated_daemon_version(UNKNOWN, "1.10.0", "1.9.3").as_deref(),
            Some("1.9.3")
        );
    }

    #[test]
    fn equal_newer_or_unreadable_versions_keep_the_error() {
        for daemon in ["1.17.0+abc", "1.18.0", "garbage", "1.16"] {
            assert_eq!(outdated_daemon_version(UNKNOWN, "1.17.0", daemon), None);
        }
    }

    #[test]
    fn a_failed_version_query_keeps_the_error() {
        assert_eq!(
            query_older_daemon_with(UNKNOWN, || anyhow::bail!("no daemon")),
            None
        );
        assert_eq!(
            query_older_daemon_with(UNKNOWN, || Ok("0.1.0".into())).as_deref(),
            Some("0.1.0")
        );
    }

    #[test]
    fn other_errors_are_kept() {
        assert_eq!(
            outdated_daemon_version("session not found", "1.17.0", "1.16.0"),
            None
        );
    }
}
