use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TOKEN: &str = "link-test-token";

/// `(server key, client key)` shared by every test: host links are always Noise IK.
type Keys = (Arc<StaticKey>, Arc<StaticKey>);

fn keys() -> Result<&'static Keys, Box<dyn std::error::Error>> {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    if KEYS.get().is_none() {
        let pair = (
            Arc::new(StaticKey::generate()?),
            Arc::new(StaticKey::generate()?),
        );
        // Another test may have won; either pair is fine.
        let _ = KEYS.set(pair);
    }
    Ok(KEYS.get().ok_or("keys")?)
}

fn net() -> Result<Arc<NetRuntime>, Box<dyn std::error::Error>> {
    static NET: OnceLock<Arc<NetRuntime>> = OnceLock::new();
    if NET.get().is_none() {
        let _ = NET.set(Arc::new(NetRuntime::start(1)?));
    }
    Ok(NET.get().ok_or("runtime")?.clone())
}

fn auth() -> Result<LinkAuth, Box<dyn std::error::Error>> {
    let (server, client) = keys()?;
    Ok(LinkAuth {
        token: Some(TOKEN.to_string()),
        remote_key: Some(*server.public()),
        local_key: Some(Arc::clone(client)),
        net: Some(net()?),
        on_stream: None,
    })
}

fn fast() -> Timing {
    Timing {
        io: Duration::from_secs(5),
        request: Duration::from_millis(800),
        heartbeat_interval: Duration::from_millis(100),
        heartbeat_timeout: Duration::from_secs(5),
        backoff_base: Duration::from_millis(40),
        backoff_max: Duration::from_millis(160),
        refused_max: Duration::from_secs(60),
    }
}

fn spawn(addr: &str, timing: Timing) -> Result<HostConn, Box<dyn std::error::Error>> {
    Ok(HostConn::spawn(
        "gpu",
        addr,
        auth()?,
        timing,
        Arc::new(|_| {}),
    ))
}

fn ping(id: String) -> Request {
    Request::RelayPing { req_id: id }
}

fn ack(id: &str, ok: bool) -> Option<String> {
    let frame = Frame::RelayAck {
        req_id: id.into(),
        ok,
        message: (!ok).then(|| "nope".to_string()),
    };
    encode_line(&frame).ok()
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// What the mock host does with a request.
enum Answer {
    Line(Option<String>),
    Silent,
    DropLink,
}

/// A host acking requests via `answer(req_id, link number)`; returns its address and the number
/// of links it accepted.
fn serve_with(
    answer: impl Fn(&str, u64) -> Answer + Send + Sync + 'static,
) -> Result<(String, Arc<AtomicU64>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?.to_string();
    let links = Arc::new(AtomicU64::new(0));
    let (count, answer) = (links.clone(), Arc::new(answer));
    let (server, net, psk) = (Arc::clone(&keys()?.0), net()?, derive_psk(TOKEN)?);
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let timing = async_net::Timing::default();
            let lookup = |_: &[u8; 32]| Ok((psk.clone(), ()));
            let Ok((link, incoming, ())) = net.accept(tcp, &server, lookup, timing) else {
                continue;
            };
            let number = count.fetch_add(1, Ordering::SeqCst) + 1;
            let (answer, link) = (answer.clone(), Arc::new(link));
            std::thread::spawn(move || {
                while let Ok(next) = incoming.accept(Duration::from_secs(5)) {
                    let Some(stream) = next else { continue };
                    let (answer, link) = (answer.clone(), link.clone());
                    std::thread::spawn(move || {
                        let mut out = ConnStream::Mux(Arc::new(stream));
                        let Ok(input) = out.try_clone() else { return };
                        for line in BufReader::new(input).lines().map_while(Result::ok) {
                            let Ok(Request::RelayPing { req_id }) = decode_line::<Request>(&line)
                            else {
                                continue;
                            };
                            match answer(&req_id, number) {
                                Answer::Line(reply) => {
                                    let _ = out.write_all(reply.unwrap_or_default().as_bytes());
                                }
                                Answer::Silent => {}
                                Answer::DropLink => link.close(),
                            }
                        }
                    });
                }
            });
        }
    });
    Ok((addr, links))
}

#[test]
fn backoff_doubles_and_caps() {
    let t = fast();
    let d1 = next_backoff(t.backoff_base, false, &t);
    assert_eq!(d1, Duration::from_millis(80));
    assert_eq!(next_backoff(d1, false, &t), Duration::from_millis(160));
    assert_eq!(next_backoff(t.backoff_max, false, &t), t.backoff_max);
}

#[test]
fn backoff_grows_further_while_refused_and_recovers() {
    let t = fast();
    assert_eq!(
        next_backoff(t.backoff_max, true, &t),
        t.backoff_max.saturating_mul(2)
    );
    assert_eq!(next_backoff(t.refused_max, true, &t), t.refused_max);
    assert_eq!(next_backoff(t.refused_max, false, &t), t.backoff_max);
}

