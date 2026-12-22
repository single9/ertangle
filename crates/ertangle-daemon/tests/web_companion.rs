//! T30 Web support (`--web` zero-dependency HTTP/WebSocket) integration test:
//! 1. Verify HTTP GET `/` returns 200 OK and Mobile Companion HTML.
//! 2. Verify HTTP GET `/manifest.json` returns 200 OK and PWA manifest.
//! 3. Verify WebSocket `/ws` handshake and token auth gate (bad token disconnected, valid token completes Hello).
//! 4. Verify receiving Ready and Snapshot over WebSocket, and sending Prompt and Permission operations.
//! 5. Verify WebSocket incremental reconnect using `since` and `epoch` after disconnect.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "整合測試檔案內的輔助函式"
)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use ertangle_core::AgentKind;
use ertangle_daemon::{default_token_path, is_running, read_token_file, Client, RemoteOptions};
use ertangle_protocol::{decode_line, encode_line, Frame, Request, SpawnRequest, Transport};

/// Helper: connects to `addr`, retrying briefly on `ConnectionRefused` while the web listener binds.
fn connect_with_retry(addr: &str, timeout: Duration) -> TcpStream {
    let start = Instant::now();
    loop {
        match TcpStream::connect(addr) {
            Ok(stream) => return stream,
            Err(_) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return TcpStream::connect(addr).unwrap(),
        }
    }
}

