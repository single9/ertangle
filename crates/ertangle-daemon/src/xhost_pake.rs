//! PAKE-based cross-host pairing (T162): SPAKE2 over a 6-digit code replaces copying tokens.
//!
//! The sender (A) opens an unauthenticated connection to the receiver (B):
//!
//! 1. A → B `PairInit { origin_host }`; B shows a code and answers `PairChallenge` carrying its
//!    SPAKE2 message and host name.
//! 2. The user types the code on A; A → B `PairConfirm { spake_msg, confirm_tag }`.
//! 3. B verifies the tag, persists the per-host token, and answers `PairResult` with its own tag,
//!    which A verifies before persisting.
//!
//! Every guess at the code costs one online run, and a single failure invalidates it.

use std::io::{BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use base64::Engine;
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tr::tr;

use crate::config::{
    validate_remote_entry, write_remote_token_file, Config, CrossHostPeerCfg, RemoteHostCfg,
    PEER_SOURCE_PAIRING, VIA_REVERSE,
};
use crate::noise::decode_public_key;
use crate::xfer_codec::hex;
use crate::xhost::{audit_entry, clip_reason};
use crate::xhost_peers::{alias_by_key, alias_for, sanitize_alias};
use crate::xhost_spawn::{
    emit_pair_question, generate_pair_code, pair_now, resolve_pair_question, PAIR_TTL_MS,
    PAIR_TTL_SECS,
};
use crate::{lock, new_id, ClientTx, Shared};

/// Domain separation label for the key schedule.
const PROTOCOL: &str = "ertangle-pair-v1";
/// `PairInit` requests accepted from one source IP per [`RATE_WINDOW_MS`].
pub(crate) const PAIR_INITS_PER_IP: usize = 3;
const RATE_WINDOW_MS: u64 = 60_000;
const MAX_HOST_NAME_LEN: usize = 64;
/// Longest name a peer may announce; the local alias is derived from it.
const MAX_ANNOUNCED_LEN: usize = 255;
const MAX_REPLY_LINE: usize = 64 * 1024;
const NET_TIMEOUT: Duration = Duration::from_secs(10);

type HmacSha256 = Hmac<Sha256>;

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}

/// Keys derived from a SPAKE2 session key, bound to both host names.
pub(crate) struct Keys {
    pub(crate) confirm_a: [u8; 32],
    pub(crate) confirm_b: [u8; 32],
    /// Per-pair bearer token (hex), presented by A in later `Hello`s.
    pub(crate) token: String,
    /// The token B presents to A.
    pub(crate) token_ba: String,
}

/// Expands `session_key` into both confirmation keys and the token, bound to both host names.
pub(crate) fn derive_keys(session_key: &[u8], host_a: &str, host_b: &str) -> Result<Keys> {
    let hk = Hkdf::<Sha256>::new(None, session_key);
    let expand = |purpose: &str| -> Result<[u8; 32]> {
        // Length prefixes keep ("ab", "c") and ("a", "bc") distinct.
        let info = format!(
            "{PROTOCOL}|{purpose}|{}:{host_a}|{}:{host_b}",
            host_a.len(),
            host_b.len()
        );
        let mut out = [0u8; 32];
        hk.expand(info.as_bytes(), &mut out)
            .map_err(|e| anyhow!("{e}"))?;
        Ok(out)
    };
    Ok(Keys {
        confirm_a: expand("confirm-a")?,
        confirm_b: expand("confirm-b")?,
        token: hex(&expand("token")?),
        token_ba: hex(&expand("token-b")?),
    })
}

/// What a confirmation tag covers. `static_keys` are A's and B's Noise keys (T163); `None`
/// when either side predates them, which keeps the old transcript.
#[derive(Clone, Copy)]
pub(crate) struct Transcript<'a> {
    pub(crate) pair_id: &'a str,
    pub(crate) msg_a: &'a [u8],
    pub(crate) msg_b: &'a [u8],
    pub(crate) static_keys: Option<(&'a str, &'a str)>,
    /// A's listen address and whether it allows B full control, for a two-way pairing.
    pub(crate) reverse: Option<(&'a str, bool)>,
    /// The control B granted A; only in B's tag of a two-way pairing.
    pub(crate) granted: Option<bool>,
}

