//! Settles agent permission requests by rule, and remembers what a person approved for the
//! rest of a session.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ertangle_core::{
    grant_keys, redact_secrets, Decision, Denial, Event, MsgKind, PermissionPolicy,
    PermissionRequest, PolicyEngine, RiskContext, RiskKind, Session, SessionId, Target, Verdict,
};
use tr::tr;

use crate::{config, lock, Shared};

/// How long a request may wait before the parent session hears about it.
const WAITING_NOTICE_DELAY: Duration = Duration::from_secs(120);
/// How much of a request the notice quotes.
const WAITING_NOTICE_DETAIL: usize = 160;

/// Told to an agent whose request a person refused.
pub(crate) const DENIED_BY_USER: &str =
    "Denied by the user. Do not retry it or work around it; ask what they want instead.";
/// Told to an agent whose request nobody answered in time.
pub(crate) const DENIED_UNANSWERED: &str = "Nobody answered the approval request within 5 minutes, so it was denied. The user has not refused it: tell them what needs approval, and try again when they are back.";

/// A settled request, and why when it was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ruling {
    pub(crate) decision: Decision,
    pub(crate) denial: Option<Denial>,
}

/// Explains a refusal to the agent, so that it neither retries nor works around it.
pub(crate) fn denial_for_agent(denial: &Denial) -> String {
    match denial {
        Denial::Forbidden(risk) => format!(
            "Denied by a built-in ertangle rule: deleting the root, home or a system directory and formatting a disk are never allowed (here: {}). No setting or approval changes that. Do not look for another way; if it is really needed, ask the user to do it themselves.",
            risk.target
        ),
        Denial::Risk(risk) => format!(
            "Denied by an ertangle setting ([risks] in policy.toml): the user does not allow {} (here: {}). Do not work around it; if the task needs this, tell the user, who can change it in :settings.",
            risk_for_agent(risk.kind),
            risk.target
        ),
        Denial::Rule(rule) => format!(
            "Denied by the ertangle deny rule `{rule}` in policy.toml. Do not work around it; if the task needs this, tell the user, who can change the rule."
        ),
    }
}

fn risk_for_agent(kind: RiskKind) -> &'static str {
    match kind {
        RiskKind::Destroy => "deleting a system or home directory or formatting a disk",
        RiskKind::Delete => "deleting directories outside the project",
        RiskKind::ForcePush => "force pushes",
        RiskKind::SshKey => "access to SSH keys",
    }
}

/// Names a risky operation the way the settings panel does.
pub fn risk_for_people(kind: RiskKind) -> String {
    match kind {
        RiskKind::Destroy => tr!("刪除系統或家目錄、格式化磁碟"),
        RiskKind::Delete => tr!("刪除專案外的目錄"),
        RiskKind::ForcePush => tr!("強制 push"),
        RiskKind::SshKey => tr!("存取 SSH 金鑰"),
    }
}

/// Explains a refusal to people reading the session.
fn denial_for_people(denial: &Denial) -> String {
    match denial {
        Denial::Forbidden(risk) => tr!(
            "已拒絕：內建規則禁止刪除系統或家目錄以及格式化磁碟 ({target})，無法放行",
            target = risk.target
        ),
        Denial::Risk(risk) => tr!(
            "已拒絕：核准規則不允許{what} ({target})，可在 :settings 調整",
            what = risk_for_people(risk.kind),
            target = risk.target
        ),
        Denial::Rule(rule) => tr!(
            "已拒絕：符合 policy.toml 的 deny 規則「{rule}」，可修改該規則放行",
            rule = rule
        ),
    }
}

/// Reads a rules file; `None` when there is none.
fn read_rules(path: &Path) -> Option<Result<PolicyEngine, String>> {
    let src = fs::read_to_string(path).ok()?;
    Some(PolicyEngine::parse_toml(&src).map_err(|e| format!("{}: {e}", path.display())))
}

/// Loads the permission rules from `policy.toml` in the config directory. Repo rules are layered
/// per session and never loaded here, where they would apply to every project.
pub fn load_policy(config_dir: &Path) -> Result<PolicyEngine, String> {
    read_rules(&config_dir.join("policy.toml")).unwrap_or_else(|| Ok(PolicyEngine::default()))
}

