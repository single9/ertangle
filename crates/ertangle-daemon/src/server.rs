//! Server: connection handling, remote mode authentication, and daemon main loop.

use super::*;
use crate::async_net::LinkHandle;
use crate::config::Config;
use crate::noise::Pattern;
use crate::xhost_noise::{Accepted, Identity, InboundLink, Session};
use crate::xhost_reverse::RouteGuard;
use tr::tr;

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

/// Longest request line accepted before the peer has authenticated (a `Hello` is far smaller).
const MAX_UNAUTH_LINE_LEN: usize = 64 * 1024;
/// Longest request line accepted afterwards; leaves room for base64 image attachments.
pub(crate) const MAX_LINE_LEN: usize = 64 * 1024 * 1024;

/// `read_line` that fails with `InvalidData` once the line exceeds `max` bytes, so a peer that
/// never sends a newline cannot make the daemon allocate without bound.
pub(crate) fn read_line_capped<R: BufRead>(
    reader: &mut R,
    line: &mut String,
    max: usize,
) -> std::io::Result<usize> {
    let limit = u64::try_from(max).map_or(u64::MAX, |m| m.saturating_add(1));
    let mut bytes = Vec::new();
    let read = reader.take(limit).read_until(b'\n', &mut bytes)?;
    let invalid = |msg: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_string());
    // Checked before UTF-8 decoding: the cut may fall inside a character.
    if read > max {
        return Err(invalid("line exceeds the size limit"));
    }
    line.push_str(std::str::from_utf8(&bytes).map_err(|_| invalid("line is not valid UTF-8"))?);
    Ok(read)
}

pub(crate) fn handle_conn(
    shared: Arc<Shared>,
    stream: ConnStream,
    require_auth: bool,
) -> Result<()> {
    // Remote connections may arrive inside a Noise session, which then carries the identity.
    if !require_auth {
        let reader = BufReader::new(stream.try_clone()?);
        return serve_conn(shared, stream, reader, None, false);
    }
    match shared.accept_transport(stream)? {
        Some(Accepted::Conn(stream, noise)) => {
            let reader = BufReader::new(stream.try_clone()?);
            serve_conn(shared, stream, reader, noise, true)
        }
        Some(Accepted::Link(link)) => {
            serve_link(&shared, link);
            Ok(())
        }
        None => Ok(()),
    }
}

/// Serves each stream of a paired host's link on its own thread, until the link ends.
fn serve_link(shared: &Arc<Shared>, inbound: InboundLink) {
    let InboundLink {
        link,
        incoming,
        identity,
    } = inbound;
    let mut link = Some(link);
    let mut route = None;
    let mut confirmed = false;
    loop {
        let stream = match incoming.accept(LINK_TICK) {
            Ok(Some(stream)) => ConnStream::Mux(Arc::new(stream)),
            Ok(None) => continue,
            Err(_) => break,
        };
        // A stream proves the token, so the link is now a way back to its host.
        confirmed = true;
        if let (Identity::Peer(host), Some(link)) = (&identity, link.take()) {
            route = Some(RouteGuard::register(shared, host, link));
        }
        let session = Session {
            identity: identity.clone(),
            pattern: Pattern::IkLink,
        };
        let shared = Arc::clone(shared);
        let spawned = std::thread::Builder::new()
            .name("xhost-stream".into())
            .spawn(move || {
                let served = stream.try_clone().map_err(Into::into).and_then(|read| {
                    let reader = BufReader::new(read);
                    serve_conn(shared, stream, reader, Some(session), true)
                });
                if let Err(e) = served {
                    tracing::debug!("主機連結的串流結束：{e}");
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("無法建立串流執行緒：{e}");
        }
    }
    // IKpsk2 proves the token only with the first record: none opened means a wrong one.
    if !confirmed && !link.as_ref().is_some_and(LinkHandle::is_confirmed) {
        shared.audit_noise_failure("unconfirmed", None);
    }
    drop(route);
}

/// Writes a connection's outgoing frames on a thread of its own, until its senders are gone.
pub(crate) fn spawn_writer(mut writer: ConnStream, rx: ClientRx) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for frame in rx {
            match encode_line(&frame) {
                Ok(line) => {
                    if writer.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                    // Flush buffer after each frame write; outer loop detects disconnection
                    let _ = writer.flush();
                }
                Err(_) => break,
            }
        }
    })
}

