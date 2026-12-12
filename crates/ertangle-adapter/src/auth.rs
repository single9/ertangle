//! Read-only, non-blocking local authentication probes for supported agents.

use ertangle_core::{now_millis, AgentKind, AuthState, AuthStatus};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Thirty minutes in milliseconds; credentials expiring within this window report [`AuthState::Expiring`].
const EXPIRING_WINDOW_MS: u64 = 30 * 60 * 1000;

/// Probes local authentication status for `kind` using the current process environment.
pub fn probe_auth(kind: &AgentKind) -> AuthStatus {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let is_macos = cfg!(target_os = "macos");
    probe_auth_in(
        kind,
        &home,
        &|k| std::env::var(k).ok(),
        now_millis(),
        is_macos,
    )
}

/// Probes local authentication status for all built-in agents that are installed on this machine.
pub fn probe_all_installed() -> Vec<AuthStatus> {
    AgentKind::builtins()
        .into_iter()
        .filter(crate::is_installed)
        .map(|kind| probe_auth(&kind))
        .collect()
}

/// Deterministic, dependency-injected auth probe for testing and cross-platform logic.
pub fn probe_auth_in(
    kind: &AgentKind,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now_ms: u64,
    is_macos: bool,
) -> AuthStatus {
    let agent = kind.id().to_string();
    let (state, detail) = match kind {
        AgentKind::ClaudeCode => probe_claude(home, env, now_ms, is_macos),
        AgentKind::Codex => probe_codex(home, env, now_ms, is_macos),
        AgentKind::Antigravity => probe_antigravity(home, env, now_ms, is_macos),
        AgentKind::Copilot => probe_copilot(home, env, is_macos),
        AgentKind::OpenCode => probe_opencode(home, env),
        AgentKind::Custom(_) => (
            AuthState::Unknown,
            Some("custom agent auth is not probed".to_string()),
        ),
    };
    AuthStatus {
        agent,
        state,
        detail,
        checked_ms: now_ms,
    }
}

fn non_empty_env<'a>(env: &dyn Fn(&str) -> Option<String>, keys: &'a [&'a str]) -> Option<&'a str> {
    keys.iter()
        .copied()
        .find(|k| env(k).map(|v| !v.trim().is_empty()).unwrap_or(false))
}

fn read_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn parse_epoch_ms(val: &Value) -> Option<u64> {
    let raw = val
        .as_u64()
        .or_else(|| val.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))?;
    // Heuristic: values below 10^10 are Unix seconds rather than milliseconds.
    if raw > 0 && raw < 10_000_000_000 {
        Some(raw.saturating_mul(1000))
    } else {
        Some(raw)
    }
}

fn classify_expiry(expires_at_ms: u64, now_ms: u64, source: &str) -> (AuthState, Option<String>) {
    if expires_at_ms < now_ms {
        (AuthState::Expired, Some(format!("{source} token expired")))
    } else if expires_at_ms.saturating_sub(now_ms) <= EXPIRING_WINDOW_MS {
        (
            AuthState::Expiring,
            Some(format!("{source} token expiring soon")),
        )
    } else {
        (AuthState::Ready, Some(format!("{source} credentials")))
    }
}

fn missing_or_macos_unknown(is_macos: bool, label: &str) -> (AuthState, Option<String>) {
    if is_macos {
        (
            AuthState::Unknown,
            Some(format!("{label} credentials may be in macOS Keychain")),
        )
    } else {
        (
            AuthState::Missing,
            Some(format!("no {label} credentials found")),
        )
    }
}

fn probe_claude(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now_ms: u64,
    is_macos: bool,
) -> (AuthState, Option<String>) {
    if let Some(var) = non_empty_env(env, &["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"]) {
        return (AuthState::Ready, Some(format!("env {var}")));
    }

    let creds_path = home.join(".claude").join(".credentials.json");
    if creds_path.is_file() {
        if let Some(json) = read_json(&creds_path) {
            let oauth = json.get("claudeAiOauth");
            // Claude renews the access token from the refresh token on its next start, so the
            // access token's expiry says nothing about whether the login still works.
            if non_empty_json_str(oauth.and_then(|o| o.get("refreshToken"))) {
                return (
                    AuthState::Ready,
                    Some(".credentials.json refresh token".to_string()),
                );
            }
            if let Some(exp) = oauth
                .and_then(|o| o.get("expiresAt"))
                .and_then(parse_epoch_ms)
            {
                return classify_expiry(exp, now_ms, ".credentials.json");
            }
        }
        return (
            AuthState::Ready,
            Some(".credentials.json present".to_string()),
        );
    }

    if home.join(".claude.json").is_file() {
        return (AuthState::Ready, Some(".claude.json present".to_string()));
    }

    missing_or_macos_unknown(is_macos, "Claude")
}

