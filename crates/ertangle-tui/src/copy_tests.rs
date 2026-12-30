//! Copying a mouse selection of the transcript, rendered as on screen.

use crate::app::App;
use crate::mouse::selection_text;
use crate::tests::{render_size, sample_app};
use ertangle_core::SessionStatus;

/// An app that has drawn `lines` as an idle session on a screen `width` columns wide.
fn drawn(lines: &[&str], width: u16) -> App {
    let mut app = sample_app(lines);
    if let Some(session) = app.state.sessions.get_mut("ses_test") {
        session.status = SessionStatus::Idle;
    }
    let _ = render_size(&mut app, width, 60);
    app
}

fn rows(app: &App) -> Vec<String> {
    app.md_cache.as_ref().map_or_else(Vec::new, |cache| {
        cache.lines.iter().map(crate::logical::plain_text).collect()
    })
}

/// Row and display column of the first occurrence of `needle`.
fn at(app: &App, needle: &str) -> (usize, usize) {
    let found = rows(app).iter().enumerate().find_map(|(row, text)| {
        let (head, _) = text.split_once(needle)?;
        Some((row, crate::columns::width(head)))
    });
    found.expect(needle)
}

/// Copy from the first column of `from` to the last column of `to`.
fn copy(app: &mut App, from: &str, to: &str) -> String {
    let start = at(app, from);
    let (row, col) = at(app, to);
    app.selection = Some((start, (row, col + crate::columns::width(to) - 1)));
    selection_text(app)
}

fn copy_all(app: &mut App) -> String {
    app.selection = Some(((0, 0), (rows(app).len(), 999)));
    selection_text(app)
}

#[test]
fn whole_lines_are_copied_as_markdown() {
    let source = [
        "## Title",
        "",
        "Some **bold** and [a link](https://example.com).",
        "- item `code`",
        "> quoted",
        "---",
        "| a | b |",
        "|:--|--:|",
        "| 1 | **2** |",
        "```rust",
        "fn main() {",
        "\tlet x = 1;",
        "}",
        "```",
        "",
        "```",
        "plain",
        "```",
        "end",
    ];
    let mut app = drawn(&source, 120);
    assert_eq!(copy_all(&mut app), source.join("\n"));
}

#[test]
fn a_part_of_a_line_is_copied_as_shown() {
    let mut app = drawn(&["## Title", "a **bold** word"], 120);
    assert_eq!(copy(&mut app, "itle", "itle"), "itle");
    assert_eq!(copy(&mut app, "bold", "word"), "bold word");
    assert_eq!(copy(&mut app, "Title", "bold"), "## Title\na bold");
}

#[test]
fn a_wrapped_paragraph_is_one_line() {
    let line = format!("start {}**finish**", "word ".repeat(40));
    let mut app = drawn(&[&line], 100);
    assert!(rows(&app).len() > 2);
    assert_eq!(copy_all(&mut app), line);

    let shown = line.replace("**", "");
    assert_eq!(copy(&mut app, "start", "finish"), line);
    let part = copy(&mut app, "art ", "finish");
    assert_eq!(part, shown["st".len()..]);
    // The last row of a line is not the whole line.
    let last = rows(&app).len() - 1;
    app.selection = Some(((last, 0), (last, 999)));
    let tail = selection_text(&app);
    assert!(
        tail.ends_with("word finish") && !tail.contains("**"),
        "{tail}"
    );
}

#[test]
fn marks_that_ertangle_adds_are_not_copied() {
    let mut app = drawn(
        &[
            "❯ ask **this**",
            "  and `that`",
            "» [reviewer] look",
            "⌘ /compact",
            "⎿ Compacted **all**",
            "⎿ ```sh",
            "⎿ ls",
            "⎿ ```",
            "done",
            "end",
        ],
        120,
    );
    let text = copy_all(&mut app);
    assert_eq!(
        text,
        "ask **this**\nand `that`\n[reviewer] look\n/compact\nCompacted **all**\n```sh\nls\n```\ndone\nend"
    );
    assert_eq!(copy(&mut app, "this", "that"), "this\nand `that`");

    let mut app = drawn(&["⋯ think **hard**"], 120);
    app.show_thoughts = true;
    app.md_cache = None;
    let _ = render_size(&mut app, 120, 60);
    assert_eq!(copy_all(&mut app), "think **hard**");
}