fn tag_mac(key: &[u8], t: Transcript<'_>) -> Option<HmacSha256> {
    let mut mac = HmacSha256::new_from_slice(key).ok()?;
    mac.update(t.pair_id.as_bytes());
    mac.update(t.msg_a);
    mac.update(t.msg_b);
    if let Some((a, b)) = t.static_keys {
        mac.update(format!("|keys|{}:{a}|{}:{b}", a.len(), b.len()).as_bytes());
    }
    if let Some((addr, full)) = t.reverse {
        mac.update(format!("|reverse|{}:{addr}|{full}", addr.len()).as_bytes());
    }
    if let Some(granted) = t.granted {
        mac.update(format!("|granted|{granted}").as_bytes());
    }
    Some(mac)
}

/// Base64 HMAC of `transcript` under `key`; `None` if the key is unusable.
pub(crate) fn confirm_tag(key: &[u8], transcript: Transcript<'_>) -> Option<String> {
    tag_mac(key, transcript).map(|m| b64(&m.finalize().into_bytes()))
}

/// Constant-time check of a peer's confirmation tag.
pub(crate) fn verify_tag(key: &[u8], transcript: Transcript<'_>, tag: &str) -> bool {
    match (tag_mac(key, transcript), unb64(tag)) {
        (Some(mac), Some(tag)) => mac.verify_slice(&tag).is_ok(),
        _ => false,
    }
}

