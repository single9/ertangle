use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::wire::{WINDOW_BULK, WINDOW_CONTROL};
use super::*;
use crate::noise::{self, derive_psk};
use crate::ConnStream;

type TestResult = Result<(), Box<dyn std::error::Error>>;

// Long on purpose: these bounds only end a broken run, and a loaded machine is slow.
const WAIT: Duration = Duration::from_secs(20);

fn fast() -> Timing {
    Timing {
        connect: Duration::from_secs(5),
        handshake: Duration::from_secs(5),
        write: Duration::from_secs(10),
        request: Duration::from_secs(10),
        heartbeat_interval: Duration::from_millis(150),
        // Generous: unoptimized crypto under a loaded test run takes hundreds of ms.
        heartbeat_timeout: Duration::from_secs(5),
        queue: 8,
    }
}

/// For the tests that are about a timeout firing: the heartbeat's or a stalled write's.
fn jumpy() -> Timing {
    Timing {
        write: Duration::from_millis(500),
        request: Duration::from_millis(800),
        heartbeat_timeout: Duration::from_millis(600),
        ..fast()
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

    /// Credentials of the dialing host `a`, which pins `b`.
    fn dial_auth(&self) -> LinkAuth {
        LinkAuth {
            local: Arc::clone(&self.a),
            remote_public: *self.b.public(),
            psk: self.psk.clone(),
        }
    }
}

/// Both ends of one link on `rt`.
struct Linked {
    dial: LinkHandle,
    dial_in: Incoming,
    serve: LinkHandle,
    serve_in: Incoming,
}

fn link(rt: &NetRuntime, pair: &Pair) -> Result<Linked, Box<dyn std::error::Error>> {
    link_with(rt, pair, fast())
}

fn link_with(
    rt: &NetRuntime,
    pair: &Pair,
    timing: Timing,
) -> Result<Linked, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (a_pub, psk) = (*pair.a.public(), pair.psk.clone());
    std::thread::scope(|s| {
        let server = s.spawn(move || -> Result<(LinkHandle, Incoming), String> {
            let (tcp, _) = listener.accept().map_err(|e| e.to_string())?;
            let peer = |remote: &[u8; 32]| {
                if *remote == a_pub {
                    Ok((psk, ()))
                } else {
                    Err("unknown_key")
                }
            };
            rt.accept(tcp, &pair.b, peer, timing)
                .map(|(l, i, ())| (l, i))
                .map_err(|e| e.to_string())
        });
        let (dial, dial_in) = rt.connect(addr, &pair.dial_auth(), timing)?;
        let (serve, serve_in) = server.join().map_err(|_| "server panicked")??;
        Ok(Linked {
            dial,
            dial_in,
            serve,
            serve_in,
        })
    })
}

fn next(incoming: &Incoming) -> Result<StreamHandle, Box<dyn std::error::Error>> {
    Ok(incoming.accept(WAIT)?.ok_or("no stream arrived")?)
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + WAIT;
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

/// Reads until end of stream or `want` bytes.
fn read_up_to(s: &StreamHandle, want: usize) -> Result<Vec<u8>, NetError> {
    s.set_read_timeout(Some(WAIT));
    let mut got = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    while got.len() < want {
        let n = s.recv(&mut buf)?;
        if n == 0 {
            break;
        }
        got.extend_from_slice(buf.get(..n).unwrap_or_default());
    }
    Ok(got)
}

#[test]
fn either_end_opens_streams_and_data_crosses_both_ways() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link(&rt, &pair)?;
    let c = l.dial.open_stream(WINDOW_CONTROL)?;
    c.send(b"ping")?;
    let s = next(&l.serve_in)?;
    assert_eq!(read_up_to(&s, 4)?, b"ping");
    s.send(b"pong")?;
    assert_eq!(read_up_to(&c, 4)?, b"pong");

    let back = l.serve.open_stream(WINDOW_CONTROL)?;
    back.send(b"reverse")?;
    let got = next(&l.dial_in)?;
    assert_eq!(read_up_to(&got, 7)?, b"reverse");
    assert_eq!((c.id() % 2, back.id() % 2), (1, 0));
    assert!(l.serve.is_confirmed() && l.dial.is_confirmed());
    Ok(())
}

/// Ordering rule 1: the `Open` frame is ahead of the stream's first data.
#[test]
fn open_reaches_the_peer_before_the_first_data() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(2)?);
    let l = link(&rt, &pair)?;
    for i in 0..64u8 {
        let c = l.dial.open_stream(WINDOW_CONTROL)?;
        c.send(&[i])?;
        let s = next(&l.serve_in)?;
        assert_eq!(read_up_to(&s, 1)?, [i]);
    }
    assert!(l.dial.is_up() && l.serve.is_up());
    Ok(())
}

