# T194: Project strip: see every project's state without opening the picker

Status: ready-for-agent

Priority: P2 / Scope: tui / Depends on: T193

## Problem

With sessions in several projects, the sidebar shows one project scope. To learn whether another project needs attention the user has to open the picker (`p`) or remember to check.

## Wanted

- One line listing the projects (the logical, cross-host ones the picker uses, plus "all"), shown only when there are two or more. It replaces the compact project switcher at the top of the sidebar; it is not a new layout mode. Put it where it has room (full width under the header is the likely place); it must work in every layout (`L`) and at narrow widths.
- Each project shows its state at a glance: sessions waiting for the user (question or permission prompt), failed or out of quota, and running. Waiting must be the most visible. A project gaining a waiting session while out of scope is the case this ticket exists for.
- The current scope is marked. Clicking a project switches scope; add keys for previous / next project if free ones exist (report the choice), and keep `p` / `P` / `H` unchanged.
- Overflow: shorten names, keep projects that need attention visible, show how many are hidden.
- Tests for the state summary, overflow and scope switching; update TUI-GUIDE (en + zh-TW) and CHANGELOG.
