# T227: `ertangle update` installs the latest version for every installation method

Status: ready-for-agent

Priority: P2 / Scope: CLI, TUI, installer, release workflow / Depends on: T226

## Problem

There is no update command. Users have to remember how they installed ertangle and run that method again.

## Evidence

- `README.md`: install script, `cargo install` (crates.io or git), `cargo binstall`, manual download, `make install`.
- `install.sh` and `Makefile` both install to `~/.local/bin` by default, so the path alone does not tell a release binary from a local build.
- A cargo record can be stale: a development machine has `ertangle 1.6.0` in `~/.cargo/.crates2.json` while `PATH` finds a newer binary in `~/.local/bin`.
- `install.sh`: `verify_sha256` only warns when no SHA-256 tool exists, and the binary is written directly to its final path.
- No HTTP client crate (`reqwest`, `ureq`, `hyper`) is declared in the workspace.

## Analysis / decisions

- One command for everyone: `ertangle update`, and `:update` in the TUI. It installs without asking, because installing does not affect running sessions, and never restarts the daemon.
- Always the latest version. No version argument and no downgrade: an older version may not read data written by a newer one. `install.sh` with `VERSION` remains available.
- Only the local machine, also when the TUI shows a remote host.
- No MCP tool. An agent that runs `ertangle update` goes through the existing approval rules.
- SHA-256 only, the same trust as `install.sh` today. Release signatures are out of scope.
- Embed `install.sh` with `include_str!` so download and verification exist once and no HTTP dependency is added.

Installation method:

| Build marker | Cargo record for this binary | Method | Action |
| --- | --- | --- | --- |
| release | none | install script, manual download | run the embedded `install.sh` with `BINDIR` = directory of the binary |
| release | yes | `cargo binstall` | run `cargo binstall` |
| none | registry | `cargo install` | run `cargo install`; say first that it compiles and takes longer |
| none | git | `cargo install --git` | same, with the recorded URL and the latest release tag |
| none | local path, or none | source build | change nothing; say to update from source |

## Implementation

1. `release.yml` sets a build-time variable that marks release binaries; expose it as a constant.
2. Read the cargo record only from `<directory of the binary>/../.crates2.json`, which also covers `cargo install --root`. Pass the same root to cargo.
3. `install.sh`: write to a temporary file in `BINDIR`, then `mv` it over the target. Add a strict mode, used by `update`, that aborts when no SHA-256 tool is found.
4. `ertangle update`: stop early when already on the latest version. On success, print the installed version, the version the daemon still runs, and `ertangle restart`.
5. `:update` runs in the background and reports in the status bar; afterwards the bar shows "<version> installed · :restart" until the daemon runs the new version.
6. On any failure (network, checksum, unwritable directory, missing cargo tool) keep the old binary and print one line with the reason. Never call `sudo`.

## Acceptance criteria

- Tests cover each row of the table, a stale cargo record elsewhere, and an unreadable `.crates2.json`.
- Tests: a wrong checksum, a missing SHA-256 tool and an unwritable directory leave the old binary untouched.
- Updating while the daemon runs does not interrupt a session.
- `cargo package` includes `install.sh`, so builds from crates.io compile.
- `README*`, `docs/CLI*` and `docs/TUI-GUIDE*` updated.