/// Serves one line-protocol connection: a socket or a stream of a host link. `reader` reads
/// from `stream` and may already hold bytes of it.
pub(crate) fn serve_conn(
    shared: Arc<Shared>,
    stream: ConnStream,
    mut reader: BufReader<ConnStream>,
    noise: Option<Session>,
    require_auth: bool,
) -> Result<()> {
    let blob_stream = stream.try_clone()?;
    let stream_closer = stream.try_clone().ok();
    let writer = stream;
    let (tx, rx) = client_channel(stream_closer);
    if let Some(session) = &noise {
        tx.set_transport_identity(session.identity.clone());
    }

    // A local client may ask to have this connection proxied to another host.
    let proxy_writer = match &writer {
        ConnStream::Unix(u) if !require_auth => Some(u.try_clone()?),
        _ => None,
    };
    let writer_thread = spawn_writer(writer, rx);
    // Until something but the authentication greeting arrives, nothing else holds `tx`.
    let mut pristine = true;
    let mut first_line = true;

    // Remote connections always require authentication; fail closed when no token is configured (never allow silently).
    let mut authenticated = !require_auth;
    // The PAKE pairing this unauthenticated connection started, released when it goes away.
    let mut pairing = PairingGuard {
        shared: &shared,
        pair_id: None,
    };
    // The paired host behind this connection, so revoke / forget can drop it (T165).
    let mut peer_conn = crate::xhost_peers::PeerConn::new(&shared);

    let mut line = String::new();
    loop {
        line.clear();
        let max_len = if authenticated {
            MAX_LINE_LEN
        } else {
            MAX_UNAUTH_LINE_LEN
        };
        let read = read_line_capped(&mut reader, &mut line, max_len);
        // IKpsk2 proves the token only with the first record: a failure here is a wrong one.
        // A link's stream only exists once the link proved the token.
        let unproven = noise.as_ref().is_some_and(|s| s.pattern != Pattern::IkLink);
        if !authenticated && unproven && !matches!(read, Ok(n) if n > 0) {
            shared.audit_noise_failure("unconfirmed", None);
        }
        if read? == 0 {
            break;
        }
        // Buffered lines of a dropped host must not be served after the socket was shut down.
        if peer_conn.dropped() {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }
        match decode_line::<Request>(line.trim()) {
            Ok(req) => {
                let first = std::mem::replace(&mut first_line, false);
                if first
                    && matches!(req, Request::ClientStream)
                    && noise.as_ref().is_some_and(|s| s.pattern == Pattern::IkLink)
                {
                    shared.open_as_client_stream(&blob_stream, noise.as_ref(), "direct")?;
                    continue;
                }
                if pristine {
                    if let (Request::ProxyHost { host }, Some(local)) = (&req, &proxy_writer) {
                        match shared.open_client_stream(host) {
                            Ok(remote) => {
                                tx.send(Frame::Ok { note: None });
                                let local = ConnStream::Unix(local.try_clone()?);
                                drop((tx, peer_conn));
                                // Nothing else may be written until the reply is out.
                                if writer_thread.join().is_err() {
                                    return Ok(());
                                }
                                let pending = reader.buffer().to_vec();
                                return crate::xhost_proxy::pipe(local, &pending, remote, host)
                                    .map_err(Into::into);
                            }
                            Err(e) => {
                                tx.send(Frame::error(e));
                                continue;
                            }
                        }
                    }
                    pristine = matches!(&req, Request::Hello { client, .. } if client == "auth");
                }
                if !authenticated {
                    if let Request::Hello { ref token, .. } = req {
                        let plaintext = require_auth && noise.is_none();
                        if plaintext {
                            shared.audit_noise_failure("plaintext_refused", None);
                            std::thread::sleep(AUTH_FAIL_DELAY);
                            let _ = tx.send(Frame::error(tr!("本主機要求加密連線，請升級用戶端")));
                            break;
                        }
                        let authenticate = || match &noise {
                            Some(session) => shared.authenticate_noise(&session.identity),
                            None => shared.authenticate_hello(token.as_deref()),
                        };
                        match authenticate() {
                            AuthResult::SharedToken => {
                                authenticated = true;
                            }
                            AuthResult::Peer { host } => {
                                authenticated = true;
                                tx.set_peer_host(&host);
                                peer_conn.bind(&host, &tx);
                                // Rechecked after binding: a revoke that raced this `Hello`
                                // either sees the bound connection or is seen here.
                                if !matches!(authenticate(), AuthResult::Peer { .. }) {
                                    break;
                                }
                            }
                            AuthResult::Rejected { revoked_host } => {
                                if let Some(host) = revoked_host {
                                    let mut entry = crate::xhost::audit_entry(
                                        "relay_auth",
                                        "rejected",
                                        &host,
                                        "",
                                        "",
                                    );
                                    entry.reason = Some("revoked".into());
                                    shared.audit(entry);
                                }
                                // Delay response before closing after auth failure to slow down brute-force attempts.
                                std::thread::sleep(AUTH_FAIL_DELAY);
                                // Notify client of auth failure; ignore if connection closed
                                let _ = tx.send(Frame::error(tr!(
                                    "遠端認證失敗：請設定正確的 ERTANGLE_TOKEN"
                                )));
                                break;
                            }
                        }
                        if authenticated {
                            shared.audit_transport(&tx, noise.as_ref());
                        }
                    } else if let Request::PairInit { ref origin_host } = req {
                        // One pairing per connection, from a peer with a known address.
                        let ip = blob_stream.peer_ip();
                        let Some(ip) = ip.filter(|_| pairing.pair_id.is_none()) else {
                            break;
                        };
                        pairing.pair_id =
                            crate::xhost_pake::handle_pair_init(&shared, &tx, ip, origin_host);
                        if pairing.pair_id.is_none() {
                            break;
                        }
                        continue;
                    } else if let Request::PairConfirm {
                        ref pair_id,
                        ref spake_msg,
                        ref confirm_tag,
                        ref public_key,
                        ref listen_addr,
                        reverse_channel,
                    } = req
                    {
                        crate::xhost_pake::handle_pair_confirm(
                            &shared,
                            &tx,
                            pairing.pair_id.as_deref(),
                            pair_id,
                            spake_msg,
                            confirm_tag,
                            public_key.as_deref(),
                            listen_addr.as_deref().or(reverse_channel.then_some("")),
                        );
                        break;
                    } else {
                        std::thread::sleep(AUTH_FAIL_DELAY);
                        // Notify client of auth failure; ignore if connection closed
                        let _ =
                            tx.send(Frame::error(tr!("未認證的遠端連線：請先送 Hello 帶 token")));
                        break;
                    }
                }
                if require_auth {
                    peer_conn.note_request();
                }
                if let Request::XferRelay {
                    origin_host,
                    project_root,
                    project_name,
                    req_id,
                    payload,
                    blob_len: Some(len),
                } = req
                {
                    // Close on any violation: after a bad blob header the byte stream cannot be
                    // resynchronised, so continuing would misread the payload as requests.
                    match read_xfer_blob(&mut reader, &blob_stream, len, &payload) {
                        Ok(blob) => {
                            shared.handle_xfer_relay(
                                &tx,
                                &origin_host,
                                crate::xfer::ProjectRef {
                                    root: &project_root,
                                    name: project_name.as_deref(),
                                },
                                req_id,
                                &payload,
                                Some(blob),
                            );
                        }
                        Err(e) => {
                            tracing::warn!("二進位區塊被拒：{e}");
                            let _ = tx.send(Frame::error(tr!("二進位區塊被拒：{e}", e = e)));
                            break;
                        }
                    }
                    continue;
                }
                let _english =
                    crate::client::is_for_agent(line.trim()).then(ertangle_core::i18n::agent_scope);
                // A panic in a single request only drops this connection without affecting the daemon or other sessions.
                let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    shared.handle(&tx, req)
                }));
                if handled.is_err() {
                    tracing::error!("處理請求時 panic，中斷此連線");
                    // Notify client of internal server error; ignore if connection closed
                    let _ = tx.send(Frame::error(tr!("daemon 處理請求時發生內部錯誤")));
                    break;
                }
            }
            Err(e) => {
                // Notify client of request parse failure; ignore if connection closed
                let _ = tx.send(Frame::error(tr!("無法解析請求：{e}", e = e)));
            }
        }
    }
    Ok(())
}