#[test]
fn control_characters_are_not_copied() {
    let mut app = drawn(&["\x1b[31mred\x1b[0m **x**\x07", "a\t**b**"], 120);
    assert_eq!(copy_all(&mut app), "red **x**\na\t**b**");
}

#[test]
fn a_cut_tool_row_gives_its_full_text() {
    let line = format!("▸ Bash {}end", "argument ".repeat(30));
    let mut app = drawn(&[&line], 100);
    assert!(rows(&app).iter().any(|row| row.ends_with('…')));
    assert_eq!(copy_all(&mut app), line);
}

const CODE: [&str; 7] = [
    "before",
    "```rust",
    "let one = 1;",
    "let two = 2;",
    "let three = 3;",
    "```",
    "after",
];

#[test]
fn code_on_its_own_has_no_fences() {
    let mut app = drawn(&CODE, 120);
    assert_eq!(
        copy(&mut app, "let one", "3;"),
        "let one = 1;\nlet two = 2;\nlet three = 3;"
    );
    assert_eq!(copy(&mut app, "two", "= 2"), "two = 2");
}

#[test]
fn fences_are_copied_around_a_selection_that_leaves_the_code() {
    let mut app = drawn(&CODE, 120);
    assert_eq!(
        copy(&mut app, "before", "two"),
        "before\n```rust\nlet one = 1;\nlet two"
    );
    // Started inside the block: its opening fence is not selected, so neither is the closing one.
    assert_eq!(
        copy(&mut app, "two", "after"),
        "two = 2;\nlet three = 3;\nafter"
    );
    assert_eq!(copy(&mut app, "rust", "3;"), CODE[1..6].join("\n"));

    let mut app = drawn(&["before", "```", "one", "two", "```", "after"], 120);
    assert_eq!(copy(&mut app, "before", "one"), "before\n```\none");
    assert_eq!(copy(&mut app, "one", "after"), "```\none\ntwo\n```\nafter");
    assert_eq!(copy(&mut app, "ne", "after"), "ne\ntwo\nafter");
    assert_eq!(copy(&mut app, "one", "two"), "one\ntwo");
}

#[test]
fn a_part_of_a_table_keeps_the_whole_rows_as_markdown() {
    let long = "long words ".repeat(15);
    let first = format!("| one | {long}|");
    let source = [
        "| name | value |",
        "|------|-------|",
        first.as_str(),
        "| two | short |",
        "after",
    ];
    let mut app = drawn(&source, 100);
    // Wrapped rows and the rule between them are drawn, but copied once or not at all.
    assert_eq!(copy_all(&mut app), source.join("\n"));
    assert_eq!(copy(&mut app, "two", "after"), source[3..].join("\n"));
    let (row, col) = at(&app, "two");
    app.selection = Some(((row, col + 1), (at(&app, "after").0, 999)));
    let tail = selection_text(&app);
    assert!(
        tail.starts_with("wo") && tail.ends_with("\nafter"),
        "{tail}"
    );
    assert!(!tail.contains("| two"), "{tail}");

    let head = copy(&mut app, "value", "two");
    // Started inside the header: that row is shown, the whole rows below it are Markdown.
    assert!(head.starts_with("value"), "{head}");
    assert!(
        head.contains(&format!("\n|------|-------|\n{first}\n")),
        "{head}"
    );
}

