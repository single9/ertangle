//! End-to-end Noise transport tests: two paired daemons over loopback TCP.

use super::*;
use crate::client::dial;
use crate::noise::StaticKey;
use std::sync::Mutex;

fn public_key_of(sh: &Arc<Shared>) -> String {
    sh.noise_key().unwrap().public_base64()
}

fn edit_cfg(sh: &Arc<Shared>, f: impl FnOnce(&mut Config)) {
    f(sh.xhost.lock().unwrap().cfg_override.as_mut().unwrap());
}

fn receiver_addr(p: &XHostPair) -> String {
    p.sender.xhost_config().hosts["gpu"].addr.clone()
}

/// Asserts every accepted connection used `pattern` and was bound to `host`.
fn assert_noise(sh: &Arc<Shared>, pattern: &str, host: &str) {
    let ok = xaudits_op(sh, "noise_ok");
    assert!(!ok.is_empty(), "no Noise connection was accepted");
    for audit in ok {
        assert_eq!(
            (audit.target.as_str(), audit.host.as_str()),
            (pattern, host)
        );
    }
}

fn send_ok(p: &XHostPair) {
    let frame = xsend(&p.sender, "api@gpu", "peer", None);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
}

#[test]
fn ik_carries_messages_spawn_fetch_and_binary_bundles() {
    put_fake_agent_first_on_path("opencode");
    let env = setup_xhost_spawn_env();
    send_ok(&env.p);

    let rx = start_cross_spawn(&env, Some(PermissionPolicy::Auto));
    let frame = rx.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(matches!(frame, Frame::Ok { .. }), "spawn: {frame:?}");

    resume_roundtrip_in(&env);
    assert_noise(&env.p.receiver, "IKpsk2-link", "laptop");
}

#[test]
fn ik_fetch_and_merge() {
    let env = setup_xhost_spawn_env();
    fetch_diff_and_merge_in(&env);
    assert_noise(&env.p.receiver, "IKpsk2-link", "laptop");
}