struct PairingGuard<'a> {
    shared: &'a Arc<Shared>,
    pair_id: Option<String>,
}

impl Drop for PairingGuard<'_> {
    fn drop(&mut self) {
        // A no-op once the pairing was confirmed or expired.
        if let Some(id) = self.pair_id.take() {
            crate::xhost_pake::abort_pairing(self.shared, &id);
        }
    }
}

/// Reads and validates the raw bytes behind a blob `XferRelay` line (T156). The announced length
/// is checked against the limit before anything is allocated or read.
pub(crate) fn read_xfer_blob(
    reader: &mut BufReader<ConnStream>,
    stream: &ConnStream,
    len: u32,
    payload: &str,
) -> Result<Vec<u8>, String> {
    use crate::xfer_codec::{read_blob, verify_blob, BLOB_READ_TIMEOUT, MAX_BLOB_LEN};
    let len = usize::try_from(len).map_err(|e| e.to_string())?;
    if len > MAX_BLOB_LEN {
        return Err(format!("blob length {len} exceeds limit {MAX_BLOB_LEN}"));
    }
    let set_timeout = |left: Duration| {
        let _ = stream.set_read_timeout(Some(left)); // a failure only loses the finer-grained timeout
    };
    let result = read_blob(
        reader,
        len,
        std::time::Instant::now() + BLOB_READ_TIMEOUT,
        set_timeout,
    );
    // Back to blocking reads for the control lines.
    let _ = stream.set_read_timeout(None);
    let blob = result?;
    verify_blob(payload, &blob).map_err(|e| match stream {
        ConnStream::Mux(s) => format!("{e} (stream {})", s.id()),
        _ => e,
    })?;
    Ok(blob)
}