/// Ordering rule 2: `Close` is queued behind the data, so nothing is cut off.
#[test]
fn close_right_after_a_send_delivers_every_byte_first() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(2)?);
    let l = link(&rt, &pair)?;
    let data = payload(2 << 20);
    for _ in 0..4 {
        let c = l.dial.open_stream(WINDOW_BULK)?;
        c.send(&data)?;
        c.close();
        let s = next(&l.serve_in)?;
        assert_eq!(read_up_to(&s, usize::MAX)?, data);
    }
    Ok(())
}

/// Ordering rule 4: credit is restored before the peer hears of it; otherwise the peer's next
/// data would exceed the budget and kill the link.
#[test]
fn a_tiny_window_is_refilled_thousands_of_times_without_a_violation() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(2)?);
    let l = link(&rt, &pair)?;
    let c = l.dial.open_stream(1024)?;
    let data = payload(1 << 20);
    let s = next(&l.serve_in)?;
    let got = std::thread::scope(|scope| {
        let reader = scope.spawn(|| read_up_to(&s, data.len()));
        c.send(&data).map(|()| reader.join())
    })?;
    assert_eq!(got.map_err(|_| "reader panicked")??, data);
    assert!(l.dial.is_up() && l.serve.is_up());
    Ok(())
}

#[test]
fn concurrent_streams_keep_their_bytes_apart() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link(&rt, &pair)?;
    let per_stream = 1 << 20;
    let mut writers = Vec::new();
    for tag in 0u8..4 {
        let c = l.dial.open_stream(WINDOW_CONTROL)?;
        writers.push(std::thread::spawn(move || c.send(&vec![tag; per_stream])));
    }
    let mut readers = Vec::new();
    for _ in 0..4 {
        let s = next(&l.serve_in)?;
        readers.push(std::thread::spawn(move || read_up_to(&s, per_stream)));
    }
    let mut tags = Vec::new();
    for r in readers {
        let got = r.join().map_err(|_| "reader panicked")??;
        assert_eq!(got.len(), per_stream);
        let first = got.first().copied().unwrap_or(255);
        assert!(got.iter().all(|b| *b == first), "streams interleaved");
        tags.push(first);
    }
    for w in writers {
        assert!(matches!(w.join(), Ok(Ok(()))));
    }
    tags.sort_unstable();
    assert_eq!(tags, vec![0, 1, 2, 3]);
    Ok(())
}

#[test]
fn a_stalled_consumer_times_out_its_writer_but_not_the_link() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link_with(&rt, &pair, jumpy())?;
    let stuck = l.dial.open_stream(WINDOW_CONTROL)?;
    let _unread = next(&l.serve_in)?;
    let start = Instant::now();
    let data = vec![7u8; 4 * WINDOW_CONTROL as usize];
    assert_eq!(stuck.send(&data), Err(NetError::Timeout));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(
        stuck.send(b"x"),
        Err(NetError::Closed),
        "a timed-out stream is dead"
    );
    // Several heartbeat intervals later the link is still up and usable.
    std::thread::sleep(Duration::from_millis(1600));
    assert!(l.dial.is_up() && l.serve.is_up());
    let other = l.dial.open_stream(WINDOW_CONTROL)?;
    other.send(b"alive")?;
    assert_eq!(read_up_to(&next(&l.serve_in)?, 5)?, b"alive");
    Ok(())
}

#[test]
fn every_blocked_call_is_bounded_or_ended_by_the_link() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link(&rt, &pair)?;
    let c = l.dial.open_stream(WINDOW_CONTROL)?;
    c.set_read_timeout(Some(Duration::from_millis(100)));
    assert_eq!(c.recv(&mut [0; 8]), Err(NetError::Timeout));
    c.set_read_timeout(None);
    let _accepted = next(&l.serve_in)?;
    std::thread::scope(|s| {
        let reader = s.spawn(|| c.recv(&mut [0; 8]));
        std::thread::sleep(Duration::from_millis(100));
        l.serve.close();
        assert!(!matches!(reader.join(), Ok(Ok(n)) if n > 0));
    });
    assert!(wait_for(|| !l.dial.is_up() && !l.serve.is_up()));
    assert!(l.dial.open_stream(WINDOW_CONTROL).is_err());
    assert_eq!(l.serve_in.accept(WAIT).err(), Some(NetError::LinkDown));
    Ok(())
}

#[test]
fn dropping_the_runtime_fails_the_links_promptly() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link(&rt, &pair)?;
    let start = Instant::now();
    drop(rt);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(l.dial.open_stream(WINDOW_CONTROL).is_err());
    Ok(())
}

#[test]
fn connecting_to_an_offline_host_fails_fast() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let addr: SocketAddr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let start = Instant::now();
    assert!(rt.connect(addr, &pair.dial_auth(), fast()).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
    Ok(())
}

