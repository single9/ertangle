//! T188 spike probe: holds N host links in one process so RSS / thread counts can be compared
//! between the blocking design (a thread per link, `noise::NoiseStream`) and the tokio
//! `current_thread` prototype. Also times a bulk stream transfer both ways.
//!
//! `net_probe idle|rt-only <secs>`
//! `net_probe serve-async|dial-async|serve-sync|dial-sync <keydir> <port> <n> <secs>`
//! `net_probe xfer-recv|xfer-send <sync|raw|mux1|mux4> <addr> <keydir> <mib> <window>`
//!   (receiver first; it prints READY once listening, then one RESULT line)

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::print_stdout,
    reason = "throwaway measurement tool"
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ertangle_daemon::async_net::wire::Frame;
use ertangle_daemon::async_net::{LinkAuth, NetRuntime, Timing};
use ertangle_daemon::noise::{self, derive_psk, StaticKey};

fn keys(dir: &str) -> (Arc<StaticKey>, Arc<StaticKey>) {
    let load = |n: &str| Arc::new(StaticKey::load_or_create(&Path::new(dir).join(n)).unwrap());
    (load("a.key"), load("b.key"))
}

fn auth(dir: &str, dialer: bool) -> LinkAuth {
    let (a, b) = keys(dir);
    let (local, remote) = if dialer { (a, b) } else { (b, a) };
    LinkAuth {
        remote_public: *remote.public(),
        local,
        psk: derive_psk("probe-token").unwrap(),
    }
}