/// How often a link's accept loop wakes without a new stream.
const LINK_TICK: Duration = Duration::from_secs(60);

/// Delay before replying and closing the connection after an authentication failure.
pub(crate) const AUTH_FAIL_DELAY: Duration = Duration::from_millis(500);

/// Constant-time token comparison (byte-by-byte XOR accumulation; still scans full length on length mismatch).
pub(crate) fn token_matches(given: Option<&str>, expected: &str) -> bool {
    let Some(given) = given else { return false };
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    let mut diff: usize = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

/// Security options for remote listening.
#[derive(Debug, Default, Clone)]
pub struct RemoteOptions {
    /// `--listen host:port`
    pub listen: Option<String>,
    /// `--web host:port` (Web companion HTTP/WebSocket)
    pub web: Option<String>,
    /// `--web-port <port>` (custom port for Web companion)
    pub web_port: Option<u16>,
    /// Deprecated `--token`
    pub token: Option<String>,
    /// `--token-file <path>` (permissions must be 0600)
    pub token_file: Option<PathBuf>,
    /// Allow binding to non-loopback addresses
    pub insecure_listen_public: bool,
    /// `--keep-awake` / `--no-keep-awake`; when `None`, uses global config `[power] keep_awake`.
    pub keep_awake: Option<bool>,
}

/// Returns whether the given IP belongs to the Tailscale CGNAT/ULA range (IPv4 100.64.0.0/10 or IPv6 fd7a:115c:a1e0::/48).
pub fn is_tailscale_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let oct = v4.octets();
            oct[0] == 100 && (64..=127).contains(&oct[1])
        }
        std::net::IpAddr::V6(v6) => {
            let seg = v6.segments();
            seg[0] == 0xfd7a && seg[1] == 0x115c && seg[2] == 0xa1e0
        }
    }
}

