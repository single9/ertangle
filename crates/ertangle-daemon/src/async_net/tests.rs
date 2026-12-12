use std::io::{Read, Write};
use std::time::{Duration, Instant};

use super::*;
use crate::noise::{self, derive_psk};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn fast() -> Timing {
    Timing {
        connect: Duration::from_millis(500),
        handshake: Duration::from_secs(2),
        write: Duration::from_millis(500),
        request: Duration::from_millis(800),
        heartbeat_interval: Duration::from_millis(150),
        heartbeat_timeout: Duration::from_millis(300),
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_millis(200),
    }
}

struct Pair {
    a: Arc<StaticKey>,
    b: Arc<StaticKey>,
    psk: Psk,
}

impl Pair {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Ok(Self {
            a: Arc::new(StaticKey::generate()?),
            b: Arc::new(StaticKey::generate()?),
            psk: derive_psk("pairing-token")?,
        })
    }

    /// Credentials as seen by the dialing host `a` (pins `b`).
    fn dial_auth(&self) -> LinkAuth {
        LinkAuth {
            local: Arc::clone(&self.a),
            remote_public: *self.b.public(),
            psk: self.psk.clone(),
        }
    }

    /// Credentials as seen by the listening host `b` (pins `a`).
    fn listen_auth(&self) -> LinkAuth {
        LinkAuth {
            local: Arc::clone(&self.b),
            remote_public: *self.a.public(),
            psk: self.psk.clone(),
        }
    }
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn read_all(s: &mut StreamHandle, want: usize) -> Result<Vec<u8>, NetError> {
    let mut got = Vec::new();
    while got.len() < want {
        match s.read(Duration::from_secs(5))? {
            Some(chunk) => got.extend(chunk),
            None => break,
        }
    }
    Ok(got)
}

#[test]
fn stream_carries_more_than_one_window_both_ways() -> TestResult {
    let pair = Pair::new()?;
    let rt = NetRuntime::start()?;
    let listener = rt.listen("127.0.0.1:0", pair.listen_auth(), fast())?;
    let dial = rt.dial(listener.local_addr().to_string(), pair.dial_auth(), fast());
    let server = listener.accept(Duration::from_secs(5))?;

    let mut c = dial.open_stream()?;
    let mut s = server.accept_stream(Duration::from_secs(5))?;
    assert_eq!(c.id() % 2, 1);

    // 1 MiB is 16 windows: it cannot pass without credit being returned.
    let data = payload(1 << 20);
    let echo = std::thread::spawn(move || -> Result<(), NetError> {
        let got = read_all(&mut s, 1 << 20)?;
        s.write(&got)?;
        s.close();
        Ok(())
    });
    let sender = payload(1 << 20);
    let mut c_w = dial.open_stream()?; // a second, independent stream shares the link
    c_w.write(b"side")?;
    c.write(&sender)?;
    let back = read_all(&mut c, data.len())?;
    assert_eq!(back, data);
    assert!(matches!(echo.join(), Ok(Ok(()))));
    assert_eq!(c.read(Duration::from_secs(5))?, None);
    Ok(())
}

#[test]
fn write_to_a_peer_that_never_reads_times_out() -> TestResult {
    let pair = Pair::new()?;
    let rt = NetRuntime::start()?;
    let listener = rt.listen("127.0.0.1:0", pair.listen_auth(), fast())?;
    let dial = rt.dial(listener.local_addr().to_string(), pair.dial_auth(), fast());
    let server = listener.accept(Duration::from_secs(5))?;
    let mut c = dial.open_stream()?;
    let _s = server.accept_stream(Duration::from_secs(5))?;
    let start = Instant::now();
    let res = c.write(&vec![7u8; 4 * wire::INITIAL_WINDOW as usize]);
    assert_eq!(res, Err(NetError::Timeout));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(
        c.write(b"x"),
        Err(NetError::Closed),
        "a timed-out stream is dead"
    );
    Ok(())
}

