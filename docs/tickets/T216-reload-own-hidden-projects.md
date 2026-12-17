# T216: A TUI reads its own host's hidden projects only at startup

Status: ready-for-agent

Priority: P3 / Scope: tui / Depends on: -

## Problem

When a project is hidden or shown again in one TUI, other TUIs already open on the same host keep the old list until they restart. Remote hosts are updated live through `ProjectLists`.

## Evidence

- `crates/ertangle-tui/src/app.rs`: `hidden_projects` is filled from the config file when the app is created; the per-host lists of `ProjectLists` are used for remote hosts only.

## Implementation

- Apply the local daemon's `ProjectLists` to the local host as well, and keep a removal made in this TUI until the daemon confirms it.

## Acceptance criteria

- Test: a `ProjectLists` event from the local daemon changes the local picker and project strip, and does not bring back a project just removed here.