/// Detects the local Tailscale IPv4 address (runs `tailscale ip -4` or reads `ERTANGLE_TEST_TAILSCALE_IP`).
pub fn detect_tailscale_ip() -> Result<std::net::Ipv4Addr> {
    if let Some(ip_env) = ertangle_core::env_var("ERTANGLE_TEST_TAILSCALE_IP") {
        let trimmed = ip_env.trim();
        if !trimmed.is_empty() {
            return trimmed
                .parse()
                .with_context(|| tr!("ERTANGLE_TEST_TAILSCALE_IP 位址無效：{ip}", ip = trimmed));
        }
    }
    let output = std::process::Command::new("tailscale")
        .args(["ip", "-4"])
        .output()
        .with_context(|| tr!("無法執行 tailscale 指令，請確認已安裝並加入 PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "{}",
            tr!("取得 Tailscale IP 失敗：{stderr}", stderr = stderr.trim())
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let ip_str = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(str::trim)
        .ok_or_else(|| anyhow::anyhow!(tr!("tailscale ip -4 未輸出有效 IP")))?;
    let ip: std::net::Ipv4Addr = ip_str
        .parse()
        .with_context(|| tr!("Tailscale 輸出的 IP 無效：{ip_str}", ip_str = ip_str))?;
    Ok(ip)
}

/// Parses the `--listen` spec:
/// supports `tailscale` (default port 7420), `tailscale:<port>`, and standard `host:port`.
/// Returns `(resolved host:port, whether it is in the Tailscale range)`.
pub fn resolve_listen_addr(spec: &str) -> Result<(String, bool)> {
    if spec == "tailscale" || spec.starts_with("tailscale:") {
        let port: u16 = if spec == "tailscale" {
            7420
        } else {
            let port_str = &spec["tailscale:".len()..];
            port_str
                .parse()
                .with_context(|| tr!("無效的 port 設定：{port_str}", port_str = port_str))?
        };
        let ip = detect_tailscale_ip()?;
        return Ok((format!("{ip}:{port}"), true));
    }

    use std::net::ToSocketAddrs;
    let addrs: Vec<_> = spec
        .to_socket_addrs()
        .with_context(|| tr!("無法解析監聽位址 {spec}", spec = spec))?
        .collect();
    if addrs.is_empty() {
        bail!("{}", tr!("無法解析監聽位址 {spec}", spec = spec));
    }
    let all_tailscale = addrs.iter().all(|a| is_tailscale_ip(a.ip()));
    Ok((spec.to_string(), all_tailscale))
}

/// Applies a custom port to an address spec.
pub fn apply_port_to_spec(spec: &str, port: u16) -> String {
    let s = spec.trim();
    if s == "tailscale"
        || s.starts_with("tailscale:")
        || s.chars().all(|c| c.is_ascii_digit())
        || s.starts_with(':')
    {
        format!("tailscale:{port}")
    } else if let Some((host, _)) = s.rsplit_once(':') {
        format!("{host}:{port}")
    } else {
        format!("{s}:{port}")
    }
}

/// Parses the `--web` spec:
/// supports `tailscale` (default port 7421), `tailscale:<port>`, bare ports (e.g. `8080` or `:8080`), and standard `host:port`.
pub fn resolve_web_addr(spec: &str) -> Result<(String, bool)> {
    let trimmed = spec.trim();
    if trimmed == "tailscale" || trimmed.starts_with("tailscale:") {
        let port: u16 = if trimmed == "tailscale" {
            7421
        } else {
            let port_str = &trimmed["tailscale:".len()..];
            port_str
                .parse()
                .with_context(|| tr!("無效的 port 設定：{port_str}", port_str = port_str))?
        };
        let ip = detect_tailscale_ip()?;
        return Ok((format!("{ip}:{port}"), true));
    }

    // If the spec is a bare number (e.g. "8080") or starts with ":" (e.g. ":8080")
    let port_candidate = if let Some(stripped) = trimmed.strip_prefix(':') {
        stripped.parse::<u16>().ok()
    } else {
        trimmed.parse::<u16>().ok()
    };
    if let Some(port) = port_candidate {
        return match detect_tailscale_ip() {
            Ok(ip) => Ok((format!("{ip}:{port}"), true)),
            Err(_) => Ok((format!("127.0.0.1:{port}"), false)),
        };
    }

    use std::net::ToSocketAddrs;
    let socket_spec = if !trimmed.contains(':') {
        format!("{trimmed}:7421")
    } else {
        trimmed.to_string()
    };
    let addrs: Vec<_> = socket_spec
        .to_socket_addrs()
        .with_context(|| tr!("無法解析 Web 監聽位址 {spec}", spec = spec))?
        .collect();
    if addrs.is_empty() {
        bail!("{}", tr!("無法解析 Web 監聽位址 {spec}", spec = spec));
    }
    let all_tailscale = addrs.iter().all(|a| is_tailscale_ip(a.ip()));
    Ok((socket_spec, all_tailscale))
}

/// Reads a token file; requires no group/other permissions.
pub fn read_token_file(path: &Path) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(path)
        .with_context(|| tr!("讀取 token 檔 {path} 失敗", path = format!("{path:?}")))?;
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "{}",
            tr!(
                "token 檔 {path} 權限過寬，請執行 chmod 600",
                path = format!("{path:?}")
            )
        );
    }
    let t = fs::read_to_string(path)?.trim().to_string();
    if t.is_empty() {
        bail!(
            "{}",
            tr!("token 檔 {path} 是空的", path = format!("{path:?}"))
        );
    }
    Ok(t)
}

fn generate_secure_token() -> String {
    match crate::util::random_bytes::<32>() {
        Ok(bytes) => crate::xfer_codec::hex(&bytes),
        Err(_) => format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
    }
}

