//! Synchronous HTTP and RFC 6455 WebSocket endpoints (Web Companion).
//! Zero external async/HTTP framework dependencies; implemented directly with `std::net::TcpListener` and pure Rust.

pub mod qr;

use ertangle_core::highlight::{Highlighter, PARSE_BUDGET};
use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use ertangle_core::base64_encode;
use ertangle_protocol::{decode_line, encode_line, Frame, Request};
use tr::tr;

use crate::client_channel;
use crate::listeners::ACCEPT_RETRY_DELAY;
use crate::server::{read_line_capped, AUTH_FAIL_DELAY};
use crate::web_devices::WebAuth;
use crate::Shared;

const INDEX_HTML: &str = include_str!("web/index.html");
const MANIFEST_JSON: &str = include_str!("web/manifest.json");

/// Computes SHA-1 hash (RFC 3174).
#[expect(
    clippy::chunks_exact_to_as_chunks,
    reason = "SHA-1 standard algorithm implementation"
)]
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let ml = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&ml.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, c) in chunk.chunks_exact(4).take(16).enumerate() {
            if let Some(slot) = w.get_mut(i) {
                if let Ok(bytes) = <[u8; 4]>::try_from(c) {
                    *slot = u32::from_be_bytes(bytes);
                }
            }
        }
        for i in 16..80 {
            let v = w.get(i - 3).copied().unwrap_or(0)
                ^ w.get(i - 8).copied().unwrap_or(0)
                ^ w.get(i - 14).copied().unwrap_or(0)
                ^ w.get(i - 16).copied().unwrap_or(0);
            if let Some(slot) = w.get_mut(i) {
                *slot = v.rotate_left(1);
            }
        }

        let mut a = h0;
        let mut b = h1;
        let mut c = h2;
        let mut d = h3;
        let mut e = h4;

        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

/// Computes the WebSocket Accept key.
pub fn compute_ws_accept(key: &str) -> String {
    let concat = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let hash = sha1(concat.as_bytes());
    base64_encode(&hash)
}

/// Starts the Web HTTP/WebSocket server.
pub(crate) fn start_web_server(
    shared: Arc<Shared>,
    addr: &str,
    running: Arc<AtomicBool>,
) -> Result<std::thread::JoinHandle<()>> {
    let listener = TcpListener::bind(addr)
        .with_context(|| tr!("綁定 Web 伴侶服務位址 {addr} 失敗", addr = addr))?;
    listener.set_nonblocking(true)?;

    let handle = std::thread::spawn(move || {
        accept_while_running(
            &running,
            || listener.accept().map(|(stream, _)| stream),
            |stream| {
                let shared = shared.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_http_or_ws(shared, stream) {
                        tracing::debug!("Web client error: {e}");
                    }
                });
            },
        );
    });

    Ok(handle)
}

/// Accepts connections until `running` is cleared. A failed accept (e.g. too many open files) is
/// retried: ending here would leave the Web server down while it still counts as running.
fn accept_while_running<S>(
    running: &AtomicBool,
    mut accept: impl FnMut() -> std::io::Result<S>,
    mut serve: impl FnMut(S),
) {
    while running.load(Ordering::Relaxed) {
        match accept() {
            Ok(stream) => serve(stream),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                tracing::warn!("Web accept 失敗：{e}");
                std::thread::sleep(ACCEPT_RETRY_DELAY);
            }
        }
    }
}

/// Limits on the HTTP request head, which is read before any authentication.
const MAX_HTTP_LINE_LEN: usize = 16 * 1024;
const MAX_HTTP_HEADERS: usize = 100;

fn handle_http_or_ws(shared: Arc<Shared>, mut stream: TcpStream) -> Result<()> {
    // On macOS (BSD), accept() inherits the listener's non-blocking attribute; explicitly reset to blocking mode.
    stream.set_nonblocking(false)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first_line = String::new();
    if read_line_capped(&mut reader, &mut first_line, MAX_HTTP_LINE_LEN)? == 0 {
        return Ok(());
    }

    let mut parts = first_line.split_whitespace();
    let method = parts.next().context("無效的 HTTP 請求列")?;
    let path = parts.next().context("無效的 HTTP 請求列")?;

    let mut headers = Vec::new();
    let mut ws_key = None;
    let mut is_upgrade = false;
    let mut origin = None;
    let mut host = None;
    let mut bad_content_length = false;
    let mut content_length = 0usize;

    loop {
        let mut line = String::new();
        if read_line_capped(&mut reader, &mut line, MAX_HTTP_LINE_LEN)? == 0
            || line.trim().is_empty()
        {
            break;
        }
        if headers.len() >= MAX_HTTP_HEADERS {
            bail!("HTTP header 數量超過上限");
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("sec-websocket-key:") {
            if let Some(val) = line.split(':').nth(1) {
                ws_key = Some(val.trim().to_string());
            }
        }
        if let Some(val) = lower.strip_prefix("content-length:") {
            match val.trim().parse() {
                Ok(len) => content_length = len,
                Err(_) => bad_content_length = true,
            }
        }
        if lower.starts_with("upgrade:") && lower.contains("websocket") {
            is_upgrade = true;
        }
        if lower.starts_with("origin:") {
            if let Some((_, val)) = line.split_once(':') {
                origin = Some(val.trim().to_string());
            }
        }
        if lower.starts_with("host:") {
            if let Some((_, val)) = line.split_once(':') {
                host = Some(val.trim().to_string());
            }
        }
        headers.push(line);
    }

    if bad_content_length {
        return write_response(
            &mut stream,
            "400 Bad Request",
            "text/plain",
            "invalid Content-Length",
        );
    }

    // 1. CORS preflight request
    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\n\
                    Access-Control-Allow-Methods: GET, OPTIONS\r\n\
                    Access-Control-Allow-Headers: Authorization, Content-Type\r\n\
                    Access-Control-Max-Age: 86400\r\n\r\n";
        stream.write_all(resp.as_bytes())?;
        stream.flush()?;
        return Ok(());
    }

    let (req_path, query_str) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };

    // 2. WebSocket upgrade request
    if method == "GET" && req_path == "/ws" && is_upgrade {
        if !is_allowed_ws_origin(origin.as_deref(), host.as_deref()) {
            let body = "Cross-origin WebSocket upgrade rejected";
            let resp = format!(
                "HTTP/1.1 403 Forbidden\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 \r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes())?;
            stream.flush()?;
            return Ok(());
        }

        let Some(key) = ws_key else {
            stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\nMissing Sec-WebSocket-Key")?;
            return Ok(());
        };
        let accept = compute_ws_accept(&key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(resp.as_bytes())?;
        stream.flush()?;

        return handle_ws_session(shared, stream, reader);
    }

    // Pairing link exchange (T176): the only unauthenticated endpoint with a body.
    if method == "POST" && req_path == "/api/pair" {
        let guard = PostGuard::new(origin.as_deref(), host.as_deref(), content_length);
        let Some(body) = guard.read(&mut reader, &mut stream, MAX_PAIR_BODY_LEN, || true)? else {
            return Ok(());
        };
        return handle_pair(&shared, &mut stream, &body);
    }

    // Colours for the fenced code blocks of a transcript.
    if method == "POST" && req_path == "/api/highlight" {
        let guard = PostGuard::new(origin.as_deref(), host.as_deref(), content_length);
        let authorized = || is_web_authorized(&shared, None, &headers);
        let Some(body) =
            guard.read(&mut reader, &mut stream, MAX_HIGHLIGHT_BODY_LEN, authorized)?
        else {
            return Ok(());
        };
        return handle_highlight(&shared, &mut stream, &body);
    }

    // 3. File content viewer endpoint (text, images, etc.)
    if method == "GET" && (req_path == "/file" || req_path == "/api/file") {
        let dirs = ServeDirs::from_env();
        return serve_file(&shared, &mut stream, query_str, &headers, &dirs);
    }

    // 4. Static asset handling
    match (method, req_path) {
        ("GET", "/") | ("GET", "/index.html") => {
            let resp = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-cache\r\n\
                 X-Content-Type-Options: nosniff\r\n\
                 \r\n{}",
                INDEX_HTML.len(),
                INDEX_HTML
            );
            stream.write_all(resp.as_bytes())?;
        }
        ("GET", "/manifest.json") => {
            let resp = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: application/manifest+json\r\n\
                 Content-Length: {}\r\n\
                 \r\n{}",
                MANIFEST_JSON.len(),
                MANIFEST_JSON
            );
            stream.write_all(resp.as_bytes())?;
        }
        _ => {
            stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nNot Found")?;
        }
    }
    stream.flush()?;
    Ok(())
}

const MAX_PAIR_BODY_LEN: usize = 4 * 1024;
/// Largest `/api/highlight` request: code blocks of one batch.
const MAX_HIGHLIGHT_BODY_LEN: usize = 256 * 1024;
/// Highlight requests parsed at once; each may take [`PARSE_BUDGET`] of one core.
const MAX_CONCURRENT_HIGHLIGHTS: usize = 2;

/// What a POST request claims about itself, checked before its body is read.
struct PostGuard<'a> {
    origin: Option<&'a str>,
    host: Option<&'a str>,
    content_length: usize,
}

impl<'a> PostGuard<'a> {
    fn new(origin: Option<&'a str>, host: Option<&'a str>, content_length: usize) -> Self {
        Self {
            origin,
            host,
            content_length,
        }
    }

    /// The body, or `None` after answering with why it is refused.
    fn read<R: Read, W: Write>(
        &self,
        reader: &mut R,
        stream: &mut W,
        max_len: usize,
        authorized: impl FnOnce() -> bool,
    ) -> Result<Option<Vec<u8>>> {
        let refusal = if !is_allowed_ws_origin(self.origin, self.host) {
            Some(("403 Forbidden", "forbidden"))
        } else if !authorized() {
            std::thread::sleep(AUTH_FAIL_DELAY);
            Some(("401 Unauthorized", "unauthorized"))
        } else if self.content_length > max_len {
            Some(("413 Payload Too Large", "too large"))
        } else {
            None
        };
        if let Some((status, message)) = refusal {
            write_response(stream, status, "text/plain", message)?;
            return Ok(None);
        }
        let mut body = vec![0u8; self.content_length];
        reader.read_exact(&mut body)?;
        Ok(Some(body))
    }
}

/// One of the [`MAX_CONCURRENT_HIGHLIGHTS`] places, given back when dropped.
struct HighlightPermit<'a>(&'a AtomicUsize);

impl<'a> HighlightPermit<'a> {
    fn take(shared: &'a Shared) -> Option<Self> {
        let running = &shared.web_highlights;
        if running.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_HIGHLIGHTS {
            running.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(running))
    }
}

impl Drop for HighlightPermit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The retryable answer while every highlight place is taken.
fn write_highlight_busy<W: Write>(stream: &mut W) -> Result<()> {
    write_response(stream, "503 Service Unavailable", "text/plain", "busy")
}

#[derive(serde::Deserialize)]
struct PairRequest {
    secret: String,
    #[serde(default)]
    name: String,
}

/// Writes a complete response and flushes it.
fn write_bytes_response<W: Write>(
    stream: &mut W,
    status: &str,
    content_type: &str,
    cache: &str,
    csp: Option<&str>,
    body: &[u8],
) -> Result<()> {
    let csp = csp.map_or(String::new(), |policy| {
        format!("Content-Security-Policy: {policy}\r\n")
    });
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: {cache}\r\n\
         X-Content-Type-Options: nosniff\r\n\
         {csp}\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()?;
    Ok(())
}

/// Writes a complete, uncached text response and flushes it.
fn write_response<W: Write>(
    stream: &mut W,
    status: &str,
    content_type: &str,
    body: &str,
) -> Result<()> {
    let content_type = format!("{content_type}; charset=utf-8");
    let body = body.as_bytes();
    write_bytes_response(stream, status, &content_type, "no-store", None, body)
}

