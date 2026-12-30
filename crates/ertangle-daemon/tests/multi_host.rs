//! T29 multi-host TUI and cross-host session control integration test:
//! 1. Start two independent daemons: one local Unix socket, one TCP loopback simulating a remote host.
//! 2. Verify the client can connect via `connect_tcp` and aggregate the session list.
//! 3. Verify operations targeting a remote session are routed to the remote daemon.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "integration-test helpers fail the test by panicking"
)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ertangle_core::{AgentKind, State, Target};
use ertangle_daemon::{default_token_path, is_running, read_token_file, Client, RemoteOptions};
use ertangle_protocol::{
    decode_line, encode_line, Frame, Request, SpawnRequest, Transport, XHostPeersOp,
};

#[test]
fn test_multi_host_aggregation_and_routing() {
    let root = ertangle_test_support::temp_dir("ertangle-multihost");

    let sock = root.join("local.sock");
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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let listen_addr = format!("127.0.0.1:{port}");

    // 1. Start remote daemon (TCP loopback)
    let addr_clone = listen_addr.clone();
    std::thread::spawn(move || {
        let _ = ertangle_daemon::run_remote(RemoteOptions {
            listen: Some(addr_clone),
            ..Default::default()
        });
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    while !is_running() {
        assert!(Instant::now() < deadline, "遠端 daemon 未在時限內啟動");
        std::thread::sleep(Duration::from_millis(50));
    }

    let token_file = default_token_path();
    let token = read_token_file(&token_file).unwrap();

    // 2. Connect to remote daemon and verify handshake
    let mut remote_client = Client::connect_tcp(&listen_addr, Some(token.clone())).unwrap();
    remote_client
        .send(&Request::Hello {
            caps: Vec::new(),
            client: "tui".into(),
            since: None,
            token: Some(token),
            epoch: None,
        })
        .unwrap();

    let remote_ready = remote_client.recv().unwrap();
    assert!(matches!(remote_ready, Frame::Ready { .. }));
    let remote_snap = remote_client.recv().unwrap();
    assert!(matches!(remote_snap, Frame::Snapshot { .. }));

    // 3. Spawn a session on the remote daemon
    remote_client
        .send(&Request::Spawn(SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(root.to_string_lossy().to_string()),
            label: Some("remote_s1".into()),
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

    // Receive record to get session id
    let mut remote_session_id = None;
    for _ in 0..5 {
        match remote_client.recv().unwrap() {
            Frame::Record { record } => {
                if let ertangle_core::Event::SessionStarted { session } = record.event {
                    remote_session_id = Some(session.id);
                }
            }
            Frame::Ok { .. } => {}
            _ => {}
        }
        if remote_session_id.is_some() {
            break;
        }
    }
    let remote_session_id = remote_session_id.expect("應收到 SessionStarted");

    // 4. Verify a Prompt request routed over TCP reaches the remote daemon
    remote_client
        .send(&Request::Prompt {
            session: remote_session_id.clone(),
            text: "ping from multi host client".into(),
            attachments: Vec::new(),
            queue: false,
        })
        .unwrap();

    let prompt_resp = loop {
        match remote_client.recv().unwrap() {
            f @ Frame::Ok { .. } => break f,
            Frame::Error { message } => panic!("Prompt 被拒絕：{message}"),
            _ => {}
        }
    };
    assert!(
        matches!(prompt_resp, Frame::Ok { .. }),
        "遠端 daemon 應接受 Prompt"
    );
}

/// Env var that turns [`child_daemon`] into a daemon listening on its value (empty: local only).
const CHILD_LISTEN: &str = "ERTANGLE_TEST_CHILD_LISTEN";

/// Not a test by itself: the body of the daemon processes [`Daemon::start`] launches.
#[test]
fn child_daemon() {
    let Ok(listen) = std::env::var(CHILD_LISTEN) else {
        return;
    };
    ertangle_daemon::run_remote(RemoteOptions {
        listen: Some(listen).filter(|l| !l.is_empty()),
        ..Default::default()
    })
    .unwrap();
}

/// A daemon in its own process, with its own state, config and socket.
struct Daemon {
    child: std::process::Child,
    sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // The test is over either way.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(root: &Path, name: &str, listen: &str, config: &str) -> Self {
        let dir = root.join(name);
        let config_dir = dir.join("config").join("ertangle");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("config.toml"), config).unwrap();
        let sock = dir.join("d.sock");
        let fake = format!(
            "{}/../ertangle-adapter/tests/fake_claude.sh",
            env!("CARGO_MANIFEST_DIR")
        );
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["child_daemon", "--exact", "--nocapture"])
            .env(CHILD_LISTEN, listen)
            .env("ERTANGLE_SOCKET", &sock)
            .env("HOME", &dir)
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("ERTANGLE_CLAUDE_BIN", fake)
            .env_remove("ERTANGLE_TOKEN")
            .env_remove("ERTANGLE_REMOTE")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Self { child, sock };
        wait_for("daemon socket", || UnixStream::connect(&daemon.sock).ok());
        daemon
    }

    /// Sends one request on a fresh local connection and returns its first reply.
    fn call(&self, req: &Request) -> Frame {
        let mut stream = UnixStream::connect(&self.sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        stream
            .write_all(encode_line(req).unwrap().as_bytes())
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        decode_line(line.trim()).unwrap()
    }

    fn state(&self) -> State {
        match self.call(&Request::Snapshot) {
            Frame::Snapshot { state } => *state,
            other => panic!("expected a snapshot, got {other:?}"),
        }
    }

    fn session_named(&self, label: &str) -> Option<String> {
        self.state()
            .sessions
            .values()
            .find(|s| s.label == label)
            .map(|s| s.id.clone())
    }

    fn received(&self, body: &str) -> bool {
        self.state().messages.iter().any(|m| m.body == body)
    }

    fn send(&self, from: &str, to: &str, body: &str) -> Frame {
        self.call(&Request::BusSend {
            from: Some(from.into()),
            to: Target::Direct(to.into()),
            kind: Default::default(),
            body: body.into(),
            reply_to: None,
            project: None,
        })
    }

    fn peer_revoked(&self, host: &str, revoked: bool) {
        let host = host.to_string();
        let peers_op = if revoked {
            XHostPeersOp::Disable { host }
        } else {
            XHostPeersOp::Enable { host }
        };
        let reply = self.call(&Request::XHostPeers { peers_op });
        assert!(!matches!(reply, Frame::Error { .. }), "{reply:?}");
    }
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn spawn_request(root: &Path, label: &str) -> SpawnRequest {
    SpawnRequest {
        kind: Some(AgentKind::ClaudeCode),
        cwd: Some(root.to_string_lossy().to_string()),
        label: Some(label.into()),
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
    }
}

/// Pairs `a` with the daemon listening at `addr`, naming it `b`.
fn pair(a: &Daemon, b: &Daemon, addr: &str) {
    let begin = a.call(&Request::XHostPair {
        host: "b".into(),
        pair_id: None,
        code: None,
        addr: Some(addr.into()),
    });
    let Frame::XHostPair {
        pair_id: Some(pair_id),
        ..
    } = begin
    else {
        panic!("expected a pairing id, got {begin:?}");
    };
    let code = wait_for("pairing code", || {
        b.state().pending_questions.values().find_map(|q| {
            q.question
                .split(|c: char| !c.is_ascii_digit())
                .find(|run| run.len() == 6)
                .map(str::to_string)
        })
    });
    let done = a.call(&Request::XHostPair {
        host: "b".into(),
        pair_id: Some(pair_id),
        code: Some(code),
        addr: None,
    });
    assert!(
        matches!(done, Frame::XHostPair { ok: true, .. }),
        "{done:?}"
    );
}

#[test]
fn host_without_listener_is_reached_over_its_own_connection() {
    let root = ertangle_test_support::temp_dir("ertangle-reverse");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let a = Daemon::start(&root, "a", "", "[cross_host]\nhost_name = \"alpha\"\n");
    let b = Daemon::start(&root, "b", &addr, "[cross_host]\nhost_name = \"beta\"\n");
    wait_for("listener", || std::net::TcpStream::connect(&addr).ok());
    pair(&a, &b, &addr);

    let saved = std::fs::read_to_string(root.join("b/config/ertangle/config.toml")).unwrap();
    assert!(!saved.contains("addr ="), "{saved}");
    assert!(saved.contains("[hosts.alpha]"), "{saved}");

    a.call(&Request::Spawn(spawn_request(&root, "coordinator")));
    let parent = wait_for("coordinator", || a.session_named("coordinator"));
    let mut remote = spawn_request(&root, "remote-worker");
    remote.cwd = None;
    remote.scratch = true;
    remote.parent = Some(parent.clone());
    remote.project = Some("@b".into());
    let reply = a.call(&Request::Spawn(remote));
    assert!(!matches!(reply, Frame::Error { .. }), "{reply:?}");
    let worker = wait_for("remote worker", || b.session_named("remote-worker"));

    // The report-back path and a plain message to the spawner, both with nothing to dial.
    for (to, body) in [
        ("parent", "TASK_DONE task_1 abc123"),
        ("coordinator@alpha", "QUERY: ready?"),
    ] {
        let sent = b.send(&worker, to, body);
        assert!(!matches!(sent, Frame::Error { .. }), "{sent:?}");
        wait_for("the message on A", || a.received(body).then_some(()));
    }

    // Revoking on either side closes the connection, and the reverse route with it.
    b.peer_revoked("alpha", true);
    wait_for("refusal after revoking on B", || {
        matches!(b.send(&worker, "parent", "no"), Frame::Error { .. }).then_some(())
    });
    b.peer_revoked("alpha", false);
    wait_for("the route to come back", || {
        (!matches!(b.send(&worker, "parent", "again"), Frame::Error { .. })).then_some(())
    });
    a.peer_revoked("b", true);
    wait_for("refusal after revoking on A", || {
        matches!(b.send(&worker, "parent", "gone"), Frame::Error { .. }).then_some(())
    });
    assert!(!a.received("gone"));
}

thread_local! {
    /// The step of the proxy test under way, so that a stalled read says where.
    static STAGE: std::cell::Cell<&'static str> = const { std::cell::Cell::new("start") };
}

fn stage(name: &'static str) {
    STAGE.set(name);
}

/// A client connection to a paired host, proxied by a local daemon.
struct Proxied {
    reader: BufReader<UnixStream>,
}

impl Proxied {
    fn open(via: &Daemon, host: &str) -> Result<Self, String> {
        let stream = UnixStream::connect(&via.sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut proxied = Self {
            reader: BufReader::new(stream),
        };
        proxied.send(&Request::ProxyHost { host: host.into() });
        match proxied.recv() {
            Some(Frame::Ok { .. }) => {
                proxied.send(&Request::Hello {
                    client: "tui".into(),
                    since: None,
                    token: None,
                    epoch: None,
                    caps: vec![],
                });
                Ok(proxied)
            }
            Some(Frame::Error { message, .. }) => Err(message),
            other => panic!("unexpected proxy reply: {other:?}"),
        }
    }

    fn send(&mut self, req: &Request) {
        let line = encode_line(req).unwrap();
        self.reader.get_mut().write_all(line.as_bytes()).unwrap();
    }

    /// `None` once the connection is closed.
    fn recv(&mut self) -> Option<Frame> {
        let mut line = String::new();
        let read = self
            .reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("stalled at stage \"{}\": {e}", STAGE.get()));
        (read > 0).then(|| decode_line(line.trim()).unwrap())
    }

    fn snapshot(&mut self) -> State {
        std::iter::from_fn(|| self.recv())
            .find_map(|f| match f {
                Frame::Snapshot { state } => Some(*state),
                _ => None,
            })
            .unwrap()
    }

    /// Reads until the daemon ends the connection; returns the errors it reported.
    fn errors_until_closed(mut self) -> Vec<String> {
        std::iter::from_fn(|| self.recv())
            .filter_map(|f| match f {
                Frame::Error { message, .. } => Some(message),
                _ => None,
            })
            .collect()
    }
}

#[test]
fn paired_hosts_are_viewed_through_the_local_daemon() {
    let root = ertangle_test_support::temp_dir("ertangle-proxy");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let a = Daemon::start(&root, "a", "", "[cross_host]\nhost_name = \"alpha\"\n");
    let b = Daemon::start(&root, "b", &addr, "[cross_host]\nhost_name = \"beta\"\n");
    wait_for("listener", || std::net::TcpStream::connect(&addr).ok());
    pair(&a, &b, &addr);
    a.call(&Request::Spawn(spawn_request(&root, "coordinator")));
    let session = wait_for("coordinator", || a.session_named("coordinator"));

    stage("unknown host");
    let Err(unknown) = Proxied::open(&b, "nobody") else {
        panic!("an unknown host was viewable");
    };
    assert!(unknown.contains("nobody"), "{unknown}");

    stage("view A over its link");
    // B to A, which has no listener: over A's own link.
    let mut view = wait_for("A to be viewable", || Proxied::open(&b, "alpha").ok());
    assert!(view.snapshot().sessions.contains_key(&session));
    view.send(&Request::BusSend {
        from: None,
        to: Target::Direct(session.clone()),
        kind: Default::default(),
        body: "from the viewer".into(),
        reply_to: None,
        project: None,
    });
    wait_for("the message on A", || {
        a.received("from the viewer").then_some(())
    });

    stage("view B by dialling");
    // A to B, which it dials.
    let mut back = wait_for("B to be viewable", || Proxied::open(&a, "b").ok());
    assert!(!back.snapshot().sessions.contains_key(&session));

    stage("open the stalled viewer");
    // A viewer that stops reading fills its own window only.
    a.send(&session, &session, &"x".repeat(200 * 1024));
    let mut stalled = Proxied::open(&b, "alpha").unwrap();
    for _ in 0..100 {
        stalled.send(&Request::Snapshot);
    }
    std::thread::sleep(Duration::from_secs(1));
    stage("second viewer beside the stalled one");
    let mut other = Proxied::open(&b, "alpha").unwrap();
    assert!(other.snapshot().sessions.contains_key(&session));
    stage("first viewer beside the stalled one");
    view.send(&Request::Snapshot);
    assert!(view.snapshot().sessions.contains_key(&session));

    stage("revoke");
    // Revoking closes the viewers, and new ones are refused.
    a.peer_revoked("b", true);
    view.errors_until_closed();
    drop(stalled);
    b.peer_revoked("alpha", true);
    let Err(refused) = Proxied::open(&b, "alpha") else {
        panic!("a disabled host was viewable");
    };
    assert!(refused.contains("alpha"), "{refused}");
    a.peer_revoked("b", false);
    b.peer_revoked("alpha", false);

    stage("host vanishes");
    // A vanishing host ends the view.
    let mut view = wait_for("A to be viewable again", || Proxied::open(&b, "alpha").ok());
    view.snapshot();
    drop(a);
    let errors = view.errors_until_closed();
    assert!(errors.iter().any(|e| e.contains("alpha")), "{errors:?}");
}