/// Gets or auto-creates the default remote token file (`~/.local/state/ertangle/remote.token`, mode 0600).
pub fn get_or_create_default_token() -> Result<String> {
    get_or_create_token(default_token_path())
}

fn get_or_create_token(path: std::path::PathBuf) -> Result<String> {
    if path.exists() {
        return read_token_file(&path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        // Ensure parent directory is private; ignore on non-Unix or failure
        let _ = ensure_private_dir(parent);
    }
    let token = generate_secure_token();
    use std::os::unix::fs::OpenOptionsExt;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(token.as_bytes())?;
            file.write_all(b"\n")?;
            tracing::info!("已自動產生遠端 Token 並儲存至 {path:?}");
            eprintln!(
                "{}",
                tr!(
                    "已自動產生遠端 Token 並儲存至 {path}",
                    path = format!("{path:?}")
                )
            );
            Ok(token)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_token_file(&path),
        Err(e) => {
            Err(e).with_context(|| tr!("建立 token 檔 {path} 失敗", path = format!("{path:?}")))
        }
    }
}

/// Gets the client auth token: prefers `ERTANGLE_TOKEN` env var, falling back to default `remote.token`.
pub fn get_client_token() -> Option<String> {
    if let Some(token) = ertangle_core::env_var("ERTANGLE_TOKEN") {
        let t = token.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    let default_path = default_token_path();
    if default_path.exists() {
        if let Ok(t) = read_token_file(&default_path) {
            return Some(t);
        }
    }
    None
}

/// Resolves token source: `--token-file` > `--token` (deprecated) > `ERTANGLE_TOKEN`.
/// If remote listening (`opts.listen.is_some()`) or Web companion is enabled and none of the above is set, reads or creates `remote.token`.
pub(crate) fn resolve_token(opts: &RemoteOptions, cfg: &Config) -> Result<Option<String>> {
    let env_token = ertangle_core::env_var("ERTANGLE_TOKEN");
    resolve_token_from(opts, cfg, env_token, default_token_path)
}

/// [`resolve_token`] with the environment's token and default token file passed in.
pub(crate) fn resolve_token_from(
    opts: &RemoteOptions,
    cfg: &Config,
    env_token: Option<String>,
    token_path: impl FnOnce() -> std::path::PathBuf,
) -> Result<Option<String>> {
    if let Some(p) = &opts.token_file {
        return read_token_file(p).map(Some);
    }
    if let Some(t) = opts.token.clone().filter(|t| !t.is_empty()) {
        tracing::warn!("--token 已棄用 (會出現在 ps 輸出)；請改用 ERTANGLE_TOKEN 或 --token-file");
        eprintln!(
            "{}",
            tr!("警告：--token 已棄用 (會出現在 ps 輸出)；請改用 ERTANGLE_TOKEN 或 --token-file")
        );
        return Ok(Some(t));
    }
    if let Some(t) = env_token.map(|s| s.trim().to_string()) {
        if !t.is_empty() {
            return Ok(Some(t));
        }
    }
    if opts.listen.is_some() || opts.web.is_some() || cfg.web.is_enabled() {
        let token = get_or_create_token(token_path())?;
        return Ok(Some(token));
    }
    Ok(None)
}

/// Token file the daemon authenticates with, mirroring [`resolve_token`]'s precedence;
/// `None` when the token comes from `--token` or `ERTANGLE_TOKEN`.
pub(crate) fn token_source_path(opts: &RemoteOptions) -> Option<std::path::PathBuf> {
    if let Some(p) = &opts.token_file {
        return Some(p.clone());
    }
    let env_set = ertangle_core::env_var("ERTANGLE_TOKEN").is_some_and(|t| !t.trim().is_empty());
    let flag_set = opts.token.as_deref().is_some_and(|t| !t.is_empty());
    (!env_set && !flag_set).then(default_token_path)
}

/// Validates `--listen` config: requires a token; non-loopback and non-Tailscale addresses require `insecure_listen_public`.
pub(crate) fn validate_listen(addr: &str, has_token: bool, insecure_public: bool) -> Result<()> {
    use std::net::ToSocketAddrs;
    if !has_token {
        bail!(
            "{}",
            tr!("--listen 需要認證 token：請設定 ERTANGLE_TOKEN 或 --token-file <path>")
        );
    }
    let addrs: Vec<_> = addr
        .to_socket_addrs()
        .with_context(|| tr!("無法解析監聽位址 {addr}", addr = addr))?
        .collect();
    let all_safe = !addrs.is_empty()
        && addrs
            .iter()
            .all(|a| a.ip().is_loopback() || is_tailscale_ip(a.ip()));
    if !all_safe {
        if !insecure_public {
            bail!(
                "{}",
                tr!(
                    "--listen {addr} 不是 loopback 或 Tailscale 位址；TCP 為明文傳輸。\
                     建議綁 127.0.0.1、Tailscale 或搭配 SSH 轉發；若確定要公開，加上 --insecure-listen-public",
                    addr = addr
                )
            );
        }
        eprintln!(
            "{}",
            tr!(
                "警告：daemon 以明文 TCP 對非 loopback/Tailscale 位址 {addr} 開放，token 與內容可被側錄",
                addr = addr
            )
        );
        tracing::warn!("明文 TCP 監聽於非 loopback/Tailscale 位址：{addr}");
    }
    Ok(())
}

/// Ensures the socket directory exists, is owned by the current user, and is not accessible to others (created with 0700).
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                bail!("{}", tr!("{dir} 不是目錄", dir = format!("{dir:?}")));
            }
            let me = nix::unistd::geteuid().as_raw();
            if meta.uid() != me {
                bail!(
                    "{}",
                    tr!(
                        "{dir} 不屬於目前使用者 (uid {uid})，拒絕啟動",
                        dir = format!("{dir:?}"),
                        uid = meta.uid()
                    )
                );
            }
            if meta.permissions().mode() & 0o077 != 0 {
                // Owned by us (e.g. created with 755 by an older version): tighten directly instead of requiring manual user action.
                tracing::warn!("{dir:?} 權限過寬，已改為 0700");
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).with_context(|| {
                    tr!(
                        "無法將 {dir} 改為 0700，請手動 chmod 700",
                        dir = format!("{dir:?}")
                    )
                })?;
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dir)
                .with_context(|| tr!("建立 {dir} 失敗", dir = format!("{dir:?}")))
        }
        Err(e) => Err(e.into()),
    }
}

