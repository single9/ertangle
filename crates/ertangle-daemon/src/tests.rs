use super::*;
use crate::config::Config;
use crate::git::*;
use ertangle_core::{
    AgentKind, Cost, Decision, LimitKind, PermissionPolicy, Quota, QuotaWindow, Role, TaskStatus,
};
use ertangle_protocol::MergeStrategy;

// -----------------------------------------------------------------------
// T05: Remote and socket security
// -----------------------------------------------------------------------

#[test]
fn token_compare_is_exact() {
    assert!(token_matches(Some("abc"), "abc"));
    assert!(!token_matches(Some("abd"), "abc"));
    assert!(!token_matches(Some("abcd"), "abc"));
    assert!(!token_matches(Some(""), "abc"));
    assert!(!token_matches(None, "abc"));
}

#[test]
fn token_compare_diff_256_length() {
    let secret = "secret";
    let padded = format!("secret{}", "\0".repeat(256));
    assert!(!token_matches(Some(&padded), secret));
    assert!(!token_matches(Some(secret), &padded));
}

#[test]
fn listen_config_fills_unset_options_and_cli_wins() {
    let cfg = Config::parse(
        "[listen]\naddr = \"127.0.0.1:7420\"\ntoken_file = \"/tmp/cfg.token\"\nallow_public = true\n",
    )
    .unwrap();
    let merged = apply_listen_config(RemoteOptions::default(), &cfg);
    assert_eq!(merged.listen.as_deref(), Some("127.0.0.1:7420"));
    assert_eq!(merged.token_file, Some(PathBuf::from("/tmp/cfg.token")));
    assert!(merged.insecure_listen_public);

    let cli = RemoteOptions {
        listen: Some("127.0.0.1:9999".into()),
        token_file: Some(PathBuf::from("/tmp/cli.token")),
        ..Default::default()
    };
    let merged = apply_listen_config(cli, &cfg);
    assert_eq!(merged.listen.as_deref(), Some("127.0.0.1:9999"));
    assert_eq!(merged.token_file, Some(PathBuf::from("/tmp/cli.token")));

    let off = apply_listen_config(RemoteOptions::default(), &Config::default());
    assert!(off.listen.is_none() && off.token_file.is_none() && !off.insecure_listen_public);
}

#[test]
fn listen_requires_token_and_loopback_or_tailscale() {
    // Must have a token
    assert!(validate_listen("127.0.0.1:0", false, false).is_err());
    assert!(validate_listen("127.0.0.1:0", true, false).is_ok());

    // Tailscale IPv4 CGNAT (100.64.0.0/10) does not require --insecure-listen-public
    assert!(validate_listen("100.64.0.1:7420", true, false).is_ok());
    assert!(validate_listen("100.127.255.255:7420", true, false).is_ok());

    // Tailscale IPv6 ULA (fd7a:115c:a1e0::/48) does not require --insecure-listen-public
    assert!(validate_listen("[fd7a:115c:a1e0::1]:7420", true, false).is_ok());

    // General non-loopback / non-Tailscale addresses require --insecure-listen-public
    assert!(validate_listen("0.0.0.0:7420", true, false).is_err());
    assert!(validate_listen("0.0.0.0:7420", true, true).is_ok());
    assert!(validate_listen("192.168.1.10:7420", true, false).is_err());
    assert!(validate_listen("192.168.1.10:7420", true, true).is_ok());
    assert!(validate_listen("100.128.0.1:7420", true, false).is_err());
}

#[test]
fn resolve_listen_addr_tailscale_and_standard() {
    let mut env = EnvGuard::lock();
    env.set("ERTANGLE_TEST_TAILSCALE_IP", "100.88.99.100");
    let (addr, is_ts) = resolve_listen_addr("tailscale").unwrap();
    assert_eq!(addr, "100.88.99.100:7420");
    assert!(is_ts);

    let (addr, is_ts) = resolve_listen_addr("tailscale:8888").unwrap();
    assert_eq!(addr, "100.88.99.100:8888");
    assert!(is_ts);

    let (addr, is_ts) = resolve_listen_addr("127.0.0.1:7420").unwrap();
    assert_eq!(addr, "127.0.0.1:7420");
    assert!(!is_ts);

    let (addr, is_ts) = resolve_listen_addr("100.64.1.2:7420").unwrap();
    assert_eq!(addr, "100.64.1.2:7420");
    assert!(is_ts);
}

#[test]
fn run_remote_auto_creates_token_and_persists() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_cwd();
    let token_path = dir.join("ertangle").join("remote.token");

    let opts = RemoteOptions {
        listen: Some("127.0.0.1:0".into()),
        ..Default::default()
    };
    let token =
        crate::server::resolve_token_from(&opts, &crate::config::Config::default(), None, || {
            token_path.clone()
        })
        .unwrap()
        .expect("應自動產生 token");
    assert!(token_path.exists(), "應建立 remote.token 檔案");
    let meta = fs::metadata(&token_path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o077, 0, "權限須為 0600");
    assert_eq!(read_token_file(&token_path).unwrap(), token);
}

#[test]
fn token_file_must_be_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_cwd();
    let f = dir.join("tok");
    fs::write(&f, "secret\n").unwrap();
    fs::set_permissions(&f, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(read_token_file(&f).is_err());
    fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read_token_file(&f).unwrap(), "secret");
}

#[test]
fn socket_dir_is_0700_and_loose_own_dir_is_tightened() {
    use std::os::unix::fs::PermissionsExt;
    let base = temp_cwd();
    let d = base.join("ertangle");
    ensure_private_dir(&d).unwrap();
    assert_eq!(
        fs::metadata(&d).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // Already exists with mode 0700: passes
    ensure_private_dir(&d).unwrap();
    let loose = base.join("loose");
    fs::create_dir(&loose).unwrap();
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o777)).unwrap();
    ensure_private_dir(&loose).unwrap();
    assert_eq!(
        fs::metadata(&loose).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

/// The only way tests change the process environment: one lock, restored on drop.
/// Not reentrant. A test that only needs a path derived from the environment should have it
/// injected instead.
struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn lock() -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        Self {
            saved: Vec::new(),
            _lock: LOCK.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    fn set(&mut self, name: &'static str, value: impl AsRef<std::ffi::OsStr>) {
        self.saved.push((name, std::env::var_os(name)));
        std::env::set_var(name, value);
    }

    /// Keeps the changes for the rest of the test process, for fixtures every test agrees on.
    fn persist(mut self) {
        self.saved.clear();
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        while let Some((name, value)) = self.saved.pop() {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

#[test]
fn env_guard_restores_what_it_changed() {
    const NAME: &str = "ERTANGLE_TEST_ENV_GUARD";
    let mut env = EnvGuard::lock();
    env.set(NAME, "first");
    env.set(NAME, "second");
    drop(env);
    assert_eq!(std::env::var_os(NAME), None);
}

#[test]
fn paths_are_under_expected_dirs() {
    let runtime = PathBuf::from("/run/ertangle");
    assert_eq!(
        crate::paths::socket_path_from(None, runtime.clone()),
        runtime.join("daemon.sock")
    );
    assert_eq!(
        crate::paths::socket_path_from(Some("/tmp/other.sock".into()), runtime),
        PathBuf::from("/tmp/other.sock")
    );
    assert!(log_path().ends_with("events.jsonl"));
}

// -----------------------------------------------------------------------
// Wake behavior tests (broadcast / direct message / task assignment)
// -----------------------------------------------------------------------

#[derive(Clone, Default)]
struct MockCtl {
    inputs: Arc<Mutex<Vec<String>>>,
    wakes: Arc<Mutex<usize>>,
    cancels: Arc<Mutex<usize>>,
    send_nows: Arc<Mutex<usize>>,
    permissions: Arc<Mutex<Vec<(String, Decision)>>>,
    fail_send: Arc<std::sync::atomic::AtomicBool>,
    title_requests: Arc<Mutex<Vec<String>>>,
}

impl MockCtl {
    fn as_ctl(&self) -> Arc<dyn AgentControl> {
        Arc::new(self.clone())
    }
    fn inputs(&self) -> Vec<String> {
        self.inputs.lock().unwrap().clone()
    }
    fn wake_count(&self) -> usize {
        *self.wakes.lock().unwrap()
    }
    fn cancel_count(&self) -> usize {
        *self.cancels.lock().unwrap()
    }
    fn send_now_count(&self) -> usize {
        *self.send_nows.lock().unwrap()
    }
}

impl AgentControl for MockCtl {
    fn request_title(&self, description: &str) -> Result<()> {
        self.title_requests
            .lock()
            .unwrap()
            .push(description.to_string());
        Ok(())
    }
    fn send_input(&self, text: &str) -> Result<()> {
        if self.fail_send.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("mock send failure");
        }
        self.inputs.lock().unwrap().push(text.to_string());
        Ok(())
    }
    fn cancel(&self) -> Result<()> {
        *self.cancels.lock().unwrap() += 1;
        Ok(())
    }
    fn send_now(&self) -> Result<()> {
        *self.send_nows.lock().unwrap() += 1;
        Ok(())
    }
    fn kill(&self) -> Result<()> {
        Ok(())
    }
    fn wake(&self) -> Result<()> {
        *self.wakes.lock().unwrap() += 1;
        Ok(())
    }
    fn resolve_permission(&self, req: &str, decision: Decision) -> Result<()> {
        self.permissions
            .lock()
            .unwrap()
            .push((req.to_string(), decision));
        Ok(())
    }
    fn transport(&self) -> &'static str {
        "mock"
    }
    fn pid(&self) -> Option<u32> {
        Some(std::process::id())
    }
}

/// Tests must not read the user's real `~/.config/ertangle/config.toml`: point config dir to an empty temp directory.
fn isolate_global_config() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let dir = ertangle_test_support::temp_dir("ertangle-test-xdg");
        let mut env = EnvGuard::lock();
        env.set("XDG_CONFIG_HOME", &dir);
        env.persist();
    });
}

fn test_shared() -> Arc<Shared> {
    isolate_global_config();
    Shared::restore(
        Path::new("/dev/null"),
        PolicyEngine::default(),
        std::env::temp_dir(),
        None,
    )
    .expect("建立測試 Shared")
}

fn temp_cwd() -> PathBuf {
    ertangle_test_support::temp_dir("ertangle-test")
}

fn add_session(
    shared: &Arc<Shared>,
    id: &str,
    label: &str,
    status: SessionStatus,
    ctl: Arc<dyn AgentControl>,
    cwd: &Path,
) {
    let mut inner = shared.inner.lock().unwrap();
    inner.state.sessions.insert(
        id.to_string(),
        Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            id: id.to_string(),
            kind: AgentKind::OpenCode,
            label: label.to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            branch: None,
            role: Role::Worker,
            status,
            model: None,
            cost: Cost::default(),
            parent: None,
            created_ms: now_millis(),
            transport: "mock".to_string(),
            status_note: None,
            repo_root: None,
            context: None,
            native_id: None,
            permission: Default::default(),
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
        },
    );
    inner.sessions.insert(
        id.to_string(),
        SessionEntry {
            ctl,
            run: new_id("run"),
        },
    );
}

fn exhaust_session_quota(shared: &Arc<Shared>, agent: &str) {
    lock(&shared.inner).state.quotas.insert(
        agent.to_string(),
        Quota {
            agent: agent.to_string(),
            windows: vec![QuotaWindow {
                name: "5h".into(),
                used_percent: 100.0,
                resets_at_ms: None,
            }],
            reached: true,
            warning: false,
            updated_ms: now_millis(),
        },
    );
}

#[test]
fn quota_exhausted_idle_peer_is_queued_without_wakeup_and_warns() {
    let shared = test_shared();
    let dir = temp_cwd();
    let target = MockCtl::default();
    add_session(
        &shared,
        "ses_quota",
        "quota-peer",
        SessionStatus::Idle,
        target.as_ctl(),
        &dir,
    );
    exhaust_session_quota(&shared, AgentKind::OpenCode.id());
    let (tx, mut rx) = client_channel(None);

    shared.handle_bus_send(
        &tx,
        crate::bus::BusSendParams {
            from: Some("human".into()),
            to: Target::Direct("quota-peer".into()),
            kind: MsgKind::Chat,
            body: "queued".into(),
            reply_to: None,
            project: None,
        },
    );

    let Frame::Ok { note: Some(note) } = rx.next().expect("send response") else {
        panic!("expected OK note")
    };
    assert!(
        note.contains(crate::handlers::task::WARNING_PREFIX),
        "{note}"
    );
    assert!(
        target.inputs().is_empty(),
        "quota-exhausted peer must not be woken"
    );
    let inner = lock(&shared.inner);
    assert_eq!(inner.state.inbox_for("ses_quota", None).len(), 1);
    assert!(inner
        .state
        .messages
        .last()
        .is_some_and(|message| message.body == "queued"));
}

#[test]
fn mcp_peers_exposes_quota_and_unavailability() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_peerquota",
        "peer-quota",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    exhaust_session_quota(&shared, AgentKind::OpenCode.id());
    let state = lock(&shared.inner).state.clone();
    let peers = crate::mcp::call_tool_with(
        "ses_requester",
        "ertangle_peers",
        &serde_json::json!({}),
        |_| {
            Ok(Frame::Snapshot {
                state: Box::new(state.clone()),
            })
        },
    )
    .expect("peers call");
    let peer = peers["peers"]
        .as_array()
        .and_then(|peers| peers.iter().find(|peer| peer["id"] == "ses_peerquota"))
        .expect("peer JSON");
    assert_eq!(peer["quota_reached"], true);
    assert_eq!(peer["quota_used_percent"], 100.0);
    assert_eq!(peer["unavailable_reason"], "quota exhausted");
}

#[test]
fn quota_exhausted_direct_target_routes_to_usable_successor() {
    let shared = test_shared();
    let dir = temp_cwd();
    let original = MockCtl::default();
    let successor = MockCtl::default();
    add_session(
        &shared,
        "ses_oldquota",
        "quota-origin",
        SessionStatus::Idle,
        original.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_newquota",
        "quota-origin→new",
        SessionStatus::Idle,
        successor.as_ctl(),
        &dir,
    );
    exhaust_session_quota(&shared, AgentKind::OpenCode.id());
    // Both sessions use the same agent quota; make the successor usable with its own agent kind.
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("ses_newquota")
        .expect("successor")
        .kind = AgentKind::ClaudeCode;
    mark_handed_off(&shared, "ses_oldquota", "ses_newquota");

    let (_, notes) = shared
        .deliver_message_noted(
            Some("human".into()),
            Target::Direct("quota-origin".into()),
            MsgKind::Chat,
            "route".into(),
            None,
            None,
        )
        .expect("delivery");

    assert!(notes.iter().any(|note| note.contains("改投")), "{notes:?}");
    assert_eq!(successor.inputs().len(), 1);
    assert!(original.inputs().is_empty());
    let inner = lock(&shared.inner);
    assert_eq!(inner.state.inbox_for("ses_newquota", None).len(), 1);
    assert!(inner.state.inbox_for("ses_oldquota", None).is_empty());
}

#[test]
fn broadcast_wakes_idle_and_sleeping_recipients_only() {
    let shared = test_shared();
    let dir = temp_cwd();
    let sender = MockCtl::default();
    let idle = MockCtl::default();
    let sleeping = MockCtl::default();
    let busy = MockCtl::default();

    add_session(
        &shared,
        "ses_sender",
        "worker/sender",
        SessionStatus::Idle,
        sender.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_idle",
        "worker/idle",
        SessionStatus::Idle,
        idle.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_sleep",
        "worker/sleep",
        SessionStatus::Sleeping,
        sleeping.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_busy",
        "worker/busy",
        SessionStatus::Busy,
        busy.as_ctl(),
        &dir,
    );

    shared
        .deliver_message(
            Some("ses_sender".into()),
            Target::Broadcast,
            MsgKind::Chat,
            "請大家回報狀態".into(),
            None,
        )
        .expect("廣播應成功");

    assert!(sender.inputs().is_empty(), "發送者不該被自己喚醒");
    assert_eq!(idle.inputs().len(), 1, "idle 收件者應被喚醒");
    assert!(idle.inputs()[0].contains("請大家回報狀態"));
    assert_eq!(sleeping.inputs().len(), 1, "sleeping 收件者應被喚醒");
    assert_eq!(sleeping.wake_count(), 1, "sleeping 應先 SIGCONT 再送輸入");
    assert!(busy.inputs().is_empty(), "busy 收件者不該被打斷");
}

#[test]
fn artifact_broadcast_does_not_wake_anyone() {
    let shared = test_shared();
    let dir = temp_cwd();
    let idle = MockCtl::default();
    add_session(
        &shared,
        "ses_idle",
        "worker/idle",
        SessionStatus::Idle,
        idle.as_ctl(),
        &dir,
    );

    shared
        .deliver_message(
            Some("human".into()),
            Target::Broadcast,
            MsgKind::Artifact,
            "分享了一個檔案".into(),
            None,
        )
        .expect("artifact 廣播應成功");

    assert!(idle.inputs().is_empty(), "artifact 只進收件匣，不主動喚醒");
}

#[test]
fn direct_chat_wakes_idle_target() {
    let shared = test_shared();
    let dir = temp_cwd();
    let target = MockCtl::default();
    add_session(
        &shared,
        "ses_target",
        "worker/target",
        SessionStatus::Idle,
        target.as_ctl(),
        &dir,
    );

    shared
        .deliver_message(
            Some("human".into()),
            Target::Direct("worker/target".into()),
            MsgKind::Chat,
            "請看一下這則訊息".into(),
            None,
        )
        .expect("直接訊息應成功");

    assert_eq!(target.inputs().len(), 1, "直接訊息應喚醒 idle 對象");
}

fn mark_handed_off(shared: &Arc<Shared>, from: &str, to: &str) {
    shared.emit(Event::SessionExited {
        session: from.into(),
        code: None,
    });
    shared.emit(Event::SessionHandedOff {
        from: from.into(),
        to: to.into(),
    });
}

#[test]
fn direct_message_to_handed_off_session_goes_to_successor() {
    let shared = test_shared();
    let dir = temp_cwd();
    let old = MockCtl::default();
    let new = MockCtl::default();
    add_session(
        &shared,
        "ses_a",
        "t17",
        SessionStatus::Idle,
        old.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_b",
        "t17→claude",
        SessionStatus::Idle,
        new.as_ctl(),
        &dir,
    );
    mark_handed_off(&shared, "ses_a", "ses_b");

    let (_, notes) = shared
        .deliver_message_noted(
            Some("human".into()),
            Target::Direct("t17".into()),
            MsgKind::Chat,
            "提案".into(),
            None,
            None,
        )
        .unwrap();
    assert!(notes.iter().any(|n| n.contains("改投")), "{notes:?}");
    assert_eq!(new.inputs().len(), 1, "接手者應被喚醒");
    assert!(new.inputs()[0].contains("提案") && new.inputs()[0].contains("originally to t17"));
    assert!(old.inputs().is_empty());
    let inner = lock(&shared.inner);
    assert_eq!(inner.state.inbox_for("ses_b", None).len(), 1);
    assert!(
        inner.state.inbox_for("ses_a", None).is_empty(),
        "舊收件匣不該有新訊息"
    );
}

#[test]
fn direct_message_follows_handoff_chain() {
    let shared = test_shared();
    let dir = temp_cwd();
    let c = MockCtl::default();
    add_session(
        &shared,
        "ses_a",
        "t17",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_b",
        "t17→x",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_c",
        "t17→x→y",
        SessionStatus::Idle,
        c.as_ctl(),
        &dir,
    );
    mark_handed_off(&shared, "ses_a", "ses_b");
    mark_handed_off(&shared, "ses_b", "ses_c");

    shared
        .deliver_message(
            Some("human".into()),
            Target::Direct("ses_a".into()),
            MsgKind::Chat,
            "hi".into(),
            None,
        )
        .unwrap();
    assert_eq!(c.inputs().len(), 1);
}

#[test]
fn handoff_cycle_does_not_loop_and_warns_unreadable() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_a",
        "a",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_b",
        "b",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    mark_handed_off(&shared, "ses_a", "ses_b");
    mark_handed_off(&shared, "ses_b", "ses_a");
    let (_, notes) = shared
        .deliver_message_noted(
            Some("human".into()),
            Target::Direct("ses_a".into()),
            MsgKind::Chat,
            "hi".into(),
            None,
            None,
        )
        .unwrap();
    assert!(notes.iter().any(|n| n.contains("不會被讀取")), "{notes:?}");
}

#[test]
fn message_to_ended_session_without_successor_is_logged_with_warning() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_a",
        "a",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    shared.emit(Event::SessionExited {
        session: "ses_a".into(),
        code: None,
    });
    let (id, notes) = shared
        .deliver_message_noted(
            Some("human".into()),
            Target::Direct("a".into()),
            MsgKind::Chat,
            "hi".into(),
            None,
            None,
        )
        .unwrap();
    assert!(notes.iter().any(|n| n.contains("不會被讀取")), "{notes:?}");
    let inner = lock(&shared.inner);
    assert!(inner.state.messages.iter().any(|m| m.id == id));
}

#[test]
fn task_assignment_wakes_idle_assignee() {
    let shared = test_shared();
    let dir = temp_cwd();
    let assignee = MockCtl::default();
    add_session(
        &shared,
        "ses_assignee",
        "worker/assignee",
        SessionStatus::Idle,
        assignee.as_ctl(),
        &dir,
    );

    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "跑測試".into(),
            detail: "跑完整測試並回報".into(),
            assignee: Some("worker/assignee".into()),
            created_by: Some("human".into()),
            depends_on: vec![],
            project_root: None,
            contract: None,
        },
    );

    let inputs = assignee.inputs();
    assert_eq!(inputs.len(), 1, "指派任務應喚醒負責人");
    assert!(inputs[0].contains("task assigned"));
    assert!(inputs[0].contains("跑測試"));

    let inbox = shared
        .inner
        .lock()
        .unwrap()
        .state
        .inbox_for("ses_assignee", None);
    assert_eq!(inbox.len(), 1, "任務通知應進負責人的收件匣");
    assert_eq!(inbox[0].kind, MsgKind::Handoff);
}

// ---- T18: Task dependency unblocking ----

/// Creates a task and returns `(reply_frame, task_id)`. The task id is the most recently created one in state.
fn create_task(
    shared: &Arc<Shared>,
    title: &str,
    assignee: Option<&str>,
    depends_on: &[&str],
) -> (Frame, Option<String>) {
    let before: HashSet<String> = lock(&shared.inner).state.tasks.keys().cloned().collect();
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: title.into(),
            detail: String::new(),
            assignee: assignee.map(|a| a.to_string()),
            created_by: Some("human".into()),
            depends_on: depends_on.iter().map(|d| d.to_string()).collect(),
            project_root: None,
            contract: None,
        },
    );
    let frame = rx.rx.try_recv().expect("建立任務應有回覆");
    let id = lock(&shared.inner)
        .state
        .tasks
        .keys()
        .find(|k| !before.contains(*k))
        .cloned();
    (frame, id)
}

fn set_task_status(shared: &Arc<Shared>, id: &str, status: TaskStatus) {
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskUpdate {
            id: id.into(),
            status: Some(status),
            assignee: None,
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    );
}

fn task_status(shared: &Arc<Shared>, id: &str) -> TaskStatus {
    lock(&shared.inner).state.tasks[id].status
}

#[test]
fn task_with_unfinished_dependency_is_blocked_and_silent() {
    let shared = test_shared();
    let dir = temp_cwd();
    let worker = MockCtl::default();
    add_session(
        &shared,
        "ses_dep_w",
        "worker/dep",
        SessionStatus::Idle,
        worker.as_ctl(),
        &dir,
    );

    let (_, first) = create_task(&shared, "前置", None, &[]);
    let first = first.unwrap();
    let (frame, second) = create_task(&shared, "後續", Some("worker/dep"), &[&first]);
    let second = second.unwrap();

    assert_eq!(task_status(&shared, &second), TaskStatus::Blocked);
    assert!(worker.inputs().is_empty(), "相依性未完成時不該通知負責人");
    assert!(lock(&shared.inner)
        .state
        .inbox_for("ses_dep_w", None)
        .is_empty());
    let Frame::Ok { note: Some(note) } = frame else {
        panic!("應回 ok：{frame:?}");
    };
    assert!(note.contains(&first), "回覆要註明在等哪個任務：{note}");
}

#[test]
fn finishing_dependency_unblocks_and_wakes_assignee() {
    let shared = test_shared();
    let dir = temp_cwd();
    let first_owner = MockCtl::default();
    let worker = MockCtl::default();
    add_session(
        &shared,
        "ses_first",
        "worker/first",
        SessionStatus::Busy,
        first_owner.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_next",
        "worker/next",
        SessionStatus::Idle,
        worker.as_ctl(),
        &dir,
    );

    let (_, first) = create_task(&shared, "設計 API", Some("worker/first"), &[]);
    let first = first.unwrap();
    let (_, second) = create_task(&shared, "實作 client", Some("worker/next"), &[&first]);
    let second = second.unwrap();
    assert!(worker.inputs().is_empty());

    set_task_status(&shared, &first, TaskStatus::Doing);
    assert_eq!(task_status(&shared, &second), TaskStatus::Blocked);
    assert!(worker.inputs().is_empty(), "前置只是 doing，還不能解鎖");

    set_task_status(&shared, &first, TaskStatus::Done);
    assert_eq!(task_status(&shared, &second), TaskStatus::Todo);

    let inbox = lock(&shared.inner).state.inbox_for("ses_next", None);
    assert_eq!(inbox.len(), 1, "解鎖後剛好一則指派訊息");
    assert_eq!(inbox[0].kind, MsgKind::Handoff);
    assert!(inbox[0].body.contains("實作 client"));
    assert!(inbox[0].body.contains("設計 API"), "附上前置任務標題");
    assert!(
        inbox[0].body.contains("worker/first"),
        "附上前置負責人 label"
    );

    let inputs = worker.inputs();
    assert_eq!(inputs.len(), 1, "閒置中的負責人應被喚醒一次");
    assert!(inputs[0].contains("task assigned"));

    // Marking a prerequisite done again does not notify a second time.
    set_task_status(&shared, &first, TaskStatus::Done);
    assert_eq!(worker.inputs().len(), 1);
}

#[test]
fn two_dependencies_need_both_done() {
    let shared = test_shared();
    let dir = temp_cwd();
    let worker = MockCtl::default();
    add_session(
        &shared,
        "ses_two",
        "worker/two",
        SessionStatus::Idle,
        worker.as_ctl(),
        &dir,
    );
    let (_, a) = create_task(&shared, "A", None, &[]);
    let (_, b) = create_task(&shared, "B", None, &[]);
    let (a, b) = (a.unwrap(), b.unwrap());
    let (_, c) = create_task(&shared, "C", Some("worker/two"), &[&a, &b]);
    let c = c.unwrap();

    set_task_status(&shared, &a, TaskStatus::Done);
    assert_eq!(task_status(&shared, &c), TaskStatus::Blocked);
    assert!(worker.inputs().is_empty(), "只完成一個相依性不該解鎖");

    set_task_status(&shared, &b, TaskStatus::Done);
    assert_eq!(task_status(&shared, &c), TaskStatus::Todo);
    assert_eq!(worker.inputs().len(), 1);
}

#[test]
fn unknown_dependency_is_rejected() {
    let shared = test_shared();
    let (frame, id) = create_task(&shared, "孤兒", None, &["task_nope"]);
    assert!(
        matches!(&frame, Frame::Error { message, .. } if message.contains("task_nope")),
        "應回錯誤：{frame:?}"
    );
    assert!(id.is_none(), "不該建立任務");
}

#[test]
fn dependency_already_done_behaves_like_no_dependency() {
    let shared = test_shared();
    let dir = temp_cwd();
    let worker = MockCtl::default();
    add_session(
        &shared,
        "ses_ready",
        "worker/ready",
        SessionStatus::Idle,
        worker.as_ctl(),
        &dir,
    );
    let (_, a) = create_task(&shared, "A", None, &[]);
    let a = a.unwrap();
    set_task_status(&shared, &a, TaskStatus::Done);
    let (_, b) = create_task(&shared, "B", Some("worker/ready"), &[&a]);
    assert_eq!(task_status(&shared, &b.unwrap()), TaskStatus::Todo);
    assert_eq!(worker.inputs().len(), 1, "相依性都完成時立刻通知");
}

#[test]
fn reassigning_task_waiting_on_dependency_stays_silent() {
    let shared = test_shared();
    let dir = temp_cwd();
    let worker = MockCtl::default();
    add_session(
        &shared,
        "ses_late",
        "worker/late",
        SessionStatus::Idle,
        worker.as_ctl(),
        &dir,
    );
    let (_, a) = create_task(&shared, "A", None, &[]);
    let a = a.unwrap();
    let (_, b) = create_task(&shared, "B", None, &[&a]);
    let b = b.unwrap();

    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskUpdate {
            id: b.clone(),
            status: None,
            assignee: Some("worker/late".into()),
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    );
    assert!(worker.inputs().is_empty(), "還在等相依性，改派也先不通知");

    set_task_status(&shared, &a, TaskStatus::Done);
    assert_eq!(worker.inputs().len(), 1, "解鎖時通知後來指派的負責人");
}

#[test]
fn bus_guard_detects_loop_and_rate_limit() {
    let mut guard = BusGuard::default();
    let target = Target::Direct("ses_b".into());
    for i in 0..LOOP_REPEAT_CAP {
        assert!(
            guard
                .check("ses_a", &target, "ping", 1000 + i as u64)
                .is_ok(),
            "repeat {i} should pass"
        );
    }
    let err = guard
        .check("ses_a", &target, "ping", 2000)
        .unwrap_err()
        .to_string();
    assert!(err.contains("迴圈偵測"));

    let mut guard2 = BusGuard::default();
    for i in 0..PAIR_RATE_CAP_PER_MIN {
        assert!(guard2
            .check("ses_a", &target, &format!("msg-{i}"), 1000 + i as u64)
            .is_ok());
    }
    let err2 = guard2
        .check("ses_a", &target, "overflow", 2000)
        .unwrap_err()
        .to_string();
    assert!(err2.contains("速率限制"));
}

// ---- git helpers (T02/T03) ----

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn temp_repo(tag: &str) -> PathBuf {
    let d = ertangle_test_support::temp_dir(&format!("ertangle-git-{tag}"));
    git(&d, &["init", "-q", "-b", "main"]);
    git(&d, &["config", "commit.gpgsign", "false"]);
    git(&d, &["config", "user.email", "t@t"]);
    git(&d, &["config", "user.name", "t"]);
    fs::write(d.join("a.txt"), "base\n").unwrap();
    git(&d, &["add", "."]);
    git(&d, &["commit", "-qm", "init"]);
    d
}

fn wt_session(repo: &Path, id: &str) -> Session {
    let (dir, branch) = make_worktree(repo, id).unwrap();
    Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: id.into(),
        kind: AgentKind::ClaudeCode,
        label: format!("w/{id}"),
        cwd: dir.to_string_lossy().to_string(),
        branch: Some(branch),
        role: Role::Worker,
        status: SessionStatus::Exited,
        model: None,
        cost: Default::default(),
        parent: None,
        created_ms: now_millis(),
        transport: String::new(),
        status_note: None,
        repo_root: Some(repo.to_string_lossy().to_string()),
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    }
}

#[test]
fn merge_clean_succeeds_and_excludes_ertangle_dir() {
    let repo = temp_repo("m1");
    let s = wt_session(&repo, "s1");
    let wt = Path::new(&s.cwd);
    fs::write(wt.join("new.txt"), "x").unwrap();
    fs::create_dir_all(wt.join("sub.ertangle")).unwrap();
    fs::write(wt.join("sub.ertangle/f.txt"), "f").unwrap();
    fs::create_dir_all(wt.join(".ertangle/mailbox")).unwrap();
    fs::write(wt.join(".ertangle/mailbox/m"), "m").unwrap();
    merge_worktree(&repo, &s, false).unwrap();
    assert!(repo.join("new.txt").exists());
    assert!(repo.join("sub.ertangle/f.txt").exists());
    assert!(!repo.join(".ertangle/mailbox/m").exists());
    assert!(!has_uncommitted(&repo).unwrap());
}

#[test]
fn merge_dry_run_reports_files_and_preserves_workspace() {
    let repo = temp_repo("m_dry");
    let s = wt_session(&repo, "s_dry");
    let wt = Path::new(&s.cwd);
    fs::write(wt.join("dry_file.txt"), "content").unwrap();
    let res = merge_worktree(&repo, &s, true).unwrap();
    assert!(res.contains("[dry-run]"), "{res}");
    assert!(res.contains("dry_file.txt"), "{res}");
    assert!(res.contains("可快轉"), "{res}");
    // Main workspace should have no changes
    assert!(!repo.join("dry_file.txt").exists());
    // File in worktree is not yet committed
    assert!(has_uncommitted(wt).unwrap());
}

#[test]
fn merge_conflict_is_aborted() {
    let repo = temp_repo("m2");
    let s = wt_session(&repo, "s2");
    fs::write(Path::new(&s.cwd).join("a.txt"), "branch\n").unwrap();
    fs::write(repo.join("a.txt"), "main\n").unwrap();
    git(&repo, &["commit", "-qam", "main change"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let err = merge_worktree(&repo, &s, false).unwrap_err().to_string();
    assert!(err.contains("a.txt"), "{err}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert!(!repo.join(".git/MERGE_HEAD").exists());
    assert!(!has_uncommitted(&repo).unwrap());
}

/// Commits `content` to `file` in the worktree of a new worker.
fn worker_with_file(repo: &Path, id: &str, file: &str, content: &str) -> Session {
    let s = wt_session(repo, id);
    let wt = Path::new(&s.cwd);
    fs::write(wt.join(file), content).unwrap();
    git(wt, &["add", "-f", file]);
    git(wt, &["commit", "-qm", "worker change"]);
    s
}

/// Moves main forward so that a worker branch can no longer be fast-forwarded.
fn diverge(repo: &Path) {
    fs::write(repo.join("main.txt"), "main\n").unwrap();
    git(repo, &["add", "main.txt"]);
    git(repo, &["commit", "-qm", "main change"]);
}

fn merge_with(repo: &Path, s: &Session, strategy: MergeStrategy) -> anyhow::Result<String> {
    crate::git::merge_worktree_strategy(repo, s, strategy, false)
}

#[test]
fn merge_keeps_unrelated_local_changes() {
    use MergeStrategy::{Merge, Rebase, Squash};
    for (i, (strategy, diverged)) in [
        (Merge, false),
        (Merge, true),
        (Squash, false),
        (Squash, true),
        (Rebase, false),
        (Rebase, true),
    ]
    .into_iter()
    .enumerate()
    {
        let repo = temp_repo(&format!("m3-{i}"));
        let s = worker_with_file(&repo, &format!("s3-{i}"), "n.txt", "n\n");
        if diverged {
            diverge(&repo);
        }
        fs::write(repo.join("a.txt"), "dirty\n").unwrap();
        fs::write(repo.join("notes.txt"), "notes\n").unwrap();

        merge_with(&repo, &s, strategy).unwrap();

        assert_eq!(git(&repo, &["show", "HEAD:n.txt"]), "n", "case {i}");
        assert_eq!(git(&repo, &["show", "HEAD:a.txt"]), "base", "case {i}");
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "dirty\n");
        assert_eq!(
            fs::read_to_string(repo.join("notes.txt")).unwrap(),
            "notes\n"
        );
        let status = git(&repo, &["status", "--porcelain", "a.txt", "notes.txt"]);
        assert_eq!(status, "M a.txt\n?? notes.txt", "case {i}");
        assert_eq!(git(&repo, &["stash", "list"]), "");
    }
}

#[test]
fn merge_refuses_overlapping_local_changes_by_name() {
    use MergeStrategy::{Merge, Rebase, Squash};
    for (i, strategy) in [Merge, Squash, Rebase].into_iter().enumerate() {
        // Modified, untracked and ignored: git itself would overwrite the last one silently.
        for (file, ignored) in [("a.txt", false), ("new.txt", false), ("local.env", true)] {
            let repo = temp_repo(&format!("m3o-{i}-{ignored}"));
            fs::write(repo.join(".gitignore"), "*.env\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-qm", "ignore"]);
            let s = worker_with_file(&repo, "s3o", file, "worker\n");
            fs::write(repo.join(file), "mine\n").unwrap();
            let head = git(&repo, &["rev-parse", "HEAD"]);
            let branch_head = git(Path::new(&s.cwd), &["rev-parse", "HEAD"]);

            let err = merge_with(&repo, &s, strategy).unwrap_err().to_string();

            assert!(err.contains(file), "{err}");
            assert_eq!(fs::read_to_string(repo.join(file)).unwrap(), "mine\n");
            assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
            assert_eq!(git(Path::new(&s.cwd), &["rev-parse", "HEAD"]), branch_head);
        }
    }
}

#[test]
fn merge_checks_worker_changes_that_are_not_committed_yet() {
    let repo = temp_repo("m3p");
    let s = wt_session(&repo, "s3p");
    let wt = Path::new(&s.cwd);
    fs::write(wt.join("a.txt"), "worker\n").unwrap();
    fs::write(repo.join("a.txt"), "mine\n").unwrap();
    let err = merge_worktree(&repo, &s, false).unwrap_err().to_string();
    assert!(err.contains("a.txt"), "{err}");
    assert!(has_uncommitted(wt).unwrap(), "nothing is committed yet");
    assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "mine\n");
}

#[test]
fn merge_conflict_keeps_unrelated_local_changes() {
    use MergeStrategy::{Merge, Rebase, Squash};
    for (i, strategy) in [Merge, Squash, Rebase].into_iter().enumerate() {
        let repo = temp_repo(&format!("m3c-{i}"));
        fs::write(repo.join("b.txt"), "b\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "b"]);
        let s = worker_with_file(&repo, "s3c", "a.txt", "worker\n");
        fs::write(repo.join("a.txt"), "main\n").unwrap();
        git(&repo, &["commit", "-qam", "main change"]);
        fs::write(repo.join("b.txt"), "dirty\n").unwrap();
        let head = git(&repo, &["rev-parse", "HEAD"]);

        let err = merge_with(&repo, &s, strategy).unwrap_err().to_string();

        assert!(err.contains("a.txt"), "{err}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "main\n");
        assert_eq!(fs::read_to_string(repo.join("b.txt")).unwrap(), "dirty\n");
        assert_eq!(git(&repo, &["diff", "--name-only"]), "b.txt", "case {i}");
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
    }
}

#[test]
fn staged_local_changes_never_end_up_in_a_merge_commit() {
    let staged_repo = |tag: &str, diverged: bool| {
        let repo = temp_repo(tag);
        let s = worker_with_file(&repo, "s3s", "n.txt", "n\n");
        if diverged {
            diverge(&repo);
        }
        fs::write(repo.join("a.txt"), "staged\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        (repo, s)
    };
    for (tag, strategy, diverged) in [
        ("m3s-a", MergeStrategy::Squash, false),
        ("m3s-b", MergeStrategy::Merge, true),
    ] {
        let (repo, s) = staged_repo(tag, diverged);
        let err = merge_with(&repo, &s, strategy).unwrap_err().to_string();
        assert!(err.contains("a.txt"), "{err}");
        assert!(!repo.join("n.txt").exists());
    }
    for (tag, strategy, diverged) in [
        ("m3s-c", MergeStrategy::Merge, false),
        ("m3s-d", MergeStrategy::Rebase, true),
    ] {
        let (repo, s) = staged_repo(tag, diverged);
        merge_with(&repo, &s, strategy).unwrap();
        assert!(repo.join("n.txt").exists());
        assert_eq!(git(&repo, &["show", "HEAD:a.txt"]), "base");
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "a.txt");
    }
}

#[test]
fn merge_of_a_fetched_branch_follows_the_same_rules() {
    use MergeStrategy::{Merge, Rebase, Squash};
    let merge = |repo: &Path, s: &Session, strategy| {
        let branch = s.branch.as_deref().unwrap();
        crate::xhost_spawn::merge_fetched_ref(repo, branch, "w", strategy, false)
    };
    for (i, strategy) in [Merge, Squash, Rebase].into_iter().enumerate() {
        let repo = temp_repo(&format!("m3f-{i}"));
        let s = worker_with_file(&repo, "s3f", "n.txt", "n\n");
        diverge(&repo);
        let head = git(&repo, &["rev-parse", "HEAD"]);

        fs::write(repo.join("n.txt"), "mine\n").unwrap();
        let err = merge(&repo, &s, strategy).unwrap_err().to_string();
        assert!(err.contains("n.txt"), "{err}");
        assert_eq!(fs::read_to_string(repo.join("n.txt")).unwrap(), "mine\n");
        fs::remove_file(repo.join("n.txt")).unwrap();

        fs::write(repo.join("a.txt"), "dirty\n").unwrap();
        git(&repo, &["add", "a.txt"]);
        let err = merge(&repo, &s, strategy).unwrap_err().to_string();
        assert!(err.contains("a.txt"), "{err}");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);

        git(&repo, &["reset", "-q"]);
        merge(&repo, &s, strategy).unwrap();
        assert_eq!(git(&repo, &["show", "HEAD:n.txt"]), "n");
        assert_eq!(git(&repo, &["show", "HEAD:a.txt"]), "base");
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "dirty\n");
    }
}

#[test]
fn merge_targets_each_sessions_own_repo() {
    let r1 = temp_repo("m4a");
    let r2 = temp_repo("m4b");
    let s1 = wt_session(&r1, "s4a");
    let s2 = wt_session(&r2, "s4b");
    fs::write(Path::new(&s1.cwd).join("one.txt"), "1").unwrap();
    fs::write(Path::new(&s2.cwd).join("two.txt"), "2").unwrap();
    merge_worktree(&session_repo(&r1, &s1), &s1, false).unwrap();
    merge_worktree(&session_repo(&r1, &s2), &s2, false).unwrap();
    assert!(r1.join("one.txt").exists() && !r1.join("two.txt").exists());
    assert!(r2.join("two.txt").exists() && !r2.join("one.txt").exists());
}

#[test]
fn auto_commit_worktree_rejects_unresolved_conflict() {
    let repo = temp_repo("uu1");
    let s = wt_session(&repo, "s_uu");
    let wt = Path::new(&s.cwd);
    // Create a conflict (both branches modify the same line of the same file)
    fs::write(repo.join("file.txt"), "base\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-m", "base"]);
    git(&repo, &["branch", "feature_uu"]);
    git(&repo, &["checkout", "feature_uu"]);
    fs::write(repo.join("file.txt"), "from feature\n").unwrap();
    git(&repo, &["commit", "-am", "feature change"]);
    git(&repo, &["checkout", "main"]);
    fs::write(wt.join("file.txt"), "from worktree\n").unwrap();
    git(wt, &["add", "file.txt"]);
    git(wt, &["commit", "-m", "worktree change"]);
    // Attempt merge of feature_uu in worktree to produce conflict markers
    let _ = Command::new("git")
        .current_dir(wt)
        .args(["merge", "--no-commit", "feature_uu"])
        .output();
    // Verify working tree has UU status
    let st = git_output(wt, &["status", "--porcelain"]).unwrap();
    let st_str = String::from_utf8_lossy(&st.stdout);
    assert!(st_str.contains("file.txt"));
    // `auto_commit_worktree` should refuse to commit
    let res = auto_commit_worktree(wt, "test_worker");
    assert!(res.is_err());
    let err = res.unwrap_err().to_string();
    assert!(err.contains("未解決的合併衝突標記"), "{err}");
}

#[test]
fn merge_resolve_loop_delegates_to_session() {
    let repo = temp_repo("resolve_loop");
    let sa = wt_session(&repo, "sa");
    let sb = wt_session(&repo, "sb");
    let wta = Path::new(&sa.cwd);
    let wtb = Path::new(&sb.cwd);

    fs::write(wta.join("conflict.txt"), "branch A change\n").unwrap();
    fs::write(wtb.join("conflict.txt"), "branch B change\n").unwrap();

    // Merge A first
    merge_worktree(&repo, &sa, false).unwrap();
    assert!(repo.join("conflict.txt").exists());
    assert_eq!(
        fs::read_to_string(repo.join("conflict.txt")).unwrap(),
        "branch A change\n"
    );

    let shared = test_shared();
    let b_ctl = MockCtl::default();
    {
        let mut inner = shared.inner.lock().unwrap();
        inner.state.sessions.insert(sb.id.clone(), sb.clone());
        inner.sessions.insert(
            sb.id.clone(),
            SessionEntry {
                ctl: b_ctl.as_ctl(),
                run: new_id("run"),
            },
        );
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::WorktreeMerge {
            session: sb.id.clone(),
            dry_run: false,
            resolve: true,
            auto_resolve: false,
            requester: None,
            strategy: Some(ertangle_protocol::MergeStrategy::Merge),
        },
    );

    let frame = rx.rx.recv().unwrap();
    match frame {
        Frame::Ok { note: Some(n) } => {
            assert!(n.contains("委派") || n.contains("conflict.txt"), "{n}");
        }
        other => panic!("預期 Frame::Ok(note)，得到 {other:?}"),
    }

    // Verify main workspace (main) remains clean with no MERGE_HEAD
    assert!(!repo.join(".git/MERGE_HEAD").exists());
    assert!(!has_uncommitted(&repo).unwrap());

    // Verify B's worktree contains the conflicted file (with conflict markers)
    let content_b = fs::read_to_string(wtb.join("conflict.txt")).unwrap();
    assert!(
        content_b.contains("<<<<<<<"),
        "B 工作區應含衝突標記：{content_b}"
    );

    // Verify session B received the conflict-resolution prompt containing the conflicted file list
    let inputs = b_ctl.inputs();
    assert!(!inputs.is_empty(), "B session 應收到 prompt");
    assert!(
        inputs.iter().any(|i| i.contains("conflict.txt")),
        "Prompt 應包含衝突檔案 conflict.txt：{:?}",
        inputs
    );
}

/// Two workers diverge from a base holding `file`; the first is merged into main.
fn diverged(tag: &str, file: &str, base: &str, a: &str, b: &str) -> (PathBuf, Session) {
    let repo = temp_repo(tag);
    fs::write(repo.join(file), base).unwrap();
    fs::write(
        repo.join(".gitattributes"),
        include_str!("../../../.gitattributes"),
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "add file"]);
    let sa = wt_session(&repo, "s_first");
    let mut sb = wt_session(&repo, "s_second");
    sb.native_id = None;
    fs::write(Path::new(&sa.cwd).join(file), a).unwrap();
    fs::write(Path::new(&sb.cwd).join(file), b).unwrap();
    merge_worktree(&repo, &sa, false).unwrap();
    (repo, sb)
}

/// Sends an MCP-style merge of `s` on behalf of `ses_boss`.
fn agent_merge(s: &Session, ctl: Option<&MockCtl>) -> Frame {
    let shared = test_shared();
    {
        let mut inner = shared.inner.lock().unwrap();
        inner.state.sessions.insert(s.id.clone(), s.clone());
        if let Some(ctl) = ctl {
            let entry = SessionEntry {
                ctl: ctl.as_ctl(),
                run: new_id("run"),
            };
            inner.sessions.insert(s.id.clone(), entry);
        }
    }
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::WorktreeMerge {
            session: s.id.clone(),
            dry_run: false,
            resolve: false,
            auto_resolve: true,
            requester: Some("ses_boss".into()),
            strategy: None,
        },
    );
    rx.rx.recv().unwrap()
}

#[test]
fn changelog_appends_union_merge_cleanly() {
    let (repo, s) = diverged(
        "union",
        "CHANGELOG.md",
        "# Log\n- old\n",
        "# Log\n- old\n- a\n",
        "# Log\n- old\n- b\n",
    );
    merge_worktree(&repo, &s, false).unwrap();
    assert_eq!(
        fs::read_to_string(repo.join("CHANGELOG.md")).unwrap(),
        "# Log\n- old\n- a\n- b\n"
    );
}

#[test]
fn trivial_conflicts_auto_resolve_and_merge_completes() {
    for (file, base, a, b, want) in [
        ("list.txt", "x\n", "x\na\n", "x\nb\n", "x\nb\na\n"),
        (
            "table.md",
            "| T1 | one |\n| T2 | two |\n",
            "| T1 | one (已完成) |\n| T2 | two |\n",
            "| T1 | one |\n| T2 | two (已完成) |\n",
            "| T1 | one (已完成) |\n| T2 | two (已完成) |\n",
        ),
    ] {
        let (repo, s) = diverged("trivial", file, base, a, b);
        match agent_merge(&s, None) {
            Frame::Ok { .. } => {}
            other => panic!("expected Ok, got {other:?}"),
        }
        let got = fs::read_to_string(repo.join(file)).unwrap();
        // The retried merge keeps the resolved order: the second worker's side first.
        assert_eq!(got, want);
        assert!(!has_uncommitted(&repo).unwrap());
    }
}

#[test]
fn real_conflict_is_handed_off_with_requester() {
    let (repo, s) = diverged("handoff", "a.txt", "base\n", "first\n", "second\n");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let ctl = MockCtl::default();
    match agent_merge(&s, Some(&ctl)) {
        Frame::Ok { note: Some(n) } => assert!(n.contains("TASK_DONE"), "{n}"),
        other => panic!("expected Ok, got {other:?}"),
    }
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    let content = fs::read_to_string(Path::new(&s.cwd).join("a.txt")).unwrap();
    assert!(content.contains("<<<<<<<"), "{content}");
    let inputs = ctl.inputs();
    assert!(
        inputs
            .iter()
            .any(|i| i.contains("ses_boss") && i.contains("conflicts resolved")),
        "{inputs:?}"
    );
}

#[test]
fn exited_unresumable_worker_gets_agent_worded_error() {
    let (_repo, s) = diverged("dead", "a.txt", "base\n", "first\n", "second\n");
    match agent_merge(&s, None) {
        Frame::Error { message } => {
            assert!(
                message.contains("a.txt") && message.contains(&s.cwd),
                "{message}"
            );
            assert!(!message.contains(":merge"), "{message}");
        }
        other => panic!("expected Error, got {other:?}"),
    }
    // The worktree is left untouched.
    assert!(!has_uncommitted(Path::new(&s.cwd)).unwrap());
}

#[test]
fn auto_resolve_conflicts_defaults_to_true() {
    assert!(crate::config::Config::default()
        .git
        .auto_resolve_conflicts());
    let off: crate::config::Config =
        toml::from_str("[git]\nauto_resolve_conflicts = false\n").unwrap();
    assert!(!off.git.auto_resolve_conflicts());
}

#[test]
fn pre_merge_command_blocks_and_allows_merge() {
    let repo = temp_repo("pmc");
    let s = wt_session(&repo, "s_pmc");
    let wt = Path::new(&s.cwd);
    fs::write(wt.join("hello.txt"), "world\n").unwrap();

    // 1. Set pre_merge_command = "false"
    let err = merge_worktree_with(&repo, &s, false, Some("false"))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("合併前驗證指令失敗") || err.contains("false"),
        "{err}"
    );
    assert!(
        !repo.join("hello.txt").exists(),
        "驗證失敗時主工作區不應被修改"
    );

    // 2. Set pre_merge_command = "true"
    let res = merge_worktree_with(&repo, &s, false, Some("true")).unwrap();
    assert!(repo.join("hello.txt").exists(), "驗證成功時應正常合併");
    assert!(res.contains("已將"), "{res}");
}

#[test]
fn merge_squash_happy_path() {
    let repo = temp_repo("sq_happy");
    let s = wt_session(&repo, "s_sq");
    let wt = Path::new(&s.cwd);
    fs::write(wt.join("sq1.txt"), "part 1\n").unwrap();
    git(wt, &["add", "sq1.txt"]);
    git(wt, &["commit", "-m", "first wt commit"]);
    fs::write(wt.join("sq2.txt"), "part 2\n").unwrap();
    git(wt, &["add", "sq2.txt"]);
    git(wt, &["commit", "-m", "second wt commit"]);

    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let res = merge_worktree_strategy(&repo, &s, ertangle_protocol::MergeStrategy::Squash, false)
        .unwrap();
    assert!(res.contains("已將"), "{res}");
    assert!(repo.join("sq1.txt").exists());
    assert!(repo.join("sq2.txt").exists());

    // Verify only a single squash commit was created, in conventional commit format
    let log = git(&repo, &["log", "-n", "1", "--format=%s"]);
    assert_eq!(
        log,
        format!(
            "chore(worktree): squash merge {}",
            s.branch.as_deref().unwrap()
        )
    );
    let parent_count = git(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parents: Vec<&str> = parent_count.split_whitespace().collect();
    assert_eq!(parents.len(), 2);
    assert_eq!(parents[1], head_before);

    // Verify second squash call reports already up-to-date without error
    let res2 = merge_worktree_strategy(&repo, &s, ertangle_protocol::MergeStrategy::Squash, false)
        .unwrap();
    assert!(res2.contains("已是最新狀態"), "{res2}");
}

#[test]
fn merge_rebase_happy_path() {
    let repo = temp_repo("rb_happy");
    let s = wt_session(&repo, "s_rb");
    let wt = Path::new(&s.cwd);

    // Advance main branch by one commit
    fs::write(repo.join("main_adv.txt"), "main branch advancement\n").unwrap();
    git(&repo, &["add", "main_adv.txt"]);
    git(&repo, &["commit", "-m", "advance main"]);
    let main_head = git(&repo, &["rev-parse", "HEAD"]);

    // Add a new file on the worktree branch
    fs::write(wt.join("rb_feat.txt"), "rebased feature\n").unwrap();
    git(wt, &["add", "rb_feat.txt"]);
    git(wt, &["commit", "-m", "feature commit"]);

    let res = merge_worktree_strategy(&repo, &s, ertangle_protocol::MergeStrategy::Rebase, false)
        .unwrap();
    assert!(res.contains("已將"), "{res}");
    assert!(repo.join("main_adv.txt").exists());
    assert!(repo.join("rb_feat.txt").exists());

    // Verify main branch fast-forwarded into a linear history (latest commit's parent is main_head)
    let parent = git(&repo, &["rev-parse", "HEAD~1"]);
    assert_eq!(parent, main_head);
    assert!(!has_uncommitted(&repo).unwrap());
}

#[test]
fn rebase_conflict_is_aborted() {
    let repo = temp_repo("rb_conflict");
    let s = wt_session(&repo, "s_rb_c");
    let wt = Path::new(&s.cwd);

    fs::write(wt.join("a.txt"), "branch change\n").unwrap();
    fs::write(repo.join("a.txt"), "main conflict change\n").unwrap();
    git(&repo, &["commit", "-qam", "main conflict commit"]);

    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let res = merge_worktree_strategy(&repo, &s, ertangle_protocol::MergeStrategy::Rebase, false);
    assert!(res.is_err());
    let err = res.unwrap_err();
    let err_str = err.to_string();
    assert!(err_str.contains("a.txt"), "{err_str}");
    assert!(err.downcast_ref::<MergeConflict>().is_some());

    // Verify both main branch and worktree are cleanly restored with no leftover rebase state
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert!(!repo.join(".git/rebase-merge").exists());
    assert!(!wt.join(".git/rebase-merge").exists());
    assert!(!has_uncommitted(&repo).unwrap());
}

#[test]
fn merge_rebase_resolve_loop_delegates_to_session() {
    let repo = temp_repo("rb_resolve");
    let sa = wt_session(&repo, "sa_r");
    let sb = wt_session(&repo, "sb_r");
    let wta = Path::new(&sa.cwd);
    let wtb = Path::new(&sb.cwd);

    fs::write(wta.join("conflict.txt"), "branch A change\n").unwrap();
    fs::write(wtb.join("conflict.txt"), "branch B change\n").unwrap();

    // Merge A first
    merge_worktree(&repo, &sa, false).unwrap();

    let shared = test_shared();
    let b_ctl = MockCtl::default();
    {
        let mut inner = shared.inner.lock().unwrap();
        inner.state.sessions.insert(sb.id.clone(), sb.clone());
        inner.sessions.insert(
            sb.id.clone(),
            SessionEntry {
                ctl: b_ctl.as_ctl(),
                run: new_id("run"),
            },
        );
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::WorktreeMerge {
            session: sb.id.clone(),
            dry_run: false,
            resolve: true,
            auto_resolve: false,
            requester: None,
            strategy: Some(ertangle_protocol::MergeStrategy::Rebase),
        },
    );

    let frame = rx.rx.recv().unwrap();
    match frame {
        Frame::Ok { note: Some(n) } => {
            assert!(n.contains("委派") || n.contains("conflict.txt"), "{n}");
        }
        other => panic!("預期 Frame::Ok(note)，得到 {other:?}"),
    }

    // Verify B's worktree contains conflict markers
    let content_b = fs::read_to_string(wtb.join("conflict.txt")).unwrap();
    assert!(
        content_b.contains("<<<<<<<"),
        "B 工作區應含衝突標記：{content_b}"
    );

    // Verify session B received a strategy-aware prompt including `rebase --continue`
    let inputs = b_ctl.inputs();
    assert!(!inputs.is_empty(), "B session 應收到 prompt");
    assert!(
        inputs.iter().any(|i| i.contains("rebase --continue")),
        "Prompt 應指引執行 git rebase --continue：{:?}",
        inputs
    );
}

#[test]
fn worktree_merge_respects_project_config_rebase_strategy() {
    let repo = temp_repo("wt_proj_rebase");
    fs::create_dir_all(repo.join(".ertangle")).unwrap();
    fs::write(
        repo.join(".ertangle/config.toml"),
        "[git]\nmerge_strategy = \"rebase\"\n",
    )
    .unwrap();
    git(&repo, &["add", ".ertangle/config.toml"]);
    git(&repo, &["commit", "-m", "add project config"]);

    let s = wt_session(&repo, "s_proj_rb");
    let wt = Path::new(&s.cwd);

    // Advance main branch by one commit so default merge strategy would create a merge commit
    fs::write(repo.join("main_adv.txt"), "main branch advancement\n").unwrap();
    git(&repo, &["add", "main_adv.txt"]);
    git(&repo, &["commit", "-m", "advance main"]);
    let main_head = git(&repo, &["rev-parse", "HEAD"]);

    // Add a new file on the worktree branch
    fs::write(wt.join("proj_rb.txt"), "project rebase feature\n").unwrap();
    git(wt, &["add", "proj_rb.txt"]);
    git(wt, &["commit", "-m", "feature commit"]);

    let shared = test_shared();
    let ctl = MockCtl::default();
    {
        let mut inner = shared.inner.lock().unwrap();
        inner.state.sessions.insert(s.id.clone(), s.clone());
        inner.sessions.insert(
            s.id.clone(),
            SessionEntry {
                ctl: ctl.as_ctl(),
                run: new_id("run"),
            },
        );
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::WorktreeMerge {
            session: s.id.clone(),
            dry_run: false,
            resolve: false,
            auto_resolve: false,
            requester: None,
            strategy: None,
        },
    );

    match rx.rx.recv().unwrap() {
        Frame::Ok { .. } => {}
        other => panic!("預期 Frame::Ok，得到 {other:?}"),
    }

    // Verify project-configured rebase strategy applied: linear history, no merge commit
    let parents_line = git(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
    let parts: Vec<&str> = parents_line.split_whitespace().collect();
    assert_eq!(parts.len(), 2, "不應產生 merge commit：{parents_line}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD~1"]), main_head);
    assert!(repo.join("proj_rb.txt").exists());
    assert!(lock(&shared.inner)
        .state
        .sessions
        .get(&s.id)
        .is_none_or(|s| s.merged_tip.is_some()));
}

#[test]
fn a_merged_mark_is_withdrawn_only_by_new_work() {
    let repo = temp_repo("wt_merged_mark");
    let mut s = wt_session(&repo, "s_merged_mark");
    let wt = PathBuf::from(&s.cwd);
    let shared = test_shared();
    let mark = |tip: String| {
        shared.emit(Event::SessionMerged {
            session: "s_merged_mark".into(),
            tip: Some(tip),
        });
    };
    let is_merged_after_check = || {
        shared.withdraw_stale_merge("s_merged_mark");
        lock(&shared.inner).state.sessions["s_merged_mark"]
            .merged_tip
            .is_some()
    };
    s.id = "s_merged_mark".into();
    lock(&shared.inner).state.sessions.insert(s.id.clone(), s);

    mark(git(&wt, &["rev-parse", "HEAD"]));
    assert!(is_merged_after_check(), "a turn without changes");

    fs::write(wt.join("more.txt"), "more\n").unwrap();
    assert!(!is_merged_after_check(), "uncommitted changes");

    mark(git(&wt, &["rev-parse", "HEAD"]));
    git(&wt, &["add", "more.txt"]);
    git(&wt, &["commit", "-m", "more"]);
    assert!(!is_merged_after_check(), "a new commit");
}

#[test]
fn task_review_status_notifies_and_wakes_reviewer() {
    let shared = test_shared();
    let dir = temp_cwd();
    let worker_ctl = MockCtl::default();
    let reviewer_ctl = MockCtl::default();

    add_session(
        &shared,
        "worker_ses",
        "worker-1",
        SessionStatus::Idle,
        worker_ctl.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "reviewer_ses",
        "reviewer-1",
        SessionStatus::Sleeping,
        reviewer_ctl.as_ctl(),
        &dir,
    );

    // Configure role and branch
    {
        let mut inner = shared.inner.lock().unwrap();
        if let Some(w) = inner.state.sessions.get_mut("worker_ses") {
            w.role = Role::Worker;
            w.branch = Some("ertangle/worker_ses".to_string());
        }
        if let Some(r) = inner.state.sessions.get_mut("reviewer_ses") {
            r.role = Role::Reviewer;
        }
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "實作重要功能".to_string(),
            detail: "詳細內容".to_string(),
            assignee: Some("worker_ses".to_string()),
            created_by: None,
            depends_on: Vec::new(),
            project_root: None,
            contract: None,
        },
    );
    let _ = rx.rx.recv().unwrap();

    let task_id = {
        let inner = shared.inner.lock().unwrap();
        inner.state.tasks.values().next().unwrap().id.clone()
    };

    // Update task status to Review
    shared.handle(
        &tx,
        Request::TaskUpdate {
            id: task_id.clone(),
            status: Some(TaskStatus::Review),
            assignee: None,
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    );
    let _ = rx.rx.recv().unwrap();

    // Verify Reviewer is woken or receives a message
    let msgs = {
        let inner = shared.inner.lock().unwrap();
        inner.state.inbox_for("reviewer_ses", None)
    };
    assert!(!msgs.is_empty(), "Reviewer 應收到通知訊息");
    let msg = &msgs[0];
    assert_eq!(msg.kind, MsgKind::Handoff);
    assert!(
        msg.body.contains(&task_id),
        "通知應包含任務 ID：{}",
        msg.body
    );
    assert!(
        msg.body.contains("worker-1"),
        "通知應包含負責 Worker：{}",
        msg.body
    );
    assert!(
        msg.body.contains("review"),
        "通知應包含 review 狀態：{}",
        msg.body
    );
    assert!(reviewer_ctl.wake_count() > 0, "休眠中的 Reviewer 應被喚醒");
    let inputs = reviewer_ctl.inputs();
    assert!(
        inputs.iter().any(|i| i.contains(&task_id)),
        "Reviewer 應收到包含任務 ID 的 nudge 輸入：{:?}",
        inputs
    );
}

#[test]
fn gc_protects_unmerged_and_dirty() {
    let repo = temp_repo("g1");
    // Already merged and clean
    let merged = wt_session(&repo, "gm");
    assert!(gc_block_reason(&repo, &merged).is_none());
    remove_worktree(&repo, &merged, false).unwrap();
    assert!(!Path::new(&merged.cwd).exists());
    // Unmerged commits
    let unmerged = wt_session(&repo, "gu");
    let wt = Path::new(&unmerged.cwd);
    fs::write(wt.join("u.txt"), "u").unwrap();
    git(wt, &["add", "u.txt"]);
    git(wt, &["commit", "-qm", "u"]);
    assert!(gc_block_reason(&repo, &unmerged)
        .unwrap()
        .contains("未合併"));
    assert!(remove_worktree(&repo, &unmerged, false).is_err());
    // Uncommitted changes
    let dirty = wt_session(&repo, "gd");
    fs::write(Path::new(&dirty.cwd).join("d.txt"), "d").unwrap();
    assert!(gc_block_reason(&repo, &dirty)
        .unwrap()
        .contains("未 commit"));
    // `force` removes everything
    remove_worktree(&repo, &unmerged, true).unwrap();
    remove_worktree(&repo, &dirty, true).unwrap();
    assert!(!Path::new(&unmerged.cwd).exists() && !Path::new(&dirty.cwd).exists());
}

#[test]
fn ertangle_status_line_matches_only_ertangle_dir() {
    assert!(is_ertangle_status_line("?? .ertangle/wt/x"));
    assert!(!is_ertangle_status_line("?? sub.ertangle/f"));
    assert!(!is_ertangle_status_line(" M src/.ertangle/f"));
}

// ---- Restart restore (T01) ----

pub(crate) fn restart_session(id: &str, status: SessionStatus) -> Session {
    Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: id.into(),
        kind: AgentKind::ClaudeCode,
        label: id.into(),
        cwd: "/tmp".into(),
        branch: None,
        role: Role::Worker,
        status,
        model: None,
        cost: Default::default(),
        parent: None,
        created_ms: now_millis(),
        transport: String::new(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    }
}

#[test]
fn restart_restores_state_and_continues_seq() {
    let log = ertangle_test_support::temp_dir("ertangle-log").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    first.emit(Event::SessionStarted {
        session: restart_session("ses-live", SessionStatus::Idle),
    });
    first.emit(Event::SessionStarted {
        session: restart_session("ses-done", SessionStatus::Exited),
    });
    let n = first.inner.lock().unwrap().seq;
    first.flush_log();
    drop(first);

    let second =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let inner = second.inner.lock().unwrap();
    assert!(inner.state.sessions.contains_key("ses-live"));
    assert!(inner.state.sessions.contains_key("ses-done"));
    // Previously live session was converged to exited (one extra event).
    assert!(!inner.state.sessions["ses-live"].status.is_live());
    assert_eq!(inner.seq, n + 1);
    drop(inner);
    second.emit(Event::SessionStatus {
        session: "ses-done".into(),
        status: SessionStatus::Exited,
    });
    second.flush_log();
    drop(second);

    let (_, recs) = replay_log(&log).unwrap();
    assert!(recs.windows(2).all(|w| w[1].seq == w[0].seq + 1));
    assert_eq!(recs.len() as u64, n + 2);
}

#[test]
fn a_turn_cut_by_a_restart_has_no_duration() {
    let log = ertangle_test_support::temp_dir("ertangle-turn-lost").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    first.emit(Event::SessionStarted {
        session: restart_session("ses-busy", SessionStatus::Idle),
    });
    first.emit(Event::UserPrompt {
        session: "ses-busy".into(),
        text: "long job".into(),
        from: None,
        pending: false,
        sent_ms: None,
        shell: false,
    });
    first.emit(Event::SessionStatus {
        session: "ses-busy".into(),
        status: SessionStatus::Busy,
    });
    first.flush_log();
    drop(first);

    let second =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let inner = lock(&second.inner);
    let entry = inner.state.prompt_logs["ses-busy"].entries.back().unwrap();
    assert_eq!(entry.took_ms, None);
    assert!(inner.state.prompt_logs["ses-busy"].open.is_none());
}

#[test]
fn a_record_written_after_a_partial_line_is_not_glued_to_it() {
    isolate_global_config();
    for tail in ["{\"seq\":9,\"ts\":1,\"ev", "{\"seq\":9\0\0\0\0", "\0\0\0\0"] {
        let dir = temp_cwd();
        let log = dir.join("events.jsonl");
        std::fs::write(&log, tail).unwrap();
        let shared =
            Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
        shared.emit(out_event(1));
        shared.flush_log();
        let (_, records) = replay_log(&log).unwrap();
        assert_eq!(records.len(), 1, "{tail:?}");
    }
}

#[test]
fn records_already_glued_behind_nul_bytes_are_recovered() {
    let dir = temp_cwd();
    let log = dir.join("events.jsonl");
    let record = serde_json::to_string(&Record {
        seq: 1,
        ts: 1,
        event: out_event(1),
    })
    .unwrap();
    std::fs::write(&log, format!("\0\0\0{record}\n\0\0\n")).unwrap();
    assert_eq!(replay_log(&log).unwrap().1.len(), 1);
    let (_, backlog, seq) = replay_log_bounded(&log, BACKLOG_CAP).unwrap();
    assert_eq!((backlog.len(), seq), (1, 1));
}

#[test]
fn a_partial_line_that_cannot_be_ended_is_an_error() {
    // A cursor over a full fixed buffer reads the last byte but has no room for the newline.
    let mut full = *b"{\"seq\":1";
    let len = full.len() as u64;
    let mut file = std::io::Cursor::new(&mut full[..]);
    assert!(crate::logwriter::end_partial_line(&mut file, len).is_err());

    let mut ended = std::io::Cursor::new(b"{}\n".to_vec());
    assert_eq!(
        crate::logwriter::end_partial_line(&mut ended, 3).unwrap(),
        3
    );
}

// ---- Resume (T14) ----

#[test]
fn native_id_survives_flush_and_replay_and_restart_leaves_resume_hint() {
    let log = ertangle_test_support::temp_dir("ertangle-native").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    for id in ["ses-with-id", "ses-no-id"] {
        first.emit(Event::SessionStarted {
            session: restart_session(id, SessionStatus::Idle),
        });
    }
    // Go through the adapter event path to verify ingest handles it.
    first.ingest(
        &"ses-with-id".to_string(),
        AgentEvent::NativeId("nat-1".into()),
    );
    assert_eq!(
        lock(&first.inner).state.sessions["ses-with-id"]
            .native_id
            .as_deref(),
        Some("nat-1")
    );
    first.flush_log();
    drop(first);

    let (state, _) = replay_log(&log).unwrap();
    assert_eq!(
        state.sessions["ses-with-id"].native_id.as_deref(),
        Some("nat-1")
    );

    // Daemon restart: the idle one with a native id sleeps; the one that cannot resume fails.
    let second =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let inner = lock(&second.inner);
    let with = &inner.state.sessions["ses-with-id"];
    assert_eq!(with.status, SessionStatus::Sleeping);
    assert_eq!(with.native_id.as_deref(), Some("nat-1"));
    assert_eq!(with.status_note, None);
    let without = &inner.state.sessions["ses-no-id"];
    assert_eq!(without.status, SessionStatus::Failed);
    assert_eq!(without.status_note, None);
    assert!(inner.sessions.is_empty(), "不該自動啟動任何處理程序");
}

#[test]
fn resume_rejects_live_missing_and_idless_sessions_without_changing_state() {
    let shared = test_shared();
    let mut live = restart_session("ses-live", SessionStatus::Idle);
    live.native_id = Some("nat-live".into());
    shared.emit(Event::SessionStarted { session: live });
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-noid", SessionStatus::Exited),
    });
    let before = lock(&shared.inner).state.sessions.clone();
    let seq = lock(&shared.inner).seq;

    let (tx, rx) = client_channel(None);
    for id in ["ses-live", "ses-noid", "ses-missing"] {
        shared.handle(
            &tx,
            Request::Resume {
                session: id.into(),
                prompt: Some("繼續".into()),
            },
        );
    }
    let errors: Vec<String> = rx
        .try_iter()
        .map(|f| match f {
            Frame::Error { message } => message,
            other => panic!("應回錯誤，得到 {other:?}"),
        })
        .collect();
    assert_eq!(errors.len(), 3);
    assert!(errors[0].contains("仍在執行"), "{}", errors[0]);
    assert!(errors[1].contains("沒有可接續"), "{}", errors[1]);
    assert!(errors[2].contains("找不到"), "{}", errors[2]);

    let inner = lock(&shared.inner);
    assert_eq!(inner.seq, seq, "不該送出任何事件");
    assert!(inner.sessions.is_empty());
    for (id, s) in &before {
        let now = &inner.state.sessions[id];
        assert_eq!(now.status, s.status);
        assert_eq!(now.native_id, s.native_id);
    }
}

#[test]
fn prompt_to_ended_session_points_to_resume() {
    let shared = test_shared();
    let mut done = restart_session("ses-done", SessionStatus::Exited);
    done.native_id = Some("nat".into());
    shared.emit(Event::SessionStarted { session: done });
    let (tx, rx) = client_channel(None);
    for id in ["ses-done", "ses-nope"] {
        shared.handle(
            &tx,
            Request::Prompt {
                session: id.into(),
                text: "hi".into(),
                attachments: vec![],
                queue: false,
            },
        );
    }
    let msgs: Vec<String> = rx
        .try_iter()
        .filter_map(|f| match f {
            Frame::Error { message } => Some(message),
            _ => None,
        })
        .collect();
    assert!(msgs[0].contains(":resume"), "{}", msgs[0]);
    assert!(msgs[1].contains("找不到"), "{}", msgs[1]);
}

#[test]
fn hello_with_wrong_epoch_gets_snapshot() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-a", SessionStatus::Idle),
    });
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Hello {
            caps: Vec::new(),
            client: "t".into(),
            since: Some(1),
            token: None,
            epoch: Some("old".into()),
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(frames.iter().any(|f| matches!(f, Frame::Snapshot { .. })));
    let (tx2, rx2) = client_channel(None);
    shared.handle(
        &tx2,
        Request::Hello {
            caps: Vec::new(),
            client: "t".into(),
            since: Some(1),
            token: None,
            epoch: Some(shared.epoch.clone()),
        },
    );
    assert!(!rx2.try_iter().any(|f| matches!(f, Frame::Snapshot { .. })));
}

#[test]
fn events_a_client_cannot_read_are_left_out() {
    let shared = test_shared();
    let lists = |dir: &str| Event::ProjectLists {
        registered: vec![dir.into()],
        hidden: Vec::new(),
    };
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-a", SessionStatus::Idle),
    });
    shared.emit(lists("/w/a"));
    let received = |caps: Vec<String>| {
        let (tx, rx) = client_channel(None);
        let hello = Request::Hello {
            caps,
            client: "tui".into(),
            since: Some(1),
            token: None,
            epoch: Some(shared.epoch.clone()),
        };
        shared.handle(&tx, hello);
        // One event is replayed, the others are broadcast.
        shared.emit(lists("/w/b"));
        shared.emit(Event::SessionTokenLimit {
            session: "ses-a".into(),
            tokens: 5,
            manual: true,
        });
        shared.emit(Event::SessionStatus {
            session: "ses-a".into(),
            status: SessionStatus::Idle,
        });
        let records = rx.try_iter().filter_map(|f| match f {
            Frame::Record { record } => Some(record.event.is_unknown_to_v1_13()),
            _ => None,
        });
        records.collect::<Vec<bool>>()
    };
    assert_eq!(received(Vec::new()), [false]);
    let caps = vec![ertangle_protocol::CAP_EVENTS_V1_14.to_string()];
    let all = received(caps);
    assert_eq!(all.last(), Some(&false));
    assert!(all.iter().filter(|new| **new).count() >= 3, "{all:?}");
}

// ---- Approval decisions (T04) ----

#[test]
fn permission_decision_order() {
    use ertangle_core::{Denial, Verdict};
    use PermissionPolicy::{Ask, Auto, Bypass};

    let decide = |v: Verdict, mode| permission::decide(v, mode).map(|r| r.decision);
    let denial = Denial::Rule("curl".into());
    for mode in [Ask, Auto, Bypass] {
        let ruling = permission::decide(Verdict::Deny(denial.clone()), mode).unwrap();
        assert_eq!(ruling.decision, Decision::Deny);
        assert_eq!(ruling.denial, Some(denial.clone()));
    }
    assert_eq!(decide(Verdict::Allow, Ask), Some(Decision::Allow));
    assert_eq!(decide(Verdict::Pass, Ask), None);
    assert_eq!(decide(Verdict::Pass, Auto), Some(Decision::Allow));
    // `auto` does not settle a risky operation, `bypass` skips the question.
    assert_eq!(decide(Verdict::Confirm, Ask), None);
    assert_eq!(decide(Verdict::Confirm, Auto), None);
    assert_eq!(
        decide(Verdict::Confirm, Bypass),
        Some(Decision::AllowAlways)
    );
}

#[test]
fn rules_are_reread_and_a_broken_file_keeps_the_last_ones() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-a", PermissionPolicy::Auto),
    });
    let dir = temp_cwd();
    lock(&shared.inner).policy_dir = Some(dir.clone());
    let decide = || {
        let p = bash_request("ses-a", "p", "curl example.org");
        shared
            .auto_decision(&"ses-a".to_string(), &p)
            .map(|r| r.decision)
    };
    assert_eq!(decide(), Some(Decision::Allow));
    fs::write(dir.join("policy.toml"), "deny = [\n  \"curl\",\n]\n").unwrap();
    assert_eq!(decide(), Some(Decision::Deny));
    fs::write(dir.join("policy.toml"), "deny = [").unwrap();
    assert_eq!(decide(), Some(Decision::Deny));
    fs::write(dir.join("policy.toml"), "").unwrap();
    assert_eq!(decide(), Some(Decision::Allow));
}

/// A daemon that reads its rules from `config` and keeps its state in `state`.
fn started_with_rules(config: &Path, state: &Path, permission: PermissionPolicy) -> Arc<Shared> {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-a", permission),
    });
    shared.init_policy(config, state);
    shared
}

#[test]
fn rules_survive_a_restart_with_a_broken_file() {
    let (config, state) = (temp_cwd(), temp_cwd());
    let decide = |shared: &Arc<Shared>, command: &str| {
        shared
            .auto_decision(&"ses-a".to_string(), &bash_request("ses-a", "p", command))
            .map(|r| r.decision)
    };
    let file = config.join("policy.toml");
    fs::write(&file, "deny = [\"curl\"]\n[risks]\nforce_push = \"deny\"\n").unwrap();
    started_with_rules(&config, &state, PermissionPolicy::Auto);

    fs::write(&file, "deny = [").unwrap();
    let shared = started_with_rules(&config, &state, PermissionPolicy::Auto);
    assert_eq!(decide(&shared, "curl example.org"), Some(Decision::Deny));
    let push = "git push --force origin topic";
    assert_eq!(decide(&shared, push), Some(Decision::Deny));
    assert_eq!(decide(&shared, "make"), Some(Decision::Allow));

    // Removing the file on purpose also removes what was kept.
    fs::remove_file(&file).unwrap();
    assert_eq!(decide(&shared, "curl example.org"), Some(Decision::Allow));
    fs::write(&file, "deny = [").unwrap();
    let shared = started_with_rules(&config, &state, PermissionPolicy::Auto);
    assert_eq!(decide(&shared, "curl example.org"), Some(Decision::Allow));
}

#[test]
fn everything_is_asked_while_the_rules_are_unknown() {
    let sid = "ses-a".to_string();
    let asks = |shared: &Arc<Shared>| {
        let p = bash_request("ses-a", "p", "git status");
        let asks = shared.auto_decision(&sid, &p).is_none();
        shared.request_approval(p);
        let note = lock(&shared.inner).state.pending_permissions["p"]
            .note
            .clone();
        assert_eq!(note.is_some_and(|n| n.contains("policy.toml")), asks);
        asks
    };
    for permission in [PermissionPolicy::Auto, PermissionPolicy::Bypass] {
        // No earlier rules to fall back to.
        let config = temp_cwd();
        fs::write(config.join("policy.toml"), "deny = [").unwrap();
        let shared = started_with_rules(&config, &temp_cwd(), permission);
        assert!(asks(&shared));
        // The built-in protection still holds, and a repaired file applies at once.
        let destroy = bash_request("ses-a", "p", "rm -r /usr");
        let ruling = shared.auto_decision(&sid, &destroy).unwrap();
        assert_eq!(ruling.decision, Decision::Deny);
        fs::write(config.join("policy.toml"), "").unwrap();
        assert!(!asks(&shared));
    }

    // A file that exists but cannot be read is broken too.
    let config = temp_cwd();
    fs::create_dir(config.join("policy.toml")).unwrap();
    assert!(load_policy(&config).is_err());

    // So is the file of the project.
    let shared = started_with_rules(&temp_cwd(), &temp_cwd(), PermissionPolicy::Auto);
    assert!(!asks(&shared));
    let project = temp_cwd();
    fs::create_dir_all(project.join(".ertangle")).unwrap();
    fs::write(project.join(".ertangle/policy.toml"), "deny = 1").unwrap();
    // What was approved earlier is asked about again as well.
    let push = bash_request("ses-a", "p", "git push --force origin topic");
    let approved = HashSet::from(["force-push:origin topic".to_string()]);
    lock(&shared.inner).grants.insert(sid.clone(), approved);
    let ruling = shared.auto_decision(&sid, &push).unwrap();
    assert_eq!(ruling.decision, Decision::Allow);
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses-a") {
        s.repo_root = Some(project.to_string_lossy().into_owned());
    }
    assert!(asks(&shared));
    assert!(shared.auto_decision(&sid, &push).is_none());
}

#[test]
fn an_unanswered_request_is_denied_and_says_so() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-a", PermissionPolicy::Ask),
    });
    lock(&shared.inner).approval_timeout = Duration::from_millis(50);
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::McpPermission {
            session: "ses-a".into(),
            title: "Bash".into(),
            detail: r#"{"command":"make"}"#.into(),
        },
    );
    let Some(Frame::PermissionDecision { decision, reason }) = rx.try_iter().next() else {
        panic!("expected a decision");
    };
    assert_eq!(decision, Decision::Deny);
    assert!(reason.unwrap().contains("Nobody answered"));
    let inner = lock(&shared.inner);
    assert!(inner.state.pending_permissions.is_empty());
    assert!(inner.approval_waiters.is_empty());
}

#[test]
fn denials_say_who_refused_and_why() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-a", PermissionPolicy::Ask),
    });
    let rules = PolicyEngine::parse_toml("deny = [\"curl\"]").unwrap();
    lock(&shared.inner).policy = Some(rules);
    let ask = |command: &str| {
        let shared = shared.clone();
        let detail = serde_json::json!({ "command": command }).to_string();
        std::thread::spawn(move || {
            let (tx, rx) = client_channel(None);
            let request = Request::McpPermission {
                session: "ses-a".into(),
                title: "Bash".into(),
                detail,
            };
            shared.handle(&tx, request);
            let frame = rx.try_iter().next();
            match frame {
                Some(Frame::PermissionDecision {
                    decision: Decision::Deny,
                    reason: Some(reason),
                }) => reason,
                other => panic!("expected a denial with a reason: {other:?}"),
            }
        })
    };
    let by_rule = ask("curl example.org").join().unwrap();
    assert!(by_rule.contains("deny rule `curl`"), "{by_rule}");
    let forbidden = ask("rm -r /usr").join().unwrap();
    assert!(forbidden.contains("/usr"), "{forbidden}");
    assert!(forbidden.contains("No setting"), "{forbidden}");
    // People see the rule in the session too.
    let transcript = lock(&shared.inner).state.transcripts["ses-a"].clone();
    assert!(
        transcript.iter().any(|l| l.contains("「curl」")),
        "{transcript:?}"
    );

    let pending = ask("make");
    let req = loop {
        if let Some(r) = lock(&shared.inner).state.pending_permissions.keys().next() {
            break r.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    answer_permission(&shared, "ses-a", &req, Decision::Deny);
    assert!(pending.join().unwrap().contains("Denied by the user"));
}

#[test]
fn the_parent_hears_about_a_request_nobody_answers() {
    let shared = test_shared();
    let dir = temp_cwd();
    for id in ["ses-boss", "ses-a"] {
        let ctl = MockCtl::default().as_ctl();
        add_session(&shared, id, id, SessionStatus::Idle, ctl, &dir);
    }
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses-a") {
        s.parent = Some("ses-boss".into());
    }
    shared.ingest(
        &"ses-a".to_string(),
        AgentEvent::Permission(bash_request("ses-a", "p1", "rm -r /srv/other")),
    );
    shared.report_waiting_approval("p1");
    let sent = bodies_to(&shared, "ses-boss");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("APPROVAL_WAITING ses-a"), "{}", sent[0]);
    assert!(sent[0].contains("/srv/other"), "{}", sent[0]);

    // Nothing is sent once it is answered.
    answer_permission(&shared, "ses-a", "p1", Decision::Allow);
    shared.report_waiting_approval("p1");
    assert_eq!(bodies_to(&shared, "ses-boss").len(), 1);
}

#[test]
fn a_parent_on_another_host_hears_why_its_worker_waits_or_stopped() {
    let p = xhost_pair(None, None);
    let dir = temp_cwd();
    add_session(
        &p.sender,
        "ses-far",
        "far",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    if let Some(s) = lock(&p.sender.inner).state.sessions.get_mut("ses-far") {
        s.remote_parent = Some(ertangle_core::RemoteParent {
            host: "gpu".into(),
            session: "ses_peer".into(),
            label: "peer".into(),
            project: p.recv_root.to_string_lossy().into_owned(),
        });
    }
    let heard = |what: &str| {
        for _ in 0..500 {
            if bodies_to(&p.receiver, "ses_peer")
                .iter()
                .any(|b| b.contains(what))
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    };
    p.sender.ingest(
        &"ses-far".to_string(),
        AgentEvent::Permission(bash_request("ses-far", "p1", "rm -r /srv/other")),
    );
    p.sender.report_waiting_approval("p1");
    assert!(heard("APPROVAL_WAITING ses-far"));

    let hit = ertangle_core::LimitHit {
        kind: LimitKind::Tokens,
        spent: 2.0,
        limit: 1.0,
        interrupted: false,
    };
    p.sender.stop_at_limit(&"ses-far".to_string(), hit);
    assert!(heard("SESSION_STOPPED ses-far"));
}

fn bash_request(session: &str, req: &str, command: &str) -> ertangle_core::PermissionRequest {
    ertangle_core::PermissionRequest {
        req: req.into(),
        session: session.into(),
        title: "Bash".into(),
        detail: serde_json::json!({ "command": command }).to_string(),
        risks: Vec::new(),
        note: None,
        once_only: false,
    }
}

fn answer_permission(shared: &Arc<Shared>, session: &str, req: &str, decision: Decision) {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Permission {
            session: session.into(),
            req: req.into(),
            decision,
        },
    );
    assert!(matches!(rx.try_iter().next(), Some(Frame::Ok { .. })));
}

#[test]
fn approving_always_covers_the_same_operation_until_the_session_ends() {
    let shared = test_shared();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses-a",
        "a",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &temp_cwd(),
    );
    let ask = |req: &str, command: &str| {
        shared.ingest(
            &"ses-a".to_string(),
            AgentEvent::Permission(bash_request("ses-a", req, command)),
        );
        lock(&shared.inner)
            .state
            .pending_permissions
            .contains_key(req)
    };

    // `auto` still asks, and approving once is not remembered.
    assert!(ask("p1", "git push --force origin topic"));
    answer_permission(&shared, "ses-a", "p1", Decision::Allow);
    assert!(ask("p2", "git push --force origin topic"));

    answer_permission(&shared, "ses-a", "p2", Decision::AllowAlways);
    assert!(!ask("p3", "cargo test && git push -f origin topic"));
    assert!(ask("p4", "git push --force origin main"));

    // One unknown target leaves the others out too, as the prompt says.
    assert!(ask("p5", "rm -r /data/x $DIR"));
    answer_permission(&shared, "ses-a", "p5", Decision::AllowAlways);
    assert!(ask("p6", "rm -r /data/x"));

    // The agent is never told to remember anything itself.
    let answers = ctl.permissions.lock().unwrap().clone();
    assert_eq!(answers.len(), 4);
    assert!(answers.iter().all(|(_, d)| *d == Decision::Allow));

    shared.emit(Event::SessionExited {
        session: "ses-a".into(),
        code: Some(0),
    });
    assert!(lock(&shared.inner).grants.is_empty());
}

#[test]
fn a_request_that_is_asked_every_time_is_never_remembered() {
    let shared = test_shared();
    let ctl = MockCtl::default().as_ctl();
    add_session(&shared, "ses-a", "a", SessionStatus::Idle, ctl, &temp_cwd());
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses-a") {
        s.permission = PermissionPolicy::Ask;
    }
    // Approving the same file before does not answer it either.
    let detail = r#"{"paths":["a.rs"]}"#;
    let mut p = bash_request("ses-a", "p0", "");
    (p.title, p.detail) = ("Edit".into(), detail.into());
    shared.ingest(&"ses-a".to_string(), AgentEvent::Permission(p.clone()));
    answer_permission(&shared, "ses-a", "p0", Decision::AllowAlways);
    assert!(shared.auto_decision(&"ses-a".to_string(), &p).is_some());
    p.once_only = true;
    assert_eq!(shared.auto_decision(&"ses-a".to_string(), &p), None);
    lock(&shared.inner).grants.clear();

    // A file change whose files the agent did not name.
    for req in ["p1", "p2"] {
        let mut p = bash_request("ses-a", req, "");
        (p.title, p.detail, p.once_only) = ("Edit".into(), "{}".into(), true);
        shared.ingest(&"ses-a".to_string(), AgentEvent::Permission(p));
        let asked = lock(&shared.inner)
            .state
            .pending_permissions
            .contains_key(req);
        assert!(asked, "{req}");
        answer_permission(&shared, "ses-a", req, Decision::AllowAlways);
    }
    assert!(lock(&shared.inner).grants.is_empty());
}

#[test]
fn approving_always_covers_claude_tool_requests() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-ask", PermissionPolicy::Ask),
    });
    let ask = |command: &'static str| {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let (tx, rx) = client_channel(None);
            shared.handle(
                &tx,
                Request::McpPermission {
                    session: "ses-ask".into(),
                    title: "Bash".into(),
                    detail: serde_json::json!({ "command": command }).to_string(),
                },
            );
            let frame = rx.try_iter().next();
            frame
        })
    };
    let first = ask("make");
    let req = loop {
        if let Some(r) = lock(&shared.inner).state.pending_permissions.keys().next() {
            break r.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    answer_permission(&shared, "ses-ask", &req, Decision::AllowAlways);
    for reply in [first.join().unwrap(), ask("make").join().unwrap()] {
        assert!(matches!(
            reply,
            Some(Frame::PermissionDecision {
                decision: Decision::Allow,
                ..
            })
        ));
    }
}

#[test]
fn risky_operations_follow_the_settings_and_say_why_they_are_asked() {
    use ertangle_core::{Denial, RiskKind};
    let shared = test_shared();
    let dir = temp_cwd();
    lock(&shared.inner).policy_dir = Some(dir.clone());
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-a", PermissionPolicy::Auto),
    });
    let sid = "ses-a".to_string();
    let push = |req: &str| bash_request("ses-a", req, "git push --force origin topic");

    // Asked by default, with the operation and its target for the prompt.
    assert_eq!(shared.auto_decision(&sid, &push("p1")), None);
    shared.request_approval(push("p1"));
    let risks = lock(&shared.inner).state.pending_permissions["p1"]
        .risks
        .clone();
    assert_eq!(risks.len(), 1);
    assert_eq!(risks[0].kind, RiskKind::ForcePush);
    assert!(risks[0].exact && risks[0].target.contains("topic"));

    // The setting applies to the next request and explains itself to the agent.
    fs::write(dir.join("policy.toml"), "[risks]\nforce_push = \"deny\"\n").unwrap();
    let ruling = shared.auto_decision(&sid, &push("p2")).unwrap();
    assert_eq!(ruling.decision, Decision::Deny);
    let denial = ruling.denial.unwrap();
    assert!(matches!(denial, Denial::Risk(_)));
    let told = crate::permission::denial_for_agent(&denial);
    assert!(
        told.contains("force pushes") && told.contains("[risks]"),
        "{told}"
    );

    fs::write(dir.join("policy.toml"), "[risks]\nforce_push = \"allow\"\n").unwrap();
    let ruling = shared.auto_decision(&sid, &push("p3")).unwrap();
    assert_eq!(ruling.decision, Decision::Allow);
}

#[test]
fn deleting_is_judged_by_the_directories_of_the_session() {
    let shared = test_shared();
    let dir = temp_cwd();
    let link = dir.with_extension("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let mut session = ask_sess("ses-a", PermissionPolicy::Auto);
    session.cwd = link.to_string_lossy().into_owned();
    session.repo_root = Some("/srv/project".into());
    shared.emit(Event::SessionStarted { session });
    let decide = |path: &str| {
        let p = bash_request("ses-a", "p", &format!("rm -r {path}"));
        shared
            .auto_decision(&"ses-a".to_string(), &p)
            .map(|r| r.decision)
    };
    let allow = Some(Decision::Allow);
    assert_eq!(decide("target"), allow);
    assert_eq!(decide("/srv/project/.ertangle/wt/x"), allow);
    assert_eq!(decide(&format!("{}/target", dir.display())), allow);
    assert_eq!(decide("/srv/other"), None);
    assert_eq!(decide("/usr"), Some(Decision::Deny));
    fs::remove_file(link).unwrap();
}

#[test]
fn global_policy_is_read_from_the_config_directory() {
    let dir = temp_cwd();
    assert!(!load_policy(&dir).unwrap().allow.iter().any(|a| a == "make"));
    fs::write(dir.join("policy.toml"), "allow = [\"make\"]\n").unwrap();
    assert_eq!(load_policy(&dir).unwrap().allow, ["make"]);
}

#[test]
fn repo_policy_adds_deny_but_cannot_remove() {
    let dir = temp_cwd();
    fs::create_dir_all(dir.join(".ertangle")).unwrap();
    fs::write(
        dir.join(".ertangle/policy.toml"),
        "deny = [\"curl\"]\nallow = [\"make\"]\n",
    )
    .unwrap();
    let mut global = PolicyEngine::default();
    global.deny.push("npm publish".into());
    let merged = global.merged_with(&load_local_policy(&dir).unwrap());
    assert!(!merged.allow.iter().any(|a| a == "make"));
    assert_eq!(merged.deny, ["npm publish", "curl"]);
}

// ---- Concurrency and log rotation (T07 / T08) ----

fn out_event(i: usize) -> Event {
    Event::Output {
        session: "ses-a".into(),
        text: format!("line {i} {}", "x".repeat(60)),
    }
}

#[test]
fn stalled_client_is_dropped_others_unaffected() {
    let shared = test_shared();
    let (slow_tx, _slow_rx) = client_channel(None);
    let (good_tx, good_rx) = client_channel(None);
    {
        let mut inner = lock(&shared.inner);
        inner.clients.push(slow_tx);
        inner.clients.push(good_tx);
    }
    let total = CLIENT_QUEUE_CAP + 50;
    let mut got = 0;
    for i in 0..total {
        shared.emit(out_event(i));
        got += good_rx.try_iter().count();
    }
    assert_eq!(got, total);
    assert_eq!(lock(&shared.inner).clients.len(), 1);
}

#[test]
fn snapshot_works_after_lock_poisoned() {
    let shared = test_shared();
    let s2 = shared.clone();
    let r = std::thread::spawn(move || {
        let _g = s2.inner.lock().unwrap();
        panic!("故意中毒");
    })
    .join();
    assert!(r.is_err());
    let _ = shared.snapshot();
    shared.emit(out_event(0));
}

#[test]
fn flush_persists_last_event() {
    let log = ertangle_test_support::temp_dir("ertangle-log").join("events.jsonl");
    let shared =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    shared.emit(out_event(1));
    shared.emit(out_event(2));
    shared.flush_log();
    let (_, recs) = replay_log(&log).unwrap();
    assert_eq!(recs.len(), 2);
    assert!(matches!(&recs[1].event, Event::Output { text, .. } if text.starts_with("line 2")));
}

#[test]
fn log_rotates_with_snapshot_and_continuous_seq() {
    let dir = temp_cwd();
    let log = dir.join("events.jsonl");
    let cfg = LogConfig {
        max_bytes: 2000,
        keep: 2,
    };
    let shared = Shared::restore_with(
        &log,
        PolicyEngine::default(),
        std::env::temp_dir(),
        None,
        cfg,
        false,
    )
    .unwrap();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-a", SessionStatus::Idle),
    });
    for i in 0..60 {
        shared.emit(out_event(i));
    }
    shared.flush_log();
    assert!(rotated_log_path(&log, 1).is_file());
    let first_line = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    let first: Record = serde_json::from_str(&first_line).unwrap();
    assert!(matches!(first.event, Event::Snapshot { .. }));

    // Replay only the current file; state matches in-memory state.
    let (state, _) = replay_log(&log).unwrap();
    let live = shared.snapshot();
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::to_value(&live).unwrap()
    );

    // `seq` is contiguous across files (excluding the snapshot record itself, which reuses the previous seq).
    let (_, recs) = replay_log_all(&log).unwrap();
    let real: Vec<u64> = recs
        .iter()
        .filter(|r| !matches!(r.event, Event::Snapshot { .. }))
        .map(|r| r.seq)
        .collect();
    assert!(real.windows(2).all(|w| w[1] == w[0] + 1));
    assert_eq!(*real.last().unwrap(), live.seq);
}

// ---- T126: memory footprint (state summary, bounded replay, push-on-rotation) ----

#[test]
fn state_summary_request_omits_transcripts_and_reports_log_ok() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-a", SessionStatus::Idle),
    });
    shared.emit(out_event(1));
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "t126".into(),
            detail: String::new(),
            assignee: None,
            created_by: Some("human".into()),
            depends_on: vec![],
            project_root: None,
            contract: None,
        },
    );
    shared.handle(
        &tx,
        Request::BusSend {
            from: None,
            to: Target::Direct("ses-a".into()),
            kind: MsgKind::Chat,
            body: "ping".into(),
            reply_to: None,
            project: None,
        },
    );
    // Drain queued writes first: a successful write would flip `log_ok` back to true.
    shared.flush_log();
    shared.log_ok.store(false, Ordering::SeqCst);
    let _ = rx.try_iter().count();

    shared.handle(&tx, Request::StateSummary);
    let summary = rx
        .try_iter()
        .find_map(|f| match f {
            Frame::Snapshot { state } => Some(state),
            _ => None,
        })
        .expect("StateSummary must reply with a Snapshot frame");

    let full = shared.snapshot();
    assert!(!full.transcripts.is_empty());
    assert!(summary.transcripts.is_empty());
    assert!(!summary.log_ok);
    assert!(summary.sessions.contains_key("ses-a"));
    assert_eq!(summary.tasks.len(), 1);
    assert!(!summary.messages.is_empty());
    assert_eq!(summary.seq, full.seq);
    let mut expected = full;
    expected.transcripts.clear();
    assert_eq!(
        serde_json::to_value(&*summary).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
}

fn write_records(path: &Path, lines: &[String]) {
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn rec_line(seq: u64, event: Event) -> String {
    serde_json::to_string(&Record { seq, ts: 0, event }).unwrap()
}

#[test]
fn replay_log_bounded_missing_file_is_empty() {
    let log = temp_cwd().join("missing.jsonl");
    let (state, backlog, seq) = replay_log_bounded(&log, BACKLOG_CAP).unwrap();
    assert_eq!(state.seq, 0);
    assert!(backlog.is_empty());
    assert_eq!(seq, 0);
}

#[test]
fn replay_log_bounded_snapshot_only_restores_seq() {
    let log = temp_cwd().join("events.jsonl");
    let mut snap = State::new();
    snap.seq = 7;
    snap.sessions.insert(
        "ses-a".into(),
        restart_session("ses-a", SessionStatus::Idle),
    );
    write_records(
        &log,
        &[rec_line(
            7,
            Event::Snapshot {
                state: Box::new(snap),
            },
        )],
    );
    let (state, backlog, seq) = replay_log_bounded(&log, BACKLOG_CAP).unwrap();
    assert_eq!(seq, 7);
    assert!(backlog.is_empty());
    assert!(state.sessions.contains_key("ses-a"));
}

#[test]
fn replay_log_bounded_caps_backlog_skips_corrupt_and_matches_full_replay() {
    let log = temp_cwd().join("events.jsonl");
    let mut snap = State::new();
    snap.seq = 1;
    let mut lines = vec![
        rec_line(
            1,
            Event::SessionStarted {
                session: restart_session("ses-a", SessionStatus::Idle),
            },
        ),
        "{not json".to_string(),
    ];
    for i in 2..=10u64 {
        lines.push(rec_line(i, out_event(i as usize)));
    }
    lines.push(String::new());
    lines.push("garbage".to_string());
    write_records(&log, &lines);

    let (state, backlog, seq) = replay_log_bounded(&log, 3).unwrap();
    assert_eq!(seq, 10);
    let seqs: Vec<u64> = backlog.iter().map(|r| r.seq).collect();
    assert_eq!(seqs, vec![8, 9, 10]);
    let (full, _) = replay_log(&log).unwrap();
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::to_value(&full).unwrap()
    );

    let (_, none, _) = replay_log_bounded(&log, 0).unwrap();
    assert!(none.is_empty());
}

#[test]
fn replay_log_bounded_excludes_snapshot_from_backlog() {
    let log = temp_cwd().join("events.jsonl");
    let mut snap = State::new();
    snap.seq = 3;
    let lines = vec![
        rec_line(
            3,
            Event::Snapshot {
                state: Box::new(snap),
            },
        ),
        rec_line(4, out_event(4)),
        rec_line(5, out_event(5)),
    ];
    write_records(&log, &lines);
    let (state, backlog, seq) = replay_log_bounded(&log, 10).unwrap();
    assert_eq!(seq, 5);
    assert_eq!(state.seq, 5);
    assert!(backlog
        .iter()
        .all(|r| !matches!(r.event, Event::Snapshot { .. })));
    assert_eq!(backlog.len(), 2);
}

#[test]
fn log_rotation_under_concurrent_emit_writes_exact_seq_snapshots() {
    let dir = temp_cwd();
    let log = dir.join("events.jsonl");
    let cfg = LogConfig {
        max_bytes: 8_000,
        keep: 1_000,
    };
    let shared = Shared::restore_with(
        &log,
        PolicyEngine::default(),
        std::env::temp_dir(),
        None,
        cfg,
        false,
    )
    .unwrap();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-a", SessionStatus::Idle),
    });
    let handles: Vec<_> = (0..4)
        .map(|t| {
            let s = shared.clone();
            std::thread::spawn(move || {
                for i in 0..75 {
                    s.emit(out_event(t * 1000 + i));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    shared.flush_log();
    assert!(rotated_log_path(&log, 1).is_file());

    // Every rotated-in file starts with a snapshot whose seq equals the previous file's last record.
    let mut files = rotated_logs(&log);
    files.push(log.clone());
    let mut prev_last: Option<u64> = None;
    for f in &files {
        let recs: Vec<Record> = fs::read_to_string(f)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let first = recs.first().unwrap();
        if let Some(prev) = prev_last {
            let Event::Snapshot { state } = &first.event else {
                panic!("rotated-in file must start with a snapshot")
            };
            assert_eq!(
                first.seq, prev,
                "snapshot seq must match last record before it"
            );
            assert_eq!(state.seq, prev);
        }
        prev_last = Some(recs.last().unwrap().seq);
    }

    let (state, _) = replay_log(&log).unwrap();
    let live = shared.snapshot();
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::to_value(&live).unwrap()
    );
    let (_, recs) = replay_log_all(&log).unwrap();
    let real: Vec<u64> = recs
        .iter()
        .filter(|r| !matches!(r.event, Event::Snapshot { .. }))
        .map(|r| r.seq)
        .collect();
    assert_eq!(real.first(), Some(&1));
    assert!(real.windows(2).all(|w| w[1] == w[0] + 1));
    assert_eq!(*real.last().unwrap(), live.seq);
}

#[test]
fn unwritable_log_does_not_stop_daemon() {
    let log = std::env::temp_dir()
        .join(new_id("ertangle-nodir"))
        .join("events.jsonl");
    let shared =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    shared.emit(out_event(1));
    shared.flush_log();
    assert!(!shared.log_healthy());
    shared.emit(out_event(2));
    assert_eq!(shared.snapshot().seq, 2);
}

// ---- MCP approval forwarding (Claude --permission-prompt-tool) ----

fn ask_sess(id: &str, perm: PermissionPolicy) -> Session {
    let mut s = restart_session(id, SessionStatus::Idle);
    s.permission = perm;
    s
}

#[test]
fn approval_ask_auto_policy_answers_immediately_and_deny_wins() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-auto", PermissionPolicy::Auto),
    });
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::ApprovalAsk {
            session: "ses-auto".into(),
            tool: "Bash".into(),
            input: r#"{"command":"make"}"#.into(),
        },
    );
    assert!(matches!(rx.try_iter().next(), Some(Frame::Ok { note: Some(n) }) if n == "allow"));
    shared.handle(
        &tx,
        Request::ApprovalAsk {
            session: "ses-auto".into(),
            tool: "Bash".into(),
            input: r#"{"command":"mkfs.ext4 /dev/sda1"}"#.into(),
        },
    );
    assert!(matches!(rx.try_iter().next(), Some(Frame::Ok { note: Some(n) }) if n == "deny"));
}

#[test]
fn approval_ask_waits_for_human_decision() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-ask", PermissionPolicy::Ask),
    });
    let s2 = shared.clone();
    let h = std::thread::spawn(move || {
        let (tx, rx) = client_channel(None);
        s2.handle(
            &tx,
            Request::ApprovalAsk {
                session: "ses-ask".into(),
                tool: "Bash".into(),
                input: r#"{"command":"make"}"#.into(),
            },
        );
        let r = rx.try_iter().next();
        r
    });
    // Wait for approval request to appear in state, then reply as "human"
    let req = loop {
        if let Some(r) = lock(&shared.inner).state.pending_permissions.keys().next() {
            break r.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Permission {
            session: "ses-ask".into(),
            req,
            decision: Decision::Deny,
        },
    );
    let reply = h.join().unwrap();
    assert!(matches!(reply, Some(Frame::Ok { note: Some(n) }) if n == "deny"));
    assert!(lock(&shared.inner).state.pending_permissions.is_empty());
}

#[test]
fn mcp_question_waits_for_human_answer() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-qst", PermissionPolicy::Ask),
    });
    let s2 = shared.clone();
    let h = std::thread::spawn(move || {
        let (tx, rx) = client_channel(None);
        s2.handle(
            &tx,
            Request::McpQuestion {
                session: "ses-qst".into(),
                question: "Choose a database".into(),
                header: Some("Database".into()),
                options: vec!["PostgreSQL".into(), "SQLite".into()],
                multi_select: false,
            },
        );
        let r = rx.try_iter().next();
        r
    });
    let qst_id = loop {
        if let Some(q) = lock(&shared.inner).state.pending_questions.keys().next() {
            break q.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::AnswerQuestion {
            session: "ses-qst".into(),
            id: qst_id,
            answers: vec!["PostgreSQL".into()],
        },
    );
    let reply = h.join().unwrap();
    assert!(
        matches!(reply, Some(Frame::QuestionAnswer { answers }) if answers == vec!["PostgreSQL"])
    );
    assert!(lock(&shared.inner).state.pending_questions.is_empty());
}

#[test]
fn grouped_questions_stay_pending_until_each_is_answered() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-group", PermissionPolicy::Ask),
    });
    let mut rxs = Vec::new();
    for id in ["qst_g1", "qst_g2"] {
        shared.emit(Event::QuestionRequested {
            question: ertangle_core::UserQuestion {
                id: id.into(),
                session: "ses-group".into(),
                header: None,
                question: id.into(),
                options: Vec::new(),
                multi_select: false,
                custom: true,
                group: Some("group-a".into()),
            },
        });
        let (wtx, wrx) = std::sync::mpsc::channel();
        lock(&shared.inner)
            .question_waiters
            .insert(id.to_string(), wtx);
        rxs.push(wrx);
    }
    let (tx, _rx) = client_channel(None);
    let answer = |id: &str, answers: Vec<String>| {
        shared.handle(
            &tx,
            Request::AnswerQuestion {
                session: "ses-group".into(),
                id: id.into(),
                answers,
            },
        );
    };

    answer("qst_g1", vec!["A".into()]);
    assert_eq!(rxs[0].try_recv().unwrap(), vec!["A".to_string()]);
    assert!(lock(&shared.inner)
        .state
        .pending_questions
        .contains_key("qst_g2"));
    assert!(rxs[1].try_recv().is_err());

    answer("qst_g2", Vec::new());
    assert_eq!(rxs[1].try_recv().unwrap(), Vec::<String>::new());
    assert!(lock(&shared.inner).state.pending_questions.is_empty());
}

#[test]
fn cancellable_question_timeout_cleans_up_timer() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-timer", PermissionPolicy::Ask),
    });
    let q = ertangle_core::UserQuestion {
        id: "qst_timer_1".into(),
        session: "ses-timer".into(),
        header: Some("Header".into()),
        question: "Question text".into(),
        options: Vec::new(),
        multi_select: false,
        custom: true,
        group: None,
    };
    shared.ingest(
        &"ses-timer".to_string(),
        ertangle_adapter::AgentEvent::Question(q),
    );
    assert!(lock(&shared.inner)
        .question_timers
        .contains_key("qst_timer_1"));

    // Resolving the question cleans up the timer immediately
    shared.emit(Event::QuestionResolved {
        session: "ses-timer".into(),
        id: "qst_timer_1".into(),
        answers: vec!["Answer".into()],
    });
    assert!(!lock(&shared.inner)
        .question_timers
        .contains_key("qst_timer_1"));
}

#[test]
fn mcp_permission_auto_policy_answers_immediately_and_deny_wins() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-auto-mcp", PermissionPolicy::Auto),
    });
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::McpPermission {
            session: "ses-auto-mcp".into(),
            title: "Bash".into(),
            detail: r#"{"command":"make"}"#.into(),
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(
            &frames[0],
            Frame::PermissionDecision {
                decision: Decision::Allow,
                ..
            }
        ),
        "Auto 政策一般指令應自動允許：{frames:?}"
    );

    shared.handle(
        &tx,
        Request::McpPermission {
            session: "ses-auto-mcp".into(),
            title: "Bash".into(),
            detail: r#"{"command":"mkfs.ext4 /dev/sda1"}"#.into(),
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(
            &frames[0],
            Frame::PermissionDecision {
                decision: Decision::Deny,
                ..
            }
        ),
        "命中 deny 規則應立即拒絕：{frames:?}"
    );

    let history: Vec<_> = lock(&shared.inner).backlog.iter().cloned().collect();
    assert!(
        history.iter().any(|r| matches!(
            r.event,
            Event::PermissionResolved {
                ref session,
                decision: Decision::Deny,
                ..
            } if session == "ses-auto-mcp"
        )),
        "應發出 PermissionResolved 拒絕事件"
    );
}

#[test]
fn mcp_permission_ask_waits_for_human_decision_allow_and_deny() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: ask_sess("ses-ask-mcp", PermissionPolicy::Ask),
    });
    let s2 = shared.clone();
    let h = std::thread::spawn(move || {
        let (tx, rx) = client_channel(None);
        s2.handle(
            &tx,
            Request::McpPermission {
                session: "ses-ask-mcp".into(),
                title: "Bash".into(),
                detail: r#"{"command":"cargo test"}"#.into(),
            },
        );
        let r = rx.try_iter().next();
        r
    });
    // Wait for approval request to appear in state and verify `PermissionRequested` event
    let req = loop {
        if let Some(r) = lock(&shared.inner).state.pending_permissions.keys().next() {
            break r.clone();
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let history: Vec<_> = lock(&shared.inner).backlog.iter().cloned().collect();
    assert!(
        history.iter().any(|r| matches!(
            r.event,
            Event::PermissionRequested { ref request } if request.session == "ses-ask-mcp" && request.req == req
        )),
        "應發出 PermissionRequested 事件"
    );

    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Permission {
            session: "ses-ask-mcp".into(),
            req: req.clone(),
            decision: Decision::Allow,
        },
    );
    let reply = h.join().unwrap();
    assert!(
        matches!(
            reply,
            Some(Frame::PermissionDecision {
                decision: Decision::Allow,
                ..
            })
        ),
        "應收到 Decision::Allow 回覆：{reply:?}"
    );
    assert!(lock(&shared.inner).state.pending_permissions.is_empty());

    let history: Vec<_> = lock(&shared.inner).backlog.iter().cloned().collect();
    assert!(
        history.iter().any(|r| matches!(
            r.event,
            Event::PermissionResolved {
                ref session,
                ref req,
                decision: Decision::Allow, ..
            } if session == "ses-ask-mcp"
        )),
        "應發出 PermissionResolved 允許事件"
    );
}

#[test]
fn restore_prunes_old_ended_sessions_but_keeps_branches_and_recent() {
    let log = ertangle_test_support::temp_dir("ertangle-prune").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let now = now_millis();
    let day = 24 * 3600 * 1000;
    let mk = |id: &str, age: u64, branch: Option<&str>| {
        let mut s = restart_session(id, SessionStatus::Exited);
        s.created_ms = now - age;
        s.branch = branch.map(str::to_string);
        s
    };
    for s in [
        mk("ses-old", 3 * day, None),
        mk("ses-old-branch", 3 * day, Some("ertangle/x")),
        mk("ses-recent", 1000, None),
    ] {
        first.emit(Event::SessionStarted { session: s });
    }
    first.flush_log();
    drop(first);
    let second =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let inner = lock(&second.inner);
    assert!(!inner.state.sessions.contains_key("ses-old"));
    assert!(inner.state.sessions.contains_key("ses-old-branch"));
    assert!(inner.state.sessions.contains_key("ses-recent"));
}

// ---- Session removal and launch failure cleanup ----

#[test]
fn failed_spawn_leaves_no_session() {
    let shared = test_shared();
    // An agent with no such program, so launch is guaranteed to fail (independent of what is installed locally).
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::Custom("ertangle-no-such-agent".into())),
            cwd: Some(std::env::temp_dir().to_string_lossy().to_string()),
            label: None,
            role: Default::default(),
            prompt: None,
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: None,
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        }),
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(frames.iter().any(|f| matches!(f, Frame::Error { .. })));
    assert!(lock(&shared.inner).state.sessions.is_empty());
}

#[test]
fn session_remove_only_ended() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-live", SessionStatus::Idle),
    });
    // A genuinely running session still has a control handle; only then is removal refused.
    lock(&shared.inner).sessions.insert(
        "ses-live".into(),
        SessionEntry {
            ctl: MockCtl::default().as_ctl(),
            run: new_id("run"),
        },
    );
    shared.emit(Event::SessionStarted {
        session: {
            let mut d = restart_session("ses-dead", SessionStatus::Failed);
            d.cwd = "/tmp/other-dead".into();
            d
        },
    });
    let (tx, rx) = client_channel(None);
    for id in ["ses-live", "ses-dead"] {
        shared.handle(
            &tx,
            Request::SessionRemove {
                session: id.into(),
                force: false,
            },
        );
    }
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(frames[0], Frame::Error { .. }));
    assert!(matches!(frames[1], Frame::Ok { .. }));
    let inner = lock(&shared.inner);
    assert!(inner.state.sessions.contains_key("ses-live"));
    assert!(!inner.state.sessions.contains_key("ses-dead"));
}

#[test]
fn session_remove_branchless_allows_other_live_session_in_same_cwd() {
    let shared = test_shared();
    // Two regular sessions sharing the same cwd (main repo) is normal: while one is still running,
    // the exited one can still be removed (no files are deleted).
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-live", SessionStatus::Idle),
    });
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-dead", SessionStatus::Failed),
    });
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionRemove {
            session: "ses-dead".into(),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(frames[0], Frame::Ok { .. }), "{frames:?}");
    let inner = lock(&shared.inner);
    assert!(inner.state.sessions.contains_key("ses-live"));
    assert!(!inner.state.sessions.contains_key("ses-dead"));
}

#[test]
fn high_quota_leaves_a_handoff_hint_once_per_crossing() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-c", SessionStatus::Idle),
    });
    let mk = |pct: f32| ertangle_core::Quota {
        agent: "claude_code".into(),
        windows: vec![ertangle_core::QuotaWindow {
            name: "5h".into(),
            used_percent: pct,
            resets_at_ms: None,
        }],
        reached: false,
        warning: false,
        updated_ms: 0,
    };
    // `restart_session`'s kind is ClaudeCode; agent id must match `kind.id()`.
    let id = AgentKind::ClaudeCode.id().to_string();
    let mut high = mk(95.0);
    high.agent = id.clone();
    shared.react_to_quota(&Event::QuotaUpdated {
        quota: high.clone(),
    });
    let note = lock(&shared.inner).state.sessions["ses-c"]
        .status_note
        .clone()
        .unwrap();
    assert!(note.contains("handoff") && note.contains("95"), "{note}");
    // A second crossing does not warn again (clear note first to verify)
    shared.emit(Event::SessionNote {
        session: "ses-c".into(),
        note: String::new(),
    });
    shared.react_to_quota(&Event::QuotaUpdated { quota: high });
    assert!(lock(&shared.inner).state.sessions["ses-c"]
        .status_note
        .is_none());
    // After dropping below threshold, the next crossing warns again
    let mut low = mk(10.0);
    low.agent = id.clone();
    shared.react_to_quota(&Event::QuotaUpdated { quota: low });
    let mut high2 = mk(92.0);
    high2.agent = id;
    shared.react_to_quota(&Event::QuotaUpdated { quota: high2 });
    assert!(lock(&shared.inner).state.sessions["ses-c"]
        .status_note
        .is_some());
}

// ---- T17: Cost and child-agent count limits ----

#[test]
fn spawn_enforces_max_depth_and_max_children_only_for_child_sessions() {
    let shared = test_shared();
    let cwd = temp_cwd();
    fs::create_dir_all(cwd.join(".ertangle")).unwrap();
    fs::write(
        cwd.join(".ertangle").join("config.toml"),
        "[defaults]\nagent = \"claude\"\n[limits]\nmax_depth = 2\nmax_children = 2\n",
    )
    .unwrap();

    let ctl = MockCtl::default();
    add_session(
        &shared,
        "root",
        "root",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &cwd,
    );
    add_session(&shared, "c1", "c1", SessionStatus::Busy, ctl.as_ctl(), &cwd);
    add_session(&shared, "c2", "c2", SessionStatus::Idle, ctl.as_ctl(), &cwd);
    add_session(&shared, "g1", "g1", SessionStatus::Busy, ctl.as_ctl(), &cwd);
    {
        let mut inner = lock(&shared.inner);
        inner.state.sessions.get_mut("c1").unwrap().parent = Some("root".into());
        inner.state.sessions.get_mut("c2").unwrap().parent = Some("root".into());
        inner.state.sessions.get_mut("g1").unwrap().parent = Some("c1".into());
    }

    let spawn_req = |parent: Option<&str>| {
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(cwd.to_string_lossy().to_string()),
            label: None,
            role: Some(Role::Worker),
            prompt: None,
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: parent.map(String::from),
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        })
    };

    // g1 is already at depth 2 (root=0 -> c1=1 -> g1=2); one level deeper is depth 3 > max_depth(2)
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, spawn_req(Some("g1")));
    let frames: Vec<Frame> = rx.try_iter().collect();
    match &frames[0] {
        Frame::Error { message } => {
            assert!(
                message.contains("max_depth") && message.contains('2'),
                "應包含上限名稱與數值：{message}"
            );
        }
        other => panic!("預期錯誤，得到 {other:?}"),
    }

    // root already has 2 running child sessions (c1, c2); spawning a 3rd should be rejected by max_children(2)
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, spawn_req(Some("root")));
    let frames: Vec<Frame> = rx.try_iter().collect();
    match &frames[0] {
        Frame::Error { message } => {
            assert!(
                message.contains("max_children") && message.contains('2'),
                "應包含上限名稱與數值：{message}"
            );
        }
        other => panic!("預期錯誤，得到 {other:?}"),
    }

    // Once c2 exits (Exited), only 1 running child session remains, so max_children no longer blocks
    shared.emit(Event::SessionStatus {
        session: "c2".into(),
        status: SessionStatus::Exited,
    });
    assert_eq!(lock(&shared.inner).state.live_children_count("root"), 1);
}

/// Adds a session with the given role and feeds it one `Cost` event; returns its MockCtl.
fn ingest_cost_for_role(role: Role, usd: f64, input_tokens: u64) -> (Arc<Shared>, MockCtl) {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl = MockCtl::default();
    add_session(&shared, "s1", "s1", SessionStatus::Busy, ctl.as_ctl(), &cwd);
    let s1 = {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("s1").unwrap();
        s.role = role;
        s.clone()
    };
    shared.emit(Event::SessionStarted { session: s1 });
    Shared::ingest(
        &shared,
        &"s1".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            usd,
            input_tokens,
            output_tokens: 1000,
            ..Cost::default()
        }),
    );
    (shared, ctl)
}

#[test]
fn worker_without_usd_is_capped_by_default_session_tokens() {
    let over = crate::config::DEFAULT_WORKER_SESSION_TOKENS;
    let (shared, ctl) = ingest_cost_for_role(Role::Worker, 0.0, over);
    assert_eq!(ctl.cancel_count(), 1);
    assert!(lock(&shared.inner).state.sessions["s1"].over_budget);

    // Coordinators have no built-in token limit.
    let (shared, ctl) = ingest_cost_for_role(Role::Coordinator, 0.0, over);
    assert_eq!(ctl.cancel_count(), 0);
    assert!(!lock(&shared.inner).state.sessions["s1"].over_budget);

    // USD-reporting sessions ignore the token default.
    let (shared, ctl) = ingest_cost_for_role(Role::Worker, 0.01, over);
    assert_eq!(ctl.cancel_count(), 0);
    assert!(!lock(&shared.inner).state.sessions["s1"].over_budget);
}

#[test]
fn worker_without_usd_warns_near_default_session_tokens() {
    // 25M / 30M ≈ 83%: past warn_percent (80%), below the limit.
    let (shared, ctl) = ingest_cost_for_role(Role::Worker, 0.0, 25_000_000);
    assert_eq!(ctl.cancel_count(), 0);
    let inner = lock(&shared.inner);
    let s = &inner.state.sessions["s1"];
    assert!(!s.over_budget);
    assert!(s.status_note.as_deref().is_some_and(|n| n.contains("83%")));
}

#[test]
fn worker_cache_hit_uses_effective_tokens_for_session_tokens_limit() {
    let run = |cost: Cost| -> (Arc<Shared>, MockCtl) {
        let shared = test_shared();
        let cwd = temp_cwd();
        std::fs::create_dir_all(cwd.join(".ertangle")).unwrap();
        std::fs::write(
            cwd.join(".ertangle/config.toml"),
            "[roles.worker]\nsession_tokens = 12000000\n",
        )
        .unwrap();
        let ctl = MockCtl::default();
        add_session(&shared, "s1", "s1", SessionStatus::Busy, ctl.as_ctl(), &cwd);
        let s1 = {
            let mut inner = lock(&shared.inner);
            let s = inner.state.sessions.get_mut("s1").unwrap();
            s.role = Role::Worker;
            s.clone()
        };
        shared.emit(Event::SessionStarted { session: s1 });
        Shared::ingest(
            &shared,
            &"s1".into(),
            ertangle_adapter::AgentEvent::Cost(cost),
        );
        (shared, ctl)
    };

    // High cache hit: 20M input with 19M cache_read, 0 output -> 2.9M effective < 12M limit.
    let (shared, ctl) = run(Cost {
        usd: 0.0,
        input_tokens: 20_000_000,
        output_tokens: 0,
        cache_read_tokens: 19_000_000,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    });
    assert_eq!(ctl.cancel_count(), 0);
    assert!(!lock(&shared.inner).state.sessions["s1"].over_budget);

    // Uncached: 12.1M input, 0 cache_read -> 12.1M effective >= 12M limit -> over_budget.
    let (shared, ctl) = run(Cost {
        usd: 0.0,
        input_tokens: 12_100_000,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    });
    assert_eq!(ctl.cancel_count(), 1);
    assert!(lock(&shared.inner).state.sessions["s1"].over_budget);
}

/// A worker in a git worktree with a running task, its coordinator, and no USD reporting.
fn worker_with_task(transport: &str) -> (Arc<Shared>, MockCtl, MockCtl) {
    let shared = test_shared();
    let cwd = temp_cwd();
    assert!(git_output(&cwd, &["init", "-q"]).unwrap().status.success());
    std::fs::write(cwd.join("half-done.rs"), "fn").unwrap();
    let (lead, worker) = (MockCtl::default(), MockCtl::default());
    add_session(
        &shared,
        "lead",
        "lead",
        SessionStatus::Idle,
        lead.as_ctl(),
        &cwd,
    );
    add_session(
        &shared,
        "w1",
        "w/a",
        SessionStatus::Busy,
        worker.as_ctl(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let w = inner.state.sessions.get_mut("w1").unwrap();
        w.role = Role::Worker;
        w.parent = Some("lead".into());
        w.branch = Some("b".into());
        w.transport = transport.into();
    }
    (shared, lead, worker)
}

fn use_tokens(shared: &Arc<Shared>, input_tokens: u64) {
    Shared::ingest(
        shared,
        &"w1".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            input_tokens,
            ..Cost::default()
        }),
    );
}

fn set_status(shared: &Arc<Shared>, status: SessionStatus) {
    shared.emit(Event::SessionStatus {
        session: "w1".into(),
        status,
    });
}

fn bodies_to(shared: &Arc<Shared>, to: &str) -> Vec<String> {
    lock(&shared.inner)
        .state
        .messages
        .iter()
        .filter(|m| matches!(&m.to, Target::Direct(t) if t == to))
        .map(|m| m.body.clone())
        .collect()
}

fn reply_to(shared: &Arc<Shared>, req: Request) -> String {
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, req);
    format!("{:?}", rx.try_iter().collect::<Vec<_>>())
}

#[test]
fn reaching_the_token_limit_blocks_the_task_and_wakes_its_creator() {
    let (shared, lead, worker) = worker_with_task("mock");
    let task: ertangle_core::Task = serde_json::from_value(serde_json::json!({
        "id": "t1", "title": "t", "detail": "", "status": "doing",
        "assignee": "w1", "created_by": "lead", "updated_ms": 1
    }))
    .unwrap();
    shared.emit(Event::TaskChanged { task });

    use_tokens(&shared, 31_000_000);
    use_tokens(&shared, 31_500_000);

    let s = lock(&shared.inner).state.sessions["w1"].clone();
    let hit = s.limit_hit.unwrap();
    assert_eq!((hit.kind, hit.interrupted), (LimitKind::Tokens, true));
    assert_eq!(
        lock(&shared.inner).state.tasks["t1"].status,
        TaskStatus::Blocked
    );
    // Told once, with the reason and the unsaved work.
    let told = bodies_to(&shared, "lead");
    assert_eq!(told.len(), 1, "{told:?}");
    for part in [
        "TASK_BLOCKED t1",
        "token limit (31M/30M)",
        "1 uncommitted file(s)",
    ] {
        assert!(told[0].contains(part), "{part}: {}", told[0]);
    }
    assert_eq!(lead.inputs().len(), 1, "the creator is woken");
    assert!(worker.cancel_count() >= 1);
}

#[test]
fn reaching_a_limit_without_a_task_tells_the_parent() {
    let (shared, _lead, _worker) = worker_with_task("mock");
    use_tokens(&shared, 31_000_000);
    let told = bodies_to(&shared, "lead");
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("SESSION_STOPPED w1 w/a"), "{}", told[0]);
}

#[test]
fn raising_the_token_limit_resumes_the_interrupted_turn() {
    let (shared, _lead, worker) = worker_with_task("mock");
    use_tokens(&shared, 31_000_000);
    set_status(&shared, SessionStatus::Idle);

    // A cost limit does not lift it, and neither does a limit below the usage.
    let r = reply_to(
        &shared,
        Request::SessionBudget {
            session: "w1".into(),
            budget_usd: 50.0,
        },
    );
    assert!(r.contains("Error") && r.contains("--tokens"), "{r}");
    let r = reply_to(
        &shared,
        Request::SessionTokenLimit {
            session: "w1".into(),
            tokens: 20_000_000,
        },
    );
    assert!(r.contains("Error"), "{r}");
    assert!(lock(&shared.inner).state.sessions["w1"].over_budget);
    assert!(worker.inputs().is_empty());

    let r = reply_to(
        &shared,
        Request::SessionTokenLimit {
            session: "w1".into(),
            tokens: 60_000_000,
        },
    );
    assert!(r.contains("60M"), "{r}");
    assert_eq!(worker.inputs(), [crate::limits::LIMIT_RAISED_PROMPT]);
    // The next usage report keeps the raised limit instead of stopping the session again.
    use_tokens(&shared, 32_000_000);
    let s = lock(&shared.inner).state.sessions["w1"].clone();
    assert!(!s.over_budget && s.limit_hit.is_none());
    assert_eq!(s.token_usage(), Some((32_000_000, 60_000_000)));

    // 0 turns the limit off.
    reply_to(
        &shared,
        Request::SessionTokenLimit {
            session: "w1".into(),
            tokens: 0,
        },
    );
    use_tokens(&shared, 900_000_000);
    assert!(!lock(&shared.inner).state.sessions["w1"].over_budget);
}

#[test]
fn a_worker_near_its_limit_is_told_to_save_its_work_once() {
    // ACP agents read prompts only after the turn, so there the turn is interrupted for it.
    for (transport, send_nows) in [("stream-json", 0), ("acp", 1)] {
        let (shared, _lead, worker) = worker_with_task(transport);
        use_tokens(&shared, 25_000_000);
        use_tokens(&shared, 26_000_000);
        let inputs = worker.inputs();
        assert_eq!(inputs.len(), 1, "{inputs:?}");
        assert!(inputs[0].contains("LIMIT_WARN 83%") && inputs[0].contains("25M/30M"));
        assert_eq!(worker.send_now_count(), send_nows, "{transport}");
        assert_eq!(worker.cancel_count(), 0);
    }
}

#[test]
fn an_idle_worker_near_its_limit_is_not_woken() {
    let (shared, _lead, worker) = worker_with_task("acp");
    set_status(&shared, SessionStatus::Idle);
    use_tokens(&shared, 25_000_000);
    assert!(worker.inputs().is_empty());
}

#[test]
fn budget_warn_once_and_exceed_cancels_blocks_prompt_and_raises() {
    let log = ertangle_test_support::temp_dir("ertangle-budget-log").join("events.jsonl");
    let shared =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let cwd = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "s1",
        "worker/a",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &cwd,
    );
    let s1 = {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("s1").unwrap();
        s.budget_usd = Some(5.0);
        s.clone()
    };
    shared.emit(Event::SessionStarted { session: s1 });

    // 82% ($4.10 / $5): crosses warn_percent (80%), leaves one SessionNote
    Shared::ingest(
        &shared,
        &"s1".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            usd: 4.10,
            input_tokens: 1000,
            output_tokens: 500,
            ..Cost::default()
        }),
    );
    let note1 = lock(&shared.inner).state.sessions["s1"]
        .status_note
        .clone()
        .unwrap();
    assert!(note1.contains("82%") && note1.contains("$5"), "{note1}");
    assert_eq!(ctl.cancel_count(), 0);
    assert!(!lock(&shared.inner).state.sessions["s1"].over_budget);

    // 85% ($4.25 / $5): same crossing does not leave a duplicate SessionNote
    shared.emit(Event::SessionNote {
        session: "s1".into(),
        note: String::new(),
    });
    Shared::ingest(
        &shared,
        &"s1".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            usd: 4.25,
            input_tokens: 1100,
            output_tokens: 600,
            ..Cost::default()
        }),
    );
    assert!(lock(&shared.inner).state.sessions["s1"]
        .status_note
        .is_none());

    // 100% ($5.05 / $5): exceeds limit, calls ctl.cancel() and sets over_budget
    Shared::ingest(
        &shared,
        &"s1".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            usd: 5.05,
            input_tokens: 1500,
            output_tokens: 800,
            ..Cost::default()
        }),
    );
    assert_eq!(ctl.cancel_count(), 1);
    assert!(lock(&shared.inner).state.sessions["s1"].over_budget);

    // Simulate turn returning to Idle after interruption
    shared.emit(Event::SessionStatus {
        session: "s1".into(),
        status: SessionStatus::Idle,
    });

    // Sending Request::Prompt while over_budget is rejected with an error
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: "s1".into(),
            text: "繼續做".into(),
            attachments: vec![],
            queue: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    match &frames[0] {
        Frame::Error { message } => assert!(message.contains("超過成本上限"), "{message}"),
        other => panic!("預期錯誤，得到 {other:?}"),
    }
    // Only the warning sent at 82%, once.
    assert_eq!(ctl.inputs().len(), 1);
    assert!(ctl.inputs()[0].contains("LIMIT_WARN 82%"));

    // Receiving a direct message while over_budget does not auto-wake
    shared.handle(
        &tx,
        Request::BusSend {
            from: None,
            to: Target::Direct("s1".into()),
            kind: MsgKind::Chat,
            body: "ping".into(),
            reply_to: None,
            project: None,
        },
    );
    assert_eq!(ctl.inputs().len(), 1);

    // `over_budget` is preserved after replaying the event log
    shared.flush_log();
    let (replayed, _) = replay_log(&log).unwrap();
    assert!(replayed.sessions["s1"].over_budget);

    // Raise limit to $10: clears over_budget and allows sending prompts again
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionBudget {
            session: "s1".into(),
            budget_usd: 10.0,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(frames[0], Frame::Ok { .. }));
    assert!(!lock(&shared.inner).state.sessions["s1"].over_budget);
    assert_eq!(
        lock(&shared.inner).state.sessions["s1"].budget_usd,
        Some(10.0)
    );

    shared.handle(
        &tx,
        Request::Prompt {
            session: "s1".into(),
            text: "繼續做".into(),
            attachments: vec![],
            queue: false,
        },
    );
    // The cut-off turn was resumed, then the prompt went out.
    assert_eq!(
        ctl.inputs()[1..],
        [crate::limits::LIMIT_RAISED_PROMPT, "繼續做"]
    );
}

#[test]
fn child_cost_counts_toward_parent_tree_usd_and_stops_tree() {
    let shared = test_shared();
    let cwd = temp_cwd();
    fs::create_dir_all(cwd.join(".ertangle")).unwrap();
    fs::write(
        cwd.join(".ertangle").join("config.toml"),
        "[limits]\ntree_usd = 10.0\n",
    )
    .unwrap();

    let parent_ctl = MockCtl::default();
    let child_ctl = MockCtl::default();
    add_session(
        &shared,
        "parent",
        "coord",
        SessionStatus::Idle,
        parent_ctl.as_ctl(),
        &cwd,
    );
    add_session(
        &shared,
        "child",
        "worker/1",
        SessionStatus::Busy,
        child_ctl.as_ctl(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        inner.state.sessions.get_mut("child").unwrap().parent = Some("parent".into());
    }

    // Parent spent $6, child spent $4.5 -> entire tree is $10.50 >= tree_usd ($10)
    Shared::ingest(
        &shared,
        &"parent".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            usd: 6.0,
            input_tokens: 100,
            output_tokens: 100,
            ..Cost::default()
        }),
    );
    assert!(!lock(&shared.inner).state.sessions["parent"].over_budget);

    Shared::ingest(
        &shared,
        &"child".into(),
        ertangle_adapter::AgentEvent::Cost(Cost {
            usd: 4.5,
            input_tokens: 100,
            output_tokens: 100,
            ..Cost::default()
        }),
    );
    assert_eq!(lock(&shared.inner).state.tree_cost_usd("parent"), 10.5);
    assert!(lock(&shared.inner).state.sessions["parent"].over_budget);
    assert!(lock(&shared.inner).state.sessions["child"].over_budget);
    assert_eq!(parent_ctl.cancel_count(), 1);
    assert_eq!(child_ctl.cancel_count(), 1);

    // Stopped until the configured limit is raised.
    assert!(shared.still_over_limit(&"child".into()));
    fs::write(
        cwd.join(".ertangle").join("config.toml"),
        "[limits]\ntree_usd = 30.0\n",
    )
    .unwrap();
    assert!(!shared.still_over_limit(&"child".into()));
    assert_eq!(lock(&shared.inner).state.sessions["child"].limit_hit, None);
}

#[test]
fn acp_prepends_collab_instructions_to_first_prompt_only_and_hides_from_user_prompt_event() {
    use std::os::unix::fs::PermissionsExt;

    let shared = test_shared();
    let dir = temp_cwd();
    fs::create_dir_all(dir.join(".ertangle")).unwrap();
    let inbox_file = dir.join("acp_prompts.jsonl");
    let script = dir.join("fake_acp.sh");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"protocolVersion":1,"agentCapabilities":{{}}}}}}\n' "$id"
      ;;
    *'"method":"session/new"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"sessionId":"acp-fake"}}}}\n' "$id"
      ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' "$line" >> "{}"
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"stopReason":"end_turn"}}}}\n' "$id"
      ;;
  esac
done
"#,
            inbox_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        dir.join(".ertangle/config.toml"),
        format!(
            "[collab]\ninstructions = true\n[agents.antigravity]\nbin = {:?}\n",
            script.to_string_lossy()
        ),
    )
    .unwrap();

    // Without trust the project's program is not used, and the user is told so.
    let resolved = crate::config::Config::load(&config_dir(), &dir).resolve(
        &AgentKind::Antigravity,
        &Role::Worker,
        None,
        None,
        &[],
        None,
    );
    assert_eq!(resolved.bin, None);
    add_session(
        &shared,
        "ses_note",
        "note",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let note = || {
        handlers::session::note_ignored_project_keys(&shared, "ses_note", &config_dir(), &dir);
        let mut inner = lock(&shared.inner);
        let session = inner.state.sessions.get_mut("ses_note").unwrap();
        session.status_note.take()
    };
    assert!(note().unwrap().contains("agents.antigravity.bin"));
    crate::config::test_trust::add(&dir);
    assert_eq!(note(), None);

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::Antigravity),
            cwd: Some(dir.to_string_lossy().to_string()),
            label: Some("worker/acp-t20".into()),
            role: Some(Role::Worker),
            prompt: Some("只做第一件事".into()),
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: None,
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        }),
    );

    // Wait for fake_acp.sh to receive the first session/prompt.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if inbox_file.is_file()
            && fs::read_to_string(&inbox_file)
                .unwrap_or_default()
                .lines()
                .count()
                >= 1
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    // Send a second prompt and verify the preamble is not attached again.
    shared.handle(
        &tx,
        Request::Prompt {
            session: "worker/acp-t20".into(),
            text: "只做第二件事".into(),
            attachments: vec![],
            queue: false,
        },
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if fs::read_to_string(&inbox_file)
            .unwrap_or_default()
            .lines()
            .count()
            >= 2
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let raw = fs::read_to_string(&inbox_file).expect("應收到兩則 session/prompt");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 2, "{raw}");
    let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    let first_text = first["params"]["prompt"][0]["text"].as_str().unwrap();
    assert!(
        first_text.contains("[ertangle collaboration instructions]")
            && first_text.contains("worker/acp-t20"),
        "{first_text}"
    );
    assert!(first_text.ends_with("只做第一件事"), "{first_text}");

    let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    let second_text = second["params"]["prompt"][0]["text"].as_str().unwrap();
    assert_eq!(second_text, "只做第二件事");

    // Check UserPrompt event and transcript: only contains the user's original text, not collaboration instructions.
    drop(rx);
    let inner = lock(&shared.inner);
    let sid = inner.state.resolve_session_id("worker/acp-t20").unwrap();
    let transcript: Vec<String> = inner.state.transcripts[&sid].iter().cloned().collect();
    let joined = transcript.join("\n");
    assert!(joined.contains("❯ 只做第一件事"), "{joined}");
    assert!(joined.contains("❯ 只做第二件事"), "{joined}");
    assert!(!joined.contains("[ertangle 協作說明]"), "{joined}");
    drop(inner);

    let (tx_k, _rx_k) = client_channel(None);
    shared.handle(
        &tx_k,
        Request::Kill {
            session: "worker/acp-t20".into(),
        },
    );
}

#[test]
fn clear_refuses_busy_and_missing_sessions_without_changing_state() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_busy",
        "worker/busy",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );
    let seq = lock(&shared.inner).seq;

    let (tx, rx) = client_channel(None);
    for id in ["ses_busy", "ses_missing"] {
        shared.handle(
            &tx,
            Request::Clear {
                session: id.into(),
                force: false,
            },
        );
    }
    let errors: Vec<String> = rx
        .try_iter()
        .map(|f| match f {
            Frame::Error { message } => message,
            other => panic!("應回錯誤，得到 {other:?}"),
        })
        .collect();
    assert_eq!(errors.len(), 2);
    assert!(errors[0].contains("忙碌"), "{}", errors[0]);
    assert!(errors[1].contains("找不到"), "{}", errors[1]);
    let inner = lock(&shared.inner);
    assert_eq!(inner.seq, seq, "拒絕時不該送出任何事件");
    assert!(inner.sessions.contains_key("ses_busy"), "控制把手應保留");
}

#[test]
fn auto_compact_sends_once_when_idle_over_threshold_then_skips_its_own_turn() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_ac",
        "worker/ac",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &dir,
    );
    shared.emit(Event::SessionCommands {
        session: "ses_ac".into(),
        commands: vec!["compact".into()],
        details: Vec::new(),
    });
    shared.emit(Event::SessionContext {
        session: "ses_ac".into(),
        used: 90_000,
        window: Some(100_000),
    });

    assert!(shared.auto_compact_if_needed(&"ses_ac".to_string()));
    assert_eq!(ctl.inputs(), vec!["/compact".to_string()]);
    // Compact turn ends (Idle again): only clears the flag, does not re-send.
    assert!(!shared.auto_compact_if_needed(&"ses_ac".to_string()));
    assert_eq!(ctl.inputs().len(), 1);
}

#[test]
fn idle_compact_sweep_runs_once_per_idle_backs_off_on_failure_and_resets_on_new_turn() {
    let shared = test_shared();
    let dir = temp_cwd();
    std::fs::create_dir_all(dir.join(".ertangle")).unwrap();
    std::fs::write(
        dir.join(".ertangle/config.toml"),
        "[auto_compact]\nidle_minutes = 45\nidle_min_tokens = 150000\n",
    )
    .unwrap();

    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_ic",
        "coord/ic",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &dir,
    );
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses_ic") {
        s.role = ertangle_core::Role::Coordinator;
    }
    shared.emit(Event::SessionStatus {
        session: "ses_ic".into(),
        status: SessionStatus::Busy,
    });
    shared.emit(Event::SessionStatus {
        session: "ses_ic".into(),
        status: SessionStatus::Idle,
    });
    shared.emit(Event::SessionCommands {
        session: "ses_ic".into(),
        commands: vec!["compact".into()],
        details: Vec::new(),
    });
    shared.emit(Event::SessionContext {
        session: "ses_ic".into(),
        used: 160_000,
        window: Some(1_000_000),
    });

    // Failing to send emits events at the real time, so the last turn must really be in the past.
    let last_turn = ertangle_core::now_millis() - 46 * 60_000;
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses_ic") {
        s.last_turn_ms = Some(last_turn);
    }
    let at_46m = last_turn + 46 * 60_000;

    // 1. Failed send clears flags and backs off for half of the 14 minutes the cache stays warm.
    ctl.fail_send
        .store(true, std::sync::atomic::Ordering::SeqCst);
    shared.idle_compact_sweep_at(at_46m);
    assert!(ctl.inputs().is_empty());
    {
        let inner = lock(&shared.inner);
        assert!(!inner.auto_compacting.contains("ses_ic"));
        assert!(!inner.idle_compacted.contains("ses_ic"));
        assert_eq!(
            inner.idle_compact_backoff_until.get("ses_ic"),
            Some(&(at_46m + 7 * 60_000))
        );
        // The failed send is not a turn, so the session stays due.
        assert_eq!(inner.state.sessions["ses_ic"].last_turn_ms, Some(last_turn));
    }

    // Retrying 1 minute later still backs off even when send would succeed.
    ctl.fail_send
        .store(false, std::sync::atomic::Ordering::SeqCst);
    shared.idle_compact_sweep_at(at_46m + 60_000);
    assert!(ctl.inputs().is_empty());

    // 2. After the backoff expires (still before 60m TTL), sweep sends once.
    let at_53m = at_46m + 7 * 60_000;
    shared.idle_compact_sweep_at(at_53m);
    assert_eq!(ctl.inputs(), vec!["/compact".to_string()]);

    // Compact turn finishes (Busy -> Idle); same idle period must not re-compact.
    let sid = "ses_ic".to_string();
    shared.ingest(
        &sid,
        ertangle_adapter::AgentEvent::Status(SessionStatus::Busy),
    );
    shared.ingest(
        &sid,
        ertangle_adapter::AgentEvent::Status(SessionStatus::Idle),
    );
    shared.idle_compact_sweep_at(at_53m + 60_000);
    assert_eq!(ctl.inputs().len(), 1);

    // 3. A new user turn clears idle_compacted (and backoff) so the next idle stretch is eligible.
    shared.ingest(
        &sid,
        ertangle_adapter::AgentEvent::Status(SessionStatus::Busy),
    );
    shared.ingest(
        &sid,
        ertangle_adapter::AgentEvent::Status(SessionStatus::Idle),
    );
    let new_turn_ms = lock(&shared.inner)
        .state
        .sessions
        .get("ses_ic")
        .and_then(|s| s.last_turn_ms)
        .unwrap();
    shared.idle_compact_sweep_at(new_turn_ms + 46 * 60_000);
    assert_eq!(ctl.inputs().len(), 2);
}

#[test]
fn web_client_gets_the_cold_hint_threshold_of_each_project() {
    let shared = test_shared();
    let (custom, plain) = (temp_cwd(), temp_cwd());
    std::fs::create_dir_all(custom.join(".ertangle")).unwrap();
    std::fs::write(
        custom.join(".ertangle/config.toml"),
        "[auto_compact]\ncold_hint_min_tokens = 81234\n",
    )
    .unwrap();
    for (id, dir) in [("ses_custom", &custom), ("ses_plain", &plain)] {
        let ctl = MockCtl::default();
        add_session(&shared, id, id, SessionStatus::Idle, ctl.as_ctl(), dir);
    }
    let root = lock(&shared.inner).state.sessions["ses_custom"]
        .project_root()
        .to_string();
    let hints = |client: &str| {
        let (tx, mut rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::Hello {
                client: client.into(),
                since: None,
                token: None,
                epoch: None,
                caps: Vec::new(),
            },
        );
        match rx.next() {
            Some(Frame::Ready {
                cold_hint_by_project,
                ..
            }) => cold_hint_by_project,
            other => panic!("expected Ready, got {other:?}"),
        }
    };
    assert_eq!(hints("web"), [(root, 81_234)].into());
    assert!(hints("cli").is_empty());
}

#[test]
fn idle_compact_retry_always_falls_before_the_cache_expires() {
    use crate::compact::{idle_compact_retry_delay, IDLE_COMPACT_RETRY_DELAY_MS};
    let min = 60_000;
    assert_eq!(
        idle_compact_retry_delay(Some(0), 5 * min),
        IDLE_COMPACT_RETRY_DELAY_MS
    );
    for idle in 5..=crate::config::AUTO_COMPACT_MAX_IDLE_MINUTES {
        let retry_at = idle * min + idle_compact_retry_delay(Some(0), idle * min);
        // One 60 s sweep still fits between the retry time and the expiry.
        assert!(
            retry_at + min <= ertangle_core::CACHE_COLD_TTL_MS,
            "idle_minutes = {idle}"
        );
    }
    // Already expired: nothing left to wait for.
    assert_eq!(idle_compact_retry_delay(Some(0), 61 * min), 0);
}

fn checkpoint_session(shared: &Arc<Shared>, ctl: &MockCtl, dir: &std::path::Path, cmds: &[&str]) {
    checkpoint_session_of(shared, ctl, dir, cmds, ertangle_core::AgentKind::ClaudeCode);
}

fn checkpoint_session_of(
    shared: &Arc<Shared>,
    ctl: &MockCtl,
    dir: &std::path::Path,
    cmds: &[&str],
    kind: ertangle_core::AgentKind,
) {
    add_session(
        shared,
        "ses_cp",
        "worker/cp",
        SessionStatus::Busy,
        ctl.as_ctl(),
        dir,
    );
    if let Some(sess) = lock(&shared.inner).state.sessions.get_mut("ses_cp") {
        sess.kind = kind;
    }
    shared.emit(Event::SessionCommands {
        session: "ses_cp".into(),
        commands: cmds.iter().map(|c| c.to_string()).collect(),
        details: Vec::new(),
    });
}

fn ingest_context(shared: &Arc<Shared>, used: u64) {
    shared.ingest(
        &"ses_cp".to_string(),
        AgentEvent::Context {
            used,
            window: Some(100_000),
        },
    );
}

#[test]
fn mid_turn_checkpoint_nudges_once_then_compacts_and_resumes() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    checkpoint_session(&shared, &ctl, &dir, &["compact"]);
    let sid = "ses_cp".to_string();

    // Under threshold: nothing.
    ingest_context(&shared, 50_000);
    assert!(ctl.inputs().is_empty());

    // Over threshold while busy: exactly one steering prompt, even on repeated context events.
    ingest_context(&shared, 85_000);
    ingest_context(&shared, 90_000);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert_eq!(inputs[0], crate::compact::checkpoint_prompt(85_000));
    assert!(lock(&shared.inner).resume_after_compact.contains(&sid));

    // Turn ends: context still over threshold, so `/compact` is sent.
    shared.ingest(&sid, AgentEvent::Status(SessionStatus::Idle));
    assert_eq!(ctl.inputs().get(1).map(String::as_str), Some("/compact"));
    assert!(!lock(&shared.inner).checkpoint_nudged.contains(&sid));

    // Context events during the compact turn do not nudge again.
    ingest_context(&shared, 92_000);
    assert_eq!(ctl.inputs().len(), 2);

    // Compact turn ends: resume prompt sent once, flags cleared.
    shared.emit(Event::SessionContext {
        session: sid.clone(),
        used: 20_000,
        window: Some(100_000),
    });
    shared.ingest(&sid, AgentEvent::Status(SessionStatus::Idle));
    assert_eq!(
        ctl.inputs().get(2).map(String::as_str),
        Some(crate::compact::RESUME_PROMPT)
    );
    assert!(!lock(&shared.inner).resume_after_compact.contains(&sid));

    // Resume turn ends under threshold: nothing more is sent.
    shared.ingest(&sid, AgentEvent::Status(SessionStatus::Idle));
    assert_eq!(ctl.inputs().len(), 3);
}

#[test]
fn mid_turn_checkpoint_skips_agents_without_compact_command() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    checkpoint_session(&shared, &ctl, &dir, &["model"]);
    ingest_context(&shared, 95_000);
    assert!(ctl.inputs().is_empty());
    assert!(lock(&shared.inner).checkpoint_nudged.is_empty());
}

#[test]
fn mid_turn_checkpoint_skips_acp_agents() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    checkpoint_session_of(
        &shared,
        &ctl,
        &dir,
        &["compact"],
        ertangle_core::AgentKind::Antigravity,
    );
    ingest_context(&shared, 95_000);
    assert!(ctl.inputs().is_empty());
    assert!(lock(&shared.inner).checkpoint_nudged.is_empty());
}

#[test]
fn mid_turn_checkpoint_flags_cleared_when_session_ends() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    checkpoint_session(&shared, &ctl, &dir, &["compact"]);
    ingest_context(&shared, 90_000);
    assert_eq!(ctl.inputs().len(), 1);
    shared.ingest(
        &"ses_cp".to_string(),
        AgentEvent::Status(SessionStatus::Failed),
    );
    let inner = lock(&shared.inner);
    assert!(inner.checkpoint_nudged.is_empty());
    assert!(inner.resume_after_compact.is_empty());
}

// ---- T19: Prompt queuing moved to daemon ----

#[test]
fn queue_flushes_one_at_a_time_when_idle_even_without_clients() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_q",
        "worker/q",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );

    let (tx, rx) = client_channel(None);
    for text in ["first prompt", "second prompt"] {
        shared.handle(
            &tx,
            Request::Prompt {
                session: "ses_q".into(),
                text: text.into(),
                attachments: vec![],
                queue: true,
            },
        );
    }
    drop(tx);
    drop(rx);
    // Confirm no clients are connected
    assert!(lock(&shared.inner).clients.is_empty());
    assert!(ctl.inputs().is_empty(), "Busy 時不應立刻送出");
    assert_eq!(
        lock(&shared.inner).state.queues.get("ses_q"),
        Some(&vec![
            "first prompt".to_string(),
            "second prompt".to_string()
        ])
    );

    // First return to Idle: sends only the first item, status becomes Busy, second item remains in queue
    shared.ingest(
        &"ses_q".to_string(),
        AgentEvent::Status(SessionStatus::Idle),
    );
    assert_eq!(ctl.inputs(), vec!["first prompt".to_string()]);
    assert_eq!(
        lock(&shared.inner).state.queues.get("ses_q"),
        Some(&vec!["second prompt".to_string()])
    );
    assert_eq!(
        lock(&shared.inner).state.sessions["ses_q"].status,
        SessionStatus::Busy
    );

    // Second return to Idle: sends the second item, queue empties and key is removed from `State.queues`
    shared.ingest(
        &"ses_q".to_string(),
        AgentEvent::Status(SessionStatus::Idle),
    );
    assert_eq!(
        ctl.inputs(),
        vec!["first prompt".to_string(), "second prompt".to_string()]
    );
    assert!(!lock(&shared.inner).state.queues.contains_key("ses_q"));
}

#[test]
fn a_queued_prompt_keeps_the_time_it_was_sent() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_q",
        "worker/q",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );
    let (tx, _rx) = client_channel(None);
    let before = now_millis();
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_q".into(),
            text: "later".into(),
            attachments: vec![],
            queue: true,
        },
    );
    let after = now_millis();
    // The queue survives a clear.
    shared.emit(Event::SessionCleared {
        session: "ses_q".into(),
    });
    std::thread::sleep(Duration::from_millis(20));

    shared.ingest(
        &"ses_q".to_string(),
        AgentEvent::Status(SessionStatus::Idle),
    );

    assert_eq!(ctl.inputs(), ["later"]);
    let inner = lock(&shared.inner);
    let entry = inner.state.prompt_logs["ses_q"].entries.back().unwrap();
    assert!((before..=after).contains(&entry.sent_ms), "{entry:?}");
}

#[test]
fn queue_true_on_idle_session_with_empty_queue_sends_immediately() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_idle",
        "worker/idle",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &dir,
    );

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_idle".into(),
            text: "run now".into(),
            attachments: vec![],
            queue: true,
        },
    );
    let reply = rx.try_iter().next().unwrap();
    assert!(matches!(reply, Frame::Ok { note: None }));
    assert_eq!(ctl.inputs(), vec!["run now".to_string()]);
    assert!(!lock(&shared.inner).state.queues.contains_key("ses_idle"));
}

#[test]
fn queue_clears_when_session_fails_or_exits() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_fail",
        "worker/fail",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );

    let (tx, _rx) = client_channel(None);
    for text in ["p1", "p2"] {
        shared.handle(
            &tx,
            Request::Prompt {
                session: "ses_fail".into(),
                text: text.into(),
                attachments: vec![],
                queue: true,
            },
        );
    }
    assert_eq!(lock(&shared.inner).state.queues["ses_fail"].len(), 2);

    // Session exits with failure: queue is cleared, key removed from `State.queues`, and a SessionNote is left
    shared.ingest(
        &"ses_fail".to_string(),
        AgentEvent::Status(SessionStatus::Failed),
    );
    let inner = lock(&shared.inner);
    assert!(!inner.queues.contains_key("ses_fail"));
    assert!(!inner.state.queues.contains_key("ses_fail"));
    let note = inner.state.sessions["ses_fail"]
        .status_note
        .as_deref()
        .unwrap_or("");
    assert!(note.contains("丟棄 2 則排隊 prompt"), "note={note}");
}

#[test]
fn queue_pop_clear_and_cap_20() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_cap",
        "worker/cap",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );

    let (tx, rx) = client_channel(None);
    for i in 1..=20 {
        shared.handle(
            &tx,
            Request::Prompt {
                session: "ses_cap".into(),
                text: format!("item-{i}"),
                attachments: vec![],
                queue: true,
            },
        );
        assert!(matches!(rx.try_iter().next(), Some(Frame::Ok { .. })));
    }
    // The 21st item should return an error
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_cap".into(),
            text: "overflow".into(),
            attachments: vec![],
            queue: true,
        },
    );
    match rx.try_iter().next() {
        Some(Frame::Error { message }) => assert!(message.contains("20"), "{message}"),
        other => panic!("expected error, got {other:?}"),
    }
    assert_eq!(lock(&shared.inner).state.queues["ses_cap"].len(), 20);

    // QueuePop retrieves the last item (item-20)
    shared.handle(
        &tx,
        Request::QueuePop {
            session: "ses_cap".into(),
        },
    );
    assert!(matches!(rx.try_iter().next(), Some(Frame::Ok { note: Some(n) }) if n == "item-20"));
    assert_eq!(lock(&shared.inner).state.queues["ses_cap"].len(), 19);

    // QueueClear empties everything
    shared.handle(
        &tx,
        Request::QueueClear {
            session: "ses_cap".into(),
        },
    );
    match rx.try_iter().next() {
        Some(Frame::Ok { note: Some(n) }) => assert!(n.contains("19"), "{n}"),
        other => panic!("unexpected reply: {other:?}"),
    }
    assert!(!lock(&shared.inner).state.queues.contains_key("ses_cap"));

    // QueuePop on empty queue returns `note: None`
    shared.handle(
        &tx,
        Request::QueuePop {
            session: "ses_cap".into(),
        },
    );
    assert!(matches!(
        rx.try_iter().next(),
        Some(Frame::Ok { note: None })
    ));
}

#[test]
fn queue_changed_updates_state_and_old_snapshot_parses_and_hides_attachment_data_from_log() {
    let dir = temp_cwd();
    let log = dir.join("events.jsonl");
    let shared = Shared::restore(&log, PolicyEngine::default(), dir.clone(), None).unwrap();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_att",
        "worker/att",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );

    let secret_text = "SUPER_SECRET_ATTACHMENT_BODY_12345";
    let secret_data = "U1VQRVJfU0VDUkVUX0JBU0U2NF9EQVRB";
    let att = ertangle_core::Attachment {
        name: "foo.rs".into(),
        mime: "text/plain".into(),
        path: Some("/tmp/foo.rs".into()),
        text: Some(secret_text.into()),
        data: Some(secret_data.into()),
        size: secret_text.len() as u64,
        raw_prompt: Some("請看 @foo.rs".into()),
    };

    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_att".into(),
            text: "請看 foo.rs".into(),
            attachments: vec![att],
            queue: true,
        },
    );
    shared.flush_log();

    // `State.queues` stores the raw input text (including `@foo.rs`)
    assert_eq!(
        shared.snapshot().queues.get("ses_att"),
        Some(&vec!["請看 @foo.rs".to_string()])
    );

    // Event log must not contain attachment `text` or `data` contents
    let raw_log = fs::read_to_string(&log).unwrap();
    assert!(
        !raw_log.contains(secret_text),
        "attachment text leaked into log: {raw_log}"
    );
    assert!(
        !raw_log.contains(secret_data),
        "attachment data leaked into log: {raw_log}"
    );
    assert!(raw_log.contains("請看 @foo.rs"));

    // Legacy snapshot format (without `queues` field) still deserializes cleanly
    let old_state_json = r#"{
        "seq": 5,
        "sessions": {},
        "tasks": {},
        "messages": [],
        "pending_permissions": {},
        "transcripts": {}
    }"#;
    let parsed: State = serde_json::from_str(old_state_json).expect("舊快照應可解析");
    assert_eq!(parsed.seq, 5);
    assert!(parsed.queues.is_empty());
}

// ---- T17 x T19: Queuing when over budget ----

#[test]
fn over_budget_holds_queue_rejects_new_prompts_and_resumes_after_raise() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_ob",
        "worker/ob",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &dir,
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_ob".into(),
            text: "queued before limit".into(),
            attachments: vec![],
            queue: true,
        },
    );
    while rx.rx.try_recv().is_ok() {}

    // Over limit: returning to Idle does not send queued prompts.
    shared.emit(Event::SessionOverBudget {
        session: "ses_ob".into(),
        spent: 1.0,
        limit: 1.0,
        limit_kind: LimitKind::Usd,
        interrupted: false,
    });
    shared.ingest(
        &"ses_ob".to_string(),
        AgentEvent::Status(SessionStatus::Idle),
    );
    assert!(ctl.inputs().is_empty(), "超限時不應送出排隊的 prompt");
    assert!(lock(&shared.inner).state.queues.contains_key("ses_ob"));

    // While over limit, new prompts (immediate or queued) are rejected and the queue is unchanged.
    for queue in [false, true] {
        shared.handle(
            &tx,
            Request::Prompt {
                session: "ses_ob".into(),
                text: "new".into(),
                attachments: vec![],
                queue,
            },
        );
    }
    let mut errors = 0;
    while let Ok(frame) = rx.rx.try_recv() {
        if format!("{frame:?}").contains("over_budget") {
            errors += 1;
        }
    }
    assert_eq!(errors, 2);
    assert_eq!(
        lock(&shared.inner).state.queues.get("ses_ob").map(Vec::len),
        Some(1)
    );

    // Raise limit: held prompts resume sending.
    shared.handle(
        &tx,
        Request::SessionBudget {
            session: "ses_ob".into(),
            budget_usd: 5.0,
        },
    );
    assert_eq!(ctl.inputs(), vec!["queued before limit".to_string()]);
    assert!(!lock(&shared.inner).state.queues.contains_key("ses_ob"));
}

// ---- T22: Shared worktree removal ----

fn rm(shared: &Arc<Shared>, id: &str, force: bool) -> Frame {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionRemove {
            session: id.into(),
            force,
        },
    );
    rx.rx.try_recv().expect("rm 應有回覆")
}

/// A and handed-off B share A's worktree and branch; both have exited and the branch is merged.
fn shared_pair(tag: &str) -> (Arc<Shared>, PathBuf, Session) {
    let repo = temp_repo(tag);
    let shared = Shared::restore(
        Path::new("/dev/null"),
        PolicyEngine::default(),
        repo.clone(),
        None,
    )
    .unwrap();
    let a = wt_session(&repo, "ses_a");
    let mut b = a.clone();
    b.id = "ses_b".into();
    b.label = "w/ses_a→claude".into();
    shared.emit(Event::SessionStarted { session: a.clone() });
    shared.emit(Event::SessionStarted { session: b });
    (shared, repo, a)
}

#[test]
fn removing_shared_worktree_keeps_it_until_last_session() {
    let (shared, repo, a) = shared_pair("t22a");
    let branch = a.branch.clone().unwrap();

    let f = rm(&shared, "ses_a", false);
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    assert!(format!("{f:?}").contains("保留"), "{f:?}");
    assert!(Path::new(&a.cwd).exists(), "還有 B 參照，worktree 要保留");
    assert!(crate::git::branch_exists(&repo, &branch));

    let f = rm(&shared, "ses_b", false);
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    assert!(!Path::new(&a.cwd).exists());
    assert!(!crate::git::branch_exists(&repo, &branch));
    let inner = lock(&shared.inner);
    assert!(!inner.state.sessions.contains_key("ses_a"));
    assert!(!inner.state.sessions.contains_key("ses_b"));
}

#[test]
fn removing_session_whose_branch_and_worktree_are_gone_succeeds() {
    let (shared, repo, a) = shared_pair("t22b");
    // State left by legacy behavior: worktree and branch are already deleted, session record remains.
    remove_worktree(&repo, &a, false).unwrap();
    assert!(gc_block_reason(&repo, &a).is_none());
    // Deleting again is not an error (skips when branch does not exist).
    remove_worktree(&repo, &a, false).unwrap();
    for id in ["ses_a", "ses_b"] {
        let f = rm(&shared, id, false);
        assert!(matches!(f, Frame::Ok { .. }), "{id}: {f:?}");
    }
    assert!(lock(&shared.inner).state.sessions.is_empty());
}

/// Adds a session whose state says `status` but which has no control handle, simulating an agent
/// process that vanished without an exit event (e.g. an ACP prompt timeout).
fn add_orphan_session(shared: &Arc<Shared>, id: &str, status: SessionStatus) {
    let dir = temp_cwd();
    add_session(
        shared,
        id,
        "coordinator/orphan",
        status,
        MockCtl::default().as_ctl(),
        &dir,
    );
    lock(&shared.inner).sessions.remove(id);
}

#[test]
fn removing_stale_live_session_without_control_is_allowed() {
    let shared = test_shared();
    add_orphan_session(&shared, "ses_orphan", SessionStatus::Idle);
    let f = rm(&shared, "ses_orphan", false);
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    assert!(!lock(&shared.inner)
        .state
        .sessions
        .contains_key("ses_orphan"));
}

#[test]
fn kill_marks_stale_live_session_exited_and_then_removable() {
    let shared = test_shared();
    add_orphan_session(&shared, "ses_orphan", SessionStatus::Idle);
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Kill {
            session: "ses_orphan".into(),
        },
    );
    assert!(matches!(
        rx.rx.try_recv().expect("kill reply"),
        Frame::Ok { .. }
    ));
    assert_eq!(
        lock(&shared.inner)
            .state
            .sessions
            .get("ses_orphan")
            .map(|s| s.status),
        Some(SessionStatus::Exited)
    );
    assert!(matches!(rm(&shared, "ses_orphan", false), Frame::Ok { .. }));
}

#[test]
fn removing_starting_session_without_control_is_still_blocked() {
    let shared = test_shared();
    add_orphan_session(&shared, "ses_start", SessionStatus::Starting);
    let f = rm(&shared, "ses_start", false);
    assert!(matches!(f, Frame::Error { .. }), "{f:?}");
    assert!(lock(&shared.inner).state.sessions.contains_key("ses_start"));
}

#[test]
fn missing_branch_with_worktree_dir_still_blocks_without_force() {
    let repo = temp_repo("t22c");
    let s = wt_session(&repo, "ses_c");
    // Remove only the branch; directory remains.
    git(&repo, &["worktree", "remove", &s.cwd]);
    fs::create_dir_all(&s.cwd).unwrap();
    git(&repo, &["branch", "-D", s.branch.as_deref().unwrap()]);
    let reason = gc_block_reason(&repo, &s).expect("目錄還在時要擋下");
    assert!(reason.contains("分支不存在"), "{reason}");
}

#[test]
fn gc_cleans_shared_worktree_once() {
    let (shared, repo, a) = shared_pair("t22d");
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::WorktreeGc {
            session: None,
            force: false,
        },
    );
    let note = format!("{:?}", rx.rx.try_recv().unwrap());
    assert!(note.contains("已清理 1 個"), "{note}");
    assert!(!note.contains("略過"), "{note}");
    assert!(!Path::new(&a.cwd).exists());
    assert!(!crate::git::branch_exists(
        &repo,
        a.branch.as_deref().unwrap()
    ));

    // Run again: nothing left to clean, no error.
    shared.handle(
        &tx,
        Request::WorktreeGc {
            session: None,
            force: false,
        },
    );
    let note = format!("{:?}", rx.rx.try_recv().unwrap());
    assert!(
        note.contains("已清理 0 個") && !note.contains("略過"),
        "{note}"
    );
    // After gc, both sessions can be removed normally via rm.
    for id in ["ses_a", "ses_b"] {
        assert!(matches!(rm(&shared, id, false), Frame::Ok { .. }));
    }
}

// -----------------------------------------------------------------------
// T25: Nudge unread messages after finishing work; budget check applies to actual recipient
// -----------------------------------------------------------------------

fn nudge_setup(status: SessionStatus) -> (Arc<Shared>, MockCtl) {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(&shared, "ses_n", "worker/n", status, ctl.as_ctl(), &dir);
    (shared, ctl)
}

fn send_to_n(shared: &Arc<Shared>, kind: MsgKind, body: &str) -> String {
    shared
        .deliver_message(
            Some("human".into()),
            Target::Direct("ses_n".into()),
            kind,
            body.into(),
            None,
        )
        .expect("送出應成功")
}

fn go_idle(shared: &Arc<Shared>) {
    shared.ingest(
        &"ses_n".to_string(),
        AgentEvent::Status(SessionStatus::Idle),
    );
}

#[test]
fn busy_recipient_gets_one_nudge_after_returning_to_idle() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let id = send_to_n(&shared, MsgKind::Chat, "ping");
    assert!(ctl.inputs().is_empty(), "Busy 時不應送 prompt");
    go_idle(&shared);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains(&id), "{}", inputs[0]);
    // Each message is nudged only once
    go_idle(&shared);
    assert_eq!(ctl.inputs().len(), 1);
}

#[test]
fn recipient_that_cannot_be_nudged_yet_is_told_once_idle() {
    for status in [SessionStatus::WaitingApproval, SessionStatus::Starting] {
        let (shared, ctl) = nudge_setup(status);
        let id = send_to_n(&shared, MsgKind::Chat, "ping");
        assert!(ctl.inputs().is_empty(), "{status:?}");
        go_idle(&shared);
        let inputs = ctl.inputs();
        assert_eq!(inputs.len(), 1, "{status:?}");
        assert!(inputs[0].contains(&id), "{status:?}: {}", inputs[0]);
    }
}

#[test]
fn message_to_idle_session_with_queued_prompts_is_announced_after_them() {
    let (shared, ctl) = nudge_setup(SessionStatus::Idle);
    lock(&shared.inner).queues.insert(
        "ses_n".into(),
        std::collections::VecDeque::from([crate::QueuedPrompt {
            sent_ms: None,
            text: "queued".into(),
            raw_text: "queued".into(),
            attachments: vec![],
            from: None,
        }]),
    );
    let id = send_to_n(&shared, MsgKind::Chat, "ping");
    assert!(ctl.inputs().is_empty());
    go_idle(&shared);
    go_idle(&shared);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 2, "{inputs:?}");
    assert!(inputs[1].contains(&id), "{}", inputs[1]);
}

/// The delivery notes of a direct message from a person to `ses_n`.
fn notes_to_n(shared: &Arc<Shared>, kind: MsgKind) -> Vec<String> {
    shared
        .deliver_message_noted(
            Some("human".into()),
            Target::Direct("ses_n".into()),
            kind,
            "ping".into(),
            None,
            None,
        )
        .expect("送出應成功")
        .1
}

#[test]
fn sender_is_told_what_happens_to_a_direct_message() {
    for (status, kind, expected) in [
        (SessionStatus::Idle, MsgKind::Chat, "已喚醒收件者"),
        (
            SessionStatus::Busy,
            MsgKind::Chat,
            "收件者忙碌中，做完手上的工作後會收到提醒",
        ),
        (
            SessionStatus::WaitingApproval,
            MsgKind::Chat,
            "收件者正在等使用者回應，做完手上的工作後會收到提醒",
        ),
        (
            SessionStatus::Idle,
            MsgKind::Status,
            "僅存入 inbox，不喚醒收件者",
        ),
    ] {
        let (shared, _ctl) = nudge_setup(status);
        assert_eq!(notes_to_n(&shared, kind), [expected], "{status:?} {kind:?}");
    }
}

#[test]
fn sender_is_told_when_a_waiter_took_the_message() {
    let (shared, _ctl) = nudge_setup(SessionStatus::Busy);
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusWait {
            session: "ses_n".into(),
            from: None,
            reply_to: None,
            timeout_ms: 5_000,
            channel: None,
        },
    );
    assert_eq!(
        notes_to_n(&shared, MsgKind::Chat),
        ["已交給收件者等候中的 ertangle_wait"]
    );
}

#[test]
fn sender_is_told_when_the_recipient_is_being_resumed() {
    let (shared, _ctl) = nudge_setup(SessionStatus::Sleeping);
    lock(&shared.inner).sessions.remove("ses_n");
    assert_eq!(
        notes_to_n(&shared, MsgKind::Chat),
        ["收件者休眠中，正在恢復，恢復後會收到提醒"]
    );
}

#[test]
fn ended_recipient_and_broadcast_get_no_reception_note() {
    let (shared, _ctl) = nudge_setup(SessionStatus::Exited);
    let notes = notes_to_n(&shared, MsgKind::Chat);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("已結束"), "{notes:?}");

    let (shared, ctl) = nudge_setup(SessionStatus::Idle);
    let (_, notes) = shared
        .deliver_message_noted(
            Some("human".into()),
            Target::Broadcast,
            MsgKind::Chat,
            "all".into(),
            None,
            Some("*".into()),
        )
        .expect("送出應成功");
    assert_eq!(ctl.inputs().len(), 1);
    assert!(notes.is_empty(), "{notes:?}");
}

fn put_n_over_budget(shared: &Arc<Shared>) {
    shared.emit(Event::SessionOverBudget {
        session: "ses_n".into(),
        spent: 1.0,
        limit: 1.0,
        limit_kind: LimitKind::Usd,
        interrupted: false,
    });
}

fn queue_for_n(shared: &Arc<Shared>) {
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_n".into(),
            text: "queued".into(),
            attachments: vec![],
            queue: true,
        },
    );
    assert_eq!(lock(&shared.inner).queues["ses_n"].len(), 1);
}

#[test]
fn failed_nudge_is_reported_and_retried_at_the_next_idle() {
    let (shared, ctl) = nudge_setup(SessionStatus::Idle);
    ctl.fail_send
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        notes_to_n(&shared, MsgKind::Chat),
        ["無法喚醒收件者，訊息留在 inbox"]
    );
    ctl.fail_send
        .store(false, std::sync::atomic::Ordering::SeqCst);
    go_idle(&shared);
    assert_eq!(ctl.inputs().len(), 1);
}

#[test]
fn paused_session_with_queued_prompts_is_still_woken() {
    let (shared, ctl) = nudge_setup(SessionStatus::Sleeping);
    queue_for_n(&shared);
    assert_eq!(notes_to_n(&shared, MsgKind::Chat), ["已喚醒收件者"]);
    assert_eq!(ctl.wake_count(), 1);
    assert_eq!(ctl.inputs().len(), 1);
}

#[test]
fn emptying_the_queue_of_an_idle_session_announces_held_messages() {
    for request in [
        Request::QueueClear {
            session: "ses_n".into(),
        },
        Request::QueuePop {
            session: "ses_n".into(),
        },
    ] {
        let (shared, ctl) = nudge_setup(SessionStatus::Busy);
        queue_for_n(&shared);
        // Idle with a leftover prompt, as after a failed flush.
        shared.emit(Event::SessionStatus {
            session: "ses_n".into(),
            status: SessionStatus::Idle,
        });
        let id = send_to_n(&shared, MsgKind::Chat, "ping");
        assert!(ctl.inputs().is_empty());
        let (tx, _rx) = client_channel(None);
        shared.handle(&tx, request);
        let inputs = ctl.inputs();
        assert_eq!(inputs.len(), 1, "{inputs:?}");
        assert!(inputs[0].contains(&id), "{}", inputs[0]);
    }
}

#[test]
fn unread_message_is_still_announced_after_a_failed_turn() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let id = send_to_n(&shared, MsgKind::Chat, "ping");
    shared.ingest(
        &"ses_n".to_string(),
        AgentEvent::Status(SessionStatus::Failed),
    );
    shared.ingest(
        &"ses_n".to_string(),
        AgentEvent::Status(SessionStatus::Busy),
    );
    go_idle(&shared);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert!(inputs[0].contains(&id), "{}", inputs[0]);
}

#[test]
fn message_to_an_over_budget_session_is_announced_after_raising_the_budget() {
    let (shared, ctl) = nudge_setup(SessionStatus::Idle);
    put_n_over_budget(&shared);
    assert!(notes_to_n(&shared, MsgKind::Chat).is_empty());
    go_idle(&shared);
    assert!(ctl.inputs().is_empty());
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionBudget {
            session: "ses_n".into(),
            budget_usd: 5.0,
        },
    );
    assert_eq!(ctl.inputs().len(), 1);
}

#[test]
fn message_to_a_session_without_quota_is_announced_after_the_reset() {
    let (shared, ctl) = nudge_setup(SessionStatus::Idle);
    exhaust_session_quota(&shared, AgentKind::OpenCode.id());
    assert!(quota_exhausted(&lock(&shared.inner).state, "ses_n"));
    send_to_n(&shared, MsgKind::Chat, "ping");
    go_idle(&shared);
    assert!(ctl.inputs().is_empty());
    lock(&shared.inner).state.quotas.clear();
    go_idle(&shared);
    assert_eq!(ctl.inputs().len(), 1);
}

#[test]
fn waiter_note_does_not_contradict_the_budget_warning() {
    let (shared, _ctl) = nudge_setup(SessionStatus::Busy);
    put_n_over_budget(&shared);
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusWait {
            session: "ses_n".into(),
            from: None,
            reply_to: None,
            timeout_ms: 5_000,
            channel: None,
        },
    );
    assert!(notes_to_n(&shared, MsgKind::Chat).is_empty());
}

#[test]
fn ended_recipient_gets_no_pending_nudge() {
    for status in [SessionStatus::Exited, SessionStatus::Failed] {
        let (shared, _ctl) = nudge_setup(status);
        send_to_n(&shared, MsgKind::Chat, "ping");
        assert!(lock(&shared.inner).pending_nudge.is_empty(), "{status:?}");
    }
}

#[test]
fn two_unread_messages_merge_into_one_nudge() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let a = send_to_n(&shared, MsgKind::Chat, "one");
    let b = send_to_n(&shared, MsgKind::Question, "two");
    go_idle(&shared);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains(&a) && inputs[0].contains(&b));
}

#[test]
fn queued_prompt_goes_before_unread_nudge() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: "ses_n".into(),
            text: "queued".into(),
            attachments: vec![],
            queue: true,
        },
    );
    let id = send_to_n(&shared, MsgKind::Chat, "ping");
    go_idle(&shared);
    assert_eq!(ctl.inputs(), vec!["queued".to_string()]);
    go_idle(&shared);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 2);
    assert!(inputs[1].contains(&id));
}

#[test]
fn read_messages_are_not_nudged() {
    // Consumed by `ertangle_wait`: simulate the same check via inbox read (cursor advance)
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    send_to_n(&shared, MsgKind::Chat, "one");
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusInbox {
            session: "ses_n".into(),
            unread_only: true,
            channel: None,
        },
    );
    assert!(format!("{:?}", rx.try_iter().collect::<Vec<_>>()).contains("one"));
    go_idle(&shared);
    assert!(ctl.inputs().is_empty(), "inbox 已讀不應提醒");

    // A new message arrives after reading: only nudge the new one
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let old = send_to_n(&shared, MsgKind::Chat, "old");
    shared.handle(
        &tx,
        Request::BusInbox {
            session: "ses_n".into(),
            unread_only: true,
            channel: None,
        },
    );
    let new = send_to_n(&shared, MsgKind::Chat, "new");
    go_idle(&shared);
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains(&new) && !inputs[0].contains(&old));
}

#[test]
fn message_taken_by_waiter_is_not_nudged() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusWait {
            session: "ses_n".into(),
            from: None,
            reply_to: None,
            timeout_ms: 5_000,
            channel: None,
        },
    );
    send_to_n(&shared, MsgKind::Chat, "answer");
    let got = rx
        .rx
        .recv_timeout(Duration::from_secs(2))
        .expect("waiter 應收到");
    assert!(format!("{got:?}").contains("answer"));
    go_idle(&shared);
    assert!(ctl.inputs().is_empty());
}

fn deliver_from(shared: &Arc<Shared>, from: &str, body: &str) -> String {
    shared
        .deliver_message(
            Some(from.into()),
            Target::Direct("ses_n".into()),
            MsgKind::Chat,
            body.into(),
            None,
        )
        .expect("送出應成功")
}

fn unread_bodies(shared: &Arc<Shared>) -> String {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusInbox {
            session: "ses_n".into(),
            unread_only: true,
            channel: None,
        },
    );
    format!("{:?}", rx.try_iter().collect::<Vec<_>>())
}

fn wait_from(shared: &Arc<Shared>, from: &str) -> ClientRx {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusWait {
            session: "ses_n".into(),
            from: Some(from.into()),
            reply_to: None,
            timeout_ms: 5_000,
            channel: None,
        },
    );
    rx
}

#[test]
fn filtered_wait_does_not_mark_earlier_other_sender_messages_read() {
    // Fast path: message already in inbox, `from` filter only consumes the newer one
    let (shared, _ctl) = nudge_setup(SessionStatus::Busy);
    deliver_from(&shared, "other", "from-other");
    deliver_from(&shared, "human", "from-human");
    let rx = wait_from(&shared, "human");
    let got = rx.rx.recv_timeout(Duration::from_secs(2)).expect("應收到");
    assert!(format!("{got:?}").contains("from-human"));
    assert!(
        unread_bodies(&shared).contains("from-other"),
        "other 的訊息不應被吞掉"
    );

    // Slow path: waiter parked first; older `other` message must remain unread
    let (shared, _ctl) = nudge_setup(SessionStatus::Busy);
    deliver_from(&shared, "other", "from-other");
    let rx = wait_from(&shared, "human");
    deliver_from(&shared, "human", "from-human");
    let got = rx.rx.recv_timeout(Duration::from_secs(2)).expect("應收到");
    assert!(format!("{got:?}").contains("from-human"));
    assert!(unread_bodies(&shared).contains("from-other"));
}

#[test]
fn filtered_wait_on_oldest_unread_advances_cursor() {
    let (shared, _ctl) = nudge_setup(SessionStatus::Busy);
    deliver_from(&shared, "human", "only");
    let rx = wait_from(&shared, "human");
    rx.rx.recv_timeout(Duration::from_secs(2)).expect("應收到");
    assert!(!unread_bodies(&shared).contains("only"));
}

#[test]
fn status_messages_and_over_budget_sessions_are_not_nudged() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    send_to_n(&shared, MsgKind::Status, "fyi");
    go_idle(&shared);
    assert!(ctl.inputs().is_empty(), "Status 不提醒");

    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("ses_n")
        .unwrap()
        .over_budget = true;
    send_to_n(&shared, MsgKind::Chat, "ping");
    go_idle(&shared);
    assert!(ctl.inputs().is_empty(), "over_budget 不提醒");
}

#[test]
fn ended_session_drops_pending_nudge() {
    let (shared, _ctl) = nudge_setup(SessionStatus::Busy);
    send_to_n(&shared, MsgKind::Chat, "ping");
    assert!(lock(&shared.inner).pending_nudge.contains_key("ses_n"));
    shared.ingest(&"ses_n".to_string(), AgentEvent::Exited(Some(0)));
    assert!(!lock(&shared.inner).pending_nudge.contains_key("ses_n"));
}

#[test]
fn over_budget_note_uses_successor_of_handed_off_session() {
    let shared = test_shared();
    let dir = temp_cwd();
    let old = MockCtl::default();
    let new = MockCtl::default();
    add_session(
        &shared,
        "ses_a",
        "t25",
        SessionStatus::Idle,
        old.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_b",
        "t25→claude",
        SessionStatus::Idle,
        new.as_ctl(),
        &dir,
    );
    mark_handed_off(&shared, "ses_a", "ses_b");
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("ses_b")
        .unwrap()
        .over_budget = true;
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::BusSend {
            from: None,
            to: Target::Direct("t25".into()),
            kind: MsgKind::Chat,
            body: "ping".into(),
            reply_to: None,
            project: None,
        },
    );
    let frames = format!("{:?}", rx.try_iter().collect::<Vec<_>>());
    assert!(frames.contains("over_budget"), "{frames}");
    assert!(new.inputs().is_empty());
}

#[test]
fn raising_budget_sends_nudge_held_while_over_budget() {
    let (shared, ctl) = nudge_setup(SessionStatus::Busy);
    let id = send_to_n(&shared, MsgKind::Chat, "ping");
    shared.emit(Event::SessionOverBudget {
        session: "ses_n".into(),
        spent: 1.0,
        limit: 1.0,
        limit_kind: LimitKind::Usd,
        interrupted: false,
    });
    go_idle(&shared);
    assert!(ctl.inputs().is_empty(), "超限時不提醒");

    let (tx, _rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionBudget {
            session: "ses_n".into(),
            budget_usd: 5.0,
        },
    );
    let inputs = ctl.inputs();
    assert_eq!(inputs.len(), 1, "調高上限後補提醒");
    assert!(inputs[0].contains(&id), "{}", inputs[0]);
}

/// Control handle that records `set_config` calls.
type ConfigCall = (Option<String>, Option<String>);

#[derive(Clone, Default)]
struct ConfigCtl {
    calls: Arc<Mutex<Vec<ConfigCall>>>,
    fail: bool,
}

impl AgentControl for ConfigCtl {
    fn send_input(&self, _text: &str) -> Result<()> {
        Ok(())
    }
    fn cancel(&self) -> Result<()> {
        Ok(())
    }
    fn kill(&self) -> Result<()> {
        Ok(())
    }
    fn resolve_permission(&self, _req: &str, _decision: Decision) -> Result<()> {
        Ok(())
    }
    fn transport(&self) -> &'static str {
        "mock"
    }
    fn set_config(&self, model: Option<&str>, effort: Option<&str>) -> Result<Option<String>> {
        if self.fail {
            anyhow::bail!("不支援");
        }
        self.calls
            .lock()
            .unwrap()
            .push((model.map(str::to_string), effort.map(str::to_string)));
        Ok(model.map(str::to_string))
    }
}

#[test]
fn session_config_switches_model_and_effort_and_records_them() {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl = ConfigCtl::default();
    add_session(
        &shared,
        "s1",
        "w1",
        SessionStatus::Idle,
        Arc::new(ctl.clone()),
        &cwd,
    );

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionConfig {
            session: "w1".into(),
            model: Some("opus".into()),
            effort: Some("high".into()),
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(frames[0], Frame::Ok { .. }), "{frames:?}");
    let s = lock(&shared.inner).state.sessions["s1"].clone();
    assert_eq!(s.model.as_deref(), Some("opus"));
    assert_eq!(s.effort.as_deref(), Some("high"));
    assert_eq!(
        ctl.calls.lock().unwrap()[0],
        (Some("opus".into()), Some("high".into()))
    );

    // Neither given -> error, adapter not called
    shared.handle(
        &tx,
        Request::SessionConfig {
            session: "s1".into(),
            model: None,
            effort: Some("  ".into()),
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(frames[0], Frame::Error { .. }));
    assert_eq!(ctl.calls.lock().unwrap().len(), 1);
}

#[test]
fn session_config_error_leaves_state_untouched() {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl = ConfigCtl {
        fail: true,
        ..Default::default()
    };
    add_session(
        &shared,
        "s1",
        "w1",
        SessionStatus::Idle,
        Arc::new(ctl),
        &cwd,
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::SessionConfig {
            session: "s1".into(),
            model: Some("x".into()),
            effort: None,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(frames[0], Frame::Error { .. }));
    assert!(lock(&shared.inner).state.sessions["s1"].model.is_none());
}

/// Kills and reaps a test child process even when an assertion fails first.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // The child may already have exited; there is nothing to do about errors here.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn kill_bg_proc_refuses_non_descendant_and_terminates_real_child() {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl = MockCtl {
        title_requests: Default::default(),
        permissions: Arc::default(),
        inputs: Arc::new(Mutex::new(Vec::new())),
        wakes: Arc::new(Mutex::new(0)),
        cancels: Arc::new(Mutex::new(0)),
        send_nows: Default::default(),
        fail_send: Default::default(),
    };
    add_session(&shared, "s1", "w1", SessionStatus::Idle, ctl.as_ctl(), &cwd);

    // Simulate MCP server: non-shell child process spawned directly by agent; must not be listed or killed.
    // Both stand-ins outlive any realistic test run, so neither can exit on its own under load.
    let mut mcp = KillOnDrop(
        Command::new("sleep")
            .arg("600")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn mcp stand-in failed"),
    );
    let mcp_pid = mcp.0.id();

    // Simulate tool command: real background process under shell wrapper (`; exit $?` prevents direct shell exec and reports how `sleep` ended).
    let mut wrapper = KillOnDrop(
        Command::new("sh")
            .args(["-c", "sleep 600; exit $?"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sh wrapper failed"),
    );
    let wrapper_pid = wrapper.0.id();
    let root = std::process::id();
    let child_pid = (0..50)
        .find_map(|_| {
            let found = crate::procs::collect_tree(root)
                .into_iter()
                .find(|n| n.ppid == wrapper_pid && n.name == "sleep")
                .map(|n| n.pid);
            if found.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            found
        })
        .expect("sleep under sh wrapper not found");

    let (tx, rx) = client_channel(None);

    // 1. Attempting to kill a random PID not in the session's descendants should be rejected
    shared.handle(
        &tx,
        Request::KillBgProc {
            session: "s1".into(),
            pid: Some(999_999),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(&frames[0], Frame::Error { message } if message.contains("999999")),
        "應拒絕殺死非後代處理程序：{frames:?}"
    );

    // 2. Probing descendant processes should detect the real `child_pid`
    shared.scan_bg_procs_for_session(&"s1".into());
    let procs = lock(&shared.inner).state.sessions["s1"].bg_procs.clone();
    assert!(
        procs.iter().any(|p| p.pid == child_pid),
        "應在 session 的 bg_procs 中探測到子處理程序 PID {child_pid}：{procs:?}"
    );
    assert!(
        !procs
            .iter()
            .any(|p| p.pid == mcp_pid || p.pid == wrapper_pid),
        "MCP 伺服器與 shell wrapper 不應列為背景處理程序：{procs:?}"
    );

    // 2b. Killing the MCP server should be rejected
    shared.handle(
        &tx,
        Request::KillBgProc {
            session: "s1".into(),
            pid: Some(mcp_pid),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(&frames[0], Frame::Error { .. }),
        "應拒絕終止 MCP 伺服器：{frames:?}"
    );

    // 3. Call KillBgProc to terminate the real child process
    shared.handle(
        &tx,
        Request::KillBgProc {
            session: "s1".into(),
            pid: Some(child_pid),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(matches!(&frames[0], Frame::Ok { .. }));

    // After `sleep` is killed by SIGTERM the wrapper exits with 128 + 15; the MCP stand-in must still be running.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        if let Some(status) = wrapper.0.try_wait().expect("wait wrapper failed") {
            break status;
        }
        assert!(std::time::Instant::now() < deadline, "子處理程序未被終止");
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(143), "子處理程序應由 SIGTERM 終止");
    assert!(mcp.0.try_wait().unwrap().is_none(), "MCP 替身不應被終止");
}

#[test]
fn discard_worktree_change_reverts_single_hunk_and_whole_file() {
    let repo = temp_repo("t35_discard");
    let initial: String = (1..=20).map(|i| format!("line {i}\n")).collect();
    fs::write(repo.join("multi.txt"), &initial).unwrap();
    git(&repo, &["add", "multi.txt"]);
    git(&repo, &["commit", "-m", "add multi.txt"]);

    let s = wt_session(&repo, "s_t35");
    let wt = Path::new(&s.cwd);

    // Modify lines 2 and 19 to produce two independent hunks
    let modified: String = (1..=20)
        .map(|i| {
            if i == 2 {
                "line 2 modified\n".to_string()
            } else if i == 19 {
                "line 19 modified\n".to_string()
            } else {
                format!("line {i}\n")
            }
        })
        .collect();
    fs::write(wt.join("multi.txt"), &modified).unwrap();

    let diff = compute_worktree_diff(wt).unwrap();
    let lines: Vec<&str> = diff.lines().collect();
    let hunk_indices: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.starts_with("@@").then_some(i))
        .collect();
    assert_eq!(hunk_indices.len(), 2, "應產生 2 個 hunk：\n{diff}");

    // Build patch for hunk 1 and call `discard_worktree_change`
    let mut patch_lines: Vec<&str> = Vec::new();
    for l in &lines[..hunk_indices[0]] {
        if l.starts_with("diff --git ") || l.starts_with("--- ") || l.starts_with("+++ ") {
            patch_lines.push(*l);
        }
    }
    patch_lines.extend_from_slice(&lines[hunk_indices[0]..hunk_indices[1]]);
    let hunk1_patch = format!("{}\n", patch_lines.join("\n"));

    crate::git::discard_worktree_change(wt, "multi.txt", Some(&hunk1_patch)).unwrap();

    let after_hunk1 = fs::read_to_string(wt.join("multi.txt")).unwrap();
    assert!(
        after_hunk1.contains("line 2\n") && !after_hunk1.contains("line 2 modified"),
        "第 1 個 hunk 應被還原：\n{after_hunk1}"
    );
    assert!(
        after_hunk1.contains("line 19 modified\n"),
        "第 2 個 hunk 應完整保留：\n{after_hunk1}"
    );

    // Test whole-file revert (tracked file)
    crate::git::discard_worktree_change(wt, "multi.txt", None).unwrap();
    let after_whole = fs::read_to_string(wt.join("multi.txt")).unwrap();
    assert_eq!(after_whole, initial);

    // Test whole-file revert for untracked new file and unsafe path rejection
    fs::write(wt.join("untracked.txt"), "new content\n").unwrap();
    assert!(wt.join("untracked.txt").exists());
    crate::git::discard_worktree_change(wt, "untracked.txt", None).unwrap();
    assert!(!wt.join("untracked.txt").exists());

    assert!(crate::git::discard_worktree_change(wt, "../evil.txt", None).is_err());
    assert!(crate::git::discard_worktree_change(wt, ".ertangle/secret", None).is_err());
}

#[test]
fn auto_resumed_note_clears_when_resumed_turn_finishes() {
    let shared = test_shared();
    let session = restart_session("ses-note", SessionStatus::Busy);
    shared.emit(Event::SessionStarted { session });
    shared.emit(Event::SessionNote {
        session: "ses-note".into(),
        note: crate::auto_resumed_note(),
    });
    let note = |sh: &Arc<Shared>| {
        lock(&sh.inner)
            .state
            .sessions
            .get("ses-note")
            .and_then(|s| s.status_note.clone())
    };
    shared.emit(Event::SessionStatus {
        session: "ses-note".into(),
        status: SessionStatus::Busy,
    });
    assert_eq!(note(&shared), Some(crate::auto_resumed_note()));
    shared.emit(Event::SessionStatus {
        session: "ses-note".into(),
        status: SessionStatus::Idle,
    });
    assert_eq!(note(&shared), None, "finished turn counts as progress");

    // Other notes are left alone.
    shared.emit(Event::SessionNote {
        session: "ses-note".into(),
        note: "keep me".into(),
    });
    shared.emit(Event::SessionStatus {
        session: "ses-note".into(),
        status: SessionStatus::Idle,
    });
    assert_eq!(note(&shared).as_deref(), Some("keep me"));
}

#[test]
fn auto_resume_only_for_busy_resumable_sessions_with_quota_and_progress() {
    use std::collections::BTreeMap;
    let mut s = restart_session("ses-a", SessionStatus::Busy);
    let none = BTreeMap::new();
    assert!(
        !crate::auto_resume_eligible(&s, &none, 0),
        "沒有原生 id 不能接續"
    );
    s.native_id = Some("nat".into());
    assert!(crate::auto_resume_eligible(&s, &none, 0));
    s.status = SessionStatus::Idle;
    assert!(
        !crate::auto_resume_eligible(&s, &none, 0),
        "閒置的不自動接續"
    );
    s.status = SessionStatus::WaitingApproval;
    assert!(crate::auto_resume_eligible(&s, &none, 0));
    // No progress since last auto-resume (note not overwritten) -> do not resume again to avoid crash loop.
    s.status_note = Some(crate::auto_resumed_note());
    assert!(!crate::auto_resume_eligible(&s, &none, 0));
    s.status_note = Some("running tests".into());
    assert!(crate::auto_resume_eligible(&s, &none, 0));
    // Do not resume when quota is exhausted.
    let mut quotas = BTreeMap::new();
    quotas.insert(
        "claude".to_string(),
        ertangle_core::Quota {
            agent: "claude".into(),
            windows: vec![],
            reached: true,
            warning: false,
            updated_ms: 0,
        },
    );
    assert!(!crate::auto_resume_eligible(&s, &quotas, 0));

    // Can resume after quota window resets.
    let mut reset_quotas = BTreeMap::new();
    reset_quotas.insert(
        "claude".to_string(),
        ertangle_core::Quota {
            agent: "claude".into(),
            windows: vec![
                ertangle_core::QuotaWindow {
                    name: "5h".into(),
                    used_percent: 100.0,
                    resets_at_ms: Some(50),
                },
                ertangle_core::QuotaWindow {
                    name: "7d".into(),
                    used_percent: 51.0,
                    resets_at_ms: Some(200),
                },
            ],
            reached: true,
            warning: false,
            updated_ms: 0,
        },
    );
    assert!(!crate::auto_resume_eligible(&s, &reset_quotas, 10));
    assert!(crate::auto_resume_eligible(&s, &reset_quotas, 100));
}

#[test]
fn worktree_sessions_share_one_cargo_target_only_in_cargo_repos() {
    let repo = ertangle_test_support::temp_dir("cargo-repo");
    let mut s = restart_session("ses-wt", SessionStatus::Busy);
    s.repo_root = Some(repo.to_string_lossy().to_string());
    s.cwd = repo
        .join(".ertangle/wt/ses-wt")
        .to_string_lossy()
        .to_string();
    s.branch = Some("ertangle/ses-wt".into());
    let f = crate::handlers::session::shared_cargo_target_dir;
    assert_eq!(f(&s), None, "不是 Cargo 專案");
    std::fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
    assert_eq!(
        f(&s).as_deref(),
        Some(repo.join(".ertangle/target").to_string_lossy().as_ref())
    );
    let mut main = s.clone();
    main.cwd = repo.to_string_lossy().to_string();
    assert_eq!(f(&main), None, "主工作目錄沿用自己的 target");
    s.branch = None;
    assert_eq!(f(&s), None, "沒有 worktree 分支");
}

#[test]
fn restart_preserves_old_live_orphans_and_archives_stale_ended_sessions() {
    let log = ertangle_test_support::temp_dir("ertangle-prune").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let old_ts = now_millis().saturating_sub(7200 * 1000);

    // 1. Created over 2 hours ago, but still running at restart (must not be deleted by prune)
    let mut live_old = restart_session("ses-live-old", SessionStatus::Idle);
    live_old.created_ms = old_ts;
    live_old.native_id = Some("nat-live-old".into());
    first.emit(Event::SessionStarted { session: live_old });

    // 2. Exited long ago and over 2 hours old (should move to `archived_sessions` on restart, still queryable/resumable)
    let mut ended_old = restart_session("ses-ended-old", SessionStatus::Exited);
    ended_old.created_ms = old_ts;
    ended_old.native_id = Some("nat-ended-old".into());
    first.emit(Event::SessionStarted { session: ended_old });

    first.flush_log();
    drop(first);

    let second =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let inner = lock(&second.inner);
    assert!(
        inner.state.sessions.contains_key("ses-live-old"),
        "重啟當下才中斷的孤兒 session 不該因建立時間超過 1 小時被清除"
    );
    assert!(!inner.state.sessions.contains_key("ses-ended-old"));
    assert!(
        inner.state.archived_sessions.contains_key("ses-ended-old"),
        "早已結束的舊 session 應移入 archived_sessions 保留接續能力"
    );
    let _ = std::fs::remove_file(&log);
}

// ---------------------------------------------------------------------------
// T50: Handoff identity change tests
// ---------------------------------------------------------------------------

fn setup_fake_claude() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut env = EnvGuard::lock();
        env.set(
            "ERTANGLE_CLAUDE_BIN",
            format!(
                "{}/../ertangle-adapter/tests/fake_claude.sh",
                env!("CARGO_MANIFEST_DIR")
            ),
        );
        env.persist();
    });
}

fn kill_all_sessions(shared: &Arc<Shared>) {
    let sids: Vec<String> = lock(&shared.inner).state.sessions.keys().cloned().collect();
    for sid in sids {
        if let Some((_, ctl)) = shared.control(&sid) {
            let _ = ctl.kill();
        }
    }
}

#[test]
fn t50_default_role_with_and_without_parent() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    fs::create_dir_all(cwd.join(".ertangle")).expect("create .ertangle dir");
    fs::write(
        cwd.join(".ertangle").join("config.toml"),
        "[defaults]\nagent = \"claude\"\n",
    )
    .expect("write config.toml");

    // 1. No parent and no role specified: defaults to Coordinator
    let (tx1, rx1) = client_channel(None);
    shared.handle(
        &tx1,
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(cwd.to_string_lossy().to_string()),
            label: Some("coord-test".into()),
            role: None,
            prompt: None,
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: None,
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        }),
    );
    let frames1: Vec<Frame> = rx1.try_iter().collect();
    assert!(
        matches!(frames1.first(), Some(Frame::Ok { .. })),
        "{frames1:?}"
    );
    let coord_ses = lock(&shared.inner)
        .state
        .sessions
        .values()
        .find(|s| s.label == "coord-test")
        .cloned()
        .unwrap();
    assert_eq!(coord_ses.role, Role::Coordinator);
    assert!(coord_ses.parent.is_none());

    // 2. Has parent and no role specified: defaults to Worker
    let (tx2, rx2) = client_channel(None);
    shared.handle(
        &tx2,
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(cwd.to_string_lossy().to_string()),
            label: Some("worker-test".into()),
            role: None,
            prompt: None,
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: Some(coord_ses.id.clone()),
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        }),
    );
    let frames2: Vec<Frame> = rx2.try_iter().collect();
    assert!(
        matches!(frames2.first(), Some(Frame::Ok { .. })),
        "{frames2:?}"
    );
    let worker_ses = lock(&shared.inner)
        .state
        .sessions
        .values()
        .find(|s| s.label == "worker-test")
        .cloned()
        .unwrap();
    assert_eq!(worker_ses.role, Role::Worker);
    assert_eq!(worker_ses.parent.as_deref(), Some(coord_ses.id.as_str()));
    kill_all_sessions(&shared);
}

#[test]
fn t50_handoff_to_coordinator_clears_parent() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());

    // Create worker session with parent "p1"
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.role = Role::Worker;
        s.parent = Some("p1".into());
    }

    // Hand off to coordinator (without specifying --parent)
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Coordinator),
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );

    // Successor session: parent should be cleared (None), role is Coordinator
    let handed_to = lock(&shared.inner).state.sessions["w1"]
        .handed_off_to
        .clone()
        .expect("應有 successor id");
    let successor = lock(&shared.inner).state.sessions[&handed_to].clone();
    assert_eq!(successor.role, Role::Coordinator);
    assert!(successor.parent.is_none());
    kill_all_sessions(&shared);
}

#[test]
fn t50_handoff_keeps_parent_for_other_roles() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());

    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.role = Role::Worker;
        s.parent = Some("p1".into());
    }

    // Hand off to reviewer (without specifying --parent)
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Reviewer),
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );

    let handed_to = lock(&shared.inner).state.sessions["w1"]
        .handed_off_to
        .clone()
        .unwrap();
    let successor = lock(&shared.inner).state.sessions[&handed_to].clone();
    assert_eq!(successor.role, Role::Reviewer);
    assert_eq!(successor.parent.as_deref(), Some("p1"));
    kill_all_sessions(&shared);
}

#[test]
fn t50_demotion_with_running_children_refused_without_force() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());

    // Create coordinator and a running child session
    add_session(
        &shared,
        "c1",
        "coord/c1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        inner.state.sessions.get_mut("c1").unwrap().role = Role::Coordinator;
    }
    add_session(
        &shared,
        "sub1",
        "worker/sub1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let sub = inner.state.sessions.get_mut("sub1").unwrap();
        sub.role = Role::Worker;
        sub.parent = Some("c1".into());
    }

    // 1. force = false: reject demotion
    let (tx1, rx1) = client_channel(None);
    shared.handle(
        &tx1,
        Request::Handoff {
            session: "c1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Worker),
            parent: None,
            force: false,
        },
    );
    let frames1: Vec<Frame> = rx1.try_iter().collect();
    match frames1.first() {
        Some(Frame::Error { message }) => {
            assert!(message.contains("coordinator") && message.contains("force"));
        }
        other => panic!("預期錯誤，得到 {other:?}"),
    }
    // Original coordinator should still exist and not be handed off
    assert!(lock(&shared.inner).state.sessions["c1"]
        .handed_off_to
        .is_none());

    // 2. force = true: allow demotion
    let (tx2, rx2) = client_channel(None);
    shared.handle(
        &tx2,
        Request::Handoff {
            session: "c1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Worker),
            parent: None,
            force: true,
        },
    );
    let frames2: Vec<Frame> = rx2.try_iter().collect();
    assert!(
        matches!(frames2.first(), Some(Frame::Ok { .. })),
        "{frames2:?}"
    );
    let handed_to = lock(&shared.inner).state.sessions["c1"]
        .handed_off_to
        .clone()
        .unwrap();
    let successor = lock(&shared.inner).state.sessions[&handed_to].clone();
    assert_eq!(successor.role, Role::Worker);
    kill_all_sessions(&shared);
}

#[test]
fn t50_promotion_returns_tasks_to_todo_and_notifies_parent() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());

    add_session(
        &shared,
        "p1",
        "coord/p1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        inner.state.sessions.get_mut("p1").unwrap().role = Role::Coordinator;
        let w = inner.state.sessions.get_mut("w1").unwrap();
        w.role = Role::Worker;
        w.parent = Some("p1".into());

        // Add a task assigned to w1 with status Doing
        let task = ertangle_core::Task {
            id: "tsk_1".into(),
            title: "實作認證模組".into(),
            detail: "細節".into(),
            status: TaskStatus::Doing,
            assignee: Some("w1".into()),
            created_by: Some("p1".into()),
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 1000,
            depends_on: vec![],
            project_root: None,
            contract: None,
        };
        inner.state.tasks.insert(task.id.clone(), task);
    }

    // Promote w1 to Coordinator
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Coordinator),
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );

    // Check task reverted to todo and unassigned
    let t = lock(&shared.inner).state.tasks["tsk_1"].clone();
    assert_eq!(t.status, TaskStatus::Todo);
    assert!(t.assignee.is_none());

    // Check p1's inbox received TASK_BLOCKED notification
    let inbox = lock(&shared.inner).state.inbox_for("p1", None);
    let blocked_msg = inbox.iter().find(|m| {
        m.body
            .contains("TASK_BLOCKED tsk_1 promoted to coordinator by user")
    });
    assert!(
        blocked_msg.is_some(),
        "p1 收件匣應收到 TASK_BLOCKED 通知：{inbox:?}"
    );
    kill_all_sessions(&shared);
}

#[test]
fn t50_handoff_without_role_change_keeps_tasks_and_permission() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());
    add_session(
        &shared,
        "p1",
        "coord/p1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    add_session(
        &shared,
        "c2",
        "coord/c2",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let p = inner.state.sessions.get_mut("p1").unwrap();
        p.role = Role::Coordinator;
        p.permission = ertangle_core::PermissionPolicy::Bypass;
        let c = inner.state.sessions.get_mut("c2").unwrap();
        // Already coordinator, has parent, manual bypass: normal handoff is not a promotion and does not change permission.
        c.role = Role::Coordinator;
        c.parent = Some("p1".into());
        c.permission = ertangle_core::PermissionPolicy::Bypass;
        let task = ertangle_core::Task {
            id: "tsk_2".into(),
            title: "t".into(),
            detail: String::new(),
            status: TaskStatus::Doing,
            assignee: Some("c2".into()),
            created_by: Some("p1".into()),
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 1000,
            depends_on: vec![],
            project_root: None,
            contract: None,
        };
        inner.state.tasks.insert(task.id.clone(), task);
    }
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "c2".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: None,
            parent: Some(ertangle_protocol::ParentChange::Keep),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );
    let inner = lock(&shared.inner);
    let succ = inner.state.sessions["c2"].handed_off_to.clone().unwrap();
    let t = inner.state.tasks["tsk_2"].clone();
    assert_eq!(t.status, TaskStatus::Doing);
    assert_eq!(t.assignee.as_deref(), Some(succ.as_str()));
    assert_eq!(t.created_by.as_deref(), Some("p1"));
    assert_eq!(
        inner.state.sessions[&succ].permission,
        ertangle_core::PermissionPolicy::Bypass
    );
    drop(inner);
    kill_all_sessions(&shared);
}

#[test]
fn t50_permission_re_resolved_when_role_changes() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());

    // Set roles.reviewer permission to ask
    fs::create_dir_all(cwd.join(".ertangle")).unwrap();
    fs::write(
        cwd.join(".ertangle/config.toml"),
        "[roles.reviewer]\npermission = \"ask\"\n[roles.worker]\npermission = \"auto\"\n",
    )
    .unwrap();

    // 1. Re-resolve permission on role change (do not inherit old session's auto)
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w1").unwrap();
        s.role = Role::Worker;
        s.permission = PermissionPolicy::Auto;
    }
    let (tx1, rx1) = client_channel(None);
    shared.handle(
        &tx1,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Reviewer),
            parent: None,
            force: false,
        },
    );
    let frames1: Vec<Frame> = rx1.try_iter().collect();
    assert!(
        matches!(frames1.first(), Some(Frame::Ok { .. })),
        "{frames1:?}"
    );
    let successor1_id = lock(&shared.inner).state.sessions["w1"]
        .handed_off_to
        .clone()
        .unwrap();
    let successor1 = lock(&shared.inner).state.sessions[&successor1_id].clone();
    assert_eq!(successor1.permission, PermissionPolicy::Ask);

    // 2. When old session has manual bypass and role changes, do not inherit bypass (unchanged role is tested in t50_handoff_without_role_change_keeps_tasks_and_permission)
    add_session(
        &shared,
        "w2",
        "worker/w2",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("w2").unwrap();
        s.role = Role::Worker;
        s.permission = PermissionPolicy::Bypass;
    }
    let (tx2, rx2) = client_channel(None);
    shared.handle(
        &tx2,
        Request::Handoff {
            session: "w2".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Reviewer),
            parent: None,
            force: false,
        },
    );
    let frames2: Vec<Frame> = rx2.try_iter().collect();
    assert!(
        matches!(frames2.first(), Some(Frame::Ok { .. })),
        "{frames2:?}"
    );
    let successor2_id = lock(&shared.inner).state.sessions["w2"]
        .handed_off_to
        .clone()
        .unwrap();
    let successor2 = lock(&shared.inner).state.sessions[&successor2_id].clone();
    // Should re-resolve per reviewer config instead of inheriting bypass
    assert_eq!(successor2.permission, PermissionPolicy::Ask);
    kill_all_sessions(&shared);
}

#[test]
fn t50_auto_handoff_keeps_identity() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());

    // Create a Reviewer session with parent "p1"
    add_session(
        &shared,
        "r1",
        "reviewer/r1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("r1").unwrap();
        s.role = Role::Reviewer;
        s.parent = Some("p1".into());
    }

    // Simulate auto-handoff (role: None, parent: None, force: false)
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "r1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: Some("auto handoff: the previous agent ran out of quota".into()),
            role: None,
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );
    let handed_to = lock(&shared.inner).state.sessions["r1"]
        .handed_off_to
        .clone()
        .unwrap();
    let successor = lock(&shared.inner).state.sessions[&handed_to].clone();
    assert_eq!(successor.role, Role::Reviewer);
    assert_eq!(successor.parent.as_deref(), Some("p1"));
    kill_all_sessions(&shared);
}

#[test]
fn strip_deleted_suffix_removes_marker_only_at_end() {
    use std::path::Path;
    assert_eq!(
        strip_deleted_suffix(Path::new("/opt/bin/ertangle (deleted)")),
        Path::new("/opt/bin/ertangle")
    );
    assert_eq!(
        strip_deleted_suffix(Path::new("/opt/bin/ertangle")),
        Path::new("/opt/bin/ertangle")
    );
    assert_eq!(
        strip_deleted_suffix(Path::new("/opt/(deleted) x/ertangle")),
        Path::new("/opt/(deleted) x/ertangle")
    );
}

// ---- T70: persisted inbox cursors + dead assignee warning ----

#[test]
fn inbox_cursor_survives_daemon_restart() {
    let log = ertangle_test_support::temp_dir("ertangle-log").join("events.jsonl");
    let first = Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    first.emit(Event::SessionStarted {
        session: restart_session("ses_n", SessionStatus::Idle),
    });
    let id = first
        .deliver_message(
            Some("human".into()),
            Target::Direct("ses_n".into()),
            MsgKind::Chat,
            "hello".into(),
            None,
        )
        .expect("deliver");
    // Reading the unread inbox advances the cursor and writes an InboxRead event.
    let (tx, rx) = client_channel(None);
    first.handle(
        &tx,
        Request::BusInbox {
            session: "ses_n".into(),
            unread_only: true,
            channel: None,
        },
    );
    assert!(format!("{:?}", rx.rx.try_recv().unwrap()).contains("hello"));
    first.flush_log();
    drop(first);

    let second =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    assert_eq!(
        lock(&second.inner).state.inbox_cursors.get("ses_n"),
        Some(&id)
    );
    let (tx, rx) = client_channel(None);
    second.handle(
        &tx,
        Request::BusInbox {
            session: "ses_n".into(),
            unread_only: true,
            channel: None,
        },
    );
    let frame = format!("{:?}", rx.rx.try_recv().unwrap());
    assert!(
        !frame.contains("hello"),
        "read message redelivered: {frame}"
    );
}

#[test]
fn unchanged_inbox_cursor_emits_no_event() {
    let shared = test_shared();
    {
        let mut inner = lock(&shared.inner);
        shared.advance_inbox_cursor(&mut inner, &"s".to_string(), "m1");
        let seq = inner.seq;
        shared.advance_inbox_cursor(&mut inner, &"s".to_string(), "m1");
        assert_eq!(inner.seq, seq);
    }
}

#[test]
fn task_for_unresumable_dead_assignee_warns() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_dead",
        "worker/dead",
        SessionStatus::Failed,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let (frame, _) = create_task(&shared, "t", Some("ses_dead"), &[]);
    let Frame::Ok { note: Some(note) } = frame else {
        panic!("expected ok");
    };
    let w = crate::mcp::note_warning(&note).expect("warning present");
    assert!(w.contains("worker/dead") && w.contains("failed"), "{w}");
    assert!(lock(&shared.inner)
        .state
        .inbox_for("ses_dead", None)
        .is_empty());
}

#[test]
fn task_for_live_assignee_has_no_warning() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_ok",
        "worker/ok",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let (frame, _) = create_task(&shared, "t", Some("ses_ok"), &[]);
    let Frame::Ok { note: Some(note) } = frame else {
        panic!("expected ok");
    };
    assert!(crate::mcp::note_warning(&note).is_none());
}

// -----------------------------------------------------------------------
// T73: auto-archive workers, periodic sweep, prune
// -----------------------------------------------------------------------

fn sweep_shared(tag: &str) -> (Arc<Shared>, PathBuf) {
    let repo = temp_repo(tag);
    let shared = Shared::restore(
        Path::new("/dev/null"),
        PolicyEngine::default(),
        repo.clone(),
        None,
    )
    .unwrap();
    (shared, repo)
}

/// Agent-spawned (parent set), resumable worker with a merged worktree.
fn start_worker(shared: &Arc<Shared>, repo: &Path, id: &str, status: SessionStatus) -> Session {
    let mut s = wt_session(repo, id);
    s.parent = Some("ses_boss".into());
    s.native_id = Some(format!("nat-{id}"));
    s.status = status;
    shared.emit(Event::SessionStarted { session: s.clone() });
    s
}

fn add_task(shared: &Arc<Shared>, id: &str, assignee: &str, status: TaskStatus) {
    let mut inner = lock(&shared.inner);
    inner.state.tasks.insert(
        id.into(),
        ertangle_core::Task {
            id: id.into(),
            title: id.into(),
            detail: String::new(),
            status,
            assignee: Some(assignee.into()),
            created_by: None,
            depends_on: vec![],
            project_root: None,
            contract: None,
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 0,
        },
    );
}

fn is_active(shared: &Arc<Shared>, id: &str) -> bool {
    lock(&shared.inner).state.sessions.contains_key(id)
}

fn is_archived(shared: &Arc<Shared>, id: &str) -> bool {
    lock(&shared.inner).state.archived_sessions.contains_key(id)
}

fn commit_in(dir: &Path) {
    fs::write(dir.join("new.txt"), "x\n").unwrap();
    git(dir, &["add", "."]);
    git(
        dir,
        &["-c", "commit.gpgsign=false", "commit", "-qm", "work"],
    );
}

#[test]
fn merged_worker_with_done_tasks_is_archived_and_worktree_removed() {
    let (shared, repo) = sweep_shared("t73a");
    let s = start_worker(&shared, &repo, "ses_w", SessionStatus::Exited);
    add_task(&shared, "task_1", "ses_w", TaskStatus::Done);
    let report = shared.sweep_workers();
    assert_eq!(report.archived, 1, "{report:?}");
    assert!(!is_active(&shared, "ses_w"));
    assert!(is_archived(&shared, "ses_w"));
    assert!(!Path::new(&s.cwd).exists());
    assert!(!crate::git::branch_exists(
        &repo,
        s.branch.as_deref().unwrap()
    ));
}

#[test]
fn worker_with_open_task_or_busy_status_is_not_archived() {
    let (shared, repo) = sweep_shared("t73b");
    start_worker(&shared, &repo, "ses_open", SessionStatus::Exited);
    add_task(&shared, "task_1", "ses_open", TaskStatus::Doing);
    start_worker(&shared, &repo, "ses_busy", SessionStatus::Busy);
    let report = shared.sweep_workers();
    assert_eq!(report.archived, 0, "{report:?}");
    assert!(is_active(&shared, "ses_open"));
    assert!(is_active(&shared, "ses_busy"));
}

#[test]
fn human_spawned_session_is_never_auto_archived() {
    let (shared, repo) = sweep_shared("t73c");
    let mut s = wt_session(&repo, "ses_h");
    s.native_id = Some("nat".into());
    shared.emit(Event::SessionStarted { session: s });
    shared.sweep_workers();
    assert!(is_active(&shared, "ses_h"));
    assert!(!is_archived(&shared, "ses_h"));
}

#[test]
fn unmerged_worker_is_kept_with_explanatory_note() {
    let (shared, repo) = sweep_shared("t73d");
    let s = start_worker(&shared, &repo, "ses_u", SessionStatus::Exited);
    commit_in(Path::new(&s.cwd));
    let report = shared.sweep_workers();
    assert_eq!(report.archived, 0);
    assert!(is_active(&shared, "ses_u"));
    assert!(Path::new(&s.cwd).exists(), "unmerged work must survive");
    let note = lock(&shared.inner).state.sessions["ses_u"]
        .status_note
        .clone()
        .unwrap_or_default();
    assert!(note.contains("未自動封存"), "{note}");
    // A second sweep must not emit another note event.
    let seq = lock(&shared.inner).seq;
    shared.sweep_workers();
    assert_eq!(lock(&shared.inner).seq, seq);
}

#[test]
fn idle_live_worker_without_tasks_is_stopped_and_archived() {
    let (shared, repo) = sweep_shared("t73e");
    let s = start_worker(&shared, &repo, "ses_i", SessionStatus::Idle);
    let ctl = MockCtl::default();
    lock(&shared.inner).sessions.insert(
        "ses_i".into(),
        crate::SessionEntry {
            ctl: ctl.as_ctl(),
            run: "run".into(),
        },
    );
    shared.sweep_workers();
    assert!(is_archived(&shared, "ses_i"));
    assert!(!Path::new(&s.cwd).exists());
}

#[test]
fn prune_archives_merged_ended_sessions_and_skips_unmerged_and_live() {
    let (shared, repo) = sweep_shared("t73f");
    start_worker(&shared, &repo, "ses_m", SessionStatus::Exited);
    let u = start_worker(&shared, &repo, "ses_u", SessionStatus::Failed);
    commit_in(Path::new(&u.cwd));
    start_worker(&shared, &repo, "ses_live", SessionStatus::Busy);
    let report = shared.prune_sessions(None);
    assert_eq!(report.archived, 1, "{report:?}");
    assert_eq!(report.skipped.len(), 1);
    assert!(is_archived(&shared, "ses_m"));
    assert!(is_active(&shared, "ses_u"));
    assert!(is_active(&shared, "ses_live"));
}

#[test]
fn prune_respects_project_filter() {
    let (shared, repo) = sweep_shared("t73g");
    start_worker(&shared, &repo, "ses_m", SessionStatus::Exited);
    let report = shared.prune_sessions(Some("/somewhere/else"));
    assert_eq!(report.archived, 0);
    assert!(is_active(&shared, "ses_m"));
}

#[test]
fn ended_session_retention_counts_from_end_time_not_creation() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_old",
        "w/old",
        SessionStatus::Exited,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let now = now_millis();
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("ses_old").unwrap();
        s.created_ms = now - 10 * 3_600_000;
        s.ended_ms = Some(now - 60_000);
    }
    shared.prune_ended_sessions(now, &HashSet::new());
    assert!(is_active(&shared, "ses_old"), "ended a minute ago");
    shared.prune_ended_sessions(now + 2 * 3_600_000, &HashSet::new());
    assert!(!is_active(&shared, "ses_old"), "ended over an hour ago");
}

#[test]
fn prune_ended_sessions_trims_stale_coordinator_transcripts() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_coord",
        "coord/main",
        SessionStatus::Exited,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let now = now_millis();
    {
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut("ses_coord").unwrap();
        s.role = Role::Coordinator;
        s.created_ms = now - 25 * 3_600_000;
        s.ended_ms = Some(now - 24 * 3_600_000);
        let lines: VecDeque<String> = (0..(ertangle_core::ARCHIVED_TRANSCRIPT_CAP + 100))
            .map(|i| format!("line-{i}"))
            .collect();
        inner.state.transcripts.insert("ses_coord".into(), lines);
    }
    shared.prune_ended_sessions(now, &HashSet::new());
    let inner = lock(&shared.inner);
    assert!(
        inner.state.sessions.contains_key("ses_coord"),
        "ended coordinator must remain in state.sessions"
    );
    assert_eq!(
        inner.state.transcripts.get("ses_coord").map(|b| b.len()),
        Some(ertangle_core::ARCHIVED_TRANSCRIPT_CAP)
    );
}

#[test]
fn prune_archive_drops_entries_past_default_age() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_a",
        "w/a",
        SessionStatus::Exited,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let now = now_millis();
    {
        let mut inner = lock(&shared.inner);
        let mut s = inner.state.sessions.remove("ses_a").unwrap();
        s.ended_ms = Some(now - 31 * 86_400_000);
        inner.state.archived_sessions.insert("ses_a".into(), s);
    }
    shared.prune_archive(now);
    assert!(!is_archived(&shared, "ses_a"));
}

// ---- T74a: Request::Exec (shell command in a session's cwd) ----

#[test]
fn exec_empty_command_replies_error() {
    let shared = test_shared();
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_x".into(),
            command: "   ".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    match rx.rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Frame::Error { message } => assert!(message.contains("命令不可為空"), "{message}"),
        other => panic!("expected error frame, got {other:?}"),
    }
}

#[test]
fn exec_unknown_session_replies_error() {
    let shared = test_shared();
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_missing".into(),
            command: "echo hi".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    match rx.rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Frame::Error { message } => assert!(message.contains("找不到 session"), "{message}"),
        other => panic!("expected error frame, got {other:?}"),
    }
}

#[test]
fn exec_runs_in_session_cwd_and_records_transcript() {
    let shared = test_shared();
    let dir = temp_cwd();
    fs::write(dir.join("marker.txt"), b"t74-marker\n").unwrap();
    add_session(
        &shared,
        "ses_exec",
        "w/exec",
        SessionStatus::Busy,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "w/exec".into(),
            command: "pwd; cat marker.txt".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    let note = match rx.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Frame::Ok { note: Some(n) } => n,
        other => panic!("expected ok note, got {other:?}"),
    };
    assert!(note.contains(dir.to_string_lossy().as_ref()), "{note}");
    assert!(note.contains("t74-marker"), "{note}");
    assert!(note.contains("[exit 0]"), "{note}");

    let recs: Vec<ertangle_core::Record> = lock(&shared.inner).backlog.iter().cloned().collect();
    assert!(recs.iter().any(|r| matches!(
        &r.event,
        Event::UserPrompt { session, text, from: None, pending: false, sent_ms: None, shell: true, }
            if session == "ses_exec" && text == "! pwd; cat marker.txt"
    )));
    assert!(recs.iter().any(|r| matches!(
        &r.event,
        Event::Output { session, text }
            if session == "ses_exec"
                && text.contains("```text")
                && text.contains("t74-marker")
                && text.contains("[exit 0]")
    )));
}

#[test]
fn exec_captures_stderr_exit_code_and_session_env() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_env",
        "w/env",
        SessionStatus::Busy,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_env".into(),
            command: "echo \"$ERTANGLE_SESSION\" >&2; exit 7".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    let note = match rx.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Frame::Ok { note: Some(n) } => n,
        other => panic!("expected ok note, got {other:?}"),
    };
    assert!(note.contains("ses_env"), "{note}");
    assert!(note.contains("[exit 7]"), "{note}");
}

/// Directory the sandbox can show: it replaces `/tmp` with an empty one. `None` without `bwrap`.
#[cfg(target_os = "linux")]
pub(crate) fn sandbox_test_dir(name: &str) -> Option<PathBuf> {
    if !ertangle_adapter::sandbox::is_bwrap_usable() {
        eprintln!("skipped: bwrap is unavailable");
        return None;
    }
    let exe = std::env::current_exe().unwrap();
    let dir = exe
        .parent()
        .unwrap()
        .join(format!("{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    Some(dir)
}

#[test]
#[cfg(target_os = "linux")]
fn exec_keeps_the_stricter_sandbox_of_caller_and_target() {
    let Some(dir) = sandbox_test_dir("exec-caller") else {
        return;
    };
    let shared = test_shared();
    for id in ["ses_reviewer", "ses_open", "ses_other"] {
        add_session(
            &shared,
            id,
            id,
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            &dir,
        );
    }
    lock(&shared.inner)
        .review
        .sandboxed
        .insert("ses_reviewer".into());

    let writes = |session: &str, caller: Option<&str>| {
        let marker = dir.join("marker");
        let _ = fs::remove_file(&marker);
        let (tx, rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::Exec {
                session: session.into(),
                command: "echo ran; touch marker".into(),
                attach_to_prompt: false,
                caller: caller.map(str::to_string),
            },
        );
        match rx.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Frame::Ok { note: Some(n) } => assert!(n.contains("ran"), "{n}"),
            other => panic!("expected ok note, got {other:?}"),
        }
        marker.exists()
    };
    assert!(writes("ses_open", None));
    assert!(writes("ses_open", Some("ses_other")));
    assert!(!writes("ses_reviewer", None));
    assert!(!writes("ses_reviewer", Some("ses_open")));
    assert!(!writes("ses_open", Some("ses_reviewer")));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn sandboxed_shell_is_confined_and_killed_on_timeout() {
    use ertangle_adapter::sandbox::{OuterSandboxMode, OuterSandboxSpec};
    let Some(dir) = sandbox_test_dir("exec-confined") else {
        return;
    };
    let worktree = dir.join("wt");
    fs::create_dir_all(&worktree).unwrap();
    let spec = OuterSandboxSpec {
        mode: OuterSandboxMode::WorkspaceWrite,
        worktree: worktree.clone(),
        extra_rw_paths: vec![],
        allow_network: false,
    };
    let run = |command: &str, timeout| {
        crate::handlers::session::run_shell_in_timeout(
            &worktree.to_string_lossy(),
            "ses_sandbox",
            command,
            Some(&spec),
            timeout,
        )
    };
    let outcome = run(
        "touch inside; touch ../outside; tail -n +3 /proc/net/dev | cut -d: -f1",
        Duration::from_secs(10),
    );
    assert!(worktree.join("inside").exists(), "{}", outcome.output);
    assert!(!dir.join("outside").exists());
    let interfaces: Vec<&str> = outcome
        .output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("outside"))
        .collect();
    assert_eq!(interfaces, ["lo"]);

    // Returns only once the sandboxed child is gone, since that child holds the output pipes.
    let started = std::time::Instant::now();
    let outcome = run("sleep 30", Duration::from_millis(300));
    assert!(outcome.timed_out);
    assert!(started.elapsed() < Duration::from_secs(10));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn exec_truncates_long_output() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_long",
        "w/long",
        SessionStatus::Busy,
        MockCtl::default().as_ctl(),
        &dir,
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_long".into(),
            command: "seq 1 250".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    let note = match rx.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Frame::Ok { note: Some(n) } => n,
        other => panic!("expected ok note, got {other:?}"),
    };
    assert!(note.contains("...(truncated)"), "{note}");
    assert!(note.contains("\n200\n"), "{note}");
    assert!(!note.contains("\n250\n"), "{note}");
}

// ---- T118: Shell exec agent visibility (Option A ring buffer + Option B !! attach) ----

#[test]
fn shell_history_records_running_and_finished_commands_with_redaction() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_sh",
        "w/sh",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "w/sh".into(),
            command: "echo line1; echo ghp_1234567890abcdefghij; echo line3".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    match rx.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Frame::Ok { note: Some(_) } => {}
        other => panic!("expected ok note, got {other:?}"),
    }

    let (qtx, qrx) = client_channel(None);
    shared.handle(
        &qtx,
        Request::ShellHistory(ertangle_protocol::ShellHistoryQuery {
            session: Some("w/sh".into()),
            id: None,
            limit: Some(5),
            tail_lines: Some(2),
        }),
    );
    let entries = match qrx.rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Frame::ShellHistory { entries } => entries,
        other => panic!("expected ShellHistory frame, got {other:?}"),
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].session, "ses_sh");
    assert_eq!(
        entries[0].status,
        ertangle_protocol::ShellExecStatus::Exited
    );
    assert_eq!(entries[0].exit_code, Some(0));
    assert!(!entries[0].attach_to_prompt);
    assert!(
        entries[0].command.contains("ghp_<REDACTED>"),
        "{}",
        entries[0].command
    );
    assert!(
        entries[0].output.contains("ghp_<REDACTED>"),
        "{}",
        entries[0].output
    );
    assert!(!entries[0].output.contains("1234567890abcdefghij"));
    assert!(entries[0].output.contains("line3"));
    assert!(entries[0].output.contains("earlier lines omitted"));
}

#[test]
fn shell_history_exposes_in_flight_running_command() {
    let shared = test_shared();
    let dir = temp_cwd();
    add_session(
        &shared,
        "ses_run",
        "w/run",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &dir,
    );

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_run".into(),
            command: "echo started; sleep 0.4; echo done".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    // Query immediately while the command is still running.
    let (qtx, qrx) = client_channel(None);
    shared.handle(
        &qtx,
        Request::ShellHistory(ertangle_protocol::ShellHistoryQuery {
            session: Some("ses_run".into()),
            id: None,
            limit: Some(5),
            tail_lines: Some(10),
        }),
    );
    let entries = match qrx.rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Frame::ShellHistory { entries } => entries,
        other => panic!("expected ShellHistory frame, got {other:?}"),
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].status,
        ertangle_protocol::ShellExecStatus::Running
    );
    assert!(entries[0].exit_code.is_none());

    // Wait for completion and verify transition to Exited.
    let _ = rx.rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let (qtx2, qrx2) = client_channel(None);
    shared.handle(
        &qtx2,
        Request::ShellHistory(ertangle_protocol::ShellHistoryQuery {
            session: Some("ses_run".into()),
            id: Some(entries[0].id.clone()),
            limit: Some(5),
            tail_lines: Some(10),
        }),
    );
    let finished = match qrx2.rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Frame::ShellHistory { entries } => entries,
        other => panic!("expected ShellHistory frame, got {other:?}"),
    };
    assert_eq!(finished.len(), 1);
    assert_eq!(
        finished[0].status,
        ertangle_protocol::ShellExecStatus::Exited
    );
    assert_eq!(finished[0].exit_code, Some(0));
    assert!(finished[0].output.contains("done"));
}

#[test]
fn double_bang_exec_attaches_redacted_output_to_next_prompt_once() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_att",
        "w/att",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &dir,
    );

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_att".into(),
            command: "echo ok-body; echo sk-1234567890abcdefghij".into(),
            attach_to_prompt: true,
            caller: None,
        },
    );
    let note = match rx.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Frame::Ok { note: Some(n) } => n,
        other => panic!("expected ok note, got {other:?}"),
    };
    assert!(note.contains("將附加至下一個 prompt"), "{note}");

    // First user prompt receives the redacted attached shell output.
    let (ptx, prx) = client_channel(None);
    shared.handle(
        &ptx,
        Request::Prompt {
            session: "ses_att".into(),
            text: "please fix this".into(),
            attachments: Vec::new(),
            queue: false,
        },
    );
    assert!(matches!(
        prx.rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        Frame::Ok { .. }
    ));

    // Second user prompt must NOT re-attach the drained shell output.
    let (ptx2, prx2) = client_channel(None);
    shared.handle(
        &ptx2,
        Request::Prompt {
            session: "ses_att".into(),
            text: "follow up".into(),
            attachments: Vec::new(),
            queue: false,
        },
    );
    assert!(matches!(
        prx2.rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        Frame::Ok { .. }
    ));

    let sent = ctl.inputs.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].contains("[Attached shell output]"), "{}", sent[0]);
    assert!(sent[0].contains("ok-body"), "{}", sent[0]);
    assert!(sent[0].contains("sk-<REDACTED>"), "{}", sent[0]);
    assert!(!sent[0].contains("1234567890abcdefghij"), "{}", sent[0]);
    assert!(sent[0].ends_with("please fix this"), "{}", sent[0]);
    assert_eq!(sent[1], "follow up");
}

/// Run `!! echo kept-output` in `session` and wait for it to finish.
fn exec_double_bang(shared: &Arc<Shared>, session: &str) {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: session.into(),
            command: "echo kept-output".into(),
            attach_to_prompt: true,
            caller: None,
        },
    );
    assert!(matches!(
        rx.rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Frame::Ok { .. }
    ));
}

fn prompt_reply(shared: &Arc<Shared>, session: &str, queue: bool) -> Frame {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Prompt {
            session: session.into(),
            text: "next".into(),
            attachments: Vec::new(),
            queue,
        },
    );
    rx.rx.recv_timeout(Duration::from_secs(2)).unwrap()
}

#[test]
fn double_bang_attachment_survives_send_failure() {
    let shared = test_shared();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_fail",
        "w/fail",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &temp_cwd(),
    );
    exec_double_bang(&shared, "ses_fail");

    ctl.fail_send
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        prompt_reply(&shared, "ses_fail", false),
        Frame::Error { .. }
    ));

    ctl.fail_send
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        prompt_reply(&shared, "ses_fail", false),
        Frame::Ok { .. }
    ));
    let sent = ctl.inputs();
    assert!(sent.last().unwrap().contains("kept-output"), "{sent:?}");
}

#[test]
fn double_bang_attachment_survives_full_queue() {
    let shared = test_shared();
    add_session(
        &shared,
        "ses_full",
        "w/full",
        SessionStatus::Busy,
        MockCtl::default().as_ctl(),
        &temp_cwd(),
    );
    for _ in 0..crate::MAX_QUEUE_LEN {
        assert!(matches!(
            prompt_reply(&shared, "ses_full", true),
            Frame::Ok { .. }
        ));
    }
    exec_double_bang(&shared, "ses_full");
    assert!(matches!(
        prompt_reply(&shared, "ses_full", true),
        Frame::Error { .. }
    ));
    let pending = lock(&shared.shell_history)
        .take_pending_prompt("ses_full")
        .expect("attachment must remain pending");
    assert!(pending.prefix().contains("kept-output"));
}

#[test]
fn exec_spawn_failure_is_reported_and_recorded() {
    let shared = test_shared();
    add_session(
        &shared,
        "ses_nul",
        "w/nul",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &temp_cwd(),
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Exec {
            session: "ses_nul".into(),
            // An interior NUL byte makes process spawning fail.
            command: "echo \0".into(),
            attach_to_prompt: false,
            caller: None,
        },
    );
    assert!(matches!(
        rx.rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Frame::Error { .. }
    ));
    let entries = lock(&shared.shell_history).query(&Default::default());
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].status,
        ertangle_protocol::ShellExecStatus::Failed
    );
    assert!(!entries[0].output.is_empty());
}

#[test]
fn drain_pipe_keeps_bytes_read_before_error() {
    struct FailAfterFirst(bool);
    impl std::io::Read for FailAfterFirst {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(std::io::Error::other("broken pipe"));
            }
            std::io::Read::read(&mut &b"partial"[..], buf)
        }
    }
    let live = crate::shell_history::LiveOutputBuffer::new();
    let bytes =
        crate::handlers::session::drain_pipe(Some(FailAfterFirst(false)), Some(live.clone()));
    assert_eq!(bytes, b"partial");
    assert_eq!(live.snapshot_redacted_tail(1), "partial");
}

#[test]
#[cfg(unix)]
fn exec_redacts_secret_straddling_output_cap() {
    // The 64 KB cap falls inside the token, leaving too few characters to match after a cut.
    let outcome = crate::handlers::session::run_shell_in_timeout(
        &temp_cwd().to_string_lossy(),
        "ses_cut",
        concat!(
            "head -c 65525 /dev/zero | tr '\\0' ' '; echo gh",
            "p_",
            "QQQQQQQQQQQQQQQQQQ"
        ),
        None,
        Duration::from_secs(10),
    );
    assert!(outcome.redacted_output.contains("...(truncated)"));
    assert!(!outcome.redacted_output.contains("QQQ"));
}

#[test]
fn current_exe_path_never_carries_deleted_marker() {
    let p = crate::current_exe_path().expect("current exe");
    assert!(!p.to_string_lossy().ends_with(" (deleted)"));
}

#[test]
#[cfg(unix)]
fn exec_timeout_kills_process_group() {
    let dir = temp_cwd();
    let marker_pid_file = dir.join("child.pid");
    let cmd = format!(
        "sleep 30 & bg=$!; echo \"$bg\" > \"{}\"; wait",
        marker_pid_file.display()
    );
    let outcome = crate::handlers::session::run_shell_in_timeout(
        &dir.to_string_lossy(),
        "ses_timeout",
        &cmd,
        None,
        Duration::from_millis(200),
    );
    assert!(outcome.timed_out);
    assert_eq!(outcome.code, "timeout");

    // Read child PID and verify it was killed by signal_pgid.
    let child_pid_str = std::fs::read_to_string(&marker_pid_file)
        .expect("child pid file created")
        .trim()
        .to_string();
    let child_pid: u32 = child_pid_str.parse().expect("valid child pid");
    assert!(child_pid > 1);

    // Give kernel a moment to handle SIGKILL and reap
    let mut dead = false;
    for _ in 0..20 {
        if ertangle_adapter::signal_pid(child_pid, "-0").is_err() {
            dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(dead, "background child {child_pid} should have been killed");
}

#[test]
fn t98_scoped_diff_folding_paths_and_truncation() {
    let repo = temp_repo("t98_diff");
    std::fs::write(
        repo.join("src.rs"),
        "fn main() {\n    println!(\"v2\");\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        "{\n  \"name\": \"app\",\n  \"lockfileVersion\": 3\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("20261124_Init.Designer.cs"),
        "// auto-generated designer\nclass Init {}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("AppDbContextModelSnapshot.cs"),
        "// auto-generated snapshot\nclass Snap {}\n",
    )
    .unwrap();

    // 1) Stat-only mode lists files and line counts without unified diff hunks.
    let stat = crate::git::compute_worktree_diff_with_options(
        &repo,
        &crate::git::DiffOptions {
            stat_only: true,
            paths: Vec::new(),
            max_lines: None,
            fold_generated: true,
        },
    )
    .unwrap();
    assert!(stat.contains("src.rs | +3 -0"), "{stat}");
    assert!(
        stat.contains("package-lock.json | +4 -0 (generated/lock)"),
        "{stat}"
    );
    assert!(
        stat.contains("20261124_Init.Designer.cs | +2 -0 (generated/lock)"),
        "{stat}"
    );
    assert!(
        !stat.contains("@@"),
        "stat_only must not emit hunks:\n{stat}"
    );

    // 2) Fold-generated mode folds lock and .NET Designer/ModelSnapshot files by default.
    let folded = crate::git::compute_worktree_diff_with_options(
        &repo,
        &crate::git::DiffOptions {
            stat_only: false,
            paths: Vec::new(),
            max_lines: None,
            fold_generated: true,
        },
    )
    .unwrap();
    assert!(folded.contains("+    println!(\"v2\");"), "{folded}");
    assert!(
        folded.contains("package-lock.json | +4 -0 (generated/lock file folded"),
        "{folded}"
    );
    assert!(
        !folded.contains("lockfileVersion"),
        "folded lockfile body must be hidden:\n{folded}"
    );
    assert!(
        folded.contains("20261124_Init.Designer.cs | +2 -0 (generated/lock file folded"),
        "{folded}"
    );
    assert!(
        folded.contains("AppDbContextModelSnapshot.cs | +2 -0 (generated/lock file folded"),
        "{folded}"
    );

    // 3) Explicit paths filter expands requested generated file and excludes others.
    let expanded = crate::git::compute_worktree_diff_with_options(
        &repo,
        &crate::git::DiffOptions {
            stat_only: false,
            paths: vec!["package-lock.json".to_string()],
            max_lines: None,
            fold_generated: false,
        },
    )
    .unwrap();
    assert!(expanded.contains("lockfileVersion"), "{expanded}");
    assert!(!expanded.contains("src.rs"), "{expanded}");

    // 4) max_lines truncates output and adds an omission hint.
    let truncated = crate::git::compute_worktree_diff_with_options(
        &repo,
        &crate::git::DiffOptions {
            stat_only: false,
            paths: Vec::new(),
            max_lines: Some(4),
            fold_generated: true,
        },
    )
    .unwrap();
    assert!(
        truncated.contains("more lines truncated"),
        "expected truncation notice:\n{truncated}"
    );
}

#[test]
#[cfg(unix)]
fn t100_worktree_provisions_and_cleans_polyglot_deps_and_env_files() {
    let repo = temp_repo("t100_polyglot");
    // Create untracked node_modules, .venv, .env.local, and src/WebApi/appsettings.Development.json
    std::fs::create_dir_all(repo.join("node_modules/vite")).unwrap();
    std::fs::write(repo.join("node_modules/vite/index.js"), "export default {}").unwrap();
    std::fs::create_dir_all(repo.join(".venv/bin")).unwrap();
    std::fs::write(repo.join(".venv/bin/pytest"), "#!/bin/sh\n").unwrap();
    std::fs::write(
        repo.join(".env.local"),
        "VITE_API_URL=http://localhost:5000\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("src/WebApi")).unwrap();
    std::fs::write(repo.join("src/WebApi/Program.cs"), "// tracked").unwrap();
    git(&repo, &["add", "src/WebApi/Program.cs"]);
    git(&repo, &["commit", "-m", "add webapi"]);
    std::fs::write(
        repo.join("src/WebApi/appsettings.Development.json"),
        "{\"Logging\":{}}",
    )
    .unwrap();

    let sess = wt_session(&repo, "ses_poly");
    let wt_dir = PathBuf::from(&sess.cwd);
    // Ensure symlinks exist in the worktree
    assert!(wt_dir.join("node_modules/vite/index.js").is_file());
    assert!(wt_dir.join(".venv/bin/pytest").is_file());
    assert!(wt_dir.join(".env.local").is_file());
    assert!(wt_dir
        .join("src/WebApi/appsettings.Development.json")
        .is_file());

    // Provisioned links must NOT appear as uncommitted changes or in worktree diffs!
    assert!(!crate::git::has_uncommitted(&wt_dir).unwrap());
    let (count, summary) = crate::git::git_status_summary(&wt_dir);
    assert_eq!(count, 0, "expected clean summary, got {summary}");
    let diff = crate::git::compute_worktree_diff(&wt_dir).unwrap();
    assert!(!diff.contains(".env.local"), "{diff}");
    assert!(!diff.contains("appsettings.Development.json"), "{diff}");

    // Removing the worktree must remove symlinks cleanly without deleting the main repo's files!
    crate::git::remove_worktree(&repo, &sess, false).unwrap();

    assert!(!wt_dir.exists());
    assert!(
        repo.join("node_modules/vite/index.js").is_file(),
        "main repo node_modules must remain intact!"
    );
    assert!(
        repo.join(".venv/bin/pytest").is_file(),
        "main repo .venv must remain intact!"
    );
    assert!(
        repo.join(".env.local").is_file(),
        "main repo .env.local must remain intact!"
    );
    assert!(
        repo.join("src/WebApi/appsettings.Development.json")
            .is_file(),
        "main repo appsettings.Development.json must remain intact!"
    );
}

#[test]
#[cfg(unix)]
fn t103_godot_worktree_cache_provisioning_and_diff_folding() {
    let repo = temp_repo("t103_godot");
    std::fs::write(
        repo.join("project.godot"),
        "[application]\nconfig/name=\"Game\"\n",
    )
    .unwrap();
    git(&repo, &["add", "project.godot"]);
    git(&repo, &["commit", "-m", "add project.godot"]);

    // Create untracked .godot/imported and .godot/global_script_class_cache.cfg
    std::fs::create_dir_all(repo.join(".godot/imported")).unwrap();
    std::fs::write(
        repo.join(".godot/imported/hero.png-1234.ctex"),
        "ctex-binary-data",
    )
    .unwrap();
    std::fs::write(
        repo.join(".godot/global_script_class_cache.cfg"),
        "list=[{\"class\": &\"Player\"}]\n",
    )
    .unwrap();
    std::fs::write(repo.join(".godot/uid_cache.bin"), "uid-bytes").unwrap();

    let sess = wt_session(&repo, "ses_godot");
    let wt_dir = PathBuf::from(&sess.cwd);

    // 1) .godot/imported is symlinked and global_script_class_cache.cfg is copied into an isolated .godot/ dir
    assert!(wt_dir.join(".godot").is_dir());
    assert!(
        !std::fs::symlink_metadata(wt_dir.join(".godot"))
            .unwrap()
            .file_type()
            .is_symlink(),
        ".godot itself must be an isolated directory"
    );
    assert!(
        std::fs::symlink_metadata(wt_dir.join(".godot/imported"))
            .unwrap()
            .file_type()
            .is_symlink(),
        ".godot/imported must be a symlink"
    );
    assert!(wt_dir.join(".godot/imported/hero.png-1234.ctex").is_file());
    assert!(wt_dir
        .join(".godot/global_script_class_cache.cfg")
        .is_file());
    assert!(wt_dir.join(".godot/uid_cache.bin").is_file());

    // 2) Provisioned .godot directory must not dirty git status or appear in diff
    assert!(!crate::git::has_uncommitted(&wt_dir).unwrap());
    let (count, summary) = crate::git::git_status_summary(&wt_dir);
    assert_eq!(count, 0, "expected clean worktree status, got {summary}");

    // 3) Test Godot diff folding for .import files and >300-char Packed*Array lines in .tscn
    std::fs::write(
        wt_dir.join("hero.png.import"),
        "[remap]\nimporter=\"texture\"\n",
    )
    .unwrap();
    let long_packed: String = (0..120).map(|i| format!("{i}, ")).collect();
    let tscn_content = format!(
        "[gd_scene format=3]\n[node name=\"Level\" type=\"Node2D\"]\ntile_map_data = PackedByteArray({long_packed})\nposition = Vector2(10, 20)\n"
    );
    std::fs::write(wt_dir.join("level.tscn"), &tscn_content).unwrap();

    let folded_diff = crate::git::compute_worktree_diff_with_options(
        &wt_dir,
        &crate::git::DiffOptions {
            stat_only: false,
            paths: Vec::new(),
            max_lines: None,
            fold_generated: true,
        },
    )
    .unwrap();
    assert!(
        folded_diff.contains("hero.png.import | +2 -0 (generated/lock file folded"),
        "{folded_diff}"
    );
    assert!(
        folded_diff.contains("Godot PackedArray folded"),
        "expected long PackedByteArray line in .tscn to be folded:\n{folded_diff}"
    );
    assert!(
        folded_diff.contains("+position = Vector2(10, 20)"),
        "normal scene properties must remain visible:\n{folded_diff}"
    );

    // 4) Explicitly requesting level.tscn in paths expands the PackedByteArray line
    let expanded_diff = crate::git::compute_worktree_diff_with_options(
        &wt_dir,
        &crate::git::DiffOptions {
            stat_only: false,
            paths: vec!["level.tscn".to_string()],
            max_lines: None,
            fold_generated: false,
        },
    )
    .unwrap();
    assert!(
        !expanded_diff.contains("Godot PackedArray folded"),
        "{expanded_diff}"
    );
    assert!(expanded_diff.contains(&long_packed), "{expanded_diff}");

    // 5) Clean up worktree and ensure main repo .godot/imported is untouched
    crate::git::remove_worktree(&repo, &sess, true).unwrap();
    assert!(!wt_dir.exists());
    assert!(
        repo.join(".godot/imported/hero.png-1234.ctex").is_file(),
        "main repo .godot/imported asset must remain intact!"
    );
}

#[test]
fn worktree_diff_shows_committed_branch_changes_when_clean() {
    let repo = temp_repo("wt_diff_clean");
    let sess = wt_session(&repo, "ses_clean");
    let wt_dir = PathBuf::from(&sess.cwd);

    // Commit a file on the worktree branch
    fs::write(wt_dir.join("committed.txt"), "hello from branch\n").unwrap();
    git(&wt_dir, &["add", "committed.txt"]);
    git(&wt_dir, &["commit", "-m", "add committed.txt"]);

    // Ensure working tree is clean
    assert!(!crate::git::has_uncommitted(&wt_dir).unwrap());

    // compute_worktree_diff should return the committed diff relative to main
    let diff = crate::git::compute_worktree_diff(&wt_dir).unwrap();
    assert!(
        diff.contains("diff --git a/committed.txt b/committed.txt"),
        "expected committed diff, got:\n{diff}"
    );
    assert!(
        diff.contains("+hello from branch"),
        "expected file contents in diff, got:\n{diff}"
    );

    // stat_only should also reflect the committed file
    let stat = crate::git::compute_worktree_diff_with_options(
        &wt_dir,
        &crate::git::DiffOptions {
            stat_only: true,
            paths: vec![],
            max_lines: None,
            fold_generated: true,
        },
    )
    .unwrap();
    assert!(
        stat.contains("committed.txt | +1 -0"),
        "expected stat_only output, got:\n{stat}"
    );

    crate::git::remove_worktree(&repo, &sess, true).unwrap();
}

#[test]
fn deliver_message_rejects_empty_target_and_notes_missing_peer() {
    let shared = test_shared();
    for target in [
        Target::Direct(String::new()),
        Target::Direct("   ".into()),
        Target::Channel(String::new()),
    ] {
        let res =
            shared.deliver_message_noted(None, target, MsgKind::Chat, "hi".into(), None, None);
        assert!(res.is_err(), "empty target should be rejected");
    }
    let (_, notes) = shared
        .deliver_message_noted(
            None,
            Target::Direct("missing_peer".into()),
            MsgKind::Chat,
            "hi".into(),
            None,
            None,
        )
        .unwrap();
    assert!(
        notes.iter().any(|n| n.contains("missing_peer")),
        "expected missing peer note, got {notes:?}"
    );
}

#[test]
fn t105_custom_worktree_symlinks_and_worktreeinclude() {
    let dir = ertangle_test_support::temp_dir("ertangle-t105");
    let repo = dir.join("repo");
    let wt = dir.join("wt");
    std::fs::create_dir_all(repo.join("extra")).unwrap();
    std::fs::create_dir_all(&wt).unwrap();

    // Initialize git repo with one tracked file.
    assert!(std::process::Command::new("git")
        .args(["init"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    std::fs::write(repo.join("tracked.txt"), "tracked").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "tracked.txt"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-m",
            "init"
        ])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    // Untracked local files & .worktreeinclude (including invalid/tracked entries).
    std::fs::write(repo.join("local.secret"), "s3cr3t").unwrap();
    std::fs::write(repo.join("extra/cfg.toml"), "k = 1").unwrap();
    std::fs::write(
        repo.join(".worktreeinclude"),
        "# comment\n\nlocal.secret\n../escape\n/etc/passwd\ntracked.txt\n",
    )
    .unwrap();

    crate::git::provision_worktree_deps_with_paths(&repo, &wt, &["extra/cfg.toml".into()]);

    assert!(wt.join("local.secret").is_symlink());
    assert!(wt.join("extra/cfg.toml").is_symlink());
    assert!(!wt.join("tracked.txt").exists());
    let links = crate::git::read_provisioned_links(&wt);
    assert!(links.contains(&"local.secret".to_string()), "{links:?}");
    assert!(links.contains(&"extra/cfg.toml".to_string()), "{links:?}");

    crate::git::cleanup_provisioned_links(&wt);
    assert!(!wt.join("local.secret").exists());
    assert!(!wt.join("extra/cfg.toml").exists());
}

#[test]
fn t107_auto_merge_queue_config_and_run_auto_merge() {
    let default_cfg = crate::config::GitCfg::default();
    assert!(!default_cfg.auto_merge_queue());

    let parsed: crate::config::Config = toml::from_str("[git]\nauto_merge_queue = true\n").unwrap();
    assert!(parsed.git.auto_merge_queue());

    let dir = ertangle_test_support::temp_dir("ertangle-t107");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    std::fs::write(repo.join("README.md"), "init\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "README.md"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@e",
            "commit",
            "-m",
            "init"
        ])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    let shared = test_shared();

    let parent_id: SessionId = "ses_coord".into();
    shared.emit(Event::SessionStarted {
        session: Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            id: parent_id.clone(),
            kind: AgentKind::ClaudeCode,
            label: "coord".into(),
            cwd: repo.to_string_lossy().to_string(),
            branch: None,
            role: Role::Coordinator,
            status: SessionStatus::Idle,
            model: None,
            cost: Default::default(),
            parent: None,
            created_ms: 1,
            transport: String::new(),
            status_note: None,
            repo_root: None,
            permission: PermissionPolicy::Auto,
            context: None,
            native_id: None,
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
        },
    });

    let wt_sid: SessionId = "ses_worker".into();
    let (wt_dir, branch) = crate::git::make_worktree(&repo, &wt_sid).unwrap();
    std::fs::write(wt_dir.join("feature.txt"), "done\n").unwrap();
    shared.emit(Event::SessionStarted {
        session: Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            id: wt_sid.clone(),
            kind: AgentKind::ClaudeCode,
            label: "worker/w1".into(),
            cwd: wt_dir.to_string_lossy().to_string(),
            branch: Some(branch),
            role: Role::Worker,
            status: SessionStatus::Idle,
            model: None,
            cost: Default::default(),
            parent: Some(parent_id.clone()),
            created_ms: 2,
            transport: String::new(),
            status_note: None,
            repo_root: Some(repo.to_string_lossy().to_string()),
            permission: PermissionPolicy::Auto,
            context: None,
            native_id: None,
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
        },
    });

    let msg = crate::handlers::worktree::run_auto_merge(
        &shared,
        &wt_sid,
        ertangle_protocol::MergeStrategy::Merge,
    )
    .unwrap();
    assert!(!msg.is_empty());
    assert!(repo.join("feature.txt").is_file());
    let inner = lock(&shared.inner);
    assert!(inner
        .state
        .messages
        .iter()
        .any(|m| m.body.contains("MERGE_DONE worker/w1")));
}

#[test]
fn prune_keeps_ended_coordinators_and_parents_of_remaining_children() {
    let shared = test_shared();
    let now = now_millis();
    let old = now.saturating_sub(7200 * 1000);
    let mk = |id: &str, role: Role, parent: Option<&str>| {
        let mut s = restart_session(id, SessionStatus::Exited);
        s.created_ms = old;
        s.role = role;
        s.parent = parent.map(str::to_string);
        s
    };
    for s in [
        mk("ses-coord", Role::Coordinator, None),
        mk("ses-parent", Role::Worker, None),
        mk("ses-child", Role::Worker, Some("ses-parent")),
        mk("ses-plain", Role::Worker, None),
    ] {
        shared.emit(Event::SessionStarted { session: s });
    }
    // Child session itself has exited and expired, but parent session is still kept because it is referenced
    shared.prune_ended_sessions(now, &HashSet::new());
    let inner = lock(&shared.inner);
    assert!(inner.state.sessions.contains_key("ses-coord"));
    assert!(inner.state.sessions.contains_key("ses-parent"));
    assert!(!inner.state.sessions.contains_key("ses-child"));
    assert!(!inner.state.sessions.contains_key("ses-plain"));
}

#[test]
fn session_label_request_renames_live_and_archived_sessions() {
    let shared = test_shared();
    shared.emit(Event::SessionStarted {
        session: restart_session("ses-a", SessionStatus::Idle),
    });
    let mut gone = restart_session("ses-gone", SessionStatus::Exited);
    gone.native_id = Some("nat-gone".into());
    shared.emit(Event::SessionStarted { session: gone });
    shared.emit(Event::SessionRemoved {
        session: "ses-gone".into(),
    });
    let (tx, rx) = client_channel(None);

    shared.handle(
        &tx,
        Request::SessionLabel {
            session: "ses-a".into(),
            label: "  新名稱 ".into(),
        },
    );
    assert!(matches!(rx.rx.recv().unwrap(), Frame::Ok { note: Some(_) }));
    shared.handle(
        &tx,
        Request::SessionLabel {
            session: "ses-gone".into(),
            label: "歷史".into(),
        },
    );
    assert!(matches!(rx.rx.recv().unwrap(), Frame::Ok { note: Some(_) }));
    shared.handle(
        &tx,
        Request::SessionLabel {
            session: "ses-a".into(),
            label: "   ".into(),
        },
    );
    assert!(matches!(rx.rx.recv().unwrap(), Frame::Error { .. }));
    shared.handle(
        &tx,
        Request::SessionLabel {
            session: "ses-missing".into(),
            label: "x".into(),
        },
    );
    assert!(matches!(rx.rx.recv().unwrap(), Frame::Error { .. }));

    let inner = lock(&shared.inner);
    assert_eq!(inner.state.sessions.get("ses-a").unwrap().label, "新名稱");
    assert_eq!(
        inner.state.archived_sessions.get("ses-gone").unwrap().label,
        "歷史"
    );
}

#[test]
fn keep_awake_request_dispatches_and_releases_lock() {
    let shared = test_shared();
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, Request::KeepAwake { enabled: false });
    let reply = rx.try_iter().next().unwrap();
    assert!(matches!(reply, Frame::Ok { note: Some(n) } if n.contains("已停用")));
    assert!(!lock(&shared.wake_lock).is_active());
}

#[test]
fn t115_task_create_infers_project_root_and_delete_removes_task() {
    let shared = test_shared();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());
    let proj_a = PathBuf::from("/tmp/ertangle-proj-a");
    let proj_b = PathBuf::from("/tmp/ertangle-proj-b");
    add_session(
        &shared,
        "ses_coord",
        "coord/main",
        SessionStatus::Idle,
        ctl.clone(),
        &proj_a,
    );
    add_session(
        &shared,
        "ses_worker",
        "worker/impl",
        SessionStatus::Idle,
        ctl,
        &proj_b,
    );

    let (tx, rx) = client_channel(None);
    // 1. Inferred from assignee when project_root is None
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "t-assignee".into(),
            detail: String::new(),
            assignee: Some("ses_worker".into()),
            created_by: Some("ses_coord".into()),
            depends_on: vec![],
            project_root: None,
            contract: None,
        },
    );
    let _ = rx.rx.recv().unwrap();

    // 2. Inferred from created_by when assignee is None
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "t-creator".into(),
            detail: String::new(),
            assignee: None,
            created_by: Some("ses_coord".into()),
            depends_on: vec![],
            project_root: None,
            contract: None,
        },
    );
    let _ = rx.rx.recv().unwrap();

    // 3. Explicit project_root overrides session inference
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "t-explicit".into(),
            detail: String::new(),
            assignee: None,
            created_by: Some("ses_coord".into()),
            depends_on: vec![],
            project_root: Some("/tmp/ertangle-explicit".into()),
            contract: None,
        },
    );
    let _ = rx.rx.recv().unwrap();

    let (id_assignee, id_creator, id_explicit) = {
        let inner = lock(&shared.inner);
        let find = |title: &str| {
            inner
                .state
                .tasks
                .values()
                .find(|t| t.title == title)
                .unwrap()
                .clone()
        };
        let t1 = find("t-assignee");
        assert_eq!(t1.project_root.as_deref(), Some("/tmp/ertangle-proj-b"));
        let t2 = find("t-creator");
        assert_eq!(t2.project_root.as_deref(), Some("/tmp/ertangle-proj-a"));
        let t3 = find("t-explicit");
        assert_eq!(t3.project_root.as_deref(), Some("/tmp/ertangle-explicit"));
        (t1.id, t2.id, t3.id)
    };

    // Delete existing task succeeds
    shared.handle(
        &tx,
        Request::TaskDelete {
            id: id_assignee.clone(),
        },
    );
    assert!(matches!(rx.rx.recv().unwrap(), Frame::Ok { .. }));
    {
        let inner = lock(&shared.inner);
        assert!(!inner.state.tasks.contains_key(&id_assignee));
        assert!(inner.state.tasks.contains_key(&id_creator));
        assert!(inner.state.tasks.contains_key(&id_explicit));
    }

    // Deleting missing task returns Error
    shared.handle(
        &tx,
        Request::TaskDelete {
            id: "task_nonexistent".into(),
        },
    );
    assert!(matches!(rx.rx.recv().unwrap(), Frame::Error { .. }));
}

#[test]
fn t117_session_end_blocks_doing_tasks_and_notifies_creator_or_successor() {
    let shared = test_shared();
    let dir = temp_cwd();
    let old_coord_ctl = MockCtl::default();
    let new_coord_ctl = MockCtl::default();
    let worker_ctl = MockCtl::default();
    add_session(
        &shared,
        "coord_old",
        "coord/old",
        SessionStatus::Idle,
        old_coord_ctl.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "coord_new",
        "coord/new",
        SessionStatus::Idle,
        new_coord_ctl.as_ctl(),
        &dir,
    );
    mark_handed_off(&shared, "coord_old", "coord_new");
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Busy,
        worker_ctl.as_ctl(),
        &dir,
    );
    {
        let mut inner = lock(&shared.inner);
        for (id, status) in [
            ("t_doing", TaskStatus::Doing),
            ("t_todo", TaskStatus::Todo),
            ("t_done", TaskStatus::Done),
        ] {
            inner.state.tasks.insert(
                id.into(),
                ertangle_core::Task {
                    id: id.into(),
                    title: id.into(),
                    detail: String::new(),
                    status,
                    assignee: Some("w1".into()),
                    created_by: Some("coord_old".into()),
                    review_round: 0,
                    review_verdict: None,
                    pending_done_after_review: false,
                    amendments: Vec::new(),
                    spawn: None,
                    updated_ms: 100,
                    depends_on: vec![],
                    project_root: None,
                    contract: None,
                },
            );
        }
    }

    shared.ingest(&"w1".into(), AgentEvent::Status(SessionStatus::Failed));

    let inner = lock(&shared.inner);
    assert_eq!(inner.state.tasks["t_doing"].status, TaskStatus::Blocked);
    assert_eq!(inner.state.tasks["t_todo"].status, TaskStatus::Todo);
    assert_eq!(inner.state.tasks["t_done"].status, TaskStatus::Done);
    let inbox = inner.state.inbox_for("coord_new", None);
    assert!(
        inbox.iter().any(|m| m
            .body
            .contains("TASK_BLOCKED t_doing assignee worker/w1 ended (failed)")),
        "{inbox:?}"
    );
}

#[test]
fn t117_same_role_handoff_transfers_open_assigned_and_created_tasks() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let coord_ctl = MockCtl::default();
    let worker_ctl = MockCtl::default();
    add_session(
        &shared,
        "c_old",
        "coord/old",
        SessionStatus::Idle,
        coord_ctl.as_ctl(),
        &cwd,
    );
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        worker_ctl.as_ctl(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        inner.state.sessions.get_mut("c_old").unwrap().role = Role::Coordinator;
        inner.state.tasks.insert(
            "t_assigned".into(),
            ertangle_core::Task {
                id: "t_assigned".into(),
                title: "assigned".into(),
                detail: String::new(),
                status: TaskStatus::Doing,
                assignee: Some("c_old".into()),
                created_by: Some("human".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
        inner.state.tasks.insert(
            "t_created".into(),
            ertangle_core::Task {
                id: "t_created".into(),
                title: "created".into(),
                detail: String::new(),
                status: TaskStatus::Todo,
                assignee: Some("w1".into()),
                created_by: Some("c_old".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
        inner.state.tasks.insert(
            "t_done".into(),
            ertangle_core::Task {
                id: "t_done".into(),
                title: "done".into(),
                detail: String::new(),
                status: TaskStatus::Done,
                assignee: Some("w1".into()),
                created_by: Some("c_old".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "c_old".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: None,
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );

    let inner = lock(&shared.inner);
    let succ = inner.state.sessions["c_old"].handed_off_to.clone().unwrap();
    let t_assigned = &inner.state.tasks["t_assigned"];
    assert_eq!(t_assigned.status, TaskStatus::Doing);
    assert_eq!(t_assigned.assignee.as_deref(), Some(succ.as_str()));
    let t_created = &inner.state.tasks["t_created"];
    assert_eq!(t_created.created_by.as_deref(), Some(succ.as_str()));
    assert_eq!(t_created.assignee.as_deref(), Some("w1"));
    let t_done = &inner.state.tasks["t_done"];
    assert_eq!(t_done.created_by.as_deref(), Some("c_old"));
    drop(inner);
    kill_all_sessions(&shared);
}

#[test]
fn t117_handoff_early_reject_clears_guard_and_blocks_doing_tasks() {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());
    add_session(
        &shared,
        "p1",
        "coord/p1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        let p = inner
            .state
            .sessions
            .get_mut("p1")
            .expect("parent session must exist");
        p.role = Role::Coordinator;
        p.over_budget = true;
        let w = inner
            .state
            .sessions
            .get_mut("w1")
            .expect("worker session must exist");
        w.role = Role::Worker;
        w.parent = Some("p1".into());
        inner.state.tasks.insert(
            "t_doing".into(),
            ertangle_core::Task {
                id: "t_doing".into(),
                title: "work in progress".into(),
                detail: String::new(),
                status: TaskStatus::Doing,
                assignee: Some("w1".into()),
                created_by: Some("p1".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: None,
            parent: Some(ertangle_protocol::ParentChange::Keep),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Error { .. })),
        "expected handoff rejection due to parent over_budget, got {frames:?}"
    );

    let inner = lock(&shared.inner);
    assert!(
        !inner.handing_off.contains("w1"),
        "handing_off guard must be cleared on early return"
    );
    assert_eq!(
        inner.state.tasks["t_doing"].status,
        TaskStatus::Blocked,
        "killed session's Doing task must flip to Blocked when handoff fails"
    );
    assert!(
        inner
            .state
            .messages
            .iter()
            .any(|m| m.body.contains("TASK_BLOCKED t_doing")),
        "creator must be notified with TASK_BLOCKED"
    );
}

#[test]
fn t117_cross_role_handoff_blocks_untransferred_doing_tasks() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());
    add_session(
        &shared,
        "p1",
        "coord/p1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        inner
            .state
            .sessions
            .get_mut("p1")
            .expect("parent session must exist")
            .role = Role::Coordinator;
        let w = inner
            .state
            .sessions
            .get_mut("w1")
            .expect("worker session must exist");
        w.role = Role::Worker;
        w.parent = Some("p1".into());
        inner.state.tasks.insert(
            "t_cross".into(),
            ertangle_core::Task {
                id: "t_cross".into(),
                title: "worker task".into(),
                detail: String::new(),
                status: TaskStatus::Doing,
                assignee: Some("w1".into()),
                created_by: Some("p1".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
    }

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "w1".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: Some(Role::Reviewer),
            parent: Some(ertangle_protocol::ParentChange::Keep),
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "expected cross-role handoff to succeed, got {frames:?}"
    );

    let inner = lock(&shared.inner);
    assert!(
        !inner.handing_off.contains("w1"),
        "handing_off guard must be cleared after cross-role handoff"
    );
    assert_eq!(
        inner.state.tasks["t_cross"].status,
        TaskStatus::Blocked,
        "untransferred Doing task on cross-role handoff must flip to Blocked"
    );
    assert!(
        inner
            .state
            .messages
            .iter()
            .any(|m| m.body.contains("TASK_BLOCKED t_cross")),
        "creator must be notified with TASK_BLOCKED"
    );
    drop(inner);
    kill_all_sessions(&shared);
}

#[test]
fn t117_handoff_missing_session_clears_preinserted_guard() {
    let shared = test_shared();
    lock(&shared.inner)
        .handing_off
        .insert("ses_gone".to_string());

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Handoff {
            session: "ses_gone".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: None,
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Error { .. })),
        "expected error for missing session, got {frames:?}"
    );
    assert!(
        !lock(&shared.inner).handing_off.contains("ses_gone"),
        "pre-inserted handing_off entry must be removed on early return"
    );
}

#[test]
fn t117_clear_session_launch_failure_blocks_doing_tasks() {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());
    add_session(
        &shared,
        "p1",
        "coord/p1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    add_session(
        &shared,
        "w1",
        "worker/w1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    fs::create_dir_all(cwd.join(".ertangle")).expect("create .ertangle dir");
    crate::config::test_trust::add(&cwd);
    fs::write(
        cwd.join(".ertangle/config.toml"),
        "[agents.claude]\nbin = \"/nonexistent/ertangle-t117-clear-bin\"\n",
    )
    .expect("write config.toml");
    {
        let mut inner = lock(&shared.inner);
        let w = inner
            .state
            .sessions
            .get_mut("w1")
            .expect("worker session must exist");
        w.kind = AgentKind::ClaudeCode;
        inner.state.tasks.insert(
            "t_clear".into(),
            ertangle_core::Task {
                id: "t_clear".into(),
                title: "active task".into(),
                detail: String::new(),
                status: TaskStatus::Doing,
                assignee: Some("w1".into()),
                created_by: Some("p1".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
    }

    let res = handlers::session::clear_session(&shared, "w1", true);
    assert!(
        res.is_err(),
        "clear_session should fail when relaunch binary is missing"
    );

    let inner = lock(&shared.inner);
    assert_eq!(inner.state.sessions["w1"].status, SessionStatus::Exited);
    assert_eq!(
        inner.state.tasks["t_clear"].status,
        TaskStatus::Blocked,
        "Doing task must flip to Blocked when clear_session relaunch fails"
    );
    assert!(
        inner
            .state
            .messages
            .iter()
            .any(|m| m.body.contains("TASK_BLOCKED t_clear")),
        "creator must be notified with TASK_BLOCKED"
    );
}

#[test]
fn t117_auto_resume_orphan_failure_blocks_doing_tasks() {
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl: Arc<dyn AgentControl> = Arc::new(MockCtl::default());
    add_session(
        &shared,
        "p1",
        "coord/p1",
        SessionStatus::Idle,
        ctl.clone(),
        &cwd,
    );
    add_session(
        &shared,
        "orphan1",
        "worker/orphan1",
        SessionStatus::Failed,
        ctl.clone(),
        &cwd,
    );
    {
        let mut inner = lock(&shared.inner);
        // No `native_id` causes `resume_session` to fail immediately.
        inner
            .state
            .sessions
            .get_mut("orphan1")
            .expect("orphan session must exist")
            .native_id = None;
        inner.state.tasks.insert(
            "t_orphan".into(),
            ertangle_core::Task {
                id: "t_orphan".into(),
                title: "orphan task".into(),
                detail: String::new(),
                status: TaskStatus::Doing,
                assignee: Some("orphan1".into()),
                created_by: Some("p1".into()),
                review_round: 0,
                review_verdict: None,
                pending_done_after_review: false,
                amendments: Vec::new(),
                spawn: None,
                updated_ms: 100,
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
    }

    crate::auto_resume_orphan(&shared, "orphan1");

    let inner = lock(&shared.inner);
    assert_eq!(
        inner.state.tasks["t_orphan"].status,
        TaskStatus::Blocked,
        "Doing task must flip to Blocked when auto_resume_orphan fails"
    );
    assert!(
        inner
            .state
            .messages
            .iter()
            .any(|m| m.body.contains("TASK_BLOCKED t_orphan")),
        "creator must be notified with TASK_BLOCKED"
    );
}

#[test]
fn contract_enforces_done_transition_and_updates_last_check() {
    let shared = test_shared();
    let repo = ertangle_test_support::temp_dir("ertangle-task-contract");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::write(repo.join("src/lib.rs"), "pub fn x() {}\n").expect("write");
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    git(&["checkout", "-b", "worker/c"]);

    let ctl = MockCtl::default();
    add_session(
        &shared,
        "w_contract",
        "worker/c",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &repo,
    );

    // Create a human-owned task (created_by = None) with a failing verify_cmd and clean_tree requirement.
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "verify contract".into(),
            detail: String::new(),
            assignee: Some("w_contract".into()),
            created_by: None,
            depends_on: vec![],
            project_root: None,
            contract: Some(ertangle_core::TaskContract {
                allowed_paths: vec!["src/**".into()],
                forbidden_paths: vec![],
                verify_cmd: Some("echo check-fail && exit 1".into()),
                max_diff_lines: Some(50),
                require_clean_tree: true,
            }),
        },
    );
    let create_frame = rx.rx.recv().unwrap();
    let Frame::Ok { note: Some(note) } = create_frame else {
        panic!("expected Ok frame, got {create_frame:?}");
    };
    let task_id = note
        .split_whitespace()
        .find(|w| w.starts_with("task_"))
        .expect("task id in note")
        .to_string();

    // Dirty tree + failing verify_cmd -> TaskUpdate to Done must be rejected, and last_check updated.
    std::fs::write(repo.join("untracked.txt"), "dirty\n").expect("dirty file");
    shared.handle(
        &tx,
        Request::TaskUpdate {
            id: task_id.clone(),
            status: Some(TaskStatus::Done),
            assignee: None,
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    );
    let err_frame = rx.rx.recv().unwrap();
    assert!(
        matches!(err_frame, Frame::Error { .. }),
        "expected Frame::Error on contract violation, got {err_frame:?}"
    );
    {
        let inner = lock(&shared.inner);
        assert_eq!(inner.state.tasks[&task_id].status, TaskStatus::Todo);
        let cp = inner
            .state
            .checkpoints
            .get("w_contract")
            .expect("checkpoint should record last_check");
        assert!(cp.last_check.as_ref().is_some_and(|c| !c.passed));
    }

    // Fix working tree and update contract to passing verify_cmd -> TaskUpdate to Done succeeds.
    std::fs::remove_file(repo.join("untracked.txt")).expect("remove dirty");
    {
        let mut inner = lock(&shared.inner);
        inner
            .state
            .tasks
            .get_mut(&task_id)
            .unwrap()
            .contract
            .as_mut()
            .unwrap()
            .verify_cmd = Some("echo check-pass".into());
    }
    shared.handle(
        &tx,
        Request::TaskUpdate {
            id: task_id.clone(),
            status: Some(TaskStatus::Done),
            assignee: None,
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    );
    let ok_frame = rx.rx.recv().unwrap();
    assert!(
        matches!(ok_frame, Frame::Ok { .. }),
        "expected Frame::Ok when contract passes, got {ok_frame:?}"
    );
    let inner = lock(&shared.inner);
    assert_eq!(inner.state.tasks[&task_id].status, TaskStatus::Done);
    let cp = inner
        .state
        .checkpoints
        .get("w_contract")
        .expect("checkpoint");
    assert!(cp.last_check.as_ref().is_some_and(|c| c.passed));
}

#[test]
fn handoff_preserves_checkpoint_across_sessions() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "w_old",
        "worker/old",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &cwd,
    );

    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::CheckpointUpdate {
            session: "w_old".into(),
            verified_facts: Some(vec!["schema migrated".into()]),
            ruled_out: Some(vec!["not a lock issue".into()]),
            next_step: Some("run integration suite".into()),
            replace: false,
        },
    );
    let cp_frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(cp_frames.first(), Some(Frame::Ok { .. })),
        "{cp_frames:?}"
    );

    shared.handle(
        &tx,
        Request::Handoff {
            session: "w_old".into(),
            kind: AgentKind::ClaudeCode,
            model: None,
            effort: None,
            note: None,
            role: None,
            parent: None,
            force: false,
        },
    );
    let frames: Vec<Frame> = rx.try_iter().collect();
    assert!(
        matches!(frames.first(), Some(Frame::Ok { .. })),
        "{frames:?}"
    );

    {
        let inner = lock(&shared.inner);
        let succ = inner.state.sessions["w_old"]
            .handed_off_to
            .clone()
            .expect("successor session id");
        let succ_cp = inner
            .state
            .checkpoints
            .get(&succ)
            .expect("successor must inherit checkpoint");
        assert_eq!(succ_cp.verified_facts, vec!["schema migrated"]);
        assert_eq!(succ_cp.ruled_out, vec!["not a lock issue"]);
        assert_eq!(succ_cp.next_step.as_deref(), Some("run integration suite"));
    }
    kill_all_sessions(&shared);
}

#[test]
fn t132_handoff_diff_attachment_is_folded_and_bounded() {
    let repo = temp_cwd();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);

    std::fs::write(repo.join("src.rs"), "fn main() {}\n").unwrap();
    std::fs::write(repo.join("Cargo.lock"), "# lock\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);

    // Modify Cargo.lock (should be folded) and write a > 200-line / > 12 KB multi-byte diff in src.rs.
    let lock_body: String = (0..100).map(|i| format!("pkg-{i} = \"1.0.0\"\n")).collect();
    std::fs::write(repo.join("Cargo.lock"), lock_body).unwrap();
    let big_src: String = (0..350)
        .map(|i| format!("// 第 {i} 行：{}\n", "長內容測試".repeat(12)))
        .collect();
    std::fs::write(repo.join("src.rs"), big_src).unwrap();

    let raw_diff = crate::git::compute_worktree_diff_with_options(
        &repo,
        &crate::git::DiffOptions {
            max_lines: Some(200),
            fold_generated: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        raw_diff.contains("Cargo.lock") && raw_diff.contains("generated/lock file folded"),
        "{raw_diff}"
    );
    let capped = crate::handoff::cap_handoff_diff(raw_diff);
    assert!(
        capped.len() <= crate::handoff::MAX_HANDOFF_DIFF_BYTES,
        "handoff.diff len {} exceeded {}",
        capped.len(),
        crate::handoff::MAX_HANDOFF_DIFF_BYTES
    );
    assert!(capped.contains("git diff --stat"), "{capped}");
}

// ---- T124: automatic code review ----

mod auto_review {
    use super::*;
    use crate::config::{Config, ReviewMode};
    use crate::handlers::review::{self, ReviewState};
    use crate::handlers::session::SpawnOverrides;
    use ertangle_core::ReviewVerdict;
    use ertangle_protocol::SpawnRequest;

    struct Fixture {
        shared: Arc<Shared>,
        repo: PathBuf,
        worker: MockCtl,
    }

    /// A git repo with `[review]` config, a coordinator, and its idle worker.
    fn fixture(review_toml: &str) -> Fixture {
        let shared = test_shared();
        let repo = temp_repo("review");
        fs::create_dir_all(repo.join(".ertangle")).unwrap();
        fs::write(
            repo.join(".ertangle/config.toml"),
            format!("[review]\n{review_toml}\n"),
        )
        .unwrap();
        crate::config::test_trust::add(&repo);
        let (worker, coord) = (MockCtl::default(), MockCtl::default());
        add_session(
            &shared,
            "ses_c",
            "coord",
            SessionStatus::Busy,
            coord.as_ctl(),
            &repo,
        );
        add_session(
            &shared,
            "ses_w",
            "worker",
            SessionStatus::Idle,
            worker.as_ctl(),
            &repo,
        );
        {
            let mut inner = lock(&shared.inner);
            inner.state.sessions.get_mut("ses_c").unwrap().role = Role::Coordinator;
            inner.state.sessions.get_mut("ses_w").unwrap().parent = Some("ses_c".into());
        }
        Fixture {
            shared,
            repo,
            worker,
        }
    }

    fn dirty(repo: &Path, text: &str) {
        fs::write(repo.join("a.txt"), text).unwrap();
    }

    fn fake_spawner(
        shared: &Arc<Shared>,
        req: &SpawnRequest,
        overrides: SpawnOverrides,
    ) -> Result<String, String> {
        assert_eq!(req.role, Some(Role::Reviewer));
        assert!(!req.worktree && overrides.no_worktree && overrides.read_only_sandbox);
        assert!(req
            .prompt
            .as_deref()
            .unwrap()
            .contains("ertangle_review_submit"));
        let id = new_id("ses");
        add_session(
            shared,
            &id,
            "ephemeral",
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            Path::new(req.cwd.as_deref().unwrap()),
        );
        let mut inner = lock(&shared.inner);
        let s = inner.state.sessions.get_mut(&id).unwrap();
        s.role = Role::Reviewer;
        if let Some(kind) = &req.kind {
            s.kind = kind.clone();
        }
        Ok(id)
    }

    fn use_fake_spawner(shared: &Shared) {
        lock(&shared.inner).review = ReviewState {
            test_spawner: Some(fake_spawner),
            ..Default::default()
        };
    }

    fn wait_until(what: &str, cond: impl Fn() -> bool) {
        for _ in 0..500 {
            if cond() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timeout: {what}");
    }

    fn ephemerals(shared: &Shared) -> Vec<String> {
        lock(&shared.inner)
            .review
            .ephemeral_reviewers
            .iter()
            .cloned()
            .collect()
    }

    fn task(shared: &Shared, id: &str) -> ertangle_core::Task {
        lock(&shared.inner).state.tasks[id].clone()
    }

    fn new_task(shared: &Arc<Shared>) -> String {
        let (tx, _rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::TaskCreate {
                title: "t".into(),
                detail: String::new(),
                assignee: Some("ses_w".into()),
                created_by: Some("ses_c".into()),
                depends_on: Vec::new(),
                project_root: None,
                contract: None,
            },
        );
        let id = lock(&shared.inner)
            .state
            .tasks
            .keys()
            .next()
            .unwrap()
            .clone();
        set_task_status(shared, &id, TaskStatus::Doing);
        id
    }

    fn submit(shared: &Arc<Shared>, id: &str, verdict: ReviewVerdict) -> Frame {
        let (tx, rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::ReviewSubmit {
                task_id: Some(id.into()),
                session: None,
                verdict,
                summary: "sum".into(),
            },
        );
        rx.rx.try_recv().unwrap()
    }

    fn inbox(shared: &Shared, sid: &str) -> Vec<String> {
        lock(&shared.inner)
            .state
            .inbox_for(sid, None)
            .into_iter()
            .map(|m| m.body)
            .collect()
    }

    fn has(shared: &Shared, sid: &str, prefix: &str) -> bool {
        inbox(shared, sid).iter().any(|b| b.starts_with(prefix))
    }

    #[test]
    fn config_defaults_clamp_and_sandbox_floor() {
        let def = Config::default().review;
        assert_eq!(def.mode(), ReviewMode::Off);
        assert!(def.spawn_if_missing() && def.auto_archive_ephemeral());
        assert!(def.read_only_sandbox() && def.gate_merge());
        assert_eq!(def.max_rounds(), 2);
        assert!(def.focus().is_empty());

        let global = Config::parse("[review]\nmax_rounds = 99\n").unwrap();
        assert_eq!(global.review.max_rounds(), 5);
        let local = Config::parse(
            "[review]\nmode = \"on_task_done\"\nread_only_sandbox = false\nmax_rounds = 0\nfocus = [\"security\"]\n",
        )
        .unwrap();
        let merged = Config::layered(global, local).review;
        assert_eq!(merged.mode(), ReviewMode::OnTaskDone);
        assert!(merged.read_only_sandbox());
        assert_eq!(merged.max_rounds(), 1);
        assert_eq!(merged.focus(), ["security"]);
        // A global opt-out stands, and repo config may tighten it.
        let off = Config::parse("[review]\nread_only_sandbox = false\n").unwrap();
        assert!(!Config::layered(off.clone(), Config::default())
            .review
            .read_only_sandbox());
        let on = Config::parse("[review]\nread_only_sandbox = true\n").unwrap();
        assert!(Config::layered(off, on).review.read_only_sandbox());
        for mode in ["off", "on_review", "on_task_done", "on_turn_with_diff"] {
            assert_eq!(ReviewMode::parse(mode).unwrap().id(), mode);
        }
        assert!(Config::parse("[review]\nmode = \"bogus\"\n").is_err());
    }

    #[test]
    fn config_set_validates_review_keys() {
        let path = temp_cwd().join("config.toml");
        Config::config_set(&path, "review.mode", "on_review").unwrap();
        Config::config_set(&path, "review.gate_merge", "false").unwrap();
        Config::config_set(&path, "review.max_rounds", "9").unwrap();
        let cfg = Config::load_file(&path).review;
        assert_eq!(cfg.mode(), ReviewMode::OnReview);
        assert!(!cfg.gate_merge());
        assert_eq!(cfg.max_rounds, Some(5));
        Config::config_set(&path, "review.mode", "").unwrap();
        assert_eq!(Config::load_file(&path).review.mode, None);
        for (k, v) in [
            ("review.mode", "x"),
            ("review.gate_merge", "yes"),
            ("review.nope", ""),
            ("git.mode", "off"),
        ] {
            assert!(Config::config_set(&path, k, v).is_err(), "{k}={v}");
        }
    }

    #[test]
    fn on_review_spawns_once_then_reuses_live_reviewer() {
        let f = fixture("mode = \"on_review\"");
        use_fake_spawner(&f.shared);
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        wait_until("spawn", || ephemerals(&f.shared).len() == 1);
        // Same diff while in flight: no second reviewer or message.
        set_task_status(&f.shared, &id, TaskStatus::Doing);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        let reviewer = ephemerals(&f.shared).remove(0);
        assert!(inbox(&f.shared, &reviewer).is_empty());
        // Not archived before the verdict.
        assert!(!review::maybe_archive_ephemeral_reviewer(
            &f.shared, &reviewer
        ));

        assert!(matches!(
            submit(&f.shared, &id, ReviewVerdict::Comment),
            Frame::Ok { .. }
        ));
        assert_eq!(task_status(&f.shared, &id), TaskStatus::Review);
        // Live reviewer is reused.
        set_task_status(&f.shared, &id, TaskStatus::Doing);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        assert!(has(&f.shared, &reviewer, "[ertangle review request"));
        assert_eq!(ephemerals(&f.shared).len(), 1);
        submit(&f.shared, &id, ReviewVerdict::Approve);
        assert!(review::maybe_archive_ephemeral_reviewer(
            &f.shared, &reviewer
        ));
        assert!(!lock(&f.shared.inner).state.sessions.contains_key(&reviewer));
    }

    #[test]
    fn on_task_done_holds_diff_until_approved_then_merges() {
        let f = fixture("mode = \"on_task_done\"\n[git]\nauto_merge_queue = true");
        use_fake_spawner(&f.shared);
        // Real worktree with a committed change.
        let wt = wt_session(&f.repo, "ses_w");
        let dir = PathBuf::from(&wt.cwd);
        fs::write(dir.join("new.txt"), "x\n").unwrap();
        git(&dir, &["add", "new.txt"]);
        git(&dir, &["commit", "-qm", "work"]);
        {
            let mut inner = lock(&f.shared.inner);
            let s = inner.state.sessions.get_mut("ses_w").unwrap();
            (s.cwd, s.branch, s.repo_root) = (wt.cwd, wt.branch, wt.repo_root);
        }
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Done);
        let held = task(&f.shared, &id);
        assert_eq!(held.status, TaskStatus::Review);
        assert!(held.pending_done_after_review);
        wait_until("spawn", || ephemerals(&f.shared).len() == 1);
        // Repeating `done` does not bypass the review.
        set_task_status(&f.shared, &id, TaskStatus::Done);
        assert_eq!(task_status(&f.shared, &id), TaskStatus::Review);
        assert!(!f.repo.join("new.txt").exists());

        submit(&f.shared, &id, ReviewVerdict::Approve);
        let done = task(&f.shared, &id);
        assert_eq!(done.status, TaskStatus::Done);
        assert!(!done.pending_done_after_review);
        assert!(has(&f.shared, "ses_c", "REVIEW_APPROVED"));
        wait_until("merge", || f.repo.join("new.txt").exists());
    }

    #[test]
    fn on_task_done_without_diff_goes_straight_to_done() {
        let f = fixture("mode = \"on_task_done\"");
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Done);
        assert_eq!(task_status(&f.shared, &id), TaskStatus::Done);
    }

    #[test]
    fn on_task_done_non_worktree_with_dirty_repo_goes_straight_to_done() {
        let f = fixture("mode = \"on_task_done\"");
        fs::write(f.repo.join("dirty.txt"), "dirty\n").unwrap();
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Done);
        assert_eq!(task_status(&f.shared, &id), TaskStatus::Done);
    }

    #[test]
    fn request_changes_loops_until_max_rounds() {
        let f = fixture("max_rounds = 1");
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        submit(&f.shared, &id, ReviewVerdict::RequestChanges);
        let t = task(&f.shared, &id);
        assert_eq!((t.status, t.review_round), (TaskStatus::Doing, 1));
        assert!(has(
            &f.shared,
            "ses_w",
            &format!("REVIEW_CHANGES {id} (round 1/1)")
        ));
        assert!(!f.worker.inputs().is_empty());

        set_task_status(&f.shared, &id, TaskStatus::Review);
        submit(&f.shared, &id, ReviewVerdict::RequestChanges);
        assert_eq!(task_status(&f.shared, &id), TaskStatus::Blocked);
        assert!(has(&f.shared, "ses_c", "REVIEW_ESCALATED"));
    }

    #[test]
    fn request_changes_for_unresumable_worker_escalates() {
        let f = fixture("");
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        lock(&f.shared.inner)
            .state
            .sessions
            .get_mut("ses_w")
            .unwrap()
            .status = SessionStatus::Exited;
        submit(&f.shared, &id, ReviewVerdict::RequestChanges);
        assert_eq!(task_status(&f.shared, &id), TaskStatus::Blocked);
        assert!(has(&f.shared, "ses_c", "REVIEW_ESCALATED"));
    }

    #[test]
    fn submit_rejects_unknown_or_missing_target() {
        let f = fixture("");
        assert!(matches!(
            submit(&f.shared, "task_nope", ReviewVerdict::Approve),
            Frame::Error { .. }
        ));
        let (tx, rx) = client_channel(None);
        f.shared.handle(
            &tx,
            Request::ReviewSubmit {
                task_id: None,
                session: None,
                verdict: ReviewVerdict::Comment,
                summary: String::new(),
            },
        );
        assert!(matches!(rx.rx.try_recv().unwrap(), Frame::Error { .. }));
    }

    #[test]
    fn on_turn_with_diff_debounces_and_ignores_reviewers() {
        let f = fixture("mode = \"on_turn_with_diff\"");
        use_fake_spawner(&f.shared);
        let sid = "ses_w".to_string();
        review::on_turn_with_diff(&f.shared, &sid);
        assert!(
            lock(&f.shared.inner).review.in_flight.is_empty(),
            "clean tree"
        );

        dirty(&f.repo, "one\n");
        lock(&f.shared.inner)
            .state
            .sessions
            .get_mut("ses_w")
            .unwrap()
            .role = Role::Reviewer;
        review::on_turn_with_diff(&f.shared, &sid);
        assert!(
            lock(&f.shared.inner).review.in_flight.is_empty(),
            "reviewer"
        );
        lock(&f.shared.inner)
            .state
            .sessions
            .get_mut("ses_w")
            .unwrap()
            .role = Role::Worker;

        review::on_turn_with_diff(&f.shared, &sid);
        wait_until("spawn", || ephemerals(&f.shared).len() == 1);
        let reviewer = ephemerals(&f.shared).remove(0);
        review::on_turn_with_diff(&f.shared, &sid);
        assert!(inbox(&f.shared, &reviewer).is_empty(), "same diff");

        dirty(&f.repo, "two\n");
        review::on_turn_with_diff(&f.shared, &sid);
        assert_eq!(inbox(&f.shared, &reviewer).len(), 1);

        let (tx, _rx) = client_channel(None);
        f.shared.handle(
            &tx,
            Request::ReviewSubmit {
                task_id: None,
                session: Some(sid.clone()),
                verdict: ReviewVerdict::Comment,
                summary: "advice".into(),
            },
        );
        assert!(has(&f.shared, "ses_w", "REVIEW_COMMENT ses_w advice"));
        assert!(
            f.worker.inputs().is_empty(),
            "advisory must not wake the author"
        );
        assert!(lock(&f.shared.inner).review.in_flight.is_empty());
    }

    #[test]
    fn non_git_directory_has_no_diff_hash() {
        let shared = test_shared();
        let dir = temp_cwd();
        add_session(
            &shared,
            "s",
            "s",
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            &dir,
        );
        let s = lock(&shared.inner).state.sessions["s"].clone();
        assert_eq!(review::diff_hash(&dir, &s), None);
    }

    #[test]
    fn merge_gate_defers_unapproved_branch() {
        let f = fixture("mode = \"on_review\"\nspawn_if_missing = false");
        let mut s = wt_session(&f.repo, "ses_g");
        s.parent = Some("ses_c".into());
        let dir = PathBuf::from(&s.cwd);
        fs::write(dir.join("g.txt"), "x\n").unwrap();
        lock(&f.shared.inner).state.sessions.insert(s.id.clone(), s);
        let id = new_task(&f.shared);
        {
            let (tx, _rx) = client_channel(None);
            f.shared.handle(
                &tx,
                Request::TaskUpdate {
                    id: id.clone(),
                    status: None,
                    assignee: Some("ses_g".into()),
                    detail: None,
                    amend: None,
                    ack_amendments: Vec::new(),
                    actor: None,
                },
            );
        }
        let run = || {
            crate::handlers::worktree::run_auto_merge(
                &f.shared,
                "ses_g",
                ertangle_protocol::MergeStrategy::Merge,
            )
        };
        assert!(run()
            .unwrap_err()
            .to_string()
            .starts_with("MERGE_DEFERRED w/ses_g"));
        assert!(has(&f.shared, "ses_c", "MERGE_DEFERRED"));
        submit(&f.shared, &id, ReviewVerdict::Approve);
        run().unwrap();
        assert!(f.repo.join("g.txt").exists());
    }

    #[test]
    fn blocked_spawn_reports_review_skipped() {
        for (toml, expect) in [
            (
                "mode = \"on_review\"\nspawn_if_missing = false",
                "spawn_if_missing",
            ),
            (
                "mode = \"on_review\"\n[roles.reviewer]\nagent = \"opencode\"\n[limits]\nmax_children = 0",
                "max_children",
            ),
            (
                "mode = \"on_review\"\n[roles.reviewer]\nagent = \"opencode\"\n[limits]\ntree_usd = 0.5",
                "tree_usd",
            ),
            (
                "mode = \"on_review\"\n[roles.reviewer]\nagent = \"opencode\"",
                "quota",
            ),
        ] {
            let f = fixture(toml);
            if expect == "quota" {
                exhaust_session_quota(&f.shared, "opencode");
            }
            if expect == "tree_usd" {
                let mut inner = lock(&f.shared.inner);
                inner.state.sessions.get_mut("ses_c").unwrap().cost.usd = 1.0;
            }
            let id = new_task(&f.shared);
            set_task_status(&f.shared, &id, TaskStatus::Review);
            wait_until(expect, || has(&f.shared, "ses_c", "REVIEW_SKIPPED"));
            let body = inbox(&f.shared, "ses_c").join("\n");
            assert!(body.contains(expect), "{expect}: {body}");
            assert!(lock(&f.shared.inner).review.in_flight.is_empty());
        }
    }

    #[test]
    fn exhausted_reviewer_agent_falls_back_to_healthy_worker_order() {
        let f = fixture(
            "mode = \"on_review\"\n[defaults]\nworker_order = [\"codex\", \"claude\"]\n[roles.reviewer]\nagent = \"opencode\"",
        );
        use_fake_spawner(&f.shared);
        lock(&f.shared.inner).review.test_installed = Some(|_| true);
        exhaust_session_quota(&f.shared, "opencode");

        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        wait_until("spawn fallback reviewer", || {
            ephemerals(&f.shared).len() == 1
        });
        assert!(!has(&f.shared, "ses_c", "REVIEW_SKIPPED"));
        let reviewer_id = ephemerals(&f.shared).remove(0);
        let reviewer_kind = lock(&f.shared.inner).state.sessions[&reviewer_id]
            .kind
            .clone();
        assert_eq!(reviewer_kind, AgentKind::Codex);
    }

    #[test]
    fn find_reviewer_prefers_different_agent_and_reuses_same_kind_when_only_option() {
        let f = fixture("mode = \"on_review\"");
        {
            let mut inner = lock(&f.shared.inner);
            inner.state.sessions.get_mut("ses_w").unwrap().kind = AgentKind::ClaudeCode;
        }
        // Live same-kind reviewer (older) and different-kind reviewer (newer).
        add_session(
            &f.shared,
            "ses_rev_same",
            "rev-same",
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            &f.repo,
        );
        add_session(
            &f.shared,
            "ses_rev_diff",
            "rev-diff",
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            &f.repo,
        );
        {
            let mut inner = lock(&f.shared.inner);
            let same = inner.state.sessions.get_mut("ses_rev_same").unwrap();
            same.role = Role::Reviewer;
            same.kind = AgentKind::ClaudeCode;
            same.created_ms = 1;
            let diff = inner.state.sessions.get_mut("ses_rev_diff").unwrap();
            diff.role = Role::Reviewer;
            diff.kind = AgentKind::Codex;
            diff.created_ms = 2;
        }

        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        assert!(inbox(&f.shared, "ses_rev_diff")
            .iter()
            .any(|b| b.contains(&id)));
        assert!(!inbox(&f.shared, "ses_rev_same")
            .iter()
            .any(|b| b.contains(&id)));

        // When only a same-kind live reviewer exists, it is still reused (no duplicate spawn).
        {
            let mut inner = lock(&f.shared.inner);
            inner.state.sessions.remove("ses_rev_diff");
        }
        set_task_status(&f.shared, &id, TaskStatus::Doing);
        dirty(&f.repo, "second change");
        set_task_status(&f.shared, &id, TaskStatus::Review);
        assert!(inbox(&f.shared, "ses_rev_same")
            .iter()
            .any(|b| b.contains(&id)));
        assert!(ephemerals(&f.shared).is_empty());
    }

    #[test]
    fn auto_spawned_reviewer_avoids_worker_agent_even_when_pinned() {
        let f = fixture(
            "mode = \"on_review\"\n[defaults]\nworker_order = [\"claude\", \"codex\"]\n[roles.reviewer]\nagent = \"claude\"",
        );
        {
            let mut inner = lock(&f.shared.inner);
            inner.state.sessions.get_mut("ses_w").unwrap().kind = AgentKind::ClaudeCode;
        }
        use_fake_spawner(&f.shared);
        lock(&f.shared.inner).review.test_installed = Some(|_| true);

        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        wait_until("spawn cross-agent reviewer", || {
            ephemerals(&f.shared).len() == 1
        });
        let reviewer_id = ephemerals(&f.shared).remove(0);
        let reviewer_kind = lock(&f.shared.inner).state.sessions[&reviewer_id]
            .kind
            .clone();
        assert_eq!(reviewer_kind, AgentKind::Codex);
    }

    #[test]
    fn approve_delivers_review_approved_as_chat_to_owner() {
        let f = fixture("mode = \"on_review\"");
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        assert!(matches!(
            submit(&f.shared, &id, ReviewVerdict::Approve),
            Frame::Ok { .. }
        ));
        let msgs = lock(&f.shared.inner).state.inbox_for("ses_c", None);
        let approved = msgs
            .iter()
            .find(|m| m.body.starts_with(&format!("REVIEW_APPROVED {id}")))
            .expect("owner must receive REVIEW_APPROVED");
        assert_eq!(approved.kind, MsgKind::Chat);
    }

    #[test]
    fn reviewer_ended_without_verdict_cleans_up_and_notifies_owner() {
        let f = fixture("mode = \"on_review\"");
        use_fake_spawner(&f.shared);
        let id = new_task(&f.shared);
        set_task_status(&f.shared, &id, TaskStatus::Review);
        wait_until("spawn reviewer", || ephemerals(&f.shared).len() == 1);
        let reviewer_id = ephemerals(&f.shared).remove(0);

        assert!(!lock(&f.shared.inner).review.in_flight.is_empty());
        review::on_reviewer_ended(&f.shared, &reviewer_id, "exited(1)");

        assert!(ephemerals(&f.shared).is_empty());
        assert!(lock(&f.shared.inner).review.in_flight.is_empty());

        let msgs = lock(&f.shared.inner).state.inbox_for("ses_c", None);
        let skipped = msgs
            .iter()
            .find(|m| m.body.starts_with(&format!("REVIEW_SKIPPED {id}")))
            .expect("owner must receive REVIEW_SKIPPED");
        assert_eq!(skipped.kind, MsgKind::Chat);
        assert!(skipped.body.contains("exited(1)"));
    }
}

mod t128_project_bus_tests {
    use super::*;

    fn add_project_session(
        shared: &Arc<Shared>,
        id: &str,
        label: &str,
        role: Role,
        status: SessionStatus,
        ctl: Arc<dyn AgentControl>,
        project_dir: &Path,
    ) {
        let s = Session {
            title: None,
            remote_parent: None,
            last_turn_ms: None,
            quota_wait: None,
            quota_streak: None,
            prompt_suggestion: None,
            merged_tip: None,
            id: id.into(),
            kind: AgentKind::ClaudeCode,
            label: label.into(),
            cwd: project_dir.to_string_lossy().to_string(),
            branch: None,
            role,
            status,
            model: None,
            cost: Default::default(),
            parent: None,
            created_ms: now_millis(),
            transport: "test".into(),
            status_note: None,
            repo_root: Some(project_dir.to_string_lossy().to_string()),
            context: None,
            native_id: None,
            permission: PermissionPolicy::Auto,
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            scratch: false,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
        };
        shared.emit(Event::SessionStarted { session: s });
        shared.emit(Event::SessionStatus {
            session: id.into(),
            status,
        });
        let mut inner = lock(&shared.inner);
        inner.sessions.insert(
            id.into(),
            SessionEntry {
                ctl,
                run: new_id("run"),
            },
        );
    }

    #[test]
    fn project_isolation_blocks_cross_project_broadcast_channel_and_artifact() {
        let shared = test_shared();
        let proj_a = temp_cwd().join("proj-a");
        let proj_b = temp_cwd().join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        let ctl_a1 = MockCtl::default();
        let ctl_a2 = MockCtl::default();
        let ctl_b1 = MockCtl::default();
        add_project_session(
            &shared,
            "ses_a1",
            "coord-a",
            Role::Coordinator,
            SessionStatus::Idle,
            ctl_a1.as_ctl(),
            &proj_a,
        );
        add_project_session(
            &shared,
            "ses_a2",
            "worker-a",
            Role::Worker,
            SessionStatus::Idle,
            ctl_a2.as_ctl(),
            &proj_a,
        );
        add_project_session(
            &shared,
            "ses_b1",
            "coord-b",
            Role::Coordinator,
            SessionStatus::Idle,
            ctl_b1.as_ctl(),
            &proj_b,
        );

        // Register a waiter on ses_b1 to verify it is NOT woken by proj-a broadcast.
        let (wait_tx, wait_rx) = mpsc::channel();
        {
            let mut inner = lock(&shared.inner);
            inner.waiters.push(bus::Waiter {
                session: "ses_b1".into(),
                from: None,
                reply_to: None,
                channel: None,
                tx: wait_tx,
            });
        }

        // 1. Broadcast in proj-a
        shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Broadcast,
                MsgKind::Chat,
                "hello proj-a".into(),
                None,
                None,
            )
            .unwrap();

        assert_eq!(
            ctl_a2.inputs().len(),
            1,
            "same-project peer should be nudged"
        );
        assert!(
            ctl_b1.inputs().is_empty(),
            "other project should not be nudged"
        );
        assert!(
            wait_rx.try_recv().is_err(),
            "other project waiter should not be woken"
        );
        {
            let inner = lock(&shared.inner);
            assert_eq!(inner.state.inbox_for("ses_a2", None).len(), 1);
            assert!(inner.state.inbox_for("ses_b1", None).is_empty());
        }

        // 2. ArtifactShare in proj-a should also stay isolated
        let (tx, _rx) = client_channel(None);
        handlers::session::handle_artifact(
            &shared,
            &tx,
            "ses_a1".into(),
            ertangle_core::ArtifactKind::File,
            "foo.rs".into(),
            "note".into(),
        );
        {
            let inner = lock(&shared.inner);
            assert_eq!(inner.state.inbox_for("ses_a2", None).len(), 2);
            assert!(inner.state.inbox_for("ses_b1", None).is_empty());
        }
    }

    #[test]
    fn channel_subscription_and_unsubscription_via_bus_subscribe() {
        let shared = test_shared();
        let proj_a = temp_cwd().join("proj-a");
        std::fs::create_dir_all(&proj_a).unwrap();

        let ctl_a1 = MockCtl::default();
        let ctl_a2 = MockCtl::default();
        add_project_session(
            &shared,
            "ses_a1",
            "coord-a",
            Role::Coordinator,
            SessionStatus::Idle,
            ctl_a1.as_ctl(),
            &proj_a,
        );
        add_project_session(
            &shared,
            "ses_a2",
            "worker-a",
            Role::Worker,
            SessionStatus::Idle,
            ctl_a2.as_ctl(),
            &proj_a,
        );

        // Sending to #alerts with 0 subscribers warns and does not deliver to ses_a2.
        let (_, notes) = shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Channel("alerts".into()),
                MsgKind::Chat,
                "first alert".into(),
                None,
                None,
            )
            .unwrap();
        assert!(
            notes.iter().any(|n| n.contains("#alerts")),
            "expected 0-subscriber warning, got {notes:?}"
        );
        assert!(ctl_a2.inputs().is_empty());
        assert!(lock(&shared.inner)
            .state
            .inbox_for("ses_a2", None)
            .is_empty());

        // Subscribe ses_a2 to #alerts
        let (tx, rx) = client_channel(None);
        shared.handle_bus_subscribe(&tx, "ses_a2".into(), vec!["#alerts".into()], vec![]);
        let frame = rx.rx.try_recv().unwrap();
        assert!(matches!(frame, Frame::Ok { .. }));

        let (_, notes2) = shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Channel("#alerts".into()),
                MsgKind::Chat,
                "second alert".into(),
                None,
                None,
            )
            .unwrap();
        assert!(notes2.is_empty(), "expected no warning, got {notes2:?}");
        assert_eq!(ctl_a2.inputs().len(), 1);
        {
            let inner = lock(&shared.inner);
            let msgs = inner
                .state
                .inbox_for_filtered("ses_a2", None, Some("alerts"));
            assert!(msgs.iter().any(|m| m.body == "second alert"));
        }

        // Unsubscribe ses_a2 from alerts
        shared.handle_bus_subscribe(&tx, "ses_a2".into(), vec![], vec!["alerts".into()]);
        let _ = rx.rx.try_recv().unwrap();
        let (_, notes3) = shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Channel("alerts".into()),
                MsgKind::Chat,
                "third alert".into(),
                None,
                None,
            )
            .unwrap();
        assert!(notes3.iter().any(|n| n.contains("#alerts")));
        assert_eq!(ctl_a2.inputs().len(), 1);
    }

    #[test]
    fn cross_project_addressing_and_human_only_global_broadcast() {
        let shared = test_shared();
        let proj_a = temp_cwd().join("proj-a");
        let proj_b = temp_cwd().join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        let ctl_a1 = MockCtl::default();
        let ctl_b1 = MockCtl::default();
        add_project_session(
            &shared,
            "ses_a1",
            "coord-a",
            Role::Coordinator,
            SessionStatus::Idle,
            ctl_a1.as_ctl(),
            &proj_a,
        );
        add_project_session(
            &shared,
            "ses_b1",
            "coord-b",
            Role::Coordinator,
            SessionStatus::Idle,
            ctl_b1.as_ctl(),
            &proj_b,
        );

        // Agent cannot send *:* global broadcast
        let err = shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Broadcast,
                MsgKind::Chat,
                "global".into(),
                None,
                Some("*".into()),
            )
            .unwrap_err();
        assert!(err.contains("*:*"), "unexpected error: {err}");

        // Human CAN send *:* global broadcast
        shared
            .deliver_message_noted(
                None,
                Target::Broadcast,
                MsgKind::Chat,
                "human global".into(),
                None,
                Some("*".into()),
            )
            .unwrap();
        assert_eq!(ctl_a1.inputs().len(), 1);
        assert_eq!(ctl_b1.inputs().len(), 1);

        // Cross-project proj-b:* from ses_a1 annotates [proj-a]
        shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Broadcast,
                MsgKind::Chat,
                "cross broadcast".into(),
                None,
                Some("proj-b".into()),
            )
            .unwrap();
        assert_eq!(ctl_a1.inputs().len(), 1);
        assert_eq!(ctl_b1.inputs().len(), 2);
        assert!(
            ctl_b1.inputs()[1].contains("[proj-a]"),
            "expected [proj-a] badge in nudge: {}",
            ctl_b1.inputs()[1]
        );

        // Cross-project role shorthand proj-b:coordinator (unique)
        shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Direct("coordinator".into()),
                MsgKind::Chat,
                "to coord-b".into(),
                None,
                Some("proj-b".into()),
            )
            .unwrap();
        assert_eq!(ctl_b1.inputs().len(), 3);

        // Exact session ID cross-project direct without explicit project
        shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Direct("ses_b1".into()),
                MsgKind::Chat,
                "by exact id".into(),
                None,
                None,
            )
            .unwrap();
        assert_eq!(ctl_b1.inputs().len(), 4);

        // Ambiguous role shorthand when >1 live coordinators in proj-b
        let ctl_b2 = MockCtl::default();
        add_project_session(
            &shared,
            "ses_b2",
            "coord-b2",
            Role::Coordinator,
            SessionStatus::Idle,
            ctl_b2.as_ctl(),
            &proj_b,
        );
        let amb_err = shared
            .deliver_message_noted(
                Some("ses_a1".into()),
                Target::Direct("coordinator".into()),
                MsgKind::Chat,
                "ambiguous".into(),
                None,
                Some("proj-b".into()),
            )
            .unwrap_err();
        assert!(
            amb_err.contains("Ambiguous"),
            "expected Ambiguous error, got {amb_err}"
        );
    }

    #[test]
    fn bus_inbox_channel_filter_does_not_skip_earlier_unread_direct() {
        let dir = temp_cwd();
        let shared = test_shared();
        let ctl_a = MockCtl::default();
        let ctl_b = MockCtl::default();
        add_session(
            &shared,
            "ses_a",
            "worker/a",
            SessionStatus::Idle,
            ctl_a.as_ctl(),
            &dir,
        );
        add_session(
            &shared,
            "ses_b",
            "worker/b",
            SessionStatus::Idle,
            ctl_b.as_ctl(),
            &dir,
        );
        // Subscribe ses_b to #ci
        let (sub_tx, mut sub_rx) = client_channel(None);
        shared.handle_bus_subscribe(&sub_tx, "ses_b".into(), vec!["ci".into()], vec![]);
        let _ = sub_rx.next();

        // Send a Direct message first, then a #ci channel message
        shared
            .deliver_message(
                Some("ses_a".into()),
                Target::Direct("ses_b".into()),
                MsgKind::Chat,
                "direct-1".into(),
                None,
            )
            .unwrap();
        shared
            .deliver_message(
                Some("ses_a".into()),
                Target::Channel("ci".into()),
                MsgKind::Chat,
                "ci-1".into(),
                None,
            )
            .unwrap();

        // Reading unread #ci messages must return ci-1 without marking direct-1 as read
        let (tx, mut rx) = client_channel(None);
        shared.handle_bus_inbox(&tx, "ses_b".into(), true, Some("ci".into()));
        let Frame::Messages { messages, .. } = rx.next().expect("inbox ci") else {
            panic!("expected Messages");
        };
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].body, "ci-1");

        // Unfiltered unread inbox must still contain direct-1 (and ci-1 since cursor stayed before direct-1)
        let (tx2, mut rx2) = client_channel(None);
        shared.handle_bus_inbox(&tx2, "ses_b".into(), true, None);
        let Frame::Messages { messages: all, .. } = rx2.next().expect("inbox all") else {
            panic!("expected Messages");
        };
        assert!(
            all.iter().any(|m| m.body == "direct-1"),
            "direct-1 must remain unread after channel-filtered inbox read: {all:?}"
        );
    }

    #[test]
    fn human_unscoped_broadcast_and_channel_when_default_cwd_has_no_session() {
        isolate_global_config();
        let dir = temp_cwd();
        let default_proj = dir.join("default-proj");
        let other_proj = dir.join("other-proj");
        std::fs::create_dir_all(&default_proj).unwrap();
        std::fs::create_dir_all(&other_proj).unwrap();

        let shared = Shared::restore(
            Path::new("/dev/null"),
            PolicyEngine::default(),
            default_proj.clone(),
            None,
        )
        .unwrap();
        let ctl_other = MockCtl::default();
        add_project_session(
            &shared,
            "ses_other",
            "worker/other",
            Role::Worker,
            SessionStatus::Idle,
            ctl_other.as_ctl(),
            &other_proj,
        );
        let (sub_tx, mut sub_rx) = client_channel(None);
        shared.handle_bus_subscribe(&sub_tx, "ses_other".into(), vec!["ci".into()], vec![]);
        let _ = sub_rx.next();

        // Unscoped human broadcast must be stamped with default_cwd, NOT None (global)
        let (msg_id, _) = shared
            .deliver_message_noted(
                None,
                Target::Broadcast,
                MsgKind::Chat,
                "local-only".into(),
                None,
                None,
            )
            .unwrap();
        {
            let inner = lock(&shared.inner);
            let msg = inner
                .state
                .messages
                .iter()
                .find(|m| m.id == msg_id)
                .unwrap();
            assert_eq!(
                msg.project_root.as_deref(),
                Some(default_proj.to_string_lossy().as_ref()),
                "human unscoped broadcast must stay scoped to default_cwd"
            );
        }
        assert!(
            ctl_other.inputs().is_empty(),
            "other project must not receive unscoped human broadcast"
        );

        // Unscoped human #ci must emit zero-subscriber warning even if other_proj subscribes to #ci
        let (_, notes) = shared
            .deliver_message_noted(
                None,
                Target::Channel("ci".into()),
                MsgKind::Chat,
                "ci-ping".into(),
                None,
                None,
            )
            .unwrap();
        assert!(
            notes.iter().any(|n| n.contains("#ci")),
            "expected zero-subscriber note for #ci, got {notes:?}"
        );
        assert!(ctl_other.inputs().is_empty());
    }

    #[test]
    fn nudge_unread_if_idle_includes_cross_project_badge() {
        let dir = temp_cwd();
        let proj_a = dir.join("proj-a");
        let proj_b = dir.join("proj-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();

        let shared = test_shared();
        let ctl_a = MockCtl::default();
        let ctl_b = MockCtl::default();
        add_project_session(
            &shared,
            "ses_a",
            "worker/a",
            Role::Worker,
            SessionStatus::Idle,
            ctl_a.as_ctl(),
            &proj_a,
        );
        add_project_session(
            &shared,
            "ses_b",
            "worker/b",
            Role::Worker,
            SessionStatus::Busy,
            ctl_b.as_ctl(),
            &proj_b,
        );

        // Send cross-project message while ses_b is Busy -> queued in pending_nudge
        shared
            .deliver_message_noted(
                Some("ses_a".into()),
                Target::Direct("ses_b".into()),
                MsgKind::Chat,
                "cross-proj-busy".into(),
                None,
                None,
            )
            .unwrap();
        assert!(ctl_b.inputs().is_empty());

        // Transition ses_b to Idle and trigger nudge_unread_if_idle
        shared.emit(Event::SessionStatus {
            session: "ses_b".into(),
            status: SessionStatus::Idle,
        });
        shared.nudge_unread_if_idle(&"ses_b".into());
        assert_eq!(ctl_b.inputs().len(), 1);
        assert!(
            ctl_b.inputs()[0].contains("[proj-a]"),
            "expected [proj-a] badge in deferred nudge: {}",
            ctl_b.inputs()[0]
        );
    }

    #[test]
    fn t129_max_wait_below_cache_ttl_and_consecutive_timeout_guard() {
        assert_eq!(MAX_WAIT_MS, 240_000);
        const { assert!(MAX_WAIT_MS < 300_000) };

        let dir = temp_cwd();
        let shared = test_shared();
        let ctl_a = MockCtl::default();
        let ctl_b = MockCtl::default();
        add_session(
            &shared,
            "ses_a",
            "coord",
            SessionStatus::Idle,
            ctl_a.as_ctl(),
            &dir,
        );
        add_session(
            &shared,
            "ses_b",
            "worker/b",
            SessionStatus::Idle,
            ctl_b.as_ctl(),
            &dir,
        );

        // 3 consecutive short timeouts increment the counter to MAX_CONSECUTIVE_WAIT_TIMEOUTS (3).
        for expected_count in 1..=MAX_CONSECUTIVE_WAIT_TIMEOUTS {
            let (tx, mut rx) = client_channel(None);
            shared.handle_bus_wait(&tx, "ses_a".into(), None, None, 10, None);
            let Frame::Messages {
                messages,
                timed_out,
            } = rx.next().expect("wait timeout frame")
            else {
                panic!("expected Messages");
            };
            assert!(timed_out && messages.is_empty());
            assert_eq!(
                lock(&shared.inner)
                    .consecutive_wait_timeouts
                    .get("ses_a")
                    .copied(),
                Some(expected_count)
            );
        }

        // 4th consecutive wait is rejected immediately with an actionable Idle-wakeup error.
        let (tx_blocked, mut rx_blocked) = client_channel(None);
        shared.handle_bus_wait(&tx_blocked, "ses_a".into(), None, None, 10, None);
        let Frame::Error { message } = rx_blocked.next().expect("blocked wait frame") else {
            panic!("expected Error after consecutive timeouts");
        };
        assert!(message.contains("Idle"), "unexpected error: {message}");

        // Sending a real message allows handle_bus_wait to return it and reset the counter.
        shared
            .deliver_message(
                Some("ses_b".into()),
                Target::Direct("ses_a".into()),
                MsgKind::Chat,
                "ping".into(),
                None,
            )
            .unwrap();
        let (tx_ok, mut rx_ok) = client_channel(None);
        shared.handle_bus_wait(&tx_ok, "ses_a".into(), None, None, 10, None);
        let Frame::Messages {
            messages,
            timed_out,
        } = rx_ok.next().expect("wait ok frame")
        else {
            panic!("expected Messages");
        };
        assert!(!timed_out && messages.len() == 1);
        assert!(!lock(&shared.inner)
            .consecutive_wait_timeouts
            .contains_key("ses_a"));
    }
}

#[test]
fn refresh_auth_request_replies_ok() {
    let shared = test_shared();
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, Request::RefreshAuth);
    let frame = rx.rx.try_recv().expect("RefreshAuth should reply");
    assert!(matches!(frame, Frame::Ok { note: Some(_) }));
    // Every probed agent must be reflected in the cached auth state afterwards.
    let probed = ertangle_adapter::auth::probe_all_installed();
    let inner = lock(&shared.inner);
    for auth in probed {
        assert!(inner.state.auth_statuses.contains_key(&auth.agent));
    }
}

#[test]
fn remote_info_request_reports_bound_endpoints() {
    let shared = test_shared();
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, Request::RemoteInfo);
    let Frame::RemoteInfo { info } = rx.rx.try_recv().expect("RemoteInfo should reply") else {
        panic!("expected RemoteInfo frame");
    };
    assert_eq!(info, ertangle_protocol::RemoteInfo::default());

    *lock(&shared.remote_bound) = (
        Some("100.64.0.1:7420".into()),
        Some("/t/remote.token".into()),
    );
    shared.handle(&tx, Request::RemoteInfo);
    let Frame::RemoteInfo { info } = rx.rx.try_recv().unwrap() else {
        panic!("expected RemoteInfo frame");
    };
    assert_eq!(info.listen.as_deref(), Some("100.64.0.1:7420"));
    assert_eq!(info.token_file.as_deref(), Some("/t/remote.token"));
    assert!(info.web.is_none());
}

#[test]
fn token_source_path_follows_resolve_token_precedence() {
    let flag_file = RemoteOptions {
        token_file: Some("/x/y.token".into()),
        ..Default::default()
    };
    assert_eq!(
        crate::server::token_source_path(&flag_file),
        Some("/x/y.token".into())
    );
    let flag_token = RemoteOptions {
        token: Some("abc".into()),
        ..Default::default()
    };
    assert_eq!(crate::server::token_source_path(&flag_token), None);
}

// -----------------------------------------------------------------------
// Cross-host message forwarding (T152): two daemons in one process
// -----------------------------------------------------------------------

struct XHostPair {
    sender: Arc<Shared>,
    receiver: Arc<Shared>,
    ctl: MockCtl,
    recv_root: PathBuf,
}

/// The per-host token a pairing leaves on both sides.
const PEER_TOKEN: &str = "peer-secret-token";

/// Writes `contents` to a 0600 file in a fresh temp dir.
fn secret_file(name: &str, contents: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = ertangle_test_support::temp_dir("ertangle-xhost-secret").join(name);
    fs::write(&path, format!("{contents}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

/// Starts a receiver daemon listening on loopback (one `peer` session in project `api`) and a
/// sender daemon paired with it as host `gpu`: pinned static keys, per-host token, and config
/// files in temp dirs.
fn xhost_pair(max_hops: Option<u32>, rate: Option<u32>) -> XHostPair {
    let receiver = test_shared();
    *receiver.auth_token.lock().unwrap() = Some("tok".into());
    let recv_root = temp_cwd().join("api");
    fs::create_dir_all(&recv_root).unwrap();
    let ctl = MockCtl::default();
    add_session(
        &receiver,
        "ses_peer",
        "peer",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &recv_root,
    );
    let sender = test_shared();
    let (sender_key, receiver_key) = (
        sender.noise_key().unwrap().public_base64(),
        receiver.noise_key().unwrap().public_base64(),
    );
    let peer_token = secret_file("peer.token", PEER_TOKEN);
    receiver.xhost.lock().unwrap().cfg_override = Some(
        Config::parse(&format!(
            "[cross_host]\nhost_name = \"gpu\"\n\
             [hosts.laptop]\ntoken_file = \"{}\"\npublic_key = \"{sender_key}\"\n",
            peer_token.display()
        ))
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let rs = receiver.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let sh = rs.clone();
            std::thread::spawn(move || {
                let _ = handle_conn(sh, ConnStream::Tcp(s), true);
            });
        }
    });
    sender.xhost.lock().unwrap().cfg_override = Some(
        Config::parse(&format!(
            "[hosts.gpu]\naddr = \"{addr}\"\ntoken_file = \"{}\"\npublic_key = \"{receiver_key}\"\n\
             [cross_host]\nhost_name = \"laptop\"",
            peer_token.display()
        ))
        .unwrap(),
    );
    for sh in [&sender, &receiver] {
        let mut rt = sh.xhost.lock().unwrap();
        if let Some(cfg) = rt.cfg_override.as_mut() {
            cfg.cross_host.limits.max_hops = max_hops;
            cfg.cross_host.limits.rate_limit_per_min = rate;
        }
    }
    // Anything pinned or edited later goes to temp files, never the developer's config.
    for sh in [&sender, &receiver] {
        sh.xhost.lock().unwrap().config_path =
            Some(ertangle_test_support::temp_dir("ertangle-xhost-cfg").join("config.toml"));
    }
    XHostPair {
        sender,
        receiver,
        ctl,
        recv_root,
    }
}

/// Makes every test message unique so the duplicate-content loop guard never trips on a same-millisecond clock.
static XSEND_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn xsend(sh: &Arc<Shared>, project: &str, to: &str, reply_to: Option<String>) -> Frame {
    let (tx, mut rx) = client_channel(None);
    sh.handle_bus_send(
        &tx,
        crate::bus::BusSendParams {
            from: Some("human".into()),
            to: Target::Direct(to.into()),
            kind: MsgKind::Chat,
            body: format!(
                "hello {} {}",
                now_millis(),
                XSEND_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ),
            reply_to,
            project: Some(project.into()),
        },
    );
    rx.next().expect("send response")
}

fn err_text(f: Frame) -> String {
    match f {
        Frame::Error { message } => message,
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn xhost_message_is_delivered_to_remote_inbox() {
    let p = xhost_pair(None, None);
    let Frame::Ok { note: Some(note) } = xsend(&p.sender, "api@gpu", "peer", None) else {
        panic!("expected ok");
    };
    assert!(note.contains("gpu"), "{note}");
    let (tx, mut rx) = client_channel(None);
    p.receiver
        .handle_bus_inbox(&tx, "ses_peer".into(), true, None);
    let Frame::Messages { messages, .. } = rx.next().unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].from, "human@laptop");
    assert_eq!(messages[0].project_root.as_deref(), p.recv_root.to_str());
    let _ = &p.ctl;
}

#[test]
fn xhost_label_at_host_reply_is_routed_from_the_sender_project() {
    let p = xhost_pair(None, None);
    let root = temp_cwd();
    let ctl = MockCtl::default();
    add_session(
        &p.sender,
        "ses_me",
        "me",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &root,
    );
    let send = |from: &str, to: &str| {
        let (tx, mut rx) = client_channel(None);
        p.sender.handle_bus_send(
            &tx,
            crate::bus::BusSendParams {
                from: Some(from.into()),
                to: Target::Direct(to.into()),
                kind: MsgKind::Answer,
                body: format!("reply {to}"),
                reply_to: None,
                project: None,
            },
        );
        rx.next().expect("send response")
    };

    // The receiver knows no project named like the sender's: an explicit error pointing at
    // `scratch@host` instead of a lost message.
    let e = err_text(send("ses_me", "peer@gpu"));
    assert!(e.contains("scratch@"), "{e}");

    // A sender project that shares the receiver's project name gets through.
    let api_root = temp_cwd().join("api");
    fs::create_dir_all(&api_root).unwrap();
    add_session(
        &p.sender,
        "ses_me2",
        "me2",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &api_root,
    );
    let Frame::Ok { note: Some(note) } = send("ses_me2", "peer@gpu") else {
        panic!("expected ok");
    };
    assert!(note.contains("gpu"), "{note}");
    let (tx, mut rx) = client_channel(None);
    p.receiver
        .handle_bus_inbox(&tx, "ses_peer".into(), true, None);
    let Frame::Messages { messages, .. } = rx.next().unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].from, "me2@laptop");

    // Unregistered hosts and non-session senders keep the local behaviour.
    let to = Target::Direct("peer@nope".into());
    assert!(p.sender.reply_route(Some("ses_me"), &to).is_none());
    let to = Target::Direct("peer@gpu".into());
    assert!(p.sender.reply_route(None, &to).is_none());
}

#[test]
fn read_line_capped_enforces_the_limit() {
    use crate::server::read_line_capped;
    let mut line = String::new();
    let mut ok: &[u8] = b"abc\nrest";
    assert_eq!(read_line_capped(&mut ok, &mut line, 4).unwrap(), 4);
    assert_eq!(line, "abc\n");
    assert_eq!(ok, b"rest");
    // Too long, including a cut inside a multi-byte character.
    for input in ["abcdef", "abc中文"] {
        let mut r = input.as_bytes();
        let e = read_line_capped(&mut r, &mut String::new(), 4).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{input}");
        assert!(e.to_string().contains("size limit"), "{e}");
    }
}

#[test]
fn unauthenticated_connection_is_dropped_on_an_oversized_line() {
    use std::io::{Read, Write};
    let shared = test_shared();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        handle_conn(shared, ConnStream::Tcp(s), true)
    });
    let mut c = TcpStream::connect(addr).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    // The write may fail once the server closes, which is the expected outcome.
    let mut line = vec![b'a'; 256 * 1024];
    if let Some(first) = line.first_mut() {
        *first = b'{'; // anything else is closed before a line is read (T163)
    }
    let _ = c.write_all(&line);
    assert!(server.join().unwrap().is_err());
    let mut rest = Vec::new();
    // A reset is as good as EOF here.
    let _ = c.read_to_end(&mut rest);
}

#[test]
fn xhost_offline_host_fails_immediately_without_queueing() {
    let p = xhost_pair(None, None);
    // Re-point the remote to a closed port.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    {
        let mut rt = p.sender.xhost.lock().unwrap();
        let cfg = rt.cfg_override.as_mut().unwrap();
        cfg.hosts.get_mut("gpu").unwrap().addr = addr.to_string();
    }
    let start = std::time::Instant::now();
    let e = err_text(xsend(&p.sender, "api@gpu", "peer", None));
    assert!(e.contains("不排隊"), "{e}");
    assert!(start.elapsed() < Duration::from_secs(4));
    let (tx, mut rx) = client_channel(None);
    p.receiver
        .handle_bus_inbox(&tx, "ses_peer".into(), true, None);
    let Frame::Messages { messages, .. } = rx.next().unwrap() else {
        panic!("expected Messages");
    };
    assert!(messages.is_empty());
}

#[test]
fn xhost_unmapped_project_and_unknown_host_fail_on_sender() {
    let p = xhost_pair(None, None);
    let e = err_text(xsend(&p.sender, "web@gpu", "peer", None));
    assert!(
        e.contains("找不到專案「web」") && e.contains("scratch@host"),
        "{e}"
    );
    let e = err_text(xsend(&p.sender, "api@nope", "peer", None));
    assert!(e.contains("未登記"), "{e}");
}

#[test]
fn xhost_loop_is_dropped_when_hops_exceed_limit() {
    let p = xhost_pair(Some(2), None);
    // Pretend the message being replied to already travelled 2 hops.
    p.sender
        .xhost
        .lock()
        .unwrap()
        .remember_hops_for_test("msg_old", 2);
    let e = err_text(xsend(&p.sender, "api@gpu", "peer", Some("msg_old".into())));
    assert!(e.contains("迴圈"), "{e}");
    // The receiver enforces it too, independent of the sender.
    let (tx, mut rx) = client_channel(None);
    tx.set_peer_host("laptop");
    p.receiver.handle_bus_relay(
        &tx,
        crate::xhost::RelayMsg {
            origin_host: "laptop".into(),
            from: "x".into(),
            project_root: p.recv_root.to_string_lossy().to_string(),
            project_name: None,
            to: Target::Direct("peer".into()),
            kind: MsgKind::Chat,
            body: "loop".into(),
            id: "msg_loop".into(),
            reply_to: None,
            hops: 3,
            req_id: None,
        },
    );
    assert!(err_text(rx.next().unwrap()).contains("迴圈"));
}

fn xhost_conn(p: &XHostPair) -> Arc<crate::xhost_link::HostConn> {
    p.sender
        .xhost_conn_for_test("gpu")
        .expect("pooled connection")
}

#[test]
fn xhost_many_messages_use_one_connection() {
    let p = xhost_pair(None, None);
    for _ in 0..5 {
        let f = xsend(&p.sender, "api@gpu", "peer", None);
        assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    }
    assert_eq!(xhost_conn(&p).connects(), 1);
}

#[test]
fn xhost_disconnect_fails_in_flight_ask_immediately_and_reconnect_works() {
    let p = xhost_pair(None, None);
    p.sender.xhost.lock().unwrap().timing = Some(crate::xhost_link::Timing {
        backoff_base: Duration::from_millis(50),
        ..Default::default()
    });
    add_session(
        &p.sender,
        "ses_asker",
        "asker",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &temp_cwd(),
    );
    // The ask itself: a Question the receiver never answers.
    let (tx, mut rx) = client_channel(None);
    p.sender.handle_bus_send(
        &tx,
        crate::bus::BusSendParams {
            from: Some("ses_asker".into()),
            to: Target::Direct("peer".into()),
            kind: MsgKind::Question,
            body: "q?".into(),
            reply_to: None,
            project: Some("api@gpu".into()),
        },
    );
    let Frame::Ok { note: Some(n) } = rx.next().unwrap() else {
        panic!("ask not sent");
    };
    let qid = n.split_whitespace().nth(1).unwrap().to_string();
    // Waiter is blocked for up to a minute, then the link drops.
    let (wtx, mut wrx) = client_channel(None);
    p.sender.handle_bus_wait(
        &wtx,
        "ses_asker".into(),
        None,
        Some(qid.clone()),
        60_000,
        None,
    );
    let t0 = std::time::Instant::now();
    xhost_conn(&p).kill_for_test();
    let Frame::Messages { messages, .. } = wrx.next().unwrap() else {
        panic!("expected Messages");
    };
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert_eq!(messages[0].from, crate::xhost::XHOST_SYSTEM_SENDER);
    assert!(
        messages[0].body.contains("timed_out"),
        "{}",
        messages[0].body
    );
    // A wait registered after the drop learns the same thing at once.
    let (w2, mut r2) = client_channel(None);
    p.sender
        .handle_bus_wait(&w2, "ses_asker".into(), None, Some(qid), 60_000, None);
    let Frame::Messages { messages, .. } = r2.next().unwrap() else {
        panic!("expected Messages");
    };
    assert_eq!(messages[0].from, crate::xhost::XHOST_SYSTEM_SENDER);
    // After the backoff the connection comes back and messages flow again.
    let mut ok = false;
    for _ in 0..100 {
        if matches!(xsend(&p.sender, "api@gpu", "peer", None), Frame::Ok { .. }) {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ok, "did not reconnect");
    assert_eq!(xhost_conn(&p).connects(), 2);
}

#[test]
fn xhost_rate_limit_applies_per_remote() {
    let p = xhost_pair(None, Some(2));
    assert!(matches!(
        xsend(&p.sender, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));
    assert!(matches!(
        xsend(&p.sender, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));
    let e = err_text(xsend(&p.sender, "api@gpu", "peer", None));
    assert!(e.contains("速率"), "{e}");
}

#[test]
fn xhost_receiver_rate_limit_applies_per_origin() {
    let p = xhost_pair(None, Some(1));
    let relay = |id: &str| {
        let (tx, mut rx) = client_channel(None);
        tx.set_peer_host("laptop");
        p.receiver.handle_bus_relay(
            &tx,
            crate::xhost::RelayMsg {
                origin_host: "laptop".into(),
                from: "x".into(),
                project_root: p.recv_root.to_string_lossy().to_string(),
                project_name: None,
                to: Target::Direct("peer".into()),
                kind: MsgKind::Chat,
                body: id.into(),
                id: id.into(),
                reply_to: None,
                hops: 1,
                req_id: None,
            },
        );
        rx.next().unwrap()
    };
    assert!(matches!(relay("m1"), Frame::Ok { .. }));
    assert!(err_text(relay("m2")).contains("速率"));
}

#[test]
fn local_project_routing_is_unchanged_by_xhost() {
    let p = xhost_pair(None, None);
    assert!(!p
        .sender
        .is_cross_send(Some("api"), &Target::Direct("x".into())));
    assert!(p
        .sender
        .is_cross_send(Some("api@gpu"), &Target::Direct("x".into())));
}

// -----------------------------------------------------------------------
// Resumable bundle transfer (T153)
// -----------------------------------------------------------------------

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    git_in(dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join("a.txt"), "base\n").unwrap();
    git_in(dir, &["add", "."]);
    git_in(dir, &["commit", "-q", "-m", "base"]);
}

/// Deterministic incompressible bytes so the bundle spans several 1 MiB chunks.
fn noise(len: usize) -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

struct XferEnv {
    p: XHostPair,
    sender_repo: PathBuf,
}

/// Receiver repo with a base commit; sender repo cloned from it plus a `feature` branch carrying
/// ~3 MiB of new content. Sender maps its repo path to the receiver's root.
fn xfer_env() -> XferEnv {
    let p = xhost_pair(None, None);
    init_repo(&p.recv_root);
    // Same basename as the receiver's project, which is how a name finds its project.
    let sender_repo = ertangle_test_support::temp_dir("ertangle-xfer-sender").join("api");
    fs::create_dir_all(&sender_repo).unwrap();
    git_in(
        &sender_repo,
        &["clone", "-q", p.recv_root.to_str().unwrap(), "."],
    );
    git_in(&sender_repo, &["checkout", "-q", "-b", "feature"]);
    fs::write(sender_repo.join("big.bin"), noise(3 * 1024 * 1024)).unwrap();
    git_in(&sender_repo, &["add", "."]);
    git_in(&sender_repo, &["commit", "-q", "-m", "big"]);
    for (sh, name) in [(&p.sender, "send"), (&p.receiver, "recv")] {
        let mut rt = sh.xhost.lock().unwrap();
        let cfg = rt.cfg_override.as_mut().unwrap();
        cfg.cross_host.limits.staging_dir = Some(
            ertangle_test_support::temp_dir(&format!("ertangle-xfer-{name}"))
                .to_string_lossy()
                .to_string(),
        );
        cfg.cross_host.limits.xfer_retry_attempts = Some(8);
    }
    p.sender.xhost.lock().unwrap().timing = Some(crate::xhost_link::Timing {
        backoff_base: Duration::from_millis(40),
        backoff_max: Duration::from_millis(160),
        ..Default::default()
    });
    XferEnv { p, sender_repo }
}

/// Generous deadline: a loaded CI machine can need several seconds per chunk.
fn wait_xfer(sh: &Arc<Shared>, id: &str) -> crate::xfer::SendState {
    for _ in 0..1800 {
        if let Some(st) = sh.xfer_state_for_test(id) {
            if !matches!(st.status, crate::xfer::SendStatus::Running) {
                return st;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let progress = sh
        .xfer_state_for_test(id)
        .map(|st| (st.attempts, st.have_chunks, st.sent_chunks, st.total_chunks));
    panic!("transfer did not finish; (attempts, have, sent, total) = {progress:?}");
}

fn resume_roundtrip() {
    resume_roundtrip_in(&xfer_env());
}

fn resume_roundtrip_in(env: &XferEnv) {
    env.p.sender.xhost.lock().unwrap().xfer_interrupt_after = Some(1);
    let id = env
        .p
        .sender
        .xfer_start(
            &format!("{}@gpu", env.sender_repo.display()),
            "feature",
            None,
        )
        .unwrap();
    let st = wait_xfer(&env.p.sender, &id);
    assert!(
        matches!(st.status, crate::xfer::SendStatus::Done(_)),
        "{:?}",
        st.status
    );
    assert!(st.total_chunks >= 3, "chunks {}", st.total_chunks);
    assert!(
        st.attempts >= 2,
        "interrupted once, so a second attempt ran"
    );
    assert_eq!(st.sent_chunks, st.total_chunks, "no chunk sent twice");
    assert_eq!(st.have_chunks, st.total_chunks);
    let tip = git_in(&env.sender_repo, &["rev-parse", "feature"]);
    assert_eq!(
        git_in(
            &env.p.recv_root,
            &["rev-parse", "refs/ertangle/xfer/feature"]
        ),
        tip
    );
    // Uncommitted content is never part of the transfer and the receiver's worktree is untouched.
    assert!(!env.p.recv_root.join("big.bin").exists());
    // Binary frames carry the chunks.
    let frames = env.p.receiver.xhost.lock().unwrap().xfer_blob_frames;
    assert!(frames >= 3, "binary frames used: {frames}");
}

#[test]
fn xfer_resumes_after_interrupt_and_sends_only_missing_chunks() {
    resume_roundtrip();
}

/// A receiver that needs longer than an ordinary request allows must be waited for: giving up
/// would resend chunks it is still working on.
#[test]
fn slow_receiver_does_not_restart_the_transfer() {
    let env = xfer_env();
    let ordinary = Duration::from_secs(1);
    if let Some(timing) = env.p.sender.xhost.lock().unwrap().timing.as_mut() {
        timing.request = ordinary;
    }
    let receiving = env.p.receiver.xhost.lock().unwrap().xfer_lock.clone();
    let id = env
        .p
        .sender
        .xfer_start(
            &format!("{}@gpu", env.sender_repo.display()),
            "feature",
            None,
        )
        .unwrap();
    {
        let _busy = receiving.lock().unwrap();
        let st = env.p.sender.xfer_state_for_test(&id).unwrap();
        assert!(matches!(st.status, crate::xfer::SendStatus::Running));
        std::thread::sleep(ordinary + Duration::from_millis(500));
    }
    let st = wait_xfer(&env.p.sender, &id);
    assert!(
        matches!(st.status, crate::xfer::SendStatus::Done(_)),
        "{:?}",
        st.status
    );
    assert_eq!(st.attempts, 1, "the transfer was restarted");
    assert_eq!(st.sent_chunks, st.total_chunks, "no chunk sent twice");
}

/// Several transfers share one host link while it keeps dropping: every chunk must still land
/// in its own transfer, and every assembled bundle must match what was announced.
#[test]
fn concurrent_xfers_survive_repeated_link_drops_intact() {
    let env = xfer_env();
    let branches = ["feature", "feature-b", "feature-c", "feature-d"];
    for (salt, branch) in branches.iter().enumerate().skip(1) {
        git_in(&env.sender_repo, &["checkout", "-q", "-b", branch, "main"]);
        let mut data = noise(2 * 1024 * 1024 + salt);
        data.iter_mut().for_each(|b| *b ^= salt as u8);
        fs::write(env.sender_repo.join("big.bin"), data).unwrap();
        git_in(&env.sender_repo, &["add", "."]);
        git_in(&env.sender_repo, &["commit", "-q", "-m", branch]);
    }
    let sender = &env.p.sender;
    let target = format!("{}@gpu", env.sender_repo.display());
    let ids: Vec<String> = branches
        .iter()
        .map(|b| sender.xfer_start(&target, b, None).unwrap())
        .collect();
    let states = || -> Vec<crate::xfer::SendState> {
        ids.iter()
            .map(|id| sender.xfer_state_for_test(id).unwrap())
            .collect()
    };
    // Each drop waits for further progress, so the drops are spread over the transfers. They
    // stay below the retry limit: one transfer spends at most one attempt per drop.
    let mut drops = 0;
    for _ in 0..1000 {
        let now = states();
        let sent: u32 = now.iter().map(|s| s.sent_chunks).sum();
        let running = now
            .iter()
            .any(|s| matches!(s.status, crate::xfer::SendStatus::Running));
        if !running || drops == 5 {
            break;
        }
        if sent > drops * 2 {
            if let Some(conn) = sender.xhost_conn_for_test("gpu") {
                conn.kill_for_test();
                drops += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(drops > 0, "no drop happened mid-transfer");
    for (id, branch) in ids.iter().zip(branches) {
        let st = wait_xfer(sender, id);
        assert!(
            matches!(st.status, crate::xfer::SendStatus::Done(_)),
            "{branch}: {:?}",
            st.status
        );
        assert_eq!(
            git_in(
                &env.p.recv_root,
                &["rev-parse", &format!("refs/ertangle/xfer/{branch}")]
            ),
            git_in(&env.sender_repo, &["rev-parse", branch])
        );
    }
}

/// Raw relay connection to the pair's receiver, authenticated as the paired host `laptop`.
struct RawRelay {
    stream: ConnStream,
    reader: BufReader<ConnStream>,
}

impl RawRelay {
    /// Dials with the pair's pinned keys and per-host token, without sending anything.
    fn dial(p: &XHostPair) -> Self {
        let remote = p.sender.xhost_config().hosts["gpu"].clone();
        let pinned =
            crate::noise::decode_public_key(remote.public_key.as_deref().unwrap()).unwrap();
        let local = p.sender.noise_key().unwrap();
        let stream = crate::client::dial(
            || std::net::TcpStream::connect(&remote.addr).map_err(|e| e.to_string()),
            Some(PEER_TOKEN),
            Some(&pinned),
            Some(&local),
        )
        .unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self { stream, reader }
    }

    /// Dials as a TUI client would: no pinned keys, the receiver's shared token.
    fn connect_shared(p: &XHostPair) -> Self {
        let addr = p.sender.xhost_config().hosts["gpu"].addr.clone();
        let stream = crate::client::dial(
            || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string()),
            Some("tok"),
            None,
            None,
        )
        .unwrap();
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let reader = BufReader::new(stream.try_clone().unwrap());
        let mut me = Self { stream, reader };
        me.hello();
        me
    }

    fn connect(p: &XHostPair) -> Self {
        let mut me = Self::dial(p);
        me.hello();
        me
    }

    fn hello(&mut self) {
        self.send(&Request::Hello {
            client: crate::xhost::RELAY_CLIENT.into(),
            since: None,
            token: None,
            epoch: None,
            caps: Vec::new(),
        });
    }

    fn send(&mut self, req: &Request) {
        let line = encode_line(req).unwrap();
        self.stream.write_all(line.as_bytes()).unwrap();
    }

    /// Next frame, or `None` once the receiver closed the connection.
    fn next(&mut self) -> Option<Frame> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {
                    if let Ok(f) = decode_line::<Frame>(line.trim()) {
                        if matches!(f, Frame::Error { .. } | Frame::RelayAck { .. }) {
                            return Some(f);
                        }
                    }
                }
            }
        }
    }
}

fn blob_request(p: &XHostPair, blob_len: u32, sha: &str) -> Request {
    let header = crate::xfer_codec::WireMsg::Chunk {
        xfer_id: "x1".into(),
        seq: 0,
        sha256: sha.into(),
        data: Vec::new(),
    };
    Request::XferRelay {
        origin_host: "laptop".into(),
        project_root: p.recv_root.to_string_lossy().to_string(),
        req_id: "r1".into(),
        project_name: None,
        payload: serde_json::to_string(&header).unwrap(),
        blob_len: Some(blob_len),
    }
}

/// The receiver answers with an error frame and then drops the connection.
fn assert_closed_with_error(r: &mut RawRelay) {
    assert!(matches!(r.next(), Some(Frame::Error { .. })));
    assert!(r.next().is_none(), "connection must be closed");
}

#[test]
fn xfer_blob_with_oversize_length_closes_connection_before_reading() {
    let p = xfer_env().p;
    let mut r = RawRelay::connect(&p);
    // No payload bytes follow: a receiver that tried to read or allocate would hang (5s timeout).
    let started = std::time::Instant::now();
    r.send(&blob_request(&p, u32::MAX, "00"));
    assert_closed_with_error(&mut r);
    assert!(started.elapsed() < Duration::from_secs(4));
    let mut r = RawRelay::connect(&p);
    r.send(&blob_request(
        &p,
        crate::xfer_codec::MAX_BLOB_LEN as u32 + 1,
        "00",
    ));
    assert_closed_with_error(&mut r);
}

#[test]
fn xfer_blob_truncated_payload_closes_connection() {
    let p = xfer_env().p;
    let mut r = RawRelay::connect(&p);
    r.send(&blob_request(&p, 100, "00"));
    r.stream.write_all(b"only ten b").unwrap();
    // Closing both directions leaves no way to read an error back: the link just ends.
    r.stream.shutdown();
    assert!(r.next().is_none(), "connection must be closed");
}

#[test]
fn xfer_blob_hash_mismatch_closes_connection() {
    let p = xfer_env().p;
    let mut r = RawRelay::connect(&p);
    r.send(&blob_request(
        &p,
        4,
        &crate::xfer_codec::sha256_hex(b"other"),
    ));
    r.stream.write_all(b"abcd").unwrap();
    assert_closed_with_error(&mut r);
}

#[test]
fn xfer_over_cap_is_rejected_before_any_transfer() {
    let env = xfer_env();
    env.p
        .sender
        .xhost
        .lock()
        .unwrap()
        .cfg_override
        .as_mut()
        .unwrap()
        .cross_host
        .limits
        .max_transfer_bytes = Some(1000);
    let err = env
        .p
        .sender
        .xfer_start(
            &format!("{}@gpu", env.sender_repo.display()),
            "feature",
            None,
        )
        .unwrap_err();
    assert!(err.contains("超過"), "{err}");
    let recv_cfg = env.p.receiver.xfer_cfg_for_test();
    let staged = fs::read_dir(crate::xfer::staging_root(&recv_cfg))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(staged, 0, "nothing reached the receiver");
}

#[test]
fn xfer_without_common_ancestor_is_refused_with_reason() {
    let env = xfer_env();
    let stranger = ertangle_test_support::temp_dir("ertangle-xfer-stranger").join("api");
    fs::create_dir_all(&stranger).unwrap();
    git_in(&stranger, &["init", "-q", "-b", "main"]);
    fs::write(stranger.join("b.txt"), "unrelated\n").unwrap();
    git_in(&stranger, &["add", "."]);
    git_in(&stranger, &["commit", "-q", "-m", "unrelated root"]);
    let err = env
        .p
        .sender
        .xfer_start(&format!("{}@gpu", stranger.display()), "main", None)
        .unwrap_err();
    assert!(err.contains("共同祖先"), "{err}");
}

#[test]
fn xfer_receiver_rejects_bad_hashes_and_caps() {
    use crate::xfer::recv_step;
    use crate::xfer_codec::{chunk_count, sha256_hex, WireMsg};
    let repo = ertangle_test_support::temp_dir("ertangle-xfer-recv");
    init_repo(&repo);
    let staging = ertangle_test_support::temp_dir("ertangle-xfer-stage");
    let mut cfg = Config::parse("").unwrap().cross_host;
    cfg.limits.staging_dir = Some(staging.to_string_lossy().to_string());
    cfg.limits.staging_cap_bytes = Some(1500);
    let root = repo.to_string_lossy().to_string();
    let now = std::time::SystemTime::now();
    let data = b"hello bundle".to_vec();
    let begin = |id: &str, size: u64, sha: String| WireMsg::Begin {
        xfer_id: id.into(),
        branch: "feature".into(),
        total_size: size,
        total_chunks: chunk_count(size),
        sha256: sha,
    };
    // Whole-content hash mismatch is fatal.
    let wrong = sha256_hex(b"something else");
    assert!(matches!(
        recv_step(&cfg, &root, begin("a1", data.len() as u64, wrong), now).reply,
        WireMsg::Missing { .. }
    ));
    // A corrupted chunk is rejected as retryable.
    let bad = recv_step(
        &cfg,
        &root,
        WireMsg::Chunk {
            xfer_id: "a1".into(),
            seq: 0,
            sha256: sha256_hex(b"nope"),
            data: data.clone(),
        },
        now,
    );
    assert!(matches!(bad.reply, WireMsg::Rejected { retry: true, .. }));
    let ok = recv_step(
        &cfg,
        &root,
        WireMsg::Chunk {
            xfer_id: "a1".into(),
            seq: 0,
            sha256: sha256_hex(&data),
            data,
        },
        now,
    );
    assert_eq!(ok.reply, WireMsg::Missing { missing: vec![] });
    let fin = recv_step(
        &cfg,
        &root,
        WireMsg::Finish {
            xfer_id: "a1".into(),
        },
        now,
    );
    match fin.reply {
        WireMsg::Rejected { reason, retry } => {
            assert!(!retry);
            assert!(reason.contains("雜湊"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    // Re-announcing the same transfer is a resume: it does not reserve capacity twice,
    // while a second transfer that no longer fits is refused.
    let again = recv_step(&cfg, &root, begin("a2", 1000, sha256_hex(b"x")), now);
    assert!(matches!(again.reply, WireMsg::Missing { .. }));
    for _ in 0..2 {
        let resumed = recv_step(&cfg, &root, begin("a2", 1000, sha256_hex(b"x")), now);
        assert!(matches!(resumed.reply, WireMsg::Missing { .. }));
    }
    let over = recv_step(&cfg, &root, begin("a3", 1000, sha256_hex(b"y")), now);
    assert!(matches!(over.reply, WireMsg::Rejected { retry: false, .. }));
    // A transfer above the per-transfer cap is refused outright.
    let mut small = cfg.clone();
    small.limits.max_transfer_bytes = Some(10);
    let big = recv_step(&small, &root, begin("a4", 11, sha256_hex(b"z")), now);
    assert!(matches!(big.reply, WireMsg::Rejected { retry: false, .. }));
}

#[test]
fn xfer_staging_is_purged_after_ttl_without_progress() {
    use crate::xfer::{purge_stale, recv_step};
    use crate::xfer_codec::{sha256_hex, WireMsg};
    let repo = ertangle_test_support::temp_dir("ertangle-xfer-purge");
    init_repo(&repo);
    let staging = ertangle_test_support::temp_dir("ertangle-xfer-purge-stage");
    let mut cfg = Config::parse("").unwrap().cross_host;
    cfg.limits.staging_dir = Some(staging.to_string_lossy().to_string());
    let now = std::time::SystemTime::now();
    let r = recv_step(
        &cfg,
        &repo.to_string_lossy(),
        WireMsg::Begin {
            xfer_id: "old".into(),
            branch: "feature".into(),
            total_size: 5,
            total_chunks: 1,
            sha256: sha256_hex(b"12345"),
        },
        now,
    );
    assert!(matches!(r.reply, WireMsg::Missing { .. }));
    let ttl = Duration::from_secs(24 * 3600);
    assert_eq!(purge_stale(&staging, ttl, now), 0);
    assert!(staging.join("old").is_dir());
    let later = now + Duration::from_secs(25 * 3600);
    assert_eq!(purge_stale(&staging, ttl, later), 1);
    assert!(!staging.join("old").exists());
}

// ---------------------------------------------------------------------------
// Cross-host audit log (T155)
// ---------------------------------------------------------------------------

/// Audit entries emitted so far, oldest first.
fn xaudits(sh: &Arc<Shared>) -> Vec<ertangle_core::XHostAudit> {
    sh.inner
        .lock()
        .unwrap()
        .backlog
        .iter()
        .filter_map(|r| match &r.event {
            Event::XHostAudit { audit } => Some(audit.clone()),
            _ => None,
        })
        .collect()
}

/// Audit entries of `op`, once at least one exists: a transfer's state changes before its audit
/// entry is written, so reading right after `wait_xfer` can find none yet.
fn wait_xaudits_op(sh: &Arc<Shared>, op: &str) -> Vec<ertangle_core::XHostAudit> {
    for _ in 0..400 {
        let found = xaudits_op(sh, op);
        if !found.is_empty() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Vec::new()
}

fn xaudits_op(sh: &Arc<Shared>, op: &str) -> Vec<ertangle_core::XHostAudit> {
    xaudits(sh).into_iter().filter(|a| a.op == op).collect()
}

#[test]
fn xhost_audit_delivery_logs_one_event_per_side_without_body() {
    let p = xhost_pair(None, None);
    let _ = xsend(&p.sender, "api@gpu", "peer", None);
    let sent = xaudits_op(&p.sender, "msg_send");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].outcome, "ok");
    assert_eq!(sent[0].host, "gpu");
    assert_eq!(sent[0].project, "api");
    assert_eq!(sent[0].target, "peer");
    assert!(sent[0].size.is_some_and(|n| n > 0));
    assert_eq!(sent[0].sha256.as_deref().map(str::len), Some(64));
    let recv = xaudits_op(&p.receiver, "msg_recv");
    assert_eq!(recv.len(), 1, "{recv:?}");
    assert_eq!(recv[0].outcome, "ok");
    assert_eq!(recv[0].host, "laptop");
    assert_eq!(recv[0].sha256, sent[0].sha256, "same body, same hash");
    // The serialized log line must carry no body text.
    for sh in [&p.sender, &p.receiver] {
        for a in xaudits(sh) {
            let line = serde_json::to_string(&Event::XHostAudit { audit: a }).unwrap();
            assert!(!line.contains("hello"), "{line}");
        }
    }
}

#[test]
fn xhost_audit_logs_rate_limit_rejection() {
    let p = xhost_pair(None, Some(1));
    assert!(matches!(
        xsend(&p.sender, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));
    let _ = xsend(&p.sender, "api@gpu", "peer", None);
    let sent = xaudits_op(&p.sender, "msg_send");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[1].outcome, "rejected");
    assert_eq!(sent[1].reason.as_deref(), Some("rate_limit"));
}

#[test]
fn xhost_audit_logs_hop_loop_rejection() {
    let p = xhost_pair(Some(2), None);
    p.sender
        .xhost
        .lock()
        .unwrap()
        .remember_hops_for_test("msg_old", 2);
    let _ = xsend(&p.sender, "api@gpu", "peer", Some("msg_old".into()));
    let sent = xaudits_op(&p.sender, "msg_send");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].reason.as_deref(), Some("hop_loop"));
    let (tx, _rx) = client_channel(None);
    tx.set_peer_host("laptop");
    p.receiver.handle_bus_relay(
        &tx,
        crate::xhost::RelayMsg {
            origin_host: "laptop".into(),
            from: "x".into(),
            project_root: p.recv_root.to_string_lossy().to_string(),
            project_name: None,
            to: Target::Direct("peer".into()),
            kind: MsgKind::Chat,
            body: "loop".into(),
            id: "msg_loop".into(),
            reply_to: None,
            hops: 3,
            req_id: None,
        },
    );
    let recv = xaudits_op(&p.receiver, "msg_recv");
    assert_eq!(recv.len(), 1, "{recv:?}");
    assert_eq!(recv[0].reason.as_deref(), Some("hop_loop"));
}

#[test]
fn xfer_audit_logs_start_fail_resume_complete_once_each() {
    let env = xfer_env();
    env.p
        .sender
        .xhost
        .lock()
        .unwrap()
        .cfg_override
        .as_mut()
        .unwrap()
        .cross_host
        .limits
        .xfer_retry_attempts = Some(1);
    env.p.sender.xhost.lock().unwrap().xfer_interrupt_after = Some(1);
    let id = env
        .p
        .sender
        .xfer_start(
            &format!("{}@gpu", env.sender_repo.display()),
            "feature",
            None,
        )
        .unwrap();
    let st = wait_xfer(&env.p.sender, &id);
    assert!(matches!(st.status, crate::xfer::SendStatus::Failed(_)));
    assert_eq!(xaudits_op(&env.p.sender, "xfer_start").len(), 1);
    let failed = wait_xaudits_op(&env.p.sender, "xfer_fail");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].outcome, "failed");
    assert_eq!(failed[0].id.as_deref(), Some(id.as_str()));
    // The dropped connection needs a few backoff retries to come back.
    env.p
        .sender
        .xhost
        .lock()
        .unwrap()
        .cfg_override
        .as_mut()
        .unwrap()
        .cross_host
        .limits
        .xfer_retry_attempts = Some(8);
    env.p.sender.xfer_resume(&id).unwrap();
    let st = wait_xfer(&env.p.sender, &id);
    assert!(
        matches!(st.status, crate::xfer::SendStatus::Done(_)),
        "{:?}",
        st.status
    );
    assert_eq!(xaudits_op(&env.p.sender, "xfer_resume").len(), 1);
    let done = wait_xaudits_op(&env.p.sender, "xfer_complete");
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0].sha256.as_deref(), Some(st.sha256.as_str()));
    assert_eq!(done[0].size, Some(st.size));
    // Every Begin that reaches the receiver is audited, and a resume may
    // legitimately retry Begin while the killed connection is still being
    // replaced (the backoff retries above). Expect at least the initial run
    // plus the resume, never an exact count.
    let starts = xaudits_op(&env.p.receiver, "xfer_recv_start").len();
    assert!(starts >= 2, "{starts}");
    assert_eq!(xaudits_op(&env.p.receiver, "xfer_recv_complete").len(), 1);
    // Only sizes and hashes: no bundle bytes, no file content.
    for a in xaudits(&env.p.sender) {
        let line = serde_json::to_string(&a).unwrap();
        assert!(!line.contains("big.bin"), "{line}");
    }
}

#[test]
fn xfer_audit_logs_rejections_on_both_sides() {
    let env = xfer_env();
    // A project name the receiver does not know is refused (and audited) on both sides.
    let stray = ertangle_test_support::temp_dir("ertangle-xfer-stray").join("stray");
    fs::create_dir_all(&stray).unwrap();
    git_in(
        &stray,
        &["clone", "-q", env.sender_repo.to_str().unwrap(), "."],
    );
    git_in(&stray, &["checkout", "-q", "feature"]);
    let err = env
        .p
        .sender
        .xfer_start(&format!("{}@gpu", stray.display()), "feature", None)
        .unwrap_err();
    assert!(err.contains("找不到專案"), "{err}");
    let sent = xaudits_op(&env.p.sender, "xfer_start");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].outcome, "rejected");
    let recv = xaudits_op(&env.p.receiver, "xfer_recv_fail");
    assert_eq!(recv.len(), 1, "{recv:?}");
}

/// Pairs a second sender daemon as host `name` with the pair's receiver (own key and token).
fn add_paired_sender(p: &XHostPair, name: &str) -> Arc<Shared> {
    let sender = test_shared();
    let file = secret_file(&format!("{name}.token"), &format!("tok_{name}"));
    let key = sender.noise_key().unwrap().public_base64();
    let receiver_key = p.receiver.noise_key().unwrap().public_base64();
    let addr = p.sender.xhost_config().hosts["gpu"].addr.clone();
    p.receiver
        .xhost
        .lock()
        .unwrap()
        .cfg_override
        .as_mut()
        .unwrap()
        .hosts
        .insert(
            name.into(),
            crate::config::HostCfg {
                token_file: Some(file.display().to_string()),
                public_key: Some(key),
                ..Default::default()
            },
        );
    sender.xhost.lock().unwrap().cfg_override = Some(
        Config::parse(&format!(
            "[hosts.gpu]\naddr = \"{addr}\"\ntoken_file = \"{}\"\npublic_key = \"{receiver_key}\"\n\
             [cross_host]\nhost_name = \"{name}\"\n",
            file.display()
        ))
        .unwrap(),
    );
    sender
}

#[test]
fn xhost_revoking_one_paired_host_leaves_the_others_working() {
    let p = xhost_pair(None, None);
    let desktop = add_paired_sender(&p, "desktop");
    assert!(matches!(
        xsend(&p.sender, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));
    assert!(matches!(
        xsend(&desktop, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));

    // Disable laptop while desktop remains valid (even on laptop's existing pooled connection).
    p.receiver
        .xhost
        .lock()
        .unwrap()
        .cfg_override
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("laptop")
        .unwrap()
        .enabled = false;

    let err = err_text(xsend(&p.sender, "api@gpu", "peer", None));
    assert!(err.contains("停用"), "expected disabled error, got: {err}");
    assert!(matches!(
        xsend(&desktop, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));
}

#[test]
fn xhost_origin_host_claims_never_change_who_a_relay_is_from() {
    let p = xhost_pair(None, None);
    let _desktop = add_paired_sender(&p, "desktop");
    let root = p.recv_root.to_string_lossy().to_string();

    // Authenticated as laptop, but claims origin_host = "desktop" on BusRelay.
    let mut r = RawRelay::connect(&p);
    r.send(&Request::BusRelay {
        origin_host: "desktop".into(),
        from: "human".into(),
        project_root: root.clone(),
        to: Target::Direct("peer".into()),
        kind: MsgKind::Chat,
        body: "spoofed".into(),
        id: "msg_spoof".into(),
        reply_to: None,
        hops: 1,
        req_id: Some("req_bus_spoof".into()),
        project_name: None,
    });
    match r.next().expect("bus relay ack") {
        Frame::RelayAck {
            req_id,
            ok,
            message,
        } => {
            assert_eq!(req_id, "req_bus_spoof");
            assert!(ok, "{message:?}");
        }
        other => panic!("expected RelayAck, got {other:?}"),
    }

    // Authenticated as laptop, but claims origin_host = "desktop" on XferRelay.
    let xfer_begin = crate::xfer_codec::WireMsg::Begin {
        xfer_id: "x_spoof".into(),
        branch: "main".into(),
        total_size: 10,
        total_chunks: 1,
        sha256: "00".repeat(32),
    };
    r.send(&Request::XferRelay {
        origin_host: "desktop".into(),
        project_root: root.clone(),
        project_name: None,
        req_id: "req_xfer_spoof".into(),
        payload: serde_json::to_string(&xfer_begin).unwrap(),
        blob_len: None,
    });
    match r.next().expect("xfer relay ack") {
        Frame::RelayAck {
            req_id,
            ok,
            message,
        } => {
            assert_eq!(req_id, "req_xfer_spoof");
            assert!(ok, "{message:?}");
        }
        other => panic!("expected RelayAck, got {other:?}"),
    }

    // A shared-token (TUI) client is no paired host, so it cannot relay as one at all.
    let mut shared_conn = RawRelay::connect_shared(&p);
    shared_conn.send(&Request::BusRelay {
        origin_host: "laptop".into(),
        from: "human".into(),
        project_root: root,
        to: Target::Direct("peer".into()),
        kind: MsgKind::Chat,
        body: "spoofed-via-shared".into(),
        id: "msg_spoof_shared".into(),
        reply_to: None,
        hops: 1,
        req_id: Some("req_shared_spoof".into()),
        project_name: None,
    });
    match shared_conn.next().expect("shared spoof ack") {
        Frame::RelayAck { ok, message, .. } => {
            assert!(!ok);
            assert!(
                message.as_deref().is_some_and(|e| e.contains("not_paired")),
                "{message:?}"
            );
        }
        other => panic!("expected RelayAck, got {other:?}"),
    }

    // The authenticated message is attributed to laptop, whatever it claimed.
    let recv_audits = xaudits_op(&p.receiver, "msg_recv");
    assert_eq!(recv_audits[0].host, "laptop", "{recv_audits:?}");
    assert_eq!(recv_audits[0].outcome, "ok");
    assert_eq!(
        recv_audits[1].reason.as_deref(),
        Some("not_paired"),
        "{recv_audits:?}"
    );
}

// ---------------------------------------------------------------------------
// Cross-host spawn, human confirmation, trust & fetch/merge (T154)
// ---------------------------------------------------------------------------

fn setup_xhost_spawn_env() -> XferEnv {
    xfer_env()
}

/// Waits for the session-less question posted for `session` and returns its id and content.
fn wait_question_for(sh: &Arc<Shared>, session: &str) -> (String, ertangle_core::UserQuestion) {
    for _ in 0..400 {
        let found = sh
            .inner
            .lock()
            .unwrap()
            .state
            .pending_questions
            .iter()
            .find(|(_, q)| q.session == session)
            .map(|(id, q)| (id.clone(), q.clone()));
        if let Some(found) = found {
            return found;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("no pending question for session {session}");
}

/// Answers an existing question through the normal client request path.
fn answer_question(sh: &Arc<Shared>, session: &str, id: &str, answers: Vec<String>) -> Frame {
    let (tx, rx) = crate::client_channel(None);
    sh.handle(
        &tx,
        Request::AnswerQuestion {
            session: session.into(),
            id: id.into(),
            answers,
        },
    );
    rx.rx
        .recv_timeout(Duration::from_secs(5))
        .expect("answer reply")
}

/// Starts a cross-host spawn of `sender_repo` onto `gpu` and returns the reply channel.
fn start_cross_spawn(env: &XferEnv, perm: Option<PermissionPolicy>) -> crate::ClientRx {
    let (tx, rx) = crate::client_channel(None);
    env.p.sender.handle(
        &tx,
        Request::Spawn(dummy_spawn_req(
            Some(format!("{}@gpu", env.sender_repo.display())),
            perm,
        )),
    );
    rx
}

/// Makes `prog` resolve to a stub that stays up until its input closes or it is killed, like
/// an agent waiting for work, by putting its directory first on
/// `PATH`. First, so a real install on this machine is never launched (it would be handed
/// the test's prompt and spend quota); every machine then behaves like CI, which has none.
/// A stub that exited at once made its session end on its own, racing every test that
/// expects the session to still be there.
#[cfg(unix)]
fn put_fake_agent_first_on_path(prog: &str) {
    use std::os::unix::fs::PermissionsExt;
    let mut env = EnvGuard::lock();
    let dir = std::env::temp_dir().join("ertangle-fake-agents-v2");
    fs::create_dir_all(&dir).unwrap();
    let stub = dir.join(prog);
    if !stub.exists() {
        // Renamed into place: another test process shares the directory and must never see
        // a stub that is not executable yet.
        let partial = dir.join(format!("{prog}.{}", std::process::id()));
        fs::write(&partial, "#!/bin/sh\nexec cat >/dev/null\n").unwrap();
        fs::set_permissions(&partial, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&partial, &stub).unwrap();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    if dirs.first() != Some(&dir) {
        dirs.retain(|d| d != &dir);
        dirs.insert(0, dir);
        env.set("PATH", std::env::join_paths(dirs).unwrap());
    }
    env.persist();
}

#[cfg(not(unix))]
fn put_fake_agent_first_on_path(_prog: &str) {}

fn dummy_spawn_req(
    project: Option<String>,
    perm: Option<PermissionPolicy>,
) -> ertangle_protocol::SpawnRequest {
    ertangle_protocol::SpawnRequest {
        kind: None,
        cwd: None,
        label: Some("worker/remote".into()),
        role: Some(Role::Worker),
        prompt: Some("implement feature X".into()),
        worktree: true,
        transport: ertangle_protocol::Transport::Auto,
        permission: perm,
        parent: None,
        model: None,
        effort: None,
        attachments: vec![],
        inherit_from: None,
        scratch: false,
        args: vec![],
        budget_usd: None,
        channels: vec![],
        project,
    }
}

#[test]
fn xhost_spawn_unpaired_rejected_with_pairing_hint_and_audited() {
    let env = setup_xhost_spawn_env();

    // Direct relay from an unpaired host is rejected before any policy or consent step.
    let (rtx, rrx) = crate::client_channel(None);
    crate::xhost_spawn::handle_xhost_spawn_relay(
        &env.p.receiver,
        &rtx,
        "alpha".into(),
        "/a".into(),
        env.p.recv_root.to_string_lossy().to_string(),
        None,
        None,
        "req_unpaired".into(),
        dummy_spawn_req(None, Some(PermissionPolicy::Auto)),
    );
    let Frame::RelayAck { ok, message, .. } = rrx.rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected RelayAck");
    };
    assert!(!ok);
    let message = message.unwrap_or_default();
    assert!(message.starts_with("not_paired"), "{message}");
    assert!(message.contains("hosts pair"), "{message}");
    assert!(env
        .p
        .receiver
        .inner
        .lock()
        .unwrap()
        .state
        .pending_questions
        .is_empty());

    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(recv.len(), 1, "{recv:?}");
    assert_eq!(recv[0].outcome, "rejected");
    assert_eq!(recv[0].reason.as_deref(), Some("not_paired"));
}

#[test]
fn xhost_spawn_rejects_bypass_permission_on_sender_and_receiver() {
    let env = setup_xhost_spawn_env();
    let (tx, rx) = crate::client_channel(None);
    env.p.sender.handle(
        &tx,
        Request::Spawn(dummy_spawn_req(
            Some(format!("{}@gpu", env.sender_repo.display())),
            Some(PermissionPolicy::Bypass),
        )),
    );
    let frame = rx
        .rx
        .recv_timeout(Duration::from_secs(30))
        .expect("spawn reply");
    let Frame::Error { message } = frame else {
        panic!("expected error, got {frame:?}");
    };
    assert!(message.contains("bypass"), "{message}");
    let sent = xaudits_op(&env.p.sender, "spawn_send");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].reason.as_deref(), Some("bypass_forbidden"));

    // Even if a hostile peer sends XHostSpawnRelay directly with bypass, receiver rejects it.
    let (rtx, rrx) = crate::client_channel(None);
    rtx.set_peer_host("laptop");
    crate::xhost_spawn::handle_xhost_spawn_relay(
        &env.p.receiver,
        &rtx,
        "laptop".into(),
        "/a".into(),
        env.p.recv_root.to_string_lossy().to_string(),
        None,
        None,
        "req_bypass".into(),
        dummy_spawn_req(None, Some(PermissionPolicy::Bypass)),
    );
    let rframe = rrx
        .rx
        .recv_timeout(Duration::from_secs(5))
        .expect("relay reply");
    let Frame::RelayAck { ok, message, .. } = rframe else {
        panic!("expected RelayAck, got {rframe:?}");
    };
    assert!(!ok);
    assert!(message.unwrap_or_default().contains("bypass"));
}

#[test]
fn xhost_spawn_and_fetch_attribute_to_the_authenticated_host() {
    let env = setup_xhost_spawn_env();
    let _desktop = add_paired_sender(&env.p, "desktop");
    let root = env.p.recv_root.to_string_lossy().to_string();

    // Authenticated as laptop but claiming desktop: handled and audited as laptop.
    let (rtx, rrx) = crate::client_channel(None);
    rtx.set_peer_host("laptop");
    crate::xhost_spawn::handle_xhost_spawn_relay(
        &env.p.receiver,
        &rtx,
        "desktop".into(),
        "/a".into(),
        root.clone(),
        None,
        None,
        "req_spawn_spoof".into(),
        dummy_spawn_req(None, Some(PermissionPolicy::Bypass)),
    );
    let Frame::RelayAck { ok, message, .. } = rrx.rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected RelayAck");
    };
    assert!(!ok);
    assert!(message.unwrap_or_default().contains("bypass"));
    let spawn_audits = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(spawn_audits.last().unwrap().host, "laptop");
}

#[test]
fn xhost_fetch_diff_and_merge_transfers_only_committed_content() {
    fetch_diff_and_merge_in(&setup_xhost_spawn_env());
}

fn fetch_diff_and_merge_in(env: &XferEnv) {
    let branch = "ertangle/ses_remote1";

    // Create a committed branch on receiver plus an uncommitted file that must NOT be transferred.
    git_in(&env.p.recv_root, &["checkout", "-q", "-b", branch]);
    fs::write(
        env.p.recv_root.join("worker_committed.txt"),
        "hello from B\n",
    )
    .unwrap();
    git_in(&env.p.recv_root, &["add", "worker_committed.txt"]);
    git_in(&env.p.recv_root, &["commit", "-q", "-m", "worker commit"]);
    fs::write(env.p.recv_root.join("uncommitted_secret.txt"), "dirty\n").unwrap();
    git_in(&env.p.recv_root, &["checkout", "-q", "main"]);

    // Register tracked remote worker on sender.
    let sid = "ses_remote1".to_string();
    env.p.sender.xhost.lock().unwrap().remote_workers.insert(
        sid.clone(),
        crate::xhost_spawn::RemoteWorker {
            scratch: false,
            session_id: sid.clone(),
            host: "gpu".into(),
            local_root: env.sender_repo.to_string_lossy().to_string(),
            remote_root: env.p.recv_root.to_string_lossy().to_string(),
            branch: Some(branch.into()),
            label: "worker/remote".into(),
            parent: None,
        },
    );

    // 1. WorktreeDiff fetches the branch via T153 bundle transfer and returns only committed changes.
    let (dtx, drx) = crate::client_channel(None);
    env.p.sender.handle(
        &dtx,
        Request::WorktreeDiff {
            session: sid.clone(),
            stat_only: false,
            paths: vec![],
            max_lines: None,
            fold_generated: true,
        },
    );
    let Frame::Diff { diff, .. } = drx.rx.recv_timeout(Duration::from_secs(10)).expect("diff")
    else {
        panic!("expected Frame::Diff");
    };
    assert!(diff.contains("worker_committed.txt"), "{diff}");
    assert!(!diff.contains("uncommitted_secret.txt"), "{diff}");

    // 2. WorktreeMerge merges the committed changes into sender's repo (ensure sender is on main).
    git_in(&env.sender_repo, &["checkout", "-q", "main"]);
    git_in(&env.sender_repo, &["config", "user.name", "t"]);
    git_in(&env.sender_repo, &["config", "user.email", "t@t"]);
    git_in(&env.sender_repo, &["config", "commit.gpgsign", "false"]);
    let (mtx, mrx) = crate::client_channel(None);
    env.p.sender.handle(
        &mtx,
        Request::WorktreeMerge {
            session: sid.clone(),
            dry_run: false,
            resolve: false,
            auto_resolve: false,
            requester: None,
            strategy: Some(ertangle_protocol::MergeStrategy::Merge),
        },
    );
    let mframe = mrx.rx.recv_timeout(Duration::from_secs(10)).expect("merge");
    let Frame::Ok { note } = mframe else {
        panic!("expected Frame::Ok on merge, got {mframe:?}");
    };
    assert!(note.unwrap_or_default().contains("已合併"), "merge note");
    assert_eq!(
        fs::read_to_string(env.sender_repo.join("worker_committed.txt")).unwrap(),
        "hello from B\n"
    );
    assert!(!env.sender_repo.join("uncommitted_secret.txt").exists());

    let merge_audits = xaudits_op(&env.p.sender, "xhost_merge");
    assert_eq!(merge_audits.len(), 1);
    assert_eq!(merge_audits[0].outcome, "ok");
}

/// Receiver with one extra project session per name (same-named projects live in different
/// parent dirs), on top of the pair's own `api` project.
fn setup_named_xhost_env(names: &[&str]) -> (XferEnv, Vec<PathBuf>) {
    let env = setup_xhost_spawn_env();
    let base = ertangle_test_support::temp_dir("ertangle-xhost-named");
    let mut paths = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let p = base.join(format!("slot_{i}")).join(name);
        fs::create_dir_all(&p).unwrap();
        init_repo(&p);
        add_session(
            &env.p.receiver,
            &format!("ses_named_{i}"),
            if i == 0 { "peer_named" } else { "other_named" },
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            &p,
        );
        paths.push(p);
    }
    (env, paths)
}

fn spawn_to(env: &XferEnv, project: &str) -> crate::ClientRx {
    let (tx, rx) = crate::client_channel(None);
    env.p.sender.handle(
        &tx,
        Request::Spawn(dummy_spawn_req(
            Some(project.into()),
            Some(PermissionPolicy::Auto),
        )),
    );
    rx
}

#[test]
fn xhost_spawn_resolves_by_name_and_host_only() {
    // The receiver really starts the default agent; CI has none installed.
    put_fake_agent_first_on_path("opencode");
    let (env, paths) = setup_named_xhost_env(&["ertangle"]);
    let expected_root = paths[0].to_string_lossy().to_string();

    // 1. project@host resolves on the receiver by exact name.
    let frame = spawn_to(&env, "ertangle@gpu")
        .rx
        .recv_timeout(Duration::from_secs(30))
        .expect("spawn reply");
    assert!(
        matches!(frame, Frame::Ok { .. }),
        "expected Ok, got {frame:?}"
    );

    // 2. @host (host-only) resolves to the project named like the sender's own.
    let (tx2, rx2) = crate::client_channel(None);
    env.p.sender.handle(
        &tx2,
        Request::Spawn(host_only_spawn_from(&named_sender_dir("ertangle"))),
    );
    let frame2 = rx2
        .rx
        .recv_timeout(Duration::from_secs(30))
        .expect("host-only spawn");
    assert!(
        matches!(frame2, Frame::Ok { .. }),
        "expected Ok, got {frame2:?}"
    );

    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(recv.len(), 2, "{recv:?}");
    assert!(recv.iter().all(|a| a.outcome == "ok"));
    assert!(recv
        .iter()
        .all(|a| a.reason.as_deref() == Some("resolved_by_name")));
    assert!(recv.iter().all(|a| a.project == expected_root));

    let workers = env.p.sender.xhost.lock().unwrap().remote_workers.clone();
    assert_eq!(workers.len(), 2);
    assert!(workers.values().all(|w| w.remote_root == expected_root));
}

#[test]
fn xhost_spawn_asks_user_between_ambiguous_names_and_points_to_scratch_otherwise() {
    put_fake_agent_first_on_path("opencode");
    let (env, paths) = setup_named_xhost_env(&["svc", "svc"]);
    let p0 = paths[0].to_string_lossy().to_string();
    let p1 = paths[1].to_string_lossy().to_string();

    // Zero match on spawn: the error names `scratch@host` as the way out.
    let Frame::Error { message } = spawn_to(&env, "missing@gpu")
        .rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
    else {
        panic!("expected error for missing name");
    };
    assert!(message.contains("scratch@host"), "{message}");

    // Ambiguous match on spawn: the receiver user picks one of the candidate paths.
    let rx = spawn_to(&env, "svc@gpu");
    let (q_id, q) = wait_question_for(&env.p.receiver, "xhost-spawn");
    assert!(q.options.iter().any(|o| o.label == p0), "{q:?}");
    assert!(q.options.iter().any(|o| o.label == p1), "{q:?}");
    assert!(q.options.iter().any(|o| o.label == "拒絕"), "{q:?}");
    assert!(matches!(
        answer_question(&env.p.receiver, "xhost-spawn", &q_id, vec![p1.clone()]),
        Frame::Ok { .. }
    ));
    assert!(matches!(
        rx.rx.recv_timeout(Duration::from_secs(30)).unwrap(),
        Frame::Ok { .. }
    ));

    // Host-only from an unrelated project is rejected the same way.
    let Frame::Error { message } = spawn_to(&env, "@gpu")
        .rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
    else {
        panic!("expected error for unmatched host-only");
    };
    assert!(message.contains("scratch@host"), "{message}");

    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(recv.len(), 3);
    assert_eq!(recv[0].reason.as_deref(), Some("no_project_match"));
    assert_eq!(recv[1].outcome, "ok");
    assert_eq!(recv[1].reason.as_deref(), Some("resolved_by_user_choice"));
    assert_eq!(recv[1].project, p1);
    assert_eq!(recv[2].reason.as_deref(), Some("no_project_match"));
}

#[test]
fn xhost_spawn_similar_names_ask_user_and_deny_or_timeout_reject() {
    put_fake_agent_first_on_path("opencode");
    let (env, paths) = setup_named_xhost_env(&["svc-server", "svc-client"]);
    let p0 = paths[0].to_string_lossy().to_string();

    // "svc" matches both basenames as a substring: the user chooses one.
    let rx = spawn_to(&env, "svc@gpu");
    let (q_id, q) = wait_question_for(&env.p.receiver, "xhost-spawn");
    assert_eq!(q.options.len(), 3, "{q:?}");
    assert!(
        q.options.iter().any(|o| o.label == p0),
        "expected {p0} in {q:?}"
    );
    assert!(matches!(
        answer_question(&env.p.receiver, "xhost-spawn", &q_id, vec![p0.clone()]),
        Frame::Ok { .. }
    ));
    assert!(matches!(
        rx.rx.recv_timeout(Duration::from_secs(30)).unwrap(),
        Frame::Ok { .. }
    ));
    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(
        recv.last().unwrap().reason.as_deref(),
        Some("asked_similar")
    );
    assert_eq!(recv.last().unwrap().project, p0);

    // An explicit rejection rejects the spawn.
    let rx = spawn_to(&env, "svc@gpu");
    let (q_id, _) = wait_question_for(&env.p.receiver, "xhost-spawn");
    assert!(matches!(
        answer_question(&env.p.receiver, "xhost-spawn", &q_id, vec!["拒絕".into()]),
        Frame::Ok { .. }
    ));
    let frame = rx.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(matches!(frame, Frame::Error { .. }), "got {frame:?}");
    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(recv.last().unwrap().outcome, "rejected");
    assert_eq!(
        recv.last().unwrap().reason.as_deref(),
        Some("asked_similar")
    );

    // An empty answer (timeout) also rejects.
    let rx = spawn_to(&env, "svc@gpu");
    let (q_id, _) = wait_question_for(&env.p.receiver, "xhost-spawn");
    assert!(matches!(
        answer_question(&env.p.receiver, "xhost-spawn", &q_id, vec![]),
        Frame::Ok { .. }
    ));
    let frame = rx.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(matches!(frame, Frame::Error { .. }), "got {frame:?}");
    assert_eq!(
        xaudits_op(&env.p.receiver, "spawn_recv")
            .last()
            .unwrap()
            .reason
            .as_deref(),
        Some("asked_similar")
    );
}

#[test]
fn xhost_msg_resolves_by_name_and_never_guesses_among_ambiguous_names() {
    let (env, _) = setup_named_xhost_env(&["ertangle"]);
    let send = |env: &XferEnv, project: &str| {
        let (tx, rx) = crate::client_channel(None);
        env.p.sender.handle(
            &tx,
            Request::BusSend {
                from: None,
                to: Target::Direct("peer_named".into()),
                kind: MsgKind::Chat,
                body: "hello via name".into(),
                reply_to: None,
                project: Some(project.into()),
            },
        );
        rx.rx
            .recv_timeout(Duration::from_secs(5))
            .expect("bus send")
    };
    let frame = send(&env, "ertangle@gpu");
    assert!(
        matches!(frame, Frame::Ok { .. }),
        "expected Ok, got {frame:?}"
    );
    let recv = xaudits_op(&env.p.receiver, "msg_recv");
    assert_eq!(recv.len(), 1);
    assert_eq!(recv[0].outcome, "ok");
    assert_eq!(recv[0].reason.as_deref(), Some("resolved_by_name"));

    // Messages cannot ask the human, so two projects of one name are an error.
    let (env2, _) = setup_named_xhost_env(&["ertangle", "ertangle"]);
    let frame2 = send(&env2, "ertangle@gpu");
    assert!(matches!(frame2, Frame::Error { .. }), "got {frame2:?}");
    let recv2 = xaudits_op(&env2.p.receiver, "msg_recv");
    assert_eq!(recv2.len(), 1);
    assert_eq!(recv2[0].outcome, "rejected");
    assert_eq!(recv2[0].reason.as_deref(), Some("ambiguous_name"));
}

// -----------------------------------------------------------------------
// PAKE cross-host pairing (T162)
// -----------------------------------------------------------------------

struct PakeEnv {
    a: Arc<Shared>,
    b: Arc<Shared>,
    a_cfg: PathBuf,
    b_cfg: PathBuf,
    addr: String,
}

/// Two daemons persisting to real config files; B listens on loopback with auth required.
fn pake_env(b_extra: &str) -> PakeEnv {
    let dir = ertangle_test_support::temp_dir("ertangle-pake");
    let daemon = |name: &str, host: &str, extra: &str| {
        let sh = test_shared();
        let cfg = dir.join(name).join("config.toml");
        fs::create_dir_all(dir.join(name)).unwrap();
        fs::write(
            &cfg,
            format!("[cross_host]\nhost_name = \"{host}\"\n{extra}"),
        )
        .unwrap();
        {
            let mut rt = sh.xhost.lock().unwrap();
            rt.config_path = Some(cfg.clone());
        }
        (sh, cfg)
    };
    let (a, a_cfg) = daemon("a", "laptop", "");
    let (b, b_cfg) = daemon("b", "gpu", b_extra);
    *b.auth_token.lock().unwrap() = Some("tok".into());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let rs = b.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let sh = rs.clone();
            std::thread::spawn(move || {
                let _ = handle_conn(sh, ConnStream::Tcp(s), true);
            });
        }
    });
    PakeEnv {
        a,
        b,
        a_cfg,
        b_cfg,
        addr,
    }
}

fn pake_local(
    a: &Arc<Shared>,
    pair_id: Option<&str>,
    code: Option<&str>,
    addr: Option<&str>,
) -> Frame {
    let (tx, rx) = client_channel(None);
    a.handle(
        &tx,
        Request::XHostPair {
            host: "gpu".into(),
            pair_id: pair_id.map(Into::into),
            code: code.map(Into::into),
            addr: addr.map(Into::into),
        },
    );
    rx.rx
        .recv_timeout(Duration::from_secs(20))
        .expect("pair reply")
}

fn pake_begin(env: &PakeEnv) -> String {
    match pake_local(&env.a, None, None, Some(&env.addr)) {
        Frame::XHostPair {
            ok: true,
            pair_id: Some(id),
            ..
        } => id,
        other => panic!("expected begin reply, got {other:?}"),
    }
}

fn pake_code(env: &PakeEnv) -> String {
    let rt = env.b.xhost.lock().unwrap();
    rt.pending_pake
        .as_ref()
        .expect("pending pairing")
        .code
        .clone()
}

/// Submits `code` and returns `(ok, message)`.
fn pake_submit(env: &PakeEnv, pair_id: &str, code: &str) -> (bool, String) {
    match pake_local(&env.a, Some(pair_id), Some(code), None) {
        Frame::XHostPair { ok, message, .. } => (ok, message.unwrap_or_default()),
        other => panic!("expected submit reply, got {other:?}"),
    }
}

fn pake_error(frame: Frame) -> String {
    match frame {
        Frame::Error { message } => message,
        other => panic!("expected error, got {other:?}"),
    }
}

fn a_token(env: &PakeEnv) -> Option<String> {
    Config::load_file(&env.a_cfg)
        .hosts
        .get("gpu")
        .and_then(|r| r.resolve_token())
}

fn assert_nothing_written(env: &PakeEnv) {
    assert!(Config::load_file(&env.a_cfg).hosts.is_empty());
    assert!(Config::load_file(&env.b_cfg).hosts.is_empty());
    assert!(!env.a_cfg.parent().unwrap().join("tokens").exists());
    assert!(!env.b_cfg.parent().unwrap().join("tokens").exists());
}

fn wrong_code(actual: &str) -> String {
    if actual == "000000" {
        "000001".to_string()
    } else {
        "000000".to_string()
    }
}

fn last_reason(sh: &Arc<Shared>, op: &str) -> String {
    xaudits_op(sh, op)
        .last()
        .and_then(|a| a.reason.clone())
        .unwrap_or_default()
}

/// A bare unauthenticated connection to B.
struct RawPeer {
    w: std::net::TcpStream,
    r: BufReader<std::net::TcpStream>,
}

impl RawPeer {
    fn connect(env: &PakeEnv) -> Self {
        let w = std::net::TcpStream::connect(&env.addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let r = BufReader::new(w.try_clone().unwrap());
        Self { w, r }
    }

    /// Sends `req` and returns the reply, or `None` if B closed the connection.
    fn call(&mut self, req: &Request) -> Option<Frame> {
        self.w
            .write_all(ertangle_protocol::encode_line(req).unwrap().as_bytes())
            .unwrap();
        let mut line = String::new();
        if self.r.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        Some(ertangle_protocol::decode_line(line.trim()).unwrap())
    }

    fn init(&mut self, host: &str) -> Option<Frame> {
        self.call(&Request::PairInit {
            origin_host: host.into(),
        })
    }

    /// Runs the sender's half correctly, letting `tamper` alter message and tag before sending.
    fn confirm(
        &mut self,
        challenge: Frame,
        code: &str,
        tamper: impl FnOnce(&mut Vec<u8>, &mut String),
    ) -> Option<Frame> {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let Frame::PairChallenge {
            pair_id,
            host_name,
            spake_msg,
            public_key: Some(b_key),
            ..
        } = challenge
        else {
            panic!("expected PairChallenge, got {challenge:?}");
        };
        let a_key = crate::noise::StaticKey::generate().unwrap().public_base64();
        let msg_b = b64.decode(spake_msg).unwrap();
        let (spake, mut msg_a) = spake2::Spake2::<spake2::Ed25519Group>::start_a(
            &spake2::Password::new(code.as_bytes()),
            &spake2::Identity::new(b"laptop"),
            &spake2::Identity::new(host_name.as_bytes()),
        );
        let key = spake.finish(&msg_b).unwrap();
        let keys = crate::xhost_pake::derive_keys(&key, "laptop", &host_name).unwrap();
        // No listener on this side: B reaches it over the connection it dials.
        let mut tag = crate::xhost_pake::confirm_tag(
            &keys.confirm_a,
            crate::xhost_pake::Transcript {
                pair_id: &pair_id,
                msg_a: &msg_a,
                msg_b: &msg_b,
                static_keys: (&a_key, &b_key),
                reverse: "",
            },
        )
        .unwrap();
        tamper(&mut msg_a, &mut tag);
        self.call(&Request::PairConfirm {
            pair_id,
            spake_msg: b64.encode(msg_a),
            confirm_tag: tag,
            public_key: Some(a_key),
            listen_addr: None,
            reverse_channel: true,
        })
    }
}

fn refused(frame: Option<Frame>) -> bool {
    matches!(frame, Some(Frame::PairResult { ok: false, .. }))
}

fn wait_slot_free(env: &PakeEnv) {
    for _ in 0..200 {
        if env.b.xhost.lock().unwrap().pending_pake.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("pending pairing was not released");
}

#[test]
fn pake_pairing_persists_a_per_host_token_on_both_sides() {
    use std::os::unix::fs::PermissionsExt;
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    let (q_id, q) = wait_question_for(&env.b, "xhost-pair");
    assert!(q.question.contains(&code), "{q:?}");
    let (ok, message) = pake_submit(&env, &pair_id, &code);
    assert!(ok, "{message}");

    let token = a_token(&env).expect("A token");
    let a = Config::load_file(&env.a_cfg);
    let remote = &a.hosts["gpu"];
    assert_eq!(remote.addr, env.addr);
    assert!(remote.enabled && remote.paired_at.is_some());
    let b = Config::load_file(&env.b_cfg);
    let peer = &b.hosts["laptop"];
    assert_eq!(peer.resolve_token().as_deref(), Some(token.as_str()));
    for file in [&remote.token_file, &peer.token_file] {
        let path = file.as_deref().unwrap();
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{path}");
    }
    assert!(!fs::read_to_string(&env.a_cfg).unwrap().contains(&token));
    assert!(!fs::read_to_string(&env.b_cfg).unwrap().contains(&token));
    assert!(!env
        .b
        .inner
        .lock()
        .unwrap()
        .state
        .pending_questions
        .contains_key(&q_id));
    for op in ["pair_init", "pair_ok"] {
        assert_eq!(xaudits_op(&env.b, op).len(), 1, "{op}");
    }

    // The next connection proves the host over Noise IK; the shared token still works for TUIs.
    assert!(matches!(
        peer_auth(&env, &token),
        crate::AuthResult::Peer { host } if host == "laptop"
    ));
    assert!(matches!(
        env.b.authenticate_hello(Some("tok")),
        crate::AuthResult::SharedToken
    ));

    // Re-pairing replaces the per-host token.
    let pair_id = pake_begin(&env);
    let (ok, message) = pake_submit(&env, &pair_id, &pake_code(&env));
    assert!(ok, "{message}");
    assert_ne!(a_token(&env).unwrap(), token);
    assert!(matches!(
        peer_auth(&env, &token),
        crate::AuthResult::Rejected { .. }
    ));
}

#[test]
fn pake_wrong_code_invalidates_and_writes_nothing() {
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    let (ok, _) = pake_submit(&env, &pair_id, &wrong_code(&code));
    assert!(!ok);
    assert_nothing_written(&env);
    assert!(env.b.xhost.lock().unwrap().pending_pake.is_none());
    assert_eq!(last_reason(&env.b, "pair_failed"), "invalid_code");
    // The session is spent: even the right code no longer works.
    assert!(matches!(
        pake_local(&env.a, Some(&pair_id), Some(&code), None),
        Frame::Error { .. } | Frame::XHostPair { ok: false, .. }
    ));
    assert_nothing_written(&env);
}

#[test]
fn pake_tampered_message_or_tag_persists_nothing() {
    type Tamper = fn(&mut Vec<u8>, &mut String);
    let cases: [Tamper; 3] = [
        |msg, _| msg[5] ^= 1,
        |msg, _| msg.truncate(4),
        |_, tag| *tag = "AAAA".into(),
    ];
    let env = pake_env("");
    for tamper in cases {
        let mut peer = RawPeer::connect(&env);
        let challenge = peer.init("laptop").unwrap();
        let code = pake_code(&env);
        assert!(refused(peer.confirm(challenge, &code, tamper)));
        assert!(env.b.xhost.lock().unwrap().pending_pake.is_none());
        assert_nothing_written(&env);
    }
}

#[test]
fn pake_expired_code_is_rejected_and_audited() {
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    env.b.xhost.lock().unwrap().clock_ms =
        Some(ertangle_core::now_millis().saturating_add(120_000));
    let (ok, _) = pake_submit(&env, &pair_id, &code);
    assert!(!ok);
    assert_eq!(last_reason(&env.b, "pair_expired"), "expired");
    assert_nothing_written(&env);
}

#[test]
fn pake_allows_one_pending_pairing_and_frees_it_on_disconnect() {
    let env = pake_env("");
    let mut first = RawPeer::connect(&env);
    assert!(matches!(
        first.init("laptop"),
        Some(Frame::PairChallenge { .. })
    ));
    let mut second = RawPeer::connect(&env);
    assert!(refused(second.init("other")));
    assert_eq!(last_reason(&env.b, "pair_rate_limited"), "pending");

    drop(first);
    wait_slot_free(&env);
    // The slot is released before its audit entry is written: wait for the entry.
    wait_xaudits_op(&env.b, "pair_failed");
    assert_eq!(last_reason(&env.b, "pair_failed"), "aborted");
}

#[test]
fn pake_rate_limits_each_source_ip() {
    let env = pake_env("");
    for _ in 0..crate::xhost_pake::PAIR_INITS_PER_IP {
        let mut peer = RawPeer::connect(&env);
        assert!(matches!(
            peer.init("laptop"),
            Some(Frame::PairChallenge { .. })
        ));
        drop(peer);
        wait_slot_free(&env);
    }
    assert!(refused(RawPeer::connect(&env).init("laptop")));
    assert_eq!(last_reason(&env.b, "pair_rate_limited"), "per_ip");
    // The budget returns once the window has passed.
    env.b.xhost.lock().unwrap().clock_ms = Some(ertangle_core::now_millis().saturating_add(61_000));
    assert!(matches!(
        RawPeer::connect(&env).init("laptop"),
        Some(Frame::PairChallenge { .. })
    ));
}

#[test]
fn pake_init_is_refused_when_disabled_revoked_or_malformed() {
    let env = pake_env("allow_unauthenticated_pairing = false\n");
    let error = pake_error(pake_local(&env.a, None, None, Some(&env.addr)));
    assert!(error.contains("停用"), "{error}");
    assert_eq!(last_reason(&env.b, "pair_failed"), "disabled");
    assert!(env.b.xhost.lock().unwrap().pending_pake.is_none());

    let env = pake_env("");
    assert!(refused(RawPeer::connect(&env).init("bad\u{1}name")));
    assert_eq!(last_reason(&env.b, "pair_failed"), "invalid_host");
}

#[test]
fn pake_unauthenticated_connections_can_do_nothing_else() {
    let env = pake_env("");
    // Anything but Hello / PairInit / PairConfirm closes the connection, even mid-pairing.
    let mut peer = RawPeer::connect(&env);
    peer.init("laptop").unwrap();
    assert!(matches!(
        peer.call(&Request::Snapshot),
        Some(Frame::Error { .. })
    ));
    assert!(peer.call(&Request::Snapshot).is_none());
    wait_slot_free(&env);

    // A pairing can only be confirmed by the connection that started it.
    let mut owner = RawPeer::connect(&env);
    let challenge = owner.init("laptop").unwrap();
    let Frame::PairChallenge { pair_id, .. } = &challenge else {
        panic!("expected PairChallenge, got {challenge:?}");
    };
    let mut thief = RawPeer::connect(&env);
    assert!(refused(thief.call(&Request::PairConfirm {
        pair_id: pair_id.clone(),
        spake_msg: String::new(),
        confirm_tag: String::new(),
        public_key: None,
        listen_addr: None,
        reverse_channel: false,
    })));
    let code = pake_code(&env);
    assert!(matches!(
        owner.confirm(challenge, &code, |_, _| {}),
        Some(Frame::PairResult { ok: true, .. })
    ));

    // An already authenticated client gets an error instead of a code.
    let (tx, rx) = client_channel(None);
    env.b.handle(
        &tx,
        Request::PairInit {
            origin_host: "laptop".into(),
        },
    );
    assert!(matches!(rx.rx.try_recv(), Ok(Frame::Error { .. })));
}

#[test]
fn pake_sender_rejects_a_forged_receiver_tag() {
    let env = pake_env("");
    // A fake receiver that knows no code and answers with a made-up confirmation tag.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let (_, msg_b) = spake2::Spake2::<spake2::Ed25519Group>::start_b(
            &spake2::Password::new(b"123456"),
            &spake2::Identity::new(b"laptop"),
            &spake2::Identity::new(b"gpu"),
        );
        use base64::Engine;
        let replies = [
            Frame::PairChallenge {
                pair_id: "p".into(),
                host_name: "gpu".into(),
                spake_msg: base64::engine::general_purpose::STANDARD.encode(msg_b),
                expires_in_secs: 60,
                public_key: Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into()),
            },
            Frame::PairResult {
                ok: true,
                confirm_tag: Some("AAAA".into()),
                message: None,
            },
        ];
        for reply in replies {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            s.write_all(ertangle_protocol::encode_line(&reply).unwrap().as_bytes())
                .unwrap();
        }
    });
    let frame = pake_local(&env.a, None, None, Some(&addr));
    assert!(
        matches!(frame, Frame::XHostPair { ok: true, .. }),
        "{frame:?}"
    );
    let (ok, message) = pake_submit(&env, "p", "123456");
    assert!(!ok, "{message}");
    assert_nothing_written(&env);
}

#[test]
fn pake_persist_failures_are_reported() {
    // B cannot persist: A writes nothing.
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    fs::write(env.b_cfg.parent().unwrap().join("tokens"), "not a dir").unwrap();
    let (ok, _) = pake_submit(&env, &pair_id, &code);
    assert!(!ok);
    assert_eq!(last_reason(&env.b, "pair_failed"), "persist_failed");
    assert!(a_token(&env).is_none());

    // A cannot persist after B did: A says so, B can forget the pairing.
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    fs::write(env.a_cfg.parent().unwrap().join("tokens"), "not a dir").unwrap();
    let (ok, message) = pake_submit(&env, &pair_id, &code);
    assert!(!ok);
    assert!(message.contains("hosts forget"), "{message}");
    assert!(Config::load_file(&env.a_cfg).hosts.is_empty());
    assert!(Config::load_file(&env.b_cfg).hosts.contains_key("laptop"));
    assert!(Config::remove_host(&env.b_cfg, "laptop").unwrap());
}

#[test]
fn pake_sender_reports_bad_address_and_unreachable_host() {
    let env = pake_env("");
    for addr in ["noport", "127.0.0.1:1"] {
        pake_error(pake_local(&env.a, None, None, Some(addr)));
    }
    assert_eq!(xaudits_op(&env.a, "pair_failed").len(), 2);
}

/// Pairs A (`laptop`) with B (`gpu`) and returns the notice B showed.
fn pake_pair(env: &PakeEnv) -> String {
    let pair_id = pake_begin(env);
    let code = pake_code(env);
    let (_, question) = wait_question_for(&env.b, "xhost-pair");
    let (ok, message) = pake_submit(env, &pair_id, &code);
    assert!(ok, "{message}");
    question.question
}

/// How B authenticates A after PAKE pairing: its pinned key is proven over IKpsk2, and the
/// token alone gets nothing.
fn peer_auth(env: &PakeEnv, token: &str) -> crate::AuthResult {
    let cfg = Config::load_file(&env.b_cfg);
    let pinned_host = cfg
        .hosts
        .iter()
        .find(|(_, p)| p.public_key.is_some() && p.resolve_token().as_deref() == Some(token))
        .map(|(host, _)| host.clone());
    match pinned_host {
        Some(host) => env
            .b
            .authenticate_noise(&crate::xhost_noise::Identity::Peer(host)),
        None => env.b.authenticate_hello(Some(token)),
    }
}

#[test]
fn pake_repairing_a_disabled_host_enables_it_again() {
    let old = secret_file("old.token", "old");
    let env = pake_env(&format!(
        "[hosts.laptop]\nenabled = false\ntoken_file = \"{}\"\n",
        old.display()
    ));
    pake_pair(&env);
    assert!(Config::load_file(&env.b_cfg).hosts["laptop"].enabled);
    let token = a_token(&env).expect("A token");
    assert!(matches!(
        peer_auth(&env, &token),
        crate::AuthResult::Peer { host } if host == "laptop"
    ));
}

// ---------------------------------------------------------------------------
// Paired-host management (T165)
// ---------------------------------------------------------------------------

use ertangle_protocol::{PeerInfo, XHostPeersOp};

/// A paired relay pair whose receiver reads `[cross_host]` from a real temp file.
struct PeersEnv {
    p: XHostPair,
    cfg: PathBuf,
}

fn peers_env() -> PeersEnv {
    let p = xhost_pair(None, None);
    let laptop = p.receiver.xhost_config().hosts["laptop"].clone();
    let cfg = ertangle_test_support::temp_dir("ertangle-peers").join("config.toml");
    fs::write(
        &cfg,
        format!(
            "[cross_host]\nhost_name = \"gpu\"\n[hosts.laptop]\ntoken_file = \"{}\"\npublic_key = \"{}\"\n",
            laptop.token_file.unwrap(),
            laptop.public_key.unwrap()
        ),
    )
    .unwrap();
    {
        let mut rt = p.receiver.xhost.lock().unwrap();
        rt.cfg_override = None;
        rt.config_path = Some(cfg.clone());
    }
    PeersEnv { p, cfg }
}

impl PeersEnv {
    /// A Noise-authenticated connection as `laptop` that has completed one request.
    fn connect(&self) -> RawRelay {
        let mut conn = RawRelay::connect(&self.p);
        conn.send(&Request::RelayPing {
            req_id: "ping".into(),
        });
        assert!(
            std::iter::from_fn(|| conn.next()).any(|f| matches!(f, Frame::RelayAck { .. })),
            "connection must be accepted"
        );
        conn
    }
}

fn peers_op(sh: &Arc<Shared>, op: XHostPeersOp) -> Result<Vec<PeerInfo>, String> {
    let (tx, rx) = crate::client_channel(None);
    sh.handle(&tx, Request::XHostPeers { peers_op: op });
    match rx.rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        Frame::XHostPeers { peers } => Ok(peers),
        Frame::Error { message } => Err(message),
        other => panic!("expected XHostPeers, got {other:?}"),
    }
}

fn peer_info(sh: &Arc<Shared>, host: &str) -> Option<PeerInfo> {
    peers_op(sh, XHostPeersOp::List)
        .unwrap()
        .into_iter()
        .find(|p| p.host == host)
}

/// Whether the daemon ends the connection (rather than leaving it open until the read times out).
fn is_closed(conn: &mut RawRelay) -> bool {
    let started = std::time::Instant::now();
    while conn.next().is_some() {}
    started.elapsed() < Duration::from_secs(4)
}

fn wait_disconnected(sh: &Arc<Shared>, host: &str) {
    for _ in 0..200 {
        if !peer_info(sh, host).is_some_and(|p| p.connected) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{host} still connected");
}

#[test]
fn xhost_peers_revoke_drops_live_connections_until_unrevoked() {
    let env = peers_env();
    let sh = &env.p.receiver;
    let before = peer_info(sh, "laptop").unwrap();
    assert!(!before.connected && !before.disabled);
    assert_eq!(before.last_seen_ms, None);

    assert!(matches!(
        xsend(&env.p.sender, "api@gpu", "peer", None),
        Frame::Ok { .. }
    ));
    let live = peer_info(sh, "laptop").unwrap();
    assert!(live.connected && live.last_seen_ms.is_some(), "{live:?}");

    let revoked = peers_op(
        sh,
        XHostPeersOp::Disable {
            host: "laptop".into(),
        },
    )
    .unwrap();
    assert!(revoked.iter().any(|p| p.host == "laptop" && p.disabled));
    wait_disconnected(sh, "laptop");
    assert!(matches!(
        xsend(&env.p.sender, "api@gpu", "peer", None),
        Frame::Error { .. }
    ));

    let back = peers_op(
        sh,
        XHostPeersOp::Enable {
            host: "laptop".into(),
        },
    )
    .unwrap();
    assert!(back.iter().any(|p| p.host == "laptop" && !p.disabled));
    // The pooled sender connection reconnects on its own schedule.
    let ok = (0..100).any(|_| {
        let sent = matches!(
            xsend(&env.p.sender, "api@gpu", "peer", None),
            Frame::Ok { .. }
        );
        if !sent {
            std::thread::sleep(Duration::from_millis(100));
        }
        sent
    });
    assert!(ok, "unrevoked host must be accepted again");
    for op in ["host_disable", "host_enable"] {
        let audits = xaudits_op(sh, op);
        assert!(
            audits
                .iter()
                .any(|a| a.host == "laptop" && a.outcome == "ok"),
            "{op}: {audits:?}"
        );
    }
}

#[test]
fn xhost_peers_forget_removes_record_key_file_and_connections() {
    let env = peers_env();
    let sh = &env.p.receiver;
    let key = Config::load_file(&env.cfg).hosts["laptop"]
        .public_key
        .clone();
    let file = crate::config::write_remote_token_file(&env.cfg, "laptop", PEER_TOKEN).unwrap();
    Config::set_host_paired(
        &env.cfg,
        "laptop",
        "",
        &file.display().to_string(),
        key.as_deref().unwrap(),
    )
    .unwrap();
    let paired = peer_info(sh, "laptop").unwrap();
    assert!(paired.paired_at.is_some());
    assert_eq!(paired.source, None);
    let mut conn = env.connect();

    let after = peers_op(
        sh,
        XHostPeersOp::Forget {
            host: "laptop".into(),
        },
    )
    .unwrap();
    assert!(after.is_empty(), "{after:?}");
    assert!(is_closed(&mut conn), "forget must drop the connection");
    assert!(!file.exists(), "the paired key file must be deleted");
    assert!(xaudits_op(sh, "host_forget")
        .iter()
        .any(|a| a.host == "laptop" && a.outcome == "ok"));
}

#[test]
fn xhost_peers_operations_on_unknown_hosts_fail_and_are_audited() {
    let env = peers_env();
    let sh = &env.p.receiver;
    for (op, name) in [
        (
            XHostPeersOp::Disable {
                host: "nobody".into(),
            },
            "host_disable",
        ),
        (
            XHostPeersOp::Enable {
                host: "nobody".into(),
            },
            "host_enable",
        ),
        (
            XHostPeersOp::Forget {
                host: "nobody".into(),
            },
            "host_forget",
        ),
    ] {
        assert!(peers_op(sh, op).is_err());
        assert!(xaudits_op(sh, name)
            .iter()
            .any(|a| a.host == "nobody" && a.outcome == "rejected"));
    }
}

#[test]
fn xhost_peers_last_seen_survives_a_restart() {
    let env = peers_env();
    let state = ertangle_test_support::temp_dir("ertangle-peers-state");
    env.p.receiver.init_xhost_peers(&state);
    let _conn = env.connect();
    let seen = peer_info(&env.p.receiver, "laptop").unwrap().last_seen_ms;
    assert!(seen.is_some());

    let restarted = test_shared();
    restarted.xhost.lock().unwrap().config_path = Some(env.cfg.clone());
    restarted.init_xhost_peers(&state);
    let info = peer_info(&restarted, "laptop").unwrap();
    assert!(!info.connected);
    assert!(info.last_seen_ms.is_some());
}

/// The exact JSON the Web UI sends, and the frame fields its list renders.
#[test]
fn xhost_peers_web_payload_lists_and_disables() {
    let env = peers_env();
    let send = |json: &str| {
        let (tx, rx) = crate::client_channel(None);
        env.p
            .receiver
            .handle(&tx, serde_json::from_str::<Request>(json).unwrap());
        let frame = rx.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        serde_json::to_value(&frame).unwrap()
    };
    let list = send(r#"{"op":"x_host_peers","peers_op":{"op":"list"}}"#);
    assert_eq!(list["ev"], "x_host_peers");
    assert_eq!(list["peers"][0]["host"], "laptop");
    assert_eq!(list["peers"][0]["disabled"], false);
    let disabled = send(r#"{"op":"x_host_peers","peers_op":{"op":"disable","host":"laptop"}}"#);
    assert_eq!(disabled["peers"][0]["disabled"], true);
}

// Noise transport (T163)
mod noise_e2e;
mod proxy;
// ---- T167: unreachable assignees, end reasons, finished workers ----

fn reply_text(frame: Frame) -> String {
    match frame {
        Frame::Ok { note } => note.unwrap_or_default(),
        other => panic!("expected ok, got {other:?}"),
    }
}

fn t167_session(shared: &Arc<Shared>, id: &str, dir: &Path, parent: Option<&str>) -> MockCtl {
    let ctl = MockCtl::default();
    add_session(
        shared,
        id,
        &format!("w/{id}"),
        SessionStatus::Idle,
        ctl.as_ctl(),
        dir,
    );
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut(id) {
        s.parent = parent.map(String::from);
    }
    ctl
}

fn t167_task(shared: &Arc<Shared>, id: &str, assignee: &str, status: TaskStatus) {
    shared.emit(Event::TaskChanged {
        task: ertangle_core::Task {
            id: id.into(),
            title: id.into(),
            detail: String::new(),
            status,
            assignee: Some(assignee.into()),
            created_by: Some("boss".into()),
            depends_on: vec![],
            project_root: None,
            contract: None,
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 0,
        },
    });
}

fn boss_inbox(shared: &Arc<Shared>) -> Vec<String> {
    lock(&shared.inner)
        .state
        .inbox_for("boss", None)
        .iter()
        .map(|m| m.body.clone())
        .collect()
}

#[test]
fn assigning_to_over_budget_session_records_it_and_warns() {
    let shared = test_shared();
    let dir = temp_cwd();
    let ctl = t167_session(&shared, "w1", &dir, None);
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("w1")
        .unwrap()
        .over_budget = true;

    let (frame, id) = create_task(&shared, "t", Some("w1"), &[]);
    let note = reply_text(frame);
    assert!(note.contains("unreachable (over_budget)"), "{note}");
    assert!(note.contains("spawn a new worker"), "{note}");
    assert!(ctl.inputs().is_empty());
    let id = id.unwrap();
    assert_eq!(
        lock(&shared.inner).state.tasks[&id].assignee.as_deref(),
        Some("w1")
    );
}

#[test]
fn assigning_to_quota_exhausted_ended_session_warns_without_resuming() {
    let shared = test_shared();
    let dir = temp_cwd();
    t167_session(&shared, "w1", &dir, None);
    exhaust_session_quota(&shared, "opencode");
    shared.emit(Event::SessionExited {
        session: "w1".into(),
        code: None,
    });

    let (frame, _) = create_task(&shared, "t", Some("w1"), &[]);
    let note = reply_text(frame);
    assert!(note.contains("unreachable (quota exhausted)"), "{note}");
}

#[test]
fn unblocking_a_task_with_unreachable_assignee_tells_the_creator() {
    let shared = test_shared();
    let dir = temp_cwd();
    t167_session(&shared, "boss", &dir, None);
    t167_session(&shared, "w1", &dir, None);
    lock(&shared.inner)
        .state
        .sessions
        .get_mut("w1")
        .unwrap()
        .over_budget = true;
    t167_task(&shared, "dep", "boss", TaskStatus::Doing);
    t167_task(&shared, "next", "w1", TaskStatus::Blocked);
    let mut next = lock(&shared.inner).state.tasks["next"].clone();
    next.depends_on = vec!["dep".into()];
    shared.emit(Event::TaskChanged { task: next });

    set_task_status(&shared, "dep", TaskStatus::Done);

    let inbox = boss_inbox(&shared);
    assert!(
        inbox
            .iter()
            .any(|b| b == "TASK_BLOCKED next assignee w/w1 unreachable (over_budget)"),
        "{inbox:?}"
    );
}

#[test]
fn limited_notice_names_agent_model_window_and_releases_early_failures() {
    let shared = test_shared();
    let dir = temp_cwd();
    t167_session(&shared, "boss", &dir, None);
    t167_session(&shared, "w1", &dir, Some("boss"));
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);
    exhaust_session_quota(&shared, "opencode");
    shared.emit(Event::SessionLimited {
        session: "w1".into(),
        detail: "usage limit".into(),
        wait: false,
    });

    shared.block_tasks_for_limited_session("w1", "usage limit");

    let inbox = boss_inbox(&shared);
    assert!(
        inbox.iter().any(|b| b
            == "TASK_BLOCKED t1 assignee w/w1 ended (limited: opencode model=default, 5h 100%); task returned to todo, unassigned"),
        "{inbox:?}"
    );
    let task = lock(&shared.inner).state.tasks["t1"].clone();
    assert_eq!(task.status, TaskStatus::Todo);
    assert_eq!(task.assignee, None);
}

#[test]
fn limit_after_a_completed_turn_blocks_and_quotes_the_adapter_text() {
    let shared = test_shared();
    let dir = temp_cwd();
    t167_session(&shared, "boss", &dir, None);
    t167_session(&shared, "w1", &dir, Some("boss"));
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);
    lock(&shared.inner).turn_completed.insert("w1".into());

    shared.block_tasks_for_limited_session("w1", "429 slow down\nmore");

    let inbox = boss_inbox(&shared);
    assert!(
        inbox.iter().any(|b| b
            == "TASK_BLOCKED t1 assignee w/w1 ended (limited: opencode model=default, 429 slow down)"),
        "{inbox:?}"
    );
    let task = lock(&shared.inner).state.tasks["t1"].clone();
    assert_eq!(task.status, TaskStatus::Blocked);
    assert_eq!(task.assignee.as_deref(), Some("w1"));
}

#[test]
fn limit_with_a_commit_on_the_branch_is_not_an_early_failure() {
    let shared = test_shared();
    let repo = temp_repo("t167");
    let wt = wt_session(&repo, "w1");
    fs::write(Path::new(&wt.cwd).join("new.txt"), "x").unwrap();
    for args in [&["add", "."][..], &["commit", "-qm", "work"][..]] {
        assert!(crate::git::git_output(Path::new(&wt.cwd), args)
            .unwrap()
            .status
            .success());
    }
    t167_session(&shared, "boss", &repo, None);
    lock(&shared.inner).state.sessions.insert("w1".into(), wt);
    t167_task(&shared, "t1", "w1", TaskStatus::Doing);

    shared.block_tasks_for_limited_session("w1", "");

    assert_eq!(
        lock(&shared.inner).state.tasks["t1"].status,
        TaskStatus::Blocked
    );
}

#[test]
fn finished_idle_workers_free_their_child_slot() {
    let shared = test_shared();
    let dir = temp_cwd();
    t167_session(&shared, "boss", &dir, None);
    t167_session(&shared, "w1", &dir, Some("boss"));
    t167_session(&shared, "w2", &dir, Some("boss"));
    let count = || lock(&shared.inner).state.live_children_count("boss");
    assert_eq!(count(), 2);

    t167_task(&shared, "t1", "w1", TaskStatus::Done);
    shared
        .deliver_message(
            Some("w2".into()),
            Target::Direct("boss".into()),
            MsgKind::Chat,
            "TASK_DONE tx ok".into(),
            None,
        )
        .unwrap();
    assert_eq!(count(), 0);

    // Reassigned work counts again, as does a busy session.
    t167_task(&shared, "t2", "w1", TaskStatus::Todo);
    shared.emit(Event::SessionStatus {
        session: "w2".into(),
        status: SessionStatus::Busy,
    });
    assert_eq!(count(), 2);
}

#[test]
fn spawn_reply_names_the_chosen_agent_and_model() {
    setup_fake_claude();
    let shared = test_shared();
    let cwd = temp_cwd();
    fs::create_dir_all(cwd.join(".ertangle")).unwrap();
    fs::write(
        cwd.join(".ertangle").join("config.toml"),
        "[defaults]\nagent = \"claude\"\n",
    )
    .unwrap();
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(cwd.to_string_lossy().to_string()),
            label: None,
            role: None,
            prompt: None,
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: None,
            model: None,
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        }),
    );
    let note = rx
        .try_iter()
        .find_map(|f| match f {
            Frame::Ok { note } => note,
            _ => None,
        })
        .unwrap();
    assert!(note.contains(" kind=claude model="), "{note}");
    kill_all_sessions(&shared);
}

#[test]
fn worker_disallowed_model_is_rejected_when_confirm_never() {
    let shared = test_shared();
    let _env = {
        let mut env = EnvGuard::lock();
        let xdg = ertangle_test_support::temp_dir("ertangle-model-guard-xdg");
        let cfg_dir = xdg.join("ertangle");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.toml"),
            "[agent_spawn]\nconfirm = \"never\"\n[roles.worker]\nagent = \"claude\"\nallowed_models = [\"haiku\", \"sonnet\"]\n",
        )
        .unwrap();
        env.set("XDG_CONFIG_HOME", &xdg);
        env
    };
    let cwd = temp_cwd();
    add_session(
        &shared,
        "ses_boss",
        "boss",
        SessionStatus::Idle,
        Arc::new(MockCtl::default()),
        &cwd,
    );
    let err = request_note(
        &shared,
        Request::Spawn(ertangle_protocol::SpawnRequest {
            kind: Some(AgentKind::ClaudeCode),
            cwd: Some(cwd.to_string_lossy().to_string()),
            label: Some("worker/opus".into()),
            role: Some(ertangle_core::Role::Worker),
            prompt: Some("do it".into()),
            worktree: false,
            transport: ertangle_protocol::Transport::Structured,
            permission: None,
            parent: Some("ses_boss".into()),
            model: Some("claude-opus-5-5".into()),
            effort: None,
            attachments: vec![],
            inherit_from: None,
            scratch: false,
            args: vec![],
            budget_usd: None,
            channels: Default::default(),
            project: None,
        }),
    )
    .unwrap_err();
    assert!(
        err.contains("agent_spawn.confirm = never"),
        "expected confirm=never rejection, got: {err}"
    );
    assert!(
        err.contains("opus") || err.contains("allowed_models"),
        "expected model guard reason, got: {err}"
    );
}

// --- T169: deferred spawn ---

fn claude_quota(used: f32) -> Event {
    Event::QuotaUpdated {
        quota: ertangle_core::Quota {
            agent: "claude".into(),
            windows: vec![ertangle_core::QuotaWindow {
                name: "5h".into(),
                used_percent: used,
                resets_at_ms: Some(now_millis() + 3_600_000),
            }],
            reached: false,
            warning: false,
            updated_ms: now_millis(),
        },
    }
}

/// A project that spawns claude workers without confirmation, plus a coordinator session in it.
fn deferred_fixture(shared: &Arc<Shared>, extra_config: &str) -> PathBuf {
    setup_fake_claude();
    let cwd = temp_cwd();
    fs::create_dir_all(cwd.join(".ertangle")).expect("create .ertangle dir");
    fs::write(
        cwd.join(".ertangle").join("config.toml"),
        format!(
            "[defaults]\nagent = \"claude\"\n[agent_spawn]\nconfirm = \"never\"\n{extra_config}"
        ),
    )
    .expect("write config.toml");
    add_session(
        shared,
        "ses_boss",
        "boss",
        SessionStatus::Idle,
        Arc::new(MockCtl::default()),
        &cwd,
    );
    cwd
}

fn request_note(shared: &Arc<Shared>, request: Request) -> Result<String, String> {
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, request);
    let frame = rx.try_iter().next();
    match frame {
        Some(Frame::Ok { note }) => Ok(note.unwrap_or_default()),
        Some(Frame::Error { message }) => Err(message),
        other => Err(format!("unexpected reply: {other:?}")),
    }
}

fn pending_spawn(max_used_percent: f32) -> Box<ertangle_core::PendingSpawn> {
    Box::new(ertangle_core::PendingSpawn {
        kind: None,
        model: None,
        label: Some("worker/deferred".into()),
        prompt: "do it".into(),
        effort: None,
        role: None,
        worktree: false,
        permission: None,
        budget_usd: None,
        channels: Vec::new(),
        requested_by: Some("ses_boss".into()),
        permission_cap: None,
        when: ertangle_core::SpawnCondition {
            agent: AgentKind::ClaudeCode,
            max_used_percent,
        },
    })
}

fn deferred_task(shared: &Arc<Shared>) -> String {
    let note = request_note(
        shared,
        Request::TaskCreate {
            title: "later".into(),
            detail: String::new(),
            assignee: None,
            created_by: Some("ses_boss".into()),
            depends_on: Vec::new(),
            project_root: None,
            contract: None,
        },
    )
    .expect("create task");
    crate::mcp::extract_prefixed_id(&note, "task_")
        .expect("task id")
        .to_string()
}

fn set_spawn(
    shared: &Arc<Shared>,
    id: &str,
    spawn: Option<Box<ertangle_core::PendingSpawn>>,
) -> Result<String, String> {
    request_note(
        shared,
        Request::TaskSetSpawn {
            id: id.to_string(),
            spawn,
        },
    )
}

fn task_of(shared: &Arc<Shared>, id: &str) -> ertangle_core::Task {
    lock(&shared.inner).state.tasks[id].clone()
}

fn deferred_children(shared: &Arc<Shared>) -> usize {
    lock(&shared.inner)
        .state
        .sessions
        .values()
        .filter(|s| s.label == "worker/deferred")
        .count()
}

fn notices(shared: &Arc<Shared>, prefix: &str) -> Vec<ertangle_core::BusMessage> {
    lock(&shared.inner)
        .state
        .messages
        .iter()
        .filter(|m| m.body.starts_with(prefix))
        .cloned()
        .collect()
}

#[test]
fn deferred_spawn_waits_then_fires_once_and_notifies_creator() {
    // The deferred spawn really starts a worker; CI has no agent installed.
    put_fake_agent_first_on_path("opencode");
    put_fake_agent_first_on_path("claude");
    let shared = test_shared();
    deferred_fixture(&shared, "");
    shared.emit(claude_quota(80.0));
    let id = deferred_task(&shared);
    set_spawn(&shared, &id, Some(pending_spawn(50.0))).expect("store spawn");

    shared.run_deferred_spawns();
    assert_eq!(
        deferred_children(&shared),
        0,
        "must wait above the threshold"
    );
    assert!(task_of(&shared, &id).spawn.is_some());

    shared.emit(claude_quota(10.0));
    shared.run_deferred_spawns();
    shared.run_deferred_spawns();
    assert_eq!(deferred_children(&shared), 1);
    let task = task_of(&shared, &id);
    assert!(task.spawn.is_none());
    assert_eq!(task.status, TaskStatus::Doing);
    let session = task.assignee.expect("assignee");
    let sent = notices(&shared, "TASK_SPAWNED");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].body, format!("TASK_SPAWNED {id} {session}"));
    kill_all_sessions(&shared);
}

#[test]
fn deferred_spawn_can_be_cancelled() {
    let shared = test_shared();
    deferred_fixture(&shared, "");
    shared.emit(claude_quota(80.0));
    let id = deferred_task(&shared);
    set_spawn(&shared, &id, Some(pending_spawn(50.0))).expect("store spawn");
    set_spawn(&shared, &id, None).expect("cancel");
    shared.emit(claude_quota(10.0));
    shared.run_deferred_spawns();
    assert!(task_of(&shared, &id).spawn.is_none());
    assert_eq!(deferred_children(&shared), 0);
}

#[test]
fn deferred_spawn_stays_pending_while_max_children_blocks() {
    let shared = test_shared();
    deferred_fixture(&shared, "[limits]\nmax_children = 0\n");
    let id = deferred_task(&shared);
    set_spawn(&shared, &id, Some(pending_spawn(50.0))).expect("store spawn");
    shared.run_deferred_spawns();
    assert_eq!(deferred_children(&shared), 0);
    let task = task_of(&shared, &id);
    assert!(task.spawn.is_some());
    assert_eq!(task.status, TaskStatus::Todo);
}

#[test]
fn deferred_spawn_permanent_failure_blocks_task() {
    let shared = test_shared();
    deferred_fixture(&shared, "[limits]\nmax_depth = 0\n");
    let id = deferred_task(&shared);
    set_spawn(&shared, &id, Some(pending_spawn(50.0))).expect("store spawn");
    shared.run_deferred_spawns();
    let task = task_of(&shared, &id);
    assert!(task.spawn.is_none());
    assert_eq!(task.status, TaskStatus::Blocked);
    assert_eq!(notices(&shared, "TASK_BLOCKED").len(), 1);
}

#[test]
fn deferred_spawn_rejects_invalid_requests() {
    let shared = test_shared();
    deferred_fixture(&shared, "");
    assert!(set_spawn(&shared, "task_missing", Some(pending_spawn(50.0))).is_err());
    let id = deferred_task(&shared);
    assert!(set_spawn(&shared, &id, Some(pending_spawn(101.0))).is_err());
    let mut empty = pending_spawn(50.0);
    empty.prompt = " ".into();
    assert!(set_spawn(&shared, &id, Some(empty)).is_err());
    request_note(
        &shared,
        Request::TaskUpdate {
            id: id.clone(),
            status: None,
            assignee: Some("ses_boss".into()),
            detail: None,
            amend: None,
            ack_amendments: Vec::new(),
            actor: None,
        },
    )
    .expect("assign");
    assert!(
        set_spawn(&shared, &id, Some(pending_spawn(50.0))).is_err(),
        "a live assignee keeps the task"
    );
}

#[test]
fn quota_rejection_with_defer_stores_pending_spawn() {
    let shared = test_shared();
    let cwd = deferred_fixture(&shared, "");
    shared.emit(claude_quota(95.0));
    let id = deferred_task(&shared);
    let spawn = ertangle_protocol::SpawnRequest {
        kind: Some(AgentKind::ClaudeCode),
        cwd: Some(cwd.to_string_lossy().to_string()),
        label: None,
        role: None,
        prompt: Some("do it".into()),
        worktree: false,
        transport: ertangle_protocol::Transport::Auto,
        permission: None,
        parent: Some("ses_boss".into()),
        model: None,
        effort: None,
        attachments: vec![],
        inherit_from: None,
        scratch: false,
        args: vec![],
        budget_usd: None,
        channels: Vec::new(),
        project: None,
    };
    let err = request_note(&shared, Request::Spawn(spawn.clone())).unwrap_err();
    assert!(err.contains("defer_until_quota"), "{err}");
    request_note(
        &shared,
        Request::SpawnDeferrable {
            spawn,
            task_id: id.clone(),
            max_used_percent: None,
        },
    )
    .expect("deferred");
    let pending = task_of(&shared, &id).spawn.expect("pending spawn");
    assert_eq!(pending.when.agent, AgentKind::ClaudeCode);
    assert_eq!(pending.when.max_used_percent, 90.0);
    assert!(pending.permission_cap.is_some());
    assert!(pending
        .resets_at_ms(&lock(&shared.inner).state.quotas, now_millis())
        .is_some());
}

#[test]
fn deferred_spawn_survives_daemon_restart() {
    isolate_global_config();
    let log = temp_cwd().join("events.jsonl");
    let restore = || {
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None)
            .expect("restore Shared")
    };
    let (id, spec) = {
        let shared = restore();
        deferred_fixture(&shared, "");
        shared.emit(claude_quota(80.0));
        let id = deferred_task(&shared);
        set_spawn(&shared, &id, Some(pending_spawn(50.0))).expect("store spawn");
        let spec = task_of(&shared, &id).spawn;
        shared.flush_log();
        (id, spec)
    };
    assert_eq!(task_of(&restore(), &id).spawn, spec);
}

// ---- T168: task amendments ----

fn amend_update(
    shared: &Arc<Shared>,
    id: &str,
    status: Option<TaskStatus>,
    amend: Option<&str>,
    acks: &[&str],
    actor: Option<&str>,
) -> Frame {
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskUpdate {
            id: id.into(),
            status,
            assignee: None,
            detail: None,
            amend: amend.map(str::to_string),
            ack_amendments: acks.iter().map(|s| s.to_string()).collect(),
            actor: actor.map(str::to_string),
        },
    );
    rx.rx.recv().expect("reply frame")
}

/// A task assigned to a live worker and created by `ses_am_c`; returns (task id, worker ctl).
fn amendment_fixture(shared: &Arc<Shared>) -> (String, MockCtl) {
    let dir = temp_cwd();
    let worker = MockCtl::default();
    add_session(
        shared,
        "ses_am_w",
        "worker/am",
        SessionStatus::Idle,
        worker.as_ctl(),
        &dir,
    );
    let (tx, rx) = client_channel(None);
    shared.handle(
        &tx,
        Request::TaskCreate {
            title: "amend me".into(),
            detail: String::new(),
            assignee: Some("ses_am_w".into()),
            created_by: Some("ses_am_c".into()),
            depends_on: vec![],
            project_root: None,
            contract: None,
        },
    );
    let Frame::Ok { note: Some(note) } = rx.rx.recv().expect("create reply") else {
        panic!("expected Ok");
    };
    let id = note
        .split_whitespace()
        .find(|w| w.starts_with("task_"))
        .expect("task id")
        .to_string();
    (id, worker)
}

fn open_amendment_count(shared: &Arc<Shared>, id: &str) -> usize {
    lock(&shared.inner).state.tasks[id].open_amendments().len()
}

#[test]
fn amend_appends_numbered_amendment_and_wakes_assignee() {
    let shared = test_shared();
    let (id, worker) = amendment_fixture(&shared);
    let before = worker.inputs().len();
    let f = amend_update(&shared, &id, None, Some("use X"), &[], Some("ses_am_c"));
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    amend_update(&shared, &id, None, Some("and Y"), &[], Some("ses_am_c"));
    let task = lock(&shared.inner).state.tasks[&id].clone();
    let ids: Vec<&str> = task.amendments.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["A1", "A2"]);
    assert_eq!(task.amendments[0].author.as_deref(), Some("ses_am_c"));
    let inputs = worker.inputs();
    assert!(inputs.len() >= before + 2, "assignee must be woken");
    assert!(
        inputs
            .iter()
            .any(|i| i.contains(&format!("TASK_AMENDED {id} A1: use X"))),
        "{inputs:?}"
    );
}

#[test]
fn done_and_review_rejected_while_amendments_open() {
    let shared = test_shared();
    let (id, _worker) = amendment_fixture(&shared);
    amend_update(&shared, &id, None, Some("use X"), &[], Some("ses_am_c"));
    for st in [TaskStatus::Done, TaskStatus::Review] {
        let f = amend_update(&shared, &id, Some(st), None, &[], Some("ses_am_w"));
        let Frame::Error { message, .. } = f else {
            panic!("expected error for {st:?}, got {f:?}");
        };
        assert!(
            message.contains("A1") && message.contains("use X"),
            "{message}"
        );
        assert_ne!(task_status(&shared, &id), st);
    }
}

#[test]
fn ack_then_done_succeeds() {
    let shared = test_shared();
    let (id, _worker) = amendment_fixture(&shared);
    amend_update(&shared, &id, None, Some("use X"), &[], Some("ses_am_c"));
    amend_update(&shared, &id, None, Some("use Y"), &[], Some("ses_am_c"));
    // Partial ack still blocks.
    amend_update(&shared, &id, None, None, &["A1"], Some("ses_am_w"));
    assert_eq!(open_amendment_count(&shared, &id), 1);
    let f = amend_update(
        &shared,
        &id,
        Some(TaskStatus::Done),
        None,
        &[],
        Some("ses_am_w"),
    );
    assert!(matches!(f, Frame::Error { .. }));
    // Ack and finish in a single call.
    let f = amend_update(
        &shared,
        &id,
        Some(TaskStatus::Done),
        None,
        &["all"],
        Some("ses_am_w"),
    );
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    assert_eq!(task_status(&shared, &id), TaskStatus::Done);
    assert_eq!(open_amendment_count(&shared, &id), 0);
}

#[test]
fn ack_unknown_amendment_is_an_error() {
    let shared = test_shared();
    let (id, _worker) = amendment_fixture(&shared);
    let f = amend_update(&shared, &id, None, None, &["A9"], Some("ses_am_w"));
    assert!(matches!(f, Frame::Error { .. }), "{f:?}");
}

#[test]
fn creator_can_force_close_with_open_amendments() {
    let shared = test_shared();
    let (id, _worker) = amendment_fixture(&shared);
    amend_update(&shared, &id, None, Some("use X"), &[], Some("ses_am_c"));
    let f = amend_update(
        &shared,
        &id,
        Some(TaskStatus::Done),
        None,
        &[],
        Some("ses_am_c"),
    );
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
    assert_eq!(task_status(&shared, &id), TaskStatus::Done);
    assert_eq!(open_amendment_count(&shared, &id), 0);
}

#[test]
fn task_without_amendments_completes_normally() {
    let shared = test_shared();
    let (id, _worker) = amendment_fixture(&shared);
    let f = amend_update(
        &shared,
        &id,
        Some(TaskStatus::Done),
        None,
        &[],
        Some("ses_am_w"),
    );
    assert!(matches!(f, Frame::Ok { .. }), "{f:?}");
}

// ---------------------------------------------------------------------------
// Cross-host `@host` project selection and remote kill
// ---------------------------------------------------------------------------

/// A sender-side git project whose directory is called `name`.
fn named_sender_dir(name: &str) -> PathBuf {
    let dir = ertangle_test_support::temp_dir("ertangle-xhost-sender").join(name);
    fs::create_dir_all(&dir).unwrap();
    init_repo(&dir);
    dir
}

fn host_only_spawn_from(dir: &Path) -> ertangle_protocol::SpawnRequest {
    let mut req = dummy_spawn_req(Some("@gpu".into()), Some(PermissionPolicy::Auto));
    req.cwd = Some(dir.to_string_lossy().to_string());
    req
}

/// Sends `request` from the sender daemon and returns its reply.
fn sender_call(env: &XferEnv, request: Request) -> Frame {
    let (tx, rx) = crate::client_channel(None);
    env.p.sender.handle(&tx, request);
    rx.rx.recv_timeout(Duration::from_secs(30)).expect("reply")
}

#[test]
fn xhost_host_only_spawn_targets_the_senders_project_name() {
    put_fake_agent_first_on_path("opencode");
    let (env, paths) = setup_named_xhost_env(&["api", "web"]);
    // A subdirectory still names its project.
    let sub = named_sender_dir("web").join("src");
    fs::create_dir_all(&sub).unwrap();

    let frame = sender_call(&env, Request::Spawn(host_only_spawn_from(&sub)));
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert_eq!(recv.last().unwrap().project, paths[1].to_string_lossy());
}

#[test]
fn xhost_kill_ends_a_remote_spawned_session_from_the_origin() {
    put_fake_agent_first_on_path("opencode");
    let (env, _paths) = setup_named_xhost_env(&["ertangle"]);
    let frame = sender_call(
        &env,
        Request::Spawn(dummy_spawn_req(
            Some("ertangle@gpu".into()),
            Some(PermissionPolicy::Auto),
        )),
    );
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let sid = env
        .p
        .sender
        .xhost
        .lock()
        .unwrap()
        .remote_workers
        .keys()
        .next()
        .cloned()
        .expect("tracked worker");

    let frame = sender_call(
        &env,
        Request::Kill {
            session: format!("{sid}@gpu"),
        },
    );
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert!(!env
        .p
        .receiver
        .inner
        .lock()
        .unwrap()
        .sessions
        .contains_key(&sid));
    // Still tracked, so its branch can be diffed and merged; `rm` forgets it.
    assert!(env
        .p
        .sender
        .xhost
        .lock()
        .unwrap()
        .remote_workers
        .contains_key(&sid));
    let frame = sender_call(
        &env,
        Request::SessionRemove {
            session: sid.clone(),
            force: false,
        },
    );
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert!(env.p.sender.xhost.lock().unwrap().remote_workers.is_empty());
    assert_eq!(xaudits_op(&env.p.sender, "kill_send")[0].outcome, "ok");
    assert_eq!(xaudits_op(&env.p.receiver, "kill_recv")[0].outcome, "ok");
}

#[test]
fn xhost_kill_relay_rejects_other_hosts_and_unrelayed_sessions() {
    let env = setup_xhost_spawn_env();
    let _desktop = add_paired_sender(&env.p, "desktop");
    let ctl = MockCtl::default();
    for sid in ["ses_relayed", "ses_local"] {
        add_session(
            &env.p.receiver,
            sid,
            sid,
            SessionStatus::Idle,
            ctl.as_ctl(),
            &env.p.recv_root,
        );
    }
    env.p
        .receiver
        .xhost
        .lock()
        .unwrap()
        .relay_origins
        .insert("ses_relayed".into(), "laptop".into());
    let kill = |peer: &str, claimed: &str, session: &str| {
        let (tx, rx) = crate::client_channel(None);
        tx.set_peer_host(peer);
        env.p.receiver.handle(
            &tx,
            Request::XHostKillRelay {
                origin_host: claimed.into(),
                req_id: "req_kill".into(),
                session: session.into(),
            },
        );
        match rx.rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Frame::RelayAck { ok, .. } => ok,
            other => panic!("expected RelayAck, got {other:?}"),
        }
    };

    assert!(!kill("desktop", "desktop", "ses_relayed"));
    assert!(!kill("desktop", "laptop", "ses_relayed"));
    assert!(!kill("laptop", "laptop", "ses_local"));
    for sid in ["ses_relayed", "ses_local"] {
        assert!(env
            .p
            .receiver
            .inner
            .lock()
            .unwrap()
            .sessions
            .contains_key(sid));
    }
    let reasons: Vec<_> = xaudits_op(&env.p.receiver, "kill_recv")
        .into_iter()
        .map(|a| (a.outcome, a.reason.unwrap_or_default()))
        .collect();
    let rejected = |r: &str| ("rejected".to_string(), r.to_string());
    assert_eq!(
        reasons,
        [
            rejected("not_owner"),
            // Claiming another host's name changes nothing: the connection says who it is.
            rejected("not_owner"),
            rejected("not_owner")
        ]
    );
    assert!(kill("laptop", "laptop", "ses_relayed"));
}

/// Sends `ertangle_kill` of `session` as the agent `caller`.
fn kill_as(sh: &Arc<Shared>, caller: &str, session: &str) -> Frame {
    let (tx, rx) = crate::client_channel(None);
    sh.handle(
        &tx,
        Request::KillSpawned {
            caller: caller.into(),
            session: session.into(),
        },
    );
    rx.rx.recv_timeout(Duration::from_secs(30)).expect("reply")
}

#[test]
fn kill_spawned_is_limited_to_the_callers_descendants() {
    let shared = test_shared();
    let ctl = MockCtl::default();
    let root = ertangle_test_support::temp_dir("ertangle-kill-spawned");
    let ids = ["ses_boss", "ses_child", "ses_grandchild", "ses_other"];
    for sid in ids {
        add_session(&shared, sid, sid, SessionStatus::Idle, ctl.as_ctl(), &root);
    }
    for (child, parent) in [("ses_child", "ses_boss"), ("ses_grandchild", "ses_child")] {
        if let Some(s) = shared.inner.lock().unwrap().state.sessions.get_mut(child) {
            s.parent = Some(parent.into());
        }
    }

    for (caller, target) in [
        ("ses_boss", "ses_boss"),
        ("ses_boss", "ses_other"),
        ("ses_child", "ses_boss"),
        ("ses_boss", "ses_missing"),
    ] {
        let frame = kill_as(&shared, caller, target);
        assert!(matches!(frame, Frame::Error { .. }), "{target}: {frame:?}");
    }
    for target in ["ses_grandchild", "ses_child"] {
        let frame = kill_as(&shared, "ses_boss", target);
        assert!(matches!(frame, Frame::Ok { .. }), "{target}: {frame:?}");
        assert!(!shared.inner.lock().unwrap().sessions.contains_key(target));
    }
    assert!(shared
        .inner
        .lock()
        .unwrap()
        .sessions
        .contains_key("ses_other"));
}

#[test]
fn kill_spawned_removes_a_worktree_nobody_needs_and_says_so() {
    let (shared, repo) = sweep_shared("t220a");
    let s = start_worker(&shared, &repo, "ses_w", SessionStatus::Idle);
    add_task(&shared, "task_1", "ses_w", TaskStatus::Done);
    let Frame::Ok { note: Some(note) } = kill_as(&shared, "ses_boss", "ses_w") else {
        panic!("expected a note");
    };
    assert!(note.contains("已移除"), "{note}");
    assert!(note.contains(s.branch.as_deref().unwrap()), "{note}");
    assert!(!Path::new(&s.cwd).exists());
    assert!(is_archived(&shared, "ses_w"));
}

#[test]
fn kill_spawned_keeps_a_needed_worktree_and_names_the_reason() {
    let (shared, repo) = sweep_shared("t220b");
    let unmerged = start_worker(&shared, &repo, "ses_unmerged", SessionStatus::Idle);
    commit_in(Path::new(&unmerged.cwd));
    let dirty = start_worker(&shared, &repo, "ses_dirty", SessionStatus::Idle);
    fs::write(Path::new(&dirty.cwd).join("a.txt"), "wip\n").unwrap();
    let open = start_worker(&shared, &repo, "ses_open", SessionStatus::Idle);
    add_task(&shared, "task_open", "ses_open", TaskStatus::Doing);

    for (s, reason) in [
        (&unmerged, "合併"),
        (&dirty, "未 commit"),
        (&open, "task_open"),
    ] {
        let Frame::Ok { note: Some(note) } = kill_as(&shared, "ses_boss", &s.id) else {
            panic!("expected a note for {}", s.id);
        };
        assert!(note.contains("保留 worktree"), "{note}");
        assert!(note.contains(&s.cwd), "{note}");
        let (_, why) = note.split_once('：').unwrap();
        assert!(why.contains(reason), "{note}");
        assert!(Path::new(&s.cwd).exists(), "{}", s.id);
        assert!(is_active(&shared, &s.id));
    }
}

#[test]
fn kill_by_the_user_keeps_the_worktree_for_resuming() {
    let (shared, repo) = sweep_shared("t220c");
    let s = start_worker(&shared, &repo, "ses_w", SessionStatus::Idle);
    let (tx, rx) = crate::client_channel(None);
    shared.handle(
        &tx,
        Request::Kill {
            session: "ses_w".into(),
        },
    );
    let frame = rx.rx.recv_timeout(Duration::from_secs(30)).expect("reply");
    assert!(matches!(frame, Frame::Ok { note: None }), "{frame:?}");
    assert!(Path::new(&s.cwd).exists());
}

#[test]
fn spawn_note_names_what_the_worktree_shares() {
    use crate::handlers::session::{linked_paths_note, shared_worktree_note};
    let repo = temp_repo("t221");
    let s = wt_session(&repo, "ses_n");
    let env = |dir: &str| vec![("CARGO_TARGET_DIR".to_string(), dir.to_string())];
    assert_eq!(shared_worktree_note(&s, &[]), "");

    fs::write(repo.join(".gitignore"), ".env\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "ignore"]);
    fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
    let s = wt_session(&repo, "ses_env");
    let note = shared_worktree_note(&s, &env("/tmp/configured"));
    assert_eq!(note, " linked=.env CARGO_TARGET_DIR=/tmp/configured");

    let many: Vec<String> = (0..14).map(|i| format!("f{i}")).collect();
    let note = linked_paths_note(&many);
    assert!(note.ends_with("f11,+2"), "{note}");
}

#[test]
fn kill_spawned_forwards_to_the_host_running_the_callers_worker() {
    put_fake_agent_first_on_path("opencode");
    let (env, _paths) = setup_named_xhost_env(&["ertangle"]);
    let ctl = MockCtl::default();
    for sid in ["ses_boss", "ses_other"] {
        add_session(
            &env.p.sender,
            sid,
            sid,
            SessionStatus::Idle,
            ctl.as_ctl(),
            &env.sender_repo,
        );
    }
    let mut spawn = dummy_spawn_req(Some("ertangle@gpu".into()), Some(PermissionPolicy::Auto));
    spawn.parent = Some("ses_boss".into());
    let frame = sender_call(&env, Request::Spawn(spawn));
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let worker = env
        .p
        .sender
        .xhost
        .lock()
        .unwrap()
        .remote_workers
        .values()
        .next()
        .cloned()
        .expect("tracked worker");
    let sid = worker.session_id;

    assert!(matches!(
        kill_as(&env.p.sender, "ses_other", &sid),
        Frame::Error { .. }
    ));
    assert!(xaudits_op(&env.p.sender, "kill_send").is_empty());
    let frame = kill_as(&env.p.sender, "ses_boss", &sid);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert!(!env
        .p
        .receiver
        .inner
        .lock()
        .unwrap()
        .sessions
        .contains_key(&sid));
}

fn restarted_daemon(state: &Path) -> Arc<Shared> {
    let shared = test_shared();
    shared.init_xhost_workers(state);
    shared
}

#[test]
fn xhost_worker_ownership_survives_a_restart() {
    let state = ertangle_test_support::temp_dir("ertangle-xhost-workers");
    let first = restarted_daemon(&state);
    {
        let mut rt = first.xhost.lock().unwrap();
        rt.track_remote_worker(crate::xhost_spawn::RemoteWorker {
            scratch: false,
            session_id: "ses_remote".into(),
            host: "gpu".into(),
            local_root: "/a".into(),
            remote_root: "/b".into(),
            branch: Some("ertangle/ses_remote".into()),
            label: "worker/remote".into(),
            parent: Some("ses_boss".into()),
        });
        rt.record_relay_origin("ses_relayed".into(), "laptop".into());
    }
    first.publish_remote_workers();
    let published = first.inner.lock().unwrap().state.remote_workers.clone();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].host, "gpu");
    assert_eq!(published[0].parent.as_deref(), Some("ses_boss"));

    let second = restarted_daemon(&state);
    assert_eq!(second.inner.lock().unwrap().state.remote_workers, published);
    {
        let rt = second.xhost.lock().unwrap();
        let worker = rt.remote_workers.get("ses_remote").expect("worker");
        assert_eq!(worker.parent.as_deref(), Some("ses_boss"));
        assert_eq!(worker.branch.as_deref(), Some("ertangle/ses_remote"));
        assert_eq!(rt.relay_origins.get("ses_relayed").unwrap(), "laptop");
    }
    {
        let mut rt = second.xhost.lock().unwrap();
        rt.forget_remote_worker("ses_remote");
        rt.forget_relay_origin("ses_relayed");
    }
    second.publish_remote_workers();
    assert!(second.inner.lock().unwrap().state.remote_workers.is_empty());
    let third = restarted_daemon(&state);
    let rt = third.xhost.lock().unwrap();
    assert!(rt.remote_workers.is_empty() && rt.relay_origins.is_empty());
}

#[test]
fn xhost_corrupt_worker_file_is_ignored_and_replaced() {
    let state = ertangle_test_support::temp_dir("ertangle-xhost-corrupt");
    fs::write(state.join("xhost_workers.json"), "{not json").unwrap();
    let shared = restarted_daemon(&state);
    shared
        .xhost
        .lock()
        .unwrap()
        .record_relay_origin("ses_1".into(), "laptop".into());
    let reloaded = restarted_daemon(&state);
    assert_eq!(reloaded.xhost.lock().unwrap().relay_origins.len(), 1);
}

// ---------------------------------------------------------------------------
// Two-way pairing: one pairing serves both directions
// ---------------------------------------------------------------------------

/// Gives A a loopback remote listener too, as `ertangle daemon --listen` would.
fn listen_on_a(env: &PakeEnv) {
    *env.a.auth_token.lock().unwrap() = Some("tok-a".into());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    *env.a.remote_bound.lock().unwrap() = (Some(addr), None);
    let sh = env.a.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let sh = sh.clone();
            std::thread::spawn(move || {
                let _ = handle_conn(sh, ConnStream::Tcp(s), true);
            });
        }
    });
}

/// Pairs A with a listening B and returns A's result message.
fn pair_both_ways(env: &PakeEnv) -> String {
    let pair_id = pake_begin(env);
    let code = pake_code(env);
    let (ok, message) = pake_submit(env, &pair_id, &code);
    assert!(ok, "{message}");
    message
}

/// B sends to a session of A's project `proj`, which A never listed or mapped.
fn send_from_b_to_a(env: &PakeEnv, label: &str) -> Frame {
    let (tx, rx) = crate::client_channel(None);
    env.b.handle(
        &tx,
        Request::BusSend {
            from: None,
            to: Target::Direct(label.into()),
            kind: MsgKind::Chat,
            body: "hi".into(),
            reply_to: None,
            project: Some("/srv/elsewhere/proj@laptop".into()),
        },
    );
    rx.rx.recv_timeout(Duration::from_secs(15)).expect("reply")
}

fn add_project_session_on_a(env: &PakeEnv) {
    let root = ertangle_test_support::temp_dir("ertangle-pake-proj").join("proj");
    fs::create_dir_all(&root).unwrap();
    let ctl = MockCtl::default();
    add_session(
        &env.a,
        "ses_on_a",
        "on_a",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &root,
    );
}

#[test]
fn one_pairing_works_in_both_directions() {
    let env = pake_env("");
    listen_on_a(&env);
    pair_both_ways(&env);

    let a = Config::load_file(&env.a_cfg);
    let b = Config::load_file(&env.b_cfg);
    assert!(a.hosts["gpu"].public_key.is_some());
    assert!(b.hosts["laptop"].public_key.is_some());
    // One record per side, and both hold the same pairing token.
    assert_eq!(a.hosts.len(), 1);
    assert_eq!(b.hosts.len(), 1);
    assert_eq!(
        b.hosts["laptop"].resolve_token(),
        a.hosts["gpu"].resolve_token()
    );

    add_project_session_on_a(&env);
    let frame = send_from_b_to_a(&env, "on_a");
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let recv = xaudits_op(&env.a, "msg_recv");
    assert_eq!(recv.last().unwrap().outcome, "ok");
}

/// Waits until B has A's connection registered as a way back.
fn wait_reverse_route(env: &PakeEnv) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while env.b.xhost.lock().unwrap().routes.is_empty() {
        assert!(std::time::Instant::now() < deadline, "no reverse route");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn pairing_without_a_listener_saves_a_reverse_entry_on_both_sides() {
    let env = pake_env("");
    let message = pair_both_ways(&env);
    assert!(message.contains("遠端監聽"), "{message}");
    let saved = Config::load_file(&env.b_cfg).hosts["laptop"].clone();
    assert_eq!(saved.addr, "");
    assert!(saved.enabled && saved.public_key.is_some());
    assert_eq!(
        xaudits_op(&env.b, "pair_saved").pop().unwrap().host,
        "laptop"
    );

    // Saving it again (as disabling does) keeps it address-less.
    Config::save_host(&env.b_cfg, "laptop", &saved).unwrap();
    assert_eq!(Config::load_file(&env.b_cfg).hosts["laptop"], saved);

    add_project_session_on_a(&env);
    wait_reverse_route(&env);
    let frame = send_from_b_to_a(&env, "on_a");
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert_eq!(xaudits_op(&env.a, "msg_recv").last().unwrap().outcome, "ok");
}

#[test]
fn disabling_or_forgetting_a_paired_host_cuts_both_directions() {
    let env = pake_env("");
    listen_on_a(&env);
    pair_both_ways(&env);
    let peers = |op| {
        let (tx, rx) = crate::client_channel(None);
        env.a.handle(&tx, Request::XHostPeers { peers_op: op });
        let frame = rx.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(frame, Frame::XHostPeers { .. }), "{frame:?}");
    };
    let remote = || Config::load_file(&env.a_cfg).hosts.get("gpu").cloned();
    let token_dir = env.a_cfg.parent().unwrap().join("tokens");

    peers(XHostPeersOp::Disable { host: "gpu".into() });
    assert!(!remote().unwrap().enabled);
    peers(XHostPeersOp::Enable { host: "gpu".into() });
    assert!(remote().unwrap().enabled);
    peers(XHostPeersOp::Forget { host: "gpu".into() });
    assert!(remote().is_none());
    assert!(Config::load_file(&env.a_cfg).hosts.is_empty());
    assert!(!token_dir.join("gpu.token").exists());
}

// ---------------------------------------------------------------------------
// A paired host is its key; the name is only an alias
// ---------------------------------------------------------------------------

#[test]
fn aliases_stay_distinct_per_key_and_avoid_reserved_names() {
    use crate::xhost_peers::{alias_for, sanitize_alias};
    assert_eq!(sanitize_alias("Foo.local"), "Foo.local");
    assert_eq!(sanitize_alias("../evil host"), "evil-host");
    assert_eq!(sanitize_alias("..."), "host");

    let mut cfg = Config::default();
    assert_eq!(alias_for(&cfg, "local", Some("k1")), "local-2");
    cfg.hosts.insert(
        "laptop".into(),
        crate::config::HostCfg {
            public_key: Some("k1".into()),
            ..Default::default()
        },
    );
    // The same key keeps its alias whatever it now calls itself.
    assert_eq!(alias_for(&cfg, "renamed", Some("k1")), "laptop");
    // Another key announcing the same name gets its own.
    assert_eq!(alias_for(&cfg, "laptop", Some("k2")), "laptop-2");
    assert_eq!(alias_for(&cfg, "laptop", None), "laptop-2");
}

#[test]
fn a_renamed_peer_still_authenticates_and_its_alias_can_change() {
    let env = pake_env("");
    listen_on_a(&env);
    pair_both_ways(&env);
    add_project_session_on_a(&env);

    // B renames itself: A still knows it by its key and records the new name.
    let renamed = fs::read_to_string(&env.b_cfg)
        .unwrap()
        .replace("host_name = \"gpu\"", "host_name = \"gpu-renamed\"");
    fs::write(&env.b_cfg, renamed).unwrap();
    let frame = send_from_b_to_a(&env, "on_a");
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let peer = Config::load_file(&env.a_cfg).hosts["gpu"].clone();
    assert_eq!(peer.addr, Config::load_file(&env.a_cfg).hosts["gpu"].addr);

    let (tx, rx) = crate::client_channel(None);
    env.a.handle(
        &tx,
        Request::XHostPeers {
            peers_op: XHostPeersOp::Rename {
                host: "gpu".into(),
                new_name: "box".into(),
            },
        },
    );
    let frame = rx.rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(frame, Frame::XHostPeers { .. }), "{frame:?}");
    let a = Config::load_file(&env.a_cfg);
    assert!(!a.hosts.contains_key("gpu") && !a.hosts.contains_key("gpu"));
    assert!(a.hosts["box"].resolve_token().is_some());
    assert!(a.hosts["box"].resolve_token().is_some());

    let delivered = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        matches!(send_from_b_to_a(&env, "on_a"), Frame::Ok { .. })
    });
    assert!(delivered);

    // Pairing the same keys again updates the entry instead of adding one.
    pair_both_ways(&env);
    let a = Config::load_file(&env.a_cfg);
    assert_eq!(a.hosts.keys().collect::<Vec<_>>(), ["gpu"]);
    assert_eq!(a.hosts.keys().collect::<Vec<_>>(), ["gpu"]);
    let b = Config::load_file(&env.b_cfg);
    assert_eq!(b.hosts.keys().collect::<Vec<_>>(), ["laptop"]);
}

// ---------------------------------------------------------------------------
// A missing or only similarly named project is put to the receiving human
// ---------------------------------------------------------------------------

/// Starts a `@gpu` spawn from `dir` and returns where its reply will arrive.
fn spawn_from(env: &XferEnv, dir: &Path) -> crate::ClientRx {
    let (tx, rx) = crate::client_channel(None);
    env.p
        .sender
        .handle(&tx, Request::Spawn(host_only_spawn_from(dir)));
    rx
}

fn answer_spawn_question(env: &XferEnv, pick: impl Fn(&str) -> bool) -> String {
    let (id, question) = wait_question_for(&env.p.receiver, "xhost-spawn");
    let answer = question
        .options
        .iter()
        .map(|o| o.label.clone())
        .find(|label| pick(label))
        .expect("option");
    answer_question(&env.p.receiver, "xhost-spawn", &id, vec![answer]);
    question.question
}

fn spawn_frame(rx: &crate::ClientRx) -> Frame {
    rx.rx.recv_timeout(Duration::from_secs(60)).expect("reply")
}

#[test]
fn a_similar_project_name_is_asked_about_not_assumed() {
    put_fake_agent_first_on_path("opencode");
    let (env, paths) = setup_named_xhost_env(&["wanted-main"]);
    let dir = named_sender_dir("wanted");

    let rx = spawn_from(&env, &dir);
    answer_spawn_question(&env, |label| label == "拒絕");
    assert!(matches!(spawn_frame(&rx), Frame::Error { .. }));

    let rx = spawn_from(&env, &dir);
    let picked = paths[0].to_string_lossy().to_string();
    answer_spawn_question(&env, |label| label == picked);
    let frame = spawn_frame(&rx);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let recv = xaudits_op(&env.p.receiver, "spawn_recv");
    assert!(recv
        .iter()
        .all(|a| a.reason.as_deref() == Some("asked_similar")));
}

// ---------------------------------------------------------------------------
// Scratch sessions

/// A daemon with scratch sessions enabled under a temporary state directory.
fn scratch_shared(edit: impl FnOnce(&mut crate::config::CrossHostCfg)) -> (Arc<Shared>, PathBuf) {
    put_fake_agent_first_on_path("opencode");
    let sh = test_shared();
    let state = ertangle_test_support::temp_dir("ertangle-scratch-state");
    let mut cfg = Config::default();
    edit(&mut cfg.cross_host);
    sh.xhost.lock().unwrap().cfg_override = Some(cfg);
    sh.init_scratch(&state);
    (sh, state.join("scratch"))
}

fn spawn_scratch(sh: &Arc<Shared>) -> Frame {
    let mut spawn = dummy_spawn_req(None, None);
    spawn.scratch = true;
    let (tx, rx) = crate::client_channel(None);
    sh.handle(&tx, Request::Spawn(spawn));
    spawn_frame(&rx)
}

fn scratch_session(sh: &Arc<Shared>) -> ertangle_core::Session {
    sh.inner
        .lock()
        .unwrap()
        .state
        .sessions
        .values()
        .find(|s| s.scratch)
        .cloned()
        .expect("scratch session")
}

fn request(sh: &Arc<Shared>, req: Request) -> Frame {
    let (tx, rx) = crate::client_channel(None);
    sh.handle(&tx, req);
    spawn_frame(&rx)
}

#[test]
fn a_scratch_session_leaves_nothing_behind_when_removed_or_killed() {
    let (sh, root) = scratch_shared(|_| {});
    // `rm` after the agent ended, `kill` while it runs, `kill` after it ended.
    for (kill, stop) in [(false, true), (true, false), (true, true)] {
        let frame = spawn_scratch(&sh);
        assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
        let s = scratch_session(&sh);
        assert_eq!(PathBuf::from(&s.cwd), root.join(&s.id));
        assert!(s.branch.is_none() && Path::new(&s.cwd).is_dir());

        for req in [
            Request::WorktreeDiff {
                session: s.id.clone(),
                stat_only: false,
                paths: Vec::new(),
                max_lines: None,
                fold_generated: false,
            },
            Request::WorktreeMerge {
                session: s.id.clone(),
                dry_run: true,
                resolve: false,
                auto_resolve: false,
                requester: None,
                strategy: Default::default(),
            },
        ] {
            let frame = request(&sh, req);
            assert!(
                matches!(&frame, Frame::Error { message } if message.contains("scratch")),
                "{frame:?}"
            );
        }

        if stop {
            crate::handlers::session::stop_session(&sh, &s.id);
        }
        let session = s.id.clone();
        let frame = request(
            &sh,
            if kill {
                Request::Kill { session }
            } else {
                Request::SessionRemove {
                    session,
                    force: false,
                }
            },
        );
        assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
        assert!(!Path::new(&s.cwd).exists());
        let inner = sh.inner.lock().unwrap();
        assert!(!inner.state.sessions.contains_key(&s.id));
        assert!(!inner.state.archived_sessions.contains_key(&s.id));
        assert!(!inner.state.transcripts.contains_key(&s.id));
    }
}

#[test]
fn ended_scratch_sessions_expire_and_orphan_directories_are_purged() {
    let (sh, root) = scratch_shared(|c| c.scratch_ttl_hours = Some(0));
    let frame = spawn_scratch(&sh);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let s = scratch_session(&sh);
    crate::handlers::session::stop_session(&sh, &s.id);
    let orphan = root.join("ses_gone");
    fs::create_dir_all(&orphan).unwrap();

    sh.sweep_scratch();
    assert!(!orphan.exists(), "orphan purged");
    assert!(!Path::new(&s.cwd).exists(), "expired session purged");
    assert!(!sh.inner.lock().unwrap().state.sessions.contains_key(&s.id));

    fs::create_dir_all(&orphan).unwrap();
    sh.init_scratch(root.parent().unwrap());
    assert!(!orphan.exists(), "purged at startup");
}

#[test]
fn scratch_limits_refuse_new_sessions() {
    let (sh, root) = scratch_shared(|c| c.scratch_max_sessions = Some(0));
    let frame = spawn_scratch(&sh);
    assert!(
        matches!(&frame, Frame::Error { message } if message.contains("scratch_max_sessions")),
        "{frame:?}"
    );
    sh.xhost.lock().unwrap().cfg_override = Some({
        let mut cfg = Config::default();
        cfg.cross_host.scratch_max_mb = Some(0);
        cfg
    });
    let frame = spawn_scratch(&sh);
    assert!(
        matches!(&frame, Frame::Error { message } if message.contains("scratch_max_mb")),
        "{frame:?}"
    );
    assert!(!root.exists());
}

#[test]
fn a_remote_scratch_spawn_runs_without_a_prompt_and_tells_the_tui() {
    put_fake_agent_first_on_path("opencode");
    let env = setup_xhost_spawn_env();
    let state = ertangle_test_support::temp_dir("ertangle-scratch-remote");
    env.p.receiver.init_scratch(&state);
    let spawn = || {
        let mut spawn = dummy_spawn_req(Some("scratch@gpu".into()), None);
        spawn.worktree = false;
        let (tx, rx) = crate::client_channel(None);
        env.p.sender.handle(&tx, Request::Spawn(spawn));
        rx
    };

    // The receiving TUI hears about it; there is no consent prompt.
    let (client, client_rx) = client_channel(None);
    env.p.receiver.inner.lock().unwrap().clients.push(client);
    let rx = spawn();
    let frame = spawn_frame(&rx);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert!(env
        .p
        .receiver
        .inner
        .lock()
        .unwrap()
        .state
        .pending_questions
        .is_empty());
    let notice = std::iter::from_fn(|| client_rx.rx.try_recv().ok())
        .find_map(|f| match f {
            Frame::XferProgress { text } => Some(text),
            _ => None,
        })
        .expect("spawn notification");
    assert!(
        notice.contains("laptop") && notice.contains("worker/remote"),
        "{notice}"
    );
    let s = scratch_session(&env.p.receiver);
    assert!(Path::new(&s.cwd).starts_with(state.join("scratch")));
    assert_eq!(
        xaudits_op(&env.p.receiver, "spawn_recv")
            .last()
            .unwrap()
            .reason
            .as_deref(),
        Some("scratch")
    );

    // No branch to inspect from the sender; killing it removes everything on the receiver.
    let frame = request(
        &env.p.sender,
        Request::WorktreeDiff {
            session: s.id.clone(),
            stat_only: false,
            paths: Vec::new(),
            max_lines: None,
            fold_generated: false,
        },
    );
    assert!(
        matches!(&frame, Frame::Error { message } if message.contains("scratch")),
        "{frame:?}"
    );
    let remove = || {
        request(
            &env.p.sender,
            Request::SessionRemove {
                session: s.id.clone(),
                force: false,
            },
        )
    };
    let frame = remove();
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert!(!Path::new(&s.cwd).exists());
    assert!(crate::xhost_spawn::lookup_remote_worker(&env.p.sender, &s.id).is_none());
}

#[test]
fn scratch_places_are_claimed_before_the_session_exists() {
    let (sh, _) = scratch_shared(|c| c.scratch_max_sessions = Some(1));
    let slot = sh.reserve_scratch("ses_first").expect("first");
    assert!(sh.reserve_scratch("ses_second").is_err());
    drop(slot);
    assert!(sh.reserve_scratch("ses_second").is_ok());
}

#[test]
fn resuming_a_scratch_session_respects_the_limit() {
    let (sh, _) = scratch_shared(|c| c.scratch_max_sessions = Some(1));
    assert!(matches!(spawn_scratch(&sh), Frame::Ok { .. }));
    let first = scratch_session(&sh);
    crate::handlers::session::stop_session(&sh, &first.id);
    sh.emit(Event::SessionNativeId {
        session: first.id.clone(),
        native_id: "native".into(),
    });
    let _slot = sh.reserve_scratch("ses_other").expect("place is free");
    let err = crate::handlers::session::resume_session(&sh, &first.id, None, None)
        .expect_err("limit reached");
    assert!(err.to_string().contains("scratch_max_sessions"), "{err}");
}

#[test]
fn a_scratch_worker_stays_in_the_project_of_its_parent() {
    let (sh, scratch_root) = scratch_shared(|_| {});
    let project = ertangle_test_support::temp_dir("ertangle-scratch-project");
    // Only the project names an agent for workers, so its settings must reach the scratch ones.
    std::fs::create_dir_all(project.join(".ertangle")).unwrap();
    std::fs::write(
        project.join(".ertangle/config.toml"),
        "[defaults]\nagent = \"opencode\"\n",
    )
    .unwrap();
    let mut spawn = dummy_spawn_req(None, None);
    spawn.cwd = Some(project.to_string_lossy().to_string());
    spawn.worktree = false;
    assert!(matches!(
        request(&sh, Request::Spawn(spawn)),
        Frame::Ok { .. }
    ));
    let sessions = |sh: &Arc<Shared>| -> Vec<ertangle_core::Session> {
        let inner = sh.inner.lock().unwrap();
        inner.state.sessions.values().cloned().collect()
    };
    let parent = sessions(&sh).pop().expect("parent");

    let spawn_child = |of: &str, scratch: bool| {
        let known: Vec<String> = sessions(&sh).into_iter().map(|s| s.id).collect();
        let mut spawn = dummy_spawn_req(None, None);
        spawn.parent = Some(of.into());
        spawn.scratch = scratch;
        let frame = request(&sh, Request::Spawn(spawn));
        assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
        sessions(&sh)
            .into_iter()
            .find(|s| !known.contains(&s.id))
            .expect("child")
    };
    let worker = spawn_child(&parent.id, true);
    assert!(worker.scratch, "{worker:?}");
    assert!(Path::new(&worker.cwd).starts_with(&scratch_root));
    assert_eq!(worker.project_root(), parent.project_root());
    // Belonging to the project does not make the project's files its own.
    let roots = crate::permission::risk_context(Some(&worker)).roots;
    assert!(
        !roots.iter().any(|r| r == parent.project_root()),
        "{roots:?}"
    );

    // Its own child works beside it and belongs to the same project.
    let grandchild = spawn_child(&worker.id, false);
    assert!(grandchild.scratch, "{grandchild:?}");
    assert_eq!(grandchild.cwd, worker.cwd);
    assert_eq!(grandchild.project_root(), parent.project_root());

    // A scratch session nobody here started has no project but its directory.
    let lone = sessions(&sh).len();
    assert!(matches!(spawn_scratch(&sh), Frame::Ok { .. }));
    let alone = sessions(&sh)
        .into_iter()
        .filter(|s| s.scratch && s.repo_root.is_none())
        .count();
    assert_eq!((sessions(&sh).len(), alone), (lone + 1, 1));
}

#[test]
fn a_scratch_directory_outlives_one_session_but_not_all_of_them() {
    let (sh, _) = scratch_shared(|_| {});
    assert!(matches!(spawn_scratch(&sh), Frame::Ok { .. }));
    let parent = scratch_session(&sh);
    // A session started inside it (a child or successor) is a scratch session too.
    let mut spawn = dummy_spawn_req(None, None);
    spawn.cwd = Some(parent.cwd.clone());
    spawn.worktree = false;
    let frame = request(&sh, Request::Spawn(spawn));
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let child = sh
        .inner
        .lock()
        .unwrap()
        .state
        .sessions
        .values()
        .find(|s| s.id != parent.id)
        .cloned()
        .expect("child");
    assert!(child.scratch && child.cwd == parent.cwd, "{child:?}");

    let kill = |id: &str| request(&sh, Request::Kill { session: id.into() });
    crate::handlers::session::stop_session(&sh, &parent.id);
    assert!(matches!(kill(&parent.id), Frame::Ok { .. }));
    assert!(
        Path::new(&child.cwd).is_dir(),
        "the child still works there"
    );
    assert!(matches!(kill(&child.id), Frame::Ok { .. }));
    assert!(!Path::new(&child.cwd).exists());
    assert!(sh.inner.lock().unwrap().state.sessions.is_empty());
}

#[test]
fn a_scratch_directory_is_kept_for_a_session_waiting_for_its_quota() {
    let (sh, _) = scratch_shared(|c| c.scratch_ttl_hours = Some(0));
    assert!(matches!(spawn_scratch(&sh), Frame::Ok { .. }));
    let parent = scratch_session(&sh);
    crate::handlers::session::stop_session(&sh, &parent.id);
    let mut child = parent.clone();
    child.id = "ses_child".into();
    child.label = "child".into();
    child.native_id = Some("native".into());
    sh.emit(Event::SessionStarted { session: child });
    sh.emit(Event::SessionLimited {
        session: "ses_child".into(),
        detail: "limit".into(),
        wait: true,
    });
    let is_kept = || {
        let inner = lock(&sh.inner);
        let child = inner.state.sessions.get("ses_child");
        Path::new(&parent.cwd).is_dir() && child.is_some_and(|s| s.quota_wait.is_some())
    };

    sh.sweep_scratch();
    assert!(is_kept(), "after the sweep");
    let frame = request(&sh, Request::Prune { project: None });

    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    assert!(is_kept(), "after a prune");
    assert!(!lock(&sh.inner).state.sessions.contains_key(&parent.id));
}

#[test]
fn a_failed_scratch_setup_leaves_no_session_or_directory() {
    let (sh, root) = scratch_shared(|_| {});
    let mut spawn = dummy_spawn_req(None, None);
    spawn.scratch = true;
    spawn.attachments = vec![ertangle_core::Attachment {
        name: "bad.bin".into(),
        data: Some("***".into()),
        ..Default::default()
    }];
    let frame = request(&sh, Request::Spawn(spawn));
    assert!(matches!(frame, Frame::Error { .. }), "{frame:?}");
    assert!(sh.inner.lock().unwrap().state.sessions.is_empty());
    assert_eq!(fs::read_dir(&root).map(Iterator::count).unwrap_or(0), 0);
}

#[test]
fn what_a_scratch_session_said_is_not_logged() {
    let (sh, _) = scratch_shared(|_| {});
    assert!(matches!(spawn_scratch(&sh), Frame::Ok { .. }));
    let s = scratch_session(&sh);
    let said = Event::Output {
        session: s.id.clone(),
        text: "secret".into(),
    };
    sh.emit(said.clone());
    let inner = sh.inner.lock().unwrap();
    assert!(inner.state.transcripts.contains_key(&s.id));
    assert!(crate::scratch::is_scratch_content(&inner.state, &said));
    let logged = crate::scratch::loggable(&inner.state);
    assert!(!logged.transcripts.contains_key(&s.id));
    assert!(logged.sessions.contains_key(&s.id));
}

#[test]
fn a_late_status_does_not_revive_a_stopped_session() {
    let shared = test_shared();
    let ctl = MockCtl::default();
    add_session(
        &shared,
        "ses_late",
        "late",
        SessionStatus::Busy,
        ctl.as_ctl(),
        &temp_cwd(),
    );
    let sid = "ses_late".to_string();
    crate::handlers::session::stop_session(&shared, &sid).expect("stopped");
    for status in [SessionStatus::Idle, SessionStatus::Busy] {
        shared.ingest(&sid, AgentEvent::Status(status));
        let inner = lock(&shared.inner);
        assert_eq!(inner.state.sessions[&sid].status, SessionStatus::Exited);
        assert!(inner.state.sessions[&sid].ended_ms.is_some());
    }
}

// ---------------------------------------------------------------------------
// Dormant sessions after a restart

static RESUMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static WOKEN_INPUTS: std::sync::LazyLock<MockCtl> = std::sync::LazyLock::new(MockCtl::default);

fn fake_resume(shared: &Arc<Shared>, sid: &str) -> anyhow::Result<()> {
    RESUMES.lock().unwrap().push(sid.to_string());
    std::thread::sleep(Duration::from_millis(50));
    lock(&shared.inner).sessions.insert(
        sid.to_string(),
        SessionEntry {
            ctl: WOKEN_INPUTS.as_ctl(),
            run: "run".into(),
        },
    );
    shared.emit(Event::SessionStatus {
        session: sid.to_string(),
        status: SessionStatus::Idle,
    });
    Ok(())
}

fn restart_with(log: &Path, sessions: &[(&str, SessionStatus, bool)]) -> Arc<Shared> {
    let first = Shared::restore(log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    for (id, status, resumable) in sessions {
        let mut session = restart_session(id, *status);
        session.native_id = resumable.then(|| format!("native-{id}"));
        first.emit(Event::SessionStarted { session });
    }
    first.flush_log();
    drop(first);
    Shared::restore(log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap()
}

#[test]
fn an_idle_session_sleeps_over_a_restart_and_a_message_wakes_it_once() {
    isolate_global_config();
    let log = ertangle_test_support::temp_dir("ertangle-dormant").join("events.jsonl");
    let shared = restart_with(
        &log,
        &[
            ("ses-idle", SessionStatus::Idle, true),
            ("ses-asleep", SessionStatus::Sleeping, true),
            ("ses-gone", SessionStatus::Idle, false),
        ],
    );
    let status = |id: &str| lock(&shared.inner).state.sessions[id].status;
    assert_eq!(status("ses-idle"), SessionStatus::Sleeping);
    assert_eq!(status("ses-asleep"), SessionStatus::Sleeping);
    assert_eq!(status("ses-gone"), SessionStatus::Failed);

    *lock(&shared.test_resumer) = Some(fake_resume);
    for body in ["TASK_DONE task_a", "TASK_DONE task_b"] {
        shared
            .deliver_message(
                None,
                Target::Direct("ses-idle".into()),
                MsgKind::Chat,
                body.into(),
                None,
            )
            .expect("deliver");
    }
    for _ in 0..500 {
        if !WOKEN_INPUTS.inputs().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(*RESUMES.lock().unwrap(), ["ses-idle"]);
    let inputs = WOKEN_INPUTS.inputs();
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert!(inputs[0].contains("2 message(s)"), "{inputs:?}");
}

#[test]
fn a_dormant_session_that_cannot_resume_fails_with_a_note() {
    isolate_global_config();
    let log = ertangle_test_support::temp_dir("ertangle-dormant-fail").join("events.jsonl");
    let shared = restart_with(&log, &[("ses-broken", SessionStatus::Idle, true)]);
    *lock(&shared.test_resumer) = Some(|_, _| anyhow::bail!("no agent"));
    assert!(shared.wake_dormant("ses-broken").is_err());
    let inner = lock(&shared.inner);
    let s = &inner.state.sessions["ses-broken"];
    assert_eq!(s.status, SessionStatus::Failed);
    assert!(s
        .status_note
        .as_deref()
        .is_some_and(|n| n.contains("no agent")));
}

/// Hands `sender` a relayed `TASK_DONE`, authenticated as the paired host `peer`.
fn relay_report(sender: &Arc<Shared>, peer: Option<&str>, to: &str, id: &str) -> bool {
    let (tx, rx) = crate::client_channel(None);
    if let Some(peer) = peer {
        tx.set_peer_host(peer);
    }
    sender.handle_bus_relay(
        &tx,
        crate::xhost::RelayMsg {
            origin_host: peer.unwrap_or("gpu").into(),
            from: "worker/remote".into(),
            // The reporting side only knows the spawner's project by its own path there.
            project_root: String::new(),
            project_name: Some("no-such-project".into()),
            to: Target::Direct(to.into()),
            kind: MsgKind::Chat,
            body: format!("TASK_DONE task_1 {id}"),
            id: id.into(),
            reply_to: None,
            hops: 1,
            req_id: Some(id.into()),
        },
    );
    matches!(
        rx.rx.recv_timeout(Duration::from_secs(5)).expect("ack"),
        Frame::RelayAck { ok: true, .. }
    )
}

#[test]
fn a_cross_host_scratch_worker_can_report_back_to_its_spawner() {
    put_fake_agent_first_on_path("opencode");
    let env = setup_xhost_spawn_env();
    let state = ertangle_test_support::temp_dir("ertangle-report-back");
    env.p.receiver.init_scratch(&state);
    let boss_root = temp_cwd();
    for (id, label) in [("ses_boss", "boss"), ("ses_other", "other")] {
        add_session(
            &env.p.sender,
            id,
            label,
            SessionStatus::Idle,
            MockCtl::default().as_ctl(),
            &boss_root,
        );
    }
    if let Some(cfg) = env.p.sender.xhost.lock().unwrap().cfg_override.as_mut() {
        // `gpu` is already a paired host of the sender; `stranger` is a second one.
        cfg.hosts.insert(
            "stranger".into(),
            crate::config::HostCfg {
                token_file: Some(
                    secret_file("stranger.token", "stranger-secret")
                        .display()
                        .to_string(),
                ),
                ..Default::default()
            },
        );
    }

    let mut spawn = dummy_spawn_req(Some("scratch@gpu".into()), None);
    spawn.worktree = false;
    spawn.parent = Some("ses_boss".into());
    let (tx, rx) = crate::client_channel(None);
    env.p.sender.handle(&tx, Request::Spawn(spawn));
    let frame = spawn_frame(&rx);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");

    let worker = scratch_session(&env.p.receiver);
    let parent = worker.remote_parent.clone().expect("remote parent");
    assert_eq!(parent.address(), "boss@laptop");
    assert_eq!(parent.session, "ses_boss");
    assert_eq!(worker.parent, None);

    // Every way the worker may name its spawner leads to that session on that host.
    for to in ["parent", "boss@laptop", "ses_boss", "ses_boss@laptop"] {
        let (project, target) = env
            .p
            .receiver
            .reply_route(Some(&worker.id), &Target::Direct(to.into()))
            .unwrap_or_else(|| panic!("no route for {to}"));
        assert!(project.ends_with("@laptop"), "{project}");
        assert_eq!(target, Target::Direct("ses_boss".into()));
    }
    let route = |to: &str| {
        env.p
            .receiver
            .reply_route(Some(&worker.id), &Target::Direct(to.into()))
    };
    assert_eq!(route("someone"), None);

    // The spawner is reached although no project matches; by id or label.
    assert!(relay_report(
        &env.p.sender,
        Some("gpu"),
        "ses_boss",
        "msg_a"
    ));
    assert!(relay_report(&env.p.sender, Some("gpu"), "boss", "msg_b"));
    let delivered = env
        .p
        .sender
        .inner
        .lock()
        .unwrap()
        .state
        .messages
        .iter()
        .filter(|m| m.to == Target::Direct("ses_boss".into()))
        .count();
    assert_eq!(delivered, 2);

    // Nobody else gets that shortcut.
    assert!(!relay_report(
        &env.p.sender,
        Some("gpu"),
        "ses_other",
        "msg_c"
    ));
    assert!(!relay_report(
        &env.p.sender,
        Some("stranger"),
        "ses_boss",
        "msg_d"
    ));
    assert!(!relay_report(&env.p.sender, None, "ses_boss", "msg_e"));
}

#[test]
fn a_spawner_can_message_its_workers_on_another_host() {
    put_fake_agent_first_on_path("opencode");
    let env = setup_xhost_spawn_env();
    let state = ertangle_test_support::temp_dir("ertangle-message-worker");
    env.p.receiver.init_scratch(&state);
    let mut spawn = dummy_spawn_req(Some("scratch@gpu".into()), None);
    spawn.worktree = false;
    let (tx, rx) = crate::client_channel(None);
    env.p.sender.handle(&tx, Request::Spawn(spawn));
    let frame = spawn_frame(&rx);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
    let scratch = scratch_session(&env.p.receiver);
    // A worker in an ordinary project that the receiver does not allow either.
    let far_root = temp_cwd();
    add_session(
        &env.p.receiver,
        "ses_far",
        "far",
        SessionStatus::Idle,
        MockCtl::default().as_ctl(),
        &far_root,
    );
    {
        let mut inner = env.p.receiver.inner.lock().unwrap();
        if let Some(s) = inner.state.sessions.get_mut("ses_far") {
            s.remote_parent = Some(ertangle_core::RemoteParent {
                host: "laptop".into(),
                session: "ses_boss".into(),
                label: "boss".into(),
                project: "/elsewhere".into(),
            });
        }
    }

    // Spawner side: id, label and `label@host` all resolve to the worker's session on its host.
    for to in [
        scratch.id.clone(),
        scratch.label.clone(),
        format!("{}@gpu", scratch.label),
    ] {
        let (project, target) = env
            .p
            .sender
            .reply_route(None, &Target::Direct(to.clone()))
            .unwrap_or_else(|| panic!("no route for {to}"));
        assert!(project.ends_with("@gpu"), "{project}");
        assert_eq!(target, Target::Direct(scratch.id.clone()));
    }

    // End to end, over the real connection.
    let (tx, mut rx) = client_channel(None);
    env.p.sender.handle_bus_send(
        &tx,
        crate::bus::BusSendParams {
            from: None,
            to: Target::Direct(scratch.id.clone()),
            kind: MsgKind::Chat,
            body: "status?".into(),
            reply_to: None,
            project: None,
        },
    );
    let frame = rx.next().expect("send response");
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");

    let received = env
        .p
        .receiver
        .inner
        .lock()
        .unwrap()
        .state
        .messages
        .iter()
        .any(|m| m.body == "status?" && m.to == Target::Direct(scratch.id.clone()));
    assert!(received);

    // Worker side.
    let to_worker = |peer, to: &str, id| relay_report(&env.p.receiver, peer, to, id);
    assert!(to_worker(Some("laptop"), &scratch.id, "msg_a"));
    assert!(to_worker(Some("laptop"), "far", "msg_b"));
    assert!(!to_worker(Some("stranger"), &scratch.id, "msg_c"));
    assert!(!to_worker(Some("stranger"), "ses_far", "msg_d"));
    assert!(!to_worker(None, "ses_far", "msg_e"));
}

/// Turns the pair round: the sender loses the receiver's address and listens, so everything it
/// sends travels back over the link the receiver dialed.
fn reverse_pair(p: &XHostPair) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let sender = p.sender.clone();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let sh = sender.clone();
            std::thread::spawn(move || {
                let _ = handle_conn(sh, ConnStream::Tcp(s), true);
            });
        }
    });
    for (sh, host, addr) in [
        (&p.sender, "gpu", String::new()),
        (&p.receiver, "laptop", addr),
    ] {
        let mut rt = sh.xhost.lock().unwrap();
        let cfg = rt.cfg_override.as_mut().unwrap();
        cfg.hosts.get_mut(host).unwrap().addr = addr;
    }
    p.receiver.sync_links();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while p.sender.xhost.lock().unwrap().routes.is_empty() {
        assert!(std::time::Instant::now() < deadline, "no reverse route");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_binary_bundle_transfers_over_a_reverse_link() {
    let env = xfer_env();
    reverse_pair(&env.p);
    resume_roundtrip_in(&env);
    assert!(env.p.sender.xhost_conn_for_test("gpu").is_none());
    assert!(!wait_xaudits_op(&env.p.sender, "xfer_complete").is_empty());
}

#[test]
fn dropping_a_peer_closes_the_link_it_dialed_to_us() {
    let p = xhost_pair(None, None);
    reverse_pair(&p);
    let first = p.sender.xhost.lock().unwrap().routes[0].clone();
    p.sender.close_peer_conns("gpu");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while p
        .sender
        .xhost
        .lock()
        .unwrap()
        .routes
        .iter()
        .any(|r| Arc::ptr_eq(r, &first))
    {
        assert!(std::time::Instant::now() < deadline, "link kept");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!first.is_up());
}

mod quota_resume;
mod workflow;

#[test]
fn prompt_sent_while_busy_is_pending_until_the_agent_echoes_it() {
    let shared = test_shared();
    let dir = temp_cwd();
    let idle = MockCtl::default();
    let busy = MockCtl::default();
    add_session(
        &shared,
        "ses_idle",
        "idle",
        SessionStatus::Idle,
        idle.as_ctl(),
        &dir,
    );
    add_session(
        &shared,
        "ses_busy",
        "busy",
        SessionStatus::Busy,
        busy.as_ctl(),
        &dir,
    );

    crate::handlers::session::send_prompt(&shared, "ses_idle", "hello", &[], None).unwrap();
    crate::handlers::session::send_prompt(&shared, "ses_busy", "steer this", &[], None).unwrap();
    // Enter still hands the text to the agent at once, busy or not.
    assert_eq!(idle.inputs(), ["hello"]);
    assert_eq!(busy.inputs(), ["steer this"]);
    let pending_of = |sid: &str| {
        lock(&shared.inner)
            .backlog
            .iter()
            .find_map(|r| match &r.event {
                Event::UserPrompt {
                    session, pending, ..
                } if session == sid => Some(*pending),
                _ => None,
            })
    };
    assert_eq!(pending_of("ses_idle"), Some(false));
    assert_eq!(pending_of("ses_busy"), Some(true));
    {
        let inner = lock(&shared.inner);
        assert!(inner.state.pending_prompts.contains_key("ses_busy"));
        assert!(!inner.state.transcripts.contains_key("ses_busy"));
    }

    let delivered_count = || {
        lock(&shared.inner)
            .backlog
            .iter()
            .filter(|r| matches!(r.event, Event::PromptDelivered { .. }))
            .count()
    };
    // Echoes of prompts that are not pending (idle sends, unknown text) are not logged.
    shared.ingest(
        &"ses_idle".to_string(),
        AgentEvent::PromptTaken {
            text: "hello".into(),
            new_turn: false,
        },
    );
    shared.ingest(
        &"ses_busy".to_string(),
        AgentEvent::PromptTaken {
            text: "other".into(),
            new_turn: false,
        },
    );
    assert_eq!(delivered_count(), 0);
    // The agent took the busy prompt: logged once and moved into the transcript.
    shared.ingest(
        &"ses_busy".to_string(),
        AgentEvent::PromptTaken {
            text: "steer this".into(),
            new_turn: false,
        },
    );
    assert_eq!(delivered_count(), 1);
    // A prompt that opens a turn of its own says so in the log.
    crate::handlers::session::send_prompt(&shared, "ses_busy", "next turn", &[], None).unwrap();
    shared.ingest(
        &"ses_busy".to_string(),
        AgentEvent::PromptTaken {
            text: "next turn".into(),
            new_turn: true,
        },
    );
    let opened: Vec<bool> = lock(&shared.inner)
        .backlog
        .iter()
        .filter_map(|r| match r.event {
            Event::PromptDelivered { new_turn, .. } => Some(new_turn),
            _ => None,
        })
        .collect();
    assert_eq!(opened, [false, true]);
    let inner = lock(&shared.inner);
    assert!(inner.state.pending_prompts.is_empty());
    let lines: Vec<&String> = inner.state.transcripts["ses_busy"].iter().collect();
    assert_eq!(lines, ["❯ steer this", "❯ next turn"]);
}

#[test]
fn a_failed_send_keeps_the_idle_clock_for_clients_and_replay() {
    isolate_global_config();
    let dir = temp_cwd();
    let log = dir.join("events.jsonl");
    let shared =
        Shared::restore(&log, PolicyEngine::default(), std::env::temp_dir(), None).unwrap();
    let ctl = MockCtl::default();
    ctl.fail_send
        .store(true, std::sync::atomic::Ordering::SeqCst);
    add_session(
        &shared,
        "ses_idle",
        "idle",
        SessionStatus::Idle,
        ctl.as_ctl(),
        &dir,
    );
    // `add_session` only fills the live state; the log needs the session too.
    let session = lock(&shared.inner).state.sessions["ses_idle"].clone();
    shared.emit(Event::SessionStarted { session });
    for status in [SessionStatus::Busy, SessionStatus::Idle] {
        shared.emit(Event::SessionStatus {
            session: "ses_idle".into(),
            status,
        });
    }
    let last_turn = lock(&shared.inner).state.sessions["ses_idle"].last_turn_ms;
    std::thread::sleep(Duration::from_millis(5));

    assert!(crate::handlers::session::send_prompt(&shared, "ses_idle", "go", &[], None).is_err());

    // What a client or a log replay computes from the events alone.
    shared.flush_log();
    let (replayed, _) = replay_log(&log).unwrap();
    let session = &replayed.sessions["ses_idle"];
    assert_eq!(session.status, SessionStatus::Idle);
    assert_eq!(session.last_turn_ms, last_turn);
    let live = &lock(&shared.inner).state.sessions["ses_idle"];
    assert_eq!(live.last_turn_ms, last_turn);
}

#[test]
fn a_failed_send_while_busy_does_not_look_delivered() {
    let shared = test_shared();
    let dir = temp_cwd();
    let busy = MockCtl::default();
    busy.fail_send
        .store(true, std::sync::atomic::Ordering::SeqCst);
    add_session(
        &shared,
        "ses_busy",
        "busy",
        SessionStatus::Busy,
        busy.as_ctl(),
        &dir,
    );
    let failed = MockCtl::default();
    add_session(
        &shared,
        "ses_failed",
        "failed",
        SessionStatus::Failed,
        failed.as_ctl(),
        &dir,
    );

    assert!(
        crate::handlers::session::send_prompt(&shared, "ses_busy", "go on", &[], None).is_err()
    );
    crate::handlers::session::send_prompt(&shared, "ses_failed", "retry", &[], None).unwrap();
    let inner = lock(&shared.inner);
    assert!(inner.state.pending_prompts.is_empty(), "nothing left dim");
    let lines: Vec<&String> = inner.state.transcripts["ses_busy"].iter().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], "❯ go on");
    assert!(lines[1].starts_with("⚠ "), "{lines:?}");
    // No turn to wait for: the prompt is shown at once, not held until a later echo.
    let lines: Vec<&String> = inner.state.transcripts["ses_failed"].iter().collect();
    assert_eq!(lines, ["❯ retry"]);
}

#[test]
fn handle_send_now_pending_none_pty_and_unknown() {
    let dir = temp_cwd();
    let shared = test_shared();
    let (tx, rx) = client_channel(None);

    let busy = MockCtl::default();
    add_session(
        &shared,
        "ses_busy",
        "busy",
        SessionStatus::Busy,
        busy.as_ctl(),
        &dir,
    );
    let idle = MockCtl::default();
    add_session(
        &shared,
        "ses_idle",
        "idle",
        SessionStatus::Idle,
        idle.as_ctl(),
        &dir,
    );
    let pty = MockCtl::default();
    add_session(
        &shared,
        "ses_pty",
        "pty",
        SessionStatus::Busy,
        pty.as_ctl(),
        &dir,
    );
    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses_pty") {
        s.transport = "pty".into();
    }

    // 1. Unknown session -> error
    shared.handle(
        &tx,
        Request::SendNow {
            session: "ses_missing".into(),
        },
    );
    assert!(matches!(rx.try_iter().next(), Some(Frame::Error { .. })));

    // 2. PTY session -> error, no interrupt
    shared.handle(
        &tx,
        Request::SendNow {
            session: "ses_pty".into(),
        },
    );
    assert!(matches!(rx.try_iter().next(), Some(Frame::Error { .. })));
    assert_eq!(pty.send_now_count(), 0);
    assert_eq!(pty.cancel_count(), 0);

    // 3. No pending prompt -> ok hint, no interrupt
    shared.handle(
        &tx,
        Request::SendNow {
            session: "ses_idle".into(),
        },
    );
    assert!(matches!(
        rx.try_iter().next(),
        Some(Frame::Ok { note: Some(_) })
    ));
    assert_eq!(idle.send_now_count(), 0);
    assert_eq!(idle.cancel_count(), 0);

    // 4. Busy session with pending prompt -> calls send_now()
    crate::handlers::session::send_prompt(&shared, "ses_busy", "follow up", &[], None).unwrap();
    shared.handle(
        &tx,
        Request::SendNow {
            session: "ses_busy".into(),
        },
    );
    assert!(matches!(
        rx.try_iter().next(),
        Some(Frame::Ok { note: Some(_) })
    ));
    assert_eq!(busy.send_now_count(), 1);
}

/// Clients get the config's project lists, and an event only when the lists change.
#[test]
fn project_lists_are_published_from_the_config_when_they_change() {
    let shared = test_shared();
    let path = temp_cwd().join("config.toml");
    std::fs::write(
        &path,
        "[tui]\nprojects = [\"/w/a\"]\nhidden_projects = [\"/w/b\"]\n",
    )
    .unwrap();
    shared.publish_project_lists(&path);
    let state = shared.snapshot();
    assert_eq!(state.registered_projects, ["/w/a"]);
    assert_eq!(state.hidden_projects, ["/w/b"]);

    shared.publish_project_lists(&path);
    assert_eq!(shared.snapshot().seq, state.seq);

    config::Config::remember_tui_project(&path, "/w/b", true).unwrap();
    shared.publish_project_lists(&path);
    let state = shared.snapshot();
    assert_eq!(state.registered_projects, ["/w/a", "/w/b"]);
    assert!(state.hidden_projects.is_empty());

    // While the config is broken the last lists stay.
    for broken in ["[tui]\nprojects = [", "[tui]\nprojects = 1\n"] {
        std::fs::write(&path, broken).unwrap();
        shared.publish_project_lists(&path);
        assert_eq!(shared.snapshot().seq, state.seq);
    }
    shared.publish_project_lists(&temp_cwd());
    assert_eq!(shared.snapshot().seq, state.seq);

    // A missing config has no lists.
    shared.publish_project_lists(Path::new("/nonexistent/config.toml"));
    assert!(shared.snapshot().registered_projects.is_empty());
}

#[test]
fn t223_relaunch_cost_base_preserves_acp_and_claude_skips_codex() {
    let prior = Cost {
        usd: 1.5,
        input_tokens: 8_400_000,
        output_tokens: 120_000,
        cache_write_tokens: 50_000,
        cache_read_tokens: 7_000_000,
        pending_tokens: 999,
        ..Default::default()
    };

    for kind in [
        ertangle_core::AgentKind::ClaudeCode,
        ertangle_core::AgentKind::Antigravity,
        ertangle_core::AgentKind::Copilot,
        ertangle_core::AgentKind::OpenCode,
        ertangle_core::AgentKind::Custom("aider".into()),
    ] {
        let base = handlers::session::relaunch_cost_base(&kind, prior);
        assert_eq!(base.input_tokens, prior.input_tokens, "{kind:?}");
        assert_eq!(base.output_tokens, prior.output_tokens, "{kind:?}");
        assert_eq!(
            base.cache_write_tokens, prior.cache_write_tokens,
            "{kind:?}"
        );
        assert_eq!(base.cache_read_tokens, prior.cache_read_tokens, "{kind:?}");
        assert!((base.usd - prior.usd).abs() < 1e-9, "{kind:?}");
        assert_eq!(
            base.pending_tokens, 0,
            "stale pending_tokens must be cleared"
        );

        // New process starts at 0 and reports 166k input on its first turn.
        let mut new_proc = Cost {
            usd: 0.25,
            input_tokens: 166_000,
            output_tokens: 3_000,
            cache_write_tokens: 10_000,
            cache_read_tokens: 100_000,
            pending_tokens: 0,
            ..Default::default()
        };
        new_proc.accumulate(base);
        assert_eq!(new_proc.input_tokens, 8_566_000, "{kind:?}");
        assert_eq!(new_proc.output_tokens, 123_000, "{kind:?}");
        assert!((new_proc.usd - 1.75).abs() < 1e-9, "{kind:?}");
    }

    // Codex reports thread-cumulative totals across resume, so base must be 0 to avoid double counting.
    let codex_base = handlers::session::relaunch_cost_base(&ertangle_core::AgentKind::Codex, prior);
    assert_eq!(codex_base, Cost::default());
    let mut codex_resumed = Cost {
        usd: 0.0,
        input_tokens: 8_566_000,
        output_tokens: 123_000,
        cache_write_tokens: 0,
        cache_read_tokens: 7_100_000,
        pending_tokens: 0,
        ..Default::default()
    };
    codex_resumed.accumulate(codex_base);
    assert_eq!(codex_resumed.input_tokens, 8_566_000);
    assert_eq!(codex_resumed.output_tokens, 123_000);
}

#[test]
fn task_assignment_warns_only_when_assignee_context_reaches_threshold() {
    let shared = test_shared();
    let dir = temp_cwd();
    let coord = MockCtl::default();
    add_session(
        &shared,
        "ses_coord",
        "coord",
        SessionStatus::Busy,
        coord.as_ctl(),
        &dir,
    );

    let set_context = |sid: &str, used: Option<u64>| {
        let mut inner = lock(&shared.inner);
        if let Some(s) = inner.state.sessions.get_mut(sid) {
            s.context = used.map(|u| ertangle_core::ContextUsage {
                used: u,
                window: Some(1_000_000),
            });
        }
    };

    let w_large = MockCtl::default();
    add_session(
        &shared,
        "ses_large",
        "w-large",
        SessionStatus::Idle,
        w_large.as_ctl(),
        &dir,
    );
    set_context("ses_large", Some(212_000));

    let w_edge = MockCtl::default();
    add_session(
        &shared,
        "ses_edge",
        "w-edge",
        SessionStatus::Idle,
        w_edge.as_ctl(),
        &dir,
    );
    set_context(
        "ses_edge",
        Some(crate::handlers::task::LARGE_CONTEXT_ASSIGN_THRESHOLD),
    );

    let w_small = MockCtl::default();
    add_session(
        &shared,
        "ses_small",
        "w-small",
        SessionStatus::Idle,
        w_small.as_ctl(),
        &dir,
    );
    set_context("ses_small", Some(99_999));

    let w_unknown = MockCtl::default();
    add_session(
        &shared,
        "ses_unknown",
        "w-unknown",
        SessionStatus::Idle,
        w_unknown.as_ctl(),
        &dir,
    );

    let create_for = |assignee: &str| -> String {
        let (tx, mut rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::TaskCreate {
                title: format!("task for {assignee}"),
                detail: String::new(),
                assignee: Some(assignee.to_string()),
                created_by: Some("ses_coord".to_string()),
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
        let Frame::Ok { note: Some(note) } = rx.next().expect("TaskCreate reply") else {
            panic!("expected Ok note");
        };
        note
    };

    let large_note = create_for("ses_large");
    assert!(
        large_note.contains("assignee context is 212k tokens"),
        "{large_note}"
    );
    assert_eq!(w_large.inputs().len(), 1, "task must still be assigned");

    let edge_note = create_for("ses_edge");
    assert!(
        edge_note.contains("assignee context is 100k tokens"),
        "{edge_note}"
    );
    assert_eq!(w_edge.inputs().len(), 1, "task must still be assigned");

    let small_note = create_for("ses_small");
    assert!(!small_note.contains("assignee context"), "{small_note}");
    assert_eq!(w_small.inputs().len(), 1);

    let unknown_note = create_for("ses_unknown");
    assert!(!unknown_note.contains("assignee context"), "{unknown_note}");
    assert_eq!(w_unknown.inputs().len(), 1);

    // TaskUpdate reassignment checks the same threshold and omits below/unknown.
    let (_frame, tid) = create_task(&shared, "reassignable", None, &[]);
    let tid = tid.expect("task id");
    let update_assignee = |assignee: &str| -> String {
        let (tx, mut rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::TaskUpdate {
                id: tid.clone(),
                status: None,
                assignee: Some(assignee.to_string()),
                detail: None,
                amend: None,
                ack_amendments: Vec::new(),
                actor: Some("ses_coord".to_string()),
            },
        );
        let Frame::Ok { note: Some(note) } = rx.next().expect("TaskUpdate reply") else {
            panic!("expected Ok note");
        };
        note
    };

    let note = update_assignee("ses_small");
    assert!(!note.contains("assignee context"), "{note}");
    assert_eq!(w_small.inputs().len(), 2);

    let note = update_assignee("ses_large");
    assert!(note.contains("assignee context is 212k tokens"), "{note}");
    assert_eq!(w_large.inputs().len(), 2);

    // Humans and self-assigned tasks get no note, however large the context is.
    for creator in ["human", "ses_large"] {
        let (tx, mut rx) = client_channel(None);
        shared.handle(
            &tx,
            Request::TaskCreate {
                title: format!("task by {creator}"),
                detail: String::new(),
                assignee: Some("ses_large".into()),
                created_by: Some(creator.into()),
                depends_on: vec![],
                project_root: None,
                contract: None,
            },
        );
        let reply = format!("{:?}", rx.next().expect("TaskCreate reply"));
        assert!(!reply.contains("assignee context"), "{creator}: {reply}");
    }
}

/// An idle session with the generated label, and its mock.
fn untitled_session(shared: &Arc<Shared>, id: &str) -> MockCtl {
    let ctl = MockCtl::default();
    let label = ertangle_core::default_label(&Role::Worker, id);
    add_session(
        shared,
        id,
        &label,
        SessionStatus::Idle,
        ctl.as_ctl(),
        &temp_cwd(),
    );
    ctl
}

fn type_prompt(shared: &Arc<Shared>, session: &str, text: &str) {
    let frame = request(
        shared,
        Request::Prompt {
            session: session.into(),
            text: text.into(),
            attachments: Vec::new(),
            queue: false,
        },
    );
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
}

fn title_of(shared: &Arc<Shared>, id: &str) -> Option<String> {
    lock(&shared.inner).state.sessions[id].title.clone()
}

#[test]
fn the_first_meaningful_prompt_titles_an_unnamed_session() {
    let shared = test_shared();
    let ctl = untitled_session(&shared, "ses_t1a2");
    for trivial in ["ok", "/compact now please", "continue"] {
        type_prompt(&shared, "ses_t1a2", trivial);
    }
    assert_eq!(title_of(&shared, "ses_t1a2"), None);

    type_prompt(&shared, "ses_t1a2", "**Fix** the login flow\nmore detail");
    assert_eq!(
        title_of(&shared, "ses_t1a2").as_deref(),
        Some("Fix the login flow")
    );
    type_prompt(&shared, "ses_t1a2", "and now something else entirely");
    assert_eq!(
        ctl.title_requests.lock().unwrap().as_slice(),
        ["**Fix** the login flow\nmore detail"]
    );

    // The agent's answer replaces the first line, and the label still addresses the session.
    let event = shared.agent_title("ses_t1a2", "登入流程修正").unwrap();
    shared.emit(event);
    assert_eq!(
        title_of(&shared, "ses_t1a2").as_deref(),
        Some("登入流程修正")
    );
    assert_eq!(shared.resolve_session("worker/t1a2"), "ses_t1a2");

    shared.emit(Event::SessionCleared {
        session: "ses_t1a2".into(),
    });
    assert_eq!(title_of(&shared, "ses_t1a2"), None);
}

#[test]
fn a_named_session_gets_no_title_not_even_a_late_one() {
    let shared = test_shared();
    let ctl = untitled_session(&shared, "ses_t2a2");
    shared.emit(Event::SessionLabel {
        session: "ses_t2a2".into(),
        label: "backend".into(),
    });
    type_prompt(&shared, "ses_t2a2", "fix the login flow");
    assert_eq!(title_of(&shared, "ses_t2a2"), None);
    assert!(ctl.title_requests.lock().unwrap().is_empty());
    assert!(shared.agent_title("ses_t2a2", "Late answer").is_none());
}

#[test]
fn a_suggestion_is_kept_for_an_idle_top_level_session_only() {
    let shared = test_shared();
    untitled_session(&shared, "ses_s1a2");
    shared.emit(Event::SessionStatus {
        session: "ses_s1a2".into(),
        status: SessionStatus::Idle,
    });
    assert!(shared.agent_suggestion("ses_s1a2", " \n ").is_none());
    assert!(shared.agent_suggestion("ses_missing", "run it").is_none());
    let event = shared
        .agent_suggestion("ses_s1a2", "run\nit")
        .expect("suggestion for an idle session");
    assert!(
        matches!(&event, Event::PromptSuggestion { text: Some(t), .. } if t == "run it"),
        "{event:?}"
    );

    shared.emit(Event::SessionStatus {
        session: "ses_s1a2".into(),
        status: SessionStatus::Busy,
    });
    assert!(shared.agent_suggestion("ses_s1a2", "late").is_none());

    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses_s1a2") {
        s.status = SessionStatus::Idle;
        s.parent = Some("ses_boss".into());
    }
    assert!(shared.agent_suggestion("ses_s1a2", "run it").is_none());

    if let Some(s) = lock(&shared.inner).state.sessions.get_mut("ses_s1a2") {
        s.parent = None;
        s.remote_parent = Some(ertangle_core::RemoteParent {
            host: "laptop".into(),
            session: "ses_boss".into(),
            label: "coordinator/boss".into(),
            project: "/work".into(),
        });
    }
    assert!(shared.agent_suggestion("ses_s1a2", "run it").is_none());
}

#[test]
fn a_prompt_from_the_bus_gives_no_title() {
    let shared = test_shared();
    untitled_session(&shared, "ses_t3a2");
    crate::handlers::session::send_prompt(
        &shared,
        "ses_t3a2",
        "please review the branch",
        &[],
        Some("ses_other"),
    )
    .unwrap();
    assert_eq!(title_of(&shared, "ses_t3a2"), None);
}

#[test]
fn a_scratch_title_is_not_logged() {
    let (sh, _) = scratch_shared(|_| {});
    assert!(matches!(spawn_scratch(&sh), Frame::Ok { .. }));
    let s = scratch_session(&sh);
    let event = Event::SessionTitle {
        session: s.id.clone(),
        title: "secret".into(),
    };
    sh.emit(event.clone());
    let inner = sh.inner.lock().unwrap();
    assert!(crate::scratch::is_scratch_content(&inner.state, &event));
    let logged = crate::scratch::loggable(&inner.state);
    assert_eq!(logged.sessions[&s.id].title, None);
}
