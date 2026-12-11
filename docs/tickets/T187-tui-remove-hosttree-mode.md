# T187: Remove the HostTree sidebar mode

Status: ready-for-agent

Priority: P2 / Scope: `crates/ertangle-tui/src/{app,draw,mouse,menu,input,settings}.rs`, tests, `docs/TUI-GUIDE*` / Depends on: T183

## Change

Remove `SidebarMode::HostTree` and every branch that serves it (`multi_host_project_groups`, `multi_host_hosts_ordered_all`, per-host collapse/ended-collapse state used only there, the toggle key, menu and settings entries). The sidebar keeps Scope mode with the host filter (`H`) and the cross-host worker nesting (`remote_tree.rs`). If `SidebarMode` ends up with one variant, remove the enum. Update `docs/TUI-GUIDE*` (both languages in sync) and CHANGELOG.

## Acceptance

No HostTree code paths, keys or strings remain; i18n catalogs updated; TUI tests pass.