/// `POST /api/pair`: exchanges a one-time pairing secret for a device token.
fn handle_pair<W: Write>(shared: &Shared, stream: &mut W, body: &[u8]) -> Result<()> {
    let Ok(req) = serde_json::from_slice::<PairRequest>(body) else {
        return write_response(stream, "400 Bad Request", "text/plain", "invalid request");
    };
    let paired = shared.pair_web_device(&req.secret, &req.name)?;
    let Some(device) = paired else {
        std::thread::sleep(AUTH_FAIL_DELAY);
        return write_response(
            stream,
            "401 Unauthorized",
            "text/plain",
            "invalid pairing link",
        );
    };
    let body = serde_json::json!({
        "token": device.token,
        "id": device.id,
        "name": device.name,
    })
    .to_string();
    write_response(stream, "200 OK", "application/json", &body)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while let Some(&byte) = b.get(i) {
        if byte == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        if byte == b'%' {
            if let Some(sub) = s.get(i + 1..i + 3) {
                if let Ok(v) = u8::from_str_radix(sub, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn mime_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        // Images
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "avif" => "image/avif",

        // Code and plain text
        "txt" | "log" => TEXT_PLAIN,
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "rs" => TEXT_PLAIN,
        "toml" => TEXT_PLAIN,
        "json" => "application/json; charset=utf-8",
        "yaml" | "yml" => TEXT_PLAIN,
        "html" | "htm" => TEXT_PLAIN,
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" | "ts" => TEXT_PLAIN,
        "py" => TEXT_PLAIN,
        "sh" | "bash" | "zsh" => TEXT_PLAIN,
        "c" | "cpp" | "cc" | "h" | "hpp" => TEXT_PLAIN,
        "go" => TEXT_PLAIN,
        "sql" => TEXT_PLAIN,
        "diff" | "patch" => TEXT_PLAIN,

        // Documents
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Checks whether the canonical target path is under any allowed root directory.
pub(crate) fn is_path_allowed(canonical_target: &Path, allowed_roots: &[PathBuf]) -> bool {
    allowed_roots
        .iter()
        .any(|root| canonical_target.starts_with(root))
}

fn is_loopback_authority(auth: &str) -> bool {
    let host_part = if auth.starts_with('[') {
        if let Some(end) = auth.find(']') {
            &auth[..=end]
        } else {
            auth
        }
    } else {
        auth.split(':').next().unwrap_or(auth)
    };
    host_part.eq_ignore_ascii_case("localhost")
        || host_part == "127.0.0.1"
        || host_part.eq_ignore_ascii_case("[::1]")
        || host_part.eq_ignore_ascii_case("::1")
}

fn authority_port(auth: &str) -> Option<&str> {
    if auth.starts_with('[') {
        if let Some(end) = auth.find(']') {
            let rest = &auth[end + 1..];
            rest.strip_prefix(':')
        } else {
            None
        }
    } else {
        auth.split_once(':').map(|(_, p)| p)
    }
}

/// Validates the `Origin` header of a WebSocket upgrade request.
///
/// - If `Origin` is `None` or empty, treat as a non-browser native client (CLI / SDK) and allow.
/// - If `Origin` is present, extract its authority (host and port after scheme) and compare with `Host` (case-insensitive).
/// - If `Host` is `None`, only allow loopback authorities (`localhost`, `127.0.0.1`, `[::1]`).
/// - If both are loopback, allow if ports match or are unspecified.
pub(crate) fn is_allowed_ws_origin(origin: Option<&str>, host: Option<&str>) -> bool {
    let Some(orig) = origin else {
        return true;
    };
    let orig = orig.trim();
    if orig.is_empty() {
        return true;
    }
    let after_scheme = if let Some((_, rest)) = orig.split_once("://") {
        rest
    } else {
        orig
    };
    let authority = after_scheme
        .split('/')
        .next()
        .unwrap_or(after_scheme)
        .trim();
    if authority.is_empty() {
        return false;
    }

    let host = host.map(str::trim).filter(|h| !h.is_empty());
    match host {
        Some(h) => {
            if authority.eq_ignore_ascii_case(h) {
                return true;
            }
            if is_loopback_authority(authority) && is_loopback_authority(h) {
                let orig_port = authority_port(authority);
                let host_port = authority_port(h);
                if orig_port == host_port || orig_port.is_none() || host_port.is_none() {
                    return true;
                }
            }
            false
        }
        None => is_loopback_authority(authority),
    }
}

const TEXT_PLAIN: &str = "text/plain; charset=utf-8";

/// Allowed image file extensions (used for filtering agent directories).
pub(crate) const ALLOWED_IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "bmp", "avif",
];

/// Checks whether the path has an allowed image extension.
pub(crate) fn has_allowed_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            ALLOWED_IMAGE_EXTENSIONS
                .iter()
                .any(|&e| ext.eq_ignore_ascii_case(e))
        })
        .unwrap_or(false)
}

/// What one `/file` request may read.
#[derive(Default)]
pub(crate) struct FileAccess {
    /// Roots allowing any file (workspaces and the Antigravity brain).
    allowed_roots: Vec<PathBuf>,
    /// Session directories that hold `home`: any file, except hidden ones under home.
    home_wide_roots: Vec<PathBuf>,
    /// Roots allowing only [`ALLOWED_IMAGE_EXTENSIONS`].
    image_only_roots: Vec<PathBuf>,
    /// The canonical home directory.
    home: Option<PathBuf>,
    /// Whether the server demands a token, which this request then passed.
    signed_in: bool,
    /// Whether token classes were asked for instead of the file.
    highlight: bool,
}

impl FileAccess {
    /// Whether the target may be read. It must already be canonical, so a symlink is judged by
    /// where it points.
    fn allows(&self, target: &Path) -> bool {
        if is_path_allowed(target, &self.allowed_roots) {
            return true;
        }
        if is_path_allowed(target, &self.home_wide_roots) && !self.is_hidden_in_home(target) {
            return true;
        }
        has_allowed_image_extension(target)
            && (is_path_allowed(target, &self.image_only_roots) || self.allows_home_image(target))
    }

    /// A signed-in client may also fetch an image anywhere under home, outside hidden files
    /// and directories. Highlighting gets no such access.
    fn allows_home_image(&self, target: &Path) -> bool {
        if !self.signed_in || self.highlight {
            return false;
        }
        let below_home = self
            .home
            .as_deref()
            .is_some_and(|home| target.starts_with(home));
        below_home && !self.is_hidden_in_home(target)
    }

    /// Whether the target is under home and has a hidden file or directory on the way there.
    fn is_hidden_in_home(&self, target: &Path) -> bool {
        self.home
            .as_deref()
            .and_then(|home| target.strip_prefix(home).ok())
            .is_some_and(|rel| {
                rel.components()
                    .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
            })
    }
}

/// Whether `dir` is the home directory or above it. A daemon started at boot runs there, and that
/// must not make every file under home readable.
fn holds_home(dir: &Path, home: Option<&Path>) -> bool {
    home.and_then(|home| home.canonicalize().ok())
        .is_some_and(|home| home.starts_with(dir))
}

/// Keeps a served file opened on its own from running scripts as the ertangle origin. SVG is
/// the case that matters: HTML is served as `text/plain`, so for it and the rest this is
/// defence in depth.
const FILE_CSP: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:";

/// Writes a `/file` response with its protective headers.
fn write_file_response<W: Write>(
    stream: &mut W,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let csp = Some(FILE_CSP);
    write_bytes_response(stream, status, content_type, "no-cache", csp, body)
}

/// A `/file` refusal that must not be cached: not signed in, or busy.
fn write_file_refusal<W: Write>(stream: &mut W, status: &str, body: &str) -> Result<()> {
    let csp = Some(FILE_CSP);
    write_bytes_response(stream, status, TEXT_PLAIN, "no-store", csp, body.as_bytes())
}

/// Finds a file an agent named by a path that does not exist as written: inside a worktree that
/// has been removed, or shortened to its last components (`web.rs`, `src/web.rs`).
/// A shortened path only matches when exactly one tracked file ends with it.
fn find_moved_or_shortened(path: &Path, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    if path.is_absolute() {
        let text = path.to_str()?;
        let (repo, rest) = text.split_once("/.ertangle/wt/")?;
        let (session, rel) = rest.split_once('/')?;
        // A file missing from a live worktree was deleted there: do not show another version.
        if Path::new(repo).join(".ertangle/wt").join(session).exists() {
            return None;
        }
        let candidate = Path::new(repo).join(rel);
        return candidate.is_file().then_some(candidate);
    }
    path.file_name()?;
    search_dirs.iter().find_map(|dir| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["ls-files", "-z"])
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        let listed = String::from_utf8_lossy(&out.stdout);
        let mut hits = listed
            .split('\0')
            .map(Path::new)
            .filter(|p| p.ends_with(path));
        let only = hits.next()?;
        if hits.next().is_some() {
            return None;
        }
        let candidate = dir.join(only);
        candidate.is_file().then_some(candidate)
    })
}

/// `{"lines": [[class, length, ...], ...]}` for the page to colour the text it already has.
/// Lengths count UTF-16 units, as JavaScript does. Lines past the list stay plain.
fn highlight_json(path: &Path, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    // `Response.text()` drops the byte order mark too.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let first = text.split('\n').next().unwrap_or("");
    let mut highlighter = Highlighter::new(path, first);
    let rows = highlight_rows(highlighter.as_mut(), text);
    serde_json::json!({ "lines": rows }).to_string()
}

fn highlight_rows(highlighter: Option<&mut Highlighter>, text: &str) -> Vec<Vec<usize>> {
    let mut rows = Vec::new();
    if let Some(highlighter) = highlighter {
        for line in text.split('\n') {
            if highlighter.is_exhausted() {
                break;
            }
            let mut runs = Vec::new();
            let mut start = 0;
            for span in highlighter.line(line) {
                let part = line.get(start..span.end).unwrap_or("");
                runs.push(usize::from(span.class.code()));
                runs.push(part.encode_utf16().count());
                start = span.end;
            }
            rows.push(runs);
        }
    }
    rows
}

#[derive(serde::Deserialize)]
struct HighlightRequest {
    items: Vec<HighlightItem>,
}

#[derive(serde::Deserialize)]
struct HighlightItem {
    lang: String,
    code: String,
}

/// `{"results": [{"lines": ...}]}`, one per requested code block, in order. The blocks share one
/// time budget; those it does not reach answer `{"retry": true}`.
fn handle_highlight<W: Write>(shared: &Shared, stream: &mut W, body: &[u8]) -> Result<()> {
    let Ok(req) = serde_json::from_slice::<HighlightRequest>(body) else {
        return write_response(stream, "400 Bad Request", "text/plain", "invalid request");
    };
    let Some(_permit) = HighlightPermit::take(shared) else {
        return write_highlight_busy(stream);
    };
    let mut used = Duration::ZERO;
    let results: Vec<_> = req
        .items
        .iter()
        .map(|item| {
            let left = PARSE_BUDGET.saturating_sub(used);
            if left.is_zero() {
                return serde_json::json!({ "retry": true });
            }
            let mut highlighter =
                Highlighter::for_language(&item.lang).map(|h| h.with_limits(left, Instant::now));
            let rows = highlight_rows(highlighter.as_mut(), &item.code);
            used = used.saturating_add(highlighter.map_or(Duration::ZERO, |h| h.spent()));
            serde_json::json!({ "lines": rows })
        })
        .collect();
    let body = serde_json::json!({ "results": results }).to_string();
    write_response(stream, "200 OK", "application/json", &body)
}

/// Whether a request carrying `query_token` or a bearer header may read from this server.
fn is_web_authorized(shared: &Shared, query_token: Option<String>, headers: &[String]) -> bool {
    let auth_token = query_token.or_else(|| {
        headers.iter().rev().find_map(|h| {
            if !h.to_ascii_lowercase().starts_with("authorization:") {
                return None;
            }
            let val = h.split(':').nth(1)?.trim();
            Some(val.strip_prefix("Bearer ")?.trim().to_string())
        })
    });
    !shared.web_requires_auth() || shared.authenticate_web(auth_token.as_deref()).is_some()
}

/// The directories `/file` judges access by.
pub(crate) struct ServeDirs {
    pub(crate) home: Option<PathBuf>,
    pub(crate) temp: PathBuf,
}

impl ServeDirs {
    fn from_env() -> Self {
        Self {
            home: std::env::var("HOME").ok().map(PathBuf::from),
            temp: std::env::temp_dir(),
        }
    }
}

pub(crate) fn serve_file<W: Write>(
    shared: &Shared,
    stream: &mut W,
    query_str: Option<&str>,
    headers: &[String],
    dirs: &ServeDirs,
) -> Result<()> {
    let mut target_path = None;
    let mut session_id = None;
    let mut query_token = None;
    let mut highlight = false;

    if let Some(qs) = query_str {
        for pair in qs.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "path" => target_path = Some(percent_decode(v)),
                    "session" => session_id = Some(percent_decode(v)),
                    "token" => query_token = Some(percent_decode(v)),
                    // Token classes of the file instead of the file, behind the same checks.
                    "highlight" => highlight = v == "1",
                    _ => {}
                }
            }
        }
    }

    if !is_web_authorized(shared, query_token, headers) {
        std::thread::sleep(AUTH_FAIL_DELAY);
        return write_file_refusal(stream, "401 Unauthorized", "未認證或 Token 無效");
    }

    let Some(mut raw_path) = target_path else {
        return write_file_response(
            stream,
            "400 Bad Request",
            TEXT_PLAIN,
            "缺少 path 參數".as_bytes(),
        );
    };

    if let Some(rest) = raw_path.strip_prefix("file://") {
        raw_path = rest.to_string();
    }
    if let Some(rest) = raw_path.strip_prefix("~/") {
        if let Some(home) = &dirs.home {
            raw_path = home.join(rest).to_string_lossy().to_string();
        }
    }
    if let Some((clean, _)) = raw_path.split_once('#') {
        raw_path = clean.to_string();
    }

    let mut resolved_path = PathBuf::from(&raw_path);
    let mut allowed_roots = Vec::new();
    let mut home_wide_roots = Vec::new();
    let mut search_dirs = Vec::new();
    if let Ok(inner) = shared.inner.lock() {
        if let Ok(c) = inner.default_cwd.canonicalize() {
            if !holds_home(&c, dirs.home.as_deref()) {
                allowed_roots.push(c);
            }
        }
        for s in inner.state.sessions.values() {
            let cwd = (!s.cwd.is_empty()).then_some(s.cwd.as_str());
            for dir in cwd.into_iter().chain(s.repo_root.as_deref()) {
                let Ok(c) = Path::new(dir).canonicalize() else {
                    continue;
                };
                if holds_home(&c, dirs.home.as_deref()) {
                    home_wide_roots.push(c);
                } else {
                    allowed_roots.push(c);
                }
            }
        }
        if let Some(s) = session_id
            .as_deref()
            .and_then(|sid| inner.state.sessions.get(sid))
        {
            search_dirs.extend((!s.cwd.is_empty()).then(|| PathBuf::from(&s.cwd)));
            search_dirs.extend(s.repo_root.as_ref().map(PathBuf::from));
        }
        search_dirs.push(inner.default_cwd.clone());
        if resolved_path.is_relative() {
            let mut found = false;
            if let Some(sid) = session_id.as_deref() {
                if let Some(s) = inner.state.sessions.get(sid) {
                    if !s.cwd.is_empty() {
                        let candidate = Path::new(&s.cwd).join(&resolved_path);
                        if candidate.is_file() {
                            resolved_path = candidate;
                            found = true;
                        }
                    }
                    if !found {
                        if let Some(repo) = &s.repo_root {
                            let candidate = Path::new(repo).join(&resolved_path);
                            if candidate.is_file() {
                                resolved_path = candidate;
                                found = true;
                            }
                        }
                    }
                }
            }
            if !found {
                let candidate = inner.default_cwd.join(&resolved_path);
                if candidate.is_file() {
                    resolved_path = candidate;
                }
            }
        }
    }

    // Runs git, so only after the lock is released.
    if !resolved_path.is_file() {
        if let Some(found) = find_moved_or_shortened(Path::new(&raw_path), &search_dirs) {
            resolved_path = found;
        }
    }

    // T83 / T90: Also allow known agent artifact/state directories under $HOME.
    // .gemini/antigravity-cli/brain is allowed for all artifacts.
    // .ertangle, .claude, and .codex are restricted to image files only.
    let mut image_only_roots = Vec::new();
    if let Some(home_path) = &dirs.home {
        let brain_dir = home_path.join(".gemini/antigravity-cli/brain");
        if brain_dir.is_dir() {
            if let Ok(c) = brain_dir.canonicalize() {
                allowed_roots.push(c);
            }
        }
        let image_agent_subdirs = [".ertangle", ".claude", ".codex"];
        for rel in &image_agent_subdirs {
            let dir = home_path.join(rel);
            if dir.is_dir() {
                if let Ok(c) = dir.canonicalize() {
                    image_only_roots.push(c);
                }
            }
        }
    }
    if let Ok(c) = dirs.temp.canonicalize() {
        image_only_roots.push(c);
    }

    let not_found = |stream: &mut W, path: &Path| {
        let body = format!("找不到檔案：{}", path.display());
        write_file_response(stream, "404 Not Found", TEXT_PLAIN, body.as_bytes())
    };
    let resolved_path = match resolved_path.canonicalize() {
        Ok(c) if c.is_file() => c,
        Ok(c) => return not_found(stream, &c),
        Err(_) => return not_found(stream, &resolved_path),
    };

    let access = FileAccess {
        allowed_roots,
        home_wide_roots,
        image_only_roots,
        home: dirs.home.as_ref().and_then(|home| home.canonicalize().ok()),
        signed_in: shared.web_requires_auth(),
        highlight,
    };
    if !access.allows(&resolved_path) {
        let body = "拒絕存取：此檔案不在 Web 版可開啟的範圍內";
        return write_file_response(stream, "403 Forbidden", TEXT_PLAIN, body.as_bytes());
    }

    let meta = match std::fs::metadata(&resolved_path) {
        Ok(m) => m,
        Err(e) => {
            let body = format!("讀取檔案屬性失敗：{e}");
            let status = "500 Internal Server Error";
            return write_file_response(stream, status, TEXT_PLAIN, body.as_bytes());
        }
    };

    if meta.len() > 30 * 1024 * 1024 {
        let body = "檔案過大 (超過 30MB 限制)";
        return write_file_response(stream, "413 Payload Too Large", TEXT_PLAIN, body.as_bytes());
    }

    let bytes = match std::fs::read(&resolved_path) {
        Ok(b) => b,
        Err(e) => {
            let body = format!("讀取檔案失敗：{e}");
            let status = "500 Internal Server Error";
            return write_file_response(stream, status, TEXT_PLAIN, body.as_bytes());
        }
    };

    let (mime, bytes) = if highlight {
        let Some(_permit) = HighlightPermit::take(shared) else {
            return write_file_refusal(stream, "503 Service Unavailable", "busy");
        };
        let json = highlight_json(&resolved_path, &bytes);
        ("application/json; charset=utf-8", json.into_bytes())
    } else {
        (mime_type_for_path(&resolved_path), bytes)
    };
    write_file_response(stream, "200 OK", mime, &bytes)
}

