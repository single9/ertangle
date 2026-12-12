//! Stream purposes on a host link, the local-only proxy gate, and the proxy's close paths.

use super::*;
use crate::noise::Pattern;
use crate::server::serve_conn;
use crate::xhost_noise::{Identity, Session};
use std::io::{BufRead, BufReader, Write};

struct Peer(BufReader<UnixStream>);

impl Peer {
    fn new(stream: UnixStream) -> Self {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        Self(BufReader::new(stream))
    }

    fn send(&mut self, req: &Request) {
        let line = encode_line(req).unwrap();
        self.0.get_mut().write_all(line.as_bytes()).unwrap();
    }

    fn recv(&mut self) -> Option<Frame> {
        let mut line = String::new();
        let read = self.0.read_line(&mut line).unwrap();
        (read > 0).then(|| decode_line(line.trim()).unwrap())
    }

    fn error(&mut self) -> String {
        match self.recv() {
            Some(Frame::Error { message, .. }) => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }
}

fn serve(shared: &Arc<Shared>, noise: Option<Session>, require_auth: bool) -> Peer {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let shared = Arc::clone(shared);
    std::thread::spawn(move || {
        let reader = BufReader::new(ConnStream::Unix(theirs.try_clone().unwrap()));
        // The connection ends with the test.
        let _ = serve_conn(
            shared,
            ConnStream::Unix(theirs),
            reader,
            noise,
            require_auth,
        );
    });
    Peer::new(ours)
}

/// A daemon paired with the host `gpu`.
fn paired_shared() -> Arc<Shared> {
    let shared = test_shared();
    let mut cfg = Config::default();
    cfg.hosts.insert(
        "gpu".into(),
        crate::config::HostCfg {
            token_file: Some(secret_file("proxy.token", PEER_TOKEN).display().to_string()),
            ..Default::default()
        },
    );
    shared.xhost.lock().unwrap().cfg_override = Some(cfg);
    shared
}

fn link_session() -> Session {
    Session {
        identity: Identity::Peer("gpu".into()),
        pattern: Pattern::IkLink,
    }
}

fn hello() -> Request {
    Request::Hello {
        client: "auth".into(),
        since: None,
        token: None,
        epoch: None,
        caps: Vec::new(),
    }
}

fn proxy(host: &str) -> Request {
    Request::ProxyHost { host: host.into() }
}

#[test]
fn a_local_client_learns_at_once_that_a_host_is_unknown() {
    let shared = test_shared();
    let mut client = serve(&shared, None, false);
    client.send(&hello());
    client.send(&proxy("nobody"));
    assert!(client.error().contains("nobody"));
    // The connection stays usable.
    client.send(&Request::Snapshot);
    assert!(matches!(client.recv(), Some(Frame::Snapshot { .. })));
}

#[test]
fn proxying_is_refused_after_other_requests_and_to_remote_peers() {
    let shared = paired_shared();
    let mut used = serve(&shared, None, false);
    used.send(&Request::Snapshot);
    assert!(matches!(used.recv(), Some(Frame::Snapshot { .. })));
    used.send(&proxy("nobody"));
    let refusal = used.error();
    assert!(!refusal.contains("nobody"), "{refusal}");

    let mut link = serve(&shared, Some(link_session()), true);
    link.send(&Request::ClientStream);
    link.send(&hello());
    link.send(&proxy("nobody"));
    assert_eq!(link.error(), refusal);

    // Web and other callers of the dispatcher get the same answer.
    let (tx, rx) = client_channel(None);
    shared.handle(&tx, proxy("nobody"));
    assert!(matches!(rx.rx.try_recv(), Ok(Frame::Error { message, .. }) if message == refusal));
}

#[test]
fn a_link_stream_declaring_the_client_purpose_is_a_client_connection() {
    let shared = paired_shared();
    let mut link = serve(&shared, Some(link_session()), true);
    link.send(&Request::ClientStream);
    link.send(&hello());
    link.send(&Request::Snapshot);
    assert!(matches!(link.recv(), Some(Frame::Snapshot { .. })));
    let audits = xaudits_op(&shared, "client_stream");
    assert_eq!(audits.len(), 1);
    assert_eq!(
        (audits[0].host.as_str(), audits[0].target.as_str()),
        ("gpu", "direct")
    );
}

#[test]
fn the_client_purpose_is_refused_off_a_host_link() {
    let shared = test_shared();
    let mut local = serve(&shared, None, false);
    local.send(&Request::ClientStream);
    local.error();

    // Unauthenticated remote connections are closed like for any other request.
    let mut remote = serve(&shared, None, true);
    remote.send(&Request::ClientStream);
    remote.error();
    assert!(remote.recv().is_none());
    assert!(xaudits_op(&shared, "client_stream").is_empty());
}

#[test]
fn either_end_closing_ends_the_proxy() {
    for local_closes in [true, false] {
        let (client, local) = UnixStream::pair().unwrap();
        let (remote, server) = UnixStream::pair().unwrap();
        let pipe = std::thread::spawn(move || {
            crate::xhost_proxy::pipe(
                ConnStream::Unix(local),
                b"early\n",
                ConnStream::Unix(remote),
                "gpu",
            )
        });
        let (mut client, mut server) = (Peer::new(client), Peer::new(server));
        let mut line = String::new();
        server.0.read_line(&mut line).unwrap();
        assert_eq!(line, "early\n");
        if local_closes {
            drop(client);
            assert!(server.recv().is_none());
        } else {
            drop(server);
            assert!(client.recv().is_none());
        }
        pipe.join().unwrap().unwrap();
    }
}