fn non_empty_json_str(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn probe_codex(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now_ms: u64,
    is_macos: bool,
) -> (AuthState, Option<String>) {
    if let Some(var) = non_empty_env(env, &["OPENAI_API_KEY"]) {
        return (AuthState::Ready, Some(format!("env {var}")));
    }

    let auth_path = match env("CODEX_HOME") {
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir).join("auth.json"),
        _ => home.join(".codex").join("auth.json"),
    };

    if let Some(json) = read_json(&auth_path) {
        if non_empty_json_str(json.get("OPENAI_API_KEY")) {
            return (
                AuthState::Ready,
                Some("auth.json OPENAI_API_KEY".to_string()),
            );
        }
        if let Some(tokens) = json.get("tokens") {
            let has_token = non_empty_json_str(tokens.get("access_token"))
                || non_empty_json_str(tokens.get("refresh_token"));
            if has_token {
                let exp = tokens
                    .get("expires_at")
                    .or_else(|| tokens.get("expiresAt"))
                    .or_else(|| json.get("expires_at"))
                    .and_then(parse_epoch_ms);
                if let Some(exp_ms) = exp {
                    return classify_expiry(exp_ms, now_ms, "codex auth.json");
                }
                return (AuthState::Ready, Some("codex auth.json tokens".to_string()));
            }
        }
    }

    missing_or_macos_unknown(is_macos, "Codex")
}

fn probe_antigravity(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    now_ms: u64,
    is_macos: bool,
) -> (AuthState, Option<String>) {
    if let Some(var) = non_empty_env(env, &["GEMINI_API_KEY", "GOOGLE_API_KEY"]) {
        return (AuthState::Ready, Some(format!("env {var}")));
    }

    let gemini_dir = home.join(".gemini");
    let agy_cli_dir = gemini_dir.join("antigravity-cli");

    // Check agy's own token file before legacy ~/.gemini/oauth_creds.json, because
    // an expired user-OAuth file from gemini-cli should not mask an active agy login
    // (such as GCP project-based login in antigravity-cli).
    let agy_token_path = agy_cli_dir.join("antigravity-oauth-token");
    if let Some(res) = probe_agy_oauth_token(&agy_token_path, now_ms) {
        return res;
    }

    if has_agy_gcp_project(&agy_cli_dir.join("settings.json")) {
        return (
            AuthState::Unknown,
            Some("antigravity gcp project configured".to_string()),
        );
    }

    let oauth_path = gemini_dir.join("oauth_creds.json");
    if oauth_path.is_file() {
        if let Some(json) = read_json(&oauth_path) {
            if let Some(exp) = json.get("expiry_date").and_then(parse_epoch_ms) {
                return classify_expiry(exp, now_ms, "oauth_creds.json");
            }
        }
        return (
            AuthState::Ready,
            Some("oauth_creds.json present".to_string()),
        );
    }

    if agy_cli_dir.is_dir() || gemini_dir.join("antigravity").is_dir() {
        return (
            AuthState::Unknown,
            Some("antigravity app-managed auth".to_string()),
        );
    }

    missing_or_macos_unknown(is_macos, "Antigravity")
}

fn probe_agy_oauth_token(path: &Path, now_ms: u64) -> Option<(AuthState, Option<String>)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(json) = serde_json::from_str::<Value>(trimmed) {
        let has_token = non_empty_json_str(json.get("token"))
            || non_empty_json_str(json.get("access_token"))
            || non_empty_json_str(json.get("refresh_token"));
        if !has_token {
            return None;
        }
        let auth_method = json
            .get("auth_method")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_refresh = non_empty_json_str(json.get("refresh_token"));
        let detail = match auth_method {
            Some(method) => format!("antigravity-oauth-token ({method})"),
            None => "antigravity-oauth-token present".to_string(),
        };
        // GCP project auth and refreshable tokens auto-renew short-lived access tokens,
        // so an access-token expiry timestamp should not mark them Expired.
        if auth_method == Some("gcp") || has_refresh {
            return Some((AuthState::Ready, Some(detail)));
        }
        let exp = json
            .get("expiry_date")
            .or_else(|| json.get("expires_at"))
            .or_else(|| json.get("expiresAt"))
            .and_then(parse_epoch_ms);
        if let Some(exp_ms) = exp {
            return Some(classify_expiry(exp_ms, now_ms, "antigravity-oauth-token"));
        }
        return Some((AuthState::Ready, Some(detail)));
    }

    // Non-JSON plain token string
    Some((
        AuthState::Ready,
        Some("antigravity-oauth-token present".to_string()),
    ))
}