fn ready(what: &str, secs: u64) {
    println!("READY {what}");
    std::thread::sleep(Duration::from_secs(secs));
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("");
    let num = |i: usize| args.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or(1);
    match mode {
        "idle" => ready("idle", num(2)),
        "rt-only" => {
            let _rt = NetRuntime::start_with(
                std::env::var("WORKERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2),
            )
            .unwrap();
            ready("rt-only", num(2));
        }
        "serve-async" | "dial-async" => async_side(&args, mode == "dial-async"),
        "serve-sync" | "dial-sync" => sync_side(&args, mode == "dial-sync"),
        "xfer-recv" | "xfer-send" => xfer(&args, mode == "xfer-send"),
        _ => eprintln!("unknown mode"),
    }
}

fn async_side(args: &[String], dial: bool) {
    let dir = &args[2];
    let port = &args[3];
    let n: usize = args[4].parse().unwrap();
    let secs: u64 = args[5].parse().unwrap();
    let rt = NetRuntime::start_with(
        std::env::var("WORKERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2),
    )
    .unwrap();
    let addr = format!("127.0.0.1:{port}");
    let mut keep = Vec::new();
    if dial {
        for _ in 0..n {
            keep.push(rt.dial(addr.clone(), auth(dir, true), Timing::default()));
        }
        let end = Instant::now() + Duration::from_secs(20);
        while keep.iter().any(|l| !l.is_up()) {
            assert!(Instant::now() < end, "links did not come up");
            std::thread::sleep(Duration::from_millis(20));
        }
    } else {
        let listener = rt
            .listen(&addr, auth(dir, false), Timing::default())
            .unwrap();
        for _ in 0..n {
            keep.push(listener.accept(Duration::from_secs(20)).unwrap());
        }
        ready_hold(&keep, secs);
        return;
    }
    ready_hold(&keep, secs);
}

fn ready_hold<T>(_keep: &[T], secs: u64) {
    ready("async", secs);
}

/// The blocking design's shape: one thread per link, a read timeout as the heartbeat tick.
fn sync_side(args: &[String], dial: bool) {
    let dir = args[2].clone();
    let port = &args[3];
    let n: usize = args[4].parse().unwrap();
    let secs: u64 = args[5].parse().unwrap();
    let addr = format!("127.0.0.1:{port}");
    let (local, remote) = {
        let (a, b) = keys(&dir);
        if dial {
            (a, b)
        } else {
            (b, a)
        }
    };
    let psk = derive_psk("probe-token").unwrap();
    let (up_tx, up_rx) = std::sync::mpsc::channel();
    if dial {
        for _ in 0..n {
            let (addr, local, remote, psk, up_tx) = (
                addr.clone(),
                local.clone(),
                remote.clone(),
                psk.clone(),
                up_tx.clone(),
            );
            std::thread::spawn(move || {
                let tcp = TcpStream::connect(&addr).unwrap();
                let mut s = noise::connect_ik(tcp, &local, remote.public(), &psk).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                up_tx.send(()).unwrap();
                let mut buf = [0u8; 9];
                loop {
                    s.write_all(&Frame::Ping(1).encode()).unwrap();
                    match s.read_exact(&mut buf) {
                        Ok(()) => std::thread::sleep(Duration::from_secs(15)),
                        Err(_) => return,
                    }
                }
            });
        }
    } else {
        let listener = TcpListener::bind(&addr).unwrap();
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let (local, remote, psk, up_tx) =
                    (local.clone(), remote.clone(), psk.clone(), up_tx.clone());
                std::thread::spawn(move || {
                    let (mut s, _, ()) = noise::accept(
                        tcp,
                        &local,
                        |k| {
                            if k == remote.public() {
                                Ok((psk, ()))
                            } else {
                                Err("key")
                            }
                        },
                        Vec::new,
                    )
                    .unwrap();
                    up_tx.send(()).unwrap();
                    let mut buf = [0u8; 9];
                    while s.read_exact(&mut buf).is_ok() {
                        if s.write_all(&Frame::Pong(1).encode()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
    }
    for _ in 0..n {
        up_rx.recv_timeout(Duration::from_secs(20)).unwrap();
    }
    ready("sync", secs);
}

const CHUNK: usize = 64 * 1024;

fn timing(window: u32) -> Timing {
    Timing {
        window,
        ..Timing::default()
    }
}

/// `ticks` of user and system CPU of this process (100 Hz), peak RSS in kB, thread count.
fn proc_stats() -> (u64, u64, u64, usize, u64) {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or_default();
    let f: Vec<u64> = after
        .split_whitespace()
        .skip(11)
        .take(2)
        .filter_map(|v| v.parse().ok())
        .collect();
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let hwm = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap_or(0);
    let threads = std::fs::read_dir("/proc/self/task").map_or(0, Iterator::count);
    let ctxsw: u64 = std::fs::read_dir("/proc/self/task")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|t| std::fs::read_to_string(t.path().join("status")).ok())
        .flat_map(|st| {
            st.lines()
                .filter(|l| l.starts_with("voluntary_ctxt_switches:"))
                .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
                .collect::<Vec<_>>()
        })
        .sum();
    (
        f.first().copied().unwrap_or(0),
        f.get(1).copied().unwrap_or(0),
        hwm,
        threads,
        ctxsw,
    )
}

fn result(kind: &str, role: &str, mib: u64, took: Duration) {
    let secs = took.as_secs_f64();
    let (user, sys, hwm, threads, ctxsw) = proc_stats();
    println!(
        "RESULT kind={kind} role={role} mib={mib} secs={secs:.3} mibps={:.0} user_ms={} sys_ms={} peak_rss_kb={hwm} threads={threads} ctxsw={ctxsw}",
        mib as f64 / secs,
        user * 10,
        sys * 10
    );
}

fn xfer(args: &[String], send: bool) {
    let kind = args[2].as_str();
    let addr = args[3].clone();
    let dir = args[4].clone();
    let mib: u64 = args[5].parse().unwrap();
    let window: u32 = args[6].parse().unwrap();
    let total = (mib << 20) as usize;
    let t = timing(window);
    let streams = if kind == "mux4" { 4 } else { 1 };
    match (kind, send) {
        ("sync", false) => {
            let (_, b) = keys(&dir);
            let (a, _) = keys(&dir);
            let psk = derive_psk("probe-token").unwrap();
            let listener = TcpListener::bind(&addr).unwrap();
            println!("READY");
            let (tcp, _) = listener.accept().unwrap();
            let a_pub = *a.public();
            let (mut s, _, ()) = noise::accept(
                tcp,
                &b,
                |k| {
                    if *k == a_pub {
                        Ok((psk, ()))
                    } else {
                        Err("key")
                    }
                },
                Vec::new,
            )
            .unwrap();
            let mut buf = vec![0u8; CHUNK];
            let mut got = s.read(&mut buf).unwrap();
            let start = Instant::now();
            while got < total {
                got += s.read(&mut buf).unwrap();
            }
            result(kind, "recv", mib, start.elapsed());
        }
        ("sync", true) => {
            let (a, b) = keys(&dir);
            let psk = derive_psk("probe-token").unwrap();
            let tcp = TcpStream::connect(&addr).unwrap();
            tcp.set_nodelay(true).unwrap();
            let mut s = noise::connect_ik(tcp, &a, b.public(), &psk).unwrap();
            let chunk = vec![0xabu8; CHUNK];
            let start = Instant::now();
            for _ in 0..(total / CHUNK) {
                s.write_all(&chunk).unwrap();
            }
            result(kind, "send", mib, start.elapsed());
        }
        ("raw", false) => {
            let rt = NetRuntime::start_with(
                std::env::var("WORKERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2),
            )
            .unwrap();
            let link = rt
                .raw_accept(&addr, &auth(&dir, false), &t, || println!("READY"))
                .unwrap();
            while link.first_byte_at().is_none() {
                std::thread::sleep(Duration::from_micros(200));
            }
            let start = link.first_byte_at().unwrap();
            // The sender sends whole 60 KiB records.
            while link.received() < (total / (60 * 1024) * (60 * 1024)) as u64 {
                std::thread::sleep(Duration::from_micros(500));
            }
            result(kind, "recv", mib, start.elapsed());
        }
        ("raw", true) => {
            let rt = NetRuntime::start_with(
                std::env::var("WORKERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2),
            )
            .unwrap();
            let link = rt.raw_connect(&addr, &auth(&dir, true), &t).unwrap();
            let chunk = vec![0xabu8; 60 * 1024];
            let start = Instant::now();
            for _ in 0..(total / chunk.len()) {
                link.send(chunk.clone()).unwrap();
            }
            // Let the writer drain before reporting.
            let took = start.elapsed();
            // Keep the process (and its writer) alive until the queue has drained.
            std::thread::sleep(Duration::from_millis(1500));
            result(kind, "send", mib, took);
        }
        ("mux1" | "mux4", false) => {
            let rt = NetRuntime::start_with(
                std::env::var("WORKERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2),
            )
            .unwrap();
            let listener = rt.listen(&addr, auth(&dir, false), t).unwrap();
            println!("READY");
            let link = listener.accept(Duration::from_secs(30)).unwrap();
            let mut readers = Vec::new();
            for _ in 0..streams {
                let mut st = link.accept_stream(Duration::from_secs(30)).unwrap();
                let share = total / streams;
                readers.push(std::thread::spawn(move || {
                    let mut got = 0;
                    let mut first = None;
                    while got < share {
                        match st.read(Duration::from_secs(30)).unwrap() {
                            Some(c) => {
                                first.get_or_insert_with(Instant::now);
                                got += c.len();
                            }
                            None => break,
                        }
                    }
                    first.unwrap()
                }));
            }
            let start = readers
                .into_iter()
                .map(|r| r.join().unwrap())
                .min()
                .unwrap();
            result(kind, "recv", mib, start.elapsed());
        }
        ("mux1" | "mux4", true) => {
            let rt = NetRuntime::start_with(
                std::env::var("WORKERS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2),
            )
            .unwrap();
            let link = rt.dial(addr.clone(), auth(&dir, true), t);
            let end = Instant::now() + Duration::from_secs(20);
            while !link.is_up() {
                assert!(Instant::now() < end, "link did not come up");
                std::thread::sleep(Duration::from_millis(10));
            }
            let start = Instant::now();
            let mut writers = Vec::new();
            for _ in 0..streams {
                let mut st = link.open_stream().unwrap();
                let share = total / streams;
                writers.push(std::thread::spawn(move || {
                    let chunk = vec![0xabu8; CHUNK];
                    let mut left = share;
                    while left > 0 {
                        let n = left.min(chunk.len());
                        st.write(chunk.get(..n).unwrap()).unwrap();
                        left -= n;
                    }
                    st.close();
                }));
            }
            for w in writers {
                w.join().unwrap();
            }
            let took = start.elapsed();
            // Keep the process (and its writer) alive until the queue has drained.
            std::thread::sleep(Duration::from_millis(1500));
            result(kind, "send", mib, took);
        }
        _ => eprintln!("unknown xfer kind"),
    }
}
