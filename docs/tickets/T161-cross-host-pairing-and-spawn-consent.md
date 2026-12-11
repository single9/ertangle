# T161: Cross-host pairing code, spawn consent on demand, and xhost controls in CLI/TUI/Web

Status: ready-for-agent

Priority: P2 / Scope: ertangle-daemon (xhost, xhost_spawn, handlers, web), ertangle-protocol, ertangle-tui (settings, commands, question UI), CLI (`src/cmd`) / Depends on: T154, T157, T160

## Problem

Receiving cross-host spawns requires hand-editing the receiver's global `config.toml`: `[cross_host].allow_spawn = true` and every project in `[cross_host].allow_projects`. None of these settings appear in the TUI settings panel or the Web UI, and the only CLI is `ertangle xhost-trust [--revoke <host>]`. A spawn to a project that is not allowlisted is rejected outright, so the user must SSH to the receiver, edit TOML, and retry.

Trust is granted by clicking "always allow this host" in a confirmation dialog. A click is easy to give reflexively, including for spawns an agent started on its own.

## Evidence

- `crates/ertangle-daemon/src/config.rs:458-492` `CrossHostCfg` (`allow_projects`, `allow_spawn`, `max_spawn_permission`; global config only, default deny).
- `crates/ertangle-daemon/src/xhost_spawn.rs` `handle_xhost_spawn_relay` (allow_spawn gate, `resolve_receive_project`, `validate_remote_spawn`, first-spawn prompt via `ask_user_question` with `XHOST_SPAWN_QUESTION_SESSION = "xhost-spawn"`), trusted hosts in `<state>/xhost_trusted_hosts.json` (`load_trusted_hosts` / `trust_host`, ~line 93-120).
- `crates/ertangle-daemon/src/handlers/mod.rs:353` `Request::XHostTrust`; CLI `src/cmd/session.rs:184` `cmd_xhost_trust`, `src/main.rs:561`.
- Session-less questions are already shown and answerable in the TUI (`crates/ertangle-tui/src/draw.rs:1835`) and on the Web UI Review page (`crates/ertangle-daemon/src/web.rs:1068-1100`, commit 25c15e6).
- TUI settings tabs: `crates/ertangle-tui/src/settings.rs:233` (no cross-host items).

## Analysis / decisions

- **Pairing code for first trust only, not per spawn.** Like Bluetooth pairing: once a host is paired, it stays trusted until revoked. Per-spawn codes would push users to disable the feature.
- **Flow.** Host A requests pairing with B (`ertangle xhost pair <host>`, `:xhost pair <host>`, or automatically on the first cross-host spawn to an unpaired host). B generates a 6-digit code and shows it, display only, on B's TUI and B's Web UI (so a phone with B's Web UI open can serve as the confirmation device). The user types the code on A (TUI prompt, CLI prompt, or A's Web UI). A sends it to B over the already authenticated connection; B verifies and records A as trusted.
- **Threat model.** The transport is already authenticated (remote token / T157 per-host keys). The code proves that a human who can see B's screen approved the pairing. An agent running on A cannot read B's screen and so cannot self-approve. It is a confirmation over an authenticated channel, not a key exchange, so no PAKE is needed here (see T162 for replacing token copy with a PAKE pairing).
- **Brute-force limits.** The code is 6 digits from a CSPRNG and expires after 60s. At most 3 attempts are allowed per code; a failure invalidates the code and a new pairing request is required. Compare in constant time. Audit `pair_request`, `pair_ok`, `pair_failed`, `pair_expired`.
- **Spawn consent on demand.** A spawn from a paired host to a project that is not allowlisted (or while `allow_spawn = false`) no longer fails immediately. B asks a session-less question with the options: allow once / always allow this project / deny. "Always" appends the project to `allow_projects` and sets `allow_spawn = true` in B's global config. Spawns from unpaired hosts are rejected with a hint to pair first. `bypass` stays forbidden and `max_spawn_permission` still caps the policy.
- **Unattended receiver.** If nobody answers within the existing spawn relay timeout, the spawn fails with a clear message. Nothing is approved by default.
- **Config writes.** Use the same read-modify-write approach as the existing TUI config edits (`Config::set_tui_*` / `edit_tui_table` in `config.rs`) for a `[cross_host]` table editor. `[cross_host]` stays global-only. Not confirmed: whether the daemon picks up `[cross_host]` changes without restart (`xhost_config()` re-reads the file on each call, which suggests yes). Verify and test.
- **Not done here:** replacing manual `remote.token` copy with pairing (T162); per-project trust per host (trust stays per host; the allowlist stays per project).

## Implementation

1. Protocol (additive, `serde(default)`): a pairing request from A to B, B's response containing a pairing id, and A's code submission with a result. B shows the code through the existing session-less question / notice path. If a new display-only kind is needed, add one; it must render in the TUI and on the Web UI and be dismissible.
2. Daemon (B): pairing state with an expiring code (`id -> code, origin_host, attempts, expires_at`). Verify and store the trusted host in the existing trusted-hosts file. Spawn consent question with the three options. Config writer for `[cross_host]` (`allow_spawn`, `allow_projects` add/remove, `max_spawn_permission`).
3. Daemon (A): `xhost pair <host>` request, plus an automatic pairing prompt when a spawn targets an unpaired host. Return a frame the TUI/CLI/Web can use to prompt for the code.
4. CLI: `ertangle xhost status | pair <host> | allow [path] [--spawn] | deny [path] | spawn on|off | trust [--revoke <host>]`. Keep `xhost-trust` as a hidden alias.
5. TUI: `:xhost ...` commands mirroring the CLI; a code-entry prompt; show B's pairing code as a session-less notice; a "Cross-host" section in the settings panel: allow remote spawn (toggle), max spawn permission (ask/auto), current project allowed (toggle), allowlisted projects and trusted hosts (remove).
6. Web UI: show B's pending pairing code prominently on the Review page (and as a notification badge) so a phone can read it. Answer spawn-consent questions there. Code entry on A's Web UI is optional if it fits the existing question flow.
7. i18n: `make i18n-extract`, fill `locales/en.po`.

## Acceptance criteria

- Pairing succeeds with the correct code. A wrong code fails, and after 3 failures or 60s the code is invalid. All outcomes are audited (daemon integration tests with the existing xhost test helpers).
- B's pairing code appears in B's TUI and B's Web UI (Web: test the rendered question/notice payload).
- A spawn from a paired host to a non-allowlisted project prompts on B. "Always allow" persists `allow_projects` and `allow_spawn`, and the next spawn needs no prompt. "Once" does not persist. "Deny" and timeout reject.
- A spawn from an unpaired host is rejected with a pairing hint. `bypass` is still rejected and `max_spawn_permission` still caps.
- The CLI `xhost` subcommands and TUI `:xhost` commands change `[cross_host]`, and the settings panel shows and edits the same values. Changes take effect without a daemon restart (tested).
- `make pre-commit` and `cargo test` for the touched crates pass.