/// Host names reach file paths and TOML keys, and arrive from unauthenticated peers.
pub(crate) fn valid_pair_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= MAX_HOST_NAME_LEN
        && host != "local"
        && !host.starts_with('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

// ---------------------------------------------------------------------------
// Receiver (B)
// ---------------------------------------------------------------------------

/// The single unauthenticated pairing B is currently waiting on, from `PairInit` until
/// `PairConfirm`, expiry or disconnect.
pub(crate) struct PendingPake {
    pub(crate) pair_id: String,
    pub(crate) origin_host: String,
    pub(crate) local_host: String,
    /// Kept only so tests can read the code B shows.
    #[cfg(test)]
    pub(crate) code: String,
    spake: Spake2<Ed25519Group>,
    msg_b: Vec<u8>,
    /// B's static key as sent in the challenge.
    own_key: Option<String>,
    /// Grant shown in B's notice, so a setting change mid-pairing cannot widen it (T164).
    full_control: bool,
    pub(crate) expires_at: u64,
    pub(crate) question_id: String,
}

fn audit(shared: &Shared, op: &str, host: &str, pair_id: Option<&str>, reason: Option<&str>) {
    let result = if reason.is_none() { "ok" } else { "rejected" };
    // An unvalidated peer string must not bloat the audit log.
    let mut entry = audit_entry(op, result, &clip_reason(host), "", "");
    entry.id = pair_id.map(str::to_string);
    entry.reason = reason.map(clip_reason);
    shared.audit(entry);
}

fn send_failure(reply: &ClientTx, message: String) {
    // Slows down repeated attempts on top of the per-IP limit.
    std::thread::sleep(crate::server::AUTH_FAIL_DELAY);
    let _ = reply.send(Frame::PairResult {
        ok: false,
        confirm_tag: None,
        full_control: false,
        message: Some(message),
    });
}

/// Records one `PairInit` from `ip`; `false` once the window's budget is used up.
fn within_rate_limit(shared: &Shared, ip: IpAddr, now: u64) -> bool {
    let mut rt = lock(&shared.xhost);
    rt.pair_inits.retain(|_, times| {
        times.retain(|t| now.saturating_sub(*t) < RATE_WINDOW_MS);
        !times.is_empty()
    });
    let times = rt.pair_inits.entry(ip).or_default();
    if times.len() >= PAIR_INITS_PER_IP {
        return false;
    }
    times.push(now);
    true
}

/// Drops the pending pairing if it has expired, dismissing its code notice.
pub(crate) fn prune_pending(shared: &Arc<Shared>) {
    let now = pair_now(shared);
    let expired = lock(&shared.xhost)
        .pending_pake
        .take_if(|p| now >= p.expires_at);
    if let Some(p) = expired {
        audit(
            shared,
            "pair_expired",
            &p.origin_host,
            Some(&p.pair_id),
            Some("expired"),
        );
        resolve_pair_question(shared, &p.question_id, Vec::new());
    }
}

fn take_pending(shared: &Shared, pair_id: &str) -> Option<PendingPake> {
    lock(&shared.xhost)
        .pending_pake
        .take_if(|p| p.pair_id == pair_id)
}

/// Releases the slot when the initiating connection goes away without confirming.
pub(crate) fn abort_pairing(shared: &Arc<Shared>, pair_id: &str) {
    if let Some(p) = take_pending(shared, pair_id) {
        audit(
            shared,
            "pair_failed",
            &p.origin_host,
            Some(pair_id),
            Some("aborted"),
        );
        resolve_pair_question(shared, &p.question_id, Vec::new());
    }
}

/// Handles an unauthenticated `PairInit`. Returns the pairing id when the connection should stay
/// open for `PairConfirm`; `None` means the request was refused.
pub(crate) fn handle_pair_init(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    ip: IpAddr,
    origin_host: &str,
) -> Option<String> {
    let cfg = shared.xhost_config().cross_host;
    let refuse = |op: &str, reason: &str, message: String| {
        audit(shared, op, origin_host, None, Some(reason));
        send_failure(reply, message);
        None
    };
    if !cfg.allow_unauthenticated_pairing() {
        return refuse("pair_failed", "disabled", tr!("對端已停用配對功能"));
    }
    if origin_host.is_empty()
        || origin_host.len() > MAX_ANNOUNCED_LEN
        || origin_host.chars().any(char::is_control)
    {
        return refuse("pair_failed", "invalid_host", tr!("主機名稱格式不符"));
    }
    if !within_rate_limit(shared, ip, pair_now(shared)) {
        return refuse(
            "pair_rate_limited",
            "per_ip",
            tr!("配對請求過於頻繁，請稍後再試"),
        );
    }
    prune_pending(shared);

    let pair_id = new_id("pair");
    let code = generate_pair_code();
    let local_host = cfg.local_host_name();
    let (spake, msg_b) = Spake2::<Ed25519Group>::start_b(
        &Password::new(code.as_bytes()),
        &Identity::new(origin_host.as_bytes()),
        &Identity::new(local_host.as_bytes()),
    );
    let expires_at = pair_now(shared).saturating_add(PAIR_TTL_MS);
    let own_key = shared.noise_key().ok().map(|k| k.public_base64());
    {
        // Check and claim the slot under one lock so concurrent requests cannot both win.
        let mut rt = lock(&shared.xhost);
        if rt.pending_pake.is_some() {
            drop(rt);
            return refuse(
                "pair_rate_limited",
                "pending",
                tr!("對端已有一個配對正在進行，請稍後再試"),
            );
        }
        rt.pending_pake = Some(PendingPake {
            pair_id: pair_id.clone(),
            origin_host: origin_host.to_string(),
            local_host: local_host.clone(),
            #[cfg(test)]
            code: code.clone(),
            spake,
            msg_b: msg_b.clone(),
            own_key: own_key.clone(),
            full_control: cfg.pair_full_control(),
            expires_at,
            question_id: String::new(),
        });
    }
    let shown = sanitize_alias(origin_host);
    let question_id = emit_pair_question(shared, &shown, &code, Some(cfg.pair_full_control()));
    if let Some(p) = lock(&shared.xhost).pending_pake.as_mut() {
        p.question_id = question_id;
    }
    audit(shared, "pair_init", origin_host, Some(&pair_id), None);
    let sh = Arc::clone(shared);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(PAIR_TTL_MS));
        prune_pending(&sh);
    });
    let _ = reply.send(Frame::PairChallenge {
        pair_id: pair_id.clone(),
        host_name: local_host,
        spake_msg: b64(&msg_b),
        expires_in_secs: PAIR_TTL_SECS,
        public_key: own_key,
        symmetric: true,
        reverse_channel: true,
    });
    Some(pair_id)
}