/// Forwards one TCP hop, recording every byte in both directions.
fn tap(upstream: String) -> (String, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for down in listener.incoming().flatten() {
            let up = std::net::TcpStream::connect(&upstream).unwrap();
            for (mut from, mut to) in [
                (down.try_clone().unwrap(), up.try_clone().unwrap()),
                (up, down),
            ] {
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n @ 1..) = from.read(&mut buf) {
                        log.lock().unwrap().extend_from_slice(&buf[..n]);
                        if to.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    (addr, seen)
}

#[test]
fn captured_traffic_holds_neither_the_token_nor_request_text() {
    let p = xhost_pair(None, None);
    let (addr, seen) = tap(receiver_addr(&p));
    edit_cfg(&p.sender, |c| c.hosts.get_mut("gpu").unwrap().addr = addr);
    send_ok(&p);
    let bytes = seen.lock().unwrap().clone();
    assert!(bytes.starts_with(b"ERTNOISE"));
    // Named rather than printed: a failure message must not carry the token itself.
    for (what, secret) in [
        ("token", PEER_TOKEN),
        ("request kind", "bus_relay"),
        ("message text", "hello"),
        ("reply kind", "relay_ack"),
        ("field name", "\"op\""),
    ] {
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "{what} visible on the wire"
        );
    }
}

#[test]
fn bad_keys_and_tokens_are_refused_and_audited() {
    let stranger = StaticKey::generate().unwrap().public_base64();
    type Break = Box<dyn Fn(&XHostPair)>;
    let cases: Vec<(&str, Break)> = vec![
        (
            "unconfirmed",
            Box::new(|p| {
                let wrong = secret_file("wrong.token", "wrong").display().to_string();
                edit_cfg(&p.sender, |c| {
                    c.hosts.get_mut("gpu").unwrap().token_file = Some(wrong)
                })
            }),
        ),
        (
            "unknown_key",
            Box::new(move |p| {
                edit_cfg(&p.receiver, |c| {
                    c.hosts.get_mut("laptop").unwrap().public_key = Some(stranger.clone())
                })
            }),
        ),
        (
            "disabled",
            Box::new(|p| {
                edit_cfg(&p.receiver, |c| {
                    c.hosts.get_mut("laptop").unwrap().enabled = false
                })
            }),
        ),
        (
            // The sender pins a key that is not the receiver's.
            "bad_message",
            Box::new(|p| {
                let other = public_key_of(&p.sender);
                edit_cfg(&p.sender, |c| {
                    c.hosts.get_mut("gpu").unwrap().public_key = Some(other)
                })
            }),
        ),
    ];
    for (reason, sabotage) in cases {
        let p = xhost_pair(None, None);
        sabotage(&p);
        let frame = xsend(&p.sender, "api@gpu", "peer", None);
        assert!(matches!(frame, Frame::Error { .. }), "{reason}: {frame:?}");
        assert!(noise_failure_audited(&p, reason), "{reason} not audited");
        assert!(xaudits_op(&p.receiver, "noise_ok").is_empty(), "{reason}");
        assert!(xaudits_op(&p.receiver, "msg_recv").is_empty(), "{reason}");
    }
}

#[test]
fn a_disabled_host_is_named_in_the_audit_and_not_repeated() {
    let p = xhost_pair(None, None);
    edit_cfg(&p.receiver, |c| {
        c.hosts.get_mut("laptop").unwrap().enabled = false
    });
    xsend(&p.sender, "api@gpu", "peer", None);
    assert!(noise_failure_audited(&p, "disabled"));
    p.receiver.audit_noise_failure("disabled", Some("laptop"));
    let named = |host: &str| {
        xaudits_op(&p.receiver, "noise_failed")
            .iter()
            .filter(|a| a.host == host)
            .count()
    };
    assert_eq!(named("laptop"), 1);
    // Another reason or host is news, and unknown peers are never merged.
    p.receiver.audit_noise_failure("no_token", Some("laptop"));
    p.receiver.audit_noise_failure("disabled", Some("desktop"));
    p.receiver.audit_noise_failure("unknown_key", None);
    p.receiver.audit_noise_failure("unknown_key", None);
    assert_eq!((named("laptop"), named("desktop"), named("")), (2, 1, 2));
}

/// Dials the receiver with `token` over NN (no pinned keys) and asks for a snapshot.
fn snapshot_over_nn(p: &XHostPair, token: &str) -> Option<Frame> {
    let addr = receiver_addr(p);
    let dialed = dial(
        || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string()),
        Some(token),
        None,
        None,
    )
    .ok()?;
    let mut writer = dialed.try_clone().unwrap();
    let mut reader = BufReader::new(dialed);
    let hello = Request::Hello {
        client: "auth".into(),
        since: None,
        token: None,
        epoch: None,
        caps: Vec::new(),
    };
    for req in [hello, Request::Snapshot] {
        crate::send_request(&mut writer, &req).unwrap();
    }
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    Some(decode_line(line.trim()).unwrap())
}

#[test]
fn the_shared_token_is_a_client_login_never_a_host_identity() {
    let p = xhost_pair(None, None);
    // A TUI client logs in with the shared token and is nobody's host.
    assert!(matches!(
        snapshot_over_nn(&p, "tok"),
        Some(Frame::Snapshot { .. })
    ));
    assert_eq!(xaudits_op(&p.receiver, "noise_ok")[0].host, "");

    // A paired host's own token opens nothing without its pinned key.
    assert!(snapshot_over_nn(&p, PEER_TOKEN).is_none());
    assert!(noise_failure_audited(&p, "unknown_token"));
    assert!(snapshot_over_nn(&p, "wrong").is_none());
}

