//! Nests workers spawned on another host under the local session that spawned them.

use std::borrow::Cow;

use ertangle_core::{RemoteWorkerInfo, Session, SessionStatus, State};

use super::*;
use crate::hosts::HostStatus;

/// A sidebar entry: `(host name, session id)`.
pub(crate) type Row = (String, SessionId);

/// Upper bound on parent chains, so a bad cycle cannot hang the UI.
const MAX_DEPTH: usize = 20;

/// A cross-host worker that belongs under a live parent.
pub(crate) struct RemoteLink {
    parent: Row,
    /// The worker's own row, or a placeholder row on the parent's host.
    child: Row,
    /// Stale row of an unreachable host, replaced by the placeholder.
    shadow: Option<Row>,
}

impl App {
    /// The worker's session as known by another host, preferring the one it was spawned on.
    fn worker_session(&self, owner: &str, worker: &RemoteWorkerInfo) -> Option<(&str, &Session)> {
        let hosts = self.host_states();
        let find = |wanted: Option<&str>| {
            hosts
                .iter()
                .filter(|(name, _)| *name != owner && wanted.is_none_or(|w| w == *name))
                .find_map(|(name, st)| st.sessions.get(&worker.session_id).map(|s| (*name, s)))
        };
        find(Some(&worker.host)).or_else(|| find(None))
    }

    fn remote_links(&self) -> Vec<RemoteLink> {
        let mut out = Vec::new();
        for (owner, state) in self.host_states() {
            for worker in &state.remote_workers {
                let Some(parent) = worker.parent.as_ref().filter(|p| is_live(state, p)) else {
                    continue;
                };
                let known = self.worker_session(owner, worker);
                if known.is_some_and(|(_, s)| !s.status.is_live()) {
                    continue;
                }
                let sid = worker.session_id.clone();
                let known = known.map(|(host, _)| {
                    let connected = self
                        .hosts
                        .get(host)
                        .is_some_and(|h| h.status == HostStatus::Connected);
                    ((host.to_string(), sid.clone()), connected)
                });
                let (child, shadow) = match known {
                    Some((row, true)) => (row, None),
                    other => ((owner.to_string(), sid), other.map(|(row, _)| row)),
                };
                out.push(RemoteLink {
                    parent: (owner.to_string(), parent.clone()),
                    child,
                    shadow,
                });
            }
        }
        out
    }

    fn tree_parent(&self, row: &Row, links: &[RemoteLink]) -> Option<Row> {
        let state = self.state_for_host(&row.0).unwrap_or(&self.state);
        let local = state
            .sessions
            .get(&row.1)
            .and_then(|s| s.parent.as_ref())
            .filter(|p| state.sessions.contains_key(*p));
        match local {
            Some(parent) => Some((row.0.clone(), parent.clone())),
            None => links
                .iter()
                .find(|l| l.child == *row)
                .map(|l| l.parent.clone()),
        }
    }

    /// The parent of each of `rows`, following cross-host spawns.
    pub(crate) fn tree_parents(&self, rows: &[Row]) -> Vec<Option<Row>> {
        let links = self.remote_links();
        rows.iter()
            .map(|row| self.tree_parent(row, &links))
            .collect()
    }

    /// Parents of `row`, nearest first.
    fn ancestors(&self, row: &Row, links: &[RemoteLink]) -> Vec<Row> {
        std::iter::successors(self.tree_parent(row, links), |r| self.tree_parent(r, links))
            .take(MAX_DEPTH)
            .collect()
    }

    pub(crate) fn tree_depth(&self, row: &Row) -> usize {
        self.ancestors(row, &self.remote_links()).len()
    }

    /// `(host, project root)` of the group that lists `row`: that of its topmost ancestor.
    pub(crate) fn tree_root_project(&self, row: &Row) -> Option<(String, String)> {
        let (host, id) = self.ancestors(row, &self.remote_links()).pop()?;
        let state = self.state_for_host(&host).unwrap_or(&self.state);
        let root = state.sessions.get(&id)?.project_root().to_string();
        Some((host, root))
    }

