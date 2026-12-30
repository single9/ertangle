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
