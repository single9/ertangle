//! T188 spike probe: holds N host links in one process so RSS / thread counts can be compared
//! between the blocking design (a thread per link, `noise::NoiseStream`) and the tokio
//! `current_thread` prototype. Also times a bulk stream transfer both ways.
//!
//! `net_probe idle|rt-only <secs>`
//! `net_probe serve-async|dial-async|serve-sync|dial-sync <keydir> <port> <n> <secs>`
//! `net_probe bulk-async|bulk-sync <mib>`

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
            let _rt = NetRuntime::start().unwrap();
            ready("rt-only", num(2));
        }
        "serve-async" | "dial-async" => async_side(&args, mode == "dial-async"),
        "serve-sync" | "dial-sync" => sync_side(&args, mode == "dial-sync"),
        "bulk-async" => bulk_async(num(2)),
        "bulk-sync" => bulk_sync(num(2)),
        _ => eprintln!("unknown mode"),
    }
}

fn async_side(args: &[String], dial: bool) {
    let dir = &args[2];
    let port = &args[3];
    let n: usize = args[4].parse().unwrap();
    let secs: u64 = args[5].parse().unwrap();
    let rt = NetRuntime::start().unwrap();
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

const CHUNK: usize = 16 * 1024;

fn report(label: &str, mib: u64, start: Instant) {
    let dt = start.elapsed().as_secs_f64();
    println!(
        "{label}: {mib} MiB in {dt:.2}s = {:.0} MiB/s",
        mib as f64 / dt
    );
}

fn bulk_async(mib: u64) {
    let dir = std::env::temp_dir().join(format!("net-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.to_str().unwrap().to_string();
    let rt = NetRuntime::start().unwrap();
    let listener = rt
        .listen("127.0.0.1:0", auth(&dir, false), Timing::default())
        .unwrap();
    let dial = rt.dial(
        listener.local_addr().to_string(),
        auth(&dir, true),
        Timing::default(),
    );
    let server = listener.accept(Duration::from_secs(10)).unwrap();
    let mut tx = dial.open_stream().unwrap();
    let mut rx = server.accept_stream(Duration::from_secs(10)).unwrap();
    let total = (mib << 20) as usize;
    let start = Instant::now();
    let reader = std::thread::spawn(move || {
        let mut got = 0;
        while got < total {
            got += rx
                .read(Duration::from_secs(10))
                .unwrap()
                .map_or(total, |c| c.len());
        }
    });
    let chunk = vec![0xabu8; CHUNK * 4];
    for _ in 0..(total / chunk.len()) {
        tx.write(&chunk).unwrap();
    }
    reader.join().unwrap();
    report("async stream", mib, start);
    std::fs::remove_dir_all(dir).ok();
}

fn bulk_sync(mib: u64) {
    let dir = std::env::temp_dir().join(format!("net-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = keys(dir.to_str().unwrap());
    let psk = derive_psk("probe-token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let total = (mib << 20) as usize;
    let a_pub = *a.public();
    let psk2 = psk.clone();
    let server = std::thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let (mut s, _, ()) = noise::accept(
            tcp,
            &b,
            |k| {
                if *k == a_pub {
                    Ok((psk2, ()))
                } else {
                    Err("key")
                }
            },
            Vec::new,
        )
        .unwrap();
        let mut buf = vec![0u8; CHUNK * 4];
        let mut got = 0;
        while got < total {
            got += s.read(&mut buf).unwrap();
        }
    });
    let tcp = TcpStream::connect(addr).unwrap();
    tcp.set_nodelay(true).unwrap();
    let mut s =
        noise::connect_ik(tcp, &a, &{ *keys(dir.to_str().unwrap()).1.public() }, &psk).unwrap();
    let start = Instant::now();
    let chunk = vec![0xabu8; CHUNK * 4];
    for _ in 0..(total / chunk.len()) {
        s.write_all(&chunk).unwrap();
    }
    server.join().unwrap();
    report("sync NoiseStream", mib, start);
    std::fs::remove_dir_all(dir).ok();
}
