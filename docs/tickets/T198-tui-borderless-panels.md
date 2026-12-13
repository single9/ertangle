# T198: Replace panel boxes with separators and a borderless input

Status: done

Priority: P3 / Scope: tui / Depends on: T197

## Problem

Every panel of the main screen is a full box, and neighbouring boxes put two border columns side by side. On a 100x24 terminal the boxes and the input take 5 rows and 4 columns that show no content:

```
┌ Sessions ──────────────┐┌ Transcript: [p01] worker-01 @ertangle/x · acp · 100% · md ─────────────┐
│⠼ worker-01             ││...                                                                     │
└────────────────────────┘└ opencode · $0.0000 · @ertangle/x ──────────────────────────────────────┘
┌ 輸入 (i 輸入 · ? 說明) ─────────────────────────────────────────────────────────────────────────────┐
│按 i 或 Enter 開始輸入，? 看說明                                                                      │
└────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

## Wanted

```
 Sessions                │ worker-01 · @ertangle/x · acp · 100%
 ⠼ worker-01             │ ...
                         │
─────────────────────────┴──────────────────────────────────────────────────────────────────────────
 › 按 i 或 Enter 開始輸入，? 看說明
 已連線 daemon   i 輸入   ? 說明   Space 選單   : 命令   q 離開
```

- Main panels (Sessions, Transcript, Diff, Worktrees, Tasks, Flow, the right Flow / Bus column, Grid cells) lose their boxes. Each keeps a one-row title; columns are divided by one vertical line, the right column's two panels by one horizontal line.
- The focused panel is shown by its title (accent colour, bold) instead of the border colour.
- What the Transcript's bottom border shows today (agent, cost, branch) moves into its title row; the project tag `[p01]` is dropped from the title when the scope is a single project.
- Input: one separator line above, then the text after a `›` prompt, growing with the text as today. States that colour the border now (nudge, modes such as `:` and `!`) colour the prompt and the separator instead. The hint that is the input's title today becomes the placeholder.
- Overlays keep their boxes: help, settings, pickers, question picker, which-key menu, QR popup, previews. They float over content and need the edge.
- Mouse: every stored area (`sessions_area`, `tab_areas`, `grid_areas`, `tasks_area`, `task_rows`, transcript selection and scroll areas) is recomputed for the new geometry; clicks, drags, wheel and text selection work as before. Selection must not include the separator column.
- Scrollbars keep a column of their own at the right edge of the panel.
- Themes: `border` and `border_focused` stay as the separator and overlay colours; no new required theme keys, so custom themes keep working.

## Out of scope

- The header (T197).
- Overlay styling.
- A setting to switch back to boxes. Add one only if the user asks after trying it.

## Order of work

1. Input box and its separator (smallest, own module `inputbox.rs`, `draw_input` about line 3751 of `draw.rs`).
2. Sessions and Transcript in the `Two` layout, with mouse areas.
3. `Three` layout right column, `Tabs` layout, Grid.
4. Diff, Worktrees, Tasks, Flow.

Each step is one commit that passes `ertangle check`, so the work can stop after any step and still be merged.

## Where

- `crates/ertangle-tui/src/draw.rs`: about 15 `Borders::ALL` blocks; the main-screen ones are `draw_sessions` (2578), `draw_transcript` (3326), `draw_diff` (3438), `draw_worktrees` (3490), `draw_bus` (3645), `draw_input` (3827). The rest are overlays and stay.
- `crates/ertangle-tui/src/tasks.rs`, `project.rs` (grid), `flow/draw.rs`, `flow/graph.rs`.
- `crates/ertangle-tui/src/mouse.rs`: hit testing against inner areas.
- Width maths that assume two border columns, e.g. `app.input_inner_w = width - 2` and "Borders take 2 columns" in `draw_sessions`.

## Risks

- Many tests assert on exact rows and on border cells; expect a large test diff. Do not weaken an assertion to make it pass: move it to the new geometry.
- Wide (CJK) text next to the separator: check truncation with `truncate_width` so a wide character is never cut by the line.

## Acceptance

- Tests for: content rows gained at 100x24 (at least 3 more rows of transcript than before), focus shown on the title, input states, mouse hits in every layout, selection excluding the separator.
- `docs/TUI-GUIDE.md` and `docs/TUI-GUIDE.zh-TW.md` updated; `CHANGELOG.md` entry; screenshots listed as out of date.
- `ertangle check` passes.

## Outcome

- The input's mode hint is the placeholder of an empty input and moves onto the separator line once there is text, so long hints (spawn target, pairing host) stay visible while typing.
- Focus: the center panel's title is focused unless the sidebar cursor is on a header or fold row (`sidebar_focus`), which focuses the Sessions title. Right-column panels are never focused.
- The Transcript title puts identity first and drops whole parts from the end when narrow; at 100 columns in the `Two` layout, permission, context and cost no longer fit. A click on the title row opens `:ps` when background processes run (the bottom border did this before).
- The Bus and the task detail use a top line carrying their title instead of a title row, so the horizontal divider and the title share one row.
- Grid cells keep a title coloured by selection / waiting / status, replacing the box colour.
- The bus overlay (narrow `Two` layout) draws the same left line as the right column.
- Out-of-date screenshots: `docs/images/tui-overview.png`, `tui-diff-review.png`, `tui-tasks.png`, `tui-quota.png`.
