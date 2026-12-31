//! Verify native conversation id reporting and `session/load` resume using a fake ACP agent.

use ertangle_adapter::{spawn, AgentEvent, SessionSpec};
use ertangle_core::{AgentKind, PermissionPolicy};
use ertangle_protocol::Transport;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

fn fake_spec(resume: Option<&str>, prompt: Option<&str>, no_load: bool) -> SessionSpec {
    SessionSpec {
        id: "ses-acp".into(),
        kind: AgentKind::OpenCode,
        cwd: std::env::temp_dir(),
        transport: Transport::Structured,
        bin: Some(format!("{}/tests/fake_acp.sh", env!("CARGO_MANIFEST_DIR"))),
        args: vec![],
        model: None,
        effort: None,
        allowed_tools: vec![],
        disallowed_tools: vec![],
        read_only: false,
        sandbox: None,
        outer_sandbox: None,
        env: if no_load {
            vec![("FAKE_ACP_NO_LOAD".into(), "1".into())]
        } else {
            vec![]
        },
        permission: PermissionPolicy::default(),
        mcp_exe: None,
        system_append: None,
        initial_prompt: prompt.map(str::to_string),
        initial_attachments: vec![],
        resume: resume.map(str::to_string),
        prompt_suggestions: false,
        prior_usd: 0.0,
        prior_reported_usd: 0.0,
        cols: 80,
        rows: 24,
    }
}

/// Collect events until `done` is true or timeout, returning (output, native_id).
fn collect(
    rx: &Receiver<AgentEvent>,
    done: impl Fn(&str, &Option<String>) -> bool,
) -> (String, Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut out, mut native) = (String::new(), None);
    while Instant::now() < deadline && !done(&out, &native) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(AgentEvent::Output(t)) => out.push_str(&t),
            Ok(AgentEvent::NativeId(id)) => native = Some(id),
            _ => {}
        }
    }
    (out, native)
}

#[test]
fn new_session_reports_native_id_when_agent_can_load() {
    let (tx, rx) = mpsc::channel();
    let ctl = spawn(fake_spec(None, None, false), tx).expect("啟動假 ACP agent");
    let (_, native) = collect(&rx, |_, n| n.is_some());
    assert_eq!(native.as_deref(), Some("acp-new"));
    ctl.kill().unwrap();
}

#[test]
fn load_drops_replayed_history_and_keeps_new_output() {
    let (tx, rx) = mpsc::channel();
    let ctl = spawn(fake_spec(Some("acp-old"), Some("hi"), false), tx).expect("接續假 ACP agent");
    let (out, native) = collect(&rx, |o, n| n.is_some() && o.contains("fresh reply"));
    assert_eq!(native.as_deref(), Some("acp-old"), "接續後沿用原本的 id");
    assert!(out.contains("fresh reply"), "output: {out:?}");
    assert!(
        !out.contains("OLD HISTORY"),
        "載入時重播的歷史不該往上送：{out:?}"
    );
    ctl.kill().unwrap();
}

#[test]
fn replayed_session_total_is_the_baseline_of_a_resumed_session() {
    let (tx, rx) = mpsc::channel();
    // Recorded too high by an earlier version: without the replayed total, the agent's first
    // report would look like a restarted counter.
    let spec = SessionSpec {
        prior_usd: 0.06,
        ..fake_spec(Some("acp-old"), Some("hi"), false)
    };
    let ctl = spawn(spec, tx).expect("接續假 ACP agent");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut usd = None;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(AgentEvent::Cost(c)) => usd = Some(c.usd),
            Ok(AgentEvent::Output(t)) if t.contains("fresh reply") => break,
            _ => {}
        }
    }
    ctl.kill().unwrap();
    let usd = usd.expect("cost event");
    assert!((usd - 0.01).abs() < 1e-9, "{usd}");
}

#[test]
fn agent_without_load_session_cannot_resume_and_reports_no_id() {
    let (tx, _rx) = mpsc::channel();
    let e = spawn(fake_spec(Some("acp-old"), None, true), tx)
        .err()
        .expect("沒有 loadSession 不能接續");
    assert!(e.to_string().contains("loadSession"), "{e}");

    // Starting a new conversation is fine, but do not report an id (since it cannot be resumed later, don't mislead upper layers).
    let (tx, rx) = mpsc::channel();
    let ctl = spawn(fake_spec(None, Some("hi"), true), tx).expect("啟動假 ACP agent");
    let (out, native) = collect(&rx, |o, _| o.contains("fresh reply"));
    assert!(out.contains("fresh reply"), "output: {out:?}");
    assert_eq!(native, None);
    ctl.kill().unwrap();
}

#[test]
fn opencode_injects_ertangle_via_config_env_and_sends_empty_mcp_servers() {
    let (tx, rx) = mpsc::channel();
    let spec = SessionSpec {
        mcp_exe: Some("/opt/ertangle".into()),
        env: vec![(
            "OPENCODE_CONFIG_CONTENT".into(),
            r#"{"mcp":{"servers":{"sast":{"type":"local","command":["sast"]}}}}"#.into(),
        )],
        ..fake_spec(None, Some("hi"), false)
    };
    let ctl = spawn(spec, tx).expect("啟動假 ACP agent");
    let (out, _) = collect(&rx, |o, _| o.contains("CONFIG_ERTANGLE="));
    assert!(out.contains("MCP_SERVERS=empty"), "output: {out:?}");
    assert!(out.contains("CONFIG_ERTANGLE=yes"), "output: {out:?}");
    ctl.kill().unwrap();
}