#[test]
fn fenced_command_output_streamed_is_the_same_as_at_once() {
    let mark = ertangle_core::COMMAND_OUTPUT_MARK;
    let mut output = vec!["intro".to_string(), "```rust".to_string()];
    output.extend((0..80).map(|i| format!("let x{i} = {i};")));
    output.push("```".to_string());
    let mut lines = vec![format!("{}/x", ertangle_core::COMMAND_PROMPT_MARK)];
    lines.extend(output.iter().map(|line| format!("{mark}{line}")));
    lines.extend((0..40).map(|i| format!("reply {i}")));

    let mut app = drawn(&[], 120);
    let id: ertangle_core::SessionId = "ses_test".into();
    app.md_cache = None;
    for (n, line) in lines.iter().enumerate() {
        app.state
            .transcripts
            .entry(id.clone())
            .or_default()
            .push_back(line.clone());
        crate::draw::update_transcript_cache(&mut app, &id, 80, 80);
        let (at_once, _, meta) = crate::draw::render_transcript_slice(
            lines.iter().take(n + 1),
            false,
            &app.transcript_filter(),
            crate::app::Now::default(),
            crate::draw::SliceLayout {
                width: 80,
                airy: app.airy,
                above: crate::draw::Above::default(),
                names: &crate::draw::sender_names(&app),
                slots: &Default::default(),
                first: 0,
            },
            &app.theme,
        );
        let cache = app.md_cache.as_ref().expect("cache");
        assert_eq!(cache.lines, at_once, "line {n}");
        assert_eq!(cache.row_meta, meta, "line {n}");
    }

    let text = copy_all(&mut app);
    let whole = format!("/x\n{}\nreply 0\n", output.join("\n"));
    assert!(text.starts_with(&whole), "{text}");
}

/// Copy between two display columns of the first row.
fn columns(app: &mut App, from: usize, to: usize) -> String {
    app.selection = Some(((0, from), (0, to)));
    selection_text(app)
}

#[test]
fn either_half_of_a_wide_character_selects_it() {
    let mut app = drawn(&["**你好**"], 120);
    for (from, to) in [(0, 2), (0, 3), (1, 2), (1, 3)] {
        assert_eq!(columns(&mut app, from, to), "**你好**", "{from}..{to}");
    }
    assert_eq!(columns(&mut app, 0, 1), "你");
    assert_eq!(columns(&mut app, 3, 3), "好");

    let mut app = drawn(&["，**x**。"], 120);
    assert_eq!(columns(&mut app, 1, 3), "，**x**。");
    assert_eq!(columns(&mut app, 2, 4), "x。");
}

fn with_thoughts(lines: &[&str], width: u16) -> App {
    let mut app = drawn(lines, width);
    app.show_thoughts = true;
    app.md_cache = None;
    let _ = render_size(&mut app, width, 60);
    app
}

#[test]
fn the_mark_of_a_thought_is_not_part_of_its_text() {
    let line = format!(
        "⋯ **think** {}[end](https://example.com/x)",
        "more ".repeat(30)
    );
    let mut app = with_thoughts(&[&line], 100);
    assert!(rows(&app).len() > 1);
    assert_eq!(copy(&mut app, "think", "end"), line["⋯ ".len()..]);
    let part = copy(&mut app, "hink", "more");
    assert!(part.starts_with("hink more"), "{part}");
    app.selection = Some(((0, 0), (0, 6)));
    assert_eq!(selection_text(&app), "think");

    // The link is still where it is drawn.
    let (row, col) = at(&app, "end");
    let links = app
        .md_cache
        .as_ref()
        .map_or(&[][..], |c| c.links.as_slice());
    assert!(
        links
            .iter()
            .any(|l| l.line == row && l.col_start == col && l.col_end == col + 3),
        "{links:?}"
    );

    let mut app = with_thoughts(&["⎿ ⋯ **deep**"], 100);
    assert_eq!(copy_all(&mut app), "**deep**");
    app.selection = Some(((0, 0), (0, 6)));
    assert_eq!(selection_text(&app), "dee");
}

#[test]
fn an_empty_block_between_selected_lines_keeps_its_fences() {
    let table = [
        "before", "```", "```", "| a |", "|---|", "```", "```", "after",
    ];
    let mut app = drawn(&table, 120);
    assert_eq!(copy_all(&mut app), table.join("\n"));
    assert_eq!(
        copy(&mut app, "fore", "after"),
        "fore\n```\n```\n| a |\n|---|\n```\n```\nafter"
    );
    assert_eq!(copy(&mut app, "before", "before"), "before");
    assert_eq!(copy(&mut app, "after", "after"), "after");

    let code = ["```", "one", "```", "```", "```", "two"];
    let mut app = drawn(&code, 120);
    assert_eq!(copy_all(&mut app), code.join("\n"));
}

