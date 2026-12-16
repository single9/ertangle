//! Settles agent permission requests by rule, and remembers what a person approved for the
//! rest of a session.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use ertangle_core::{
    grant_keys, Decision, PermissionPolicy, PermissionRequest, PolicyEngine, RiskContext, Session,
    SessionId, Verdict,
};

use crate::{config, lock, Shared};

/// Loads the permission rules from `policy.toml` in the config directory. Repo rules are layered
/// per session and never loaded here, where they would apply to every project.
pub fn load_policy(config_dir: &Path) -> PolicyEngine {
    fs::read_to_string(config_dir.join("policy.toml")).map_or_else(
        |_| PolicyEngine::default(),
        |src| PolicyEngine::parse_toml(&src),
    )
}

/// Repo-level `.ertangle/policy.toml`; returns empty rules if absent.
pub(crate) fn load_local_policy(dir: &Path) -> PolicyEngine {
    match fs::read_to_string(config::repo_local_file(dir, "policy.toml")) {
        Ok(src) => PolicyEngine::parse_toml(&src),
        Err(_) => PolicyEngine {
            allow: vec![],
            deny: vec![],
        },
    }
}

/// Where the session's commands run, to tell its own files from everything else.
fn risk_context(session: Option<&Session>) -> RiskContext {
    let mut roots: Vec<String> = Vec::new();
    for dir in session
        .iter()
        .flat_map(|s| std::iter::once(&s.cwd).chain(s.repo_root.as_ref()))
    {
        // The project may be reached through a symlink; agents use either spelling.
        let resolved = fs::canonicalize(dir).map(|p| p.to_string_lossy().into_owned());
        for root in std::iter::once(dir.clone()).chain(resolved) {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    RiskContext {
        home: std::env::var("HOME").unwrap_or_default(),
        cwd: session.map(|s| s.cwd.clone()).unwrap_or_default(),
        roots,
    }
}

/// Turns what the rules say into a decision; `None` means a person has to answer.
pub(crate) fn decide(verdict: &Verdict, session_policy: PermissionPolicy) -> Option<Decision> {
    match (verdict, session_policy) {
        (Verdict::Deny, _) => Some(Decision::Deny),
        (_, PermissionPolicy::Bypass) => Some(Decision::AllowAlways),
        (Verdict::Allow, _) | (Verdict::Pass, PermissionPolicy::Auto) => Some(Decision::Allow),
        (Verdict::Confirm, _) | (Verdict::Pass, PermissionPolicy::Ask) => None,
    }
}

impl Shared {
    /// Settles a request by the rules, earlier approvals and the session policy; `None` means
    /// ask a person.
    pub(crate) fn auto_decision(&self, sid: &SessionId, p: &PermissionRequest) -> Option<Decision> {
        let (session, policy, granted) = {
            let inner = lock(&self.inner);
            let granted: HashSet<String> = inner.grants.get(sid).cloned().unwrap_or_default();
            let session = inner.state.sessions.get(sid).cloned();
            (session, inner.policy.clone(), granted)
        };
        let policy = match &session {
            Some(s) => policy.merged_with(&load_local_policy(Path::new(
                s.repo_root.as_deref().unwrap_or(&s.cwd),
            ))),
            None => policy,
        };
        let ctx = risk_context(session.as_ref());
        let verdict = policy.review(&p.title, &p.detail, &ctx, &granted);
        decide(&verdict, session.map(|s| s.permission).unwrap_or_default())
    }

    /// Remembers a request approved with "always" until its session ends.
    pub(crate) fn remember_approval(&self, req: &str) {
        let (request, session) = {
            let inner = lock(&self.inner);
            let Some(request) = inner.state.pending_permissions.get(req).cloned() else {
                return;
            };
            let session = inner.state.sessions.get(&request.session).cloned();
            (request, session)
        };
        let keys = grant_keys(
            &request.title,
            &request.detail,
            &risk_context(session.as_ref()),
        );
        lock(&self.inner)
            .grants
            .entry(request.session)
            .or_default()
            .extend(keys);
    }
}