#[test]
fn a_refusing_host_is_retried_slowly_but_a_request_retries_at_once() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?.to_string();
    let attempts = Arc::new(AtomicU64::new(0));
    let seen = attempts.clone();
    std::thread::spawn(move || {
        // Closes every connection unanswered, like a host that disabled us.
        for _ in listener.incoming().flatten() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    let c = spawn(
        &addr,
        Timing {
            backoff_base: Duration::from_secs(30),
            backoff_max: Duration::from_millis(50),
            ..fast()
        },
    )?;
    assert!(c.request(ping).is_err_and(|e| e.contains(":hosts")));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(c.request(ping).is_err_and(|e| e.contains(":hosts")));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn many_requests_share_one_link_and_reuse_a_stream() -> TestResult {
    let (addr, links) = serve_with(|id, _| Answer::Line(ack(id, true)))?;
    let c = spawn(&addr, Timing::default())?;
    for _ in 0..10 {
        c.request(ping)?;
    }
    assert_eq!((links.load(Ordering::SeqCst), c.connects()), (1, 1));
    let requests = c.inner.ready()?;
    assert_eq!(lock(&requests.idle).len(), 1);
    Ok(())
}

#[test]
fn a_waiting_request_does_not_hold_up_another() -> TestResult {
    // The host leaves its first request unanswered and says so. Request ids do not tell which
    // thread sent it: both may be waiting for the link, which wakes them in no set order.
    let (received, silent) = std::sync::mpsc::channel();
    let first = std::sync::atomic::AtomicBool::new(true);
    let (addr, _) = serve_with(move |id, _| {
        if first.swap(false, Ordering::SeqCst) {
            // The test is over if nobody is listening any more.
            let _ = received.send(());
            Answer::Silent
        } else {
            Answer::Line(ack(id, true))
        }
    })?;
    let c = Arc::new(spawn(&addr, Timing::default())?);
    let c2 = c.clone();
    // Wide apart, so a loaded machine does not make the quick request look held up.
    let slow = std::thread::spawn(move || c2.request_ack_timeout(Duration::from_secs(4), ping));
    silent.recv_timeout(Duration::from_secs(10))?;
    let start = Instant::now();
    c.request(ping)?;
    assert!(start.elapsed() < Duration::from_secs(3));
    let err = slow.join().map_err(|_| "panicked")?;
    assert!(err.is_err_and(|e| e.contains("timed_out")));
    Ok(())
}

#[test]
fn rejected_request_reports_remote_message() -> TestResult {
    let (addr, _) = serve_with(|id, _| Answer::Line(ack(id, false)))?;
    let c = spawn(&addr, Timing::default())?;
    let err = c.request(ping);
    assert!(err.is_err_and(|e| e.contains("nope")));
    Ok(())
}

#[test]
fn disconnect_fails_in_flight_request_immediately() -> TestResult {
    let (addr, _) = serve_with(|_, _| Answer::DropLink)?;
    let notified = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = notified.clone();
    let c = HostConn::spawn(
        "gpu",
        &addr,
        auth()?,
        Timing {
            request: Duration::from_secs(30),
            ..fast()
        },
        Arc::new(move |r| lock(&seen).push(r.to_string())),
    );
    let start = Instant::now();
    let err = c.request(ping);
    assert!(err.is_err_and(|e| e.contains("timed_out")));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(wait_for(|| !lock(&notified).is_empty()));
    Ok(())
}

#[test]
fn offline_host_fails_fast_then_fails_without_connecting_during_backoff() -> TestResult {
    let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?.to_string();
    let c = spawn(
        &addr,
        Timing {
            backoff_base: Duration::from_secs(30),
            backoff_max: Duration::from_secs(30),
            ..fast()
        },
    )?;
    let start = Instant::now();
    assert!(c.request(ping).is_err());
    assert!(c.request(ping).is_err_and(|e| e.contains("重試")));
    assert!(start.elapsed() < Duration::from_secs(3));
    Ok(())
}

#[test]
fn reconnects_after_disconnect_and_keeps_working() -> TestResult {
    let (addr, _) = serve_with(|id, number| match number {
        1 => Answer::DropLink,
        _ => Answer::Line(ack(id, true)),
    })?;
    let c = spawn(&addr, fast())?;
    assert!(c.request(ping).is_err());
    assert!(wait_for(|| c.request(ping).is_ok()));
    assert_eq!(c.connects(), 2);
    Ok(())
}

#[test]
fn heartbeats_keep_an_idle_link_alive() -> TestResult {
    let (addr, links) = serve_with(|id, _| Answer::Line(ack(id, true)))?;
    let c = spawn(&addr, fast())?;
    c.request(ping)?;
    std::thread::sleep(Duration::from_millis(600));
    c.request(ping)?;
    assert_eq!(links.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn mismatched_request_id_is_ignored_and_request_times_out() -> TestResult {
    let (addr, _) = serve_with(|_, _| Answer::Line(ack("r999", true)))?;
    let c = spawn(
        &addr,
        Timing {
            request: Duration::from_millis(300),
            ..Timing::default()
        },
    )?;
    let err = c.request(ping);
    assert!(err.is_err_and(|e| e.contains("timed_out")));
    Ok(())
}

#[test]
fn drop_stops_the_manager_and_closes_the_link() -> TestResult {
    let (addr, _) = serve_with(|id, _| Answer::Line(ack(id, true)))?;
    let c = spawn(&addr, fast())?;
    c.request(ping)?;
    let inner = c.inner.clone();
    drop(c);
    assert!(wait_for(|| Arc::strong_count(&inner) == 1));
    Ok(())
}
