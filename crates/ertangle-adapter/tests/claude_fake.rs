//! Verify stream-json adapter prompt roundtrip and exit events using a fake claude binary.

use ertangle_adapter::{spawn, AgentEvent, SessionSpec};
use ertangle_core::{AgentKind, PermissionPolicy};
use ertangle_protocol::Transport;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn fake_bin() -> String {
    format!("{}/tests/fake_claude.sh", env!("CARGO_MANIFEST_DIR"))
}

fn fake_spec(resume: Option<&str>) -> SessionSpec {
    SessionSpec {
        id: "ses-fake".into(),
        kind: AgentKind::ClaudeCode,
        cwd: std::env::temp_dir(),
        transport: Transport::Structured,
        bin: Some(fake_bin()),
        args: vec![],
        model: None,
        effort: None,
        allowed_tools: vec![],
        disallowed_tools: vec![],
        read_only: false,
        sandbox: None,
        outer_sandbox: None,
        env: vec![],
        permission: PermissionPolicy::default(),
        mcp_exe: None,
        system_append: None,
        initial_prompt: Some("ping".into()),
        initial_attachments: vec![],
        resume: resume.map(str::to_string),
        prompt_suggestions: false,
        prior_usd: 0.0,
        prior_reported_usd: 0.0,
        cols: 80,
        rows: 24,
    }
}

#[test]
fn claude_roundtrip_output_cost_and_exit() {
    let (tx, rx) = mpsc::channel();
    let spec = fake_spec(None);
    let resume_spec = fake_spec(Some("native-42"));
    let ctl = spawn(spec, tx).expect("啟動假 claude");
    assert_eq!(ctl.transport(), "stream-json");

    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut out, mut cost, mut model, mut native) = (String::new(), None, None, None);
    while Instant::now() < deadline && (cost.is_none() || !out.contains("pong")) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(AgentEvent::Output(t)) => out.push_str(&t),
            Ok(AgentEvent::Cost(c)) => cost = Some(c),
            Ok(AgentEvent::Model(m)) => model = Some(m),
            Ok(AgentEvent::NativeId(id)) => native = Some(id),
            _ => {}
        }
    }
    assert!(out.contains("pong from fake"), "output: {out:?}");
    assert_eq!(cost.expect("應收到 cost").output_tokens, 4);
    assert_eq!(model.as_deref(), Some("fake-model"));
    assert_eq!(
        native.as_deref(),
        Some("fake-new"),
        "init 的 session_id 應往上送"
    );

    // Exited must be received after kill.
    ctl.kill().unwrap();
    let mut exited = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !exited {
        if let Ok(AgentEvent::Exited(_)) = rx.recv_timeout(Duration::from_millis(200)) {
            exited = true;
        }
    }
    assert!(exited, "子處理程序結束時應發出 Exited");

    // Resume: `--resume <id>` is passed to the agent, and `init` reports the same id.
    let (tx, rx) = mpsc::channel();
    let ctl = spawn(resume_spec, tx).expect("接續假 claude");
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut out, mut native) = (String::new(), None);
    while Instant::now() < deadline && (native.is_none() || !out.contains("pong")) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(AgentEvent::Output(t)) => out.push_str(&t),
            Ok(AgentEvent::NativeId(id)) => native = Some(id),
            _ => {}
        }
    }
    assert!(out.contains("resumed native-42"), "output: {out:?}");
    assert_eq!(native.as_deref(), Some("native-42"));
    ctl.kill().unwrap();
}

#[test]
fn claude_reports_commands_before_the_first_prompt() {
    let (tx, rx) = mpsc::channel();
    let mut spec = fake_spec(None);
    spec.initial_prompt = None;
    let ctl = spawn(spec, tx).expect("啟動假 claude");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut commands = None;
    while Instant::now() < deadline && commands.is_none() {
        if let Ok(AgentEvent::Commands(c)) = rx.recv_timeout(Duration::from_millis(200)) {
            commands = Some(c);
        }
    }
    ctl.kill().unwrap();
    let commands = commands.expect("應收到指令清單");
    let names: Vec<&str> = commands.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["compact", "context"]);
    assert_eq!(commands[0].description, "Summarize the conversation");
    assert_eq!(commands[0].hint, "<focus>");
}

