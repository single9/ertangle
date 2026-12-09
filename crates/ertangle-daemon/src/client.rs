//! Connection transport (Unix socket / TCP) and client side.

use super::*;
use tr::tr;

// ---------------------------------------------------------------------------
// Dual-mode connection transport (Unix Socket + M5 TCP Remote)
// ---------------------------------------------------------------------------

pub enum ConnStream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl ConnStream {
    pub fn try_clone(&self) -> std::io::Result<ConnStream> {
        match self {
            ConnStream::Unix(u) => Ok(ConnStream::Unix(u.try_clone()?)),
            ConnStream::Tcp(t) => Ok(ConnStream::Tcp(t.try_clone()?)),
        }
    }
}

impl Read for ConnStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            ConnStream::Unix(u) => u.read(buf),
            ConnStream::Tcp(t) => t.read(buf),
        }
    }
}

impl Write for ConnStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            ConnStream::Unix(u) => u.write(buf),
            ConnStream::Tcp(t) => t.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            ConnStream::Unix(u) => u.flush(),
            ConnStream::Tcp(t) => t.flush(),
        }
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
        let stream = if let Some(remote) = ertangle_core::env_var("ERTANGLE_REMOTE") {
            let tcp = TcpStream::connect(remote.trim())
                .with_context(|| tr!("無法連線遠端 daemon ({remote})", remote = remote))?;
            ConnStream::Tcp(tcp)
        } else {
            let unix = UnixStream::connect(socket_path()).with_context(|| {
                tr!(
                    "無法連線 daemon ({path})",
                    path = format!("{:?}", socket_path())
                )
            })?;
            ConnStream::Unix(unix)
        };
        let reader = BufReader::new(stream.try_clone()?);
        let mut client = Client { stream, reader };
        // If a remote token is available, automatically send Hello authentication before the first request.
        if let Some(token) = get_client_token() {
            client.send(&Request::Hello {
                caps: Vec::new(),
                epoch: None,
                client: "auth".into(),
                since: None,
                token: Some(token),
            })?;
        }
        Ok(client)
    }

    /// Connects to a remote daemon at the specified TCP address.
    pub fn connect_tcp(addr: &str, token: Option<String>) -> Result<Client> {
        let tcp = TcpStream::connect(addr.trim())
            .with_context(|| tr!("無法連線遠端 daemon ({addr})", addr = addr))?;
        let stream = ConnStream::Tcp(tcp);
        let reader = BufReader::new(stream.try_clone()?);
        let mut client = Client { stream, reader };
        if let Some(token) = token {
            client.send(&Request::Hello {
                caps: Vec::new(),
                epoch: None,
                client: "auth".into(),
                since: None,
                token: Some(token),
            })?;
        }
        Ok(client)
    }

    pub fn send(&mut self, req: &Request) -> Result<()> {
        let line = encode_line(req)?;
        self.stream.write_all(line.as_bytes())?;
        self.stream.flush()?;
        Ok(())
    }

    /// Obtains an independently writable stream (for clients that need concurrent read and write, e.g. TUI).
    pub fn try_clone_stream(&self) -> Result<ConnStream> {
        Ok(self.stream.try_clone()?)
    }

    pub fn recv(&mut self) -> Result<Frame> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("{}", tr!("daemon 已關閉連線"));
        }
        Ok(decode_line(line.trim())?)
    }
}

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
    cmd.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null());
    crate::apply_daemon_malloc_env(&mut cmd);
    if let Ok(f) = err_file {
        cmd.stderr(f);
    } else {
        cmd.stderr(Stdio::null());
    }
    let mut child = cmd.spawn().with_context(|| tr!("無法啟動 daemon"))?;
    for _ in 0..120 {
        std::thread::sleep(Duration::from_millis(50));
        if is_running() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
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
    bail!(
        "{}",
        tr!(
            "daemon 啟動逾時 ({path})",
            path = format!("{:?}", socket_path())
        )
    )
}
