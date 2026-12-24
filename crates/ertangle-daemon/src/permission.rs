//! Settles agent permission requests by rule, and remembers what a person approved for the
//! rest of a session.

use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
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
        RiskKind::Unclear => "commands it cannot read",
    }
}

/// Names a risky operation the way the settings panel does.
pub fn risk_for_people(kind: RiskKind) -> String {
    match kind {
        RiskKind::Destroy => tr!("刪除系統或家目錄、格式化磁碟"),
        RiskKind::Delete => tr!("刪除專案外的目錄"),
        RiskKind::ForcePush => tr!("強制 push"),
        RiskKind::SshKey => tr!("存取 SSH 金鑰"),
        RiskKind::Unclear => tr!("指令過於複雜或不完整，無法判斷會做什麼"),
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

/// Reads a rules file; `None` when there is none. One that exists but cannot be read is an error:
/// its `deny` rules must not be dropped in silence.
fn read_rules(path: &Path) -> Option<Result<PolicyEngine, String>> {
    let rules = match fs::read_to_string(path) {
        Ok(src) => PolicyEngine::parse_toml(&src),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return None;
        }
        Err(e) => Err(e.to_string()),
    };
    Some(rules.map_err(|e| format!("{}: {e}", path.display())))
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
pub(crate) fn risk_context(session: Option<&Session>) -> RiskContext {
    let mut roots: Vec<String> = Vec::new();
    for dir in session
        .iter()
        // A scratch session belongs to a project without owning any of its files.
        .flat_map(|s| std::iter::once(&s.cwd).chain(s.repo_root.as_ref().filter(|_| !s.scratch)))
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
        run_in: None,
    }
}

/// What a session's requests are judged by.
struct SessionRules {
    policy: PolicyEngine,
    granted: HashSet<String>,
    ctx: RiskContext,
    permission: PermissionPolicy,
    /// A rules file is broken and what it said is unknown, so a person answers everything.
    unreadable: Option<String>,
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
    /// Sets where the rules are read from, and takes those that held before the restart, in case
    /// the file is broken now.
    pub(crate) fn init_policy(&self, config_dir: &Path, state_dir: &Path) {
        let backup = state_dir.join("policy-last.toml");
        let last = read_rules(&backup).and_then(|rules| {
            rules
                .inspect_err(|e| tracing::warn!("{}", tr!("略過備份的權限規則：{e}", e = e)))
                .ok()
        });
        {
            let mut inner = lock(&self.inner);
            inner.policy = last;
            inner.policy_dir = Some(config_dir.to_path_buf());
            inner.policy_backup = Some(backup);
        }
        // Reports a broken file now rather than at the first request.
        if let Err(e) = self.global_policy() {
            tracing::warn!("{}", tr!("無法讀取權限規則，所有請求都會詢問：{e}", e = e));
        }
    }

    /// The global rules as they are in the file now, so that edits apply without a restart. A
    /// broken file leaves the last good rules in place; without any, the error is returned.
    fn global_policy(&self) -> Result<PolicyEngine, String> {
        let (dir, current) = {
            let inner = lock(&self.inner);
            (inner.policy_dir.clone(), inner.policy.clone())
        };
        let read = match dir {
            Some(dir) => load_policy(&dir),
            None => return Ok(current.unwrap_or_default()),
        };
        match (read, current) {
            (Ok(policy), current) => {
                if current.as_ref() != Some(&policy) {
                    self.keep_policy(&policy);
                }
                Ok(policy)
            }
            (Err(e), Some(current)) => {
                tracing::warn!("{}", tr!("無法讀取權限規則，沿用先前的規則：{e}", e = e));
                Ok(current)
            }
            (Err(e), None) => Err(e),
        }
    }

    /// Remembers rules that could be read, also for the next start.
    fn keep_policy(&self, policy: &PolicyEngine) {
        let backup = {
            let mut inner = lock(&self.inner);
            inner.policy = Some(policy.clone());
            inner.policy_backup.clone()
        };
        let Some(backup) = backup else {
            return;
        };
        let saved = toml::Table::try_from(policy)
            .map_err(anyhow::Error::from)
            .and_then(|table| config::write_toml_atomic(&backup, &table));
        if let Err(e) = saved {
            tracing::warn!("{}", tr!("無法備份權限規則：{e}", e = e));
        }
    }

    /// The rules for a session with those of its project on top, what was already approved, and
    /// where its commands run.
    fn session_rules(&self, sid: &SessionId) -> SessionRules {
        let (mut policy, mut unreadable) = match self.global_policy() {
            Ok(policy) => (policy, None),
            Err(e) => (PolicyEngine::empty(), Some(e)),
        };
        let (session, mut granted) = {
            let inner = lock(&self.inner);
            let granted: HashSet<String> = inner.grants.get(sid).cloned().unwrap_or_default();
            (inner.state.sessions.get(sid).cloned(), granted)
        };
        if let Some(s) = &session {
            match load_local_policy(Path::new(s.repo_root.as_deref().unwrap_or(&s.cwd))) {
                Ok(local) => policy = policy.merged_with(&local),
                Err(e) => {
                    tracing::warn!("{}", tr!("無法讀取專案的權限規則：{e}", e = e));
                    unreadable = Some(e);
                }
            }
        }
        let mut permission = session.as_ref().map(|s| s.permission).unwrap_or_default();
        if unreadable.is_some() {
            policy.allow.clear();
            // The rules may forbid what was approved earlier.
            granted.clear();
            permission = PermissionPolicy::Ask;
        }
        SessionRules {
            policy,
            granted,
            ctx: risk_context(session.as_ref()),
            permission,
            unreadable,
        }
    }

    /// Settles a request by the rules, earlier approvals and the session policy; `None` means
    /// ask a person.
    pub(crate) fn auto_decision(&self, sid: &SessionId, p: &PermissionRequest) -> Option<Ruling> {
        let mut rules = self.session_rules(sid);
        if p.once_only {
            rules.granted.clear();
        }
        let verdict = rules
            .policy
            .review(&p.title, &p.detail, &rules.ctx, &rules.granted);
        decide(verdict, rules.permission)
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
        let rules = self.session_rules(&request.session);
        request.risks = rules.policy.risks_to_confirm(
            &request.title,
            &request.detail,
            &rules.ctx,
            &rules.granted,
        );
        if !request.once_only {
            request.note = rules.unreadable.map(|e| {
                // The lines after the first quote the file.
                let e = e.lines().next().unwrap_or_default();
                tr!("核准規則無法讀取，修正前都會詢問 ({e})", e = e)
            });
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
        if session.parent.is_none() && session.remote_parent.is_none() {
            return;
        }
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
        let body = format!(
            "APPROVAL_WAITING {} {} has waited 2 minutes for the user to approve {quoted}{then}. Only the user can answer it: tell them, and do not have it done another way",
            session.id, session.label
        );
        self.tell_parent(&session, body);
    }

    /// Sends a message to the session that spawned this one, here or on another host. The parent
    /// may be gone; what happened stays visible on the session either way.
    pub(crate) fn tell_parent(self: &Arc<Self>, session: &Session, body: String) {
        let from = Some(session.id.clone());
        if let Some(parent) = session.parent.clone() {
            let _ = self.deliver_message(from, Target::Direct(parent), MsgKind::Chat, body, None);
            return;
        }
        let parent = Target::Direct("parent".into());
        let Some((project, to)) = self.reply_route(Some(&session.id), &parent) else {
            return;
        };
        let shared = Arc::clone(self);
        // Waits for the other host, which the caller must not.
        std::thread::spawn(move || {
            if let Err(e) = shared.send_cross(from, &to, MsgKind::Chat, body, None, &project) {
                tracing::warn!("{}", tr!("無法通知另一台主機上的父 session：{e}", e = e));
            }
        });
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
        // With an unknown target "always" means no more than "once", as the prompt says.
        if request.once_only || request.risks.iter().any(|r| !r.exact) {
            return;
        }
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