#[test]
fn turn_started_by_a_background_task_reports_busy() {
    let (tx, rx) = mpsc::channel();
    let mut spec = fake_spec(None);
    spec.initial_prompt = Some("run a bgtask".into());
    let ctl = spawn(spec, tx).expect("啟動假 claude");
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut statuses, mut out) = (Vec::new(), String::new());
    while Instant::now() < deadline && !(out.contains("task finished") && statuses.len() >= 4) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(AgentEvent::Status(s)) => statuses.push(s),
            Ok(AgentEvent::Output(t)) => out.push_str(&t),
            _ => {}
        }
    }
    ctl.kill().unwrap();
    use ertangle_core::SessionStatus::{Busy, Idle};
    // The prompt's turn reports Busy once, and the turn Claude starts by itself is Busy too.
    assert_eq!(statuses, [Busy, Idle, Busy, Idle], "output: {out:?}");
}

#[test]
fn resume_is_rejected_for_pty_and_custom_agents() {
    let (tx, _rx) = mpsc::channel();
    let mut spec = fake_spec(Some("x"));
    spec.transport = Transport::Pty;
    let e = spawn(spec, tx.clone()).err().expect("PTY 不能接續");
    assert!(e.to_string().contains("PTY"), "{e}");
    let mut spec = fake_spec(Some("x"));
    spec.kind = AgentKind::Custom("mytool".into());
    spec.transport = Transport::Auto;
    assert!(spawn(spec, tx).is_err(), "自訂 agent 不能接續");
}

/// Titles received before the turn started by `ping` ends and a short while after it.
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helper: a failure here fails the test"
)]
fn titles_after(description: &str) -> (Vec<String>, String) {
    let (tx, rx) = mpsc::channel();
    let ctl = spawn(fake_spec(None), tx).expect("啟動假 claude");
    ctl.request_title(description).expect("送出標題要求");
    ctl.send_input("after").expect("送出 prompt");
    let (mut titles, mut out, mut costs) = (Vec::new(), String::new(), 0);
    let deadline = Instant::now() + Duration::from_secs(10);
    // The fake answers in order, so both turns ending means any title has arrived.
    while Instant::now() < deadline && costs < 2 {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(AgentEvent::Title(t)) => titles.push(t),
            Ok(AgentEvent::Output(t)) => out.push_str(&t),
            Ok(AgentEvent::Cost(_)) => costs += 1,
            _ => {}
        }
    }
    ctl.kill().unwrap();
    assert_eq!(costs, 2, "{out:?}");
    (titles, out)
}

#[test]
fn claude_answers_a_title_request() {
    assert_eq!(titles_after("fix the login flow").0, ["Fake title"]);
}

#[test]
fn a_title_error_or_no_answer_does_not_touch_the_turn() {
    for description in ["title-error please", "title-silent please"] {
        let (titles, out) = titles_after(description);
        assert!(titles.is_empty(), "{description}: {titles:?}");
        assert!(!out.contains("Unsupported"), "{out:?}");
    }
}

#[test]
fn prompt_suggestions_are_requested_and_parsed() {
    let (tx, rx) = mpsc::channel();
    let mut spec = fake_spec(None);
    spec.prompt_suggestions = true;
    let ctl = spawn(spec, tx).expect("啟動假 claude");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut suggestion = None;
    while Instant::now() < deadline && suggestion.is_none() {
        if let Ok(AgentEvent::PromptSuggestion(text)) = rx.recv_timeout(Duration::from_millis(200))
        {
            suggestion = Some(text);
        }
    }
    ctl.kill().expect("kill the fake claude");
    assert_eq!(suggestion.as_deref(), Some("run the tests"));
}

#[cfg(unix)]
#[test]
fn a_cli_without_prompt_suggestions_starts_without_the_flag() {
    // Its own path, as support is cached per binary.
    let dir = ertangle_test_support::temp_dir("claude-no-suggestions");
    let bin = dir.join("claude");
    std::os::unix::fs::symlink(fake_bin(), &bin).expect("link the fake claude");
    let (tx, rx) = mpsc::channel();
    let mut spec = fake_spec(None);
    spec.bin = Some(bin.display().to_string());
    spec.env = vec![("FAKE_CLAUDE_NO_SUGGESTIONS".into(), "1".into())];
    spec.prompt_suggestions = true;
    let ctl = spawn(spec, tx).expect("啟動假 claude");
    let (mut out, mut has_suggestion) = (String::new(), false);
    let deadline = Instant::now() + Duration::from_secs(10);
    // The fake would send the suggestion right after the result, so wait a little past it.
    let mut end = None;
    while Instant::now() < end.unwrap_or(deadline) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(AgentEvent::Output(t)) => out.push_str(&t),
            Ok(AgentEvent::Cost(_)) => end = Some(Instant::now() + Duration::from_millis(500)),
            Ok(AgentEvent::PromptSuggestion(_)) => has_suggestion = true,
            _ => {}
        }
    }
    ctl.kill().expect("kill the fake claude");
    assert!(out.contains("pong from fake"), "{out:?}");
    assert!(!has_suggestion);
}
