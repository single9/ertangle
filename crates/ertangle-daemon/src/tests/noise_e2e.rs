//! End-to-end Noise transport tests (T163): two daemons over loopback TCP.

use super::*;
use crate::client::{dial, Transport};
use crate::config::CrossHostPeerCfg;
use crate::noise::{Pattern, StaticKey};
use std::sync::Mutex;

const PEER_TOKEN: &str = "peer-secret-token";

fn public_key_of(sh: &Arc<Shared>) -> String {
    sh.noise_key().unwrap().public_base64()
}

fn edit_cfg(sh: &Arc<Shared>, f: impl FnOnce(&mut Config)) {
    f(sh.xhost.lock().unwrap().cfg_override.as_mut().unwrap());
}

/// Gives the pair a per-host token as pairing would; with `keys`, both static keys are pinned.
fn pair_hosts(p: &XHostPair, keys: bool) {
    let (a, b) = (public_key_of(&p.sender), public_key_of(&p.receiver));
    edit_cfg(&p.receiver, |c| {
        c.cross_host.peers.insert(
            "laptop".into(),
            CrossHostPeerCfg {
                token: Some(PEER_TOKEN.into()),
                trusted: true,
                public_key: keys.then_some(a),
                ..Default::default()
            },
        );
    });
    edit_cfg(&p.sender, |c| {
        let remote = c.remotes.get_mut("gpu").unwrap();
        remote.token_file = None;
        remote.token = Some(PEER_TOKEN.into());
        remote.public_key = keys.then_some(b);
    });
    // Anything pinned or edited later goes to temp files.
    for sh in [&p.sender, &p.receiver] {
        let mut rt = sh.xhost.lock().unwrap();
        if rt.config_path.is_none() {
            rt.config_path =
                Some(ertangle_test_support::temp_dir("ertangle-noise-cfg").join("config.toml"));
        }
    }
}

fn receiver_addr(p: &XHostPair) -> String {
    p.sender.xhost_config().remotes["gpu"].addr.clone()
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
    assert!(xaudits_op(sh, "plaintext_fallback").is_empty());
}

fn send_ok(p: &XHostPair) {
    let frame = xsend(&p.sender, "api@gpu", "peer", None);
    assert!(matches!(frame, Frame::Ok { .. }), "{frame:?}");
}

#[test]
fn ik_carries_messages_spawn_fetch_and_binary_bundles() {
    append_fake_agent_to_path("opencode");
    let env = setup_xhost_spawn_env(true, true);
    pair_hosts(&env.p, true);
    send_ok(&env.p);

    let rx = start_cross_spawn(&env, Some(PermissionPolicy::Auto));
    let frame = rx.rx.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(matches!(frame, Frame::Ok { .. }), "spawn: {frame:?}");

    resume_roundtrip_in(&env, false);
    assert_noise(&env.p.receiver, "IKpsk2", "laptop");
}

#[test]
fn ik_fetch_and_merge() {
    let env = setup_xhost_spawn_env(true, true);
    pair_hosts(&env.p, true);
    fetch_diff_and_merge_in(&env);
    assert_noise(&env.p.receiver, "IKpsk2", "laptop");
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
    for keys in [true, false] {
        let p = xhost_pair(true, None, None);
        pair_hosts(&p, keys);
        let (addr, seen) = tap(receiver_addr(&p));
        edit_cfg(&p.sender, |c| c.remotes.get_mut("gpu").unwrap().addr = addr);
        send_ok(&p);
        let bytes = seen.lock().unwrap().clone();
        assert!(bytes.starts_with(b"ERTNOISE"));
        for secret in [PEER_TOKEN, "bus_relay", "hello", "relay_ack", "\"op\""] {
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "{secret} visible on the wire"
            );
        }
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
                edit_cfg(&p.sender, |c| {
                    c.remotes.get_mut("gpu").unwrap().token = Some("wrong".into())
                })
            }),
        ),
        (
            "unknown_key",
            Box::new(move |p| {
                edit_cfg(&p.receiver, |c| {
                    c.cross_host.peers.get_mut("laptop").unwrap().public_key =
                        Some(stranger.clone())
                })
            }),
        ),
        (
            "revoked",
            Box::new(|p| {
                edit_cfg(&p.receiver, |c| {
                    c.cross_host.peers.get_mut("laptop").unwrap().revoked = true
                })
            }),
        ),
        (
            // The sender pins a key that is not the receiver's.
            "bad_message",
            Box::new(|p| {
                let other = public_key_of(&p.sender);
                edit_cfg(&p.sender, |c| {
                    c.remotes.get_mut("gpu").unwrap().public_key = Some(other)
                })
            }),
        ),
    ];
    for (reason, sabotage) in cases {
        let p = xhost_pair(true, None, None);
        pair_hosts(&p, true);
        sabotage(&p);
        let frame = xsend(&p.sender, "api@gpu", "peer", None);
        assert!(matches!(frame, Frame::Error { .. }), "{reason}: {frame:?}");
        let audited = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            xaudits_op(&p.receiver, "noise_failed")
                .iter()
                .any(|a| a.reason.as_deref() == Some(reason))
        });
        assert!(audited, "{reason} not audited");
        assert!(xaudits_op(&p.receiver, "noise_ok").is_empty(), "{reason}");
        assert!(xaudits_op(&p.receiver, "msg_recv").is_empty(), "{reason}");
    }
}