#[test]
fn fences_are_copied_without_control_characters() {
    let mut app = drawn(&["```\x1b[31m\r", "one", "```\r", "end"], 120);
    assert_eq!(copy_all(&mut app), "```\none\n```\nend");
}

#[test]
fn command_output_that_looks_like_a_prompt_is_copied_as_printed() {
    let mut app = drawn(&["⎿ ❯ make", "⎿ » [x] y"], 120);
    assert_eq!(copy_all(&mut app), "❯ make\n» [x] y");
    assert_eq!(copy(&mut app, "make", "make"), "make");
    app.selection = Some(((0, 0), (0, 3)));
    assert_eq!(selection_text(&app), "❯");
}

mod prompt_times {
    use super::*;
    use ertangle_core::{Event, Record, COMMAND_PROMPT_MARK};
    use jiff::tz::TimeZone;
    use jiff::Timestamp;

    fn apply(app: &mut App, ts: u64, event: Event) {
        let seq = app.state.seq + 1;
        app.state.apply(&Record { seq, ts, event });
    }

    fn prompt(app: &mut App, ts: u64, text: &str) {
        let event = Event::UserPrompt {
            session: "ses_test".into(),
            text: text.into(),
            from: None,
            pending: false,
            sent_ms: None,
            shell: false,
        };
        apply(app, ts, event);
    }

    fn status(app: &mut App, ts: u64, status: SessionStatus) {
        let session = "ses_test".into();
        apply(app, ts, Event::SessionStatus { session, status });
    }

    /// A turn started by `text` at `sent` that has run for `took` ms, if it ended.
    fn turn(text: &str, sent: u64, took: Option<u64>, width: u16) -> App {
        let mut app = drawn(&[], width);
        prompt(&mut app, sent, text);
        status(&mut app, sent, SessionStatus::Busy);
        if let Some(took) = took {
            status(&mut app, sent + took, SessionStatus::Idle);
        }
        app
    }

    fn draw(app: &mut App, width: u16) -> String {
        let (term, _) = render_size(app, width, 40);
        let buf = term.backend().buffer();
        let rows = (0..buf.area.height).map(|y| {
            let cells = (0..buf.area.width).map(|x| buf[(x, y)].symbol());
            cells.collect::<String>()
        });
        rows.collect::<Vec<_>>().join("\n")
    }

    fn screen(app: &mut App, width: u16) -> String {
        app.md_cache = None;
        app.grid_cache.clear();
        draw(app, width)
    }

    /// The row of the screen that holds `needle`.
    fn row(screen: &str, needle: &str) -> String {
        let row = screen.lines().find(|row| row.contains(needle));
        row.expect(needle).to_string()
    }

    fn formatted(ms: u64, format: &str) -> String {
        let at = Timestamp::from_millisecond(i64::try_from(ms).unwrap()).unwrap();
        at.to_zoned_datetime(TimeZone::system())
            .strftime(format)
            .to_string()
    }

    fn now() -> u64 {
        ertangle_core::now_millis()
    }

    #[test]
    fn a_folded_prompt_keeps_its_time() {
        let sent = now();
        let text: Vec<String> = (0..20).map(|n| format!("line {n}")).collect();
        let mut app = turn(&text.join("\n"), sent, Some(5_000), 120);
        let shown = screen(&mut app, 120);
        assert!(!shown.contains("line 19"), "not folded: {shown}");
        let first = row(&shown, "line 0");
        let expected = format!("{} · 5s", formatted(sent, "%H:%M"));
        assert!(first.contains(&expected), "{first}");
    }

