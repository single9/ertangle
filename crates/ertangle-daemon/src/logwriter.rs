//! Event log writer thread, rotation, and retry.

use super::*;
use std::io::{self, Read, Seek, SeekFrom};

// ---------------------------------------------------------------------------
// Event log writer thread (T07 / T08)
// ---------------------------------------------------------------------------

pub(crate) const DEFAULT_LOG_MAX_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const DEFAULT_LOG_KEEP: usize = 3;
/// Minimum interval before retrying to open the log file after an open failure.
pub(crate) const LOG_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// Log rotation configuration.
#[derive(Debug, Clone, Copy)]
pub struct LogConfig {
    pub max_bytes: u64,
    pub keep: usize,
}

impl LogConfig {
    /// Reads `ERTANGLE_LOG_MAX_BYTES` (default 64 MB) and `ERTANGLE_LOG_KEEP` (default 3 files).
    pub fn from_env() -> Self {
        let get = |k: &str| ertangle_core::env_var(k).and_then(|v| v.trim().parse::<u64>().ok());
        LogConfig {
            max_bytes: get("ERTANGLE_LOG_MAX_BYTES")
                .filter(|n| *n > 0)
                .unwrap_or(DEFAULT_LOG_MAX_BYTES),
            keep: get("ERTANGLE_LOG_KEEP").map_or(DEFAULT_LOG_KEEP, |n| n as usize),
        }
    }
}

pub(crate) enum LogMsg {
    Rec(Box<Record>),
    Flush(Sender<()>),
    /// Rotate the log (if still over threshold) and write `state` as the new file's first line.
    ///
    /// Sent by `Shared` while holding the `inner` lock, so every queued `Rec` with
    /// `seq <= state.seq` precedes it and every later `Rec` follows it.
    Rotate(Box<State>),
}

/// Path of the `n`-th rotated log file: `events.jsonl.<n>`.
pub fn rotated_log_path(path: &Path, n: usize) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".{n}"));
    PathBuf::from(s)
}

pub(crate) struct LogWriter {
    path: PathBuf,
    cfg: LogConfig,
    file: Option<File>,
    size: u64,
    ok: Arc<AtomicBool>,
    /// Set once the file reaches `max_bytes`; `Shared` answers with `LogMsg::Rotate`.
    rotation_due: Arc<AtomicBool>,
    health_tx: Option<Sender<bool>>,
    last_try: Option<std::time::Instant>,
}