/// Handles `PairConfirm` from the connection that started `own_pair`. The connection is closed by
/// the caller afterwards, whatever the outcome.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Request::PairConfirm fields"
)]
pub(crate) fn handle_pair_confirm(
    shared: &Arc<Shared>,
    reply: &ClientTx,
    own_pair: Option<&str>,
    pair_id: &str,
    spake_msg: &str,
    tag: &str,
    peer_key: Option<&str>,
    reverse: Option<(&str, bool)>,
) {
    prune_pending(shared);
    // Only the initiating connection may spend the code.
    let pending = own_pair
        .filter(|own| *own == pair_id)
        .and_then(|own| take_pending(shared, own));
    let Some(p) = pending else {
        audit(shared, "pair_failed", "", None, Some("unknown_pair"));
        send_failure(reply, tr!("配對請求不存在或已失效，請重新發起配對"));
        return;
    };
    let fail = |reason: &str, message: String| {
        resolve_pair_question(shared, &p.question_id, Vec::new());
        audit(
            shared,
            "pair_failed",
            &p.origin_host,
            Some(pair_id),
            Some(reason),
        );
        send_failure(reply, message);
    };
    let Some(msg_a) = unb64(spake_msg) else {
        return fail("bad_message", tr!("配對訊息格式不符"));
    };
    let Ok(session_key) = p.spake.finish(&msg_a) else {
        return fail("bad_message", tr!("配對訊息格式不符"));
    };
    let keys = match derive_keys(&session_key, &p.origin_host, &p.local_host) {
        Ok(k) => k,
        Err(e) => return fail("kdf_failed", e.to_string()),
    };
    if peer_key.is_some_and(|k| decode_public_key(k).is_none()) {
        return fail("bad_message", tr!("配對訊息格式不符"));
    }
    let transcript = Transcript {
        pair_id,
        msg_a: &msg_a,
        msg_b: &p.msg_b,
        static_keys: peer_key.zip(p.own_key.as_deref()),
        reverse,
        granted: None,
    };
    if !verify_tag(&keys.confirm_a, transcript, tag) {
        return fail(
            "invalid_code",
            tr!("配對碼錯誤，配對碼已失效，請重新發起配對"),
        );
    }
    // The key is who this is; the announced name only suggests what to call it.
    let alias = alias_for(&shared.xhost_config(), &p.origin_host, peer_key);
    // An empty address means A has none and is reached over the connection it dials.
    if reverse
        .is_some_and(|(addr, _)| !addr.is_empty() && validate_remote_entry(&alias, addr).is_err())
    {
        return fail("bad_message", tr!("配對訊息格式不符"));
    }
    let own_transcript = Transcript {
        granted: reverse.map(|_| p.full_control),
        ..transcript
    };
    let Some(own_tag) = confirm_tag(&keys.confirm_b, own_transcript) else {
        return fail("kdf_failed", tr!("配對失敗"));
    };
    if let Err(e) = persist_peer(shared, &alias, &keys.token, p.full_control, peer_key) {
        return fail("persist_failed", tr!("儲存已配對主機失敗：{e}", e = e));
    }
    // Without a pinned key the reverse connection could not be authenticated.
    let way_back = reverse.filter(|(addr, _)| !addr.is_empty() || peer_key.is_some());
    if let Some((addr, a_allows)) = way_back {
        if let Err(e) = persist_remote(
            shared,
            &alias,
            addr,
            &keys.token_ba,
            p.full_control && a_allows,
            peer_key.map(str::to_string),
        ) {
            return fail("persist_failed", tr!("儲存已配對主機失敗：{e}", e = e));
        }
    }
    shared.note_announced_name(&alias, &p.origin_host);
    if way_back.is_some() {
        // Tells an attached TUI that `[remotes]` gained this host.
        audit(shared, "pair_saved", &alias, Some(pair_id), None);
    }
    resolve_pair_question(shared, &p.question_id, vec![tr!("已配對")]);
    audit(shared, "pair_ok", &p.origin_host, Some(pair_id), None);
    let _ = reply.send(Frame::PairResult {
        ok: true,
        confirm_tag: Some(own_tag),
        full_control: p.full_control,
        message: Some(tr!("已與主機「{host}」完成配對", host = alias)),
    });
}