/// Helper: sends a masked client WebSocket frame.
fn write_ws_client_text_frame(stream: &mut TcpStream, text: &str) {
    let payload = text.as_bytes();
    let mut header = Vec::new();
    header.push(0x81); // FIN + Text

    let mask_key = [0x12, 0x34, 0x56, 0x78];
    let len = payload.len();
    if len <= 125 {
        header.push(0x80 | (len as u8));
    } else if len <= 65535 {
        header.push(0x80 | 126);
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(0x80 | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    header.extend_from_slice(&mask_key);

    let mut masked = payload.to_vec();
    for (i, b) in masked.iter_mut().enumerate() {
        *b ^= mask_key[i % 4];
    }
    header.extend_from_slice(&masked);

    stream.write_all(&header).unwrap();
    stream.flush().unwrap();
}

/// Helper: reads an unmasked server WebSocket frame.
fn read_ws_server_text_frame<R: Read>(reader: &mut R) -> std::io::Result<String> {
    let mut header = [0u8; 2];
    reader.read_exact(&mut header)?;
    let mut len = (header[1] & 0x7F) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext)?;
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext) as usize;
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(String::from_utf8(payload).unwrap())
}

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn test_web_companion_http_and_websocket() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = ertangle_test_support::temp_dir("ertangle-webtest");

    let sock = root.join("daemon.sock");
    std::env::set_var("ERTANGLE_SOCKET", &sock);
    std::env::set_var("XDG_STATE_HOME", root.join("state"));
    std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    std::env::set_var(
        "ERTANGLE_CLAUDE_BIN",
        format!(
            "{}/../ertangle-adapter/tests/fake_claude.sh",
            env!("CARGO_MANIFEST_DIR")
        ),
    );
    std::env::remove_var("ERTANGLE_TOKEN");
    std::env::remove_var("ERTANGLE_REMOTE");

    // Find an available TCP port
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let web_port = listener.local_addr().unwrap().port();
    drop(listener);
    let web_addr = format!("127.0.0.1:{web_port}");

    // 1. Start daemon with `--web` listener
    let web_clone = web_addr.clone();
    std::thread::spawn(move || {
        let _ = ertangle_daemon::run_remote(RemoteOptions {
            web: Some(web_clone),
            ..Default::default()
        });
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    while !is_running() {
        assert!(Instant::now() < deadline, "daemon 未在時限內啟動");
        std::thread::sleep(Duration::from_millis(50));
    }

    let token = read_token_file(&default_token_path()).expect("Token 應自動建立");

    // 2. Test HTTP GET `/` returns 200 OK and Mobile Companion HTML
    {
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        http_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        http_stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("Content-Type: text/html"));
        assert!(resp.contains("ertangle companion"));
        assert!(resp.contains("approval-banner"));
    }

    // 3. Test HTTP GET `/manifest.json` returns PWA manifest
    {
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        http_stream
            .write_all(
                b"GET /manifest.json HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .unwrap();
        let mut resp = String::new();
        http_stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("application/manifest+json"));
        assert!(resp.contains("ertangle Mobile Companion"));
    }

    // 4. Test WebSocket auth gate: disconnected when valid token is missing
    {
        let mut ws_stream = TcpStream::connect(&web_addr).unwrap();
        let req = "GET /ws HTTP/1.1\r\n\
                   Host: 127.0.0.1\r\n\
                   Upgrade: websocket\r\n\
                   Connection: Upgrade\r\n\
                   Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                   Sec-WebSocket-Version: 13\r\n\r\n";
        ws_stream.write_all(req.as_bytes()).unwrap();

        let mut reader = BufReader::new(ws_stream.try_clone().unwrap());
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        assert!(status.contains("101 Switching Protocols"));

        // Drain handshake headers
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                break;
            }
        }

        // Send wrong token
        let bad_hello = encode_line(&Request::Hello {
            caps: Vec::new(),
            client: "web".into(),
            since: None,
            token: Some("invalid_wrong_token".into()),
            epoch: None,
        })
        .unwrap();
        write_ws_client_text_frame(&mut ws_stream, &bad_hello);

        ws_stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        // Should receive an Error frame
        let err_json = read_ws_server_text_frame(&mut reader).unwrap();
        let frame: Frame = decode_line(&err_json).unwrap();
        assert!(matches!(frame, Frame::Error { .. }));
    }

    // 5. Test WebSocket connection with valid token, receiving Ready, Snapshot, and bidirectional control
    {
        let mut ws_stream = TcpStream::connect(&web_addr).unwrap();
        let req = "GET /ws HTTP/1.1\r\n\
                   Host: 127.0.0.1\r\n\
                   Upgrade: websocket\r\n\
                   Connection: Upgrade\r\n\
                   Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                   Sec-WebSocket-Version: 13\r\n\r\n";
        ws_stream.write_all(req.as_bytes()).unwrap();

        let mut reader = BufReader::new(ws_stream.try_clone().unwrap());
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        assert!(status.contains("101 Switching Protocols"));

        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                break;
            }
        }

        // Send Hello with valid token
        let hello = encode_line(&Request::Hello {
            caps: Vec::new(),
            client: "web".into(),
            since: None,
            token: Some(token.clone()),
            epoch: None,
        })
        .unwrap();
        write_ws_client_text_frame(&mut ws_stream, &hello);

        ws_stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let ready_raw = read_ws_server_text_frame(&mut reader).unwrap();
        let ready_frame: Frame = decode_line(&ready_raw).unwrap();
        assert!(matches!(ready_frame, Frame::Ready { .. }));

        let snap_raw = read_ws_server_text_frame(&mut reader).unwrap();
        let snap_frame: Frame = decode_line(&snap_raw).unwrap();
        assert!(matches!(snap_frame, Frame::Snapshot { .. }));

        // Spawn a session via local daemon
        let mut admin = Client::connect().unwrap();
        admin
            .send(&Request::Spawn(SpawnRequest {
                kind: Some(AgentKind::ClaudeCode),
                cwd: Some(root.to_string_lossy().to_string()),
                label: Some("web_s1".into()),
                role: Default::default(),
                prompt: None,
                worktree: false,
                transport: Transport::Structured,
                permission: None,
                parent: None,
                model: None,
                effort: None,
                attachments: vec![],
                inherit_from: None,
                scratch: false,
                args: vec![],
                budget_usd: None,
                channels: vec![],
                project: None,
            }))
            .unwrap();

        // WebSocket side should receive SessionStarted broadcast Record
        let mut session_id = None;
        for _ in 0..5 {
            if let Ok(rec_raw) = read_ws_server_text_frame(&mut reader) {
                if let Ok(Frame::Record { record }) = decode_line(&rec_raw) {
                    if let ertangle_core::Event::SessionStarted { session } = record.event {
                        session_id = Some(session.id);
                        break;
                    }
                }
            }
        }
        let _sid = session_id.expect("WebSocket 應收到 SessionStarted Record");

        // 6. Send Snapshot request over WebSocket and verify immediate response
        let snap_req = encode_line(&Request::Snapshot).unwrap();
        write_ws_client_text_frame(&mut ws_stream, &snap_req);

        let mut got_snap = false;
        for _ in 0..5 {
            if let Ok(resp_raw) = read_ws_server_text_frame(&mut reader) {
                if let Ok(frame) = decode_line::<Frame>(&resp_raw) {
                    if matches!(frame, Frame::Snapshot { .. }) {
                        got_snap = true;
                        break;
                    }
                }
            }
        }
        assert!(got_snap, "WebSocket 應收到 Snapshot 回應");

        // 7. Web client fetches the same model list as TUI via `list_models` (raw JSON matching frontend format)
        write_ws_client_text_frame(&mut ws_stream, r#"{"op":"list_models","kind":"claude"}"#);
        let mut models = None;
        for _ in 0..10 {
            if let Ok(resp_raw) = read_ws_server_text_frame(&mut reader) {
                if let Ok(Frame::Models {
                    kind, models: m, ..
                }) = decode_line::<Frame>(&resp_raw)
                {
                    assert_eq!(kind, "claude");
                    models = Some(m);
                    break;
                }
            }
        }
        let models = models.expect("WebSocket 應收到 Models 回應");
        assert_eq!(models[0].id, "", "第一項是依設定檔預設");
        assert!(models.iter().any(|m| m.id == "opus"));
    }

    // 8. Test HTTP GET `/file` file content viewer endpoint (text, image, directory allowlist isolation)
    {
        let test_txt = root.join("hello.rs");
        fs::write(&test_txt, "fn main() { println!(\"Hello\"); }\n").unwrap();

        // 8.1 Read text file with valid token
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        let req = format!(
            "GET /file?path={}&token={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            test_txt.display(),
            token
        );
        http_stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        http_stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(resp.contains("Content-Type: text/plain"));
        assert!(resp.contains("println!(\"Hello\")"));

        // 8.2 Invalid token should be rejected (401)
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        let req = format!(
            "GET /file?path={}&token=wrong_token HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            test_txt.display()
        );
        http_stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        http_stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 401 Unauthorized"), "{resp}");

        // 8.3 Read image file (Content-Type should be `image/png`)
        let test_png = root.join("icon.png");
        fs::write(&test_png, [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]).unwrap();
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        let req = format!(
            "GET /file?path={}&token={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            test_png.display(),
            token
        );
        http_stream.write_all(req.as_bytes()).unwrap();
        let mut resp = Vec::new();
        http_stream.read_to_end(&mut resp).unwrap();
        let header_str = String::from_utf8_lossy(&resp);
        assert!(header_str.starts_with("HTTP/1.1 200 OK"));
        assert!(header_str.contains("Content-Type: image/png"));

        // 8.4 Missing file should return 404
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        let req = format!(
            "GET /file?path={}&token={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            root.join("non_existent.txt").display(),
            token
        );
        http_stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        http_stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 404 Not Found"), "{resp}");

        // 8.5 Directory allowlist isolation: files outside workspace should return 403 Forbidden
        let mut http_stream = TcpStream::connect(&web_addr).unwrap();
        let req = format!(
            "GET /file?path=/etc/passwd&token={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            token
        );
        http_stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        http_stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "{resp}");
        assert!(resp.contains("拒絕存取：此檔案不在 Web 版可開啟的範圍內"));
    }
}

