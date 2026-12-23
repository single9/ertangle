# T228: Show a notice in the TUI when a new version is available

Status: ready-for-agent

Priority: P3 / Scope: TUI, config / Depends on: T227

## Problem

Users do not learn about new releases unless they look at GitHub.

## Evidence

- Releases are frequent: 15 tags from v1.4.0 (2026-11-24) to v1.16.0 (2026-12-23), sometimes two on one day. A notice for each would be shown almost every day.
- crates.io is published by hand after the GitHub release, and some versions were not found there (for example 1.14.0), so a cargo user could be told about a version they cannot install.
- The redirect of `releases/latest` has no dates. `api.github.com/repos/single9/ertangle/releases` has `published_at` and the crates.io API has `created_at`; neither needs a login.
- No outbound HTTP request made by ertangle itself was found, so this would be the first.

## Analysis / decisions

- On by default, with one setting to turn it off.
- Check only while a TUI is open, at most once a day across all TUIs. Send nothing that identifies the user or project.
- Show the notice once some newer version has been out for 3 days, but name the latest version, because that is what `update` installs.
- `cargo install` from crates.io and `cargo binstall` check crates.io; all others check GitHub.
- Source builds do not check and show nothing.
- Status bar only, no popup.

## Implementation

1. Fetch with `curl` or `wget` as `install.sh` does, off the UI thread and with a short timeout. Use a generic client name as the User-Agent. Ignore prereleases and yanked versions.
2. Store the time of the last check and its result in the state directory. A failed check also counts for the day and is only logged.
3. Status bar: "New version <version> · :update". After installation the T227 text replaces it.
4. Config `[update] check = true` (global only), also in `:settings`.

## Acceptance criteria

- Tests: no notice before 3 days; notice names the latest version; none for source builds, when turned off, or when already up to date.
- Tests: a second TUI on the same day does not check again; a failed or malformed response shows nothing.
- `docs/CONFIG*` says what is requested, how often and how to turn it off. `docs/TUI-GUIDE*` updated.