fn handle_ws_session(
    shared: Arc<Shared>,
    mut write_stream: TcpStream,
    mut reader: BufReader<TcpStream>,
) -> Result<()> {
    let (tx, rx) = client_channel(write_stream.try_clone().ok().map(crate::ConnStream::Tcp));

    // Send channel (Server -> WebSocket Client: wrapped as Text Frame)
    let mut ws_writer = write_stream.try_clone()?;
    std::thread::spawn(move || {
        for frame in rx {
            match encode_line(&frame) {
                Ok(line) => {
                    if send_ws_text_frame(&mut ws_writer, line.trim_end()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // Receive loop (WebSocket Client -> Server)
    // Remote connections require token authentication
    let require_auth = shared.web_requires_auth();
    let mut authenticated = !require_auth;
    // The paired device behind this socket, tracked so revoking it closes the connection.
    let mut device: Option<(u64, String)> = None;

    loop {
        let (opcode, payload) = match read_ws_frame(&mut reader) {
            Ok(res) => res,
            Err(_) => break,
        };
        if device
            .as_ref()
            .is_some_and(|(_, id)| !shared.web_device_active(id))
        {
            break;
        }

        match opcode {
            // Text frame
            1 => {
                let text = match String::from_utf8(payload) {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                match decode_line::<Request>(text.trim()) {
                    Ok(mut req) => {
                        if !authenticated {
                            if let Request::Hello { ref token, .. } = req {
                                match shared.authenticate_web(token.as_deref()) {
                                    Some(WebAuth::Master) => authenticated = true,
                                    Some(WebAuth::Device(id)) => {
                                        let conn = shared.bind_web_conn(&id, &tx);
                                        // A revoke that raced the bind has not seen this socket.
                                        let active = shared.web_device_active(&id);
                                        device = Some((conn, id));
                                        if !active {
                                            break;
                                        }
                                        authenticated = true;
                                    }
                                    None => {
                                        std::thread::sleep(AUTH_FAIL_DELAY);
                                        // Notify client of auth failure; ignore if WebSocket disconnected
                                        let _ = tx.send(Frame::error(tr!(
                                            "遠端認證失敗：請提供正確的 Token"
                                        )));
                                        break;
                                    }
                                }
                            } else {
                                std::thread::sleep(AUTH_FAIL_DELAY);
                                // Notify client of auth failure; ignore if WebSocket disconnected
                                let _ = tx.send(Frame::error(tr!(
                                    "未認證的連線：請先發送 Hello 帶 token"
                                )));
                                break;
                            }
                        }
                        // The socket is authenticated here; `handle` only knows the
                        // daemon's own token, so a device token is swapped for it.
                        if let Request::Hello { ref mut token, .. } = req {
                            *token = shared.auth_token();
                        }
                        shared.handle(&tx, req);
                    }
                    Err(e) => {
                        // Notify client of JSON parse error; ignore if WebSocket disconnected
                        let _ = tx.send(Frame::error(tr!("無法解析 JSON：{e}", e = e)));
                    }
                }
            }
            // Ping -> reply with Pong
            9 => {
                // Send Pong frame; ignore if WebSocket disconnected
                let _ = send_ws_frame(&mut write_stream, 10, &payload);
            }
            // Close frame
            8 => {
                // Send Close frame; ignore if WebSocket disconnected
                let _ = send_ws_frame(&mut write_stream, 8, &[]);
                break;
            }
            _ => {}
        }
    }

    if let Some((conn, _)) = device {
        shared.unbind_web_conn(conn);
    }
    Ok(())
}

pub(crate) const MAX_WS_PAYLOAD_LEN: usize = 30 * 1024 * 1024;

/// Reads a single RFC 6455 WebSocket frame.
fn read_ws_frame<R: Read>(reader: &mut R) -> Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 2];
    reader.read_exact(&mut header)?;

    let opcode = header[0] & 0x0F;
    let masked = (header[1] & 0x80) != 0;
    let mut len = (header[1] & 0x7F) as usize;

    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext)?;
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        let raw_len = u64::from_be_bytes(ext);
        if raw_len > MAX_WS_PAYLOAD_LEN as u64 {
            bail!("WebSocket 承載過大 (超過 30MB 限制)");
        }
        len = raw_len as usize;
    }

    if len > MAX_WS_PAYLOAD_LEN {
        bail!("WebSocket 承載過大 (超過 30MB 限制)");
    }

    let mask_key = if masked {
        let mut key = [0u8; 4];
        reader.read_exact(&mut key)?;
        Some(key)
    } else {
        None
    };

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;

    if let Some(mask) = mask_key {
        for (b, &m) in payload.iter_mut().zip(mask.iter().cycle()) {
            *b ^= m;
        }
    }

    Ok((opcode, payload))
}

/// Sends an RFC 6455 WebSocket Text Frame (unmasked, per server specification).
fn send_ws_text_frame<W: Write>(writer: &mut W, text: &str) -> Result<()> {
    send_ws_frame(writer, 1, text.as_bytes())
}

/// Sends an RFC 6455 frame.
fn send_ws_frame<W: Write>(writer: &mut W, opcode: u8, data: &[u8]) -> Result<()> {
    let mut header = Vec::with_capacity(10);
    // FIN (0x80) | Opcode
    header.push(0x80 | (opcode & 0x0F));

    let len = data.len();
    if len <= 125 {
        header.push(len as u8);
    } else if len <= 65535 {
        header.push(126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }

    writer.write_all(&header)?;
    writer.write_all(data)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_server_keeps_accepting_after_running_out_of_files() {
        let running = AtomicBool::new(true);
        let mut results = vec![
            Ok(7),
            Err(std::io::ErrorKind::WouldBlock.into()),
            Err(nix::errno::Errno::EMFILE.into()),
        ];
        let mut served = Vec::new();
        accept_while_running(
            &running,
            || results.pop().unwrap(),
            |stream| {
                served.push(stream);
                running.store(false, Ordering::Relaxed);
            },
        );
        assert_eq!(served, [7]);
    }

    #[test]
    fn test_sha1_known_vectors() {
        assert_eq!(
            hex::encode(sha1(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            hex::encode(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn test_ws_accept_known_key() {
        // RFC 6455 sample key
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let accept = compute_ws_accept(key);
        assert_eq!(accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn test_percent_decode() {
        assert_eq!(percent_decode("hello%20world"), "hello world");
        assert_eq!(percent_decode("foo+bar%2Fbaz"), "foo bar/baz");
        assert_eq!(percent_decode("%E6%B8%AC%E8%A9%A6"), "測試");
    }

    #[test]
    fn test_mime_type_for_path() {
        assert_eq!(mime_type_for_path(Path::new("photo.png")), "image/png");
        assert_eq!(mime_type_for_path(Path::new("pic.jpg")), "image/jpeg");
        assert_eq!(
            mime_type_for_path(Path::new("src/main.rs")),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("Cargo.toml")),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("data.json")),
            "application/json; charset=utf-8"
        );
        assert_eq!(
            mime_type_for_path(Path::new("bin/app")),
            "application/octet-stream"
        );
    }

    #[test]
    fn test_read_ws_frame_exceeds_max_payload() {
        let mut data = Vec::new();
        data.push(0x81); // opcode 1
        data.push(127); // 64-bit len
        let oversized = (MAX_WS_PAYLOAD_LEN as u64) + 1;
        data.extend_from_slice(&oversized.to_be_bytes());
        let mut cursor = std::io::Cursor::new(data);
        let res = read_ws_frame(&mut cursor);
        assert!(res.is_err());
        assert!(res.unwrap_err().to_string().contains("超過 30MB 限制"));
    }

    #[test]
    fn test_read_ws_frame_valid_frames() {
        // Unmasked frame
        let unmasked = vec![0x81, 0x05, b'h', b'e', b'l', b'l', b'o'];
        let (opcode, payload) = read_ws_frame(&mut std::io::Cursor::new(unmasked)).unwrap();
        assert_eq!(opcode, 1);
        assert_eq!(payload, b"hello");

        // Masked frame
        let mask = [0x12, 0x34, 0x56, 0x78];
        let original = b"world";
        let mut masked_payload = Vec::new();
        for (i, &b) in original.iter().enumerate() {
            masked_payload.push(b ^ mask[i % 4]);
        }
        let mut frame = vec![0x81, 0x80 | 0x05];
        frame.extend_from_slice(&mask);
        frame.extend_from_slice(&masked_payload);

        let (opcode, payload) = read_ws_frame(&mut std::io::Cursor::new(frame)).unwrap();
        assert_eq!(opcode, 1);
        assert_eq!(payload, b"world");
    }

    #[test]
    fn test_is_path_allowed() {
        let tmp = std::env::temp_dir().canonicalize().unwrap();
        let sub = tmp.join("ertangle_test_allowed");
        let allowed_roots = vec![sub.clone()];

        let child = sub.join("file.txt");
        assert!(is_path_allowed(&child, &allowed_roots));
        assert!(is_path_allowed(&sub, &allowed_roots));

        // Outside path: /etc/passwd
        assert!(!is_path_allowed(Path::new("/etc/passwd"), &allowed_roots));

        // Sibling directory or parent
        let sibling = tmp.join("ertangle_test_sibling");
        assert!(!is_path_allowed(&sibling, &allowed_roots));
        assert!(!is_path_allowed(&tmp, &allowed_roots));
    }

    #[test]
    fn a_paired_browser_tries_its_token_before_pairing_again() {
        assert!(INDEX_HTML.contains("if (pairSecret && !token) openPairSheet();"));
        // Pairing is the fallback when the daemon rejects the stored token.
        let error = INDEX_HTML.find("op === \"error\"").expect("error frame");
        assert!(INDEX_HTML[error..].contains("if (authFailed && pairSecret) {"));
        // Once the token is accepted the link is dropped.
        let ready = INDEX_HTML.find("op === \"ready\"").expect("ready frame");
        let next = INDEX_HTML[ready..].find("} else if").expect("next frame") + ready;
        assert!(INDEX_HTML[ready..next].contains("pairSecret = \"\";"));
    }

    #[test]
    fn question_banner_is_outside_tab_views() {
        let main_start = INDEX_HTML.find("<main>").expect("main element");
        let banner = INDEX_HTML
            .find("id=\"urgent-approval-banner\"")
            .expect("question banner");
        let first_tab = INDEX_HTML.find("class=\"tab-view").expect("tab view");
        assert!(main_start < banner && banner < first_tab);

        let css_start = INDEX_HTML.find(".urgent-banner {").expect("banner CSS");
        let css_end = INDEX_HTML[css_start..].find('}').expect("banner CSS end") + css_start;
        let css = &INDEX_HTML[css_start..css_end];
        assert!(css.contains("position: sticky;"));
        assert!(css.contains("top: 0;"));
    }

    #[test]
    fn question_card_is_vertical_and_survives_rerender() {
        // Option rows are vertical full-width labels, not crammed into .btn-row.
        assert!(INDEX_HTML.contains(".q-opt {"));
        assert!(INDEX_HTML.contains("class=\"q-opt-desc\""));
        assert!(INDEX_HTML.contains(".q-submit-row { display:flex; justify-content:flex-end;"));
        // Minimal list style: options sit in a divided list inside an accent-bar panel.
        assert!(
            INDEX_HTML.contains("<div class=\"q-list${q.multi_select ? \" q-multi\" : \"\"}\">")
        );
        assert!(INDEX_HTML.contains("q-group q-panel"));
        // Options show a 1-9 keycap and a right-side mark (✓ / checkbox) instead of native dots.
        assert!(INDEX_HTML.contains("<span class=\"q-key\">"));
        assert!(INDEX_HTML.contains("<span class=\"q-mark\"></span>"));
        assert!(
            INDEX_HTML.contains("document.addEventListener(\"keydown\", handleQuestionDigitKey);")
        );
        // iOS Safari zooms on inputs below 16px.
        assert!(css_px(".q-custom", "font-size") >= 16);
        assert!(css_px(".q-opt", "min-height") >= 44);
        // Re-render is gated by a signature so selections and custom text persist.
        assert!(INDEX_HTML.contains("function setCardHtml("));
        assert!(INDEX_HTML.contains("el.dataset.sig === sig"));
        assert!(!INDEX_HTML.contains("urgentActionRow.innerHTML = questionAnswerHtml"));
        // Grouped questions share one submit that sends one op per question.
        assert!(INDEX_HTML.contains("function questionGroupOf("));
        assert!(INDEX_HTML.contains("function submitQuestionGroup("));
        assert!(INDEX_HTML.contains("payloads.every(p => !p.answers.length)"));
        assert!(INDEX_HTML.contains("op: \"answer_question\""));
        // Enter in the custom input submits.
        assert!(INDEX_HTML.contains("event.key==='Enter'"));
    }

    #[test]
    fn chat_question_renders_inline_above_composer() {
        let slot = INDEX_HTML
            .find("id=\"chat-question-slot\"")
            .expect("inline question slot");
        let transcript = INDEX_HTML
            .find("id=\"chat-transcript\"")
            .expect("transcript");
        let composer = INDEX_HTML.find("id=\"chat-composer\"").expect("composer");
        assert!(transcript < slot && slot < composer);
        // The inline question must scroll instead of pushing the composer off screen.
        assert!(css_value("#chat-question-slot", "max-height").is_some());
        assert_eq!(css_value("#chat-question-slot", "overflow-y"), Some("auto"));
        assert!(INDEX_HTML.contains("function answerQuestionInChat("));
        // Session-less questions (cross-host spawn) are answered on Review and still counted.
        assert!(INDEX_HTML.contains("switchNavTab(\"review\")"));
        assert!(INDEX_HTML.contains("!state.sessions[q.session] || inScope("));
    }

    #[test]
    fn composer_supports_image_attachments() {
        assert!(INDEX_HTML.contains("id=\"attach-input\" type=\"file\" accept=\"image/png,image/jpeg,image/gif,image/webp\" multiple"));
        assert!(INDEX_HTML.contains("function addImageFiles("));
        assert!(INDEX_HTML.contains("promptTextarea.addEventListener(\"paste\""));
        assert!(INDEX_HTML.contains("chatView.addEventListener(\"drop\""));
        assert!(INDEX_HTML.contains("MAX_ATTACH_BYTES = 5 * 1024 * 1024"));
        assert!(INDEX_HTML.contains("MAX_ATTACH_SIDE = 2000"));
        assert!(INDEX_HTML.contains("canvas.toBlob("));
        // base64 payload has the data: prefix stripped and images may be sent without text.
        assert!(INDEX_HTML.contains(".replace(/^data:[^;]*;base64,/, \"\")"));
        assert!(INDEX_HTML.contains("(!text && !pendingImages.length)"));
        assert!(INDEX_HTML.contains("const atts = pendingImages.map("));
        assert!(INDEX_HTML.contains("attachments: atts,"));
        assert!(!INDEX_HTML.contains("attachments: [],\n        queue: queueMode"));
    }

    /// T165: the Review page lists paired hosts and offers only disable.
    #[test]
    fn web_ui_lists_paired_hosts_with_a_disable_button() {
        for needle in [
            "id=\"review-hosts-list\"",
            "op === \"x_host_peers\"",
            "peers_op: { op: \"list\" }",
            "peers_op: { op: \"disable\", host }",
            "data-host=\"${escapeHtml(p.host)}\"",
        ] {
            assert!(INDEX_HTML.contains(needle), "{needle}");
        }
    }

    /// T161: B's pairing code notice is delivered to the Web UI as a session-less `xhost-pair`
    /// question whose text carries the 6-digit code, so the Review page can show it large.
    #[test]
    fn pairing_notice_payload_carries_code_for_web_ui() {
        let question = crate::xhost_spawn::pair_notice_question("phone-host", "482913");
        assert_eq!(question.session, "xhost-pair");
        assert!(
            !question.custom,
            "B's notice is display-only, not a code-entry question"
        );
        let payload = serde_json::to_string(&ertangle_core::Event::QuestionRequested { question })
            .expect("serialize question event for the Web UI");
        assert!(payload.contains("482913"), "payload must carry the code");
        assert!(
            payload.contains("\"session\":\"xhost-pair\""),
            "payload must carry the pairing marker session"
        );
        assert!(
            payload.contains("關閉"),
            "single dismiss option must be present"
        );
    }

    /// T161: The Review page renders the pairing notice above the approval slot with a large
    /// monospace code, a pulsing nav badge, and a numeric 6-digit code entry on the sender.
    #[test]
    fn web_ui_shows_cross_host_pairing_notice_and_code_entry() {
        let pairing_slot = INDEX_HTML
            .find("id=\"review-pairing-slot\"")
            .expect("review pairing slot");
        let approval_slot = INDEX_HTML
            .find("id=\"review-approval-slot\"")
            .expect("review approval slot");
        assert!(
            pairing_slot < approval_slot,
            "pairing notice must sit at the top of the Review page"
        );

        assert!(INDEX_HTML.contains("const XHOST_PAIR_SESSION = \"xhost-pair\";"));
        assert!(INDEX_HTML.contains("const XHOST_SPAWN_SESSION = \"xhost-spawn\";"));
        assert!(INDEX_HTML.contains("function pairingNoticeOf("));
        assert!(INDEX_HTML.contains("function pairingNoticeHtml("));
        assert!(INDEX_HTML.contains("function dismissPairingNotice("));
        assert!(INDEX_HTML.contains("setCardHtml(\n          reviewPairingSlot,"));

        // Large monospace code, readable from a phone across the room.
        assert_eq!(
            css_value(".pair-code", "font-family"),
            Some("var(--font-mono)")
        );
        assert!(css_px(".pair-code", "font-size") >= 32);

        // A-side code entry: numeric keyboard, six digits, one-time-code autofill.
        assert!(INDEX_HTML.contains("function questionCustomAttrs("));
        assert!(INDEX_HTML.contains("inputmode=\"numeric\""));
        assert!(INDEX_HTML.contains("maxlength=\"6\""));
        assert!(INDEX_HTML.contains("autocomplete=\"one-time-code\""));
        assert!(INDEX_HTML.contains("el.value.replace(/\\D/g, \"\").slice(0, 6)"));

        // Notification badge (nav + title) while pairing or xhost-spawn questions are pending.
        assert!(INDEX_HTML.contains(".nav-badge.attention {"));
        assert!(INDEX_HTML.contains("navBadge.classList.toggle(\"attention\""));
        assert!(INDEX_HTML.contains("● ertangle companion"));
        assert!(INDEX_HTML.contains("const pendingXhostSpawn ="));
    }

    /// T161: Spawn-consent and ambiguous-project options are full paths, so the option label must
    /// wrap instead of overflowing the question card on narrow screens.
    #[test]
    fn question_option_labels_wrap_long_full_paths() {
        assert_eq!(
            css_value(".q-opt-label", "overflow-wrap"),
            Some("anywhere"),
            "long project full paths must wrap inside option labels"
        );
        assert!(INDEX_HTML.contains("escapeHtml(opt.label)"));
    }

    /// Prompting a stopped session asks to resume first, like the TUI (T88).
    #[test]
    fn composer_confirms_resume_for_stopped_sessions() {
        assert!(INDEX_HTML.contains("function confirmResumeBeforePrompt(text, attachments)"));
        assert_eq!(
            INDEX_HTML.matches("if (confirmResumeBeforePrompt(").count(),
            2,
            "both the normal and `//` prompt paths must confirm resume"
        );
        assert!(
            INDEX_HTML.contains("{ exited: \"已結束\", failed: \"失敗\", sleeping: \"休眠中\" }")
        );
        assert!(INDEX_HTML.contains("op: \"resume\", session: sid, prompt: text"));
        assert!(INDEX_HTML.contains("op: \"wake\", session: sid"));
    }

    /// T71: `updateAllViews` throws a swallowed ReferenceError when an identifier it uses is
    /// undefined, leaving the Review slot stale. Every `pendingKeys` use needs a declaration.
    #[test]
    fn index_html_declares_pending_keys_before_use() {
        let decl = INDEX_HTML.find("const pendingKeys = ");
        let first_use = INDEX_HTML.find("pendingKeys.length");
        assert!(decl.is_some(), "pendingKeys must be declared");
        assert!(decl < first_use, "pendingKeys must be declared before use");
    }

    /// Runs the approval functions of the page with `script` after them; `None` without node.
    fn run_approval_script(script: &str) -> Option<String> {
        use std::io::Write;
        let start = INDEX_HTML.find("const RISK_LABELS = {").expect("start");
        let end = INDEX_HTML.find("function questionCardsHtml(").expect("end");
        let code = format!(
            "const state = {{ sessions: {{ s: {{ permission: 'auto', cwd: '/w' }} }} }};\n\
             const escapeHtml = t => String(t).replace(/&/g, '&amp;').replace(/</g, '&lt;');\n\
             {}\n{script}",
            &INDEX_HTML[start..end]
        );
        let mut node = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        let mut stdin = node.stdin.take().expect("stdin");
        stdin.write_all(code.as_bytes()).expect("write script");
        drop(stdin);
        let out = node.wait_with_output().expect("node");
        assert!(out.status.success(), "the page's script failed");
        Some(String::from_utf8(out.stdout).expect("utf-8"))
    }

    /// The page must read a request the way core does, or people approve something else than
    /// what is remembered.
    #[test]
    fn the_page_reads_requests_like_core() {
        use ertangle_core::{view_request, RequestKind};
        let requests = [
            ("Bash", r#"{"command":"make","cwd":"/x","description":"d"}"#),
            ("Bash", r#"{"command":"ls","cmd":"other"}"#),
            ("Bash", "make\n(/x)"),
            ("Bash", "[1]"),
            ("shell", r#""ls -l""#),
            (
                "Edit",
                r#"{"file_path":"/a","new_string":"n","old_string":"o"}"#,
            ),
            ("Edit", r#"{"paths":["/a","/b"],"diff":"+x"}"#),
            ("Edit", r#"{"path":"/a","paths":["/b"]}"#),
            ("Edit", r#"{"path":"/a","paths":["/b",1]}"#),
            ("Edit", r#"{"paths":[]}"#),
            ("Edit", r#"{"path":1,"x":null}"#),
            ("Edit", "{}"),
            ("Permissions", "needs network"),
        ];
        let input: Vec<_> = requests
            .iter()
            .map(|(title, detail)| serde_json::json!({ "title": title, "detail": detail }))
            .collect();
        let script = format!(
            "console.log(JSON.stringify({}.map(viewRequest)));",
            serde_json::Value::from(input)
        );
        let Some(out) = run_approval_script(&script) else {
            return;
        };
        let views: Vec<serde_json::Value> = serde_json::from_str(&out).expect("views");
        for ((title, detail), page) in requests.iter().zip(views) {
            let core = view_request(title, detail);
            let kind = match core.kind {
                RequestKind::Command => "command",
                RequestKind::File => "file",
                RequestKind::Other => "other",
            };
            let core = serde_json::json!({
                "kind": kind, "subject": core.subject, "fields": core.fields,
            });
            assert_eq!(page, core, "{detail}");
        }
    }

    #[test]
    fn the_page_says_why_it_asks_and_what_always_covers() {
        let script = r#"
            const show = r => console.log(approvalHtml({ session: "s", risks: [], ...r }).replace(/\s+/g, " "));
            show({ title: "Bash", detail: '{"command":"a\\u202eb<i>"}', risks: [{ kind: "force-push", target: "origin dev", exact: true }] });
            show({ title: "Edit", detail: '{"paths":["/a","/b"]}', note: "broken rules" });
            show({ title: "Edit", detail: "{}", once_only: true });
        "#;
        let Some(out) = run_approval_script(script) else {
            return;
        };
        let lines: Vec<&str> = out.lines().collect();
        let [push, files, unknown] = lines.as_slice() else {
            panic!("{out}");
        };
        assert!(
            push.contains("需要核准的原因：強制 push (origin dev)"),
            "{push}"
        );
        assert!(push.contains("不再詢問：強制 push (origin dev)"), "{push}");
        assert!(push.contains(r"a\u{202e}b&lt;i>"), "{push}");
        assert!(files.contains("需要核准的原因：broken rules"), "{files}");
        assert!(files.contains("處理這些檔案"), "{files}");
        assert!(unknown.contains("這種請求每次都會詢問"), "{unknown}");
    }

    /// T73c: Ended sessions are folded into a collapsed group across session lists.
    #[test]
    fn ended_sessions_folded_into_collapsed_group() {
        assert!(INDEX_HTML.contains("已結束 ("));
        assert!(INDEX_HTML.contains("ertangle_sessions_ended_open"));
        assert!(INDEX_HTML.contains("ertangle_ov_ended_open"));
        assert!(INDEX_HTML.contains("ertangle_picker_ended_open"));
    }

    /// T73c: Sessions tab has a prune button with confirm prompt sending `{op: "prune"}`.
    #[test]
    fn prune_button_and_request() {
        assert!(INDEX_HTML.contains("清理已結束"));
        assert!(INDEX_HTML.contains("pruneSessions()"));
        assert!(INDEX_HTML.contains("op: \"prune\""));
        assert!(INDEX_HTML.contains("showConfirm("));
    }

    /// T95: Web UI uses a styled confirm dialog instead of native window.confirm.
    #[test]
    fn web_ui_uses_styled_confirm_dialog() {
        assert!(INDEX_HTML.contains("function showConfirm("));
        assert!(
            !INDEX_HTML.contains("window.confirm("),
            "no window.confirm() calls allowed in index.html"
        );
        assert!(
            !INDEX_HTML.contains(" confirm(\""),
            "no native confirm(\"...\") calls allowed in index.html"
        );
        // Opening from an Enter keydown must not let the same event confirm the dialog.
        assert!(INDEX_HTML.contains("setTimeout(() => { if (!closed) document.addEventListener(\"keydown\", onKeyDown); }, 0);"));
    }

    /// T73c: Sessions tab has a collapsed archived list with tap-to-transcript and resume.
    #[test]
    fn archived_sessions_list_and_transcript_drawer() {
        assert!(INDEX_HTML.contains("已封存 ("));
        assert!(INDEX_HTML.contains("ertangle_archived_sessions_open"));
        assert!(INDEX_HTML.contains("openArchivedTranscript("));
        assert!(INDEX_HTML.contains("id=\"sheet-archived-transcript\""));
        assert!(INDEX_HTML.contains("archive_pruned"));
    }

    /// T74b: composer command palette combines built-in web commands with native agent slash
    /// commands, and `!cmd` / `/exec cmd` are sent as `{op: "exec"}` requests.
    #[test]
    fn web_supports_command_palette_and_shell_exec() {
        assert!(INDEX_HTML.contains("id=\"cmd-palette\""));
        assert!(INDEX_HTML.contains("id=\"btn-cmd-palette\""));
        assert!(INDEX_HTML.contains("id=\"btn-shell-prefix\""));
        assert!(INDEX_HTML.contains("const WEB_COMMANDS = ["));
        assert!(INDEX_HTML.contains("function toggleCmdPalette(side)"));
        assert!(INDEX_HTML.contains("function prefillShellCmd()"));
        assert!(INDEX_HTML.contains("function syncCmdPalette("));
        assert!(INDEX_HTML.contains("function selectCmdPaletteItem("));
        assert!(INDEX_HTML.contains("function handlePromptKey("));
        assert!(INDEX_HTML.contains("ArrowDown"));
        assert!(INDEX_HTML.contains("ArrowUp"));
        assert!(INDEX_HTML.contains("line.startsWith(\"⌘ \")"));
        assert!(INDEX_HTML.contains("kind === \"session_commands\""));
        assert!(INDEX_HTML.contains("slash_commands = event.commands || []"));
        assert!(INDEX_HTML.contains("placeholder=\"輸入 Prompt、:命令、/指令 或 !Shell 指令…\""));
        assert!(INDEX_HTML.contains("text.startsWith(\"!!\")"));
        assert!(INDEX_HTML.contains("const command = text.slice(2).trim()"));
        assert!(INDEX_HTML.contains("attach_to_prompt: true"));
        assert!(INDEX_HTML.contains("const command = text.slice(1).trim()"));
        assert!(INDEX_HTML.contains("op: \"exec\", session: activeSession, command"));
        assert!(INDEX_HTML.contains("verb === \"exec\" || verb === \"sh\""));
        assert!(INDEX_HTML.contains("已送出 Shell 命令"));
        assert!(INDEX_HTML.contains("text.startsWith(\"//\")"));
        assert!(INDEX_HTML.contains("webCommandByVerb(verb)"));
    }

    /// The JavaScript of the command palette and routing, cut out of the page for a Node run.
    fn command_palette_js() -> String {
        let start = INDEX_HTML
            .find("    const WEB_COMMANDS = [")
            .expect("WEB_COMMANDS");
        let end = INDEX_HTML[start..]
            .find("    let cmdPaletteItems")
            .expect("palette state")
            + start;
        let mut js = INDEX_HTML[start..end].to_string();
        for name in [
            "function activeSlashCommands()",
            "function activeAgentName()",
            "function isBuiltinVerb(",
            "function builtinPaletteItems(",
            "function agentPaletteItems(",
            "function webCommandByVerb(",
            "function routeCommand(",
        ] {
            let at = INDEX_HTML.find(name).expect(name);
            let body_end = INDEX_HTML[at..].find("\n    }\n").expect("function end") + at + 7;
            js.push_str("    ");
            js.push_str(&INDEX_HTML[at..body_end]);
        }
        js
    }

    /// A prompt sent while the agent is busy stays dimmed until the agent takes it.
    #[test]
    fn web_shows_pending_prompts_until_delivered() {
        assert!(INDEX_HTML.contains("if (event.pending) {"));
        assert!(INDEX_HTML.contains("kind === \"prompt_delivered\""));
        assert!(INDEX_HTML.contains("rows.push(...pendingPromptRows(activeSession));"));
        assert!(INDEX_HTML.contains("等待送達"));
        let mut js = String::new();
        for name in [
            "function getOwn(",
            "function setOwn(",
            "function delOwn(",
            "function pushPromptLines(",
            "function pendingMatches(",
            "function flushPendingPrompts(",
            "function getOrCreateTranscript(",
        ] {
            let at = INDEX_HTML.find(name).expect(name);
            let end = INDEX_HTML[at..].find("\n    }\n").expect("function end") + at + 7;
            js.push_str(&INDEX_HTML[at..end]);
        }
        let script = format!(
            "{js}\n{}",
            r#"
const isSafeKey = k => typeof k === "string";
let state = { sessions: { s1: { label: "w", slash_commands: [] } },
  transcripts: { s1: ["❯ first"] },
  pending_prompts: { s1: [{ text: "a", from: null }, { text: "b\nmore", from: null }] } };
const assert = require("assert");
assert.ok(!pendingMatches({ text: "a" }, "zzz"));
assert.ok(!pendingMatches({ text: "ok" }, "looks ok"));
assert.ok(pendingMatches({ text: " ok\n" }, "ok"));
assert.ok(pendingMatches({ text: "b\nmore" }, "[ctx]\nb\nmore"));
flushPendingPrompts("s1", 2);
assert.deepStrictEqual(state.transcripts.s1, ["❯ first", "❯ a", "❯ b", "  more"]);
assert.ok(!("s1" in state.pending_prompts));
"#
        );
        let Ok(mut child) = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("node not found; skipping the pending prompt run");
            return;
        };
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(script.as_bytes()).expect("write script");
        }
        let out = child.wait_with_output().expect("node output");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn web_has_send_now_button_and_command() {
        assert!(INDEX_HTML.contains("立即送出"));
        assert!(INDEX_HTML.contains("onclick=\"sendNow()\""));
        assert!(INDEX_HTML.contains(":sendnow"));
        assert!(INDEX_HTML.contains("op: \"send_now\""));
    }

    /// Usage against the limit and the typed token amounts, run for real when Node is available.
    #[test]
    fn web_token_amounts_are_parsed_and_shown() {
        let start = INDEX_HTML
            .find("    function totalTokens(s) {")
            .expect("totalTokens");
        let end = INDEX_HTML[start..]
            .find("    // A session stopped at its limit must not read as idle.")
            .expect("end of the token helpers")
            + start;
        let script = format!(
            "{}\n{}",
            &INDEX_HTML[start..end],
            r#"
const assert = require("assert");
assert.strictEqual(parseTokens("30M"), 30000000);
assert.strictEqual(parseTokens(" 1.5m "), 1500000);
assert.strictEqual(parseTokens("500k"), 500000);
assert.strictEqual(parseTokens("12,000,000"), 12000000);
assert.strictEqual(parseTokens("0"), 0);
for (const bad of ["", "M", "lots", "-5M", "3G"]) assert.ok(isNaN(parseTokens(bad)), bad);
const cost = { input_tokens: 10000000, output_tokens: 500000 };
assert.strictEqual(limitUsage({ cost, token_limit: 12000000 }), "10.5M/12M tok (88%)");
assert.strictEqual(limitUsage({ cost, token_limit: 0 }), "");
assert.strictEqual(limitUsage({ cost: { ...cost, usd: 2 }, token_limit: 12000000, budget_usd: 5 }), "$2.00/$5");
"#
        );
        let Ok(mut child) = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("node not found; skipping the token amount run");
            return;
        };
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(script.as_bytes()).expect("write script");
        }
        let out = child.wait_with_output().expect("node output");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn highlight_json_counts_utf16_units_and_leaves_unknown_files_plain() {
        let source = "\u{feff}// 中🎉\r\nlet a = 1;\n";
        let json: serde_json::Value =
            serde_json::from_str(&highlight_json(Path::new("a.rs"), source.as_bytes())).unwrap();
        let lines = json["lines"].as_array().unwrap();
        let widths: Vec<u64> = lines
            .iter()
            .map(|l| {
                let runs = l.as_array().unwrap();
                runs.iter()
                    .skip(1)
                    .step_by(2)
                    .filter_map(|n| n.as_u64())
                    .sum()
            })
            .collect();
        // `// 中🎉\r` is 3 + 1 + 2 + 1 units.
        assert_eq!(widths, [7, 10, 0]);
        assert_eq!(
            highlight_json(Path::new("a.zzz"), b"<script>"),
            r#"{"lines":[]}"#
        );
    }

    #[test]
    fn highlight_requests_pass_the_same_checks_as_the_file() {
        let base = ertangle_test_support::temp_dir("ertangle_test_highlight");
        let home = base.join("home");
        std::fs::create_dir_all(home.join(".ertangle")).unwrap();
        let secret = home.join(".ertangle/config.toml");
        std::fs::write(&secret, "token = 1").unwrap();
        let workspace = base.join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let code = workspace.join("a.rs");
        std::fs::write(&code, "fn a() { \"<script>\"; }\n").unwrap();
        let shared = crate::Shared::restore(
            &base.join("events.log"),
            crate::PolicyEngine::default(),
            workspace,
            Some("secret".to_string()),
        )
        .unwrap();
        let get = |path: &Path, extra: &str| {
            let query = format!("path={}{extra}", path.display());
            let mut buf = Vec::new();
            serve_file(&shared, &mut buf, Some(&query), &[], &dirs_at(&home)).unwrap();
            String::from_utf8_lossy(&buf).into_owned()
        };
        let denied = get(&code, "&highlight=1");
        assert!(denied.starts_with("HTTP/1.1 401"), "{denied}");
        let refused = get(&secret, "&highlight=1&token=secret");
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        let raw = get(&code, "&token=secret");
        assert!(raw.ends_with("fn a() { \"<script>\"; }\n"), "{raw}");
        let spans = get(&code, "&highlight=1&token=secret");
        assert!(spans.contains("application/json"), "{spans}");
        assert!(spans.contains("\"lines\":[["), "{spans}");
        // Only numbers travel; the page colours the text it fetched itself.
        assert!(!spans.contains("script"), "{spans}");
    }

    /// The page escapes the file's text and only ever adds its own class names.
    #[test]
    fn web_highlighting_escapes_text_and_rejects_bad_runs() {
        let start = INDEX_HTML
            .find("    const HIGHLIGHT_CLASSES = [")
            .expect("classes");
        let end = INDEX_HTML[start..]
            .find("    // 純文字已經顯示")
            .expect("end of the line builder")
            + start;
        let esc = INDEX_HTML
            .find("    function escapeHtml(str) {")
            .expect("esc");
        let esc_end = INDEX_HTML[esc..].find("\n    }\n").expect("esc end") + esc + 7;
        let script = format!(
            "{}\n{}\n{}",
            &INDEX_HTML[esc..esc_end],
            &INDEX_HTML[start..end],
            r#"
const assert = require("assert");
assert.strictEqual(highlightLineHtml("<script>", [4, 1, 0, 7]),
  '<span class="hl-keyword">&lt;</span>script&gt;');
assert.strictEqual(highlightLineHtml("a🎉", [2, 3]), '<span class="hl-string">a🎉</span>');
for (const bad of [undefined, [1, 2], [99, 3], ["length", 3], [1, -1], [1, "3"]]) {
  assert.strictEqual(highlightLineHtml("abc", bad), null, String(bad));
}
"#
        );
        run_node(&script, "highlight");
    }

    /// Run `script` with node, failing on its errors. Skipped when node is not installed.
    fn run_node(script: &str, label: &str) {
        use std::io::Write;
        let Ok(mut child) = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("node not found; skipping the {label} run");
            return;
        };
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(script.as_bytes()).expect("write script");
        drop(stdin);
        let out = child.wait_with_output().expect("node output");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn the_page_names_every_token_class_in_code_order() {
        let start = INDEX_HTML
            .find("const HIGHLIGHT_CLASSES = [")
            .expect("list");
        let list = &INDEX_HTML[start..];
        let list = &list[list.find('[').expect("open") + 1..list.find(']').expect("close")];
        let page: Vec<&str> = list
            .split(',')
            .map(|name| name.trim().trim_matches('"'))
            .collect();
        let core: Vec<String> = ertangle_core::highlight::TokenClass::ALL
            .iter()
            .enumerate()
            .map(|(index, class)| {
                assert_eq!(usize::from(class.code()), index);
                match index {
                    0 => String::new(),
                    _ => format!("hl-{}", format!("{class:?}").to_lowercase()),
                }
            })
            .collect();
        assert_eq!(page, core);
        for name in &core[1..] {
            assert!(
                INDEX_HTML.contains(&format!(".{name} {{")),
                "{name} has no style"
            );
        }
    }

    #[test]
    fn web_retries_failed_code_batches_and_caches_only_answers() {
        let start = INDEX_HTML.find("    // 對話中的程式碼區塊").expect("start");
        let end = INDEX_HTML[start..]
            .find("    new MutationObserver(scanCodeBlocks)")
            .expect("end")
            + start;
        let script = format!(
            "{}\n{}\n{}",
            r#"
const timers = [];
globalThis.setTimeout = (fn, ms) => timers.push({ fn, ms });
let reply;
globalThis.fetch = () => reply();
const token = "", escapeHtml = s => s, highlightLineHtml = s => `<i>${s}</i>`;
const element = { dataset: { hlLang: "rust" }, textContent: "a", innerHTML: "a", isConnected: true };
const document = { querySelectorAll: () => element.dataset.hlDone ? [] : [element] };
"#,
            &INDEX_HTML[start..end],
            r#"
const assert = require("assert");
const tick = async () => {
  const t = timers.shift();
  t.fn();
  for (let i = 0; i < 10; i++) await Promise.resolve();
  return t.ms;
};
(async () => {
  reply = () => Promise.reject(new Error("offline"));
  scanCodeBlocks();
  await tick();
  assert.strictEqual(hlCache.size, 0, "a failure is not cached");
  reply = () => Promise.resolve({ ok: false });
  assert.strictEqual(await tick(), 1000);
  reply = () => Promise.resolve({ ok: true, json: () => ({ results: [{ lines: [[0, 1]] }] }) });
  assert.strictEqual(await tick(), 2000);
  assert.strictEqual(element.innerHTML, "<i>a</i>");
  assert.strictEqual(timers.length, 0);

  // Gives up after a few tries.
  delete element.dataset.hlDone;
  element.textContent = "b";
  reply = () => Promise.resolve({ ok: false });
  scanCodeBlocks();
  let tries = 0;
  while (timers.length) { await tick(); tries++; }
  assert.strictEqual(tries, HL_MAX_ATTEMPTS);
})().catch(e => { console.error(e); process.exit(1); });
"#
        );
        run_node(&script, "retry");
    }

    #[test]
    fn highlight_endpoint_rejects_strangers_and_oversized_requests() {
        let base = ertangle_test_support::temp_dir("ertangle_test_highlight_api");
        let shared = crate::Shared::restore(
            &base.join("events.log"),
            crate::PolicyEngine::default(),
            base.clone(),
            Some("secret".to_string()),
        )
        .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let permits = shared.clone();
        let post = |auth: &str, length: usize, body: &str| {
            let shared = shared.clone();
            let mut client = TcpStream::connect(addr).unwrap();
            let (stream, _) = listener.accept().unwrap();
            let server = std::thread::spawn(move || handle_http_or_ws(shared, stream));
            write!(
                client,
                "POST /api/highlight HTTP/1.1\r\n{auth}Content-Length: {length}\r\n\r\n{body}"
            )
            .unwrap();
            let mut resp = String::new();
            std::io::Read::read_to_string(&mut client, &mut resp).unwrap();
            server.join().unwrap().unwrap();
            resp
        };
        let body = r#"{"items":[{"lang":"rust","code":"fn a() {}"},{"lang":"nope","code":"x"}]}"#;
        let auth = "Authorization: Bearer secret\r\n";
        let denied = post("", body.len(), "");
        assert!(denied.starts_with("HTTP/1.1 401"), "{denied}");
        let huge = post(auth, MAX_HIGHLIGHT_BODY_LEN + 1, "");
        assert!(huge.starts_with("HTTP/1.1 413"), "{huge}");
        let ok = post(auth, body.len(), body);
        let (head, json) = ok.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let json: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(json["results"][0]["lines"].as_array().unwrap().len(), 1);
        assert_eq!(json["results"][1]["lines"].as_array().unwrap().len(), 0);

        let foreign = format!("{auth}Host: localhost\r\nOrigin: http://evil.example\r\n");
        let cross = post(&foreign, body.len(), "");
        assert!(cross.starts_with("HTTP/1.1 403"), "{cross}");
        let malformed = post(auth, 8, "not json");
        assert!(malformed.starts_with("HTTP/1.1 400"), "{malformed}");

        let taken: Vec<_> = std::iter::from_fn(|| HighlightPermit::take(&permits))
            .take(MAX_CONCURRENT_HIGHLIGHTS + 1)
            .collect();
        assert_eq!(taken.len(), MAX_CONCURRENT_HIGHLIGHTS);
        let busy = post(auth, body.len(), body);
        assert!(busy.starts_with("HTTP/1.1 503"), "{busy}");
        drop(taken);
        assert!(post(auth, body.len(), body).starts_with("HTTP/1.1 200"));
    }

    #[test]
    fn web_code_blocks_are_escaped_and_only_closed_ones_are_coloured() {
        let slice = |from: &str, to: &str| {
            let start = INDEX_HTML.find(from).expect(from);
            let end = INDEX_HTML[start..].find(to).expect(to) + start;
            &INDEX_HTML[start..end]
        };
        let script = format!(
            "{}\n{}\n{}\n{}\n{}",
            slice(
                "    function escapeHtml(str) {",
                "    function updateAllViews()"
            ),
            slice(
                "    function extractFencedCodeBlocks(",
                "    // 表格儲存格等"
            ),
            slice("    const HIGHLIGHT_CLASSES = [", "    // 純文字已經顯示"),
            slice(
                "    function highlightBlockHtml(",
                "    function scanCodeBlocks()"
            ),
            r#"
const assert = require("assert");
const blocks = [];
extractFencedCodeBlocks("```rust\na\n```\n```rust\nstill typing", blocks, "P");
assert.deepStrictEqual(blocks.map(b => !!b.closed), [true, false]);
assert.strictEqual(
  highlightBlockHtml("<script>\nx", { lines: [[4, 8]] }),
  '<span class="hl-keyword">&lt;script&gt;</span>\nx');
assert.strictEqual(highlightBlockHtml("x", { lines: [] }), null);
"#
        );
        run_node(&script, "code block");
    }

    #[test]
    fn web_highlights_only_what_scrolls_near() {
        let start = INDEX_HTML.find("    // 只有捲到附近的區塊").expect("start");
        let end = INDEX_HTML[start..]
            .find("    function requestCodeHighlight()")
            .expect("end")
            + start;
        let script = format!(
            "{}\n{}\n{}",
            r#"
const HL_BLOCK_MAX_CHARS = 100, hlCache = new Map(), hlPending = new Map();
let hlTimer = null, observer, hlBackoff = 0;
const hlFails = new Map(), HL_MAX_ATTEMPTS = 5;
const requestCodeHighlight = () => {};
globalThis.setTimeout = () => 1;
globalThis.IntersectionObserver = class {
  constructor(callback) { this.callback = callback; this.seen = []; observer = this; }
  observe(el) { this.seen.push(el); }
  unobserve(el) { this.seen = this.seen.filter(e => e !== el); }
};
const block = code => ({ dataset: { hlLang: "rust" }, textContent: code, isConnected: true });
const blocks = [block("a"), block("b")];
const document = { querySelectorAll: () => blocks.filter(b => b.isConnected) };
"#,
            &INDEX_HTML[start..end],
            r#"
const assert = require("assert");
scanCodeBlocks();
scanCodeBlocks();
assert.strictEqual(observer.seen.length, 2);
assert.strictEqual(hlPending.size, 0, "nothing is asked before it is near");
observer.callback([{ isIntersecting: true, target: blocks[1] }, { isIntersecting: false, target: blocks[0] }]);
assert.deepStrictEqual([...hlPending.values()].map(v => v.code), ["b"]);
blocks[0].isConnected = false;
scanCodeBlocks();
assert.ok(!observer.seen.includes(blocks[0]));
"#
        );
        run_node(&script, "viewport");
    }

    /// T200: `:` lists and runs built-ins only, `/` the agent's reported commands only.
    #[test]
    fn web_colon_and_slash_split_the_command_palette() {
        // Both sides are reachable without a keyboard (phones).
        assert!(INDEX_HTML.contains("onclick=\"toggleCmdPalette(':')\""));
        assert!(INDEX_HTML.contains("onclick=\"toggleCmdPalette('/')\""));
        assert!(INDEX_HTML.contains("cmdPaletteTitle = \"ertangle 命令\""));
        assert!(INDEX_HTML.contains("cmdPaletteTitle = `${activeAgentName()} 指令`"));
        assert!(INDEX_HTML.contains("/^([:\\/])([^\\s]*)$/"));
        // Built-ins are typed after `:`; none is listed under `/`.
        assert!(INDEX_HTML.contains("{ name: \":merge\""));
        assert!(!INDEX_HTML.contains("{ name: \"/merge\""));

        // Run the routing for real when Node is available.
        let script = format!(
            "{}\n{}",
            command_palette_js(),
            r#"
let state = { sessions: {
  s1: { kind: "claude", slash_commands: ["compact", "model", "/context"] },
  s2: { kind: "codex", slash_commands: [] } } };
let activeSession = "s1";
const assert = require("assert");
const R = t => routeCommand(t, activeSlashCommands());
// Each prefix lists only its side.
assert.deepStrictEqual(builtinPaletteItems("m").map(c => c.name), [":merge", ":model"]);
assert.deepStrictEqual(agentPaletteItems("co").map(c => c.name), ["/compact", "/context"]);
assert.strictEqual(agentPaletteItems("")[0].desc, "claude 指令");
// A shared name goes to the side of the prefix.
assert.deepStrictEqual(R("/model opus"), { kind: "forward", text: "/model opus" });
assert.deepStrictEqual(R(":model"), { kind: "web", verb: "model", rest: "" });
// The two "use the other prefix" hints; nothing is sent.
assert.strictEqual(R("/merge").kind, "hint");
assert.ok(R("/merge").message.includes(":merge"));
assert.strictEqual(R(":compact").kind, "hint");
assert.ok(R(":compact").message.includes("/compact"));
assert.strictEqual(R(":zzz").message, "未知的命令：zzz");
// `//name` keeps forwarding; unreported names go with a warning; `:exec` runs a shell command.
assert.deepStrictEqual(R("//merge"), { kind: "forward", text: "/merge" });
assert.deepStrictEqual(R("/nope x"), { kind: "forward", text: "/nope x", warn: true });
assert.deepStrictEqual(R(":exec ls -la"), { kind: "exec", command: "ls -la" });
// Empty `/` list: one info line.
activeSession = "s2";
assert.ok(agentPaletteItems("")[0].info);
assert.strictEqual(agentPaletteItems("")[0].desc, "codex 沒有回報任何指令");
activeSession = null;
assert.strictEqual(agentPaletteItems("")[0].desc, "沒有選取的 session");
"#
        );
        let Ok(mut child) = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("node not found; skipping the routing run");
            return;
        };
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(script.as_bytes()).expect("write script");
        }
        let out = child.wait_with_output().expect("node output");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// T119: long user/peer messages and shell output fold into a per-message `<details>`.
    #[test]
    fn long_messages_are_folded() {
        assert!(INDEX_HTML.contains("const LONG_MSG_LINES = 12;"));
        assert!(INDEX_HTML.contains("const LONG_MSG_CHARS = 800;"));
        assert!(INDEX_HTML.contains("<details class=\"turn-collapse long-collapse\">"));
        assert_eq!(
            INDEX_HTML.matches("renderUserContent(turn.text)").count(),
            2
        );
        assert!(INDEX_HTML.contains("html += renderAgentContent(joinedText);"));
    }

    /// T75: thought lines are emoji-free, animated, and show a live busy indicator.
    #[test]
    fn thinking_display_is_animated_and_emoji_free() {
        // Both the new `⋯ ` prefix and legacy `💭 ` logs are recognized.
        assert!(INDEX_HTML.contains("line.startsWith(\"⋯ \") || line.startsWith(\"💭 \")"));
        assert!(INDEX_HTML.contains("replace(/^(?:⋯|💭)\\s*/, \"\")"));
        // The collapsed summary shows an animated symbol, busy label, count and preview.
        assert!(INDEX_HTML
            .contains("<span class=\"think-ind ${thinkActive ? \"active\" : \"\"}\">⋯</span>"));
        assert!(INDEX_HTML.contains("const summaryLabel = thinkActive ? \"思考中\" : \"思考過程\""));
        assert!(INDEX_HTML.contains("class=\"think-preview\""));
        assert!(INDEX_HTML.contains("@keyframes think-pulse"));
        // A live bottom row is present while busy without an active tool.
        assert!(INDEX_HTML.contains("function thinkingLiveRow()"));
        assert!(INDEX_HTML.contains("chat-thinking-live"));
        assert!(INDEX_HTML.contains("@keyframes think-dot"));
        assert!(INDEX_HTML.contains("const showThinkingLive = isSessionBusy && noActiveTool"));
        // No emoji in the thinking render block itself (the legacy recognizer is elsewhere).
        let render_start = INDEX_HTML
            .find("function renderChatTranscriptNow()")
            .unwrap();
        let render_end = INDEX_HTML.find("function toolCallParts(").unwrap();
        assert!(!INDEX_HTML[render_start..render_end].contains("💭"));
    }

    /// Paths written as links, inline code or plain text open the file, at the right line.
    #[test]
    fn file_references_in_messages_are_clickable() {
        let start = INDEX_HTML
            .find("    function replaceRawMdMedia(")
            .expect("start");
        let end = INDEX_HTML
            .find("    function handleMdImgError(")
            .expect("end");
        let script = format!(
            r##"const assert = require("assert");
const escapeHtml = t => String(t).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
const makeMdPlaceholder = () => "\u0000MD_";
const expandAttrCode = t => t;
const activeSession = "s", token = "";
{}
const path = md => (renderMarkdownInline(md).match(/data-raw-path="([^"]*)"/) || [])[1];
assert.strictEqual(path("[web.rs:42](crates/a/web.rs#L42-L50)"), "crates/a/web.rs#L42-L50");
assert.strictEqual(path("[x](<docs/my file.md>)"), "docs/my file.md");
assert.strictEqual(path("[x](file:///tmp/a%20b.md)"), "/tmp/a b.md");
assert.strictEqual(path("see `src/web.rs:42` here"), "src/web.rs:42");
assert.strictEqual(path("see `mouse.rs`"), "mouse.rs");
assert.strictEqual(path("see src/__init__.py:7, then"), "src/__init__.py:7");
assert.strictEqual(path("(crates/a/web.rs)"), "crates/a/web.rs");
for (const no of ["`a.b()`", "`on/off`", "`foo.bar`", "and/or", "`cargo test -p a/b.rs`", "https://x.dev/a/b.md", "`https://x.dev/a.md`"])
  assert.strictEqual(path(no), undefined, no);
assert.ok(renderMarkdownInline("見【https://x.dev/a】。").includes('href="https://x.dev/a"'));
// Bare-path linking leaves autolinked URLs alone and still links the paths beside them.
for (const url of ["https://ex.com/wiki/A_(docs/x.md)", "https://ex.com/wiki/A_[docs/x.md]", "https://ex.com/a_b_c/**d**"]) {{
  const html = renderMarkdownInline(`see ${{url}} and docs/y.md`);
  assert.ok(!/href="[^"]*</.test(html), html);
  assert.strictEqual((html.match(/data-raw-path/g) || []).length, 1, html);
  assert.ok(!html.includes("\u0000"), html);
}}
assert.ok(renderMarkdownInline("(https://ex.com/A_(docs/x.md))").includes('href="https://ex.com/A_(docs/x.md)"'));
assert.ok(renderMarkdownInline("(https://x.dev/a)").includes('href="https://x.dev/a"'));
assert.ok(renderMarkdownInline("**https://x.dev/a**").includes('<strong><a href="https://x.dev/a"'));
assert.ok(!renderMarkdownInline("https://x.dev/[d](e.md)").includes("\u0000"));
assert.ok(!renderMarkdownInline('https://x.dev/"onclick="alert(1)').includes('"onclick="'));
assert.deepStrictEqual(splitFileRef("a.rs:10-20"), {{ path: "a.rs", start: 10, end: 20 }});
assert.deepStrictEqual(splitFileRef("a.rs:42:5"), {{ path: "a.rs", start: 42, end: 42 }});
assert.deepStrictEqual(splitFileRef("a.rs#L3"), {{ path: "a.rs", start: 3, end: 3 }});
"##,
            &INDEX_HTML[start..end]
        );
        let Ok(mut child) = std::process::Command::new("node")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        else {
            eprintln!("node not found; skipping the file reference run");
            return;
        };
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(script.as_bytes()).expect("write script");
        }
        let out = child.wait_with_output().expect("node output");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn shortened_and_removed_worktree_paths_are_found() {
        let repo = ertangle_test_support::temp_dir("ertangle_find_file");
        for f in ["a/src/web.rs", "b/src/lib.rs", "c/src/lib.rs"] {
            let p = repo.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        for args in [vec!["init", "-q"], vec!["add", "."]] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok);
        }
        let dirs = vec![repo.to_path_buf()];
        let find = |p: &str| find_moved_or_shortened(Path::new(p), &dirs);
        assert_eq!(find("web.rs"), Some(repo.join("a/src/web.rs")));
        assert_eq!(find("b/src/lib.rs"), Some(repo.join("b/src/lib.rs")));
        assert_eq!(find("src/lib.rs"), None, "two files match");
        assert_eq!(find("eb.rs"), None, "only whole components match");
        let gone = repo.join(".ertangle/wt/ses_x/a/src/web.rs");
        assert_eq!(
            find(gone.to_str().unwrap()),
            Some(repo.join("a/src/web.rs"))
        );
        std::fs::create_dir_all(repo.join(".ertangle/wt/ses_x")).unwrap();
        assert_eq!(find(gone.to_str().unwrap()), None, "the worktree is live");
    }

    /// T83: Web UI Markdown image preview syntax and allowed roots for agent artifact dirs.
    #[test]
    fn web_markdown_image_syntax_and_artifact_preview() {
        assert!(INDEX_HTML.contains("function replaceRawMdMedia("));
        assert!(INDEX_HTML.contains("openFileActionSheet"));
        assert!(INDEX_HTML.contains("chat-file-pill"));
        assert!(INDEX_HTML.contains("圖片載入失敗"));
        assert!(INDEX_HTML.contains("#{1,6}"));
        assert!(INDEX_HTML.contains(r#"value="$1""#));
        // Blockquotes match HTML-escaped `&gt;` and list bullets run before emphasis.
        assert!(INDEX_HTML.contains("/^&gt;(?: (.*))?$/gm"));
        assert!(INDEX_HTML.contains("function extractFencedCodeBlocks("));

        // Verify path validation for artifact dirs
        let tmp = ertangle_test_support::temp_dir("ertangle_test_brain")
            .canonicalize()
            .unwrap();
        let artifact_dir = tmp.join("artifact");
        let _ = std::fs::create_dir_all(&artifact_dir);
        let canonical_artifact = artifact_dir.canonicalize().unwrap();

        let allowed = vec![canonical_artifact.clone()];
        let inside = canonical_artifact.join("shot.png");
        assert!(is_path_allowed(&inside, &allowed));

        // System paths and traversal outside allowed roots are blocked
        assert!(!is_path_allowed(Path::new("/etc/passwd"), &allowed));
        assert!(!is_path_allowed(&tmp, &allowed));
    }

    /// T92: Web Markdown uses bounded `mdRenderCache` and function replacers to prevent `$` expansion.
    #[test]
    fn web_markdown_cache_and_safe_replacers() {
        assert!(INDEX_HTML.contains("const mdRenderCache = new Map();"));
        assert!(INDEX_HTML.contains("const MD_RENDER_CACHE_MAX = 400;"));
        assert!(INDEX_HTML.contains("safe.replace(`${P}CODE_BLOCK_${i}\\u0000`, () => blockHtml)"));
        assert!(INDEX_HTML
            .contains("safe.replace(new RegExp(`(<br>)?${escapedMarker}(<br>)?`), () => html)"));
        assert!(INDEX_HTML.contains("safe.replace(`${P}MD_MEDIA_${i}\\u0000`, () => html)"));
        // Streaming reliability & DOM perf checks:
        assert!(INDEX_HTML.contains(r#"kind === "output_append""#));
        assert!(INDEX_HTML.contains("requestResync()"));
        assert!(INDEX_HTML.contains("row._htmlKey = key;"));
    }

    /// T90: Test WebSocket Origin validation.
    #[test]
    fn test_is_allowed_ws_origin() {
        // Allows None or empty (non-browser clients like CLI / SDK)
        assert!(is_allowed_ws_origin(None, None));
        assert!(is_allowed_ws_origin(None, Some("localhost:8080")));
        assert!(is_allowed_ws_origin(None, Some("example.com")));
        assert!(is_allowed_ws_origin(Some(""), Some("localhost:8080")));
        assert!(is_allowed_ws_origin(Some("   "), Some("localhost:8080")));

        // Allows matching host
        assert!(is_allowed_ws_origin(
            Some("http://localhost:8080"),
            Some("localhost:8080")
        ));
        assert!(is_allowed_ws_origin(
            Some("https://example.com:443"),
            Some("example.com:443")
        ));
        assert!(is_allowed_ws_origin(
            Some("http://MyHost.Local:3000/ws"),
            Some("myhost.local:3000")
        ));

        // Allows loopback when host is loopback or None
        assert!(is_allowed_ws_origin(
            Some("http://localhost:8080"),
            Some("127.0.0.1:8080")
        ));
        assert!(is_allowed_ws_origin(
            Some("http://127.0.0.1:8080"),
            Some("localhost:8080")
        ));
        assert!(is_allowed_ws_origin(
            Some("http://[::1]:8080"),
            Some("localhost:8080")
        ));
        assert!(is_allowed_ws_origin(Some("http://localhost:8080"), None));
        assert!(is_allowed_ws_origin(Some("http://127.0.0.1:8080"), None));
        assert!(is_allowed_ws_origin(Some("http://[::1]:8080"), None));

        // Rejects mismatched cross-site origins
        assert!(!is_allowed_ws_origin(
            Some("https://evil.com"),
            Some("localhost:8080")
        ));
        assert!(!is_allowed_ws_origin(Some("https://evil.com"), None));
        assert!(!is_allowed_ws_origin(
            Some("http://evil.com:8080"),
            Some("localhost:8080")
        ));
        assert!(!is_allowed_ws_origin(
            Some("https://evil.com"),
            Some("example.com")
        ));
        assert!(!is_allowed_ws_origin(Some("null"), Some("localhost:8080")));
    }

    /// T90: Test path validation and artifact scope tightening for agent directories.
    #[test]
    fn test_file_access_and_artifact_scope() {
        let test_base = ertangle_test_support::temp_dir("ertangle_test_scope");

        let brain_dir = test_base.join(".gemini/antigravity-cli/brain");
        let ertangle_dir = test_base.join(".ertangle");
        let claude_dir = test_base.join(".claude");
        let codex_dir = test_base.join(".codex");
        let workspace_dir = test_base.join("workspace");

        std::fs::create_dir_all(&brain_dir).unwrap();
        std::fs::create_dir_all(&ertangle_dir).unwrap();
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::create_dir_all(&workspace_dir).unwrap();

        // Brain files: markdown and image
        let brain_md = brain_dir.join("report.md");
        let brain_png = brain_dir.join("diagram.png");
        std::fs::write(&brain_md, b"markdown").unwrap();
        std::fs::write(&brain_png, b"png").unwrap();

        // Agent dirs: config/creds and images
        let ertangle_config = ertangle_dir.join("config.toml");
        let ertangle_png = ertangle_dir.join("screen.png");
        let claude_creds = claude_dir.join("credentials.json");
        let claude_jpg = claude_dir.join("photo.jpg");
        let codex_state = codex_dir.join("state.db");
        let codex_webp = codex_dir.join("anim.webp");

        std::fs::write(&ertangle_config, b"[config]").unwrap();
        std::fs::write(&ertangle_png, b"png").unwrap();
        std::fs::write(&claude_creds, b"{\"token\":\"secret\"}").unwrap();
        std::fs::write(&claude_jpg, b"jpg").unwrap();
        std::fs::write(&codex_state, b"db").unwrap();
        std::fs::write(&codex_webp, b"webp").unwrap();

        // Workspace files
        let ws_file = workspace_dir.join("code.rs");
        std::fs::write(&ws_file, b"fn main() {}").unwrap();

        let canonical_brain = brain_dir.canonicalize().unwrap();
        let canonical_ws = workspace_dir.canonicalize().unwrap();
        let canonical_ert = ertangle_dir.canonicalize().unwrap();
        let canonical_claude = claude_dir.canonicalize().unwrap();
        let canonical_codex = codex_dir.canonicalize().unwrap();

        let allowed_roots = vec![canonical_ws, canonical_brain];
        let image_only_roots = vec![canonical_ert, canonical_claude, canonical_codex];

        // Workspace allows everything
        assert!(roots_allow(
            ws_file.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));

        // Brain allows both non-image and image files
        assert!(roots_allow(
            brain_md.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));
        assert!(roots_allow(
            brain_png.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));

        // .ertangle, .claude, .codex reject sensitive/config files
        assert!(!roots_allow(
            ertangle_config.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));
        assert!(!roots_allow(
            claude_creds.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));
        assert!(!roots_allow(
            codex_state.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));

        // .ertangle, .claude, .codex allow image files
        assert!(roots_allow(
            ertangle_png.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));
        assert!(roots_allow(
            claude_jpg.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));
        assert!(roots_allow(
            codex_webp.canonicalize().unwrap(),
            &allowed_roots,
            &image_only_roots
        ));

        // External paths rejected
        assert!(!roots_allow(
            Path::new("/etc/passwd"),
            &allowed_roots,
            &image_only_roots
        ));
    }

    /// T90: Test serve_file strips CORS headers and rejects sensitive ~/.ertangle/config.toml.
    #[test]
    fn test_serve_file_no_cors_and_blocks_sensitive_file() {
        let test_base = ertangle_test_support::temp_dir("ertangle_test_serve_file");

        let fake_home = test_base.join("home");
        let fake_ws = test_base.join("ws");
        let ertangle_dir = fake_home.join(".ertangle");
        let brain_dir = fake_home.join(".gemini/antigravity-cli/brain");

        std::fs::create_dir_all(&fake_ws).unwrap();
        std::fs::create_dir_all(&ertangle_dir).unwrap();
        std::fs::create_dir_all(&brain_dir).unwrap();

        let config_file = ertangle_dir.join("config.toml");
        std::fs::write(&config_file, b"secret_config_data").unwrap();

        let png_file = ertangle_dir.join("artifact.png");
        std::fs::write(&png_file, b"\x89PNG\r\n\x1a\nfake_image").unwrap();

        let brain_file = brain_dir.join("note.txt");
        std::fs::write(&brain_file, b"brain_note").unwrap();

        let ws_file = fake_ws.join("hello.txt");
        std::fs::write(&ws_file, b"hello_workspace").unwrap();

        let log_file = test_base.join("events.log");
        let shared = crate::Shared::restore(
            &log_file,
            crate::PolicyEngine::default(),
            fake_ws.clone(),
            None,
        )
        .unwrap();

        // 1. Missing path parameter -> 400 Bad Request, no CORS header
        let mut buf = Vec::new();
        serve_file(&shared, &mut buf, None, &[], &dirs_at(&fake_home)).unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request"));
        assert!(!resp.contains("Access-Control-Allow-Origin"));

        // 2. Accessing valid workspace file -> 200 OK, no CORS header
        buf.clear();
        serve_file(
            &shared,
            &mut buf,
            Some("path=hello.txt"),
            &[],
            &dirs_at(&fake_home),
        )
        .unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("hello_workspace"));
        assert!(!resp.contains("Access-Control-Allow-Origin"));

        // 3. Accessing ~/.ertangle/config.toml -> 403 Forbidden, no CORS header
        buf.clear();
        serve_file(
            &shared,
            &mut buf,
            Some("path=~/.ertangle/config.toml"),
            &[],
            &dirs_at(&fake_home),
        )
        .unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(!resp.contains("Access-Control-Allow-Origin"));

        // 4. Accessing ~/.ertangle/artifact.png -> 200 OK, no CORS header
        buf.clear();
        serve_file(
            &shared,
            &mut buf,
            Some("path=~/.ertangle/artifact.png"),
            &[],
            &dirs_at(&fake_home),
        )
        .unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("Content-Type: image/png"));
        assert!(!resp.contains("Access-Control-Allow-Origin"));

        // 5. Accessing brain file -> 200 OK, no CORS header
        buf.clear();
        serve_file(
            &shared,
            &mut buf,
            Some("path=~/.gemini/antigravity-cli/brain/note.txt"),
            &[],
            &dirs_at(&fake_home),
        )
        .unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("brain_note"));
        assert!(!resp.contains("Access-Control-Allow-Origin"));
    }

    /// T109: Web UI new-session sheet supports optional initial prompt and role selector.
    #[test]
    fn web_new_session_allows_empty_prompt_and_role_selection() {
        assert!(INDEX_HTML.contains("id=\"new-role-segments\""));
        assert!(INDEX_HTML.contains("function setNewRole("));
        assert!(INDEX_HTML.contains("prompt: promptText || null"));
        assert!(INDEX_HTML.contains("role: newSessionState.role || null"));
        assert!(!INDEX_HTML.contains("if (!promptText || !ws) return;"));
        assert!(INDEX_HTML.contains("if (kind === \"open_code\") return \"opencode\";"));
    }

    /// Web UI markdown tables use `width: max-content` with horizontal scroll and avoid `overflow-wrap: anywhere` squishing.
    #[test]
    fn web_markdown_table_prevents_column_squishing() {
        let table_css_start = INDEX_HTML.find(".chat-table-wrap {").unwrap();
        let table_css_end =
            INDEX_HTML[table_css_start..].find(".chat-h1").unwrap() + table_css_start;
        let table_css = &INDEX_HTML[table_css_start..table_css_end];
        assert!(table_css.contains("overflow-x: auto;"));
        assert!(table_css.contains("width: max-content;"));
        assert!(table_css.contains("min-width: 100%;"));
        assert!(table_css.contains("word-break: normal;"));
        assert!(table_css.contains("overflow-wrap: break-word;"));
        assert!(!table_css.contains("overflow-wrap: anywhere;"));
    }

    /// Web UI quota cards use grid spacing and dedicated row/bar classes for readability.
    #[test]
    fn web_quota_cards_use_spaced_grid_layout() {
        assert!(INDEX_HTML.contains("#quota-container {"));
        assert!(INDEX_HTML.contains("gap: 12px;"));
        assert!(INDEX_HTML.contains("qc.style.display = \"grid\";"));
        assert!(INDEX_HTML.contains("class=\"quota-row\""));
        assert!(INDEX_HTML.contains("class=\"quota-row-head\""));
        assert!(INDEX_HTML.contains("class=\"quota-bar-track\""));
    }

    /// Web UI new-session project selector uses scrollable card list and non-shrinking segmented buttons.
    #[test]
    fn web_new_session_project_card_list_and_non_shrinking_segments() {
        assert!(INDEX_HTML.contains("id=\"new-project-list\""));
        assert!(INDEX_HTML.contains("function toggleCustomProjectInput()"));
        assert!(INDEX_HTML.contains("flex: 1 0 auto;"));
        assert!(!INDEX_HTML.contains("id=\"new-project-segments\""));
    }

    /// serve_file_with_home allows image files under system temp_dir (e.g. Playwright screenshots in /tmp)
    /// while still blocking non-image files under temp_dir.
    #[test]
    fn test_serve_file_allows_temp_dir_images_only() {
        let test_base = ertangle_test_support::temp_dir("ertangle_test_tmp_img");
        let fake_home = test_base.join("home");
        std::fs::create_dir_all(&fake_home).unwrap();
        let shot = test_base.join("shot.png");
        let note = test_base.join("note.txt");
        std::fs::write(&shot, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&note, b"secret").unwrap();

        let fake_ws = test_base.join("ws");
        std::fs::create_dir_all(&fake_ws).unwrap();
        let log_file = test_base.join("events.log");
        let shared =
            crate::Shared::restore(&log_file, crate::PolicyEngine::default(), fake_ws, None)
                .unwrap();
        let mut buf = Vec::new();

        serve_file(
            &shared,
            &mut buf,
            Some(&format!("path={}", shot.display())),
            &[],
            &dirs_at(&fake_home),
        )
        .unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("Content-Type: image/png"));

        buf.clear();
        serve_file(
            &shared,
            &mut buf,
            Some(&format!("path={}", note.display())),
            &[],
            &dirs_at(&fake_home),
        )
        .unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"));
    }

    #[test]
    fn a_home_directory_is_not_a_workspace_for_hidden_files() {
        let base = ertangle_test_support::temp_dir("ertangle_test_home_root");
        let home = base.join("home");
        let project = home.join("project");
        for dir in [home.join(".ssh"), project.join(".github")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for file in ["note.txt", ".ssh/x", "project/a.txt", "project/.github/x"] {
            std::fs::write(home.join(file), "x").unwrap();
        }
        std::fs::write(base.join("above.txt"), "x").unwrap();
        std::os::unix::fs::symlink(home.join(".ssh/x"), home.join("link")).unwrap();

        let status = |default_cwd: &Path, session_cwd: Option<&Path>, file: &str| {
            let shared = crate::Shared::restore(
                &base.join("events.log"),
                crate::PolicyEngine::default(),
                default_cwd.to_path_buf(),
                None,
            )
            .unwrap();
            if let Some(cwd) = session_cwd {
                let mut session =
                    crate::tests::restart_session("s", ertangle_core::SessionStatus::Idle);
                session.cwd = cwd.display().to_string();
                crate::lock(&shared.inner)
                    .state
                    .sessions
                    .insert("s".into(), session);
            }
            let mut buf = Vec::new();
            let query = format!("path={}", home.join(file).display());
            let dirs = ServeDirs {
                home: Some(home.clone()),
                temp: base.join("tmp"),
            };
            serve_file(&shared, &mut buf, Some(&query), &[], &dirs).unwrap();
            let resp = String::from_utf8_lossy(&buf).into_owned();
            resp.split_whitespace().nth(1).unwrap().to_string()
        };

        // The default directory of the daemon.
        for dir in [home.as_path(), &base] {
            assert_eq!(status(dir, None, "note.txt"), "403");
            assert_eq!(status(dir, None, ".ssh/x"), "403");
        }
        assert_eq!(status(&project, None, "project/.github/x"), "200");
        // The directory of a session.
        let none = base.join("none");
        for dir in [home.as_path(), &base] {
            assert_eq!(status(&none, Some(dir), "note.txt"), "200");
            assert_eq!(status(&none, Some(dir), "project/a.txt"), "200");
            assert_eq!(status(&none, Some(dir), ".ssh/x"), "403");
            assert_eq!(status(&none, Some(dir), "link"), "403");
        }
        assert_eq!(status(&none, Some(&base), "../above.txt"), "200");
        assert_eq!(status(&none, Some(&project), "project/.github/x"), "200");
    }

    #[test]
    fn signed_in_requests_may_read_images_anywhere_visible_under_home() {
        let base = ertangle_test_support::temp_dir("ertangle_test_home_img");
        let (home, ws, tmp, outside) = (
            base.join("home"),
            base.join("ws"),
            base.join("tmp"),
            base.join("outside"),
        );
        let pictures = home.join("Pictures");
        let ssh = home.join(".ssh");
        for dir in [&pictures, &ssh, &ws, &tmp, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(pictures.join("貓咪.png"), b"png").unwrap();
        std::fs::write(pictures.join("note.txt"), b"note").unwrap();
        std::fs::write(pictures.join(".hidden.png"), b"png").unwrap();
        std::fs::write(ssh.join("x.png"), b"png").unwrap();
        std::fs::write(outside.join("o.png"), b"png").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(ssh.join("x.png"), pictures.join("in.png")).unwrap();
            symlink(outside.join("o.png"), pictures.join("out.png")).unwrap();
        }

        let restore = |token: Option<&str>| {
            crate::Shared::restore(
                &base.join("events.log"),
                crate::PolicyEngine::default(),
                ws.clone(),
                token.map(str::to_string),
            )
            .unwrap()
        };
        let get = |shared: &Shared, path: &Path, extra: &str| {
            let mut buf = Vec::new();
            let query = format!("path={}{extra}", path.display());
            let dirs = ServeDirs {
                home: Some(home.clone()),
                temp: tmp.clone(),
            };
            serve_file(shared, &mut buf, Some(&query), &[], &dirs).unwrap();
            let resp = String::from_utf8_lossy(&buf).into_owned();
            assert!(resp.contains(&format!("Content-Security-Policy: {FILE_CSP}\r\n")));
            assert!(resp.contains("X-Content-Type-Options: nosniff\r\n"));
            resp
        };
        let photo = pictures.join("貓咪.png");

        let signed_in = restore(Some("secret"));
        let ok = get(&signed_in, &photo, "&token=secret");
        assert!(ok.starts_with("HTTP/1.1 200 OK"), "{ok}");
        assert!(ok.contains("Content-Type: image/png"));
        let spans = get(&signed_in, &photo, "&token=secret&highlight=1");
        assert!(spans.starts_with("HTTP/1.1 403 Forbidden"), "{spans}");
        let mut refused = vec![
            ssh.join("x.png"),
            pictures.join(".hidden.png"),
            pictures.join("note.txt"),
            outside.join("o.png"),
        ];
        if cfg!(unix) {
            refused.extend([pictures.join("in.png"), pictures.join("out.png")]);
        }
        for path in refused {
            let resp = get(&signed_in, &path, "&token=secret");
            assert!(
                resp.starts_with("HTTP/1.1 403 Forbidden"),
                "{path:?} {resp}"
            );
        }

        let open = restore(None);
        assert!(!open.web_requires_auth());
        let resp = get(&open, &photo, "");
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "{resp}");
    }

    #[test]
    fn web_shows_the_server_reason_for_a_failed_image_escaped() {
        let start = INDEX_HTML
            .find("    async function imageErrorReason(")
            .expect("fn");
        let end = start
            + INDEX_HTML[start..]
                .find("    function isMdTableRow(")
                .expect("end");
        let escape = INDEX_HTML.find("    function escapeHtml(").expect("escape");
        let escape_end = escape + INDEX_HTML[escape..].find("\n    }\n").expect("end") + 7;
        let script = format!(
            "const assert = require('assert');\n{}{}{}",
            &INDEX_HTML[escape..escape_end],
            &INDEX_HTML[start..end],
            r#"
let reply;
global.fetch = async () => reply;
(async () => {
  reply = { ok: false, status: 403, text: async () => "拒絕<img src=x>" };
  assert.strictEqual(await imageErrorReason("/file"), "拒絕<img src=x>");
  const box = { innerHTML: "" };
  await showImageError({ src: "/file", parentElement: box });
  assert(box.innerHTML.includes("拒絕&lt;img src=x&gt;"), box.innerHTML);
  assert(!box.innerHTML.includes("<img"));
  reply = { ok: true };
  assert.strictEqual(await imageErrorReason("/file"), "");
  global.fetch = async () => { throw new Error("offline"); };
  await showImageError({ src: "/file", parentElement: box });
  assert(box.innerHTML.includes("載入圖片失敗"), box.innerHTML);
})().catch(e => { console.error(e); process.exit(1); });
"#
        );
        run_node(&script, "image error");
    }

    #[test]
    fn web_links_bare_cjk_paths_without_taking_the_prose_around_them() {
        let start = INDEX_HTML.find("    function splitFileRef(").expect("fn");
        let end = start
            + INDEX_HTML[start..]
                .find("    function inlineCodeHtml(")
                .expect("end");
        let link = INDEX_HTML
            .find("    function linkBareFileRefs(")
            .expect("link");
        let link_end = link + INDEX_HTML[link..].find("    // 連結標籤內").expect("end");
        let script = format!(
            "const assert = require('assert');\n{}{}{}",
            &INDEX_HTML[start..end],
            &INDEX_HTML[link..link_end],
            r#"
const links = text => {
  const found = [];
  linkBareFileRefs(text, html => { found.push(html.match(/data-raw-path="([^"]*)"/)[1]); return ""; });
  return found;
};
const check = (text, expected) => assert.deepStrictEqual(links(text), expected, text);
check("~/Pictures/貓咪.png", ["~/Pictures/貓咪.png"]);
check("圖在 圖片/螢幕截圖.png。", ["圖片/螢幕截圖.png"]);
check("請看 /home/u/下載/カフェ-한글.jpg，然後", ["/home/u/下載/カフェ-한글.jpg"]);
check("檔案：./資料/報告.v2.md:12的內容", ["./資料/報告.v2.md:12"]);
check("「docs/說明.md」", ["docs/說明.md"]);
check("a/甲.png、b/乙.png", ["a/甲.png", "b/乙.png"]);
check("看 docs/a.png和docs/b.png", ["docs/a.png"]);
const linked = text => linkBareFileRefs(text, html => `[${html.match(/data-raw-path="([^"]*)"/)[1]}]`);
for (const [text, expected] of [
  ["截圖存到/tmp/shot.png", "截圖存到[/tmp/shot.png]"],
  ["路徑：請見/home/u/圖片/貓咪.png", "路徑：請見[/home/u/圖片/貓咪.png]"],
  ["圖在./docs/a.png", "圖在[./docs/a.png]"],
  ["檔案在../docs/a.md", "檔案在[../docs/a.md]"],
  ["及/或docs/a.png", "及/或docs/a.png"],
  ["圖片/貓咪.png", "[圖片/貓咪.png]"],
  ["圖片/tmpfile/a.png", "[圖片/tmpfile/a.png]"],
  ["UI設計/首頁.png", "[UI設計/首頁.png]"],
  ["圖片/我的UI.png", "[圖片/我的UI.png]"],
  ["專案A/圖.png", "專案A/圖.png"],
  ["圖片/請看docs/a.png", "圖片/請看docs/a.png"],
  ["src/a.rs-見v2.0", "[src/a.rs]-見v2.0"],
]) assert.strictEqual(linked(text), expected, text);
check("看 docs/a.png是v2.0版", ["docs/a.png"]);
check("。請看docs/a.png", []);
check("請看docs/a.png", []);
check("及/或其他。", []);
check("see src/web.rs:42 and ../a/b.ts.", ["src/web.rs:42", "../a/b.ts"]);
check("path/to/file.rs中文", ["path/to/file.rs"]);
"#
        );
        run_node(&script, "bare file refs");
    }

    fn dirs_at(home: &Path) -> ServeDirs {
        ServeDirs {
            home: Some(home.to_path_buf()),
            temp: std::env::temp_dir(),
        }
    }

    fn roots_allow(target: impl AsRef<Path>, allowed: &[PathBuf], images: &[PathBuf]) -> bool {
        let access = FileAccess {
            allowed_roots: allowed.to_vec(),
            image_only_roots: images.to_vec(),
            ..FileAccess::default()
        };
        access.allows(target.as_ref())
    }

    #[test]
    fn home_images_need_a_sign_in_and_no_highlighting_or_hidden_component() {
        let access = |signed_in, highlight| FileAccess {
            home: Some(PathBuf::from("/h")),
            signed_in,
            highlight,
            ..FileAccess::default()
        };
        let image = Path::new("/h/Pictures/a.PNG");
        assert!(access(true, false).allows(image));
        assert!(!access(false, false).allows(image));
        assert!(!access(true, true).allows(image));
        for refused in ["/h/.ssh/a.png", "/h/a/.a.png", "/h/a.txt", "/other/a.png"] {
            assert!(!access(true, false).allows(Path::new(refused)), "{refused}");
        }
        assert!(!FileAccess::default().allows(image));
    }

    #[test]
    fn file_refusals_are_sandboxed_and_not_cached() {
        let mut buf = Vec::new();
        write_file_refusal(&mut buf, "503 Service Unavailable", "busy").unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(resp.contains("Cache-Control: no-store\r\n"), "{resp}");
        assert!(resp.contains(&format!("Content-Security-Policy: {FILE_CSP}\r\n")));
        buf.clear();
        write_response(&mut buf, "200 OK", "application/json", "{}").unwrap();
        assert!(!String::from_utf8_lossy(&buf).contains("Content-Security-Policy"));
    }

    #[test]
    fn web_failed_markdown_image_pill_shows_the_server_reason_as_text() {
        let start = INDEX_HTML
            .find("    function handleMdImgError(")
            .expect("fn");
        let end = start
            + INDEX_HTML[start..]
                .find("    async function showImageError(")
                .expect("end");
        let script = format!(
            "const assert = require('assert');\nconst escapeHtml = s => s.replace(/</g, '&lt;');\n{}{}",
            &INDEX_HTML[start..end],
            r#"
const span = {};
const pill = { querySelector: () => span, set innerHTML(v) { this.html = v; } };
global.document = { createElement: () => pill };
global.fetch = async () => ({ ok: false, status: 403, text: async () => "<img src=x onerror=alert(1)>" });
handleMdImgError({ src: "/file", dataset: { rawPath: "a.png", alt: "<b>" }, replaceWith() {} });
assert(pill.html.includes("&lt;b>"), pill.html);
setTimeout(() => {
  // textContent: the payload stays text
  assert.strictEqual(span.textContent, "<b> (<img src=x onerror=alert(1)>)");
  assert.strictEqual(span.innerHTML, undefined);
}, 10);
"#
        );
        run_node(&script, "markdown image error");
    }

    #[test]
    fn web_links_everything_the_ascii_pattern_linked() {
        let start = INDEX_HTML.find("    function splitFileRef(").expect("fn");
        let end = start
            + INDEX_HTML[start..]
                .find("    function inlineCodeHtml(")
                .expect("end");
        let link = INDEX_HTML
            .find("    function linkBareFileRefs(")
            .expect("link");
        let link_end = link + INDEX_HTML[link..].find("    // 連結標籤內").expect("end");
        let script = format!(
            "const assert = require('assert');\n{}{}{}",
            &INDEX_HTML[start..end],
            &INDEX_HTML[link..link_end],
            r##"
const ascii = /(^|[\s(\[「『，。、：；])((?:~\/|\.{1,2}\/|\/)*(?:[\w.@+-]+\/)+[\w.@+-]+\.\w+(?:#L\d+(?:-L?\d+)?|:\d+(?:[-:]\d+)?)?)(?![\w\/])/g;
const inputs = [
  "see src/web.rs:42 and ../a/b.ts.", "./x/y.md#L3-L9 (docs/a.png) [a/b.json]",
  "/tmp/shot.png ~/a/b.svg /home/u/c.log", "src/a.rs-見v2.0", "src/a.rs-見c/d.rs",
  "a/b.rs-見/c.rs", "docs/a.png和docs/b.png", "docs/a.png是v2.0版", "path/to/file.rs中文",
  "圖：docs/a.png、src/b.rs，「c/d.md」", "src/a.rs中/文", "v1.2/x on/off a.b/c",
];
for (const text of inputs) {
  const linked = [];
  linkBareFileRefs(text, html => { linked.push(html.match(/data-raw-path="([^"]*)"/)[1]); return ""; });
  for (const [, , ref] of text.matchAll(ascii)) {
    if (isFileRef(ref) && FILE_REF_EXT.test(splitFileRef(ref).path)) assert(linked.includes(ref), text + " -> " + linked);
  }
}
"##
        );
        run_node(&script, "bare file refs against ASCII");
    }

    #[test]
    fn web_clipboard_copy_has_insecure_context_fallback() {
        assert!(INDEX_HTML.contains("function copyToClipboard(text)"));
        assert!(INDEX_HTML.contains("document.execCommand(\"copy\")"));
        assert!(!INDEX_HTML.contains("navigator.clipboard.writeText(codeEl"));
        assert!(!INDEX_HTML.contains("navigator.clipboard.writeText(currentLoadedFileText"));
        assert!(!INDEX_HTML.contains("navigator.clipboard.writeText(currentFileActionPath"));
    }

    #[test]
    fn web_state_updates_guard_against_prototype_pollution() {
        assert!(INDEX_HTML.contains("function isSafeKey(k)"));
        assert!(INDEX_HTML.contains("Object.prototype.hasOwnProperty.call(map, key)"));
        assert!(INDEX_HTML.contains("function getOwn(map, key)"));
        assert!(INDEX_HTML.contains("function setOwn(map, key, value)"));
        assert!(!INDEX_HTML.contains("state.sessions[event."));
        assert!(!INDEX_HTML.contains("state.sessions[sessionId].status"));
    }

    /// The value of `property` in the first `selector { … }` rule of the page.
    fn css_value(selector: &str, property: &str) -> Option<&'static str> {
        // Anchored to the line start so `.a .b {` does not match `.b`.
        let start = format!("{selector} {{");
        let at = INDEX_HTML
            .match_indices(&start)
            .map(|(at, _)| at)
            .find(|&at| {
                INDEX_HTML
                    .get(..at)
                    .is_some_and(|head| head.trim_end_matches(' ').ends_with('\n'))
            })?;
        let (body, _) = INDEX_HTML.get(at + start.len()..)?.split_once('}')?;
        body.split(';')
            .filter_map(|decl| decl.split_once(':'))
            .find(|(name, _)| name.trim() == property)
            .map(|(_, value)| value.trim())
    }

    fn css_px(selector: &str, property: &str) -> u32 {
        css_value(selector, property)
            .and_then(|v| v.strip_suffix("px"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    mod hex {
        pub fn encode(bytes: [u8; 20]) -> String {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        }
    }
}