impl LogWriter {
    pub(crate) fn open(&mut self) -> bool {
        if self.file.is_some() {
            return true;
        }
        if self
            .last_try
            .is_some_and(|t| t.elapsed() < LOG_RETRY_INTERVAL)
        {
            return false;
        }
        self.last_try = Some(std::time::Instant::now());
        let opened = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| {
                let meta = f.metadata()?;
                // Devices and pipes have no last byte to look at.
                let len = if meta.is_file() { meta.len() } else { 0 };
                let size = end_partial_line(&mut f, len)?;
                Ok((f, size))
            });
        match opened {
            Ok((f, size)) => {
                self.size = size;
                self.file = Some(f);
                true
            }
            Err(e) => {
                self.fail(&e);
                false
            }
        }
    }

    pub(crate) fn fail(&mut self, e: &std::io::Error) {
        if self.ok.swap(false, Ordering::SeqCst) {
            tracing::error!("event log 寫入失敗 ({:?})：{e}；之後定期重試", self.path);
            if let Some(tx) = &self.health_tx {
                // Ignore if receiver is closed
                let _ = tx.send(false);
            }
        }
    }

    pub(crate) fn write_line(&mut self, line: &str) {
        if !self.open() {
            return;
        }
        let Some(f) = self.file.as_mut() else { return };
        let res = f
            .write_all(line.as_bytes())
            .and_then(|_| f.write_all(b"\n"));
        match res {
            Ok(()) => {
                self.size = self.size.saturating_add(line.len() as u64 + 1);
                if self.size >= self.cfg.max_bytes {
                    self.rotation_due.store(true, Ordering::Release);
                }
                if !self.ok.swap(true, Ordering::SeqCst) {
                    tracing::info!("event log 已恢復寫入");
                    if let Some(tx) = &self.health_tx {
                        // Ignore if receiver is closed
                        let _ = tx.send(true);
                    }
                }
            }
            Err(e) => {
                self.file = None;
                self.fail(&e);
            }
        }
    }

    /// Rotates when exceeding threshold: shifts old files, opens new file, and writes `state` as a snapshot on the first line.
    ///
    /// Spurious requests (file already rotated or below threshold) are ignored.
    pub(crate) fn rotate(&mut self, state: State) {
        if self.file.is_none() || self.size < self.cfg.max_bytes {
            return;
        }
        if !fs::metadata(&self.path).is_ok_and(|m| m.is_file()) {
            return;
        }
        let keep = self.cfg.keep.max(1);
        self.file = None;
        // Ignore deletion error if old file does not exist
        let _ = fs::remove_file(rotated_log_path(&self.path, keep));
        for n in (1..keep).rev() {
            // Rotate preceding log files; ignore errors if file does not exist
            let _ = fs::rename(
                rotated_log_path(&self.path, n),
                rotated_log_path(&self.path, n + 1),
            );
        }
        if let Err(e) = fs::rename(&self.path, rotated_log_path(&self.path, 1)) {
            self.fail(&e);
            return;
        }
        self.last_try = None;
        self.size = 0;
        if !self.open() {
            return;
        }
        let snap = Record {
            seq: state.seq,
            ts: now_millis(),
            event: Event::Snapshot {
                state: Box::new(state),
            },
        };
        if let Ok(line) = serde_json::to_string(&snap) {
            self.write_line(&redact_secrets(&line));
        }
    }

    pub(crate) fn handle(&mut self, rec: &Record) {
        if let Ok(line) = serde_json::to_string(rec) {
            self.write_line(&redact_secrets(&line));
        }
    }
}

/// Ends a line cut short by a power loss or a failed write, so the next record does not join it.
/// `len` is the current length of the file, which is opened for appending; returns the new one.
pub(crate) fn end_partial_line<F: Read + Write + Seek>(file: &mut F, len: u64) -> io::Result<u64> {
    if len == 0 {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(len - 1))?;
    let mut last = [0u8];
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(len);
    }
    file.write_all(b"\n")?;
    Ok(len.saturating_add(1))
}

/// Spawns the log writer thread.
///
/// Returns the message sender, the write-health flag, and the rotation-due flag
/// (set by the writer when the file exceeds `cfg.max_bytes`; the owner of the live
/// `State` must then send `LogMsg::Rotate`).
pub(crate) fn spawn_log_writer(
    path: PathBuf,
    cfg: LogConfig,
    health_tx: Option<Sender<bool>>,
) -> (Sender<LogMsg>, Arc<AtomicBool>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel::<LogMsg>();
    let ok = Arc::new(AtomicBool::new(true));
    let rotation_due = Arc::new(AtomicBool::new(false));
    let mut w = LogWriter {
        path,
        cfg,
        file: None,
        size: 0,
        ok: ok.clone(),
        rotation_due: rotation_due.clone(),
        health_tx,
        last_try: None,
    };
    if w.open() && w.size >= w.cfg.max_bytes {
        // Existing file is already over threshold: rotate on the first emit.
        rotation_due.store(true, Ordering::Release);
    }
    std::thread::spawn(move || {
        for msg in rx {
            match msg {
                LogMsg::Rec(rec) => w.handle(&rec),
                LogMsg::Rotate(state) => w.rotate(*state),
                LogMsg::Flush(done) => {
                    // Ignore if requester timed out or gave up waiting
                    let _ = done.send(());
                }
            }
        }
    });
    (tx, ok, rotation_due)
}