/// Writes B's side of a successful pairing: token file and the trusted peer entry. Connections
/// opened with an earlier key or grant are dropped.
fn persist_peer(
    shared: &Arc<Shared>,
    host: &str,
    token: &str,
    full_control: bool,
    public_key: Option<&str>,
) -> Result<(), String> {
    let path = shared.xhost_config_path();
    // A distinct name: `tokens/<host>.token` is B's own outbound token for the same host.
    let file = write_remote_token_file(&path, &format!("peer-{host}"), token)
        .map_err(|e| tr!("寫入 token 檔失敗：{e}", e = e))?;
    let file = file.display().to_string();
    Config::set_cross_host_peer_paired(&path, host, &file, full_control, public_key)
        .map_err(|e| tr!("寫入設定失敗：{e}", e = e))?;
    if let Some(cfg) = lock(&shared.xhost).cfg_override.as_mut() {
        cfg.cross_host.peers.insert(
            host.to_string(),
            CrossHostPeerCfg {
                token_file: Some(file),
                full_control,
                trusted: true,
                paired_at: Some(ertangle_core::now_millis()),
                source: Some(PEER_SOURCE_PAIRING.into()),
                public_key: public_key.map(str::to_string),
                ..Default::default()
            },
        );
    }
    shared.close_peer_conns(host);
    Ok(())
}

// ---------------------------------------------------------------------------
// Sender (A)
// ---------------------------------------------------------------------------

/// A's half of a pairing between the challenge and the user typing the code.
pub(crate) struct ClientPake {
    pub(crate) name: String,
    addr: String,
    origin_host: String,
    peer_host: String,
    pair_id: String,
    msg_b: Vec<u8>,
    /// B's static key from the challenge.
    peer_key: Option<String>,
    /// Whether B can store the reverse direction.
    symmetric: bool,
    /// Whether B can reach us over the connection we dial.
    reverse_channel: bool,
    stream: TcpStream,
    reader: BufReader<TcpStream>,
    expires_at: u64,
}

impl ClientPake {
    fn exchange(&mut self, req: &Request) -> Result<Frame, String> {
        exchange(&mut self.stream, &mut self.reader, req)
    }
}

fn exchange(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    req: &Request,
) -> Result<Frame, String> {
    let line = encode_line(req).map_err(|e| e.to_string())?;
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| tr!("傳送配對訊息失敗：{e}", e = e))?;
    let mut reply = String::new();
    let read = crate::server::read_line_capped(reader, &mut reply, MAX_REPLY_LINE)
        .map_err(|e| tr!("讀取配對回覆失敗：{e}", e = e))?;
    if read == 0 {
        return Err(tr!("對端已關閉連線"));
    }
    match decode_line::<Frame>(reply.trim()).map_err(|e| tr!("配對回覆格式不符：{e}", e = e))?
    {
        Frame::Error { message } => Err(message),
        Frame::PairResult {
            ok: false, message, ..
        } => Err(message.unwrap_or_else(|| tr!("配對失敗"))),
        frame => Ok(frame),
    }
}

fn connect(addr: &str) -> Result<TcpStream, String> {
    let fail = |e: std::io::Error| tr!("無法連線到 {addr}：{e}", addr = addr, e = e);
    let mut last = std::io::Error::from(std::io::ErrorKind::AddrNotAvailable);
    for candidate in addr.to_socket_addrs().map_err(fail)? {
        match TcpStream::connect_timeout(&candidate, NET_TIMEOUT) {
            Ok(stream) => {
                stream.set_read_timeout(Some(NET_TIMEOUT)).map_err(fail)?;
                stream.set_write_timeout(Some(NET_TIMEOUT)).map_err(fail)?;
                return Ok(stream);
            }
            Err(e) => last = e,
        }
    }
    Err(fail(last))
}