    /// Moves every cross-host worker (with its own children) behind its parent's subtree,
    /// whichever group or filter it came from. Rows of absent parents stay put.
    pub(crate) fn nest_remote_workers(&self, groups: &mut [&mut Vec<Row>]) {
        let links = self.remote_links();
        for link in &links {
            if !groups.iter().any(|g| g.contains(&link.parent)) {
                continue;
            }
            let mut moved = Vec::new();
            for group in groups.iter_mut() {
                group.retain(|row| {
                    if link.shadow.as_ref() == Some(row) {
                        return false;
                    }
                    let belongs =
                        *row == link.child || self.ancestors(row, &links).contains(&link.child);
                    if belongs {
                        moved.push(row.clone());
                    }
                    !belongs
                });
            }
            if moved.is_empty() {
                moved.push(link.child.clone());
            }
            for group in groups.iter_mut() {
                let Some(at) = group.iter().position(|r| *r == link.parent) else {
                    continue;
                };
                let subtree = group
                    .iter()
                    .skip(at + 1)
                    .take_while(|r| self.ancestors(r, &links).contains(&link.parent))
                    .count();
                let end = at + 1 + subtree;
                group.splice(end..end, moved);
                break;
            }
        }
    }

    /// Whether `(host, id)` stands in for a worker whose own host cannot show it.
    pub(crate) fn is_remote_placeholder(&self, host: &str, id: &str) -> bool {
        let state = self.state_for_host(host).unwrap_or(&self.state);
        !state.sessions.contains_key(id) && state.remote_workers.iter().any(|w| w.session_id == id)
    }

    /// Whether `(host, id)` is a worker listed under a parent on another host.
    pub(crate) fn is_nested_remote(&self, host: &str, id: &str) -> bool {
        self.remote_links()
            .iter()
            .any(|l| l.child.0 == host && l.child.1 == id && l.parent.0 != host)
    }

    /// The session shown on a sidebar row; synthesized for placeholder rows.
    pub(crate) fn row_session(&self, host: &str, id: &str) -> Option<Cow<'_, Session>> {
        let state = self.state_for_host(host).unwrap_or(&self.state);
        if let Some(s) = state.sessions.get(id) {
            return Some(Cow::Borrowed(s));
        }
        let worker = state.remote_workers.iter().find(|w| w.session_id == id)?;
        let parent = state.sessions.get(worker.parent.as_ref()?)?;
        let status = self
            .worker_session(host, worker)
            .map_or(SessionStatus::Idle, |(_, s)| s.status);
        Some(Cow::Owned(Session {
            id: worker.session_id.clone(),
            label: format!("{}@{}", worker.label, worker.host),
            status,
            parent: None,
            scratch: worker.scratch,
            cwd: parent.cwd.clone(),
            repo_root: parent.repo_root.clone(),
            branch: None,
            model: None,
            cost: Default::default(),
            status_note: None,
            context: None,
            native_id: None,
            budget_usd: None,
            over_budget: false,
            limit_hit: None,
            token_limit: None,
            token_limit_manual: false,
            handed_off_to: None,
            effort: None,
            slash_commands: Vec::new(),
            command_info: Vec::new(),
            active_tools: Vec::new(),
            bg_procs: Vec::new(),
            tool_calls: 0,
            ended_ms: None,
            channels: Default::default(),
            ..parent.clone()
        }))
    }

    /// Sessions of the collaboration tree with their parents: the active host's visible
    /// sessions plus the cross-host workers listed under them.
    pub(crate) fn collab_rows(&self) -> Vec<(Cow<'_, Session>, Option<SessionId>)> {
        let links = self.remote_links();
        self.visible_sessions()
            .into_iter()
            .filter(|row| {
                row.0 == self.active_host
                    || self
                        .ancestors(row, &links)
                        .iter()
                        .any(|a| a.0 == self.active_host)
            })
            .filter_map(|row| {
                let parent = self.tree_parent(&row, &links).map(|(_, id)| id);
                let session = self.row_session(&row.0, &row.1)?;
                Some((session, parent))
            })
            .collect()
    }
}

fn is_live(state: &State, id: &str) -> bool {
    state.sessions.get(id).is_some_and(|s| s.status.is_live())
}