/// Dials the receiver with `token` and asks for a snapshot, which relay-only keys may not.
fn snapshot_over_nn(p: &XHostPair, token: &str) -> Frame {
    let addr = receiver_addr(p);
    let dialed = dial(
        || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string()),
        Some(token),
        None,
        None,
        true,
    )
    .unwrap();
    assert_eq!(dialed.transport, Transport::Noise(Pattern::NnPsk0));
    let mut writer = dialed.stream.try_clone().unwrap();
    let mut reader = BufReader::new(dialed.stream);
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
    decode_line(line.trim()).unwrap()
}

#[test]
fn nn_token_decides_the_identity_and_access() {
    let p = xhost_pair(true, None, None);
    pair_hosts(&p, false);
    assert!(matches!(
        snapshot_over_nn(&p, "tok"),
        Frame::Snapshot { .. }
    ));
    assert_eq!(xaudits_op(&p.receiver, "noise_ok")[0].host, "");

    let relay_only = snapshot_over_nn(&p, PEER_TOKEN);
    assert!(matches!(relay_only, Frame::Error { .. }), "{relay_only:?}");
    assert_eq!(xaudits_op(&p.receiver, "noise_ok")[1].host, "laptop");

    edit_cfg(&p.receiver, |c| {
        c.cross_host.peers.get_mut("laptop").unwrap().full_control = true
    });
    assert!(matches!(
        snapshot_over_nn(&p, PEER_TOKEN),
        Frame::Snapshot { .. }
    ));

    let addr = receiver_addr(&p);
    let refused = dial(
        || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string()),
        Some("wrong"),
        None,
        None,
        false,
    );
    assert!(refused.is_err(), "no plaintext fallback for a bad token");
    assert!(xaudits_op(&p.receiver, "noise_failed")
        .iter()
        .any(|a| a.reason.as_deref() == Some("unknown_token")));
}

#[test]
fn pinned_peer_token_alone_is_refused_over_nn() {
    let p = xhost_pair(true, None, None);
    pair_hosts(&p, true);
    let addr = receiver_addr(&p);
    let refused = dial(
        || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string()),
        Some(PEER_TOKEN),
        None,
        None,
        false,
    );
    assert!(
        refused.is_err(),
        "a pinned peer must not authenticate by token alone"
    );
    // The receiver audits the failed handshake on its own thread, possibly after
    // the dialer has already given up.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let refused_audited = || {
        xaudits_op(&p.receiver, "noise_failed")
            .iter()
            .any(|a| a.reason.as_deref() == Some("unknown_token"))
    };
    while !refused_audited() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(refused_audited());
    assert!(xaudits_op(&p.receiver, "noise_ok").is_empty());
}

#[test]
fn pinned_peer_token_alone_is_refused_over_plaintext_too() {
    let p = xhost_pair(true, None, None);
    pair_hosts(&p, true);
    edit_cfg(&p.receiver, |c| c.remote.require_encryption = false);
    assert!(matches!(
        p.receiver.authenticate_hello(Some(PEER_TOKEN)),
        crate::AuthResult::Rejected { revoked_host: None }
    ));
}