/// Step 1 on A: connects to `addr` and asks it to show a code. Returns the pairing id and TTL.
pub(crate) fn begin_with_addr(
    shared: &Arc<Shared>,
    name: &str,
    addr: &str,
) -> Result<(String, u64), String> {
    validate_remote_entry(name, addr)?;
    let origin_host = shared.xhost_config().cross_host.local_host_name();
    let mut stream = connect(addr)?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let init = Request::PairInit {
        origin_host: origin_host.clone(),
    };
    let Frame::PairChallenge {
        pair_id,
        host_name,
        spake_msg,
        expires_in_secs,
        public_key,
        symmetric,
        reverse_channel,
    } = exchange(&mut stream, &mut reader, &init)?
    else {
        return Err(tr!("對端未回傳配對資訊"));
    };
    if host_name.is_empty() || host_name.len() > MAX_ANNOUNCED_LEN {
        return Err(tr!("主機名稱格式不符"));
    }
    let msg_b = unb64(&spake_msg).ok_or_else(|| tr!("配對訊息格式不符"))?;
    let now = pair_now(shared);
    let ttl = expires_in_secs.min(PAIR_TTL_SECS);
    let session = ClientPake {
        name: name.to_string(),
        addr: addr.to_string(),
        origin_host,
        peer_host: host_name,
        pair_id: pair_id.clone(),
        msg_b,
        peer_key: public_key,
        symmetric,
        reverse_channel,
        stream,
        reader,
        expires_at: now.saturating_add(ttl.saturating_mul(1000)),
    };
    let mut rt = lock(&shared.xhost);
    rt.client_pakes.retain(|_, s| now < s.expires_at);
    rt.client_pakes.insert(pair_id.clone(), session);
    Ok((pair_id, ttl))
}

/// Removes A's pending session for `pair_id` if it belongs to `name` (one attempt per session).
pub(crate) fn take_client_session(
    shared: &Shared,
    pair_id: &str,
    name: &str,
) -> Option<ClientPake> {
    let mut rt = lock(&shared.xhost);
    if rt.client_pakes.get(pair_id)?.name != name {
        return None;
    }
    rt.client_pakes.remove(pair_id)
}