fn has_agy_gcp_project(settings_path: &Path) -> bool {
    read_json(settings_path)
        .and_then(|json| {
            json.get("gcp")
                .and_then(|gcp| gcp.get("project"))
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
        })
        .unwrap_or(false)
}

fn probe_copilot(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    is_macos: bool,
) -> (AuthState, Option<String>) {
    if let Some(var) = non_empty_env(env, &["GITHUB_TOKEN", "GH_TOKEN", "COPILOT_GITHUB_TOKEN"]) {
        return (AuthState::Ready, Some(format!("env {var}")));
    }

    let cfg_dir = home.join(".config").join("github-copilot");
    if cfg_dir.join("hosts.json").is_file() || cfg_dir.join("apps.json").is_file() {
        return (
            AuthState::Ready,
            Some("github-copilot config present".to_string()),
        );
    }

    if home.join(".config").join("gh").join("hosts.yml").is_file() {
        return (
            AuthState::Ready,
            Some("gh CLI hosts.yml present".to_string()),
        );
    }

    if home.join(".copilot").is_dir() {
        return (
            AuthState::Unknown,
            Some("copilot CLI config present (keyring-managed auth)".to_string()),
        );
    }

    missing_or_macos_unknown(is_macos, "Copilot")
}

fn probe_opencode(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> (AuthState, Option<String>) {
    if let Some(var) = non_empty_env(
        env,
        &[
            "OPENCODE_API_KEY",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "OPENROUTER_API_KEY",
            "GROQ_API_KEY",
            "DEEPSEEK_API_KEY",
            "XAI_API_KEY",
            "MISTRAL_API_KEY",
        ],
    ) {
        return (AuthState::Ready, Some(format!("env {var}")));
    }

    if home
        .join(".local")
        .join("share")
        .join("opencode")
        .join("auth.json")
        .is_file()
    {
        return (
            AuthState::Ready,
            Some("opencode auth.json present".to_string()),
        );
    }

    (
        AuthState::Unknown,
        Some("opencode may use local or custom providers".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn mk_env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |k: &str| map.get(k).map(|v| (*v).to_string())
    }

    fn temp_home(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ertangle_auth_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp home");
        dir
    }

    #[test]
    fn claude_probe_covers_env_oauth_expiry_and_platform_fallback() {
        let home = temp_home("claude");
        let empty_env = mk_env(&[]);

        // Missing on Linux, Unknown on macOS
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &empty_env, 1_000_000, false).state,
            AuthState::Missing
        );
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &empty_env, 1_000_000, true).state,
            AuthState::Unknown
        );

        // Env overrides missing files
        let key_env = mk_env(&[("ANTHROPIC_API_KEY", "sk-ant-123")]);
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &key_env, 1_000_000, false).state,
            AuthState::Ready
        );

        // Credentials with expiresAt: Ready, Expiring, Expired
        let claude_dir = home.join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let now = 1_700_000_000_000u64;
        std::fs::write(
            claude_dir.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"expiresAt":{}}}}}"#, now + 3_600_000),
        )
        .unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &empty_env, now, false).state,
            AuthState::Ready
        );

        std::fs::write(
            claude_dir.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"expiresAt":{}}}}}"#, now + 600_000),
        )
        .unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &empty_env, now, false).state,
            AuthState::Expiring
        );

        std::fs::write(
            claude_dir.join(".credentials.json"),
            format!(r#"{{"claudeAiOauth":{{"expiresAt":{}}}}}"#, now - 1000),
        )
        .unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &empty_env, now, false).state,
            AuthState::Expired
        );

        // An expired access token is renewed from the refresh token, so the login still works.
        std::fs::write(
            claude_dir.join(".credentials.json"),
            format!(
                r#"{{"claudeAiOauth":{{"expiresAt":{},"refreshToken":"r"}}}}"#,
                now - 1000
            ),
        )
        .unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::ClaudeCode, &home, &empty_env, now, false).state,
            AuthState::Ready
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codex_probe_covers_env_codex_home_and_missing() {
        let home = temp_home("codex");
        let empty_env = mk_env(&[]);

        assert_eq!(
            probe_auth_in(&AgentKind::Codex, &home, &empty_env, 1_000, false).state,
            AuthState::Missing
        );
        assert_eq!(
            probe_auth_in(&AgentKind::Codex, &home, &empty_env, 1_000, true).state,
            AuthState::Unknown
        );

        let key_env = mk_env(&[("OPENAI_API_KEY", "sk-123")]);
        assert_eq!(
            probe_auth_in(&AgentKind::Codex, &home, &key_env, 1_000, false).state,
            AuthState::Ready
        );

        let custom_codex_home = home.join("custom_codex");
        std::fs::create_dir_all(&custom_codex_home).unwrap();
        std::fs::write(
            custom_codex_home.join("auth.json"),
            r#"{"tokens":{"access_token":"tok","refresh_token":"ref"}}"#,
        )
        .unwrap();
        let ch_str = custom_codex_home.to_string_lossy().to_string();
        let ch_pairs = [("CODEX_HOME", ch_str.as_str())];
        let ch_env = mk_env(&ch_pairs);
        assert_eq!(
            probe_auth_in(&AgentKind::Codex, &home, &ch_env, 1_000, false).state,
            AuthState::Ready
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn antigravity_copilot_opencode_and_custom_probes() {
        let home = temp_home("others");
        let empty_env = mk_env(&[]);
        let now = 1_700_000_000_000u64;

        // Antigravity
        assert_eq!(
            probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false).state,
            AuthState::Missing
        );
        std::fs::create_dir_all(home.join(".gemini").join("antigravity")).unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false).state,
            AuthState::Unknown
        );
        std::fs::write(
            home.join(".gemini").join("oauth_creds.json"),
            format!(r#"{{"expiry_date":{}}}"#, now - 1),
        )
        .unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false).state,
            AuthState::Expired
        );

        // Antigravity CLI: gcp.project in settings.json prevents expired oauth_creds.json from blocking
        let agy_cli_dir = home.join(".gemini").join("antigravity-cli");
        std::fs::create_dir_all(&agy_cli_dir).expect("create antigravity-cli dir");
        std::fs::write(
            agy_cli_dir.join("settings.json"),
            r#"{"gcp":{"project":"my-gcp-project","location":"us"}}"#,
        )
        .expect("write antigravity-cli settings.json");
        assert_eq!(
            probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false).state,
            AuthState::Unknown
        );

        // Antigravity CLI: antigravity-oauth-token with gcp auth_method reports Ready even if
        // oauth_creds.json or an access-token expiry_date is in the past
        std::fs::write(
            agy_cli_dir.join("antigravity-oauth-token"),
            format!(
                r#"{{"token":"tok-123","auth_method":"gcp","project_id":"my-gcp-project","expiry_date":{}}}"#,
                now - 1
            ),
        )
        .expect("write gcp antigravity-oauth-token");
        let status = probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false);
        assert_eq!(status.state, AuthState::Ready);
        assert_eq!(
            status.detail.as_deref(),
            Some("antigravity-oauth-token (gcp)")
        );

        // Antigravity CLI: non-gcp token without refresh_token respects expiry, and empty JSON falls back
        std::fs::write(
            agy_cli_dir.join("antigravity-oauth-token"),
            format!(r#"{{"token":"tok-123","expiry_date":{}}}"#, now - 1),
        )
        .expect("write expired antigravity-oauth-token");
        assert_eq!(
            probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false).state,
            AuthState::Expired
        );
        std::fs::write(agy_cli_dir.join("antigravity-oauth-token"), r#"{}"#)
            .expect("write empty antigravity-oauth-token");
        assert_eq!(
            probe_auth_in(&AgentKind::Antigravity, &home, &empty_env, now, false).state,
            AuthState::Unknown
        );

        // Copilot
        assert_eq!(
            probe_auth_in(&AgentKind::Copilot, &home, &empty_env, now, false).state,
            AuthState::Missing
        );
        std::fs::create_dir_all(home.join(".copilot")).unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::Copilot, &home, &empty_env, now, false).state,
            AuthState::Unknown
        );
        std::fs::create_dir_all(home.join(".config").join("gh")).unwrap();
        std::fs::write(
            home.join(".config").join("gh").join("hosts.yml"),
            "github.com:\n",
        )
        .unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::Copilot, &home, &empty_env, now, false).state,
            AuthState::Ready
        );
        let gh_env = mk_env(&[("GH_TOKEN", "ghp_xxx")]);
        assert_eq!(
            probe_auth_in(&AgentKind::Copilot, &home, &gh_env, now, false).state,
            AuthState::Ready
        );

        // OpenCode defaults to Unknown when empty, Ready when auth.json exists
        assert_eq!(
            probe_auth_in(&AgentKind::OpenCode, &home, &empty_env, now, false).state,
            AuthState::Unknown
        );
        std::fs::create_dir_all(home.join(".local/share/opencode")).unwrap();
        std::fs::write(home.join(".local/share/opencode/auth.json"), "{}").unwrap();
        assert_eq!(
            probe_auth_in(&AgentKind::OpenCode, &home, &empty_env, now, false).state,
            AuthState::Ready
        );

        // Custom
        assert_eq!(
            probe_auth_in(
                &AgentKind::Custom("aider".into()),
                &home,
                &empty_env,
                now,
                false
            )
            .state,
            AuthState::Unknown
        );

        let _ = std::fs::remove_dir_all(&home);
    }
}