    #[test]
    fn a_folded_prompt_after_a_cached_prefix_keeps_its_time() {
        let sent = now();
        let mut app = turn("first", sent, None, 120);
        for i in 0..80 {
            let event = Event::Output {
                session: "ses_test".into(),
                text: format!("reply {i}\n\n"),
            };
            apply(&mut app, sent, event);
        }
        status(&mut app, sent + 1_000, SessionStatus::Idle);
        let _ = screen(&mut app, 120);
        assert!(app.md_cache.as_ref().unwrap().prefix_raw_len > 1);
        let text: Vec<String> = (0..20).map(|n| format!("line {n}")).collect();
        prompt(&mut app, sent + 10_000, &text.join("\n"));
        status(&mut app, sent + 10_000, SessionStatus::Busy);
        status(&mut app, sent + 17_000, SessionStatus::Idle);
        // Not held back by the debounce.
        let long_ago = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1));
        app.last_rebuild = long_ago.unwrap();
        let added = draw(&mut app, 120);
        assert!(!added.contains("line 19"), "not folded: {added}");
        assert!(row(&added, "line 0").contains("· 7s"), "{added}");
        assert_eq!(added, screen(&mut app, 120));
    }

    #[test]
    fn rows_added_to_the_cache_show_the_same_times_as_a_full_build() {
        let sent = now();
        let mut app = turn("first", sent, Some(5_000), 120);
        let _ = screen(&mut app, 120);
        prompt(&mut app, sent + 10_000, "second");
        status(&mut app, sent + 10_000, SessionStatus::Busy);
        status(&mut app, sent + 17_000, SessionStatus::Idle);
        // Not held back by the debounce.
        let long_ago = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(1));
        app.last_rebuild = long_ago.unwrap();
        let added = draw(&mut app, 120);
        assert!(row(&added, "second").contains("· 7s"), "{added}");
        assert_eq!(added, screen(&mut app, 120));
    }

    #[test]
    fn switching_project_applies_its_prompt_time_setting() {
        let dir = ertangle_test_support::temp_dir("tui-prompt-times");
        let project = dir.join("repo");
        std::fs::create_dir_all(project.join(".ertangle")).unwrap();
        std::fs::write(
            project.join(".ertangle/config.toml"),
            "[tui]\nprompt_times = false\n",
        )
        .unwrap();
        let mut app = App::new();
        app.global_config_path = dir.join("config.toml");
        app.set_active_project(&project).unwrap();
        assert!(!app.prompt_times);
    }

    #[test]
    fn a_running_turn_shows_the_time_and_a_finished_one_the_duration() {
        let sent = now();
        let clock = formatted(sent, "%H:%M");
        let mut app = turn("fix it", sent, None, 120);
        let shown = row(&screen(&mut app, 120), "fix it");
        assert!(shown.contains(&clock) && !shown.contains('·'), "{shown}");

        let cached = app.md_cache.as_ref().unwrap().lines.clone();
        status(&mut app, sent + 192_000, SessionStatus::Idle);
        // Painted over the cached rows: no rebuild is needed.
        let shown = row(&draw(&mut app, 120), "fix it");
        assert!(shown.contains(&format!("{clock} · 3m12s")), "{shown}");
        assert_eq!(app.md_cache.as_ref().unwrap().lines, cached);
    }

    #[test]
    fn under_a_second_has_no_duration_and_another_day_has_its_date() {
        let sent = now() - 2 * 86_400_000;
        let mut app = turn("old one", sent, Some(400), 120);
        let shown = row(&screen(&mut app, 120), "old one");
        assert!(shown.contains(&formatted(sent, "%m/%d %H:%M")), "{shown}");
        assert!(!shown.contains('·'), "{shown}");
    }

    #[test]
    fn a_new_day_lays_the_cached_rows_out_again() {
        let mut app = turn("hello", now(), None, 120);
        let _ = screen(&mut app, 120);
        let cache = app.md_cache.as_mut().unwrap();
        let today = cache.day.expect("day");
        cache.day = Some(today.yesterday().expect("date"));
        cache.lines.clear();
        let _ = draw(&mut app, 120);
        let cache = app.md_cache.as_ref().unwrap();
        assert_eq!(cache.day, Some(today));
        assert!(!cache.lines.is_empty());
    }

    #[test]
    fn a_prompt_in_the_cached_prefix_gets_its_duration() {
        let sent = now();
        let mut app = turn("first", sent, None, 120);
        for i in 0..80 {
            let event = Event::Output {
                session: "ses_test".into(),
                text: format!("reply {i}\n\n"),
            };
            apply(&mut app, sent, event);
        }
        let _ = screen(&mut app, 120);
        assert!(app.md_cache.as_ref().unwrap().prefix_raw_len > 1);
        status(&mut app, sent + 48_000, SessionStatus::Idle);
        app.transcript_scroll = Some(0);
        let shown = row(&draw(&mut app, 120), "first");
        assert!(shown.contains("· 48s"), "{shown}");
    }

    #[test]
    fn wrapped_and_wide_prompts_never_reach_the_time() {
        let sent = now();
        let clock = formatted(sent, "%H:%M");
        for text in ["word ".repeat(60), "中文提示詞".repeat(30)] {
            for width in [100, 120] {
                let mut app = turn(&text, sent, Some(3_900_000), width);
                let _ = screen(&mut app, width);
                let cache = app.md_cache.as_ref().unwrap();
                let first = crate::logical::plain_text(&cache.lines[0]);
                let stamp = cache.row_meta[0].time_slot.expect("slot");
                let inner = usize::from(cache.width) - 2;
                assert!(
                    crate::columns::width(&first) + stamp.reserve <= inner,
                    "{first}"
                );
                let painted = crate::draw::paint_prompt_time(
                    &app,
                    Some("ses_test"),
                    cache.lines[0].clone(),
                    cache.row_meta.first(),
                    inner,
                );
                assert_eq!(painted.width(), inner);
                let painted = crate::logical::plain_text(&painted);
                assert!(
                    painted.ends_with(&format!("  {clock} · 1h05m")),
                    "{painted}"
                );
            }
        }
    }

    #[test]
    fn a_narrow_pane_drops_the_duration_first_and_then_the_time() {
        let sent = now();
        let mut shown = Vec::new();
        for room in [80, 36, 20] {
            let app = turn("hi", sent, Some(48_000), 120);
            let buf = &app.state.transcripts["ses_test"];
            let log = app.state.prompt_logs.get("ses_test");
            let stamps = crate::prompt_time::TimeSlots::new(buf, 0, log, room, now());
            shown.push(stamps.at(0).map(|s| s.reserve));
        }
        assert_eq!(shown, [Some(16), Some(7), None]);
    }

    #[test]
    fn the_switch_and_the_raw_view_leave_times_out() {
        let sent = now();
        let clock = formatted(sent, "%H:%M");
        let mut app = turn("plain", sent, Some(48_000), 120);
        app.prompt_times = false;
        assert!(!row(&screen(&mut app, 120), "plain").contains(&clock));
        assert!(app.md_cache.as_ref().unwrap().row_meta[0]
            .time_slot
            .is_none());
        app.prompt_times = true;
        app.raw_md = true;
        assert!(!row(&screen(&mut app, 120), "plain").contains(&clock));
    }

    #[test]
    fn the_time_is_never_copied_and_the_whole_prompt_stays_whole() {
        let sent = now();
        let mut app = turn("ask **this**", sent, Some(48_000), 120);
        let _ = screen(&mut app, 120);
        assert_eq!(copy_all(&mut app), "ask **this**");
    }

    #[test]
    fn links_in_a_prompt_with_a_time_keep_their_place() {
        let sent = now();
        let text = format!("{}see [end](https://example.com/x)", "word ".repeat(30));
        let mut app = turn(&text, sent, Some(48_000), 100);
        let _ = screen(&mut app, 100);
        let (row, col) = at(&app, "end");
        let links = &app.md_cache.as_ref().unwrap().links;
        assert!(links.iter().any(|l| l.line == row && l.col_start == col));
    }

    #[test]
    fn commands_and_other_agents_have_times_too() {
        let sent = now();
        let clock = formatted(sent, "%H:%M");
        let mut app = drawn(&[], 120);
        app.state
            .sessions
            .get_mut("ses_test")
            .unwrap()
            .slash_commands = vec!["compact".into()];
        prompt(&mut app, sent, "/compact");
        let event = Event::UserPrompt {
            session: "ses_test".into(),
            text: "look".into(),
            from: Some("reviewer".into()),
            pending: false,
            sent_ms: None,
            shell: false,
        };
        apply(&mut app, sent, event);
        assert!(app.state.transcripts["ses_test"][0].starts_with(COMMAND_PROMPT_MARK));
        let shown = screen(&mut app, 120);
        assert!(row(&shown, "/compact").contains(&clock), "{shown}");
        assert!(row(&shown, "look").contains(&clock), "{shown}");
    }
}