#[test]
fn plaintext_is_accepted_only_while_encryption_is_optional() {
    let p = xhost_pair(true, None, None);
    let mut by_default = RawRelay::connect(&p, &[]);
    assert!(matches!(by_default.next(), Some(Frame::Error { .. })));
    assert!(by_default.next().is_none());

    edit_cfg(&p.receiver, |c| c.remote.require_encryption = false);
    let mut legacy = RawRelay::connect(&p, &[]);
    legacy.send(&Request::RelayPing { req_id: "a".into() });
    assert!(matches!(legacy.next(), Some(Frame::RelayAck { .. })));
    assert_eq!(xaudits_op(&p.receiver, "plaintext_fallback").len(), 1);

    edit_cfg(&p.receiver, |c| c.remote.require_encryption = true);
    let mut refused = RawRelay::connect(&p, &[]);
    assert!(matches!(refused.next(), Some(Frame::Error { .. })));
    assert!(refused.next().is_none());
    send_ok(&p);

    let mut junk = std::net::TcpStream::connect(receiver_addr(&p)).unwrap();
    junk.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    junk.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    // A reset is as good as EOF: either way nothing was sent back.
    assert!(matches!(junk.read(&mut [0u8; 16]), Ok(0) | Err(_)));
}

/// A daemon without Noise: every line it cannot parse gets a JSON error.
fn legacy_daemon() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut writer = stream.try_clone().unwrap();
                for line in BufReader::new(stream).split(b'\n') {
                    let Ok(_) = line else { break };
                    if writer.write_all(b"{\"ev\":\"error\"}\n").is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

#[test]
fn legacy_remote_gets_plaintext_only_when_allowed_and_unpinned() {
    let addr = legacy_daemon();
    let key = StaticKey::generate().unwrap();
    let connect = || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string());
    let allowed = dial(connect, Some("t"), None, None, false).unwrap();
    assert_eq!(allowed.transport, Transport::Fallback);
    assert!(dial(connect, Some("t"), None, None, true).is_err());
    assert!(dial(connect, Some("t"), Some(key.public()), Some(&key), false).is_err());
    assert!(dial(connect, None, None, None, true).is_err());
    let no_token = dial(connect, None, None, None, false).unwrap();
    assert_eq!(no_token.transport, Transport::Plaintext);
}

#[test]
fn pre_t163_peers_pin_keys_once_then_use_ik() {
    let p = xhost_pair(true, None, None);
    pair_hosts(&p, false);
    let (a, b) = (public_key_of(&p.sender), public_key_of(&p.receiver));
    send_ok(&p);
    assert_noise(&p.receiver, "NNpsk0", "laptop");
    assert_eq!(
        p.receiver.xhost_config().cross_host.peers["laptop"]
            .public_key
            .as_deref(),
        Some(a.as_str())
    );
    assert_eq!(
        p.sender.xhost_config().remotes["gpu"].public_key.as_deref(),
        Some(b.as_str())
    );
    assert_eq!(xaudits_op(&p.receiver, "key_pinned").len(), 1);

    p.sender.xhost.lock().unwrap().pool.clear();
    send_ok(&p);
    let ok = xaudits_op(&p.receiver, "noise_ok");
    assert_eq!(ok.last().unwrap().target, "IKpsk2");

    // Once the key is pinned, the token alone no longer opens a connection at all,
    // so whoever holds only the token cannot reach the key exchange to replace the key.
    let addr = receiver_addr(&p);
    let refused = dial(
        || std::net::TcpStream::connect(&addr).map_err(|e| e.to_string()),
        Some(PEER_TOKEN),
        None,
        None,
        true,
    );
    assert!(
        refused.is_err(),
        "pinned peer token alone must be refused over NN"
    );
    assert_eq!(
        p.receiver.xhost_config().cross_host.peers["laptop"]
            .public_key
            .as_deref(),
        Some(a.as_str())
    );
}

#[test]
fn pairing_pins_both_static_keys() {
    let env = pake_env("");
    let pair_id = pake_begin(&env);
    let code = pake_code(&env);
    let (ok, message) = pake_submit(&env, &pair_id, &code);
    assert!(ok, "{message}");
    assert_eq!(
        Config::load_file(&env.a_cfg).remotes["gpu"].public_key,
        Some(public_key_of(&env.b))
    );
    assert_eq!(
        Config::load_file(&env.b_cfg).cross_host.peers["laptop"].public_key,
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