#[test]
fn dial_reconnects_after_the_peer_drops() -> TestResult {
    let pair = Pair::new()?;
    let rt = NetRuntime::start()?;
    let listener = rt.listen("127.0.0.1:0", pair.listen_auth(), fast())?;
    let dial = rt.dial(listener.local_addr().to_string(), pair.dial_auth(), fast());
    let first = listener.accept(Duration::from_secs(5))?;
    assert!(wait_for(|| dial.is_up()));
    let mut c = dial.open_stream()?;
    drop(first); // closes the accepted side
    assert!(
        wait_for(|| dial.connects() >= 2 && dial.is_up()),
        "no reconnect"
    );
    assert_eq!(
        c.write(b"late"),
        Err(NetError::LinkDown).or(Err(NetError::Closed))
    );
    let second = listener.accept(Duration::from_secs(5))?;
    let mut c2 = dial.open_stream()?;
    let mut s2 = second.accept_stream(Duration::from_secs(5))?;
    c2.write(b"hello")?;
    assert_eq!(read_all(&mut s2, 5)?, b"hello");
    Ok(())
}

#[test]
fn offline_peer_fails_fast_and_recovers_when_it_appears() -> TestResult {
    let pair = Pair::new()?;
    let probe = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = probe.local_addr()?.to_string();
    drop(probe);
    let rt = NetRuntime::start()?;
    let dial = rt.dial(addr.clone(), pair.dial_auth(), fast());
    let start = Instant::now();
    assert!(dial.open_stream().is_err());
    assert!(start.elapsed() < Duration::from_secs(2), "must not hang");
    assert!(!dial.is_up());
    let listener = rt.listen(&addr, pair.listen_auth(), fast())?;
    assert!(wait_for(|| dial.is_up()), "dial never connected");
    let _link = listener.accept(Duration::from_secs(5))?;
    Ok(())
}

#[test]
fn a_peer_with_the_wrong_key_is_never_linked() -> TestResult {
    let pair = Pair::new()?;
    let stranger = StaticKey::generate()?;
    let rt = NetRuntime::start()?;
    let mut auth = pair.listen_auth();
    auth.remote_public = *stranger.public();
    let listener = rt.listen("127.0.0.1:0", auth, fast())?;
    let dial = rt.dial(listener.local_addr().to_string(), pair.dial_auth(), fast());
    assert!(listener.accept(Duration::from_millis(600)).is_err());
    assert!(!dial.is_up());
    Ok(())
}

/// The async initiator speaks the same wire format as the blocking `noise::accept`, and a
/// responder that goes silent is declared dead by the heartbeat.
#[test]
fn async_dialer_interoperates_with_the_blocking_responder_and_notices_silence() -> TestResult {
    let pair = Pair::new()?;
    let tcp_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = tcp_listener.local_addr()?.to_string();
    let (b, a_pub, psk) = (Arc::clone(&pair.b), *pair.a.public(), pair.psk.clone());
    let server = std::thread::spawn(move || -> Result<Vec<u8>, String> {
        let (tcp, _) = tcp_listener.accept().map_err(|e| e.to_string())?;
        let (mut stream, pattern, ()) = noise::accept(
            tcp,
            &b,
            |remote| {
                if *remote == a_pub {
                    Ok((psk, ()))
                } else {
                    Err("unknown_key")
                }
            },
            Vec::new,
        )
        .map_err(|e| e.to_string())?;
        assert_eq!(pattern, noise::Pattern::IkPsk2);
        // The dialer opens stream 1: type 1 + id, the first record it sends.
        let mut open = [0u8; 5];
        stream.read_exact(&mut open).map_err(|e| e.to_string())?;
        // Answer with data on that stream, then go silent.
        let mut data = vec![2u8, 0, 0, 0, 1];
        data.extend_from_slice(b"pong");
        stream.write_all(&data).map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(1500));
        Ok(open.to_vec())
    });
    let rt = NetRuntime::start()?;
    let dial = rt.dial(addr, pair.dial_auth(), fast());
    assert!(wait_for(|| dial.is_up()));
    let mut c = dial.open_stream()?;
    assert_eq!(read_all(&mut c, 4)?, b"pong");
    assert!(
        wait_for(|| !dial.is_up()),
        "heartbeat should drop a silent peer"
    );
    assert_eq!(
        server.join().map_err(|_| "server panicked")??,
        vec![1, 0, 0, 0, 1]
    );
    Ok(())
}

#[test]
fn dropping_the_runtime_stops_its_thread() -> TestResult {
    let pair = Pair::new()?;
    let rt = NetRuntime::start()?;
    let listener = rt.listen("127.0.0.1:0", pair.listen_auth(), fast())?;
    let dial = rt.dial(listener.local_addr().to_string(), pair.dial_auth(), fast());
    assert!(wait_for(|| dial.is_up()));
    let start = Instant::now();
    drop(rt);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(dial.open_stream().err(), Some(NetError::Offline));
    Ok(())
}