#[test]
fn plaintext_is_always_refused() {
    let p = xhost_pair(None, None);
    let mut plain = std::net::TcpStream::connect(receiver_addr(&p)).unwrap();
    plain
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let hello = Request::Hello {
        client: crate::xhost::RELAY_CLIENT.into(),
        since: None,
        token: Some("tok".into()),
        epoch: None,
        caps: Vec::new(),
    };
    plain
        .write_all(encode_line(&hello).unwrap().as_bytes())
        .unwrap();
    let mut line = String::new();
    BufReader::new(plain.try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(
        matches!(decode_line::<Frame>(line.trim()), Ok(Frame::Error { .. })),
        "{line}"
    );
    send_ok(&p);

    let mut junk = std::net::TcpStream::connect(receiver_addr(&p)).unwrap();
    junk.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    junk.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    // A reset is as good as EOF: either way nothing was sent back.
    assert!(matches!(junk.read(&mut [0u8; 16]), Ok(0) | Err(_)));
}

#[test]
fn a_host_without_a_pinned_key_is_not_paired() {
    let p = xhost_pair(None, None);
    edit_cfg(&p.sender, |c| {
        c.hosts.get_mut("gpu").unwrap().public_key = None
    });
    let err = err_text(xsend(&p.sender, "api@gpu", "peer", None));
    assert!(err.contains("xhost pair"), "{err}");
    assert!(xaudits_op(&p.receiver, "noise_ok").is_empty());
}

#[test]
fn pairing_pins_both_static_keys() {
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    let (ok, message) = pake_submit(&env, &pair_id, &code);
    assert!(ok, "{message}");
    assert_eq!(
        Config::load_file(&env.a_cfg).hosts["gpu"].public_key,
        Some(public_key_of(&env.b))
    );
    assert_eq!(
        Config::load_file(&env.b_cfg).hosts["laptop"].public_key,
        Some(public_key_of(&env.a))
    );
}

#[test]
fn pairing_fails_when_a_static_key_is_swapped_in_transit() {
    // `true`: B's key in the challenge; `false`: A's key in the confirmation.
    for swap_challenge in [true, false] {
        let env = pake_env("");
        let forged = StaticKey::generate().unwrap().public_base64();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mitm = listener.local_addr().unwrap().to_string();
        let upstream = env.addr.clone();
        std::thread::spawn(move || {
            let (down, _) = listener.accept().unwrap();
            let up = std::net::TcpStream::connect(upstream).unwrap();
            let mut from_a = BufReader::new(down.try_clone().unwrap());
            let mut from_b = BufReader::new(up.try_clone().unwrap());
            let (mut to_a, mut to_b) = (down, up);
            // Two request/reply rounds: init and confirm.
            for _ in 0..2 {
                for (from, to, swap) in [
                    (&mut from_a, &mut to_b, !swap_challenge),
                    (&mut from_b, &mut to_a, swap_challenge),
                ] {
                    let mut line = String::new();
                    if from.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut value: serde_json::Value = serde_json::from_str(&line).unwrap();
                    if swap && value.get("public_key").is_some() {
                        value["public_key"] = forged.clone().into();
                    }
                    let _ = to.write_all(format!("{value}\n").as_bytes());
                }
            }
        });
        let pair_id = match pake_local(&env.a, None, None, Some(&mitm)) {
            Frame::XHostPair {
                ok: true,
                pair_id: Some(id),
                ..
            } => id,
            other => panic!("expected begin reply, got {other:?}"),
        };
        let code = pake_code(&env);
        match pake_local(&env.a, Some(&pair_id), Some(&code), None) {
            Frame::XHostPair { ok, .. } => assert!(!ok),
            Frame::Error { .. } => {}
            other => panic!("expected failure, got {other:?}"),
        }
        assert_nothing_written(&env);
    }
}

/// Waits (up to 5 s) for the receiver to audit a `noise_failed` with `reason`. The
/// receiver audits on its own thread, often after the dialer has already given up.
fn noise_failure_audited(p: &XHostPair, reason: &str) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let found = xaudits_op(&p.receiver, "noise_failed")
            .iter()
            .any(|a| a.reason.as_deref() == Some(reason));
        if found || std::time::Instant::now() >= deadline {
            return found;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
