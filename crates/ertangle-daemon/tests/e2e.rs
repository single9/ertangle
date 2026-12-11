//! Daemon end-to-end test: start daemon -> spawn (fake claude) -> prompt -> receive output -> shutdown.
//! Requires no real agent or network. Env vars are process-global, so the whole flow runs in a single test.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "整合測試檔案內的輔助函式"
)]

use ertangle_core::{AgentKind, Event};
use ertangle_daemon::{replay_log, Client};
use ertangle_protocol::{Frame, Request, SpawnRequest, Transport};
use std::time::{Duration, Instant};

#[test]
fn spawn_prompt_output_shutdown() {
    let root = ertangle_test_support::temp_dir("ertangle-e2e");
    std::env::set_var("ERTANGLE_SOCKET", root.join("d.sock"));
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
    // Child spawns are rejected for unconfigured agents, so declare claude as the default agent.
    std::fs::create_dir_all(root.join("config/ertangle")).unwrap();
    std::fs::write(
        root.join("config/ertangle/config.toml"),
        "[defaults]\nagent = \"claude\"\n",
    )
    .unwrap();
    // Ensure auth probe marks Claude as Ready in CI environments without ~/.claude credentials.
    std::env::set_var("ANTHROPIC_API_KEY", "test-e2e-dummy-key");

    std::thread::spawn(|| {
        let _ = ertangle_daemon::run();
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ertangle_daemon::is_running() {
        assert!(Instant::now() < deadline, "daemon 沒有在時限內啟動");
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut c = Client::connect().unwrap();
    c.send(&Request::Hello {
        caps: Vec::new(),
        client: "e2e".into(),
        since: None,
        token: None,
        epoch: None,
    })
    .unwrap();
    c.send(&Request::Spawn(SpawnRequest {
        kind: Some(AgentKind::ClaudeCode),
        cwd: Some(root.to_string_lossy().to_string()),
        label: Some("e2e".into()),
        role: Default::default(),
        prompt: Some("ping".into()),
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

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut got_output = false;
    while Instant::now() < deadline && !got_output {
        if let Frame::Record { record } = c.recv().unwrap() {
            if let Event::Output { text, .. } = &record.event {
                got_output = text.contains("pong from fake");
            }
        }
    }
    assert!(got_output, "應收到假 agent 的輸出");

    // T12: parent session is `ask`; bypass request with parent is downgraded, while bypass without parent is granted.
    let spawn_with = |parent: Option<String>, perm| {
        let mut cl = Client::connect().unwrap();
        cl.send(&Request::Spawn(SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(root.to_string_lossy().to_string()),
            label: None,
            role: Default::default(),
            prompt: None,
            worktree: false,
            transport: Transport::Structured,
            permission: Some(perm),
            parent,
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
        loop {
            match cl.recv().unwrap() {
                Frame::Ok { note } => return note.unwrap_or_default(),
                Frame::Error { message } => panic!("spawn 失敗：{message}"),
                _ => {}
            }
        }
    };
    let parent_note = spawn_with(None, ertangle_core::PermissionPolicy::Ask);
    let parent_id = parent_note
        .split_whitespace()
        .find(|w| w.starts_with("ses_"))
        .unwrap()
        .to_string();
    let child_note = spawn_with(Some(parent_id), ertangle_core::PermissionPolicy::Bypass);
    assert!(child_note.contains("調降"), "{child_note}");
    let top_note = spawn_with(None, ertangle_core::PermissionPolicy::Bypass);
    assert!(!top_note.contains("調降"), "{top_note}");
    let mut snap = Client::connect().unwrap();
    snap.send(&Request::Snapshot).unwrap();
    let state = loop {
        if let Frame::Snapshot { state } = snap.recv().unwrap() {
            break state;
        }
    };
    let perms: Vec<_> = state.sessions.values().map(|s| s.permission).collect();
    assert!(perms.contains(&ertangle_core::PermissionPolicy::Bypass));
    assert!(perms.contains(&ertangle_core::PermissionPolicy::Ask));

    resume_keeps_session_transcript_branch_and_cost(&root);

    // Handoff: old session stops, new session reuses the same working directory, briefing includes the original task.
    let mut h = Client::connect().unwrap();
    let old_id = {
        let mut snap = Client::connect().unwrap();
        snap.send(&Request::Snapshot).unwrap();
        let state = loop {
            if let Frame::Snapshot { state } = snap.recv().unwrap() {
                break state;
            }
        };
        state
            .sessions
            .values()
            .find(|s| s.label == "e2e")
            .unwrap()
            .id
            .clone()
    };
    h.send(&Request::Handoff {
        session: old_id.clone(),
        kind: AgentKind::ClaudeCode,
        model: None,
        effort: None,
        note: Some("先看測試".into()),
        role: None,
        parent: None,
        force: false,
    })
    .unwrap();
    loop {
        match h.recv().unwrap() {
            Frame::Ok { .. } => break,
            Frame::Error { message } => panic!("交接失敗：{message}"),
            _ => {}
        }
    }
    let mut snap = Client::connect().unwrap();
    snap.send(&Request::Snapshot).unwrap();
    let state = loop {
        if let Frame::Snapshot { state } = snap.recv().unwrap() {
            break state;
        }
    };
    let old = &state.sessions[&old_id];
    assert!(!old.status.is_live(), "舊 session 應已停止");
    let new = state
        .sessions
        .values()
        .find(|s| s.label == "e2e→claude_code" || s.label.starts_with("e2e→"))
        .expect("應有接手的新 session");
    assert_eq!(new.cwd, old.cwd);
    let echoed = state.transcripts[&new.id]
        .iter()
        .any(|l| l.contains("taking over"));
    assert!(echoed, "新 session 的第一個 prompt 應是交接簡報");

    // T33: MCP secret masking: a message containing an API key sent via `ertangle_send` is masked to `<REDACTED>` when read back via `ertangle_inbox` / `ertangle_wait`.
    let rpc_send = ertangle_daemon::mcp::handle_rpc(
        &old_id,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "tools/call",
            "params": {
                "name": "ertangle_send",
                "arguments": {
                    "to": new.id.clone(),
                    "body": "secret sk-1234567890abcdefghijklmnop and text"
                }
            }
        }),
    )
    .expect("ertangle_send rpc response");
    assert_eq!(rpc_send["result"]["isError"], false);

    let rpc_inbox = ertangle_daemon::mcp::handle_rpc(
        &new.id,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": {
                "name": "ertangle_inbox",
                "arguments": {
                    "unread_only": true
                }
            }
        }),
    )
    .expect("ertangle_inbox rpc response");
    let inbox_text = rpc_inbox["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        inbox_text.contains("sk-<REDACTED>"),
        "inbox 應遮罩金鑰：{inbox_text}"
    );
    assert!(
        !inbox_text.contains("1234567890abcdefghijklmnop"),
        "明文金鑰不應洩漏：{inbox_text}"
    );

    // `ertangle_wait` blocking for a new message also masks secrets
    let new_id_clone = new.id.clone();
    let old_id_clone = old_id.clone();
    let wait_handle = std::thread::spawn(move || {
        ertangle_daemon::mcp::handle_rpc(
            &new_id_clone,
            &serde_json::json!({
                "jsonrpc": "2.0",
                "id": 102,
                "method": "tools/call",
                "params": {
                    "name": "ertangle_wait",
                    "arguments": {
                        "from": old_id_clone,
                        "timeout_ms": 5000
                    }
                }
            }),
        )
    });
    std::thread::sleep(Duration::from_millis(50));
    ertangle_daemon::mcp::handle_rpc(
        &old_id,
        &serde_json::json!({
            "jsonrpc": "2.0",
            "id": 103,
            "method": "tools/call",
            "params": {
                "name": "ertangle_send",
                "arguments": {
                    "to": new.id.clone(),
                    "body": "token ghp_1234567890abcdefghijklmnop secret"
                }
            }
        }),
    );
    let rpc_wait = wait_handle
        .join()
        .unwrap()
        .expect("ertangle_wait rpc response");
    let wait_text = rpc_wait["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        wait_text.contains("ghp_<REDACTED>"),
        "wait 應遮罩金鑰：{wait_text}"
    );
    assert!(
        !wait_text.contains("1234567890abcdefghijklmnop"),
        "明文金鑰不應洩漏：{wait_text}"
    );

    let mut s = Client::connect().unwrap();
    s.send(&Request::Shutdown).unwrap();
    // Log is persisted on disk and seq is contiguous.
    let (_, recs) = replay_log(&ertangle_daemon::log_path()).unwrap();
    assert!(!recs.is_empty());
    assert!(recs.windows(2).all(|w| w[1].seq == w[0].seq + 1));
}

fn snapshot() -> ertangle_core::State {
    let mut c = Client::connect().unwrap();
    c.send(&Request::Snapshot).unwrap();
    loop {
        if let Frame::Snapshot { state } = c.recv().unwrap() {
            return *state;
        }
    }
}

/// Sends a request and waits for `Ok`; fails immediately on `Error`.
fn request_ok(req: &Request) -> String {
    let mut c = Client::connect().unwrap();
    c.send(req).unwrap();
    loop {
        match c.recv().unwrap() {
            Frame::Ok { note } => return note.unwrap_or_default(),
            Frame::Error { message } => panic!("{req:?} 失敗：{message}"),
            _ => {}
        }
    }
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// T14: after spawn -> kill -> resume, session id is unchanged, returns to Idle, original transcript is preserved,
/// worktree branch is untouched, and cost is old + new.
fn resume_keeps_session_transcript_branch_and_cost(root: &std::path::Path) {
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    request_ok(&Request::Spawn(SpawnRequest {
        kind: Some(AgentKind::ClaudeCode),
        cwd: Some(repo.to_string_lossy().to_string()),
        label: Some("res".into()),
        role: Default::default(),
        prompt: Some("first-prompt".into()),
        worktree: true,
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
    }));
    let find = || {
        let st = snapshot();
        let s = st.sessions.values().find(|s| s.label == "res").cloned();
        s.map(|s| {
            let lines = st.transcripts.get(&s.id).cloned().unwrap_or_default();
            (s, lines)
        })
    };
    let wait_cost = |usd: f64| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (s, lines) = find().expect("session 應存在");
            if (s.cost.usd - usd).abs() < 1e-9 && s.status == ertangle_core::SessionStatus::Idle {
                return (s, lines);
            }
            assert!(
                Instant::now() < deadline,
                "等不到成本 {usd}：{:?} {:?}",
                s.cost,
                s.status
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let (before, _) = wait_cost(0.25);
    assert_eq!(before.native_id.as_deref(), Some("fake-new"));
    let branch = before.branch.clone().expect("應有 worktree 分支");
    let head = git(&repo, &["rev-parse", &branch]);

    // A session that has not exited cannot be resumed.
    let mut c = Client::connect().unwrap();
    c.send(&Request::Resume {
        session: "res".into(),
        prompt: None,
    })
    .unwrap();
    assert!(matches!(c.recv().unwrap(), Frame::Error { .. }));

    request_ok(&Request::Kill {
        session: before.id.clone(),
    });
    assert!(!find().unwrap().0.status.is_live());
    // Resume immediately: the old process's `Exited` usually has not arrived yet, and must not mark the resumed session as exited again.
    let note = request_ok(&Request::Resume {
        session: "res".into(),
        prompt: Some("second-prompt".into()),
    });
    assert!(note.contains("已接續"), "{note}");

    let (after, lines) = wait_cost(0.5);
    assert_eq!(after.id, before.id, "session id 不變");
    assert_eq!(after.cost.output_tokens, 8, "token 也是舊值加新值");
    assert_eq!(after.native_id.as_deref(), Some("fake-new"));
    assert_eq!(after.branch.as_deref(), Some(branch.as_str()));
    assert_eq!(after.cwd, before.cwd);
    assert!(std::path::Path::new(&after.cwd).is_dir());
    assert_eq!(git(&repo, &["rev-parse", &branch]), head, "分支沒被動到");
    let text = lines.into_iter().collect::<Vec<_>>().join("\n");
    assert!(text.contains("first-prompt"), "原本的逐字稿應還在：{text}");
    assert!(text.contains("second-prompt"), "{text}");
    assert!(
        text.contains("resumed fake-new"),
        "agent 應以 --resume <原生 id> 啟動：{text}"
    );
    assert_eq!(
        snapshot()
            .sessions
            .values()
            .filter(|s| s.label == "res")
            .count(),
        1,
        "接續不會多出一個 session"
    );
    // After the old process's exit event has definitely been processed, the resumed session is still alive and accepts prompts.
    std::thread::sleep(Duration::from_millis(400));
    assert!(find().unwrap().0.status.is_live());
    request_ok(&Request::Prompt {
        session: before.id.clone(),
        text: "third-prompt".into(),
        attachments: vec![],
        queue: false,
    });
    request_ok(&Request::Kill { session: after.id });
}
