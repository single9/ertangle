//! Ownership of cross-host workers, kept across daemon restarts: what this daemon spawned
//! elsewhere (`remote_workers`) and who spawned its sessions (`relay_origins`).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use ertangle_core::{Event, RemoteWorkerInfo};
use serde::{Deserialize, Serialize};

use crate::xhost::Runtime;
use crate::xhost_spawn::RemoteWorker;
use crate::{lock, Shared};

const WORKERS_FILE: &str = "xhost_workers.json";

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    remote_workers: HashMap<String, RemoteWorker>,
    relay_origins: HashMap<String, String>,
}

fn load(path: &Path) -> Saved {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Saved::default(),
        Err(e) => {
            tracing::warn!("無法讀取跨主機 worker 清單 {path:?}：{e}");
            return Saved::default();
        }
    };
    serde_json::from_str(&raw).unwrap_or_else(|e| {
        tracing::warn!("跨主機 worker 清單 {path:?} 已損毀，略過：{e}");
        Saved::default()
    })
}

fn save(path: &Path, saved: &Saved) -> io::Result<()> {
    let data = serde_json::to_vec_pretty(saved)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)
}

impl Runtime {
    /// Writes both maps; called under the runtime lock so writes never interleave.
    fn persist_workers(&self) {
        let Some(path) = &self.workers_path else {
            return;
        };
        let saved = Saved {
            remote_workers: self.remote_workers.clone(),
            relay_origins: self.relay_origins.clone(),
        };
        if let Err(e) = save(path, &saved) {
            tracing::warn!("儲存跨主機 worker 清單失敗：{e}");
        }
    }

    pub(crate) fn track_remote_worker(&mut self, worker: RemoteWorker) {
        self.remote_workers
            .insert(worker.session_id.clone(), worker);
        self.persist_workers();
    }

    pub(crate) fn forget_remote_worker(&mut self, session: &str) {
        if self.remote_workers.remove(session).is_some() {
            self.persist_workers();
        }
    }

    /// What clients get to see of `remote_workers`, in a stable order.
    fn remote_worker_infos(&self) -> Vec<RemoteWorkerInfo> {
        let mut out: Vec<RemoteWorkerInfo> = self
            .remote_workers
            .values()
            .map(|w| RemoteWorkerInfo {
                session_id: w.session_id.clone(),
                host: w.host.clone(),
                label: w.label.clone(),
                parent: w.parent.clone(),
                scratch: w.scratch,
            })
            .collect();
        out.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        out
    }

    /// Follows a host alias change so kill, diff and merge keep working.
    pub(crate) fn rename_worker_host(&mut self, old: &str, new: &str) {
        for worker in self.remote_workers.values_mut().filter(|w| w.host == old) {
            worker.host = new.to_string();
        }
        for origin in self.relay_origins.values_mut().filter(|h| *h == old) {
            *origin = new.to_string();
        }
        self.persist_workers();
    }

    pub(crate) fn record_relay_origin(&mut self, session: String, host: String) {
        self.relay_origins.insert(session, host);
        self.persist_workers();
    }

    pub(crate) fn forget_relay_origin(&mut self, session: &str) {
        if self.relay_origins.remove(session).is_some() {
            self.persist_workers();
        }
    }
}

impl Shared {
    /// Loads the saved maps and keeps them saved under `state_dir` from now on.
    pub(crate) fn init_xhost_workers(&self, state_dir: &Path) {
        let path = state_dir.join(WORKERS_FILE);
        let saved = load(&path);
        {
            let mut rt = lock(&self.xhost);
            rt.remote_workers = saved.remote_workers;
            rt.relay_origins = saved.relay_origins;
            rt.workers_path = Some(path);
        }
        self.publish_remote_workers();
    }

    /// Tells clients about the current `remote_workers`; call after changing the map, without
    /// holding the runtime lock.
    pub(crate) fn publish_remote_workers(&self) {
        // Held across both steps so a slower caller cannot publish an older list last.
        let _order = lock(&self.remote_workers_publish);
        let workers = lock(&self.xhost).remote_worker_infos();
        let mut inner = lock(&self.inner);
        if inner.state.remote_workers != workers {
            self.emit_locked(&mut inner, Event::RemoteWorkers { workers });
        }
    }
}