/// Step 2 on A: runs SPAKE2 with the typed code, confirms keys both ways, then persists.
pub(crate) fn finish_with_code(
    shared: &Arc<Shared>,
    mut session: ClientPake,
    code: &str,
) -> Result<(String, bool)> {
    let (spake, msg_a) = Spake2::<Ed25519Group>::start_a(
        &Password::new(code.trim().as_bytes()),
        &Identity::new(session.origin_host.as_bytes()),
        &Identity::new(session.peer_host.as_bytes()),
    );
    let session_key = spake
        .finish(&session.msg_b)
        .map_err(|_| anyhow!(tr!("配對訊息格式不符")))?;
    let keys = derive_keys(&session_key, &session.origin_host, &session.peer_host)?;
    // Keys are exchanged only when B sent one, so an older B sees the transcript it expects.
    let peer_key = session.peer_key.clone();
    if peer_key
        .as_deref()
        .is_some_and(|k| decode_public_key(k).is_none())
    {
        bail!(tr!("配對訊息格式不符"));
    }
    let own_key = match &peer_key {
        Some(_) => shared.noise_key().ok().map(|k| k.public_base64()),
        None => None,
    };
    let pair_id = session.pair_id.clone();
    let msg_b = session.msg_b.clone();
    let listen_addr = session
        .symmetric
        .then(|| reachable_listen_addr(shared, &session.stream))
        .flatten();
    let allows = shared.xhost_config().cross_host.pair_full_control();
    // B reaching us over our own connection needs both static keys.
    let over_reverse = listen_addr.is_none() && session.reverse_channel && own_key.is_some();
    let way_back = listen_addr.as_deref().or(over_reverse.then_some(""));
    let transcript = Transcript {
        pair_id: &pair_id,
        msg_a: &msg_a,
        msg_b: &msg_b,
        static_keys: own_key.as_deref().zip(peer_key.as_deref()),
        reverse: way_back.map(|addr| (addr, allows)),
        granted: None,
    };
    let tag = confirm_tag(&keys.confirm_a, transcript).ok_or_else(|| anyhow!(tr!("配對失敗")))?;
    let confirm = Request::PairConfirm {
        pair_id: session.pair_id.clone(),
        spake_msg: b64(&msg_a),
        confirm_tag: tag,
        public_key: own_key.clone(),
        listen_addr: listen_addr.clone(),
        allow_full_control: way_back.is_some() && allows,
        reverse_channel: over_reverse,
    };
    let Frame::PairResult {
        confirm_tag: Some(peer_tag),
        full_control,
        ..
    } = session.exchange(&confirm).map_err(anyhow::Error::msg)?
    else {
        bail!(tr!("對端未回傳配對結果"));
    };
    let peer_transcript = Transcript {
        granted: way_back.map(|_| full_control),
        ..transcript
    };
    if !verify_tag(&keys.confirm_b, peer_transcript, &peer_tag) {
        bail!(tr!("對端的配對確認碼不符，本機未儲存任何資料"));
    }
    // Pinned only when it was part of the confirmed transcript.
    let pinned = peer_key.filter(|_| own_key.is_some());
    // A host paired before under another alias takes the one chosen now.
    if let Some(key) = pinned.as_deref() {
        if let Some(old) = alias_by_key(&shared.xhost_config(), key) {
            if old != session.name {
                if let Err(e) = shared.rename_host(&old, &session.name) {
                    tracing::warn!("無法將主機「{old}」改名：{e:#}");
                }
            }
        }
    }
    let alias = alias_for(&shared.xhost_config(), &session.name, pinned.as_deref());
    let reverse = match way_back {
        Some(_) => persist_peer(
            shared,
            &alias,
            &keys.token_ba,
            full_control && allows,
            pinned.as_deref(),
        ),
        None => Ok(()),
    };
    reverse
        .and_then(|()| {
            if way_back.is_some() {
                shared.note_announced_name(&alias, &session.peer_host);
            }
            persist_remote(
                shared,
                &session.name,
                &session.addr,
                &keys.token,
                full_control,
                pinned,
            )
        })
        .map_err(|e| {
        anyhow!(tr!(
            "主機「{host}」已儲存配對金鑰，但本機儲存失敗：{e}。請於該主機撤銷此金鑰，或排除問題後重新配對",
            host = session.name,
            e = e
        ))
    })?;
    let message = if full_control {
        tr!(
            "已與主機「{host}」完成配對，取得完整控制權",
            host = session.name
        )
    } else {
        tr!(
            "已與主機「{host}」完成配對，金鑰僅供跨主機轉送使用",
            host = session.name
        )
    };
    // Keeps the connection up from now on, so the host can reach us.
    shared.sync_links();
    let message = match (way_back, session.symmetric) {
        (Some(_), _) => message,
        (None, false) => format!(
            "{message}\n{}",
            tr!("對方版本不支援雙向配對；若要讓對方連回本機，請由對方再配對一次")
        ),
        (None, true) => format!(
            "{message}\n{}",
            tr!("本機未啟用對方可連線的遠端監聽，對方無法連回；啟用監聽後重新配對即可雙向使用")
        ),
    };
    Ok((message, full_control))
}

/// The address B can dial to reach this daemon: the bound remote listener, with a wildcard IP
/// replaced by the one this machine used to reach B. `None` when not listening or loopback-only.
fn reachable_listen_addr(shared: &Shared, stream: &TcpStream) -> Option<String> {
    let bound: SocketAddr = lock(&shared.remote_bound).0.as_deref()?.parse().ok()?;
    advertised_addr(bound, stream.local_addr().ok()?.ip())
}

fn advertised_addr(bound: SocketAddr, route_ip: IpAddr) -> Option<String> {
    let ip = if bound.ip().is_unspecified() {
        // An IPv4-only listener cannot be reached over IPv6.
        if bound.is_ipv4() && route_ip.is_ipv6() {
            return None;
        }
        route_ip
    } else {
        bound.ip()
    };
    if ip.is_loopback() && !route_ip.is_loopback() {
        return None;
    }
    Some(SocketAddr::new(ip, bound.port()).to_string())
}