/// Repo-level `.ertangle/policy.toml`; returns empty rules if absent.
pub fn load_local_policy(dir: &Path) -> Result<PolicyEngine, String> {
    read_rules(&config::repo_local_file(dir, "policy.toml"))
        .unwrap_or_else(|| Ok(PolicyEngine::empty()))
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
pub(crate) fn decide(verdict: Verdict, session_policy: PermissionPolicy) -> Option<Ruling> {
    let decision = match (verdict, session_policy) {
        (Verdict::Deny(denial), _) => {
            return Some(Ruling {
                decision: Decision::Deny,
                denial: Some(denial),
            })
        }
        (_, PermissionPolicy::Bypass) => Decision::AllowAlways,
        (Verdict::Allow, _) | (Verdict::Pass, PermissionPolicy::Auto) => Decision::Allow,
        (Verdict::Confirm, _) | (Verdict::Pass, PermissionPolicy::Ask) => return None,
    };
    Some(Ruling {
        decision,
        denial: None,
    })
}

impl Shared {
    /// The global rules as they are in the file now, so that edits apply without a restart. A
    /// broken file leaves the last good rules in place.
    fn global_policy(&self) -> PolicyEngine {
        let (dir, current) = {
            let inner = lock(&self.inner);
            (inner.policy_dir.clone(), inner.policy.clone())
        };
        let Some(dir) = dir else {
            return current;
        };
        match load_policy(&dir) {
            Ok(policy) => {
                lock(&self.inner).policy = policy.clone();
                policy
            }
            Err(e) => {
                tracing::warn!("{}", tr!("無法讀取權限規則，沿用先前的規則：{e}", e = e));
                current
            }
        }
    }

    /// The rules for a session with those of its project on top, what was already approved, and
    /// where its commands run.
    fn session_rules(
        &self,
        sid: &SessionId,
    ) -> (PolicyEngine, HashSet<String>, RiskContext, PermissionPolicy) {
        let mut policy = self.global_policy();
        let (session, granted) = {
            let inner = lock(&self.inner);
            let granted: HashSet<String> = inner.grants.get(sid).cloned().unwrap_or_default();
            (inner.state.sessions.get(sid).cloned(), granted)
        };
        if let Some(s) = &session {
            match load_local_policy(Path::new(s.repo_root.as_deref().unwrap_or(&s.cwd))) {
                Ok(local) => policy = policy.merged_with(&local),
                Err(e) => tracing::warn!("{}", tr!("略過專案的權限規則：{e}", e = e)),
            }
        }
        let ctx = risk_context(session.as_ref());
        let permission = session.map(|s| s.permission).unwrap_or_default();
        (policy, granted, ctx, permission)
    }

    /// Settles a request by the rules, earlier approvals and the session policy; `None` means
    /// ask a person.
    pub(crate) fn auto_decision(&self, sid: &SessionId, p: &PermissionRequest) -> Option<Ruling> {
        let (policy, granted, ctx, permission) = self.session_rules(sid);
        decide(
            policy.review(&p.title, &p.detail, &ctx, &granted),
            permission,
        )
    }

    /// Emits that a rule settled the request.
    pub(crate) fn emit_ruling(self: &Arc<Self>, sid: &SessionId, req: &str, ruling: &Ruling) {
        self.emit(Event::PermissionResolved {
            session: sid.clone(),
            req: req.to_string(),
            decision: ruling.decision,
            reason: ruling.denial.as_ref().map(denial_for_people),
        });
    }

    /// Puts a request to the user, and tells the parent session if it stays unanswered.
    pub(crate) fn request_approval(self: &Arc<Self>, mut request: PermissionRequest) {
        let req = request.req.clone();
        if !request.once_only {
            let (policy, granted, ctx, _) = self.session_rules(&request.session);
            request.risks =
                policy.risks_to_confirm(&request.title, &request.detail, &ctx, &granted);
        }
        self.emit(Event::PermissionRequested { request });
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            std::thread::sleep(WAITING_NOTICE_DELAY);
            if let Some(shared) = weak.upgrade() {
                shared.report_waiting_approval(&req);
            }
        });
    }

    /// Tells the parent of a session that its request still waits for the user.
    pub(crate) fn report_waiting_approval(self: &Arc<Self>, req: &str) {
        let (request, session, expires) = {
            let inner = lock(&self.inner);
            let Some(request) = inner.state.pending_permissions.get(req).cloned() else {
                return;
            };
            let Some(session) = inner.state.sessions.get(&request.session).cloned() else {
                return;
            };
            (request, session, inner.approval_waiters.contains_key(req))
        };
        let Some(parent) = session.parent else {
            return;
        };
        let what = redact_secrets(&format!("{}: {}", request.title, request.detail));
        let mut quoted: String = what.chars().take(WAITING_NOTICE_DETAIL).collect();
        if quoted.len() < what.len() {
            quoted.push('…');
        }
        let then = if expires {
            "; denied automatically after 5 minutes"
        } else {
            ""
        };
        // The parent may be gone; the request stays visible to the user either way.
        let _ = self.deliver_message(
            Some(session.id.clone()),
            Target::Direct(parent),
            MsgKind::Chat,
            format!(
                "APPROVAL_WAITING {} {} has waited 2 minutes for the user to approve {quoted}{then}. Only the user can answer it: tell them, and do not have it done another way",
                session.id, session.label
            ),
            None,
        );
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