/// Runs the daemon in the foreground (binds only the local Unix socket by default).
pub fn run() -> Result<()> {
    run_with_options(None, None)
}

/// Compatibility entry point: equivalent to [`run_remote`] without public listening.
pub fn run_with_options(listen_tcp: Option<String>, token: Option<String>) -> Result<()> {
    run_remote(RemoteOptions {
        listen: listen_tcp,
        token,
        ..Default::default()
    })
}

/// Fills unset listener options from `[listen]`; explicit CLI options always win.
pub(crate) fn apply_listen_config(mut opts: RemoteOptions, cfg: &Config) -> RemoteOptions {
    if opts.listen.is_none() && cfg.listen.is_enabled() {
        opts.listen = Some(cfg.listen.resolved_addr());
    }
    if opts.token_file.is_none() && opts.token.is_none() {
        opts.token_file = cfg.listen.token_path();
    }
    opts.insecure_listen_public |= cfg.listen.allow_public();
    opts
}

/// Runs the daemon in the foreground, optionally opening a TCP remote listener (M5, with security checks).
pub fn run_remote(opts: RemoteOptions) -> Result<()> {
    // Checked before the addresses are resolved: with a daemon already running there is nothing to
    // start, and a failure would make the service manager retry.
    let autostarted = crate::autostart::take_env();
    if autostarted && std::os::unix::net::UnixStream::connect(socket_path()).is_ok() {
        eprintln!("{}", tr!("已有 daemon 在執行，不再自動啟動"));
        return Ok(());
    }
    let default_cwd = std::env::current_dir()?;
    let cfg = Config::load(&config_dir(), &default_cwd);
    let opts = apply_listen_config(opts, &cfg);

    let resolved_listen = if let Some(addr_spec) = &opts.listen {
        let (resolved, _) = resolve_listen_addr(addr_spec)?;
        Some(resolved)
    } else {
        None
    };

    let web_spec: Option<String> = if let Some(spec) = opts.web.as_deref() {
        if let Some(port) = opts.web_port {
            Some(apply_port_to_spec(spec, port))
        } else {
            Some(spec.to_string())
        }
    } else if let Some(port) = opts.web_port {
        let base = if cfg.web.is_enabled() {
            cfg.web.resolved_addr()
        } else {
            "tailscale".to_string()
        };
        Some(apply_port_to_spec(&base, port))
    } else if cfg.web.is_enabled() {
        Some(cfg.web.resolved_addr())
    } else {
        None
    };

    let resolved_web = if let Some(addr_spec) = web_spec.as_deref() {
        let (resolved, _) = resolve_web_addr(addr_spec)?;
        Some(resolved)
    } else {
        None
    };

    let auth_token = resolve_token(&opts, &cfg)?;
    if let Some(addr) = &resolved_listen {
        validate_listen(addr, auth_token.is_some(), opts.insecure_listen_public)?;
    }
    if let Some(addr) = &resolved_web {
        validate_listen(addr, auth_token.is_some(), opts.insecure_listen_public)?;
    }
    let listen_tcp = resolved_listen;
    let sock = socket_path();
    if let Some(dir) = sock.parent() {
        if dir == runtime_dir() {
            ensure_private_dir(dir)?;
        } else {
            fs::create_dir_all(dir)
                .with_context(|| tr!("建立 {dir} 失敗", dir = format!("{dir:?}")))?;
        }
    }
    if sock.exists() {
        if is_running() {
            // Another daemon came up since the check above.
            if autostarted {
                return Ok(());
            }
            bail!(
                "{}",
                tr!(
                    "已有 daemon 在執行 ({sock})；請直接連線，或先 `ertangle shutdown`",
                    sock = format!("{sock:?}")
                )
            );
        }
        // Remove stale orphan socket file; ignore if it does not exist
        let _ = fs::remove_file(&sock);
    }
    let listener = UnixListener::bind(&sock)
        .with_context(|| tr!("綁定 {sock} 失敗", sock = format!("{sock:?}")))?;

    fs::create_dir_all(state_dir())?;

    let shared = Shared::restore(&log_path(), None, default_cwd, auth_token)?;
    shared.init_policy(&config_dir(), &state_dir());
    shared.init_xhost_peers(&state_dir());
    shared.start_link_keeper();
    shared.init_web_devices(&state_dir());
    shared.init_xhost_workers(&state_dir());
    shared.watch_project_lists();
    shared.init_scratch(&state_dir());
    {
        let sh = shared.clone();
        std::thread::spawn(move || sh.refresh_auth_statuses());
    }
    let keep_awake = opts.keep_awake.unwrap_or_else(|| cfg.power.keep_awake());
    *lock(&shared.wake_lock) = crate::power::WakeLock::acquire(keep_awake);

    // If `--listen <host:port>` is specified, start TCP listener in a background thread (M5 remote mode).
    if let Some(addr) = listen_tcp {
        let tcp_listener =
            TcpListener::bind(&addr).with_context(|| tr!("綁定 TCP {addr} 失敗", addr = addr))?;
        // Report the real bound address (differs from the spec for port 0).
        let bound = tcp_listener
            .local_addr()
            .map_or_else(|_| addr.clone(), |a| a.to_string());
        *lock(&shared.remote_bound) = (
            Some(bound),
            token_source_path(&opts).map(|p| p.display().to_string()),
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
        let shared_tcp = shared.clone();
        std::thread::spawn(move || {
            for stream in tcp_listener.incoming() {
                match stream {
                    Ok(s) => {
                        let shared = shared_tcp.clone();
                        std::thread::spawn(move || {
                            // Connection closure or errors are handled and logged inside `handle_conn`
                            let _ = handle_conn(shared, ConnStream::Tcp(s), true);
                        });
                    }
                    Err(e) => tracing::warn!("TCP accept 失敗：{e}"),
                }
            }
        });
    }

    // If `--web <host:port>` is specified or `[web]` is enabled in config, start Web HTTP/WebSocket server.
    if let Some(web_addr) = resolved_web {
        let url = shared.start_web(&web_addr, opts.insecure_listen_public)?;
        tracing::info!("ertangle Web 版已啟動：{url}");
        eprintln!("{}", tr!("ertangle Web 版已啟動：{url}", url = url));
    }

    tracing::info!(
        "ertangle daemon 已啟動：socket={sock:?} log={:?}",
        log_path()
    );

    for stream in listener.incoming() {
        match stream {
            Ok(s) => {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_conn(shared, ConnStream::Unix(s), false) {
                        tracing::debug!("client 連線結束：{e}");
                    }
                });
            }
            Err(e) => tracing::warn!("accept 失敗：{e}"),
        }
    }
    // Clean up socket file on daemon exit; ignore if already removed
    let _ = fs::remove_file(&sock);
    Ok(())
}
