//! T28 remote disconnect/reconnect and incremental catch-up integration test:
//! 1. Verify `--listen` without a token auto-generates a 0600 `remote.token` and starts.
//! 2. Simulate a client connecting, receiving events, force-disconnecting, daemon producing new events, and reconnecting with `Hello { since, epoch }`.
//! 3. Verify only delta `Record`s are received (no `Snapshot`) and local `State` catches up seamlessly.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use ertangle_core::{AgentKind, State};
use ertangle_daemon::{default_token_path, is_running, read_token_file, Client, RemoteOptions};
use ertangle_protocol::{Frame, Request, SpawnRequest, Transport};

#[test]
fn test_remote_auto_token_and_incremental_reconnect() {
    let root = ertangle_test_support::temp_dir("ertangle-reconn");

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

    // 1. Start daemon with `--listen 127.0.0.1:0` (no token specified)
    std::thread::spawn(|| {
        let _ = ertangle_daemon::run_remote(RemoteOptions {
            listen: Some("127.0.0.1:0".into()),
            ..Default::default()
        });
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    while !is_running() {
        assert!(Instant::now() < deadline, "daemon 未在時限內啟動");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Acceptance criterion 1: verify `remote.token` was auto-created with mode 0600
    let token_file = default_token_path();
    assert!(token_file.exists(), "remote.token 應自動建立");
    let meta = fs::metadata(&token_file).unwrap();
    assert_eq!(
        meta.permissions().mode() & 0o077,
        0,
        "remote.token 權限應為 0600"
    );
    let auto_token = read_token_file(&token_file).unwrap();
    assert!(!auto_token.is_empty(), "Token 不得為空");

    // 2. Client 1 initial connection (simulating TUI startup)
    let mut c1 = Client::connect().unwrap();
    c1.send(&Request::Hello {
        caps: Vec::new(),
        client: "tui".into(),
        since: None,
        token: Some(auto_token.clone()),
        epoch: None,
    })
    .unwrap();

    let (pid, version, epoch) = loop {
        if let Frame::Ready {
            pid,
            version,
            epoch,
            ..
        } = c1.recv().unwrap()
        {
            break (pid, version, epoch);
        }
    };
    assert!(pid > 0);
    assert!(!version.is_empty());
    assert!(!epoch.is_empty());

    let mut client_state: State = loop {
        if let Frame::Snapshot { state } = c1.recv().unwrap() {
            break *state;
        }
    };

    // 3. Produce the first batch of events on the daemon (e.g. spawn a fake session)
    let mut admin = Client::connect().unwrap();
    admin
        .send(&Request::Spawn(SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(root.to_string_lossy().to_string()),
            label: Some("s1".into()),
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

    // Client 1 receives Spawn-related records
    let deadline = Instant::now() + Duration::from_secs(5);
    while client_state.sessions.is_empty() {
        assert!(Instant::now() < deadline, "Client 1 未收到 Spawn 事件");
        if let Frame::Record { record } = c1.recv().unwrap() {
            client_state.apply(&record);
        }
    }
    // Wait for s1 status events to arrive so Client 1 finishes draining
    std::thread::sleep(Duration::from_millis(50));
    while let Ok(frame) = c1.recv() {
        if let Frame::Record { record } = frame {
            client_state.apply(&record);
            break;
        }
    }
    let seq_at_disconnect = client_state.seq;
    assert!(
        seq_at_disconnect >= 2,
        "應該已經消化完成 s1 的啟動與狀態事件"
    );

    // 4. Force-disconnect Client 1
    drop(c1);

    // 5. While disconnected, daemon produces a second batch of events (spawn a second session)
    admin
        .send(&Request::Spawn(SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(root.to_string_lossy().to_string()),
            label: Some("s2".into()),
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

    // Wait for daemon to finish handling the second session
    std::thread::sleep(Duration::from_millis(150));

    // Fetch current latest seq from daemon
    let mut snap_c = Client::connect().unwrap();
    snap_c.send(&Request::Snapshot).unwrap();
    let daemon_state = loop {
        if let Frame::Snapshot { state } = snap_c.recv().unwrap() {
            break *state;
        }
    };
    let target_seq = daemon_state.seq;
    assert!(target_seq > seq_at_disconnect, "daemon seq 應已推進");

    // 6. Client 2 simulates reconnect: pass `since = seq_at_disconnect` and the same `epoch`
    let mut c2 = Client::connect().unwrap();
    c2.send(&Request::Hello {
        caps: Vec::new(),
        client: "tui".into(),
        since: Some(seq_at_disconnect),
        token: Some(auto_token),
        epoch: Some(epoch.clone()),
    })
    .unwrap();

    // First frame must be Ready (same epoch)
    let reconnected_epoch = loop {
        if let Frame::Ready { epoch: ep, .. } = c2.recv().unwrap() {
            break ep;
        }
    };
    assert_eq!(reconnected_epoch, epoch, "重連後 epoch 應一致");

    // 7. Acceptance criterion 3: subsequent frames must only be delta Records, never a full Snapshot!
    let mut got_diff_records = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while client_state.seq < target_seq {
        assert!(
            Instant::now() < deadline,
            "Client 2 未收到重連增量事件至 target_seq"
        );
        match c2.recv().unwrap() {
            Frame::Record { record } => {
                assert!(
                    record.seq > seq_at_disconnect,
                    "增量 record.seq ({}) 必須大於斷線前的 seq ({})",
                    record.seq,
                    seq_at_disconnect
                );
                client_state.apply(&record);
                got_diff_records = true;
            }
            Frame::Snapshot { .. } => {
                panic!("重連時 since 在 backlog 內，不應收到全量 Snapshot！");
            }
            _ => {}
        }
    }
    assert!(got_diff_records, "應成功收到增量 Record");

    // 8. Compare against the daemon's latest snapshot to verify State matches seamlessly
    assert_eq!(
        client_state.seq, daemon_state.seq,
        "客戶端與 daemon 的 seq 必須一致"
    );
    assert_eq!(
        client_state.sessions.len(),
        daemon_state.sessions.len(),
        "客戶端與 daemon 的 session 數量必須一致"
    );

    // 9. Clean up and shut down daemon
    snap_c.send(&Request::Shutdown).unwrap();
}
