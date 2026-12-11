//! `ertangle remotes` subcommands: manage the saved `[remotes]` entries in the global config.

use std::path::PathBuf;

use anyhow::{bail, Result};
use ertangle_daemon::config::{Config, RemoteHostCfg};
use tr::tr;

/// Inputs of `remotes add`.
pub(crate) struct AddArgs {
    pub(crate) name: String,
    pub(crate) addr: String,
    pub(crate) token: Option<String>,
    pub(crate) token_file: Option<PathBuf>,
    pub(crate) token_env: Option<String>,
    pub(crate) no_auto_connect: bool,
    pub(crate) default_cwd: Option<String>,
}

fn config_path() -> PathBuf {
    ertangle_daemon::config_dir().join("config.toml")
}

/// How the entry authenticates, for display.
fn token_source(cfg: &RemoteHostCfg) -> String {
    match (&cfg.token_file, &cfg.token_env) {
        (Some(f), _) => tr!("檔案 {path}", path = f),
        (None, Some(e)) => tr!("環境變數 {var}", var = e),
        (None, None) => tr!("無"),
    }
}

pub(crate) fn cmd_remotes_list(json: bool) -> Result<()> {
    let remotes = Config::load_file(&config_path()).remotes;
    if json {
        let val: serde_json::Map<String, serde_json::Value> = remotes
            .iter()
            .map(|(name, c)| {
                (
                    name.clone(),
                    serde_json::json!({
                        "addr": c.addr,
                        "via": c.via,
                        "token_file": c.token_file,
                        "token_env": c.token_env,
                        "enabled": c.enabled,
                        "auto_connect": c.auto_connect,
                        "default_cwd": c.default_cwd,
                    }),
                )
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&val)?);
        return Ok(());
    }
    if remotes.is_empty() {
        println!(
            "{}",
            tr!("設定檔中沒有遠端主機；用 `ertangle remotes add` 新增")
        );
        return Ok(());
    }
    for (name, c) in &remotes {
        let auto = if c.auto_connect {
            tr!("自動連線")
        } else {
            tr!("手動連線")
        };
        let state = if c.enabled { "" } else { " [disabled]" };
        println!(
            "{name}\t{}\t{auto}\t{}{state}",
            // A host without a listener is reached over the connection it keeps open to us.
            c.via.as_deref().unwrap_or(&c.addr),
            tr!("token：{src}", src = token_source(c))
        );
    }
    Ok(())
}

pub(crate) fn cmd_remotes_add(args: AddArgs) -> Result<()> {
    let (name, addr) = (args.name.clone(), args.addr.clone());
    let updated = add_remote_at(&config_path(), args)?;
    println!(
        "{}",
        if updated {
            tr!("已更新遠端主機 {name} ({addr})", name = name, addr = addr)
        } else {
            tr!("已新增遠端主機 {name} ({addr})", name = name, addr = addr)
        }
    );
    Ok(())
}

/// Writes the entry to the config at `path`; returns `true` when an existing entry was updated.
fn add_remote_at(path: &std::path::Path, args: AddArgs) -> Result<bool> {
    ertangle_daemon::config::validate_remote_entry(&args.name, &args.addr)
        .map_err(|e| anyhow::anyhow!(e))?;
    let existing = Config::load_file(path).remotes.get(&args.name).cloned();
    let updated = existing.is_some();
    // Start from the existing entry so unspecified settings (cwd, auto-connect) survive an update.
    let mut cfg = existing.unwrap_or(RemoteHostCfg {
        addr: String::new(),
        via: None,
        token: None,
        token_file: None,
        token_env: None,
        enabled: true,
        auto_connect: true,
        default_cwd: None,
        public_key: None,
    });
    cfg.addr = args.addr.clone();
    cfg.via = None;
    if let Some(t) = args
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let p = ertangle_daemon::config::write_remote_token_file(path, &args.name, t)?;
        cfg.token_file = Some(p.display().to_string());
        cfg.token_env = None;
    } else if let Some(f) = &args.token_file {
        cfg.token_file = Some(f.display().to_string());
        cfg.token_env = None;
    } else if let Some(e) = &args.token_env {
        cfg.token_env = Some(e.clone());
        cfg.token_file = None;
    }
    if args.no_auto_connect {
        cfg.auto_connect = false;
    }
    if let Some(cwd) = args.default_cwd {
        cfg.default_cwd = Some(cwd).filter(|c| !c.is_empty());
    }
    Config::save_remote(path, &args.name, &cfg)?;
    Ok(updated)
}

pub(crate) fn cmd_remotes_remove(name: &str) -> Result<()> {
    if !Config::remove_remote(&config_path(), name)? {
        bail!("{}", tr!("設定檔中沒有遠端主機 {name}", name = name));
    }
    println!(
        "{}",
        tr!("已移除遠端主機 {name} (token 檔保留)", name = name)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(name: &str, addr: &str) -> AddArgs {
        AddArgs {
            name: name.into(),
            addr: addr.into(),
            token: None,
            token_file: None,
            token_env: None,
            no_auto_connect: false,
            default_cwd: None,
        }
    }

    #[test]
    fn add_then_update_keeps_unspecified_fields_and_remove_deletes() {
        let dir = ertangle_test_support::temp_dir("ertangle-cli-remotes");
        let path = dir.join("config.toml");
        let mut first = args("gpu", "100.64.0.9:7420");
        first.token = Some("s3cret".into());
        first.no_auto_connect = true;
        first.default_cwd = Some("/srv/work".into());
        assert!(!add_remote_at(&path, first).unwrap());
        let saved = Config::load_file(&path).remotes["gpu"].clone();
        assert!(!saved.auto_connect);
        let token_file = saved.token_file.clone().unwrap();
        assert_eq!(
            std::fs::read_to_string(&token_file).unwrap().trim(),
            "s3cret"
        );

        // Updating only the address keeps token, cwd and auto_connect.
        assert!(add_remote_at(&path, args("gpu", "100.64.0.10:7420")).unwrap());
        let updated = Config::load_file(&path).remotes["gpu"].clone();
        assert_eq!(updated.addr, "100.64.0.10:7420");
        assert_eq!(updated.token_file.as_deref(), Some(token_file.as_str()));
        assert_eq!(updated.default_cwd.as_deref(), Some("/srv/work"));
        assert!(!updated.auto_connect);

        assert!(Config::remove_remote(&path, "gpu").unwrap());
        assert!(Config::load_file(&path).remotes.is_empty());
    }

    #[test]
    fn invalid_name_or_address_is_rejected_without_writing() {
        let dir = ertangle_test_support::temp_dir("ertangle-cli-remotes-bad");
        let path = dir.join("config.toml");
        assert!(add_remote_at(&path, args("local", "1.2.3.4:7420")).is_err());
        assert!(add_remote_at(&path, args("gpu", "noport")).is_err());
        assert!(Config::load_file(&path).remotes.is_empty());
    }
}