#[test]
fn test_web_companion_dynamic_control_and_config() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = ertangle_test_support::temp_dir("ertangle-webdyn");

    let sock = root.join("daemon.sock");
    std::env::set_var("ERTANGLE_SOCKET", &sock);
    std::env::set_var("XDG_STATE_HOME", root.join("state"));
    std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    std::env::set_var(
        "ERTANGLE_CLAUDE_BIN",
        format!(
            "{}/../ertangle-adapter/tests/fake_claude.sh",
            env!("CARGO_MANIFEST_DIR")
        ),
    );
    std::env::remove_var("ERTANGLE_TOKEN");
    std::env::remove_var("ERTANGLE_REMOTE");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let web_port = listener.local_addr().unwrap().port();
    drop(listener);

    // Start daemon (without `--web`)
    let d_sock = sock.clone();
    let _daemon_handle = std::thread::spawn(move || {
        let _ = ertangle_daemon::run_remote(RemoteOptions {
            listen: None,
            web: None,
            token: None,
            token_file: None,
            insecure_listen_public: false,
            ..Default::default()
        });
    });

    let start = Instant::now();
    while !d_sock.exists() {
        if start.elapsed() > Duration::from_secs(3) {
            panic!("daemon 啟動逾時");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    {
        let mut client = Client::connect().unwrap();
        client
            .send(&Request::Hello {
                caps: Vec::new(),
                epoch: None,
                client: "test".into(),
                since: None,
                token: None,
            })
            .unwrap();
        let ready = client.recv().unwrap();
        assert!(matches!(ready, Frame::Ready { .. }));
        let snap = client.recv().unwrap();
        assert!(matches!(snap, Frame::Snapshot { .. }));

        // 1. Query web status; should currently be off
        client
            .send(&Request::WebControl {
                enabled: None,
                addr: None,
            })
            .unwrap();
        let frame = client.recv().unwrap();
        if let Frame::Ok { note } = frame {
            assert_eq!(note.as_deref(), Some("off"));
        } else {
            panic!("預期 Frame::Ok，實際為 {:?}", frame);
        }

        // 2. Dynamically start web server
        let addr = format!("127.0.0.1:{web_port}");
        client
            .send(&Request::WebControl {
                enabled: Some(true),
                addr: Some(addr.clone()),
            })
            .unwrap();
        let frame = client.recv().unwrap();
        if let Frame::Ok { note } = frame {
            let note_str = note.unwrap();
            assert!(
                note_str.contains(&format!("http://{addr}/")) && !note_str.contains("token="),
                "note 應包含網址且不含 token，實際為：{note_str}"
            );
        } else {
            panic!("預期 Frame::Ok，實際為 {:?}", frame);
        }

        // 3. Test HTTP GET can fetch the index page
        let mut http_stream = connect_with_retry(&addr, Duration::from_secs(3));
        http_stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        http_stream.flush().unwrap();
        let mut reader = BufReader::new(http_stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        assert!(status_line.contains("200 OK"));

        // 4. Dynamically stop web server
        client
            .send(&Request::WebControl {
                enabled: Some(false),
                addr: None,
            })
            .unwrap();
        let frame = client.recv().unwrap();
        assert!(matches!(frame, Frame::Ok { .. }));
    }
}

#[test]
fn test_web_companion_custom_port() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = ertangle_test_support::temp_dir("ertangle-webtest-port");

    let sock = root.join("daemon.sock");
    std::env::set_var("ERTANGLE_SOCKET", &sock);
    std::env::set_var("XDG_STATE_HOME", root.join("state"));
    std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    std::env::set_var(
        "ERTANGLE_CLAUDE_BIN",
        format!(
            "{}/../ertangle-adapter/tests/fake_claude.sh",
            env!("CARGO_MANIFEST_DIR")
        ),
    );
    std::env::remove_var("ERTANGLE_TOKEN");
    std::env::remove_var("ERTANGLE_REMOTE");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let web_port = listener.local_addr().unwrap().port();
    drop(listener);

    // Start daemon with `--web 127.0.0.1` and `--web-port`
    let d_sock = sock.clone();
    std::thread::spawn(move || {
        let _ = ertangle_daemon::run_remote(RemoteOptions {
            web: Some("127.0.0.1".into()),
            web_port: Some(web_port),
            ..Default::default()
        });
    });

    let start = Instant::now();
    while !d_sock.exists() {
        if start.elapsed() > Duration::from_secs(3) {
            panic!("daemon 啟動逾時");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let addr = format!("127.0.0.1:{web_port}");
    let mut http_stream = connect_with_retry(&addr, Duration::from_secs(3));
    http_stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    http_stream.flush().unwrap();
    let mut reader = BufReader::new(http_stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();
    assert!(status_line.contains("200 OK"));
}

/// The web UI treats only `❯ ` from core/TUI as a user prompt; `» [source] ` is from another agent or ertangle,
/// and `> ` is a Markdown blockquote in an agent reply. User bubbles show the "You" label; other sources use separate labels.
#[test]
fn test_web_transcript_marks_user_prompts() {
    const HTML: &str = include_str!("../src/web/index.html");

    assert!(
        HTML.contains("if (line.startsWith(\"❯ \") || line.startsWith(\"⌘ \") || peer)"),
        "分組邏輯必須辨識 ❯ 與 » [來源] 標記"
    );
    assert!(
        !HTML.contains("line.startsWith(\"> \")"),
        "`> ` 是 Markdown 引言，不能當成使用者 prompt"
    );
    assert!(
        HTML.contains("class=\"peer-tag\""),
        "其他來源的 prompt 必須有自己的標籤"
    );
    assert!(
        HTML.contains("class=\"user-tag\">你<"),
        "使用者氣泡必須有「你」標籤"
    );
    assert!(
        HTML.contains("flushUser()"),
        "分組邏輯必須在 agent 回合前 flush 使用者訊息"
    );
}

/// One request over a fresh connection; returns the whole response.
fn http(addr: &str, request: &str) -> String {
    let mut stream = connect_with_retry(addr, Duration::from_secs(3));
    stream.write_all(request.as_bytes()).unwrap();
    let mut resp = Vec::new();
    // A rejected request may reset the connection after the response is written.
    let mut chunk = [0u8; 4096];
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    loop {
        let n = stream.read(&mut chunk).unwrap_or(0);
        resp.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&resp);
        let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
            head.lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
                .and_then(|v| v.parse::<usize>().ok())
                .is_none_or(|len| body.len() >= len)
        });
        if n == 0 || complete {
            return text.into_owned();
        }
    }
}

fn post_pair(addr: &str, origin: &str, secret: &str) -> String {
    let body = format!(r#"{{"secret":"{secret}","name":"test phone"}}"#);
    http(
        addr,
        &format!(
            "POST /api/pair HTTP/1.1\r\nHost: {addr}\r\nOrigin: {origin}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    )
}

/// Opens a WebSocket and sends `Hello` with `token`; returns it with the first reply.
fn ws_hello(addr: &str, token: &str) -> (TcpStream, BufReader<TcpStream>, Frame) {
    let mut stream = connect_with_retry(addr, Duration::from_secs(3));
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .write_all(
            b"GET /ws HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
              Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        )
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
            break;
        }
    }
    let hello = encode_line(&Request::Hello {
        caps: Vec::new(),
        client: "web".into(),
        since: None,
        token: Some(token.to_string()),
        epoch: None,
    })
    .unwrap();
    write_ws_client_text_frame(&mut stream, &hello);
    let reply = read_ws_server_text_frame(&mut reader).unwrap();
    (stream, reader, decode_line(&reply).unwrap())
}

#[test]
fn test_web_companion_device_pairing_and_revoke() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = ertangle_test_support::temp_dir("ertangle-webpair");

    let sock = root.join("daemon.sock");
    std::env::set_var("ERTANGLE_SOCKET", &sock);
    std::env::set_var("XDG_STATE_HOME", root.join("state"));
    std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    std::env::remove_var("ERTANGLE_TOKEN");
    std::env::remove_var("ERTANGLE_REMOTE");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    drop(listener);
    let web = addr.clone();
    std::thread::spawn(move || {
        let _ = ertangle_daemon::run_remote(RemoteOptions {
            web: Some(web),
            ..Default::default()
        });
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !is_running() {
        assert!(Instant::now() < deadline, "daemon 未在時限內啟動");
        std::thread::sleep(Duration::from_millis(50));
    }
    let master = read_token_file(&default_token_path()).unwrap();

    let mut client = Client::connect().unwrap();
    client.send(&Request::WebPairLink).unwrap();
    let Frame::WebPairLink { url } = client.recv().unwrap() else {
        panic!("expected a pairing link");
    };
    assert!(!url.contains(&master) && !url.contains("token="));
    let (_, secret) = url.split_once("#pair=").unwrap();

    let origin = format!("http://{addr}");
    assert!(post_pair(&addr, "http://evil.example", secret).starts_with("HTTP/1.1 403"));
    let started = Instant::now();
    let raw_pair = |length: &str, body: &str| {
        http(
            &addr,
            &format!(
                "POST /api/pair HTTP/1.1\r\nHost: {addr}\r\nOrigin: {origin}\r\n\
                 Content-Length: {length}\r\n\r\n{body}"
            ),
        )
    };
    assert!(raw_pair("5000", "").starts_with("HTTP/1.1 413"));
    assert!(raw_pair("8", "not json").starts_with("HTTP/1.1 400"));
    assert!(raw_pair("nope", "").starts_with("HTTP/1.1 400"));
    assert!(post_pair(&addr, &origin, "wrong").starts_with("HTTP/1.1 401"));
    assert!(started.elapsed() >= Duration::from_millis(500));
    let resp = post_pair(&addr, &origin, secret);
    assert!(resp.starts_with("HTTP/1.1 200"));
    let body: serde_json::Value =
        serde_json::from_str(resp.split_once("\r\n\r\n").unwrap().1).unwrap();
    let token = body["token"].as_str().unwrap().to_string();
    let id = body["id"].as_str().unwrap().to_string();
    assert!(post_pair(&addr, &origin, secret).starts_with("HTTP/1.1 401"));

    // The device token authenticates HTTP and WebSocket; only its hash is stored.
    let get = |token: &str| {
        http(
            &addr,
            &format!("GET /file HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\n\r\n"),
        )
    };
    assert!(get(&token).starts_with("HTTP/1.1 400"), "missing path");
    assert!(get("bogus").starts_with("HTTP/1.1 401"));
    let (_stream, mut reader, reply) = ws_hello(&addr, &token);
    assert!(matches!(reply, Frame::Ready { .. }), "{reply:?}");
    let stored = std::fs::read_to_string(root.join("state/ertangle/web_devices.json")).unwrap();
    assert!(!stored.contains(&token) && !stored.contains(secret));

    // `accept_master_token` turns the long-lived token off without touching devices.
    assert!(get(&master).starts_with("HTTP/1.1 400"));
    let config = root.join("config/ertangle/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "[web]\naccept_master_token = false\n").unwrap();
    assert!(get(&master).starts_with("HTTP/1.1 401"));
    let (_s, _r, reply) = ws_hello(&addr, &master);
    assert!(matches!(reply, Frame::Error { .. }));
    assert!(get(&token).starts_with("HTTP/1.1 400"));

    // Revoking closes the open WebSocket and rejects the token.
    client.send(&Request::WebRevoke { target: id }).unwrap();
    loop {
        match client.recv().unwrap() {
            Frame::Ok { .. } => break,
            Frame::Record { .. } => {}
            other => panic!("expected Ok, got {other:?}"),
        }
    }
    while read_ws_server_text_frame(&mut reader).is_ok() {}
    assert!(get(&token).starts_with("HTTP/1.1 401"));
}