/// `IKpsk2` mixes the PSK into the second handshake message, so a mismatch fails on the first
/// record that depends on it and neither side gets a usable link.
#[test]
fn a_wrong_psk_fails_on_the_first_record() -> TestResult {
    let (mut pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let server_psk = derive_psk("another-token")?;
    let (a_pub, b) = (*pair.a.public(), Arc::clone(&pair.b));
    pair.psk = derive_psk("pairing-token")?;
    std::thread::scope(|s| {
        let server = s.spawn(|| {
            let (tcp, _) = listener.accept().ok()?;
            let peer = |remote: &[u8; 32]| {
                if *remote == a_pub {
                    Ok((server_psk, ()))
                } else {
                    Err("unknown_key")
                }
            };
            rt.accept(tcp, &b, peer, fast()).ok()
        });
        assert!(matches!(
            rt.connect(addr, &pair.dial_auth(), fast()),
            Err(NetError::Handshake(_))
        ));
        if let Ok(Some((link, incoming, ()))) = server.join() {
            assert!(!link.is_confirmed());
            assert!(!matches!(incoming.accept(WAIT), Ok(Some(_))));
        }
    });
    Ok(())
}

/// A responder that completes the handshake and then goes silent is declared dead by the
/// heartbeat.
#[test]
fn a_silent_responder_is_dropped_by_the_heartbeat() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (b, psk) = (Arc::clone(&pair.b), pair.psk.clone());
    let server = std::thread::spawn(move || -> Result<(), Box<NetError>> {
        let fail = |_| NetError::Handshake("test responder");
        let (mut tcp, _) = listener.accept().map_err(NetError::from)?;
        let mut preamble = noise::Pattern::IkLink.preamble();
        tcp.read_exact(&mut preamble).map_err(NetError::from)?;
        let mut len = [0; 2];
        tcp.read_exact(&mut len).map_err(NetError::from)?;
        let mut first = vec![0; usize::from(u16::from_be_bytes(len))];
        tcp.read_exact(&mut first).map_err(NetError::from)?;
        let mut hs = noise::builder(noise::Pattern::IkLink, &preamble)
            .and_then(|h| Ok(h.local_private_key(&b.private)?.psk(2, &psk.0)?))
            .and_then(|h| Ok(h.build_responder()?))
            .map_err(fail)?;
        noise::read_message(&mut hs, &first).map_err(fail)?;
        let reply = noise::write_message(&mut hs)
            .and_then(|m| noise::framed(&m))
            .map_err(fail)?;
        tcp.write_all(&reply).map_err(NetError::from)?;
        std::thread::sleep(Duration::from_millis(2500));
        Ok(())
    });
    let (dial, _incoming) = rt.connect(addr, &pair.dial_auth(), jumpy())?;
    assert!(dial.is_up());
    assert!(wait_for(|| !dial.is_up()), "a silent peer must be dropped");
    assert!(server.join().map_err(|_| "server panicked")?.is_ok());
    Ok(())
}

#[cfg(debug_assertions)]
#[test]
fn blocking_calls_on_a_runtime_thread_are_caught() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link(&rt, &pair)?;
    let c = Arc::new(l.dial.open_stream(WINDOW_CONTROL)?);
    let (send, recv) = (Arc::clone(&c), Arc::clone(&c));
    let sent = rt.handle.spawn(async move { send.send(b"x") });
    let received = rt.handle.spawn(async move { recv.recv(&mut [0; 1]) });
    for task in [
        rt.handle.block_on(sent).map(drop),
        rt.handle.block_on(received).map(drop),
    ] {
        assert!(task.is_err_and(|e| e.is_panic()));
    }
    Ok(())
}

/// The core sees a stream as any other connection: line-based reads, clones and shutdown.
#[test]
fn a_stream_serves_as_a_conn_stream() -> TestResult {
    let (pair, rt) = (Pair::new()?, NetRuntime::start(1)?);
    let l = link(&rt, &pair)?;
    let mut client = ConnStream::Mux(Arc::new(l.dial.open_stream(WINDOW_CONTROL)?));
    client.write_all(b"hello\n")?;
    let server = ConnStream::Mux(Arc::new(next(&l.serve_in)?));
    server.set_read_timeout(Some(WAIT))?;
    let mut reader = BufReader::new(server.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    assert_eq!(line, "hello\n");
    server.set_read_timeout(Some(Duration::from_millis(50)))?;
    let idle = reader.read_line(&mut line).map_err(|e| e.kind());
    assert_eq!(idle, Err(std::io::ErrorKind::TimedOut));
    server.shutdown();
    line.clear();
    assert_eq!(reader.read_line(&mut line)?, 0);
    client.set_read_timeout(Some(WAIT))?;
    assert_eq!(client.read(&mut [0; 8])?, 0);
    Ok(())
}
