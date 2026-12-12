//! Times a bulk transfer over the blocking `noise::NoiseStream` and over the multiplexed link.
//!
//! `net_probe xfer-recv|xfer-send <sync|mux1|mux4> <addr> <keydir> <mib> <window>`
//!   (receiver first; it prints READY once listening, then one RESULT line).
//!   `WORKERS` sets the runtime threads (default 1).

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::print_stdout,
    reason = "measurement tool"
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ertangle_daemon::async_net::{LinkAuth, NetRuntime, Timing};
use ertangle_daemon::noise::{self, derive_psk, StaticKey};

const CHUNK: usize = 64 * 1024;
const WAIT: Duration = Duration::from_secs(30);

fn keys(dir: &str) -> (Arc<StaticKey>, Arc<StaticKey>) {
    let load = |n: &str| Arc::new(StaticKey::load_or_create(&Path::new(dir).join(n)).unwrap());
    (load("a.key"), load("b.key"))
}

fn runtime() -> NetRuntime {
    let workers = std::env::var("WORKERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    NetRuntime::start(workers).unwrap()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some(mode @ ("xfer-recv" | "xfer-send")) => xfer(&args, mode == "xfer-send"),
        _ => eprintln!("unknown mode"),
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
    let streams = if kind == "mux4" { 4 } else { 1 };
    let share = total / streams;
    let (a, b) = keys(&dir);
    let psk = derive_psk("probe-token").unwrap();
    match (kind, send) {
        ("sync", false) => {
            let listener = TcpListener::bind(&addr).unwrap();
            println!("READY");
            let (tcp, _) = listener.accept().unwrap();
            let a_pub = *a.public();
            let peer = |k: &[u8; 32]| {
                if *k == a_pub {
                    Ok((psk, ()))
                } else {
                    Err("key")
                }
            };
            let (mut s, _, ()) = noise::accept(tcp, &b, peer, Vec::new).unwrap();
            let mut buf = vec![0u8; CHUNK];
            let mut got = s.read(&mut buf).unwrap();
            let start = Instant::now();
            while got < total {
                got += s.read(&mut buf).unwrap();
            }
            result(kind, "recv", mib, start.elapsed());
        }
        ("sync", true) => {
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
        ("mux1" | "mux4", false) => {
            let rt = runtime();
            let listener = TcpListener::bind(&addr).unwrap();
            println!("READY");
            let (tcp, _) = listener.accept().unwrap();
            let a_pub = *a.public();
            let peer = |k: &[u8; 32]| {
                if *k == a_pub {
                    Ok((psk, ()))
                } else {
                    Err("key")
                }
            };
            let (_link, incoming, ()) = rt.accept(tcp, &b, peer, Timing::default()).unwrap();
            let readers: Vec<_> = (0..streams)
                .map(|_| {
                    let st = incoming.accept(WAIT).unwrap().unwrap();
                    std::thread::spawn(move || {
                        let mut buf = vec![0u8; CHUNK];
                        let mut got = st.recv(&mut buf).unwrap();
                        let first = Instant::now();
                        while got < share {
                            match st.recv(&mut buf).unwrap() {
                                0 => break,
                                n => got += n,
                            }
                        }
                        assert_eq!(got, share, "short transfer");
                        first
                    })
                })
                .collect();
            let start = readers
                .into_iter()
                .map(|r| r.join().unwrap())
                .min()
                .unwrap();
            result(kind, "recv", mib, start.elapsed());
        }
        ("mux1" | "mux4", true) => {
            let rt = runtime();
            let auth = LinkAuth {
                remote_public: *b.public(),
                local: a,
                psk,
            };
            let (link, _incoming) = rt
                .connect(addr.parse().unwrap(), &auth, Timing::default())
                .unwrap();
            let start = Instant::now();
            let writers: Vec<_> = (0..streams)
                .map(|_| {
                    let st = link.open_stream(window).unwrap();
                    std::thread::spawn(move || {
                        let chunk = vec![0xabu8; CHUNK];
                        let mut left = share;
                        while left > 0 {
                            let n = left.min(chunk.len());
                            st.send(chunk.get(..n).unwrap()).unwrap();
                            left -= n;
                        }
                        st
                    })
                })
                .collect();
            let held: Vec<_> = writers.into_iter().map(|w| w.join().unwrap()).collect();
            let took = start.elapsed();
            // Keep the process (and its writer) alive until the queue has drained.
            std::thread::sleep(Duration::from_millis(1500));
            drop(held);
            result(kind, "send", mib, took);
        }
        _ => eprintln!("unknown xfer kind"),
    }
}