/// Writes A's side: a 0600 token file and `[remotes.<name>]` pointing at it.
fn persist_remote(
    shared: &Shared,
    name: &str,
    addr: &str,
    token: &str,
    full_control: bool,
    public_key: Option<String>,
) -> Result<(), String> {
    let path = shared.xhost_config_path();
    let prior = Config::load_file(&path).remotes.get(name).cloned();
    let file = write_remote_token_file(&path, name, token)
        .map_err(|e| tr!("寫入 token 檔失敗：{e}", e = e))?;
    let cfg = RemoteHostCfg {
        via: addr.is_empty().then(|| VIA_REVERSE.to_string()),
        addr: addr.to_string(),
        token: None,
        token_file: Some(file.display().to_string()),
        token_env: None,
        enabled: true,
        // A relay-only key (T157) cannot drive this host, so only connect with full control.
        auto_connect: full_control,
        default_cwd: prior.as_ref().and_then(|p| p.default_cwd.clone()),
        public_key,
    };
    if let Err(e) = Config::save_remote(&path, name, &cfg) {
        if prior.is_none() {
            remove_orphan(&file);
        }
        return Err(tr!("寫入設定失敗：{e}", e = e));
    }
    if let Some(over) = lock(&shared.xhost).cfg_override.as_mut() {
        over.remotes.insert(name.to_string(), cfg);
    }
    Ok(())
}

fn remove_orphan(file: &Path) {
    if let Err(e) = std::fs::remove_file(file) {
        tracing::warn!("無法移除 token 檔 {file:?}：{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_depend_on_session_key_and_both_hosts() {
        let base = derive_keys(b"k", "ab", "c").unwrap();
        assert_eq!(base.token.len(), 64);
        for other in [
            derive_keys(b"j", "ab", "c").unwrap(),
            derive_keys(b"k", "a", "bc").unwrap(),
            derive_keys(b"k", "c", "ab").unwrap(),
        ] {
            assert_ne!(base.token, other.token);
        }
        assert_ne!(base.confirm_a, base.confirm_b);
    }

    #[test]
    fn tags_reject_any_tampering() {
        let base = Transcript {
            pair_id: "p",
            msg_a: b"a",
            msg_b: b"b",
            static_keys: Some(("ka", "kb")),
            reverse: Some(("10.0.0.1:7420", true)),
            granted: Some(true),
        };
        let tag = confirm_tag(b"key", base).unwrap_or_default();
        assert!(verify_tag(b"key", base, &tag));
        assert!(!verify_tag(b"yek", base, &tag));
        for other in [
            Transcript {
                reverse: Some(("10.0.0.2:7420", true)),
                ..base
            },
            Transcript {
                reverse: None,
                ..base
            },
            Transcript {
                granted: Some(false),
                ..base
            },
            Transcript {
                pair_id: "q",
                ..base
            },
            Transcript {
                msg_a: b"x",
                ..base
            },
            Transcript {
                msg_b: b"x",
                ..base
            },
            Transcript {
                static_keys: Some(("kb", "ka")),
                ..base
            },
            Transcript {
                static_keys: Some(("ka", "evil")),
                ..base
            },
            Transcript {
                static_keys: None,
                ..base
            },
        ] {
            assert!(!verify_tag(b"key", other, &tag));
        }
        assert!(!verify_tag(b"key", base, "not base64!"));
        assert!(!verify_tag(b"key", base, tag.get(..8).unwrap_or_default()));
    }

    #[test]
    fn advertised_addr_replaces_wildcards_and_hides_loopback() {
        let advertised =
            |bound: &str, route: &str| advertised_addr(bound.parse().ok()?, route.parse().ok()?);
        assert_eq!(
            advertised("0.0.0.0:7420", "10.0.0.5").as_deref(),
            Some("10.0.0.5:7420")
        );
        assert_eq!(
            advertised("100.64.0.1:7420", "10.0.0.5").as_deref(),
            Some("100.64.0.1:7420")
        );
        assert_eq!(advertised("127.0.0.1:7420", "10.0.0.5"), None);
        assert_eq!(advertised("0.0.0.0:7420", "fd00::1"), None);
    }

    #[test]
    fn host_names_are_restricted() {
        for ok in ["laptop", "gpu-2.lan", "a_b"] {
            assert!(valid_pair_host(ok), "{ok}");
        }
        let long = "a".repeat(MAX_HOST_NAME_LEN + 1);
        for bad in ["", "local", ".x", "a/b", "a b", "a\"b", "主機", &long] {
            assert!(!valid_pair_host(bad), "{bad:?}");
        }
    }
}
