# T197: Merge the header and the project strip into two rows

Status: done

Priority: P2 / Scope: tui / Depends on: T194

## Problem

The top of the TUI takes three rows and says the same thing several times:

```
 ertangle  p01  [Overview]   Diff (g)    Worktrees    Tasks    Flow (F)     3/3 live  · 0 tasks
  cost $0.0000  (0 in / 0 out)
 0 全部   1 p01 ●1   2 p02 ●1   3 p03 ●1
```

- The current project is named in the header badge, in the project strip and in the Transcript title.
- Two rows of tabs sit on top of each other in two styles: bracketed view tabs and filled project pills.
- The cost has a row of its own.

## Wanted

Two rows, projects first because they are the outer scope:

```
 0 全部   1 p01 ●1   2 p02 ●1   3 p03 ●1                                    3/3 live · 0 tasks · $0.00
 Overview   Diff   Worktrees   Tasks   Flow
```

- Row 1: the project strip on the left; session count, open tasks and cost on the right. The ` ertangle ` badge and the project badge next to it are removed.
- Row 2: the view tabs, drawn like the strip: the current view filled with the accent colour, the others muted text, no brackets. The key hints `(g)` and `(F)` leave the labels; they stay in the help panel and the `Space v` menu.
- Cost shows the total only (`$0.00`). The token counts (`in / out`) move to `:quota` or the status line of the selected session; report which.
- With fewer than two projects there is no strip: row 1 shows the project name as plain text on the left, so the header is still two rows.
- With a host filter or a multi-host scope, whatever the header badge shows today (`project @host`) must still be visible: on the current pill, or as text after the strip. Report the choice.
- Narrow terminals: the right-hand summary drops parts in this order: cost, tasks, session count. The strip keeps its own overflow rules (T194). The view tabs shorten to their first letters before anything is hidden.
- Mouse: clicking a project pill and a view tab works as before (`strip_areas`, `tab_areas`).
- The pending banner, `Tabs` layout session row and every overlay keep working; the main area gains one row.

## Out of scope

- Panel borders and the input box (T198).
- Changing keys.

## Where

- `crates/ertangle-tui/src/draw.rs`: top-level layout (`Constraint::Length(2)` header plus the strip row, about lines 43-52), `draw_header` (about line 2165).
- `crates/ertangle-tui/src/strip.rs`: `draw` gets a width that leaves room for the summary.
- `crates/ertangle-tui/src/mouse.rs`: header hit areas.

## Acceptance

- Tests: header is two rows with and without a strip; the project name appears once in the header; summary parts drop in the stated order at narrow widths; clicks on pills and view tabs still switch; multi-host scope still shows the host.
- `docs/TUI-GUIDE.md` and `docs/TUI-GUIDE.zh-TW.md` describe the new header; `CHANGELOG.md` entry; screenshots in `docs/images/` are out of date after this, list them in the report.
- `ertangle check` passes.

## Outcome

- Token counts (`in / out`) moved to the `:quota` panel as an all-sessions total line, next to the full-precision cost.
- The host filter shows as `@host` text after the strip (or after the project name when there is no strip); the current pill is unchanged.
- The strip may claim up to two thirds of the first row before the summary drops parts; past that it hides chips by its own rules.
- View tabs became clickable (`view_tab_areas`); there were no view-tab clicks before.
- Out-of-date screenshots: `docs/images/tui-overview.png`, `tui-diff-review.png`, `tui-tasks.png`, `tui-quota.png`.
