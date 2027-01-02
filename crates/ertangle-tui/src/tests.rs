use super::*;
use ertangle_core::{Cost, Role, Session};
use ratatui::backend::TestBackend;
use std::collections::VecDeque;

pub(crate) fn sample_app(lines: &[&str]) -> App {
    let mut app = test_app();
    let s = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_test".into(),
        kind: AgentKind::OpenCode,
        label: "worker".into(),
        cwd: "/tmp".into(),
        branch: Some("ertangle/x".into()),
        role: Role::Worker,
        status: SessionStatus::Busy,
        model: None,
        cost: Cost::default(),
        parent: None,
        created_ms: 1,
        transport: "acp".into(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };
    app.state.sessions.insert(s.id.clone(), s);
    let deque: VecDeque<String> = lines.iter().map(|l| l.to_string()).collect();
    app.state.transcripts.insert("ses_test".into(), deque);
    app
}

fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

fn render(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| draw(f, app)).unwrap();
    buffer_text(&term)
}

fn code_transcript(tag: &str, seed: &str) -> Vec<String> {
    (0..150)
        .flat_map(|block| {
            let mut out = vec![format!("Change {block}:"), format!("```{tag}")];
            out.extend(
                (0..15)
                    .map(|i| format!("    let {seed}_{block}_{i} = compute({i}, \"n\"); // step")),
            );
            out.push("```".to_string());
            out
        })
        .collect()
}

#[test]
fn drawing_a_transcript_parses_nothing_and_colours_only_what_is_near() {
    let lines = code_transcript("rust", "near");
    let mut app = sample_app(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    crate::highlighting::wait_idle();
    term.draw(|f| draw(f, &mut app)).unwrap();
    assert_eq!(crate::highlighting::parsed_on_this_thread(), 0);
    let cache = app.md_cache.as_ref().unwrap();
    let codes: Vec<_> = cache
        .row_meta
        .iter()
        .filter_map(|m| m.code.as_ref())
        .collect();
    let last = codes.last().unwrap();
    assert!(
        last.source.lookup(last.line).is_some(),
        "the view follows the end"
    );
    let first = codes.first().unwrap();
    assert!(first.source.lookup(0).is_none(), "far above the view");
    let coloured = term
        .backend()
        .buffer()
        .content
        .iter()
        .any(|c| c.symbol() == "l" && c.fg == app.theme.accent);
    assert!(coloured);
}

/// `cargo test --release -p ertangle-tui transcript_timing -- --ignored --nocapture`
#[test]
#[ignore = "timing report"]
fn transcript_timing() {
    ertangle_core::highlight::warm();
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    for tag in ["text", "rust"] {
        let lines = code_transcript(tag, "first");
        let mut app = sample_app(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        let start = std::time::Instant::now();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let drawn = start.elapsed();
        crate::highlighting::wait_idle();
        term.draw(|f| draw(f, &mut app)).unwrap();
        println!(
            "{tag}: first draw {drawn:?}, visible coloured {:?}",
            start.elapsed()
        );

        let other = code_transcript(tag, "second").into_iter().collect();
        app.state.transcripts.insert("ses_test".into(), other);
        app.md_cache = None;
        let start = std::time::Instant::now();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let drawn = start.elapsed();
        crate::highlighting::wait_idle();
        term.draw(|f| draw(f, &mut app)).unwrap();
        println!(
            "{tag}: session switch {drawn:?}, visible coloured {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn transcript_renders_markdown_and_toggles_raw() {
    let mut app = sample_app(&[
        "# Title",
        "a **bold** word",
        "```rust",
        "let x = 1;",
        "```",
        "| a | b |",
        "|---|---|",
        "| 1 | 2 |",
    ]);

    let rendered = render(&mut app);
    assert!(rendered.contains("Title"), "heading text missing");
    assert!(rendered.contains("bold"), "bold text missing");
    assert!(!rendered.contains("**bold**"), "markdown not stripped");
    assert!(rendered.contains("let x = 1;"), "code block missing");
    assert!(!rendered.contains("[raw]"), "md 是預設，不該標示 raw");

    app.raw_md = true;
    let raw = render(&mut app);
    assert!(raw.contains("**bold**"), "raw mode should show markup");
    assert!(raw.contains("[raw]"), "偏離預設時要在標題列標示");
}

#[test]
fn transcript_title_keeps_the_most_useful_parts_first() {
    let mut app = sample_app(&["hi"]);
    {
        let s = app.state.sessions.get_mut("ses_test").unwrap();
        s.model = Some("opus-4.5".into());
        s.effort = Some("high".into());
        s.permission = PermissionPolicy::Bypass;
        s.role = Role::Reviewer;
        s.context = Some(ertangle_core::ContextUsage {
            used: 36_000,
            window: Some(1_000_000),
        });
    }
    app.layout = LayoutMode::Two;
    app.layout_pinned = true;
    // Identity, context, agent:model, then only what is out of the ordinary.
    let order = [
        "[tmp]",
        "worker",
        "ctx 36k/1M 4%",
        "opencode:opus-4.5",
        "perm bypass",
        "@ertangle/x",
    ];
    let (term, _) = render_size(&mut app, 200, 40);
    let title = row_text(&term, app.transcript_area.y);
    let mut at = 0;
    for part in order {
        let pos = title[at..].find(part).map(|p| p + at);
        assert!(pos.is_some(), "{part} missing or out of order: {title}");
        at = pos.unwrap() + part.len();
    }

    assert!(
        !title.contains("effort") && !title.contains("role") && !title.contains('$'),
        "details are in the quota panel: {title}"
    );

    // At 84 columns the exceptions go before context and model.
    let (term, _) = render_size(&mut app, 84, 40);
    let title = row_text(&term, app.transcript_area.y);
    for part in ["worker · ", "ctx 36k/1M 4%", "opencode:opus-4.5"] {
        assert!(title.contains(part), "{part}: {title}");
    }
    assert!(!title.contains("@ertangle/x"), "{title}");

    // Narrower and narrower: what is left is always a prefix of the order, parts drop whole.
    for width in (40..200).step_by(7) {
        let (term, _) = render_size(&mut app, width, 40);
        let title = row_text(&term, app.transcript_area.y);
        let shown: Vec<&str> = order
            .iter()
            .copied()
            .filter(|p| title.contains(p))
            .collect();
        assert_eq!(shown, order[..shown.len()], "{width}: {title}");
        assert!(
            title.contains("worker"),
            "{width}: the label stays: {title}"
        );
        assert!(!title.contains('…'), "{width}: no part is cut: {title}");
    }
}

#[test]
fn diff_view_shows_gutter_and_stats() {
    let mut app = sample_app(&[]);
    app.view = CenterView::Diff;
    app.diff_lines = vec![
        "diff --git a/f b/f".into(),
        "--- a/f".into(),
        "+++ b/f".into(),
        "@@ -1,2 +1,3 @@".into(),
        " ctx".into(),
        "-old".into(),
        "+new".into(),
        "+extra".into(),
    ];
    app.diff_gutter = build_gutter(&app.diff_lines);
    let (added, removed) = diff_stat(&app.diff_lines);
    app.diff_added = added;
    app.diff_removed = removed;
    assert_eq!((added, removed), (2, 1));

    let text = render(&mut app);
    assert!(text.contains("+2 -1"), "diff stat missing");
    assert!(text.contains("new"), "added line missing");
}

#[test]
fn scroll_transcript_pages_and_resumes_follow() {
    let mut app = sample_app(&[]);
    app.transcript_total = 100;
    app.transcript_viewport = 10; // When following, offset = 90

    scroll_transcript(&mut app, -1);
    assert_eq!(app.transcript_scroll, Some(81));

    scroll_transcript(&mut app, 1);
    assert_eq!(app.transcript_scroll, None, "到底應恢復跟隨");

    app.transcript_scroll = Some(0);
    scroll_transcript(&mut app, -1);
    assert_eq!(app.transcript_scroll, Some(0), "不應低於 0");
}

#[test]
fn scrolled_up_transcript_shows_the_way_back() {
    let lines: Vec<String> = (0..60).map(|i| format!("row {i:02}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut app = sample_app(&refs);
    let (mut w, _peer) = pair_writer();
    let hint_row = |app: &mut App| {
        let (term, _) = render_size(app, 120, 24);
        let y = app.transcript_area.bottom() - 1;
        row_text(&term, y).replace(' ', "")
    };
    assert!(!hint_row(&mut app).contains("回到最新"));
    assert_eq!(app.jump_area, Rect::default());

    app.status = "kept".into();
    key(&mut app, &mut w, KeyCode::PageUp);
    let first = app.transcript_scroll.unwrap();
    assert!(hint_row(&mut app).contains("↓回到最新(End)"));
    assert_eq!(app.status, "kept", "scrolling needs no message");
    // The page above ends right before the page it left.
    let last_page = app.transcript_total - app.transcript_viewport;
    assert_eq!(first + app.transcript_viewport - 1, last_page);

    // It stands where the live row does, at the left edge of the text.
    let hint = app.jump_area;
    assert_eq!(hint.x, app.transcript_area.x + 1);

    // The row of the hint holds no text, and a click on the hint follows again.
    assert_eq!(transcript_pos(&app, hint.x, hint.y, false), None);
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: hint.x,
        row: hint.y,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, click).unwrap();
    assert_eq!(app.transcript_scroll, None);
    assert!(!hint_row(&mut app).contains("回到最新"));

    // `End` belongs to the text while typing.
    app.transcript_scroll = Some(0);
    app.mode = Mode::Prompt;
    let row = hint_row(&mut app);
    assert!(row.contains("↓回到最新") && !row.contains("End"), "{row}");

    // Another view leaves nothing to click.
    app.mode = Mode::Normal;
    app.view = CenterView::Tasks;
    let _ = render_size(&mut app, 120, 24);
    assert_eq!(app.jump_area, Rect::default());
}

#[test]
fn scroll_transcript_lines_moves_by_rows() {
    let mut app = sample_app(&[]);
    app.transcript_total = 100;
    app.transcript_viewport = 10;

    scroll_transcript_lines(&mut app, -3);
    assert_eq!(app.transcript_scroll, Some(87));
    scroll_transcript_lines(&mut app, 3);
    assert_eq!(app.transcript_scroll, None, "回到最新應恢復跟隨");
    scroll_transcript_lines(&mut app, -1000);
    assert_eq!(app.transcript_scroll, Some(0), "不應低於 0");
}

#[test]
fn user_prompt_is_echoed_in_transcript() {
    let mut app = sample_app(&[]);
    app.state.apply(&ertangle_core::Record {
        seq: 1,
        ts: 1,
        event: ertangle_core::Event::UserPrompt {
            session: "ses_test".into(),
            text: "fix the tests\nsecond line 中文".into(),
            from: None,
            pending: false,
            sent_ms: None,
            shell: false,
        },
    });

    // CJK chars are double-width and TestBackend leaves padding spaces, so check layout using ASCII.
    let text = render(&mut app);
    assert!(text.contains("┃ fix the tests"), "prompt bar missing");
    assert!(text.contains("second line"), "continuation line missing");

    let buf = &app.state.transcripts["ses_test"];
    assert_eq!(buf[0], "❯ fix the tests");
    assert_eq!(buf[1], "  second line 中文");
}

#[test]
fn base64_matches_known_vectors() {
    assert_eq!(base64_encode(b""), "");
    assert_eq!(base64_encode(b"f"), "Zg==");
    assert_eq!(base64_encode(b"fo"), "Zm8=");
    assert_eq!(base64_encode(b"foo"), "Zm9v");
    assert_eq!(base64_encode("註".as_bytes()), "6Ki7");
}

#[test]
fn base64_utf8_roundtrip() {
    use crate::clipboard::base64_decode;
    let samples = [
        "",
        "f",
        "fo",
        "foo",
        "註",
        "Hello, World!",
        "繁體中文 台灣軟體工程用語 (Terminal-native)",
        "Multiline\nText\tWith\r\nSpecial\0Chars 🚀",
    ];
    for s in samples {
        let enc = base64_encode(s.as_bytes());
        let dec = base64_decode(&enc).expect("decode failed");
        let roundtrip = String::from_utf8(dec).expect("valid utf-8");
        assert_eq!(roundtrip, s);
    }
}

#[test]
fn choose_native_clipboard_backend() {
    use crate::clipboard::{choose_native, ClipBackend};

    // 1. Remote SSH environment: always None, preferring OSC 52.
    assert_eq!(choose_native(true, false, true, |_| true), None);
    assert_eq!(choose_native(true, false, false, |_| true), None);

    // 2. Local Wayland environment: prefer wl-copy.
    let have_all = |_bin: &str| true;
    assert_eq!(
        choose_native(false, false, true, have_all),
        Some(ClipBackend::WlCopy)
    );

    // Local Wayland without wl-copy: fall back to xclip.
    let no_wl = |bin: &str| bin != "wl-copy";
    assert_eq!(
        choose_native(false, false, true, no_wl),
        Some(ClipBackend::Xclip)
    );

    // Local Wayland without wl-copy or xclip: fall back to xsel.
    let xsel_only = |bin: &str| bin == "xsel";
    assert_eq!(
        choose_native(false, false, true, xsel_only),
        Some(ClipBackend::Xsel)
    );

    // Local Wayland with no tools available: None.
    let have_none = |_bin: &str| false;
    assert_eq!(choose_native(false, false, true, have_none), None);

    // 3. Local X11 environment (wayland = false): ignore wl-copy and prefer xclip.
    assert_eq!(
        choose_native(false, false, false, have_all),
        Some(ClipBackend::Xclip)
    );
    assert_eq!(
        choose_native(false, false, false, xsel_only),
        Some(ClipBackend::Xsel)
    );
    assert_eq!(choose_native(false, false, false, have_none), None);
}

#[test]
fn choose_native_prefers_pbcopy_on_macos() {
    use crate::clipboard::{choose_native, ClipBackend};
    assert_eq!(
        choose_native(false, true, false, |_| true),
        Some(ClipBackend::Pbcopy)
    );
    assert_eq!(choose_native(true, true, false, |_| true), None);
    assert_eq!(choose_native(false, true, false, |_| false), None);
    assert_eq!(ClipBackend::Pbcopy.to_string(), "pbcopy");
}

const PNG_HEAD: &[u8] = b"\x89PNG\r\n\x1a\nrest";

#[test]
fn clipboard_image_ext_detects_magic_bytes() {
    use crate::clipboard_image::image_ext;
    assert_eq!(image_ext(PNG_HEAD), Some("png"));
    assert_eq!(image_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
    assert_eq!(image_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
    assert_eq!(image_ext(b"RIFF\0\0\0\0WAVE"), None);
    assert_eq!(image_ext(b"RIFF"), None);
    assert_eq!(image_ext(b"hello"), None);
    assert_eq!(image_ext(b""), None);
}

#[test]
fn clipboard_uri_list_picks_existing_local_image() {
    use crate::clipboard_image::uri_list_image;
    let dir = std::env::temp_dir().join(ertangle_core::new_id("t120uri"));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("my shot.png");
    std::fs::write(&img, PNG_HEAD).unwrap();
    let txt = dir.join("note.png");
    std::fs::write(&txt, "not an image").unwrap();
    let uri = |p: &std::path::Path| format!("file://{}", p.display()).replace(' ', "%20");

    let list = format!("# comment\r\n{}\r\n{}\r\n", uri(&txt), uri(&img));
    assert_eq!(uri_list_image(&list), Some(img.clone()));
    let local = uri(&img).replace("file://", "file://localhost");
    assert_eq!(uri_list_image(&local), Some(img.clone()));
    let remote = uri(&img).replace("file://", "file://otherhost");
    assert_eq!(uri_list_image(&remote), None);
    assert_eq!(uri_list_image(&uri(&dir.join("missing.png"))), None);
    assert_eq!(uri_list_image("https://example.com/a.png"), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn clipboard_linux_lookup_saves_private_file_or_uses_uri() {
    use crate::clipboard_image::linux_clipboard_image;
    let dir = std::env::temp_dir().join(ertangle_core::new_id("t120clip"));
    std::fs::create_dir_all(&dir).unwrap();

    // JPEG offered only by xclip: saved with the matching extension and private mode.
    let saved = linux_clipboard_image(&dir, |bin, args| {
        (bin == "xclip" && args.contains(&"image/jpeg")).then(|| vec![0xFF, 0xD8, 0xFF, 0])
    })
    .unwrap()
    .unwrap();
    assert_eq!(saved.extension().unwrap(), "jpg");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let list = format!("file://{}\n", saved.display());
    let from_uri = linux_clipboard_image(&dir, |_, args| {
        args.contains(&"text/uri-list")
            .then(|| list.clone().into_bytes())
    });
    assert_eq!(from_uri, Ok(Some(saved)));

    // Output that is not an image, and a write failure.
    assert_eq!(
        linux_clipboard_image(&dir, |_, _| Some(b"text".to_vec())),
        Ok(None)
    );
    assert!(linux_clipboard_image(&dir.join("absent"), |_, _| Some(PNG_HEAD.to_vec())).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ctrl_v_image_paste_in_normal_mode() {
    use crate::input::paste_clipboard_image;
    let mut app = sample_app(&["hi"]);
    paste_clipboard_image(&mut app, || Err("no image".into()));
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.status, "no image");
    assert!(app.input.is_empty());

    paste_clipboard_image(&mut app, || Ok("/tmp/a b.png".into()));
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "@\"/tmp/a b.png\" ");
}

#[test]
fn empty_paste_falls_back_to_clipboard_image() {
    use crate::input::handle_paste_with;
    let mut app = sample_app(&["hi"]);
    handle_paste_with(&mut app, "", || panic!("Normal mode must not probe"));
    assert_eq!(app.mode, Mode::Normal);

    for mode in [Mode::Prompt, Mode::Spawn, Mode::Message] {
        app.mode = mode;
        app.input.clear();
        app.input_cursor = 0;
        handle_paste_with(&mut app, "", || Ok("/tmp/a.png".into()));
        assert_eq!(app.input, "@/tmp/a.png ");
    }
    handle_paste_with(&mut app, "x", || panic!("text paste must not probe"));
    assert_eq!(app.input, "@/tmp/a.png x");
}

#[test]
fn osc52_plain_and_tmux_wrapped_bytes() {
    use crate::clipboard::osc52_sequence;

    // Plain: \x1b]52;c;<base64>\x07
    let plain = osc52_sequence("hello", false);
    assert_eq!(plain, b"\x1b]52;c;aGVsbG8=\x07");

    // Inside tmux: \x1bPtmux;\x1b\x1b]52;c;<base64>\x07\x1b\\
    let tmux = osc52_sequence("hello", true);
    assert_eq!(tmux, b"\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\");
}

#[test]
fn main_pane_text_excludes_sidebars() {
    let mut app = sample_app(&["hello", "world"]);
    assert_eq!(main_pane_text(&app), "hello\nworld");

    app.view = CenterView::Diff;
    app.diff_lines = vec!["+added".into(), "-removed".into()];
    assert_eq!(main_pane_text(&app), "+added\n-removed");
}

#[test]
fn input_editing_respects_unicode_cursor() {
    let mut app = test_app();
    app.mode = Mode::Prompt;
    insert_str_input(&mut app, "你好");
    assert_eq!(app.input, "你好");
    assert_eq!(app.input_cursor, 2);

    app.input_cursor = 1;
    insert_input(&mut app, 'X');
    assert_eq!(app.input, "你X好");
    assert_eq!(app.input_cursor, 2);

    backspace_input(&mut app);
    assert_eq!(app.input, "你好");
    assert_eq!(app.input_cursor, 1);

    delete_input(&mut app);
    assert_eq!(app.input, "你");

    app.input_cursor = 0;
    backspace_input(&mut app);
    assert_eq!(app.input, "你", "最前面按退格不應改動");
}

#[test]
fn input_cursor_is_placed_inside_the_box() {
    let mut app = sample_app(&[]);
    app.mode = Mode::Prompt;
    app.input = "你好".into();
    app.input_cursor = 2;

    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    let pos = term.get_cursor_position().unwrap();
    // The input text is on the third-to-last row, between the separator above it and the line
    // over the status, after the `  > ` prompt: origin (4, 37), and the cursor lands after the 2
    // CJK chars.
    assert_eq!((pos.x, pos.y), (8, 37));
}

#[test]
fn thinking_lines_are_hidden_by_default() {
    // Consecutive thoughts (new and legacy prefixes) fold into one summary line whose
    // preview is the last non-empty thought.
    let mut app = sample_app(&[
        "⋯ first hidden thought",
        "💭 second thought",
        "⋯ last thought preview",
        "answer",
        "done",
    ]);
    let id: SessionId = "ses_test".into();

    let (lines, _, _) = build_transcript_lines(&app, &id, 80);
    let text: String = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("▸ 思考 · last thought preview"),
        "no fold summary: {text}"
    );
    assert!(text.contains("last thought preview"), "no preview: {text}");
    assert!(
        !text.contains("first hidden thought"),
        "thought leaked: {text}"
    );
    assert!(!text.contains("second thought"), "thought leaked: {text}");
    assert!(!text.contains("💭"), "emoji leaked: {text}");
    assert!(text.contains("answer"));
    assert!(text.contains("done"));
    assert!(!main_pane_text(&app).contains("first hidden thought"));

    app.show_thoughts = true;
    let (lines, _, _) = build_transcript_lines(&app, &id, 80);
    let text: String = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("first hidden thought"));
    assert!(text.contains("second thought"));
    assert!(text.contains("last thought preview"));
    assert!(!text.contains("▸ 思考"), "fold summary should be gone");
    assert!(main_pane_text(&app).contains("first hidden thought"));
}

#[test]
fn thought_prefix_recognizes_new_and_legacy_markers() {
    assert_eq!(crate::app::strip_thought_prefix("⋯ hello"), Some("hello"));
    assert_eq!(
        crate::app::strip_thought_prefix("💭 legacy"),
        Some("legacy")
    );
    assert_eq!(crate::app::strip_thought_prefix("plain"), None);
    assert!(crate::draw::SPINNER_FRAMES.contains(&crate::draw::spinner_frame()));
}

#[test]
fn safe_boundary_does_not_split_a_consecutive_thought_run() {
    let all_thoughts: VecDeque<String> = (0..12).map(|i| format!("⋯ thought {i}")).collect();
    assert_eq!(crate::draw::find_safe_boundary(&all_thoughts), 0);

    let mut mixed: VecDeque<String> = (0..20).map(|i| format!("line {i}")).collect();
    mixed.push_back("⋯ first".into());
    mixed.push_back("💭 last".into());
    // The boundary may fall before the run, but never between its two lines.
    let boundary = crate::draw::find_safe_boundary(&mixed);
    assert!(boundary <= 20, "unexpected boundary {boundary}");
    assert_ne!(boundary, 21);
}

#[test]
fn busy_session_shows_live_thinking_indicator() {
    let mut app = sample_app(&[]);
    let text = render(&mut app);
    assert!(
        squash(&text).contains("思考中"),
        "no live indicator: {text}"
    );
    assert!(
        crate::draw::SPINNER_FRAMES
            .iter()
            .any(|frame| text.contains(frame)),
        "no spinner frame: {text}"
    );

    // Scrolling away from the latest output hides the live row. Render once first so the
    // markdown cache exists; a cold cache reset would clear the scroll offset.
    let long: Vec<String> = (0..60).map(|i| format!("line {i}")).collect();
    let refs: Vec<&str> = long.iter().map(String::as_str).collect();
    let mut scrolled = sample_app(&refs);
    let _ = render(&mut scrolled);
    scrolled.transcript_scroll = Some(0);
    let text = render(&mut scrolled);
    assert!(
        !squash(&text).contains("思考中"),
        "live row should be hidden: {text}"
    );
}

#[test]
fn live_thinking_indicator_does_not_overwrite_last_line_when_full() {
    let mut lines: Vec<String> = (0..50).map(|i| format!("history line {i}")).collect();
    lines.push("❯ my sent prompt message".into());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut app = sample_app(&refs);
    let text = render(&mut app);
    assert!(
        text.contains("my sent prompt message"),
        "user prompt was overwritten by thinking indicator: {text}"
    );
    assert!(
        squash(&text).contains("思考中"),
        "thinking indicator is missing: {text}"
    );
    let sq = squash(&text);
    let prompt_pos = sq
        .find("mysentpromptmessage")
        .expect("user prompt in squashed text");
    let thinking_pos = sq
        .find("思考中")
        .expect("thinking indicator in squashed text");
    assert!(
        prompt_pos < thinking_pos,
        "thinking indicator should be below the prompt: prompt={prompt_pos}, thinking={thinking_pos}"
    );
}

#[test]
fn live_thinking_indicator_shows_thought_preview_below_prompt() {
    let mut lines: Vec<String> = (0..50).map(|i| format!("history line {i}")).collect();
    lines.push("❯ another user question".into());
    lines.push("⋯ searching the code for details".into());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut app = sample_app(&refs);
    let text = render(&mut app);
    let sq = squash(&text);
    let prompt_pos = sq
        .find("anotheruserquestion")
        .expect("user prompt in squashed text");
    let thinking_pos = sq
        .find("思考中")
        .expect("thinking indicator in squashed text");
    assert!(
        prompt_pos < thinking_pos,
        "thinking indicator should be below the prompt: prompt={prompt_pos}, thinking={thinking_pos}"
    );
    assert!(
        sq.contains("searchingthecode"),
        "thought preview should appear in live indicator: {sq}"
    );
}

fn cache_lines(lines: Vec<Line<'static>>) -> MdCache {
    let row_meta = vec![crate::markdown::WrapRowMeta::default(); lines.len()];
    MdCache {
        airy: false,
        session: "ses_test".into(),
        stamp: TranscriptStamp::default(),
        raw: false,
        width: 80,
        filter: Default::default(),
        names: Default::default(),
        day: None,
        lines,
        links: Vec::new(),
        row_meta,
        prefix_raw_len: 0,
        prefix_lines_count: 0,
        prefix_links_count: 0,
        prefix_front_hash: 0,
        prefix_front_len: 0,
        prefix_last_hash: 0,
        prefix_last_len: 0,
    }
}

#[test]
fn selection_text_uses_display_columns() {
    let mut app = sample_app(&[]);
    app.md_cache = Some(cache_lines(vec![
        Line::raw("hello 你好 world"),
        Line::raw("second"),
    ]));

    // The two CJK chars start at display column 6, each taking 2 columns.
    app.selection = Some(((0, 6), (0, 9)));
    assert_eq!(selection_text(&app), "你好");

    // Cross-line: from end of first line to start of second line.
    app.selection = Some(((0, 11), (1, 1)));
    assert_eq!(selection_text(&app), "world\nse");

    // Reverse drag (bottom to top) must also work.
    app.selection = Some(((1, 1), (0, 11)));
    assert_eq!(selection_text(&app), "world\nse");
}

#[test]
fn highlight_columns_marks_only_selected_range() {
    let out = highlight_columns(&Line::raw("abcd"), 1, 3);
    let spans: Vec<(String, bool)> = out
        .spans
        .iter()
        .map(|s| {
            (
                s.content.to_string(),
                s.style.add_modifier.contains(Modifier::REVERSED),
            )
        })
        .collect();
    assert_eq!(
        spans,
        vec![
            ("a".to_string(), false),
            ("bc".to_string(), true),
            ("d".to_string(), false),
        ]
    );
}

#[test]
fn selection_columns_cover_full_middle_lines() {
    let sel = ((2, 5), (4, 1));
    assert_eq!(selection_columns(sel, 1, 40), None);
    assert_eq!(selection_columns(sel, 2, 40), Some((5, 40)));
    assert_eq!(selection_columns(sel, 3, 40), Some((0, 40)));
    assert_eq!(selection_columns(sel, 4, 40), Some((0, 2)));
    assert_eq!(selection_columns(sel, 5, 40), None);
}

#[test]
fn mouse_selection_copies_only_middle_pane() {
    let mut app = sample_app(&["alpha", "beta", "gamma"]);
    let _ = render(&mut app); // Draw once first to initialize md_cache and transcript_area
    app.selection = Some(((1, 0), (1, 3)));
    let text = selection_text(&app);
    assert_eq!(text, "beta");
    assert!(!text.contains("Sessions"), "side pane leaked: {text}");

    let rendered = render(&mut app);
    assert!(rendered.contains("beta"));
}

#[test]
fn clean_candidates_include_ended_sessions_with_worktrees() {
    let mut app = sample_app(&[]);
    // Tests only inspect app.state and do not connect to any remote host.
    app.hosts.clear();
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Exited;

    add_session(&mut app, "ses_ended", "ended", 10);
    {
        let s = app.state.sessions.get_mut("ses_ended").unwrap();
        s.status = SessionStatus::Exited;
        s.branch = None;
    }
    add_session(&mut app, "ses_branch", "branch", 11);
    app.state.sessions.get_mut("ses_branch").unwrap().status = SessionStatus::Exited;

    let ids = clean_candidates(&app);
    assert_eq!(
        ids.len(),
        3,
        "ended sessions (含 worktree) 都要列入：{ids:?}"
    );
    assert!(ids.contains(&"ses_ended".to_string()));
    assert!(ids.contains(&"ses_branch".to_string()));

    app.state.sessions.get_mut("ses_ended").unwrap().status = SessionStatus::Busy;
    let ids = clean_candidates(&app);
    assert_eq!(ids.len(), 2);
    assert!(!ids.contains(&"ses_ended".to_string()), "執行中的不能列入");
}

#[test]
fn transcript_pos_maps_rows_and_columns() {
    let mut app = sample_app(&[]);
    app.transcript_area = Rect::new(0, 0, 40, 10);
    app.transcript_inner_w = 38;
    app.transcript_total = 100;
    app.transcript_offset = 5;

    // Text starts below the title row, after the padding column: (1, 1), so (3, 2) -> row 6,
    // col 2.
    assert_eq!(transcript_pos(&app, 3, 2, false), Some((6, 2)));
    // Neither the title row nor the scrollbar column starts a selection.
    assert_eq!(transcript_pos(&app, 3, 0, false), None);
    assert_eq!(transcript_pos(&app, 39, 2, false), None);
    // Clamp to visible bounds (nine text rows) when dragging out of area.
    assert_eq!(transcript_pos(&app, 3, 99, true), Some((13, 2)));
    assert_eq!(transcript_pos(&app, 0, 2, true), Some((6, 0)));
}

// ---- T13: Layout modes ----

pub(crate) fn add_session(app: &mut App, id: &str, label: &str, created: u64) {
    let mut s = app.state.sessions["ses_test"].clone();
    s.id = id.into();
    s.label = label.into();
    s.created_ms = created;
    app.state.sessions.insert(s.id.clone(), s);
}

pub(crate) fn render_size(app: &mut App, w: u16, h: u16) -> (Terminal<TestBackend>, String) {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| draw(f, app)).unwrap();
    let text = buffer_text(&term);
    (term, text)
}

fn row_text(term: &Terminal<TestBackend>, y: u16) -> String {
    let buf = term.backend().buffer();
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol().to_string())
        .collect()
}

/// Wide chars are followed by a padding space; strip all spaces before comparing.
fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

pub(crate) fn pair_writer() -> (HostRouter, std::os::unix::net::UnixStream) {
    let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
    b.set_nonblocking(true).unwrap();
    (HostRouter::single(ertangle_daemon::ConnStream::Unix(a)), b)
}

fn add_pending(app: &mut App) {
    app.state.pending_permissions.insert(
        "r1".into(),
        ertangle_core::PermissionRequest {
            req: "r1".into(),
            session: "ses_test".into(),
            title: "Bash".into(),
            detail: "rm -rf x".into(),
            risks: Vec::new(),
            note: None,
            once_only: false,
        },
    );
}

#[test]
fn layout_modes_render_expected_panes() {
    let mut app = sample_app(&["hi"]);
    assert_eq!(app.layout, LayoutMode::Two, "預設是兩欄 (不顯示 Bus)");
    app.layout = LayoutMode::Three;
    let (_, three_bus) = render_size(&mut app, 120, 40);
    assert!(app.sessions_area.width > 0 && three_bus.contains("worker"));
    assert!(!three_bus.contains("Project ·"));

    app.right_bus = false;
    let (_, three) = render_size(&mut app, 120, 40);
    assert!(app.sessions_area.width > 0 && three.contains("Project ·"));

    app.layout = LayoutMode::Two;
    let (_, two) = render_size(&mut app, 120, 40);
    assert!(app.sessions_area.width > 0 && !two.contains("Project ·"));

    app.layout = LayoutMode::Tabs;
    app.home_project = "/tmp".into(); // one project: no strip above the tabs
    let (term, tabs) = render_size(&mut app, 120, 40);
    assert!(!tabs.contains("Project ·"));
    assert!(row_text(&term, 3).contains("worker"));
    // Center pane occupies the full width.
    assert_eq!(app.transcript_area.width, 120);
    assert_eq!(app.sessions_area, Rect::default());
}

#[test]
fn tabs_keep_selected_visible_when_overflowing() {
    let mut app = sample_app(&["hi"]);
    for i in 0..12 {
        add_session(
            &mut app,
            &format!("ses_{i:02}"),
            &format!("label-{i:02}"),
            10 + i,
        );
    }
    app.layout = LayoutMode::Tabs;
    app.home_project = "/tmp".into(); // one project: no strip above the tabs
    for (sel, expected_label) in [(0, "worker"), (5, "label-04"), (12, "label-11")] {
        app.selected = sel;
        let (term, _) = render_size(&mut app, 50, 20);
        assert!(row_text(&term, 2).contains(expected_label));
        assert!(app.tab_areas.iter().any(|(_, i)| *i == sel));
    }
    let (term, _) = render_size(&mut app, 50, 20);
    assert!(row_text(&term, 2).contains('‹'));
}

#[test]
fn hidden_bus_shows_pending_banner_and_allows() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    add_pending(&mut app);
    app.layout = LayoutMode::Two;
    let (_, text) = render_size(&mut app, 120, 40);
    let text = squash(&text);
    assert!(text.contains("等待核准：執行指令"), "{text}");
    assert!(text.contains("rm-rfx"), "{text}");

    let (mut w, mut peer) = pair_writer();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
    )
    .unwrap();
    let mut bytes = [0u8; 1024];
    let n = peer.read(&mut bytes).unwrap();
    let buf = String::from_utf8_lossy(&bytes[..n]).to_string();
    assert!(
        buf.contains("\"permission\"") && buf.contains("r1"),
        "got {buf}"
    );
}

fn add_request(app: &mut App, req: &str, title: &str, input: serde_json::Value) {
    app.state.pending_permissions.insert(
        req.into(),
        ertangle_core::PermissionRequest {
            req: req.into(),
            session: "ses_test".into(),
            title: title.into(),
            detail: input.to_string(),
            risks: Vec::new(),
            note: None,
            once_only: false,
        },
    );
}

#[test]
fn approval_prompt_shows_the_whole_request_and_why() {
    let mut app = sample_app(&["hi"]);
    let command = format!(
        "git commit -m '{}' && git push -f origin topic",
        "x".repeat(150)
    );
    add_request(
        &mut app,
        "r1",
        "Bash",
        serde_json::json!({ "command": command, "description": "Publish the branch" }),
    );
    let risk = ertangle_core::Risk {
        kind: ertangle_core::RiskKind::ForcePush,
        target: "origin topic".into(),
        exact: true,
    };
    let request = app.state.pending_permissions.get_mut("r1").unwrap();
    request.risks = vec![risk];
    let (_, text) = render_size(&mut app, 120, 40);
    // Without the box edges, as the command wraps.
    let text = squash(&text).replace('│', "");
    assert!(text.contains("gitpush-forigintopic"), "{text}");
    assert!(text.contains("agent的說明：Publishthebranch"), "{text}");
    assert!(
        text.contains("需要核准的原因：強制push(origintopic)"),
        "{text}"
    );
    assert!(
        text.contains("[A]這個session內不再詢問：強制push(origintopic)"),
        "{text}"
    );
    assert!(!text.contains("\"command\""), "{text}");

    // An unknown target cannot be remembered, and the prompt says so.
    let request = app.state.pending_permissions.get_mut("r1").unwrap();
    request.risks[0].exact = false;
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(squash(&text).contains("下次仍會詢問"), "{text}");

    // Typing a prompt takes the keys, so the hint says how to get them back.
    app.mode = Mode::Prompt;
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(squash(&text).contains("先按Esc離開輸入"), "{text}");
}

#[test]
fn approval_prompt_scrolls_a_long_request() {
    let mut app = sample_app(&["hi"]);
    let content: Vec<String> = (1..=80).map(|n| format!("row-{n:03}")).collect();
    add_request(
        &mut app,
        "r1",
        "Write",
        serde_json::json!({ "file_path": "/tmp/a.txt", "content": content.join("\n") }),
    );
    let (_, text) = render_size(&mut app, 100, 40);
    assert!(text.contains("/tmp/a.txt") && text.contains("row-001"));
    assert!(squash(&text).contains("[v]看完整內容"), "{text}");
    assert!(!text.contains("row-080"));

    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('v'));
    let (_, _) = render_size(&mut app, 100, 40);
    key(&mut app, &mut w, KeyCode::End);
    let (_, text) = render_size(&mut app, 100, 40);
    assert!(text.contains("row-080"), "{text}");
    assert!(squash(&text).contains("[a]允許這一次"), "{text}");

    key(&mut app, &mut w, KeyCode::Esc);
    let (_, text) = render_size(&mut app, 100, 40);
    assert!(text.contains("row-001") && !text.contains("row-080"));
}

#[test]
fn approval_keys_answer_the_request_on_screen() {
    let mut app = sample_app(&["hi"]);
    add_request(
        &mut app,
        "r5",
        "Bash",
        serde_json::json!({ "command": "make" }),
    );
    let _ = render_size(&mut app, 100, 40);
    // Sorts before the one the user is reading.
    add_request(
        &mut app,
        "r1",
        "Bash",
        serde_json::json!({ "command": "other" }),
    );
    assert_eq!(app.selected_permission().as_deref(), Some("r5"));
    app.state.pending_permissions.remove("r5");
    assert_eq!(app.selected_permission().as_deref(), Some("r1"));
}

#[test]
fn approval_keys_wait_until_the_request_was_drawn() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    let mut sent = move || {
        let mut bytes = [0u8; 1024];
        let n = peer.read(&mut bytes).unwrap_or(0);
        String::from_utf8_lossy(&bytes[..n]).to_string()
    };
    add_request(
        &mut app,
        "r1",
        "Bash",
        serde_json::json!({ "command": "make" }),
    );
    key(&mut app, &mut w, KeyCode::Char('a'));
    assert_eq!(sent(), "", "{}", app.status);

    // A question of the same session does not push the approval off the screen.
    app.state
        .pending_questions
        .insert("q1".into(), question_for("ses_test", "q1"));
    app.dismissed_questions.insert("q1".into());
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(squash(&text).contains("等待核准：執行指令"), "{text}");
    key(&mut app, &mut w, KeyCode::Char('a'));
    assert!(sent().contains("r1"));
}

#[test]
fn approval_prompt_lists_every_file_and_the_broken_rules() {
    let mut app = sample_app(&["hi"]);
    add_request(
        &mut app,
        "r1",
        "Edit",
        serde_json::json!({ "paths": ["/w/a.rs", "/w/b.rs"], "diff": "+new line" }),
    );
    let request = app.state.pending_permissions.get_mut("r1").unwrap();
    request.note = Some("policy.toml: bad".into());
    let (_, text) = render_size(&mut app, 120, 40);
    for part in ["/w/a.rs", "/w/b.rs", "+new line", "policy.toml: bad"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(squash(&text).contains("用Edit處理這些檔案"), "{text}");

    // Asked every time: `A` does not claim otherwise.
    let request = app.state.pending_permissions.get_mut("r1").unwrap();
    request.once_only = true;
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('A'));
    assert_eq!(app.status, "已允許");
}

#[test]
fn approval_prompt_spells_out_hidden_characters() {
    let mut app = sample_app(&["hi"]);
    add_request(
        &mut app,
        "r1",
        "Bash",
        serde_json::json!({ "command": "echo \u{202e}safe\u{1b}[2K" }),
    );
    let (_, text) = render_size(&mut app, 100, 40);
    assert!(text.contains("echo \\u{202e}safe\\u{1b}[2K"), "{text}");

    for c in [
        0xad_u32, 0x61c, 0x115f, 0x180e, 0x2028, 0x3164, 0xffa0, 0xe0041,
    ] {
        let hidden = char::from_u32(c).unwrap();
        let request = app.state.pending_permissions.get_mut("r1").unwrap();
        request.req = format!("r{c}");
        request.detail = serde_json::json!({ "command": format!("a{hidden}b") }).to_string();
        let (_, text) = render_size(&mut app, 100, 40);
        assert!(text.contains(&format!("a\\u{{{c:x}}}b")), "{c:x}: {text}");
    }
}

#[test]
fn approval_prompt_fits_small_terminals() {
    let mut app = sample_app(&["hi"]);
    add_request(
        &mut app,
        "r1",
        "Bash",
        serde_json::json!({ "command": "make" }),
    );
    for (w, h) in [(20, 6), (40, 10), (60, 16)] {
        let _ = render_size(&mut app, w, h);
    }
}

#[test]
fn switching_layout_clears_stale_click_areas() {
    let mut app = sample_app(&["hi"]);
    add_session(&mut app, "ses_b", "second", 5);
    let _ = render_size(&mut app, 120, 40);
    let click = (app.sessions_area.x + 2, app.sessions_area.y + 2);
    app.layout = LayoutMode::Tabs;
    let _ = render_size(&mut app, 120, 40);
    app.selected = 0;
    let (mut w, _peer) = pair_writer();
    let ev = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: click.0,
        row: click.1,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.selected, 0);

    // Clicking a tab switches sessions.
    let (rect, idx) = *app.tab_areas.iter().find(|(_, i)| *i == 1).unwrap();
    let ev = MouseEvent {
        column: rect.x,
        row: rect.y,
        ..ev
    };
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.selected, idx);
}

#[test]
fn clicking_each_session_row_selects_that_session() {
    let mut app = sample_app(&["hi"]);
    add_session(&mut app, "ses_b", "second", 5);
    app.layout = LayoutMode::Two;
    let _ = render_size(&mut app, 120, 40);
    let x = app.sessions_area.x + 2;
    let first_row = app.sessions_area.y;
    let (mut w, _peer) = pair_writer();

    // One row per item: first row selects first session, second row selects second session.
    for (row, want) in [(first_row, 0usize), (first_row + 1, 1usize)] {
        app.selected = 1;
        let ev = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row,
            modifiers: KeyModifiers::NONE,
        };
        handle_mouse(&mut app, &mut w, ev).unwrap();
        assert_eq!(app.selected, want, "row {row} 應選到第 {want} 筆");
    }
}

#[test]
fn three_degrades_on_narrow_terminal() {
    assert_eq!(effective_layout(LayoutMode::Three, 120), LayoutMode::Three);
    assert_eq!(effective_layout(LayoutMode::Three, 70), LayoutMode::Two);
    assert_eq!(effective_layout(LayoutMode::Three, 60), LayoutMode::Tabs);
    assert_eq!(effective_layout(LayoutMode::Tabs, 200), LayoutMode::Tabs);
    let mut app = sample_app(&["hi"]);
    let (term, _) = render_size(&mut app, 60, 30);
    // The header lists a Flow view tab; below it there is no Flow column.
    let body: String = (2..30).map(|y| row_text(&term, y)).collect();
    assert!(!body.contains("Flow"), "{body}");
    assert!(app.transcript_area.width >= 40);
}

#[test]
fn layout_key_command_and_unread_counter() {
    let mut app = sample_app(&["hi"]);
    let (mut w, _peer) = pair_writer();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE),
    )
    .unwrap();
    // Defaults to two columns; pressing L cycles to tabs.
    assert_eq!(app.layout, LayoutMode::Tabs);
    execute_command(&mut app, &mut w, "/layout tabs").unwrap();
    assert_eq!(app.layout, LayoutMode::Tabs);
    execute_command(&mut app, &mut w, "/layout three").unwrap();
    assert_eq!(app.layout, LayoutMode::Three);

    app.layout = LayoutMode::Two;
    let _ = render_size(&mut app, 120, 40);
    app.state.messages.push(ertangle_core::BusMessage {
        id: "m1".into(),
        from: "a".into(),
        to: Target::Broadcast,
        kind: MsgKind::Chat,
        body: "yo".into(),
        reply_to: None,
        ts: 1,
        project_root: None,
    });
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(squash(&text).contains("1則新訊息"));
    // Clicking the badge opens the bus, which clears it.
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: app.bus_badge_area.x,
        row: app.bus_badge_area.y,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, click).unwrap();
    assert!(app.bus_overlay);
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(text.contains("Flow") && !squash(&text).contains("則新訊息"));
    assert_eq!(app.bus_badge_area, Rect::default());
}

#[test]
fn bus_messages_follow_project_scope() {
    let mut app = sample_app(&[]);
    app.home_project = "/work/alpha".into();
    app.scope_here = true;
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/alpha".into();
    add_session(&mut app, "ses_beta", "beta", 5);
    {
        let s = app.state.sessions.get_mut("ses_beta").unwrap();
        s.cwd = "/work/beta".into();
        s.branch = None;
    }
    let msg = |id: &str, from: &str, to: Target| BusMessage {
        id: id.into(),
        from: from.into(),
        to,
        kind: MsgKind::Chat,
        body: id.into(),
        reply_to: None,
        ts: 1,
        project_root: None,
    };
    let direct = |t: &str| Target::Direct(t.into());
    for m in [
        msg("m1", "ses_test", Target::Broadcast),
        msg("m2", "ses_beta", Target::Broadcast),
        msg("m3", "ses_beta", direct("ses_test")),
        msg("m4", "ses_test", direct("ses_beta")),
        msg("m5", "ses_beta", direct("beta")),
        msg("m6", "ses_gone", Target::Broadcast),
        msg("m7", "ses_beta", Target::Channel("review".into())),
    ] {
        app.state.messages.push(m);
    }

    let ids: Vec<&str> = app
        .visible_messages()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["m1", "m3", "m4", "m6"],
        "本專案發送、寄給本專案、或無法判斷的訊息才顯示"
    );

    // Unread only counts messages visible on screen; the first 3 were already seen.
    app.bus_visible = false;
    app.bus_seen = 3;
    assert_eq!(app.unread_bus(), 2, "m4 與 m6 尚未看過");

    app.scope_here = false;
    assert_eq!(app.visible_messages().len(), 7);
    assert_eq!(app.unread_bus(), 4);
}

#[test]
fn initial_snapshot_does_not_count_bus_history_as_unread() {
    let mut app = test_app();
    app.bus_visible = false;
    let msg = |id: u64| BusMessage {
        id: format!("m{id}"),
        from: "ses_a".into(),
        to: Target::Broadcast,
        kind: MsgKind::Chat,
        body: "x".into(),
        reply_to: None,
        ts: id,
        project_root: None,
    };
    let mut state = State::new();
    for i in 0..3 {
        state.messages.push(msg(i));
    }
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Snapshot {
            state: Box::new(state),
        },
    );
    assert_eq!(app.unread_bus(), 0, "啟動前的歷史訊息不算未讀");

    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 1,
                event: ertangle_core::Event::BusMessage { message: msg(9) },
            }),
        },
    );
    assert_eq!(app.unread_bus(), 1, "啟動後新進的才算未讀");
}

#[test]
fn bus_unread_accounts_for_message_cap_trimming() {
    let mut app = test_app();
    app.bus_visible = false;
    let msg = |id: u64| BusMessage {
        id: format!("m{id}"),
        from: "ses_a".into(),
        to: Target::Broadcast,
        kind: MsgKind::Chat,
        body: "x".into(),
        reply_to: None,
        ts: id,
        project_root: None,
    };
    let mut state = State::new();
    for i in 0..ertangle_core::MESSAGE_CAP {
        state.messages.push(msg(i as u64));
    }
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Snapshot {
            state: Box::new(state),
        },
    );
    assert_eq!(app.unread_bus(), 0);

    // Adding a message at capacity drops one from the front; seen index must shift forward accordingly.
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 1,
                event: ertangle_core::Event::BusMessage {
                    message: msg(ertangle_core::MESSAGE_CAP as u64),
                },
            }),
        },
    );
    assert_eq!(app.state.messages.len(), ertangle_core::MESSAGE_CAP);
    assert_eq!(app.unread_bus(), 1);
}

#[test]
fn header_shows_log_failure_indicator() {
    let mut app = sample_app(&["hi"]);
    let (_, text_ok) = render_size(&mut app, 120, 40);
    assert!(!text_ok.contains("log ✗"));

    app.state.log_ok = false;
    let (_, text_err) = render_size(&mut app, 120, 40);
    assert!(text_err.contains("log ✗"));
}

#[test]
fn tool_lines_are_not_mangled_by_markdown() {
    let mut app = sample_app(&["x"]);
    let id = app.selected_id().unwrap();
    app.state
        .transcripts
        .get_mut(&id)
        .unwrap()
        .push_back("▸ mcp__ertangle__ertangle_peers: {\"timeout_ms\":1}".to_string());
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(text.contains("mcp__ertangle__ertangle_peers"), "{text}");
    assert!(text.contains("timeout_ms"));
}

#[test]
fn tool_like_lines_inside_code_fence_do_not_break_fence_state() {
    let lines = [
        "```text".to_string(),
        "▸ fake tool inside code".to_string(),
        "  ✓ fake ok inside code".to_string(),
        "```".to_string(),
        "**bold after**".to_string(),
    ];
    let (rendered, _, _) = crate::draw::render_transcript_slice(
        lines.iter(),
        false,
        &crate::app::TranscriptFilter::default(),
        Now::default(),
        crate::draw::SliceLayout {
            slots: &Default::default(),
            first: 0,
            width: 80,
            airy: false,
            above: crate::draw::Above::default(),
            names: &Default::default(),
        },
        &crate::theme::Theme::default(),
    );
    let plain: Vec<String> = rendered
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    // After closing fence, **bold after** must be rendered as Markdown bold (stripped of **), not trapped in a new fence.
    assert!(
        plain.last().is_some_and(|l| l == "bold after"),
        "expected bold after fence, got: {plain:?}"
    );
}

#[test]
fn space_menu_tree_has_session_and_git_groups() {
    let (_, root) = crate::menu::menu_items(&[]).unwrap();
    assert!(root.iter().any(|i| i.key == 's') && root.iter().any(|i| i.key == 'g'));
    let (_, s) = crate::menu::menu_items(&['s']).unwrap();
    assert!(s.iter().any(|i| i.key == 'n') && s.iter().any(|i| i.key == 'x'));
    let (_, g) = crate::menu::menu_items(&['g']).unwrap();
    assert!(g
        .iter()
        .any(|i| i.key == 'r' && matches!(i.act, crate::menu::Act::Cmd("merge --resolve"))));
    assert!(crate::menu::menu_items(&['z']).is_none());
}

#[test]
fn picker_filters_and_offers_default_model() {
    let choices = crate::menu::model_choices(&AgentKind::ClaudeCode);
    assert_eq!(choices[0].1, "");
    assert!(choices.iter().any(|(_, v)| v == "opus"));
    // Both aliases and pinned versions must be selectable.
    assert!(choices.iter().any(|(_, v)| v == "fable"));
    assert!(choices.iter().any(|(_, v)| v == "claude-opus-5-5"));
    assert!(choices.iter().any(|(_, v)| v == "claude-sonnet-4-6"));
    let p = crate::menu::Picker {
        stage: crate::menu::PickStage::Agent,
        resume_scope: Default::default(),
        title: "t".into(),
        items: choices,
        base_items: vec![],
        search_root: Default::default(),
        filter: "op".into(),
        filter_cursor: 2,
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    };
    let vis = p.visible();
    assert!(vis
        .iter()
        .all(|(l, v)| l.contains("op") || v.contains("op")));
    assert!(!vis.is_empty());
}

#[test]
fn antigravity_models_are_offered_in_choices_and_command_candidates() {
    let choices = crate::menu::model_choices(&AgentKind::Antigravity);
    assert_eq!(choices[0].1, "");
    assert!(choices.iter().any(|(_, v)| v == "gemini-4-neon"));
    assert!(choices.iter().any(|(_, v)| v == "gemini-4-hydrogen"));

    let mut app = test_app();
    let id = SessionId::from("ses_agy_test");
    let mut s = sample_app(&[]).state.sessions.remove("ses_test").unwrap();
    s.id = id.clone();
    s.kind = AgentKind::Antigravity;
    s.status = SessionStatus::Idle;
    app.state.sessions.insert(id.clone(), s);
    app.selected = 0;

    let (_, cands) = crate::commands::arg_candidates(&app, ":model ").unwrap();
    assert!(
        cands.iter().any(|(v, _)| v == "gemini-4-neon"),
        "candidates should offer gemini-4-neon, got {cands:?}"
    );
    assert!(
        cands.iter().any(|(v, _)| v == "gemini-4-hydrogen"),
        "candidates should offer gemini-4-hydrogen, got {cands:?}"
    );
}

#[test]
fn parses_models_output_and_skips_status_lines() {
    let out = "Fetching available models...\ngemini-4-argon-medium\tGemini 4 Argon (Medium)\nollama/gemma4:12b\n\n";
    let m = ertangle_adapter::models::parse_models(out);
    assert_eq!(m.len(), 2);
    assert_eq!(m[0].1, "gemini-4-argon-medium");
    assert!(m[0].0.contains("Gemini 4 Argon"));
    assert_eq!(
        m[1],
        (
            "ollama/gemma4:12b".to_string(),
            "ollama/gemma4:12b".to_string()
        )
    );
}

#[test]
fn command_hints_list_matches_then_usage() {
    let all = crate::commands::command_hints("");
    assert!(all.len() > 10);
    let m = crate::commands::command_hints("me");
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].0, "merge");
    let usage = crate::commands::command_hints("merge --dr");
    assert_eq!(usage.len(), 1);
    assert!(usage[0].1.contains("dry-run"));
    let usage_res = crate::commands::command_hints("merge --re");
    assert_eq!(usage_res.len(), 1);
    assert!(usage_res[0].1.contains("resolve"));
    assert!(crate::commands::command_hints("zzz").is_empty());
}

#[test]
fn parses_codex_model_catalog_visible_only() {
    let out = r#"{"models":[{"slug":"a","display_name":"A","visibility":"list"},{"slug":"b","display_name":"B","visibility":"hide"}]}"#;
    let m = ertangle_adapter::models::parse_codex_models(out);
    assert_eq!(m, vec![("a  (A)".to_string(), "a".to_string())]);
    assert!(ertangle_adapter::models::parse_codex_models("not json").is_empty());
}

#[test]
fn effort_suffix_is_split_from_model_id() {
    use crate::menu::split_effort_suffix;
    assert_eq!(
        split_effort_suffix("gemini-4-argon-medium"),
        Some(("gemini-4-argon", "medium"))
    );
    assert_eq!(
        split_effort_suffix("gemini-4-hydrogen-xhigh"),
        Some(("gemini-4-hydrogen", "xhigh"))
    );
    assert_eq!(split_effort_suffix("gemini-pro-orchestrator-g1-pro"), None);
    assert_eq!(split_effort_suffix("ollama/gemma4:12b"), None);
}

#[test]
fn antigravity_models_are_grouped_by_base_name() {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(ertangle_adapter::models::ModelQuery {
        models: vec![
            (
                "gemini-4-argon-medium  (Gemini 4 Argon (Medium))".to_string(),
                "gemini-4-argon-medium".to_string(),
            ),
            (
                "gemini-4-argon-high  (Gemini 4 Argon (High))".to_string(),
                "gemini-4-argon-high".to_string(),
            ),
            ("plain".to_string(), "plain".to_string()),
        ],
        problem: None,
    })
    .unwrap();
    let mut p = crate::menu::Picker {
        stage: crate::menu::PickStage::Agent,
        resume_scope: Default::default(),
        title: "t".into(),
        items: vec![],
        base_items: vec![],
        search_root: Default::default(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: Some(rx),
        loading: true,
        group_effort: true,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    };
    p.poll_pending();
    let values: Vec<_> = p.items.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(values, vec!["gemini-4-argon", "plain"]);
    assert_eq!(p.variants["gemini-4-argon"], vec!["medium", "high"]);
    assert_eq!(p.items[0].0, "gemini-4-argon  (Gemini 4 Argon)");
    assert_eq!(p.load_error, None);
}

#[test]
fn model_query_problem_is_shown_in_picker() {
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(ertangle_adapter::models::ModelQuery {
        models: vec![],
        problem: Some("`agy models` failed".into()),
    })
    .unwrap();
    let mut app = App::new();
    app.picker = Some(crate::menu::Picker {
        stage: crate::menu::PickStage::Model(AgentKind::Antigravity),
        resume_scope: Default::default(),
        title: "t".into(),
        items: vec![("default".into(), String::new())],
        base_items: vec![],
        search_root: Default::default(),
        filter: String::new(),
        filter_cursor: 0,
        cursor: 0,
        pending: Some(rx),
        loading: true,
        group_effort: true,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    });
    app.mode = Mode::Pick;
    if let Some(p) = app.picker.as_mut() {
        p.poll_pending();
        assert!(!p.loading);
        assert!(p.load_error.is_some());
    }
    let screen = render(&mut app);
    assert!(screen.contains("agy models"), "畫面沒有顯示查詢問題");
}

// ---- Attachments (@file / image) ----

pub(crate) fn temp_dir_with(files: &[(&str, &[u8])]) -> std::path::PathBuf {
    let d = ertangle_test_support::temp_dir("ertangle-att");
    for (n, c) in files {
        std::fs::write(d.join(n), c).unwrap();
    }
    d
}

/// Tests run in the crate directory, which has a `Cargo.toml` too.
#[test]
fn a_relative_reference_is_the_sessions_file_not_the_one_where_the_tui_started() {
    let d = temp_dir_with(&[("Cargo.toml", b"mine")]);
    for text in ["@Cargo.toml", "@\"Cargo.toml\""] {
        let (_, atts) = crate::attach::extract_attachments(text, &d).unwrap();
        assert_eq!(atts[0].text.as_deref(), Some("mine"), "{text}");
    }
    // Not in the project: the file next to the TUI still works.
    let empty = temp_dir_with(&[]);
    let (_, atts) = crate::attach::extract_attachments("@Cargo.toml", &empty).unwrap();
    assert_eq!(atts.len(), 1);
}

#[test]
fn at_tokens_become_attachments_and_unknown_stay() {
    let d = temp_dir_with(&[
        ("notes.txt", b"hello\n"),
        ("pic.png", &[0x89, b'P', b'N', b'G', 1, 2, 3]),
    ]);
    let text = format!(
        "看 @{}/notes.txt 和 @{}/pic.png，另外 @nobody 與 a@b.com",
        d.display(),
        d.display()
    );
    let (body, atts) = crate::attach::extract_attachments(&text, &d).unwrap();
    assert_eq!(atts.len(), 2);
    assert!(body.contains("notes.txt") && body.contains("pic.png"));
    assert!(body.contains("@nobody") && body.contains("a@b.com"));
    assert_eq!(atts[0].mime, "text/plain");
    assert_eq!(atts[0].text.as_deref(), Some("hello\n"));
    assert!(atts[1].is_image() && atts[1].data.is_some());
}

#[test]
fn leading_at_file_is_not_a_peer_message() {
    let d = temp_dir_with(&[("a.txt", b"x")]);
    std::fs::create_dir_all(d.join("sub")).unwrap();
    assert!(crate::attach::leads_with_file(
        &format!("@{}/a.txt 看一下", d.display()),
        &d
    ));
    assert!(crate::attach::leads_with_file("@sub/ 看一下", &d));
    assert!(crate::attach::leads_with_file("@sub 看一下", &d));
    assert!(crate::attach::leads_with_file(
        &format!("@{}/sub 看一下", d.display()),
        &d
    ));
    assert!(!crate::attach::leads_with_file("@worker/a 嗨", &d));
}

#[test]
fn quoted_path_with_spaces_and_trailing_punctuation() {
    let d = temp_dir_with(&[("my file.txt", b"s"), ("b.txt", b"b")]);
    let (_, atts) = crate::attach::extract_attachments(
        &format!(
            "@\"{}/my file.txt\" 與 @{}/b.txt,",
            d.display(),
            d.display()
        ),
        &d,
    )
    .unwrap();
    assert_eq!(atts.len(), 2);
}

#[test]
fn oversized_image_is_rejected_and_binary_is_path_only() {
    let d = temp_dir_with(&[("bin.dat", &[0, 1, 2, 3])]);
    let (_, atts) =
        crate::attach::extract_attachments(&format!("@{}/bin.dat", d.display()), &d).unwrap();
    assert!(atts[0].text.is_none() && atts[0].data.is_none());
    let big = d.join("big.png");
    std::fs::write(
        &big,
        vec![0u8; (ertangle_core::MAX_IMAGE_BYTES + 1) as usize],
    )
    .unwrap();
    assert!(crate::attach::extract_attachments(&format!("@{}", big.display()), &d).is_err());
}

#[test]
fn path_completion_and_pasted_paths() {
    let d = temp_dir_with(&[("alpha.txt", b"1"), ("alpine.md", b"2")]);
    let c = crate::attach::complete_path(&format!("{}/alp", d.display()));
    assert_eq!(c.len(), 2);
    assert!(crate::attach::common_prefix(&c).ends_with("/alp"));
    let p = d.join("alpha.txt");
    assert_eq!(
        crate::attach::pasted_file_ref(&format!("'{}'", p.display())),
        Some(format!("@{} ", p.display()))
    );
    assert_eq!(
        crate::attach::pasted_file_ref(&format!("file://{}", p.display())),
        Some(format!("@{} ", p.display()))
    );
    assert!(crate::attach::pasted_file_ref("not a file").is_none());
}

#[test]
fn fuzzy_search_ranks_basename_hits_first() {
    use crate::attach::fuzzy_score;
    let best = fuzzy_score("main", "src/main.rs").unwrap();
    let worse = fuzzy_score("main", "docs/maintenance/index.md").unwrap();
    assert!(best > worse);
    assert!(fuzzy_score("zzz", "src/main.rs").is_none());
    // Subsequence match: mrs matches main.rs
    assert!(fuzzy_score("mrs", "src/main.rs").is_some());
}

#[test]
fn project_search_finds_files_and_resolves_bare_names() {
    let d = temp_dir_with(&[("top.txt", b"t")]);
    std::fs::create_dir_all(d.join("src/deep")).unwrap();
    std::fs::write(d.join("src/deep/needle.rs"), "fn x(){}").unwrap();
    std::fs::write(d.join("src/other.rs"), "").unwrap();
    let hits = crate::attach::suggestions(&d, "needle", 5);
    assert_eq!(hits.first().map(String::as_str), Some("src/deep/needle.rs"));
    // Typing just the filename also attaches (unique match).
    let (body, atts) = crate::attach::extract_attachments("看 @needle.rs 吧", &d).unwrap();
    assert_eq!(atts.len(), 1);
    assert_eq!(body, "看 needle.rs 吧");
    // Do not guess when no file exists.
    let (_, none) = crate::attach::extract_attachments("@nothing.rs", &d).unwrap();
    assert!(none.is_empty());
}

#[test]
fn attach_suggestions_search_local_and_relative_paths_across_segments() {
    let root = ertangle_test_support::temp_dir("attach_path_search");
    let proj = root.join("Development/ertangle/crates/ertangle-tui/src");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join("attach.rs"), "").unwrap();
    std::fs::create_dir_all(root.join("sibling")).unwrap();
    std::fs::write(root.join("sibling/notes.md"), "").unwrap();

    // Absolute path with fuzzy intermediate directories (`dev/ert/tui/att`).
    let q_abs = format!("{}/dev/ert/tui/att", root.display());
    let abs_hits = crate::attach::suggestions(&proj, &q_abs, 5);
    assert_eq!(
        abs_hits.first().map(String::as_str),
        Some(proj.join("attach.rs").to_string_lossy().as_ref())
    );

    // `./` prefix in project-relative search.
    let rel_hits = crate::attach::suggestions(&root.join("Development/ertangle"), "./src/att", 5);
    assert_eq!(
        rel_hits.first().map(String::as_str),
        Some("crates/ertangle-tui/src/attach.rs")
    );

    // `../` parent-relative search.
    let parent_hits = crate::attach::suggestions(&root.join("Development"), "../sib/not", 5);
    assert_eq!(
        parent_hits.first().map(String::as_str),
        Some("../sibling/notes.md")
    );
}

#[test]
fn current_at_token_reads_text_before_cursor() {
    assert_eq!(
        crate::attach::current_at_token("看 @src/ma", 9),
        Some((2, "src/ma".to_string()))
    );
    assert_eq!(crate::attach::current_at_token("a@b", 3), None);
    assert_eq!(
        crate::attach::current_at_token("看 @a 然後", 4),
        Some((2, "a".to_string()))
    );
}

#[test]
fn help_panel_lists_sections_and_closes() {
    let mut app = sample_app(&["x"]);
    crate::help::open_help(&mut app);
    assert_eq!(app.mode, Mode::Help);
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(
        squash(&text).contains("說明") && text.contains("Space"),
        "{text}"
    );
    crate::help::handle_help_key(&mut app, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn help_tabs_switch_wrap_and_clamp() {
    let mut app = sample_app(&["x"]);
    crate::help::open_help(&mut app);
    assert_eq!(app.help_tab, 0);
    assert_eq!(crate::help::tab_title(0), "全部");
    assert_eq!(crate::help::tab_title(1), "常用");
    let max_tab = crate::help::tab_count() - 1;

    help_key(&mut app, KeyCode::Tab);
    assert_eq!(app.help_tab, 1);
    help_key(&mut app, KeyCode::BackTab);
    assert_eq!(app.help_tab, 0);
    help_key(&mut app, KeyCode::BackTab);
    assert_eq!(app.help_tab, max_tab, "BackTab wraps to the last tab");

    help_key(&mut app, KeyCode::Char('3'));
    assert_eq!(app.help_tab, 2);
    help_key(&mut app, KeyCode::Char('9'));
    assert_eq!(app.help_tab, max_tab, "number keys clamp to available tabs");

    // Selecting a tab keeps only that section's lines.
    let lines = crate::help::filtered_help_lines(2, "");
    assert_eq!(lines.iter().filter(|(is_title, _, _)| *is_title).count(), 1);
    assert!(lines
        .iter()
        .any(|(is_title, k, _)| *is_title && k == "prompt 輸入"));

    // Switching tabs resets scroll.
    app.help_tab = 0;
    app.help_scroll = 5;
    help_key(&mut app, KeyCode::Tab);
    assert_eq!(app.help_scroll, 0);
}

#[test]
fn help_search_filters_case_insensitively_and_esc_clears_first() {
    let mut app = sample_app(&["x"]);
    crate::help::open_help(&mut app);
    help_key(&mut app, KeyCode::Char('/'));
    assert!(app.help_searching);

    for c in "SPAWN".chars() {
        help_key(&mut app, KeyCode::Char(c));
    }
    assert_eq!(app.help_search, "SPAWN");
    assert_eq!(app.help_scroll, 0);
    let lower = crate::help::filtered_help_lines(app.help_tab, "spawn");
    let upper = crate::help::filtered_help_lines(app.help_tab, &app.help_search);
    assert_eq!(
        crate::help::match_count(&lower),
        crate::help::match_count(&upper),
        "search is case-insensitive"
    );
    assert!(
        lower
            .iter()
            .any(|(is_title, k, _)| !is_title && k == ":spawn"),
        "key match keeps :spawn"
    );

    // Backspace pops one character.
    help_key(&mut app, KeyCode::Backspace);
    assert_eq!(app.help_search, "SPAW");

    // Enter leaves input mode but keeps the filter for scrolling.
    help_key(&mut app, KeyCode::Enter);
    assert!(!app.help_searching);
    assert_eq!(app.help_search, "SPAW");

    // Esc clears the non-empty search first, staying in Help.
    help_key(&mut app, KeyCode::Esc);
    assert_eq!(app.help_search, "");
    assert_eq!(app.mode, Mode::Help);
    assert_eq!(app.help_scroll, 0);

    // Esc again closes Help.
    help_key(&mut app, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn help_search_matches_translated_description() {
    let lines = crate::help::filtered_help_lines(0, "剪貼簿");
    let count = crate::help::match_count(&lines);
    assert!(count >= 1, "description search should find rows: {lines:?}");
    assert!(lines
        .iter()
        .any(|(is_title, k, _)| !is_title && k == "Ctrl-V"));
    // Headers survive only for sections that still have matches.
    assert!(lines
        .iter()
        .any(|(is_title, k, _)| *is_title && k == "prompt 輸入"));
}

#[test]
fn help_scroll_is_clamped_and_reset() {
    let mut app = sample_app(&["x"]);
    crate::help::open_help(&mut app);
    app.help_scroll = 3;
    help_key(&mut app, KeyCode::Char('g'));
    assert_eq!(app.help_scroll, 0);

    help_key(&mut app, KeyCode::Char('G'));
    let total = crate::help::filtered_help_lines(app.help_tab, &app.help_search).len();
    assert_eq!(app.help_scroll, total.saturating_sub(1));

    // Typing a query while searching resets scroll.
    app.help_scroll = 4;
    help_key(&mut app, KeyCode::Char('/'));
    assert_eq!(app.help_scroll, 0);
    help_key(&mut app, KeyCode::Char('a'));
    assert_eq!(app.help_scroll, 0);
}

#[test]
fn help_renders_tabs_and_search_on_narrow_and_wide_terminals() {
    for (w, h) in [(40u16, 10u16), (160, 60)] {
        let mut app = sample_app(&["x"]);
        crate::help::open_help(&mut app);
        let (_, text) = render_size(&mut app, w, h);
        assert!(squash(&text).contains("說明"), "{w}x{h}: {text}");
        assert!(squash(&text).contains("全部"), "{w}x{h}: {text}");

        help_key(&mut app, KeyCode::Char('/'));
        for c in "task".chars() {
            help_key(&mut app, KeyCode::Char(c));
        }
        let (_, text) = render_size(&mut app, w, h);
        assert!(text.contains("task"), "{w}x{h}: {text}");
        assert!(squash(&text).contains("結果"), "{w}x{h}: {text}");
    }
}

#[test]
fn help_underline_tabs_render_and_switch_on_click() {
    let mut app = sample_app(&["x"]);
    crate::help::open_help(&mut app);
    let (_term, text) = render_size(&mut app, 120, 40);
    assert!(
        text.contains('━'),
        "active tab uses an underline indicator: {text}"
    );
    assert!(
        !text.contains("[全部]"),
        "tabs must not use bracket styling: {text}"
    );

    let (rect, idx) = app
        .help_tab_areas
        .iter()
        .find(|(_, i)| *i == 2)
        .copied()
        .expect("help tab rect recorded");
    app.help_scroll = 5;
    app.help_searching = true;
    let (mut w, _peer) = pair_writer();
    let ev = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.help_tab, idx);
    assert_eq!(app.help_scroll, 0);
    assert!(!app.help_searching);

    // Re-render: the white `━` sits exactly under the newly active tab.
    let (term, _text) = render_size(&mut app, 120, 40);
    let (rect, _) = app
        .help_tab_areas
        .iter()
        .find(|(_, i)| *i == 2)
        .copied()
        .expect("help tab rect recorded after switch");
    let underline = row_text(&term, rect.y + 1);
    assert!(
        underline
            .chars()
            .skip(rect.x as usize)
            .take(rect.width as usize)
            .all(|c| c == '━'),
        "underline under active tab: {underline}"
    );
}

fn help_key(app: &mut App, code: KeyCode) {
    crate::help::handle_help_key(app, KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn header_hides_default_flags_and_shows_deviations() {
    let mut app = sample_app(&["x"]);
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(!text.contains("layout:") && !text.contains("mouse:") && !text.contains("think:"));
    app.show_thoughts = true;
    app.raw_md = true;
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(
        squash(&text).contains("[思考]") && text.contains("[raw]"),
        "{text}"
    );
}

#[test]
fn tool_runs_fold_into_one_line_but_keep_failures() {
    let src: Vec<String> = [
        "hello",
        "▸ Read a.rs",
        "  ✓ ok",
        "▸ Bash cargo test",
        "  ✗ exit 1",
        "▸ Read b.rs",
        "  ✓ ok",
        "▸ Bash ls",
        "  ✓ ok",
        "done",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let folded =
        crate::app::visible_transcript(src.iter(), &filter(false, false, false), Now::default());
    assert_eq!(folded.len(), 5, "{folded:?}");
    assert!(
        folded[1].contains("▸ 2 個工具 · Bash ls")
            || folded[1].contains("▸ 2 個工具 · Bash cargo test"),
        "{folded:?}"
    );
    assert!(folded.iter().any(|l| l.contains("✗ exit 1")));
    let full =
        crate::app::visible_transcript(src.iter(), &filter(false, true, false), Now::default());
    assert_eq!(full.len(), src.len());
}

#[test]
fn history_recalls_dedups_and_restores_draft() {
    let mut h = crate::history::History::default();
    h.push("one");
    h.push("two");
    h.push("two");
    h.push("   ");
    assert_eq!(h.prev("draft").as_deref(), Some("two"));
    assert_eq!(h.prev("x").as_deref(), Some("one"));
    assert_eq!(h.prev("x").as_deref(), Some("one"), "stays at oldest");
    assert_eq!(h.next().as_deref(), Some("two"));
    assert_eq!(
        h.next().as_deref(),
        Some("draft"),
        "past newest returns the draft"
    );
    assert_eq!(h.next(), None);
}

#[test]
fn history_persists_across_loads() {
    let dir = ertangle_test_support::temp_dir("ertangle-hist");
    let path = dir.join("h.jsonl");
    let mut h = crate::history::History::load(Some(path.clone()));
    h.push("第一則 \"quoted\"");
    h.push("second");
    let mut h2 = crate::history::History::load(Some(path));
    assert_eq!(h2.prev("").as_deref(), Some("second"));
    assert_eq!(h2.prev("").as_deref(), Some("第一則 \"quoted\""));
}

#[test]
fn tui_queue_and_unqueue_preserve_original_input_with_at_filename() {
    use std::io::{BufRead, BufReader};
    let d = temp_dir_with(&[("foo.rs", b"fn main() {}\n")]);
    let mut app = sample_app(&[]);
    app.state.sessions.get_mut("ses_test").unwrap().cwd = d.to_string_lossy().to_string();
    let (mut w, peer) = pair_writer();

    // Enqueue raw text containing `@foo.rs`.
    crate::commands::execute_command(&mut app, &mut w, "queue 請檢查 @foo.rs 的實作").unwrap();
    assert_eq!(
        app.state.queues.get("ses_test").map(Vec::as_slice),
        Some(&["請檢查 @foo.rs 的實作".to_string()][..])
    );

    // Simulate daemon broadcasting QueueChanged; verify State.queues stores raw input text.
    app.state.apply(&ertangle_core::Record {
        seq: 10,
        ts: 10,
        event: ertangle_core::Event::QueueChanged {
            session: "ses_test".into(),
            items: vec!["第一則".into(), "請檢查 @foo.rs 的實作".into()],
        },
    });
    crate::commands::execute_command(&mut app, &mut w, "queue").unwrap();
    assert!(app.status.contains("排隊 2 則"), "{}", app.status);

    // `:unqueue` pops the last entry; app.input should have the raw input text with `@foo.rs` and enter Mode::Prompt.
    crate::commands::execute_command(&mut app, &mut w, "unqueue").unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "請檢查 @foo.rs 的實作");
    assert_eq!(app.input_cursor, app.input.chars().count());
    assert_eq!(
        app.state.queues.get("ses_test").map(Vec::as_slice),
        Some(&["第一則".to_string()][..])
    );

    // `:queue clear` clears the queue and sends QueueClear.
    crate::commands::execute_command(&mut app, &mut w, "queue clear").unwrap();
    assert!(!app.state.queues.contains_key("ses_test"));

    let mut reader = BufReader::new(peer);
    let mut line1 = String::new();
    let mut line2 = String::new();
    let mut line3 = String::new();
    reader.read_line(&mut line1).unwrap();
    reader.read_line(&mut line2).unwrap();
    reader.read_line(&mut line3).unwrap();
    let req1: Request = ertangle_protocol::decode_line(&line1).unwrap();
    let req2: Request = ertangle_protocol::decode_line(&line2).unwrap();
    let req3: Request = ertangle_protocol::decode_line(&line3).unwrap();
    match req1 {
        Request::Prompt {
            session,
            text,
            attachments,
            queue,
        } => {
            assert_eq!(session, "ses_test");
            assert_eq!(text, "請檢查 foo.rs 的實作");
            assert!(queue);
            assert_eq!(attachments.len(), 1);
            assert_eq!(
                attachments[0].raw_prompt.as_deref(),
                Some("請檢查 @foo.rs 的實作")
            );
        }
        other => panic!("unexpected req1: {other:?}"),
    }
    assert!(matches!(req2, Request::QueuePop { session } if session == "ses_test"));
    assert!(matches!(req3, Request::QueueClear { session } if session == "ses_test"));
}

#[test]
fn inputbox_wraps_and_tracks_cursor() {
    use crate::inputbox::{cursor_pos, index_at, line_bounds, rows};
    // Width 4: CJK chars take 2 columns, so 2 chars per row.
    let t = "一二三四五";
    let r = rows(t, 4);
    assert_eq!(r.len(), 3);
    assert_eq!(cursor_pos(t, &r, 0), (0, 0));
    assert_eq!(
        cursor_pos(t, &r, 2),
        (1, 0),
        "wrap boundary belongs to next row"
    );
    assert_eq!(
        cursor_pos(t, &r, 5),
        (2, 2),
        "end of input stays on the last row"
    );
    // Explicit newline
    let t = "ab\ncd\n";
    let r = rows(t, 10);
    assert_eq!(r.len(), 3);
    assert_eq!(
        cursor_pos(t, &r, 2),
        (0, 2),
        "cursor before newline is on the first row"
    );
    assert_eq!(cursor_pos(t, &r, 3), (1, 0));
    assert_eq!(cursor_pos(t, &r, 6), (2, 0));
    assert_eq!(index_at(t, &r, 1, 1), 4);
    assert_eq!(index_at(t, &r, 1, 9), 5, "clamps to row end");
    assert_eq!(line_bounds(t, 4), (3, 5));
    assert_eq!(rows("", 10).len(), 1);
}

#[test]
fn multiline_input_keys_and_paste() {
    let mut app = test_app();
    app.mode = Mode::Prompt;
    app.input_inner_w = 20;
    handle_paste(&mut app, "line1\r\nline2\nline3");
    assert_eq!(app.input, "line1\nline2\nline3");
    // Up moves the cursor within multiline text first rather than recalling history.
    app.prompt_history.push("old");
    assert!(crate::input::move_cursor_row(&mut app, true));
    assert!(crate::input::move_cursor_row(&mut app, true));
    assert!(
        !crate::input::move_cursor_row(&mut app, true),
        "top row falls through to history"
    );
    assert!(crate::input::move_cursor_row(&mut app, false));
    // Command line stays single-line: newlines become spaces.
    app.mode = Mode::Command;
    app.input.clear();
    app.input_cursor = 0;
    handle_paste(&mut app, "a\nb");
    assert_eq!(app.input, "a b");
}

#[test]
fn scope_filters_sessions_by_project_and_names_disambiguate() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    let mk = |id: &str, cwd: &str, root: Option<&str>| ertangle_core::Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: id.into(),
        kind: AgentKind::OpenCode,
        label: id.into(),
        cwd: cwd.into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Idle,
        model: None,
        cost: Cost::default(),
        parent: None,
        created_ms: 1,
        transport: "acp".into(),
        status_note: None,
        repo_root: root.map(String::from),
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };
    for s in [
        mk("a", "/work/alpha", None),
        mk("b", "/work/alpha-wt/b", Some("/work/alpha")),
        mk("c", "/work/beta", None),
    ] {
        app.state.sessions.insert(s.id.clone(), s);
    }
    assert_eq!(app.session_ids().len(), 3);
    assert_eq!(app.project_count(), 2);
    crate::app::toggle_scope(&mut app, Some(true));
    let ids = app.session_ids();
    assert_eq!(ids.len(), 2);
    assert!(!ids.contains(&"c".to_string()));
    let roots = ["/a/app", "/b/app", "/c/x"];
    assert_eq!(crate::app::project_name("/a/app", &roots), "a/app");
    assert_eq!(crate::app::project_name("/c/x", &roots), "x");
}

/// Test App: session cwds are arbitrary, so disable "this project only" by default.
fn test_app() -> App {
    let mut app = App::new();
    app.scope_here = false;
    // Never touch the real user config or its hidden-project list from tests.
    app.hidden_projects.clear();
    app.global_config_path = std::env::temp_dir()
        .join(format!("ertangle-test-cfg-{}", std::process::id()))
        .join("config.toml");
    app.startup_project_check = None;
    app.remote_addr = None;
    // Answer-key arming is covered by dedicated tests; others answer right away.
    app.question_arm_delay = std::time::Duration::ZERO;
    app
}

#[test]
fn input_box_selection_extracts_text_and_spans_rows() {
    use crate::inputbox::{selected_text, selection_range};
    assert_eq!(selection_range(None), None);
    assert_eq!(selection_range(Some((3, 3))), None, "點一下不算選取");
    assert_eq!(selection_range(Some((2, 5))), Some((2, 6)));
    assert_eq!(selection_range(Some((5, 2))), Some((2, 6)), "反向拖曳");
    assert_eq!(selected_text("你好世界", Some((0, 1))), "你好");
    assert_eq!(selected_text("abc\ndef", Some((2, 4))), "c\nd");
    assert_eq!(selected_text("abc", None), "");
}

#[test]
fn normal_mode_typing_nudges_instead_of_silently_ignoring() {
    let mut app = sample_app(&["hi"]);
    let (mut w, _peer) = pair_writer();
    let key = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    handle_key(&mut app, &mut w, key).unwrap();
    assert_eq!(app.mode, Mode::Normal, "不該自動進入輸入模式");
    assert!(app.input.is_empty());
    assert!(app.input_nudging(), "應顯示「先按 i 或 Enter」提示");
    assert!(app.status.contains("i") && app.status.contains("Enter"));

    // Typing only works after pressing `i`.
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "y");
}

#[test]
fn paste_in_normal_mode_enters_prompt_mode() {
    let mut app = sample_app(&["hi"]);
    handle_paste(&mut app, "hello");
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "hello");
}

#[test]
fn click_and_drag_in_input_box_selects_text() {
    let mut app = sample_app(&["hi"]);
    app.mode = Mode::Prompt;
    app.input = "hello world".into();
    app.input_cursor = 11;
    let _ = render_size(&mut app, 120, 40);
    let area = crate::inputbox::text_area(app.input_area);
    let (mut w, _peer) = pair_writer();

    // A click on the prompt column is outside the text: nothing is selected.
    let on_prompt = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x - 1,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, on_prompt).unwrap();
    assert_eq!(app.input_cursor, 11);

    // Click at the start of the text: move cursor there and start selection.
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, down).unwrap();
    assert_eq!(app.input_cursor, 0);
    assert_eq!(app.input_sel, Some((0, 0)));

    // Drag right to column 5 -> selects "hello".
    let drag = MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        ..down
    };
    handle_mouse(
        &mut app,
        &mut w,
        MouseEvent {
            column: area.x + 4,
            ..drag
        },
    )
    .unwrap();
    assert_eq!(
        crate::inputbox::selected_text(&app.input, app.input_sel),
        "hello"
    );
}

#[test]
fn click_on_input_box_in_normal_mode_starts_prompt() {
    let mut app = sample_app(&["hi"]);
    let _ = render_size(&mut app, 120, 40);
    let area = app.input_area;
    let (mut w, _peer) = pair_writer();
    let ev = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.mode, Mode::Prompt);
}

#[test]
fn all_scope_shows_project_chip_and_groups_by_project() {
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/beta".into();
    app.scope_here = false;
    let (_, text) = render_size(&mut app, 120, 40);
    let squashed: String = text.split_whitespace().collect();
    assert!(squashed.contains("beta"), "{text}");
    assert!(squashed.contains("[beta]·worker"), "{text}");
    assert!(
        !squashed.contains("Sessions"),
        "the list needs no title: {text}"
    );
}

#[test]
fn shutdown_needs_confirmation_while_sessions_are_live() {
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    peer.set_nonblocking(true).unwrap();
    crate::commands::execute_command(&mut app, &mut w, "shutdown").unwrap();
    assert!(!app.should_quit, "live session: must not shut down yet");
    assert!(app.status.contains(":shutdown!"), "{}", app.status);
    let mut buf = [0u8; 16];
    assert!(
        std::io::Read::read(&mut peer, &mut buf).is_err(),
        "nothing sent yet"
    );
    crate::commands::execute_command(&mut app, &mut w, "shutdown!").unwrap();
    assert!(app.should_quit);
}

#[test]
fn stop_only_kills_this_projects_sessions() {
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/beta".into();
    let (mut w, mut peer) = pair_writer();
    peer.set_nonblocking(true).unwrap();
    crate::commands::execute_command(&mut app, &mut w, "stop").unwrap();
    assert!(app.status.contains('0'), "{}", app.status);
    let mut buf = [0u8; 16];
    assert!(
        std::io::Read::read(&mut peer, &mut buf).is_err(),
        "other project untouched"
    );
}

// ---- T18: Tasks view ----

fn add_task(
    app: &mut App,
    id: &str,
    title: &str,
    status: ertangle_core::TaskStatus,
    assignee: Option<&str>,
    deps: &[&str],
) {
    app.state.tasks.insert(
        id.into(),
        ertangle_core::Task {
            id: id.into(),
            title: title.into(),
            detail: format!("detail-of-{id}"),
            status,
            assignee: assignee.map(String::from),
            created_by: None,
            depends_on: deps.iter().map(|d| d.to_string()).collect(),
            project_root: None,
            contract: None,
            review_round: 0,
            review_verdict: None,
            pending_done_after_review: false,
            amendments: Vec::new(),
            spawn: None,
            updated_ms: 1,
        },
    );
}

pub(crate) fn key(app: &mut App, w: &mut HostRouter, code: KeyCode) {
    handle_key(app, w, KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
}

#[test]
fn tasks_view_groups_by_status_in_every_layout() {
    use ertangle_core::TaskStatus::*;
    let mut app = sample_app(&["hi"]);
    add_task(
        &mut app,
        "tsk_aaa111",
        "alpha-task",
        Doing,
        Some("ses_test"),
        &[],
    );
    add_task(&mut app, "tsk_bbb222", "beta-task", Review, None, &[]);
    add_task(&mut app, "tsk_ccc333", "gamma-task", Todo, None, &[]);
    add_task(
        &mut app,
        "tsk_ddd444",
        "delta-task",
        Blocked,
        None,
        &["tsk_ccc333"],
    );
    add_task(&mut app, "tsk_eee555", "epsilon-task", Done, None, &[]);
    app.view = CenterView::Tasks;

    for layout in [LayoutMode::Three, LayoutMode::Two, LayoutMode::Tabs] {
        app.layout = layout;
        let (_, text) = render_size(&mut app, 120, 40);
        let mut last = 0;
        for group in [
            "doing (1)",
            "review (1)",
            "todo (1)",
            "blocked (1)",
            "done (1)",
        ] {
            let at = text
                .find(group)
                .unwrap_or_else(|| panic!("{layout:?}: 缺 {group}"));
            assert!(at > last, "{layout:?}: {group} 順序不對");
            last = at;
        }
        for title in [
            "alpha-task",
            "beta-task",
            "gamma-task",
            "delta-task",
            "epsilon-task",
        ] {
            assert!(text.contains(title), "{layout:?}: 缺 {title}");
        }
        assert!(text.contains("worker"), "{layout:?}: 缺負責人 label");
        assert!(text.contains("ccc333"), "{layout:?}: 缺相依性");
        assert!(
            text.contains("detail-of-tsk_aaa111"),
            "{layout:?}: 缺選取任務的說明"
        );
    }
}

#[test]
fn tab_cycles_through_tasks_view_and_clears_click_area() {
    let mut app = sample_app(&["hi"]);
    add_task(
        &mut app,
        "tsk_a",
        "one",
        ertangle_core::TaskStatus::Todo,
        None,
        &[],
    );
    let (mut w, _peer) = pair_writer();
    execute_command(&mut app, &mut w, "tasks").unwrap();
    assert_eq!(app.view, CenterView::Tasks);
    let _ = render_size(&mut app, 120, 40);
    assert!(app.tasks_area.width > 0);
    app.view = CenterView::Transcript;
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.tasks_area, Rect::default(), "沒畫任務視圖時要清空區域");
}

#[test]
fn task_cursor_moves_and_enter_jumps_to_assignee() {
    use ertangle_core::TaskStatus::*;
    let mut app = sample_app(&["hi"]);
    add_session(&mut app, "ses_other", "helper", 2);
    add_task(&mut app, "tsk_a", "first", Doing, Some("ses_test"), &[]);
    add_task(&mut app, "tsk_b", "second", Todo, Some("ses_other"), &[]);
    app.view = CenterView::Tasks;
    let (mut w, _peer) = pair_writer();
    assert_eq!(app.selected_id().as_deref(), Some("ses_test"));

    key(&mut app, &mut w, KeyCode::Char('j'));
    key(&mut app, &mut w, KeyCode::Char('j'));
    assert_eq!(app.task_cursor, 1, "游標不超過最後一個任務");
    assert_eq!(app.selected, 0, "任務視圖的 j/k 不動 session 選取");
    key(&mut app, &mut w, KeyCode::Char('k'));
    assert_eq!(app.task_cursor, 0);

    // Mouse wheel also moves the task cursor.
    let _ = render_size(&mut app, 120, 40);
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 50,
        row: 10,
        modifiers: KeyModifiers::NONE,
    };
    handle_mouse(&mut app, &mut w, wheel).unwrap();
    assert_eq!(app.task_cursor, 1);

    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.selected_id().as_deref(), Some("ses_other"));
    assert_eq!(app.view, CenterView::Transcript);
    assert_eq!(app.mode, Mode::Normal, "Enter 在任務視圖不該開 prompt");
}

#[test]
fn task_status_command_updates_selected_task() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    add_task(
        &mut app,
        "tsk_a",
        "first",
        ertangle_core::TaskStatus::Todo,
        None,
        &[],
    );
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 512];

    execute_command(&mut app, &mut w, "task-status done").unwrap();
    assert!(peer.read(&mut buf).is_err(), "不在任務視圖時不送出");

    app.view = CenterView::Tasks;
    execute_command(&mut app, &mut w, "task-status nonsense").unwrap();
    assert!(peer.read(&mut buf).is_err(), "狀態無效時不送出");

    execute_command(&mut app, &mut w, "task-status done").unwrap();
    let n = peer.read(&mut buf).unwrap();
    let sent = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(sent.contains("tsk_a") && sent.contains("done"), "{sent}");
    assert!(COMMANDS.iter().any(|(n, _)| *n == "task-status"));
}

#[test]
fn scope_here_hides_tasks_of_other_projects() {
    use ertangle_core::TaskStatus::Todo;
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/alpha".into();
    add_session(&mut app, "ses_beta", "beta-worker", 2);
    app.state.sessions.get_mut("ses_beta").unwrap().cwd = "/work/beta".into();
    add_task(&mut app, "tsk_a", "mine-task", Todo, Some("ses_test"), &[]);
    add_task(
        &mut app,
        "tsk_b",
        "theirs-task",
        Todo,
        Some("ses_beta"),
        &[],
    );
    add_task(&mut app, "tsk_c", "orphan-task", Todo, None, &[]);
    // Creator is in another project and unassigned: also counts as another project.
    add_task(&mut app, "tsk_d", "theirs-created", Todo, None, &[]);
    app.state.tasks.get_mut("tsk_d").unwrap().created_by = Some("ses_beta".into());
    app.view = CenterView::Tasks;
    // Compact list in Bus column ignores project scope; use two-column layout to test Tasks view alone.
    app.layout = LayoutMode::Two;

    app.scope_here = true;
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(
        text.contains("mine-task") && text.contains("orphan-task"),
        "{text}"
    );
    assert!(
        !text.contains("theirs-task") && !text.contains("theirs-created"),
        "{text}"
    );

    app.scope_here = false;
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(text.contains("theirs-task") && text.contains("theirs-created"));
}

// ---- T16: Search in transcript and diff ----

fn kev(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn type_keys(app: &mut App, w: &mut HostRouter, text: &str) {
    for c in text.chars() {
        handle_key(app, w, kev(KeyCode::Char(c))).unwrap();
    }
}

/// 60-line transcript (exceeds viewport); lines 5, 20, 41 contain `needle`, line 30 contains `Needle`.
fn search_app() -> App {
    let lines: Vec<String> = (0..60)
        .map(|i| match i {
            5 | 20 | 41 => format!("row {i} needle here"),
            30 => format!("row {i} Needle Upper"),
            _ => format!("row {i} filler"),
        })
        .collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut app = sample_app(&refs);
    app.raw_md = true; // 1:1 source-to-display line mapping for easy line-number checks
    render_size(&mut app, 120, 30); // Build md_cache first so setting transcript_scroll isn't reset by initial draw
    app
}

fn status_row(app: &mut App) -> String {
    let (term, _) = render_size(app, 120, 30);
    squash(&row_text(&term, 29))
}

#[test]
fn search_jumps_to_first_match_and_shows_count() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(0);
    render_size(&mut app, 120, 30);

    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    assert_eq!(app.mode, Mode::Search);
    let (_, text) = render_size(&mut app, 120, 30);
    assert!(squash(&text).contains("搜尋"), "輸入框標題要顯示搜尋");

    type_keys(&mut app, &mut w, "needle");
    assert_eq!(app.transcript_scroll, Some(5), "捲到第一個符合的行");
    let s = app.search.as_ref().unwrap();
    assert_eq!(s.matches, vec![5, 20, 30, 41], "全小寫查詢不分大小寫");
    assert!(status_row(&mut app).contains("1/4"));
    assert_eq!(app.transcript_offset, 5, "畫面第一行就是符合項");

    // Current match and other matches use distinct background colors; non-matching lines have no background.
    let (term, _) = render_size(&mut app, 120, 30);
    let buf = term.backend().buffer();
    let x = app.transcript_area.x + 1;
    let y = app.transcript_area.y + crate::draw::view_head(&app);
    assert_eq!(buf[(x, y)].bg, app.theme.warn);
    assert_eq!(buf[(x, y + 1)].bg, app.theme.bg);
    assert_eq!(buf[(x, y + 15)].bg, app.theme.surface);
}

#[test]
fn search_enter_cycles_forward_and_up_goes_back() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(0);
    render_size(&mut app, 120, 30);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "needle");

    let mut seen = vec![app.transcript_scroll];
    for _ in 0..4 {
        handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
        seen.push(app.transcript_scroll);
    }
    assert_eq!(
        seen,
        vec![Some(5), Some(20), Some(30), Some(41), Some(5)],
        "最後一個之後繞回第一個"
    );
    assert!(status_row(&mut app).contains("1/4"));

    handle_key(&mut app, &mut w, kev(KeyCode::Up)).unwrap();
    assert_eq!(
        app.transcript_scroll,
        Some(41),
        "↑ 從第一個反向繞到最後一個"
    );
    assert!(status_row(&mut app).contains("4/4"));
    handle_key(&mut app, &mut w, kev(KeyCode::Up)).unwrap();
    assert_eq!(app.transcript_scroll, Some(30));
    handle_key(&mut app, &mut w, kev(KeyCode::Down)).unwrap();
    assert_eq!(app.transcript_scroll, Some(41), "↓ 等同 Enter");
}

#[test]
fn search_starts_from_current_position() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(10);
    render_size(&mut app, 120, 30);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "needle");
    assert_eq!(app.transcript_scroll, Some(20), "從目前位置往後找");
    assert!(status_row(&mut app).contains("2/4"));
}

#[test]
fn search_is_smartcase() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    render_size(&mut app, 120, 30);

    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "upper");
    assert_eq!(
        app.search.as_ref().unwrap().matches,
        vec![30],
        "全小寫查詢找得到大寫內容"
    );
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();

    execute_command(&mut app, &mut w, "find Needle").unwrap();
    assert_eq!(app.mode, Mode::Search, ":find 進入搜尋模式");
    assert_eq!(
        app.search.as_ref().unwrap().matches,
        vec![30],
        "含大寫的查詢區分大小寫"
    );
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();

    execute_command(&mut app, &mut w, "find UPPER").unwrap();
    assert!(app.search.as_ref().unwrap().matches.is_empty());
    assert!(status_row(&mut app).contains("找不到"));
}

#[test]
fn search_without_match_keeps_scroll_position() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(12);
    render_size(&mut app, 120, 30);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "zzz-not-there");
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Up)).unwrap();
    assert_eq!(app.transcript_scroll, Some(12));
    assert!(status_row(&mut app).contains("找不到"));
    assert_eq!(app.transcript_offset, 12);

    // Missing match while following latest does not pause auto-follow.
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    app.transcript_scroll = None;
    render_size(&mut app, 120, 30);
    execute_command(&mut app, &mut w, "find zzz-not-there").unwrap();
    assert_eq!(app.transcript_scroll, None);
}

#[test]
fn search_updates_matches_on_new_output_without_moving() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(0);
    render_size(&mut app, 120, 30);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "needle");
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    render_size(&mut app, 120, 30);
    assert_eq!(app.transcript_scroll, Some(41));
    let off = app.transcript_offset;

    let buf = app.state.transcripts.get_mut("ses_test").unwrap();
    for i in 60..120 {
        buf.push_back(if i == 100 {
            "row 100 needle late".to_string()
        } else {
            format!("row {i} filler")
        });
    }
    // Bypass streaming throttle so this draw recomputes immediately.
    app.last_rebuild = std::time::Instant::now() - MD_REBUILD_INTERVAL * 2;
    assert!(
        status_row(&mut app).contains("4/5"),
        "新輸出裡的符合項要算進來"
    );
    let s = app.search.as_ref().unwrap();
    assert_eq!(s.matches, vec![5, 20, 30, 41, 100]);
    assert_eq!(s.current_line(), Some(41), "目前位置不會跳走");
    assert_eq!(app.transcript_scroll, Some(41));
    assert_eq!(app.transcript_offset, 41);
    assert!(off <= 41);
}

#[test]
fn search_near_bottom_is_not_scrolled_away_by_new_output() {
    let mut app = search_app();
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(25);
    render_size(&mut app, 120, 30);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "needle");
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    // Line 41 is on the last page: stays at the bottom without resuming auto-follow.
    render_size(&mut app, 120, 30);
    assert_eq!(app.transcript_scroll, Some(41));

    let buf = app.state.transcripts.get_mut("ses_test").unwrap();
    for i in 60..120 {
        buf.push_back(format!("row {i} filler"));
    }
    app.last_rebuild = std::time::Instant::now() - MD_REBUILD_INTERVAL * 2;
    let (_, text) = render_size(&mut app, 120, 30);
    assert_eq!(app.transcript_offset, 41);
    assert!(text.contains("row 41 needle here"));
}

#[test]
fn search_in_diff_view_moves_cursor() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.view = CenterView::Diff;
    app.diff_lines = vec![
        "diff --git a/f b/f".into(),
        "@@ -1,2 +1,3 @@".into(),
        " ctx".into(),
        "-old Target".into(),
        "+new target".into(),
        "+extra".into(),
    ];
    app.diff_gutter = build_gutter(&app.diff_lines);
    render(&mut app);

    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    type_keys(&mut app, &mut w, "target");
    assert_eq!(app.diff_cursor, 3);
    assert!(status_row(&mut app).contains("1/2"));
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.diff_cursor, 4);
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.diff_cursor, 3, "繞回第一個");
    assert_eq!(app.transcript_scroll, None, "不該動到逐字稿的捲動");

    // Diff reloaded: recompute matches.
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Diff {
            session: "ses_test".into(),
            branch: None,
            cwd: "/tmp".into(),
            diff: "+only target\n ctx".into(),
        },
    );
    assert_eq!(app.search.as_ref().unwrap().matches, vec![0]);
}

#[test]
fn search_escape_restores_normal_keys_and_remembers_query() {
    let mut app = search_app();
    add_session(&mut app, "ses_b", "second", 2);
    let (mut w, _peer) = pair_writer();
    app.transcript_scroll = Some(0);
    render_size(&mut app, 120, 30);
    assert_eq!(app.selected, 0);

    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    // During search, j/k/n/q are query characters, not Normal-mode keybindings.
    type_keys(&mut app, &mut w, "jknq");
    assert_eq!(app.input, "jknq");
    assert_eq!((app.selected, app.mode), (0, Mode::Search));
    assert!(!app.should_quit);
    for _ in 0..4 {
        handle_key(&mut app, &mut w, kev(KeyCode::Backspace)).unwrap();
    }
    type_keys(&mut app, &mut w, "needle");
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.transcript_scroll, Some(20));

    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.search.is_none());
    assert!(app.input.is_empty());
    assert_eq!(app.transcript_scroll, Some(20), "Esc 停在目前位置");
    assert!(app.status.contains("2/4"));

    handle_key(&mut app, &mut w, kev(KeyCode::Char('j'))).unwrap();
    assert_eq!(app.selected, 1, "j 恢復選下一個 session");
    handle_key(&mut app, &mut w, kev(KeyCode::Char('k'))).unwrap();
    assert_eq!(app.selected, 0);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('n'))).unwrap();
    assert_eq!(app.mode, Mode::Pick, "n 恢復建立 session");
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    assert_eq!(app.mode, Mode::Normal);

    // Pressing f again pre-fills the previous query.
    render_size(&mut app, 120, 30);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    assert_eq!(app.input, "needle");
    assert_eq!(app.search.as_ref().unwrap().matches.len(), 4);
}

#[test]
fn search_skips_hidden_lines_and_is_documented() {
    // "needle" only exists in an earlier thought line that was folded away; the fold
    // preview contains only the last thought, so it must not be searchable.
    let mut app = sample_app(&[
        "💭 hidden needle",
        "💭 secret thought",
        "visible secret",
        "plain",
    ]);
    let (mut w, _peer) = pair_writer();
    render(&mut app);
    execute_command(&mut app, &mut w, "find needle").unwrap();
    assert_eq!(
        app.search.as_ref().unwrap().matches.len(),
        0,
        "folded-away thought lines are not searchable"
    );
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    execute_command(&mut app, &mut w, "find visible").unwrap();
    assert_eq!(app.search.as_ref().unwrap().matches.len(), 1);
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();

    // Worktrees view does not support search.
    app.view = CenterView::Worktrees;
    handle_key(&mut app, &mut w, kev(KeyCode::Char('f'))).unwrap();
    assert_eq!(app.mode, Mode::Normal);

    assert!(COMMANDS.iter().any(|(n, _)| *n == "find"));
    let help = crate::help::help_lines();
    assert!(help.iter().any(|(_, k, _)| k == "f"));
    assert!(help.iter().any(|(_, k, _)| k == ":find"));
}

#[test]
fn resume_command_sends_request_and_is_discoverable() {
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    crate::commands::execute_command(&mut app, &mut w, "resume 繼續做").unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut peer), &mut line).unwrap();
    let req: Request = serde_json::from_str(line.trim()).unwrap();
    match req {
        Request::Resume { session, prompt } => {
            assert_eq!(session, "ses_test");
            assert_eq!(prompt.as_deref(), Some("繼續做"));
        }
        other => panic!("應送出 Resume，得到 {other:?}"),
    }

    // Without args and with no ended sessions, do not open picker and set status hint.
    crate::commands::execute_command(&mut app, &mut w, "resume").unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.status.contains("沒有可接續的 session"));

    // With ended sessions, no args opens the picker.
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Exited;
    crate::commands::execute_command(&mut app, &mut w, "resume").unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert!(app.picker.is_some());

    // Present in both Tab completion table and Space menu, with no duplicate session-layer shortcuts.
    assert!(crate::commands::COMMANDS
        .iter()
        .any(|(n, _)| *n == "resume"));
    let (_, items) = crate::menu::menu_items(&['s']).unwrap();
    assert!(items.iter().any(|i| i.key == 'r'));
    let mut keys: Vec<char> = items.iter().map(|i| i.key).collect();
    keys.sort_unstable();
    let n = keys.len();
    keys.dedup();
    assert_eq!(keys.len(), n, "Space s 選單有重複的快捷鍵");
}

#[test]
fn format_compact_age_produces_compact_strings() {
    use crate::menu::format_compact_age;
    assert_eq!(format_compact_age(10_000, 10_000), "0m");
    assert_eq!(format_compact_age(70_000, 10_000), "1m");
    assert_eq!(format_compact_age(3_600_000 + 10_000, 10_000), "1h");
    assert_eq!(format_compact_age(86_400_000 * 2 + 10_000, 10_000), "2d");
}

#[test]
fn resume_picker_lists_ended_filters_and_resumes() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    peer.set_read_timeout(Some(std::time::Duration::from_millis(100)))
        .unwrap();

    let now = ertangle_core::now_millis();

    // 1. Live session: should not appear in the list.
    let s_live = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_live".into(),
        kind: AgentKind::OpenCode,
        label: "worker/live".into(),
        cwd: "/tmp".into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Busy,
        model: Some("gpt-4".into()),
        cost: Cost::default(),
        parent: None,
        created_ms: now.saturating_sub(10_000),
        transport: "acp".into(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: Some("nav_live".into()),
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };

    // 2. Older ended session with native_id (resumable).
    let s_old = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_old".into(),
        kind: AgentKind::ClaudeCode,
        label: "worker/alpha".into(),
        cwd: "/tmp".into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Exited,
        model: Some("sonnet".into()),
        cost: Cost::default(),
        parent: None,
        created_ms: now.saturating_sub(200_000),
        transport: "acp".into(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: Some("nav_old".into()),
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };

    // 3. Newer failed session without native_id (not resumable).
    let s_new = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_new".into(),
        kind: AgentKind::Antigravity,
        label: "worker/beta".into(),
        cwd: "/tmp".into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Failed,
        model: None,
        cost: Cost::default(),
        parent: None,
        created_ms: now.saturating_sub(50_000),
        transport: "acp".into(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };

    app.state.sessions.insert("ses_live".into(), s_live);
    app.state.sessions.insert("ses_old".into(), s_old);
    app.state.sessions.insert("ses_new".into(), s_new);
    app.scope_here = true;
    app.home_project = "/tmp".into();

    crate::menu::start_resume_picker(&mut app);
    assert_eq!(app.mode, Mode::Pick);
    let picker = app.picker.as_ref().unwrap();
    // Lists only ended (Exited or Failed) sessions, 2 total.
    assert_eq!(picker.items.len(), 2);
    // Most recent first (ses_new before ses_old).
    assert_eq!(picker.items[0].1, "ses_new");
    assert_eq!(picker.items[1].1, "ses_old");

    // Check label formatting:
    // ses_new: Failed shows ✗, no model shows only kind, no native_id ends with –
    assert!(picker.items[0]
        .0
        .starts_with("✗ worker/beta  antigravity  "));
    assert!(picker.items[0].0.ends_with("  –"));

    // ses_old: Exited shows ✓, model is sonnet, has native_id ends with ↻
    assert!(picker.items[1]
        .0
        .starts_with("✓ worker/alpha  claude:sonnet  "));

    // If a resumable session is already selected on the left, the popup cursor should default to it.
    app.show_ended = true;
    let old_idx = app
        .session_ids()
        .iter()
        .position(|id| id == "ses_old")
        .unwrap();
    app.selected = old_idx;
    crate::menu::start_resume_picker(&mut app);
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.cursor, 1);
    assert_eq!(picker.items[picker.cursor].1, "ses_old");
    assert!(picker.items[1].0.ends_with("  ↻"));

    // Test typing filter.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('a'))).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Char('l'))).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Char('p'))).unwrap();
    {
        let p = app.picker.as_ref().unwrap();
        assert_eq!(p.visible().len(), 1);
        assert_eq!(p.visible()[0].1, "ses_old");
    }

    // Press Backspace to clear filter.
    handle_key(&mut app, &mut w, kev(KeyCode::Backspace)).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Backspace)).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Backspace)).unwrap();
    assert_eq!(app.picker.as_ref().unwrap().visible().len(), 2);

    // Cursor is at index 0 (ses_new, not resumable). Pressing Enter:
    // does not send Resume, keeps picker open, and shows non-resumable status hint.
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert!(app.picker.is_some());
    assert!(app.status.contains("沒有可接續的對話 id"));

    // Move cursor to index 1 (ses_old, resumable). Pressing Enter:
    // sends Request::Resume, closes picker, and shows resume requested status.
    handle_key(&mut app, &mut w, kev(KeyCode::Down)).unwrap();
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.picker.is_none());
    assert!(app.status.contains("已要求接續 worker/alpha"));

    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut peer), &mut line).unwrap();
    let req: Request = serde_json::from_str(line.trim()).unwrap();
    match req {
        Request::Resume { session, prompt } => {
            assert_eq!(session, "ses_old");
            assert_eq!(prompt, None);
        }
        other => panic!("應送出 Resume，得到 {other:?}"),
    }

    // 4. After removing ses_old (`SessionRemoved`), it enters archived_sessions and remains resumable in picker and `:resume`.
    app.state.apply(&ertangle_core::Record {
        seq: 10,
        ts: now,
        event: ertangle_core::Event::SessionRemoved {
            session: "ses_old".into(),
        },
    });
    assert!(!app.state.sessions.contains_key("ses_old"));
    assert!(app.state.archived_sessions.contains_key("ses_old"));

    crate::menu::start_resume_picker(&mut app);
    let picker = app.picker.as_ref().unwrap();
    assert!(
        picker
            .items
            .iter()
            .any(|(lbl, id)| id == "ses_old" && lbl.contains("[封存]") && lbl.ends_with("  ↻")),
        "已移除的歷史 session 應出現在選擇器中：{:?}",
        picker.items
    );
    app.picker = None;
    app.mode = Mode::Normal;

    // Supports direct `:resume worker/alpha <prompt>`.
    execute_command(&mut app, &mut w, "resume worker/alpha 繼續修 bug").unwrap();
    assert_eq!(app.pending_select.as_deref(), Some("ses_old"));
    let mut line2 = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut peer), &mut line2).unwrap();
    let req2: Request = serde_json::from_str(line2.trim()).unwrap();
    match req2 {
        Request::Resume { session, prompt } => {
            assert_eq!(session, "ses_old");
            assert_eq!(prompt.as_deref(), Some("繼續修 bug"));
        }
        other => panic!("應送出封存 session 的 Resume，得到 {other:?}"),
    }
}

#[test]
fn budget_command_and_session_list_budget_display() {
    use std::io::BufRead;
    let mut app = sample_app(&["hi"]);
    app.home_project = "/tmp".into();
    app.scope_here = true;
    {
        let s = app.state.sessions.get_mut("ses_test").unwrap();
        s.label = "w".into();
        s.branch = None;
        s.cost.usd = 1.20;
        s.budget_usd = Some(5.0);
    }
    // Far from its limit a budget is a detail of the quota panel, near it the title warns.
    let text = render(&mut app);
    assert!(!text.contains("$1.20/$5"), "{text}");
    let line = quota::session_line(&app).unwrap().to_string();
    assert!(line.contains("$1.20/$5"), "{line}");
    app.state.sessions.get_mut("ses_test").unwrap().cost.usd = 4.5;
    let text = render(&mut app);
    assert!(text.contains("$4.50/$5"), "{text}");

    let (mut w, peer) = pair_writer();
    crate::commands::execute_command(&mut app, &mut w, "budget 10").unwrap();
    assert!(app.status.contains("$10"), "{}", app.status);
    let mut line = String::new();
    std::io::BufReader::new(peer).read_line(&mut line).unwrap();
    let req: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    match req {
        Request::SessionBudget {
            session,
            budget_usd,
        } => {
            assert_eq!(session, "ses_test");
            assert_eq!(budget_usd, 10.0);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn native_commands_read_as_commands_with_their_output() {
    let mut app = sample_app(&[]);
    let apply = |app: &mut App, event| {
        app.state.apply(&ertangle_core::Record {
            seq: 1,
            ts: 1,
            event,
        })
    };
    let prompt = |text: &str| ertangle_core::Event::UserPrompt {
        session: "ses_test".into(),
        text: text.into(),
        from: None,
        pending: false,
        sent_ms: None,
        shell: false,
    };
    // Echoed before the agent reported its commands: re-marked once it does.
    apply(&mut app, prompt("/context"));
    apply(
        &mut app,
        ertangle_core::Event::SessionCommands {
            session: "ses_test".into(),
            commands: vec!["context".into()],
            details: Vec::new(),
        },
    );
    apply(
        &mut app,
        ertangle_core::Event::Output {
            session: "ses_test".into(),
            text: "⎿ | Category | Tokens |\n⎿ |---|---|\n⎿ | tools | 4k |\n".into(),
        },
    );
    apply(&mut app, prompt("/context all"));
    apply(&mut app, prompt("/nope"));
    let buf = &app.state.transcripts["ses_test"];
    assert_eq!(buf[0], "⌘ /context");
    assert_eq!(buf[4], "⌘ /context all");
    assert_eq!(buf[5], "❯ /nope", "unreported stays a typed prompt");

    let text = render(&mut app);
    assert!(text.contains("┃ /context"), "{text}");
    assert!(text.contains("⎿ "), "output gutter: {text}");
    assert!(text.contains("Category"), "{text}");
    assert!(!text.contains("|---|"), "table rendered: {text}");

    app.mode = Mode::Prompt;
    app.input = "/conte".into();
    let hints = crate::commands::line_hints(&app);
    assert_eq!(hints, [("context".to_string(), String::new())]);
}

/// Sample app whose selected session reported `compact`, `context` and `model` (shared with ertangle's `:model`).
fn app_with_agent_commands() -> App {
    let mut app = sample_app(&[]);
    app.state.apply(&ertangle_core::Record {
        seq: 1,
        ts: 1,
        event: ertangle_core::Event::SessionCommands {
            session: "ses_test".into(),
            commands: vec!["compact".into(), "context".into(), "model".into()],
            details: Vec::new(),
        },
    });
    app.selected = 0;
    app
}

/// Requests the TUI wrote so far, without blocking when there are none.
pub(crate) fn sent_requests(peer: &std::os::unix::net::UnixStream) -> Vec<Request> {
    use std::io::Read;
    peer.set_nonblocking(true).unwrap();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let mut reader = peer;
    while let Ok(n) = reader.read(&mut buf) {
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    String::from_utf8(raw)
        .unwrap()
        .lines()
        .map(|l| ertangle_protocol::decode_line(l).unwrap())
        .collect()
}

fn sent_prompt_texts(peer: &std::os::unix::net::UnixStream) -> Vec<String> {
    sent_requests(peer)
        .into_iter()
        .filter_map(|r| match r {
            Request::Prompt { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

fn press(app: &mut App, w: &mut HostRouter, c: char) {
    handle_key(app, w, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)).unwrap();
}

#[test]
fn colon_lists_only_ertangle_commands() {
    let mut app = app_with_agent_commands();
    let (mut w, _peer) = pair_writer();
    press(&mut app, &mut w, ':');
    assert_eq!(app.mode, Mode::Command);
    assert!(!app.on_slash_side());
    app.input = "co".into();
    let names: Vec<String> = crate::commands::line_hints(&app)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(names.iter().any(|n| n == "copy"), "{names:?}");
    assert!(
        !names.iter().any(|n| n == "compact" || n == "context"),
        "{names:?}"
    );
    app.input = "mod".into();
    let h = crate::commands::line_hints(&app);
    assert_eq!(h.len(), 1, "{h:?}");
    assert!(!h[0].1.contains("claude"), "ertangle's own model: {h:?}");
    // Tab completes only ertangle commands; the agent's `compact` is not offered.
    app.input = "compa".into();
    crate::input::complete_command_for_test(&mut app);
    assert_eq!(app.input, "compa");
    app.input = " :cop".into();
    crate::input::complete_command_for_test(&mut app);
    assert_eq!(app.input, " :copy ");
    let text = render(&mut app);
    assert!(text.contains("  : :copy"), "colon prompt: {text}");
    assert!(text.replace(' ', "").contains("ertangle命令"), "{text}");
}

#[test]
fn slash_lists_only_the_agents_commands() {
    let mut app = app_with_agent_commands();
    let (mut w, _peer) = pair_writer();
    press(&mut app, &mut w, '/');
    assert_eq!((app.mode, app.input.as_str()), (Mode::Prompt, "/"));
    let kind = app.state.sessions["ses_test"].kind.id().to_string();
    assert!(app.status.is_empty(), "{}", app.status);
    app.input = "/co".into();
    let h = crate::commands::line_hints(&app);
    let names: Vec<&str> = h.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["compact", "context"]);
    // Nothing was described, so the column stays empty.
    assert!(h.iter().all(|(_, d)| d.is_empty()), "{h:?}");
    app.input = "/".into();
    assert_eq!(crate::commands::line_hints(&app).len(), 3);
    // The prompt and the hint box title name the side and the agent.
    app.input = "/co".into();
    let text = render(&mut app);
    assert!(text.contains("  > /co"), "slash prompt: {text}");
    let squashed = text.replace(' ', "");
    assert!(squashed.contains(&format!("╭{kind}指令╮")), "{text}");
    assert!(!squashed.contains("ertangle命令"), "{text}");
}

#[test]
fn slash_hints_say_when_there_is_nothing_to_list() {
    let mut app = sample_app(&[]);
    app.mode = Mode::Prompt;
    app.input = "/".into();
    let h = crate::commands::line_hints(&app);
    assert_eq!(h.len(), 1, "{h:?}");
    assert!(
        h[0].0.is_empty() && h[0].1.contains("沒有回報任何指令"),
        "{h:?}"
    );
    let text = render(&mut app);
    assert!(text.replace(' ', "").contains("沒有回報任何指令"), "{text}");

    app.state.sessions.clear();
    let h = crate::commands::line_hints(&app);
    assert_eq!(h.len(), 1, "{h:?}");
    assert!(h[0].1.contains("沒有選取的 session"), "{h:?}");
    // Enter with no session reports the error and sends nothing.
    let (mut w, peer) = pair_writer();
    crate::commands::execute_slash(&mut app, &mut w, "compact").unwrap();
    assert!(app.status.contains("沒有選取的 session"), "{}", app.status);
    assert!(sent_requests(&peer).is_empty());
}

#[test]
fn shared_name_goes_to_the_side_of_the_key() {
    let mut app = app_with_agent_commands();
    let (mut w, peer) = pair_writer();
    // `/model` goes to the agent even though ertangle has `:model`.
    crate::commands::execute_slash(&mut app, &mut w, "model opus").unwrap();
    assert_eq!(sent_prompt_texts(&peer), ["/model opus"]);
    // `:model` stays ertangle's: nothing is sent to the agent as a prompt.
    crate::commands::execute_command(&mut app, &mut w, "model").unwrap();
    assert!(sent_prompt_texts(&peer).is_empty());
    // `//name` keeps forwarding from both lines.
    crate::commands::execute_slash(&mut app, &mut w, "//compact").unwrap();
    crate::commands::execute_command(&mut app, &mut w, "//compact").unwrap();
    assert_eq!(sent_prompt_texts(&peer), ["/compact", "/compact"]);
}

#[test]
fn slash_with_an_ertangle_only_name_points_to_colon() {
    let mut app = app_with_agent_commands();
    let (mut w, peer) = pair_writer();
    crate::commands::execute_slash(&mut app, &mut w, "merge").unwrap();
    assert!(sent_requests(&peer).is_empty());
    assert!(app.status.contains(":merge"), "{}", app.status);
    // The same from prompt input starting with `/`.
    crate::commands::submit_prompt_or_route(&mut app, &mut w, "/merge").unwrap();
    assert!(sent_requests(&peer).is_empty());
    assert!(app.status.contains(":merge"), "{}", app.status);
    // `//merge` forces it to the agent.
    crate::commands::execute_slash(&mut app, &mut w, "//merge").unwrap();
    assert_eq!(sent_prompt_texts(&peer), ["/merge"]);
}

#[test]
fn slash_with_an_unreported_name_is_sent_with_a_warning() {
    let mut app = app_with_agent_commands();
    let (mut w, peer) = pair_writer();
    crate::commands::execute_slash(&mut app, &mut w, "nope x").unwrap();
    assert_eq!(sent_prompt_texts(&peer), ["/nope x"]);
    assert!(app.status.contains("一般文字"), "{}", app.status);
    crate::commands::execute_slash(&mut app, &mut w, "/compact").unwrap();
    assert_eq!(sent_prompt_texts(&peer), ["/compact"]);
    assert!(app.status.contains("已送出 /compact"), "{}", app.status);
}

#[test]
fn colon_with_an_agent_only_name_points_to_slash() {
    let mut app = app_with_agent_commands();
    let (mut w, peer) = pair_writer();
    crate::commands::execute_command(&mut app, &mut w, "compact").unwrap();
    assert!(sent_requests(&peer).is_empty());
    assert!(app.status.contains("/compact"), "{}", app.status);
    crate::commands::execute_command(&mut app, &mut w, "zzz").unwrap();
    assert!(sent_requests(&peer).is_empty());
    assert!(
        app.status.contains("zzz") && !app.status.contains("/zzz"),
        "{}",
        app.status
    );
}

#[test]
fn prompt_input_with_a_leading_slash_offers_the_agents_commands() {
    let mut app = app_with_agent_commands();
    app.mode = Mode::Prompt;
    app.input = "/co".into();
    let names: Vec<String> = crate::commands::line_hints(&app)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert_eq!(names, ["compact", "context"]);
    let text = render(&mut app);
    assert!(text.contains("compact"), "hint box drawn: {text}");
    app.input = "/compa".into();
    app.input_cursor = app.input.chars().count();
    let (mut w, _peer) = pair_writer();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "/compact ");
    app.input = "/cop".into();
    crate::input::complete_command_for_test(&mut app);
    assert_eq!(app.input, "/cop");
}

#[test]
fn every_other_entry_to_the_command_line_is_the_colon_side() {
    let mut app = app_with_agent_commands();
    let (mut w, _peer) = pair_writer();
    press(&mut app, &mut w, '/');
    assert!(app.on_slash_side());
    app.mode = Mode::Normal;
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Command);
    assert!(!app.on_slash_side());
}

#[test]
fn set_command_offers_argument_candidates() {
    let mut app = sample_app(&[]);
    app.selected = 0;
    let cands = |app: &App, i: &str| -> Vec<String> {
        crate::commands::arg_candidates(app, i)
            .map(|(_, c)| c.into_iter().map(|(v, _)| v).collect())
            .unwrap_or_default()
    };
    let keys = cands(&app, "set ");
    assert!(keys.contains(&"permission".to_string()) && keys.contains(&"--repo".to_string()));
    assert_eq!(cands(&app, "set --repo pe"), vec!["permission"]);
    assert_eq!(
        cands(&app, "set permission "),
        vec!["ask", "auto", "bypass"]
    );
    assert_eq!(cands(&app, "set effort hi"), vec!["high"]);
    assert_eq!(cands(&app, "effort zz"), Vec::<String>::new());
    assert!(cands(&app, "set agent c").contains(&"claude".to_string()));

    // Tab completion: single candidate completes with trailing space.
    app.input = "set perm".into();
    crate::input::complete_command_for_test(&mut app);
    assert_eq!(app.input, "set permission ");
    app.input = "/set perm".into();
    crate::input::complete_command_for_test(&mut app);
    assert_eq!(app.input, "/set permission ");
}

#[test]
fn settings_panel_cycles_values_and_writes_config() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let dir = ertangle_test_support::temp_dir("ertangle-settings");
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);

    // Do not use sample_app: it selects opencode, which triggers background CLI queries and writes to the external config dir.
    let mut app = test_app();
    app.global_config_path = dir.join("ertangle").join("config.toml");
    app.selected = 0;
    crate::settings::open(&mut app);
    assert_eq!(app.mode, Mode::Settings);
    // Wide chars have padding spaces in the buffer; strip spaces before comparing.
    let text: String = render(&mut app).split_whitespace().collect();
    assert!(text.contains("預設權限") && text.contains("1Agent"));
    assert!(
        text.contains('━'),
        "settings tabs use the underline indicator: {text}"
    );

    // Tab switches to page 2 (roles), then page 3 (Spawn & Git).
    crate::settings::handle_key(&mut app, None, key(KeyCode::Tab));
    crate::settings::handle_key(&mut app, None, key(KeyCode::Tab));
    let tab3: String = render(&mut app).split_whitespace().collect();
    assert!(tab3.contains("獨立worktree"), "{tab3}");
    crate::settings::handle_key(&mut app, None, key(KeyCode::Char('1')));

    // Row 2 "Default role": unset -> worker.
    let role_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::DefaultRole)
        .unwrap();
    app.settings.as_mut().unwrap().cursor = role_idx;
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    assert!(app.settings.as_ref().unwrap().sub.is_some());
    for c in "worker".chars() {
        crate::settings::handle_key(&mut app, None, key(KeyCode::Char(c)));
    }
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    let cfg = ertangle_daemon::config::Config::load_file(&dir.join("ertangle").join("config.toml"));
    assert_eq!(cfg.defaults.role.as_deref(), Some("worker"));

    // "Default permission": unset -> ask.
    let perm_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::DefaultPermission)
        .unwrap();
    app.settings.as_mut().unwrap().cursor = perm_idx;
    // Enter opens list, type to filter, Enter selects.
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    assert!(app.settings.as_ref().unwrap().sub.is_some());
    let t: String = render(&mut app).split_whitespace().collect();
    assert!(t.contains("過濾"), "{t}");
    for c in "ask".chars() {
        crate::settings::handle_key(&mut app, None, key(KeyCode::Char(c)));
    }
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    assert!(app.settings.as_ref().unwrap().sub.is_none());
    // "worktree": default on -> off (written as boolean).
    let wt_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::SpawnWorktree)
        .unwrap();
    app.settings.as_mut().unwrap().cursor = wt_idx;
    crate::settings::handle_key(&mut app, None, key(KeyCode::Char(' ')));

    let cfg = ertangle_daemon::config::Config::load_file(&dir.join("ertangle").join("config.toml"));
    assert_eq!(cfg.defaults.permission.as_deref(), Some("ask"));
    assert!(!cfg.agent_spawn.worktree());

    // Toggle back to on; Esc closes.
    crate::settings::handle_key(&mut app, None, key(KeyCode::Left));
    let cfg = ertangle_daemon::config::Config::load_file(&dir.join("ertangle").join("config.toml"));
    assert!(cfg.agent_spawn.worktree());
    // Test WebCompanion item: change to 127.0.0.1:7421.
    let web_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::WebCompanion)
        .unwrap();
    app.settings.as_mut().unwrap().cursor = web_idx;
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    assert!(app.settings.as_ref().unwrap().sub.is_some());
    for c in "127".chars() {
        crate::settings::handle_key(&mut app, None, key(KeyCode::Char(c)));
    }
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));

    let cfg = ertangle_daemon::config::Config::load_file(&dir.join("ertangle").join("config.toml"));
    assert_eq!(cfg.web.enabled, Some(true));
    assert_eq!(cfg.web.addr.as_deref(), Some("127.0.0.1:7421"));

    // Test WebPort item: change to 8080.
    let port_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::WebPort)
        .unwrap();
    app.settings.as_mut().unwrap().cursor = port_idx;
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    assert!(app.settings.as_ref().unwrap().sub.is_some());
    for c in "8080".chars() {
        crate::settings::handle_key(&mut app, None, key(KeyCode::Char(c)));
    }
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));

    let cfg = ertangle_daemon::config::Config::load_file(&dir.join("ertangle").join("config.toml"));
    assert_eq!(cfg.web.port, Some(8080));
    assert_eq!(cfg.web.resolved_port(), 8080);
    assert_eq!(cfg.web.resolved_addr(), "127.0.0.1:8080");

    // Auto-compact: toggle default on -> off; threshold default 80 -> Right cycles to 90.
    let cfg_path = dir.join("ertangle").join("config.toml");
    let idx = |item| {
        crate::settings::ITEMS
            .iter()
            .position(|i| *i == item)
            .unwrap()
    };
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::AutoCompact);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Char(' ')));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert!(!cfg.auto_compact.enabled());
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::AutoCompactThreshold);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Right));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.auto_compact.threshold_percent(), 90);

    // Idle auto-compact: off by default -> Right picks 45 minutes -> Left turns it off again.
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::AutoCompactIdle);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Right));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.auto_compact.idle_minutes(), Some(45));
    crate::settings::handle_key(&mut app, None, key(KeyCode::Left));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.auto_compact.idle_minutes(), None);

    // Auto-compact max_tokens: default unset (0 / percentage-only) -> Right sets 100,000 -> Left clears -> Left sets 0 (disabled).
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::AutoCompactMaxTokens);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Right));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.auto_compact.max_tokens, Some(100_000));
    assert_eq!(cfg.auto_compact.max_tokens(), Some(100_000));
    crate::settings::handle_key(&mut app, None, key(KeyCode::Left));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.auto_compact.max_tokens, None);
    assert_eq!(cfg.auto_compact.max_tokens(), None);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Left));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.auto_compact.max_tokens, Some(0));
    assert_eq!(cfg.auto_compact.max_tokens(), None);

    // Review: mode cycles off -> on_review; toggle and rounds are written with native TOML types.
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::ReviewMode);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Right));
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::ReviewSpawnIfMissing);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Char(' ')));
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::ReviewGateMerge);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Char(' ')));
    app.settings.as_mut().unwrap().cursor = idx(crate::settings::Item::ReviewMaxRounds);
    crate::settings::handle_key(&mut app, None, key(KeyCode::Right));
    let cfg = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(cfg.review.mode().id(), "on_review");
    assert_eq!(cfg.review.spawn_if_missing, Some(false));
    assert_eq!(cfg.review.gate_merge, Some(false));
    assert_eq!(cfg.review.max_rounds, Some(3));

    crate::settings::handle_key(&mut app, None, key(KeyCode::Esc));
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn agy_model_variants_are_split_from_effort() {
    let out = "gemini-4-argon-medium\tGemini 4 Argon (Medium)\n\
gemini-4-argon-high\tGemini 4 Argon (High)\n\
gemini-pro-orchestrator-g1-pro\tPro\n\
claude-opus-5-5-low\tClaude Opus 5.5 (Low)\n\
claude-opus-5-5-high\tClaude Opus 5.5 (High)\n\
gpt-oss-120b-medium\tGPT OSS\n";
    let m = ertangle_adapter::models::split_effort_variants(
        ertangle_adapter::models::parse_models(out),
    );
    let ids: Vec<&str> = m.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "gemini-4-argon",
            "gemini-pro-orchestrator-g1-pro",
            "claude-opus-5-5",
            "gpt-oss-120b-medium"
        ]
    );
    assert!(
        m[0].0.contains("Gemini 4 Argon") && !m[0].0.contains("Medium"),
        "{:?}",
        m[0]
    );
}

#[test]
fn multi_host_single_mode_has_no_prefixes_and_no_host_dots() {
    let mut app = sample_app(&["ses_1"]);
    assert!(!app.has_multiple_hosts());
    let buf = render(&mut app);
    // Single-host mode must not show `[local]` prefix or host indicator.
    assert!(!buf.contains("[local]"), "單機模式不應顯示 [local]");
    assert!(!buf.contains("● local"), "單機模式標題列不應顯示主機指示燈");
}

#[test]
fn multi_host_aggregated_sessions_and_filter_cycling() {
    let mut app = App::new();

    // Set up data for two hosts: local and remote_box.
    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut s1 = sample_app(&[]).state.sessions["ses_test"].clone();
    s1.id = "ses_local_1".into();
    s1.label = "local_worker".into();
    s1.created_ms = 100;
    local_data.state.sessions.insert("ses_local_1".into(), s1);

    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let mut s2 = sample_app(&[]).state.sessions["ses_test"].clone();
    s2.id = "ses_remote_1".into();
    s2.label = "remote_api".into();
    s2.created_ms = 200;
    remote_data.state.sessions.insert("ses_remote_1".into(), s2);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.state = app.hosts["local"].state.clone();
    app.home_project = "/work/app".into();
    app.scope_here = false;

    assert!(app.has_multiple_hosts());

    // 1. All-hosts view: should include sessions from both machines.
    let vis = app.visible_sessions();
    assert_eq!(vis.len(), 2);
    assert_eq!(vis[0], ("local".to_string(), "ses_local_1".into()));
    assert_eq!(vis[1], ("remote_box".to_string(), "ses_remote_1".into()));

    // 2. Cycle host filter: all -> local -> remote_box -> all.
    app.cycle_host_filter();
    assert_eq!(app.host_filter, Some("local".to_string()));
    let vis_local = app.visible_sessions();
    assert_eq!(vis_local.len(), 1);
    assert_eq!(vis_local[0].1, "ses_local_1");

    app.cycle_host_filter();
    assert_eq!(app.host_filter, Some("remote_box".to_string()));
    let vis_remote = app.visible_sessions();
    assert_eq!(vis_remote.len(), 1);
    assert_eq!(vis_remote[0].1, "ses_remote_1");

    app.cycle_host_filter();
    assert_eq!(app.host_filter, None);
    assert_eq!(app.visible_sessions().len(), 2);

    // 3. Rendering: Scope mode aggregates same-name project across hosts and shows right-aligned @host.
    let (_, buf) = render_size(&mut app, 140, 40);
    assert!(
        !buf.contains("[local]"),
        "分組 sidebar 不應重複 [local] 前綴"
    );
    assert!(
        !buf.contains("[remote_box]"),
        "分組 sidebar 不應重複 [remote_box] 前綴"
    );
    assert!(
        buf.contains("▾ ■ tmp (2)"),
        "應顯示跨主機聚合專案標頭：{buf}"
    );
    assert!(
        buf.contains("@remote_box"),
        "遠端 session 應顯示 @remote_box 標記：{buf}"
    );
    assert!(
        !buf.contains("● local") && !buf.contains("● remote_box"),
        "connected hosts are not worth a mention: {buf}"
    );
}

/// Two connected hosts: `local` with one session in `/work/app`, `remote_box` with one
/// session in `/remote/proj` (a path that does not exist locally).
pub(crate) fn two_host_app() -> App {
    let mut app = App::new();
    app.hosts.clear();
    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut s1 = sample_app(&[]).state.sessions["ses_test"].clone();
    s1.id = "ses_local_1".into();
    s1.label = "local_worker".into();
    s1.cwd = "/work/app".into();
    s1.repo_root = None;
    s1.created_ms = 100;
    local_data.state.sessions.insert("ses_local_1".into(), s1);

    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let mut s2 = sample_app(&[]).state.sessions["ses_test"].clone();
    s2.id = "ses_remote_1".into();
    s2.label = "remote_api".into();
    s2.cwd = "/remote/proj/sub".into();
    s2.repo_root = Some("/remote/proj".into());
    s2.created_ms = 200;
    remote_data.state.sessions.insert("ses_remote_1".into(), s2);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.state = app.hosts["local"].state.clone();
    app.active_project = "/work/app".into();
    app.home_project = "/work/app".into();
    app.scope_here = true;
    app.project_scope = Some("app".into());
    app
}

#[test]
fn multi_host_logical_scope_filters_tasks_and_bus() {
    let mut app = two_host_app();
    let mut web = app.state.sessions["ses_local_1"].clone();
    web.id = "ses_web".into();
    web.label = "web_worker".into();
    web.cwd = "/work/web".into();
    app.state.sessions.insert("ses_web".into(), web.clone());
    if let Some(h) = app.hosts.get_mut("local") {
        h.state.sessions.insert("ses_web".into(), web);
    }
    let mut t_app = task(
        "t_app",
        "App work",
        ertangle_core::TaskStatus::Doing,
        "ses_local_1",
    );
    t_app.project_root = Some("/work/app".into());
    let mut t_web = task(
        "t_web",
        "Web work",
        ertangle_core::TaskStatus::Blocked,
        "ses_web",
    );
    t_web.project_root = Some("/work/web".into());
    app.state.tasks.insert(t_app.id.clone(), t_app);
    app.state.tasks.insert(t_web.id.clone(), t_web);
    let msg = |id: &str, from: &str| ertangle_core::BusMessage {
        id: id.into(),
        from: from.into(),
        to: Target::Broadcast,
        kind: MsgKind::Chat,
        body: id.into(),
        reply_to: None,
        ts: 1,
        project_root: None,
    };
    app.state.messages.push(msg("m_app", "ses_local_1"));
    app.state.messages.push(msg("m_web", "ses_web"));
    let bus = |app: &App| -> Vec<String> {
        app.visible_messages()
            .iter()
            .map(|m| m.id.clone())
            .collect()
    };

    assert_eq!(crate::tasks::visible_task_ids(&app), ["t_app"]);
    assert_eq!(bus(&app), ["m_app"]);

    // The strip switches a multi-host view by logical project; the home project stays put.
    app.switch_to_logical_project("web");
    assert_eq!(app.home_project, "/work/app");
    assert_eq!(crate::tasks::visible_task_ids(&app), ["t_web"]);
    assert_eq!(crate::tasks::active_bus_task_ids(&app), ["t_web"]);
    assert_eq!(bus(&app), ["m_web"]);
}

/// Adds a session rooted at `root` to `host` of a [`two_host_app`].
pub(crate) fn add_session_at(app: &mut App, host: &str, id: &str, root: &str, created_ms: u64) {
    let mut sess = sample_app(&[]).state.sessions["ses_test"].clone();
    sess.id = id.into();
    sess.label = id.into();
    sess.cwd = root.into();
    sess.repo_root = Some(root.into());
    sess.created_ms = created_ms;
    if let Some(h) = app.hosts.get_mut(host) {
        h.state.sessions.insert(id.into(), sess);
    }
}

#[test]
fn project_panel_for_remote_host_ignores_local_home_project() {
    let mut app = two_host_app();
    app.switch_active_host("remote_box");
    // Local `home_project` (/work/app) must not appear as an empty project or "other project" badge.
    assert!(app
        .all_project_roots()
        .iter()
        .all(|(root, ..)| root != "/work/app"));
    let (_, text) = render_size(&mut app, 160, 40);
    assert!(
        !text.contains("他案"),
        "no other-project badge on remote: {text}"
    );
}

#[test]
fn scope_here_only_filters_local_host_sessions() {
    let app = two_host_app();
    let vis = app.visible_sessions();
    assert_eq!(
        vis,
        vec![("local".to_string(), "ses_local_1".into())],
        "Scope mode filters all hosts by logical project without leaking unrelated remote projects"
    );
}

#[test]
fn scope_mode_spawn_ignores_cursor_host_and_prefers_local() {
    let mut app = two_host_app();
    app.scope_here = false;
    app.sidebar_focus = None;
    app.selected = app
        .visible_sessions()
        .iter()
        .position(|(h, _)| h == "remote_box")
        .unwrap();
    assert_eq!(app.resolve_spawn_target(), ("local".to_string(), None));
}

#[test]
fn ctrl_o_cycles_spawn_host_and_cwd() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    add_session_at(&mut app, "remote_box", "ses_remote_app", "/srv/app", 300);
    let mut offline = crate::app::HostData::new("aaa_off");
    offline.status = crate::hosts::HostStatus::Disconnected;
    app.hosts.insert("aaa_off".into(), offline);

    crate::menu::start_spawn_picker(&mut app);
    app.picker = None;
    app.mode = Mode::Spawn;
    assert_eq!(app.spawn_host.as_deref(), Some("local"));
    let ctrl_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    handle_key(&mut app, &mut w, ctrl_o).unwrap();
    assert_eq!(app.spawn_host.as_deref(), Some("remote_box"));
    assert_eq!(app.spawn_cwd.as_deref(), Some("/srv/app"));
    assert!(app.status.contains("remote_box"), "{}", app.status);
    handle_key(&mut app, &mut w, ctrl_o).unwrap();
    assert_eq!(app.spawn_host.as_deref(), Some("local"));
    assert_eq!(app.spawn_cwd.as_deref(), Some("/work/app"));
}

#[test]
fn spawn_title_drops_the_cwd_to_fit_width() {
    use unicode_width::UnicodeWidthStr;
    let mut app = two_host_app();
    app.spawn_host = Some("local".into());
    app.spawn_cwd = Some("/work/some_project".into());
    app.spawn_target = Some((AgentKind::ClaudeCode, Some("opus".into())));

    let wide = crate::draw::spawn_title(&app, 200);
    assert!(
        wide.contains("some_project") && !wide.contains("Ctrl-"),
        "{wide}"
    );
    app.mode = Mode::Spawn;
    assert!(crate::hints::current(&app).contains(&"Ctrl-O 主機".to_string()));
    let narrow = crate::draw::spawn_title(&app, 58);
    assert!(narrow.width() <= 58, "{narrow}");
    assert!(
        narrow.contains("@local") && !narrow.contains("Ctrl-"),
        "{narrow}"
    );
    let tiny = crate::draw::spawn_title(&app, 5);
    assert!(!tiny.contains("some_project"), "{tiny}");
    app.mode = Mode::Spawn;
    for w in [1, 10, 60, 200] {
        render_size(&mut app, w, 20);
    }
}

/// Confirm the agent and model stages of an open spawn picker.
fn pick_agent_and_model(app: &mut App, w: &mut crate::hosts::HostRouter) {
    key(app, w, KeyCode::Enter);
    key(app, w, KeyCode::Enter);
}

#[test]
fn spawn_picker_picks_host_before_agent_and_spawns_there() {
    let (local_w, _local_r) = std::os::unix::net::UnixStream::pair().unwrap();
    let (remote_w, remote_r) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut router = crate::hosts::HostRouter::single(ertangle_daemon::ConnStream::Unix(local_w));
    router.set_writer("remote_box", ertangle_daemon::ConnStream::Unix(remote_w));
    let mut reader = std::io::BufReader::new(remote_r);
    let mut app = two_host_app();
    router.update_from_app(&app);

    crate::menu::start_spawn_picker(&mut app);
    let p = app.picker.as_ref().unwrap();
    assert!(matches!(p.stage, crate::menu::PickStage::Host));
    let hosts: Vec<&str> = p.items.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(hosts, ["local", "remote_box"]);
    assert_eq!(p.cursor, 0, "local preselected");

    // A filter with no match keeps the stage open.
    for c in "zzz".chars() {
        key(&mut app, &mut router, KeyCode::Char(c));
    }
    key(&mut app, &mut router, KeyCode::Enter);
    assert!(app.picker.is_some());
    for _ in 0..3 {
        key(&mut app, &mut router, KeyCode::Backspace);
    }

    app.spawn_bypass_armed = true;
    for c in "remote".chars() {
        key(&mut app, &mut router, KeyCode::Char(c));
    }
    key(&mut app, &mut router, KeyCode::Enter);
    let p = app.picker.as_ref().unwrap();
    assert!(matches!(p.stage, crate::menu::PickStage::Agent));
    assert!(p.title.contains("@remote_box"), "{}", p.title);
    assert!(p.filter.is_empty());
    pick_agent_and_model(&mut app, &mut router);
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Spawn);
    assert_eq!(app.spawn_host.as_deref(), Some("remote_box"));
    assert_eq!(app.spawn_cwd, None);
    assert!(!app.spawn_bypass_armed);
    crate::commands::submit_spawn(&mut app, &mut router, "hi").unwrap();
    assert_eq!(read_spawn(&mut reader).cwd.as_deref(), Some("/remote/proj"));
}

#[test]
fn spawn_picker_skips_host_stage_for_single_host_and_handoff() {
    let mut app = sample_app(&["x"]);
    let (mut w, _peer) = pair_writer();
    crate::menu::start_spawn_picker(&mut app);
    pick_agent_and_model(&mut app, &mut w);
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Spawn);

    let mut app = two_host_app();
    crate::menu::start_handoff_picker(&mut app);
    assert!(matches!(
        app.picker.as_ref().unwrap().stage,
        crate::menu::PickStage::Agent
    ));
    pick_agent_and_model(&mut app, &mut w);
    assert!(matches!(
        app.picker.as_ref().unwrap().stage,
        crate::menu::PickStage::HandoffRole { .. }
    ));
}

fn read_spawn(reader: &mut impl std::io::BufRead) -> ertangle_protocol::SpawnRequest {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    match ertangle_protocol::decode_line(&line).unwrap() {
        Request::Spawn(spawn) => spawn,
        other => panic!("unexpected req: {other:?}"),
    }
}

#[test]
fn remote_spawn_without_known_paths_lets_remote_daemon_choose_cwd() {
    let mut app = two_host_app();
    if let Some(h) = app.hosts.get_mut("remote_box") {
        h.state.sessions.clear();
    }
    assert_eq!(app.spawn_cwd_for("remote_box"), None);
    assert_eq!(app.spawn_cwd_for("local").as_deref(), Some("/work/app"));
}

#[test]
fn multi_host_router_routes_session_requests_to_owning_host() {
    use std::io::Read;

    let (local_w, mut local_r) = std::os::unix::net::UnixStream::pair().unwrap();
    let (remote_w, mut remote_r) = std::os::unix::net::UnixStream::pair().unwrap();
    local_r.set_nonblocking(true).unwrap();
    remote_r.set_nonblocking(true).unwrap();

    let mut router = crate::hosts::HostRouter::single(ertangle_daemon::ConnStream::Unix(local_w));
    router.set_writer("remote_box", ertangle_daemon::ConnStream::Unix(remote_w));

    let mut app = App::new();
    let mut h1 = crate::app::HostData::new("local");
    let mut s1 = sample_app(&[]).state.sessions["ses_test"].clone();
    s1.id = "ses_loc".into();
    h1.state.sessions.insert("ses_loc".into(), s1);

    let mut h2 = crate::app::HostData::new("remote_box");
    let mut s2 = sample_app(&[]).state.sessions["ses_test"].clone();
    s2.id = "ses_rem".into();
    h2.state.sessions.insert("ses_rem".into(), s2);

    app.hosts.insert("local".into(), h1);
    app.hosts.insert("remote_box".into(), h2);

    router.update_from_app(&app);

    // 1. Prompt sent to remote session should route to remote_box.
    let prompt_req = ertangle_protocol::Request::Prompt {
        session: "ses_rem".into(),
        text: "hello remote".into(),
        attachments: Vec::new(),
        queue: false,
    };
    router.send(&prompt_req).unwrap();

    let mut bytes = [0u8; 1024];
    let n = remote_r.read(&mut bytes).unwrap();
    let remote_msg = String::from_utf8_lossy(&bytes[..n]);
    assert!(
        remote_msg.contains("prompt"),
        "遠端主機應收到 prompt: {remote_msg}"
    );
    assert!(
        remote_msg.contains("ses_rem"),
        "遠端主機應收到 ses_rem: {remote_msg}"
    );
    assert!(
        remote_msg.contains("hello remote"),
        "遠端主機應收到 text: {remote_msg}"
    );

    // 2. Kill sent to local session should route to local.
    let kill_req = ertangle_protocol::Request::Kill {
        session: "ses_loc".into(),
    };
    router.send(&kill_req).unwrap();

    let mut loc_bytes = [0u8; 1024];
    let n_loc = local_r.read(&mut loc_bytes).unwrap();
    let loc_msg = String::from_utf8_lossy(&loc_bytes[..n_loc]);
    assert!(loc_msg.contains("kill"), "本機主機應收到 kill: {loc_msg}");
    assert!(
        loc_msg.contains("ses_loc"),
        "本機主機應收到 ses_loc: {loc_msg}"
    );
}

#[test]
fn markdown_links_are_clickable_by_label_without_raw_url() {
    let app = sample_app(&["check [index.html](file:///path/to/index.html) now"]);
    let id: SessionId = "ses_test".into();
    let (lines, links, _) = build_transcript_lines(&app, &id, 80);
    let text = lines[0]
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect::<String>();
    assert_eq!(text, "check index.html now", "不應把冗長 URL 塞入顯示文字");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].url, "file:///path/to/index.html");
    assert_eq!(links[0].col_start, 6);
    assert_eq!(links[0].col_end, 16);
}

#[test]
fn submit_spawn_parses_role_flag_coordinator_and_short_flag() {
    use std::io::BufRead;
    let mut app = test_app();
    let (mut w, peer) = pair_writer();
    let mut reader = std::io::BufReader::new(peer);

    // 1. --role coordinator
    crate::commands::submit_spawn(
        &mut app,
        &mut w,
        "--role coordinator claude:opus plan the work",
    )
    .unwrap();
    let mut line1 = String::new();
    reader.read_line(&mut line1).unwrap();
    let req1: Request = ertangle_protocol::decode_line(&line1).unwrap();
    match req1 {
        Request::Spawn(spawn) => {
            assert_eq!(spawn.role, Some(Role::Coordinator));
            assert_eq!(spawn.kind, Some(AgentKind::ClaudeCode));
            assert_eq!(spawn.model.as_deref(), Some("opus"));
            assert_eq!(spawn.prompt.as_deref(), Some("plan the work"));
        }
        other => panic!("unexpected req: {other:?}"),
    }

    // 2. -r reviewer
    crate::commands::submit_spawn(&mut app, &mut w, "-r reviewer opencode review the diff")
        .unwrap();
    let mut line2 = String::new();
    reader.read_line(&mut line2).unwrap();
    let req2: Request = ertangle_protocol::decode_line(&line2).unwrap();
    match req2 {
        Request::Spawn(spawn) => {
            assert_eq!(spawn.role, Some(Role::Reviewer));
            assert_eq!(spawn.kind, Some(AgentKind::OpenCode));
            assert_eq!(spawn.prompt.as_deref(), Some("review the diff"));
        }
        other => panic!("unexpected req: {other:?}"),
    }
}

#[test]
fn spawn_mode_ctrl_r_cycles_role() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = test_app();
    let (mut w, _) = pair_writer();
    app.mode = Mode::Spawn;
    app.spawn_role = Role::Worker;

    // Press Ctrl-R: Worker -> Coordinator
    let ctrl_r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL);
    crate::input::handle_key(&mut app, &mut w, ctrl_r).unwrap();
    assert_eq!(app.spawn_role, Role::Coordinator);
    assert!(app.status.contains("coordinator"));

    // Press Ctrl-R: Coordinator -> Reviewer
    crate::input::handle_key(&mut app, &mut w, ctrl_r).unwrap();
    assert_eq!(app.spawn_role, Role::Reviewer);
    assert!(app.status.contains("reviewer"));

    // Press Ctrl-R: Reviewer -> Worker
    crate::input::handle_key(&mut app, &mut w, ctrl_r).unwrap();
    assert_eq!(app.spawn_role, Role::Worker);
    assert!(app.status.contains("worker"));
}

#[test]
fn spawn_mode_ctrl_t_toggles_worktree_and_ctrl_w_still_deletes_word() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = test_app();
    let (mut w, _) = pair_writer();
    app.mode = Mode::Spawn;
    app.spawn_worktree = false;

    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    crate::input::handle_key(&mut app, &mut w, ctrl_t).unwrap();
    assert!(app.spawn_worktree);
    assert!(app.status.contains("on"));
    crate::input::handle_key(&mut app, &mut w, ctrl_t).unwrap();
    assert!(!app.spawn_worktree);

    app.input = "fix bug".into();
    app.input_cursor = app.input.chars().count();
    let ctrl_w = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
    crate::input::handle_key(&mut app, &mut w, ctrl_w).unwrap();
    assert_eq!(app.input, "fix ");
    assert!(!app.spawn_worktree);
}

#[test]
fn a_call_in_flight_is_only_in_the_live_row() {
    let src: Vec<String> = [
        "start",
        "▸ Bash echo 1",
        "  ✓ 1",
        "▸ Bash echo 2",
        "  ✓ 2",
        "▸ Bash sleep 60",
    ]
    .map(String::from)
    .to_vec();
    let call = ertangle_core::ActiveTool {
        name: "Bash".into(),
        summary: "sleep 60".into(),
        started_ms: ertangle_core::now_millis().saturating_sub(12_000),
        is_subagent: false,
        launched: false,
    };
    let tools = [call.clone()];
    let shown = |len: usize, show_tools: bool, live: Live| {
        let now = Now {
            live,
            tools: &tools,
        };
        crate::app::visible_transcript(src[..len].iter(), &filter(false, show_tools, false), now)
            .join("\n")
    };
    assert_eq!(
        shown(6, false, Live::Tool),
        "start\n▸ 2 個工具 · Bash echo 2"
    );
    assert_eq!(shown(4, false, Live::Tool), "start\n▸ Bash echo 1");
    assert_eq!(shown(2, false, Live::Tool), "start");
    assert_eq!(shown(6, true, Live::Tool), src[..5].join("\n"));
    // Without a live row the transcript shows it itself.
    assert_eq!(
        shown(6, false, Live::Nothing),
        "start\n▸ 3 個工具 · Bash sleep 60"
    );

    let lines: Vec<&str> = src.iter().map(String::as_str).collect();
    let mut app = sample_app(&lines);
    app.state.sessions.get_mut("ses_test").unwrap().active_tools = vec![call];
    let (_, text) = render_size(&mut app, 120, 24);
    assert!(text.contains(" Bash: sleep 60 (12s)"), "{text}");
    assert_eq!(text.matches("sleep 60").count(), 1, "{text}");
    assert!(!squash(&text).contains("思考中"), "{text}");

    // A session that waits for the user has no animated row.
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::WaitingApproval;
    app.md_cache = None;
    let (_, text) = render_size(&mut app, 120, 24);
    assert!(!text.contains("(12s)"), "{text}");
    assert!(text.contains("Bash sleep 60"), "{text}");
}

#[test]
fn launched_subagents_are_listed_after_the_completed_calls() {
    let src: Vec<String> = vec!["▸ Task audit".into(), "  ✓ ok".into()];
    let tools = [ertangle_core::ActiveTool {
        name: "Task".into(),
        summary: "audit codebase".into(),
        started_ms: 0,
        is_subagent: true,
        launched: true,
    }];
    for show_tools in [false, true] {
        let now = Now {
            live: Live::Thinking,
            tools: &tools,
        };
        let shown =
            crate::app::visible_transcript(src.iter(), &filter(false, show_tools, false), now);
        assert_eq!(shown.first().unwrap(), "▸ Task audit");
        assert_eq!(shown.last().unwrap(), "▸ 背景執行中 · Task: audit codebase");
    }
}

#[test]
fn folded_activity_takes_one_row_and_expanded_calls_wrap() {
    let long = "y".repeat(300);
    let (call, thought, failure) = (
        format!("▸ Bash {long}"),
        format!("⋯ {long}"),
        format!("  ✗ {long}"),
    );
    let mut app = sample_app(&[&call, "  ✓ ok", "text", &thought, "text", &failure]);
    let count = |app: &App, start: &str| {
        let lines = &app.md_cache.as_ref().unwrap().lines;
        let first = lines
            .iter()
            .position(|l| l.to_string().starts_with(start))
            .unwrap();
        let rest = lines[first + 1..].iter();
        let more = rest.take_while(|l| l.to_string().starts_with('y')).count();
        (more + 1, lines[first].to_string().ends_with('…'))
    };
    let _ = render_size(&mut app, 100, 40);
    assert_eq!(count(&app, "▸ Bash"), (1, true));
    assert_eq!(count(&app, "▸ 思考"), (1, true));
    assert!(count(&app, "  ✗").0 > 1, "the reason of a failure is kept");

    app.show_tools = true;
    app.md_cache = None;
    let _ = render_size(&mut app, 100, 40);
    assert!(count(&app, "▸ Bash").0 > 1);
    assert_eq!(count(&app, "▸ 思考"), (1, true));
}

#[test]
fn the_current_thought_is_only_in_the_live_row() {
    let mut app = sample_app(&["answer", "⋯ reading the code"]);
    let (term, text) = render_size(&mut app, 120, 24);
    assert_eq!(text.matches("reading the code").count(), 1, "{text}");
    assert!(squash(&text).contains("思考中·readingthecode"), "{text}");
    // Colour: the animation says running, the text is secondary.
    let area = app.transcript_area;
    let buf = term.backend().buffer();
    let y = (area.y..area.bottom())
        .find(|y| row_text(&term, *y).contains("reading"))
        .unwrap();
    assert_eq!(buf[(area.x + 1, y)].fg, app.theme.success);
    assert_eq!(buf[(area.x + 3, y)].fg, app.theme.muted);

    // Expanded thoughts are in the transcript already.
    app.show_thoughts = true;
    app.md_cache = None;
    let (_, text) = render_size(&mut app, 120, 24);
    assert_eq!(text.matches("reading the code").count(), 1, "{text}");
    assert!(squash(&text).contains("思考中..."), "{text}");

    // An idle session has no live row, so the thought is folded into the transcript.
    app.show_thoughts = false;
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Idle;
    app.md_cache = None;
    let (_, text) = render_size(&mut app, 120, 24);
    assert!(squash(&text).contains("▸思考·readingthecode"), "{text}");
}

#[test]
fn ps_modal_navigation_and_kill() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ertangle_core::BgProc;
    use ertangle_protocol::Request;
    use std::io::BufRead;

    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    let mut reader = std::io::BufReader::new(peer);

    // Set background processes for ses_test.
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.bg_procs = vec![
            BgProc {
                pid: 1001,
                name: "node".into(),
                cmdline: "node server.js".into(),
                elapsed_secs: 25,
            },
            BgProc {
                pid: 1002,
                name: "vite".into(),
                cmdline: "vite --port 5173".into(),
                elapsed_secs: 10,
            },
        ];
    }

    // Open overlay via :ps.
    crate::commands::execute_command(&mut app, &mut w, "ps").unwrap();
    assert_eq!(app.mode, Mode::Ps);
    assert!(app.ps_modal.is_some());
    assert_eq!(app.ps_modal.as_ref().unwrap().cursor, 0);

    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);

    // Move cursor down to select the 2nd item (PID 1002).
    crate::input::handle_key(&mut app, &mut w, key(KeyCode::Char('j'))).unwrap();
    assert_eq!(app.ps_modal.as_ref().unwrap().cursor, 1);

    // Press x to kill PID 1002 alone (1st time: SIGTERM, force = false).
    crate::input::handle_key(&mut app, &mut w, key(KeyCode::Char('x'))).unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let req1: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    assert!(matches!(
        req1,
        Request::KillBgProc {
            ref session,
            pid: Some(1002),
            force: false,
        } if session == "ses_test"
    ));
    assert!(app.status.contains("SIGTERM"));

    // Press x again on the same still-running PID (2nd time: SIGKILL, force = true).
    crate::input::handle_key(&mut app, &mut w, key(KeyCode::Char('x'))).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let req2: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    assert!(matches!(
        req2,
        Request::KillBgProc {
            ref session,
            pid: Some(1002),
            force: true,
        } if session == "ses_test"
    ));
    assert!(app.status.contains("SIGKILL"));

    // Press X to clean up all background processes.
    let shift_x = KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT);
    crate::input::handle_key(&mut app, &mut w, shift_x).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let req3: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    assert!(matches!(
        req3,
        Request::KillBgProc {
            ref session,
            pid: None,
            force: false,
        } if session == "ses_test"
    ));

    // Press Esc to close overlay and return to Normal.
    crate::input::handle_key(&mut app, &mut w, key(KeyCode::Esc)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.ps_modal.is_none());
}

#[test]
fn bg_kill_command_syntax() {
    use ertangle_protocol::Request;
    use std::io::BufRead;

    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    let mut reader = std::io::BufReader::new(peer);

    // No args should show usage hint.
    crate::commands::execute_command(&mut app, &mut w, "bg-kill").unwrap();
    assert!(app.status.contains("用法"));

    // Specify PID.
    crate::commands::execute_command(&mut app, &mut w, "bg-kill 48291").unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let req1: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    assert!(matches!(
        req1,
        Request::KillBgProc {
            ref session,
            pid: Some(48291),
            force: false,
        } if session == "ses_test"
    ));

    // Specify --all.
    crate::commands::execute_command(&mut app, &mut w, "bg-kill --all").unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let req2: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    assert!(matches!(
        req2,
        Request::KillBgProc {
            ref session,
            pid: None,
            force: false,
        } if session == "ses_test"
    ));
}

#[test]
fn session_list_and_footer_active_and_bg_indicators() {
    let mut app = sample_app(&[]);
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Busy;
        s.active_tools = vec![ertangle_core::ActiveTool {
            name: "Bash".into(),
            summary: "sleep 60".into(),
            started_ms: ertangle_core::now_millis(),
            is_subagent: false,
            launched: false,
        }];
        s.bg_procs = vec![ertangle_core::BgProc {
            pid: 1234,
            name: "node".into(),
            cmdline: "node server.js".into(),
            elapsed_secs: 5,
        }];
    }
    let text = render(&mut app);
    // Sidebar keeps only a short marker (bg1); full details are in the footer and transcript; tool calls appear only in the transcript.
    assert!(text.contains("bg1"), "{text}");
    assert!(text.contains("bg:1 (node)"), "{text}");
    assert!(text.contains("Bash: sleep 60"), "{text}");
    assert!(!text.contains("run:Bash"), "側欄不該再塞工具名稱：{text}");

    // Back to Idle: bg marker remains (yellow alert) and footer still shows the full name.
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Idle;
        s.active_tools.clear();
    }
    let text_idle = render(&mut app);
    assert!(text_idle.contains("bg1"), "{text_idle}");
    assert!(text_idle.contains("bg:1 (node)"), "{text_idle}");
}

#[test]
fn mouse_click_on_footer_opens_ps_modal() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.bg_procs = vec![ertangle_core::BgProc {
            pid: 1234,
            name: "node".into(),
            cmdline: "node".into(),
            elapsed_secs: 1,
        }];
    }
    render_size(&mut app, 120, 40);
    assert_eq!(app.mode, Mode::Normal);

    // The title row lists the background processes; click it.
    let (term, _) = render_size(&mut app, 120, 40);
    assert!(row_text(&term, app.transcript_area.y).contains("bg:1 (node)"));
    let footer_row = app.transcript_area.y;
    let footer_col = app.transcript_area.x + 5;
    let ev = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: footer_col,
        row: footer_row,
        modifiers: KeyModifiers::NONE,
    };
    crate::mouse::handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.mode, Mode::Ps);
    assert!(app.ps_modal.is_some());
}

#[test]
fn diff_file_jump_and_collapse_preserves_gutter() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.view = CenterView::Diff;
    let raw_diff = "\
diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,3 @@
 fn a() {
+    println!(\"a\");
 }
diff --git a/src/b.rs b/src/b.rs
index 3333333..4444444 100644
--- a/src/b.rs
+++ b/src/b.rs
@@ -10,3 +10,4 @@
 fn b() {
-    old_b();
+    new_b1();
+    new_b2();
 }
diff --git a/src/c.rs b/src/c.rs
index 5555555..6666666 100644
--- a/src/c.rs
+++ b/src/c.rs
@@ -20,2 +20,3 @@
 fn c() {
+    c_added();
 }";
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Diff {
            session: "ses_test".into(),
            branch: Some("ertangle/ses_test".into()),
            cwd: "/tmp".into(),
            diff: raw_diff.into(),
        },
    );

    assert_eq!(app.diff_files.len(), 3);
    assert_eq!(app.diff_files[0].path, "src/a.rs");
    assert_eq!(app.diff_files[1].path, "src/b.rs");
    assert_eq!(app.diff_files[1].added, 2);
    assert_eq!(app.diff_files[1].removed, 1);
    assert_eq!(app.diff_files[2].path, "src/c.rs");

    // Initially on file 1 header (line 0).
    assert_eq!(app.diff_cursor, 0);
    let rendered = render(&mut app);
    assert!(rendered.contains("[1/3] src/a.rs"), "{rendered}");

    // Press `)` to jump to file 2 header.
    handle_key(&mut app, &mut w, kev(KeyCode::Char(')'))).unwrap();
    assert_eq!(app.diff_cursor, app.diff_files[1].start_line);
    assert!(app.diff_lines[app.diff_cursor].starts_with("diff --git a/src/b.rs"));
    let rendered = render(&mut app);
    assert!(rendered.contains("[2/3] src/b.rs"), "{rendered}");

    // Press `)` again to jump to file 3 header.
    handle_key(&mut app, &mut w, kev(KeyCode::Char(')'))).unwrap();
    assert_eq!(app.diff_cursor, app.diff_files[2].start_line);
    assert!(app.diff_lines[app.diff_cursor].starts_with("diff --git a/src/c.rs"));

    // Press `(` to jump back to file 2 header.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('('))).unwrap();
    assert_eq!(app.diff_cursor, app.diff_files[1].start_line);

    // Press Enter to collapse file 2.
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert!(app.diff_collapsed.contains("src/b.rs"));
    let b_line_idx = app.diff_cursor;
    assert!(
        app.diff_lines[b_line_idx].contains("src/b.rs (+2 -1)"),
        "第 2 個檔案應濃縮為單行摘要：{}",
        app.diff_lines[b_line_idx]
    );
    assert_eq!(app.diff_gutter[b_line_idx], (None, None));

    // File 3 immediately follows the collapsed line, and the line-number gutter (20, 21, 22) remains accurate.
    let c_start = b_line_idx + 1;
    assert_eq!(app.diff_lines[c_start], "diff --git a/src/c.rs b/src/c.rs");
    // c_start + 4 is `@@ -20,2 +20,3 @@`
    assert_eq!(app.diff_gutter[c_start + 4], (None, None));
    // c_start + 5 is ` fn c() {` -> (Some(20), Some(20))
    assert_eq!(app.diff_gutter[c_start + 5], (Some(20), Some(20)));
    // c_start + 6 is `+    c_added();` -> (None, Some(21))
    assert_eq!(app.diff_gutter[c_start + 6], (None, Some(21)));
    // c_start + 7 is ` }` -> (Some(21), Some(22))
    assert_eq!(app.diff_gutter[c_start + 7], (Some(21), Some(22)));
}

#[test]
fn diff_extract_hunk_patch_and_discard_confirmation() {
    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    app.view = CenterView::Diff;
    let raw_diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 line1
-line2
+line2_mod
 line3
@@ -10,3 +10,3 @@
 line10
-line11
+line11_mod
 line12
diff --git a/src/new.rs b/src/new.rs
new file mode 100644
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+hello
+world";
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Diff {
            session: "ses_test".into(),
            branch: Some("ertangle/ses_test".into()),
            cwd: "/tmp".into(),
            diff: raw_diff.into(),
        },
    );

    // Cursor on file header (line 0) -> discard whole file (patch is None).
    app.diff_cursor = 0;
    let (file, patch) = crate::diff::extract_current_hunk_patch(&app).unwrap();
    assert_eq!(file, "src/lib.rs");
    assert!(patch.is_none());

    // Cursor inside hunk 1 (line 6: `-line2`) -> discard single hunk.
    app.diff_cursor = 6;
    let (file, patch) = crate::diff::extract_current_hunk_patch(&app).unwrap();
    assert_eq!(file, "src/lib.rs");
    let patch_str = patch.expect("應產生單一 hunk patch");
    assert!(patch_str.contains("@@ -1,3 +1,3 @@"));
    assert!(patch_str.contains("-line2\n+line2_mod"));
    assert!(!patch_str.contains("@@ -10,3 +10,3 @@"));

    // Untracked new file -> force whole-file discard (patch is None).
    app.diff_cursor = app.diff_lines.len() - 1;
    let (file_untracked, patch_untracked) = crate::diff::extract_current_hunk_patch(&app).unwrap();
    assert_eq!(file_untracked, "src/new.rs");
    assert!(patch_untracked.is_none());

    // Move back to hunk 1 and press X: first press only prompts confirmation, second press sends Request::WorktreeDiscard.
    app.diff_cursor = 6;
    handle_key(&mut app, &mut w, kev(KeyCode::Char('X'))).unwrap();
    assert!(app.diff_discard_armed.is_some());
    handle_key(&mut app, &mut w, kev(KeyCode::Char('X'))).unwrap();
    assert!(app.diff_discard_armed.is_none());

    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(peer);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let req: Request = ertangle_protocol::decode_line(line.trim()).unwrap();
    match req {
        Request::WorktreeDiscard {
            session,
            file,
            patch,
        } => {
            assert_eq!(session, "ses_test");
            assert_eq!(file, "src/lib.rs");
            assert!(patch.unwrap().contains("@@ -1,3 +1,3 @@"));
        }
        other => panic!("預期 WorktreeDiscard，收到 {other:?}"),
    }
}

fn task(
    id: &str,
    title: &str,
    status: ertangle_core::TaskStatus,
    who: &str,
) -> ertangle_core::Task {
    ertangle_core::Task {
        id: id.into(),
        title: title.into(),
        detail: String::new(),
        status,
        assignee: Some(who.into()),
        created_by: None,
        depends_on: Vec::new(),
        project_root: None,
        contract: None,
        review_round: 0,
        review_verdict: None,
        pending_done_after_review: false,
        amendments: Vec::new(),
        spawn: None,
        updated_ms: 1,
    }
}

fn lines_text(lines: &[ratatui::text::Line]) -> String {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn project_panel_shows_collaboration_running_and_hides_empty() {
    let mut app = sample_app(&[]);
    app.home_project = "/work/alpha".into();
    app.scope_here = true;
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/alpha".into();
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Idle;
    // Empty state: only hint, no section headers.
    let txt = lines_text(&crate::project::project_panel_lines(&app, 100_000));
    assert_eq!(txt.lines().count(), 1, "{txt}");

    add_session(&mut app, "ses_web", "worker/web", 5);
    add_session(&mut app, "ses_other", "other", 6);
    {
        let w = app.state.sessions.get_mut("ses_web").unwrap();
        w.cwd = "/work/alpha".into();
        w.parent = Some("ses_test".into());
        w.status_note = Some("編輯中".into());
        w.active_tools.push(ertangle_core::ActiveTool {
            name: "Bash".into(),
            summary: "cargo test".into(),
            started_ms: 88_000,
            is_subagent: false,
            launched: false,
        });
        w.active_tools.push(ertangle_core::ActiveTool {
            name: "Task".into(),
            summary: String::new(),
            started_ms: 90_000,
            is_subagent: true,
            launched: false,
        });
        let o = app.state.sessions.get_mut("ses_other").unwrap();
        o.cwd = "/work/beta".into();
        o.bg_procs.push(ertangle_core::BgProc {
            pid: 999,
            name: "leak".into(),
            cmdline: String::new(),
            elapsed_secs: 1,
        });
    }
    let t = task(
        "t1",
        "Fix web scope",
        ertangle_core::TaskStatus::Doing,
        "ses_web",
    );
    app.state.tasks.insert(t.id.clone(), t);
    let t = task(
        "t2",
        "Done thing",
        ertangle_core::TaskStatus::Done,
        "ses_web",
    );
    app.state.tasks.insert(t.id.clone(), t);
    let txt = lines_text(&crate::project::project_panel_lines(&app, 100_000));
    assert!(
        txt.contains("協作") && txt.contains("└─○ worker/web"),
        "{txt}"
    );
    assert!(txt.contains("編輯中") && txt.contains("doing: Fix web scope"));
    assert!(!txt.contains("Done thing"));
    assert!(txt.contains("run:Bash") && txt.contains("12s") && txt.contains("sub:Task"));
    // bg processes from other projects are out of scope.
    assert!(!txt.contains("leak"));
    app.scope_here = false;
    let txt = lines_text(&crate::project::project_panel_lines(&app, 100_000));
    assert!(txt.contains("bg:999"));
}

#[test]
fn grid_paging_and_rects() {
    use crate::project::{grid_page, grid_rects};
    assert_eq!(grid_page(0, 0), (0, 0, 1));
    assert_eq!(grid_page(2, 3), (0, 3, 1));
    assert_eq!(grid_page(3, 6), (0, 4, 2));
    assert_eq!(grid_page(4, 6), (4, 2, 2));
    assert_eq!(grid_page(9, 6), (4, 2, 2));
    let a = Rect::new(0, 0, 120, 40);
    assert_eq!(grid_rects(a, 1), vec![a]);
    let two = grid_rects(a, 2);
    assert_eq!(two[0].height, 40);
    let narrow = grid_rects(Rect::new(0, 0, 80, 40), 2);
    assert_eq!(narrow[0].width, 80);
    assert_eq!(grid_rects(a, 3)[2].width, 120);
    assert_eq!(grid_rects(a, 4).len(), 4);
}

#[test]
fn grid_view_renders_page_with_selected_and_toggles() {
    let mut app = sample_app(&["hello-main"]);
    for i in 0..5 {
        let id = format!("ses_g{i}");
        add_session(&mut app, &id, &format!("grid{i}"), 10 + i);
        app.state
            .transcripts
            .insert(id, VecDeque::from(vec![format!("body-g{i}")]));
    }
    app.scope_here = false;
    let (mut w, _peer) = pair_writer();
    execute_command(&mut app, &mut w, "grid").unwrap();
    assert_eq!(app.view, CenterView::Grid);
    let text = render(&mut app);
    // 6 sessions: page 1 shows 4 (including sample and grid0..2), page 2 is not shown.
    assert!(
        text.contains("body-g0") && !text.contains("body-g4"),
        "{text}"
    );
    assert!(text.contains("1/2"));
    app.selected = 5;
    let text = render(&mut app);
    assert!(text.contains("body-g4") && text.contains("2/2"));
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.view, CenterView::Transcript);
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('V'), KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.view, CenterView::Grid);
}

#[test]
fn skill_command_installs_shows_and_uninstalls_in_project() {
    use crate::commands::SkillAction;

    let t = ertangle_test_support::temp_dir("tuiskill");
    let show = crate::commands::skill_action(&t, SkillAction::Show, "claude").unwrap();
    assert!(
        show.contains("未安裝") || show.contains("not installed"),
        "{show}"
    );
    crate::commands::skill_action(&t, SkillAction::Install, "claude").unwrap();
    assert!(t.join(".claude/skills/ertangle-ade/SKILL.md").is_file());
    crate::commands::skill_action(&t, SkillAction::Install, "agents").unwrap();
    assert!(t.join(".agents/skills/ertangle-ade/SKILL.md").is_file());
    crate::commands::skill_action(&t, SkillAction::Uninstall, "claude").unwrap();
    assert!(!t.join(".claude/skills/ertangle-ade").exists());
    assert!("bogus".parse::<SkillAction>().is_err());
}

#[test]
fn parse_skill_args_accepts_targets_scope_and_all() {
    use crate::commands::{parse_skill_args, SkillAction};

    let parsed = parse_skill_args("install claude,agents codex --global").unwrap();
    assert_eq!(parsed.action, SkillAction::Install);
    assert_eq!(parsed.targets, vec!["claude", "agents", "codex"]);
    assert!(parsed.global);
    assert!(!parsed.needs_picker);

    let parsed = parse_skill_args("uninstall all project").unwrap();
    assert_eq!(parsed.action, SkillAction::Uninstall);
    assert_eq!(parsed.targets, vec!["all"]);
    assert!(!parsed.global);
    assert!(!parsed.needs_picker);

    let parsed = parse_skill_args("install opencode,opencode").unwrap();
    assert_eq!(parsed.targets, vec!["opencode"]);
    assert!(!parsed.needs_picker);

    let parsed = parse_skill_args("install").unwrap();
    assert!(parsed.targets.is_empty());
    assert!(parsed.needs_picker);

    let parsed = parse_skill_args("show").unwrap();
    assert_eq!(parsed.action, SkillAction::Show);
    assert!(parsed.targets.is_empty());
    assert!(!parsed.needs_picker);

    assert!(parse_skill_args("install bogus").is_err());
    assert!(parse_skill_args("bogus").is_err());
    assert!(parse_skill_args("show all").is_err());
}

#[test]
fn resolve_skill_targets_expands_all_in_detected_order() {
    use ertangle_daemon::skill::{detect_targets, expand_targets, SKILL_TARGETS};

    let t = ertangle_test_support::temp_dir("tuiskillall");
    std::fs::create_dir_all(t.join(".agents")).unwrap();
    std::fs::create_dir_all(t.join(".claude")).unwrap();
    let detected = detect_targets(&t, false);
    let resolved = expand_targets(&["all".to_string()], false, &detected).unwrap();
    assert_eq!(resolved, vec!["claude", "agents"]);

    let empty = ertangle_test_support::temp_dir("tuiskillnone");
    let detected_empty = detect_targets(&empty, false);
    let resolved = expand_targets(&["all".to_string()], false, &detected_empty).unwrap();
    let expected: Vec<String> = SKILL_TARGETS
        .iter()
        .map(|target| (*target).to_string())
        .collect();
    assert_eq!(resolved, expected);
}

#[test]
fn skill_picker_items_lists_detected_targets_then_all() {
    use crate::commands::skill_picker_items;

    let t = ertangle_test_support::temp_dir("tuiskillpicker");
    std::fs::create_dir_all(t.join(".agents")).unwrap();
    std::fs::create_dir_all(t.join(".opencode")).unwrap();
    let items = skill_picker_items(&t, false);
    let values: Vec<&str> = items.iter().map(|(_, value)| value.as_str()).collect();
    assert_eq!(values, vec!["agents", "opencode", "all"]);

    let home = ertangle_test_support::temp_dir("tuiskillpickerhome");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
    let items = skill_picker_items(&home, true);
    let values: Vec<&str> = items.iter().map(|(_, value)| value.as_str()).collect();
    assert_eq!(values, vec!["claude", "opencode", "all"]);
}

#[test]
fn skill_actions_install_multiple_and_global_targets() {
    use crate::commands::{skill_actions, SkillAction};

    let t = ertangle_test_support::temp_dir("tuiskillmulti");
    let status = skill_actions(
        &t,
        SkillAction::Install,
        &["claude".to_string(), "opencode".to_string()],
        false,
    )
    .unwrap();
    assert!(t.join(".claude/skills/ertangle-ade/SKILL.md").is_file());
    assert!(t.join(".opencode/skills/ertangle-ade/SKILL.md").is_file());
    assert_eq!(status.split("  |  ").count(), 2);

    let home = ertangle_test_support::temp_dir("tuiskillglobal");
    skill_actions(&home, SkillAction::Install, &["opencode".to_string()], true).unwrap();
    assert!(home
        .join(".config/opencode/skills/ertangle-ade/SKILL.md")
        .is_file());
    skill_actions(
        &home,
        SkillAction::Uninstall,
        &["opencode".to_string()],
        true,
    )
    .unwrap();
    assert!(!home.join(".config/opencode/skills/ertangle-ade").exists());
}

#[test]
fn skill_install_without_target_opens_picker_and_installs_selected() {
    let mut app = test_app();
    let t = ertangle_test_support::temp_dir("tuiskillpickerflow");
    std::fs::create_dir_all(t.join(".agents")).unwrap();
    app.home_project = t.display().to_string();
    let (mut w, _peer) = pair_writer();

    crate::commands::execute_command(&mut app, &mut w, "skill install").unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert!(matches!(
        app.picker.as_ref().map(|picker| &picker.stage),
        Some(crate::menu::PickStage::SkillTarget { .. })
    ));

    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert!(t.join(".agents/skills/ertangle-ade/SKILL.md").is_file());
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn inject_skill_is_a_settings_toggle() {
    use crate::settings::{Item, ITEMS};
    assert!(ITEMS.contains(&Item::InjectSkill));
    assert!(Item::InjectSkill.is_toggle());
}

#[test]
fn settings_switches_that_are_on_use_the_accent_colour() {
    let dir = ertangle_test_support::temp_dir("ertangle-settings-accent");
    let mut app = test_app();
    app.global_config_path = dir.join("config.toml");
    crate::settings::open(&mut app);
    let accent = app.theme.accent;
    let toggles: Vec<usize> = crate::settings::ITEMS
        .iter()
        .enumerate()
        .filter(|(_, item)| item.is_toggle())
        .map(|(i, _)| i)
        .collect();
    // Whether each `needle` on screen starts in the accent colour.
    let is_accent = |term: &Terminal<TestBackend>, needle: &str| -> Vec<bool> {
        let cells = &term.backend().buffer().content;
        let symbols: Vec<&str> = cells.iter().map(|c| c.symbol()).collect();
        let wanted: Vec<String> = needle.chars().map(String::from).collect();
        symbols
            .windows(wanted.len())
            .enumerate()
            .filter(|(_, w)| w.iter().zip(&wanted).all(|(a, b)| a == b))
            .filter_map(|(i, _)| cells.get(i).map(|c| c.fg == accent))
            .collect()
    };
    let (mut on, mut off) = (Vec::new(), Vec::new());
    for cursor in toggles {
        app.settings.as_mut().unwrap().cursor = cursor;
        let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        on.extend(is_accent(&term, "[開"));
        off.extend(is_accent(&term, "[關"));
    }

    assert!(!on.is_empty() && !off.is_empty(), "{on:?} {off:?}");
    assert!(on.iter().all(|is_accent| *is_accent), "{on:?}");
    assert!(off.iter().all(|is_accent| !*is_accent), "{off:?}");
}

#[test]
fn settings_color_picker_draws_swatches() {
    use crate::settings::{Item, ListKey, ITEMS};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let dir = ertangle_test_support::temp_dir("ertangle-settings-swatches");
    let mut app = test_app();
    app.global_config_path = dir.join("config.toml");
    crate::settings::open(&mut app);
    let row = ITEMS
        .iter()
        .position(|i| *i == Item::List(ListKey::ThemeColors));
    app.settings.as_mut().unwrap().cursor = row.unwrap();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let swatches = |app: &mut App| {
        let mut term = Terminal::new(TestBackend::new(80, 30)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let cells = &term.backend().buffer().content;
        let blocks = cells.iter().filter(|c| c.symbol() == "█");
        blocks.map(|c| c.fg).collect::<Vec<_>>()
    };

    crate::settings::handle_key(&mut app, None, enter);
    let accent = app.theme.accent;
    assert!(swatches(&mut app).contains(&accent));
    crate::settings::handle_key(&mut app, None, enter);
    let red = crate::theme::parse_color("#ef4444").unwrap();
    assert!(swatches(&mut app).contains(&red));
}

#[test]
fn token_hints_is_a_settings_toggle() {
    use crate::settings::{Item, ITEMS};
    assert!(ITEMS.contains(&Item::TokenHints));
    assert!(Item::TokenHints.is_toggle());
}

#[test]
fn quota_bar_fills_proportionally_and_clamps() {
    let (f, e) = crate::quota::bar(56.0, 20);
    assert_eq!((f.chars().count(), e.chars().count()), (11, 9));
    assert_eq!(crate::quota::bar(150.0, 10).0.chars().count(), 10);
    assert_eq!(crate::quota::bar(-5.0, 10).1.chars().count(), 10);
}

#[test]
fn quota_popup_lines_show_bars_resets_and_missing_data() {
    use ertangle_core::{Quota, QuotaWindow};
    let now = 10 * 3_600_000;
    let q = Quota {
        agent: "claude".into(),
        windows: vec![
            QuotaWindow {
                name: "5h".into(),
                used_percent: 56.0,
                resets_at_ms: Some(now + 2 * 3_600_000),
            },
            QuotaWindow {
                name: "7d".into(),
                used_percent: 80.0,
                resets_at_ms: Some(now - 1),
            },
        ],
        reached: false,
        warning: false,
        updated_ms: now,
    };
    let text = |lines: Vec<ratatui::text::Line<'static>>| {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    let l = text(crate::quota::agent_lines(
        "claude",
        Some(&q),
        now,
        &crate::theme::Theme::default(),
    ));
    assert_eq!(l.len(), 3, "{l:?}");
    assert!(
        l[1].contains("5h") && l[1].contains("█") && l[1].contains("44%"),
        "{l:?}"
    );
    // Windows past reset time recover to 100% remaining quota.
    assert!(l[2].contains("7d") && l[2].contains("100%"), "{l:?}");
    let mut w = q.clone();
    w.warning = true;
    assert!(text(crate::quota::agent_lines(
        "claude",
        Some(&w),
        now,
        &crate::theme::Theme::default()
    ))[0]
        .contains("⚠"));
    let none = text(crate::quota::agent_lines(
        "opencode",
        None,
        now,
        &crate::theme::Theme::default(),
    ));
    assert_eq!(none.len(), 1);
    assert!(none[0].starts_with("opencode"));
}

#[test]
fn quota_popup_renders_and_header_click_area_is_set() {
    use ertangle_core::{Quota, QuotaWindow};
    let mut app = sample_app(&[]);
    let now = ertangle_core::now_millis();
    app.state.quotas.insert(
        "claude".into(),
        Quota {
            agent: "claude".into(),
            windows: vec![QuotaWindow {
                name: "5h".into(),
                used_percent: 42.0,
                resets_at_ms: Some(now + 3_600_000),
            }],
            reached: false,
            warning: false,
            updated_ms: now,
        },
    );
    app.quota_agents = vec!["claude".into(), "codex".into()];
    app.mode = Mode::Quota;
    let out = render(&mut app);
    assert!(
        out.contains("claude") && out.contains("codex") && out.contains("58%"),
        "{out}"
    );
    assert!(app.quota_area.width > 0, "標題列額度摘要應可點擊");
    assert!(
        out.contains("$0.0000 · 0 in / 0 out"),
        "token totals live in the quota panel: {out}"
    );

    // Switch to agent tab 1 (claude): shows only claude.
    crate::quota::handle_key(&mut app, KeyEvent::from(KeyCode::Tab));
    assert_eq!(app.quota_tab, 1);
    let out_tab1 = render(&mut app);
    assert!(out_tab1.contains("58%"), "{out_tab1}");

    // Verify antigravity window names are mapped to readable labels.
    let agy_q = Quota {
        agent: "antigravity".into(),
        windows: vec![QuotaWindow {
            name: "3p-5h".into(),
            used_percent: 10.0,
            resets_at_ms: Some(now + 3_600_000),
        }],
        reached: false,
        warning: false,
        updated_ms: now,
    };
    let agy_lines = crate::quota::agent_lines(
        "antigravity",
        Some(&agy_q),
        now,
        &crate::theme::Theme::default(),
    );
    let agy_text: String = agy_lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect();
    assert!(agy_text.contains("Claude / GPT (5h)"), "{agy_text}");

    // `quota::open` should sort agents with reported quota first, and those without data (e.g. opencode) after.
    crate::quota::open(&mut app);
    if let (Some(cl_pos), Some(oc_pos)) = (
        app.quota_agents.iter().position(|a| a == "claude"),
        app.quota_agents.iter().position(|a| a == "opencode"),
    ) {
        assert!(cl_pos < oc_pos, "{:?}", app.quota_agents);
    }
}

#[test]
fn quota_ui_clears_exhausted_after_window_resets() {
    use ertangle_core::{Quota, QuotaWindow};
    let now = 200;
    let mut q = Quota {
        agent: "claude".into(),
        windows: vec![
            QuotaWindow {
                name: "5h".into(),
                used_percent: 100.0,
                resets_at_ms: Some(100), // reset in the past
            },
            QuotaWindow {
                name: "7d".into(),
                used_percent: 51.0,
                resets_at_ms: Some(500), // still active
            },
        ],
        reached: true,
        warning: false,
        updated_ms: 50,
    };

    let text = |lines: Vec<ratatui::text::Line>| {
        lines
            .into_iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };

    // When 5h reset and 7d at 51%, agent_lines does not show the quota-reached marker.
    let l = text(crate::quota::agent_lines(
        "claude",
        Some(&q),
        now,
        &crate::theme::Theme::default(),
    ));
    assert!(!l[0].contains("✗ 額度已滿"), "{:?}", l[0]);

    // When 7d is 100%, agent_lines shows the quota-reached marker.
    q.windows[1].used_percent = 100.0;
    let l_full = text(crate::quota::agent_lines(
        "claude",
        Some(&q),
        now,
        &crate::theme::Theme::default(),
    ));
    assert!(l_full[0].contains("✗ 額度已滿"), "{:?}", l_full[0]);
}

fn generate_realistic_transcript(target_lines: usize) -> Vec<String> {
    let template = [
        "❯ Please implement the feature and check tests",
        "💭 Analyzing requirements and scanning existing code...",
        "## Implementation Plan",
        "Here is the plan to optimize the rendering path with **bold text**, *italic text*, `inline_code()`, and a [link](https://example.com/repo).",
        "We need to consider the following aspects:",
        "- 1. Check current bottlenecks using profiling or benchmarks.",
        "- 2. Avoid intermediate allocations of `Vec<String>` where possible.",
        "- 3. Keep an incremental prefix cache for rendered lines.",
        "```rust",
        "pub struct Cache {",
        "    pub prefix_lines: Vec<Line<'static>>,",
        "    pub links: Vec<LinkTarget>,",
        "    pub valid_len: usize,",
        "}",
        "```",
        "Now running tool invocations to inspect files:",
        "▸ read_file: path=\"crates/ertangle-tui/src/draw.rs\"",
        "  ✓ read 120 lines",
        "▸ run_command: cargo check --workspace",
        "  ✓ finished with exit code 0",
        "▸ edit_file: path=\"crates/ertangle-tui/src/markdown.rs\"",
        "  ✓ successfully updated 2 hunks",
        "Performance comparison table:",
        "| Step | Target | Expected |",
        "|---|---|---|",
        "| Cold Rebuild | 4000 lines | fast |",
        "| Incremental | 1 line append | ultra fast |",
        "",
        "> Quote from design docs: correctness first, conservative safe boundary.",
        "End of cycle section.",
    ];
    let mut out = Vec::with_capacity(target_lines);
    while out.len() < target_lines {
        for line in &template {
            if out.len() >= target_lines {
                break;
            }
            out.push(line.to_string());
        }
    }
    out
}

#[test]
fn transcript_perf_report() {
    let lines = generate_realistic_transcript(4000);
    assert_eq!(lines.len(), 4000);

    let mut app = sample_app(&[]);
    let deque: VecDeque<String> = lines.clone().into();
    app.state.transcripts.insert("ses_test".into(), deque);

    let id = "ses_test".to_string();
    let width = 100;

    // Warm up
    let _ = crate::app::visible_transcript(lines.iter(), &app.transcript_filter(), Now::default());
    let _ = crate::draw::build_transcript_lines(&app, &id, width);

    let runs = 11;
    let mut vis_durations = Vec::new();
    let mut build_durations = Vec::new();
    let mut inc_durations = Vec::new();

    for _ in 0..runs {
        let t0 = std::time::Instant::now();
        let vis =
            crate::app::visible_transcript(lines.iter(), &app.transcript_filter(), Now::default());
        let elapsed_vis = t0.elapsed();
        vis_durations.push(elapsed_vis);
        std::hint::black_box(&vis);

        let t1 = std::time::Instant::now();
        let (built_lines, built_links, _) = crate::draw::build_transcript_lines(&app, &id, width);
        let elapsed_build = t1.elapsed();
        build_durations.push(elapsed_build);
        std::hint::black_box((&built_lines, &built_links));
    }

    // Measure append-only incremental rebuild
    crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    for _ in 0..runs {
        app.state
            .transcripts
            .get_mut(&id)
            .unwrap()
            .push_back("incremental test append line".to_string());
        let t2 = std::time::Instant::now();
        crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
        let elapsed_inc = t2.elapsed();
        inc_durations.push(elapsed_inc);
        // Pop the line back and restore cache for next iteration
        app.state.transcripts.get_mut(&id).unwrap().pop_back();
        crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    }

    vis_durations.sort();
    build_durations.sort();
    inc_durations.sort();

    let median_vis = vis_durations[runs / 2];
    let median_build = build_durations[runs / 2];
    let median_inc = inc_durations[runs / 2];

    println!("\n=== TRANSCRIPT PERF REPORT (AFTER) ===");
    println!("Lines: {}", lines.len());
    println!("Runs: {}", runs);
    println!(
        "visible_transcript: median = {:?} (min: {:?}, max: {:?})",
        median_vis,
        vis_durations[0],
        vis_durations[runs - 1]
    );
    println!(
        "build_transcript_lines (cold rebuild, width {}): median = {:?} (min: {:?}, max: {:?})",
        width,
        median_build,
        build_durations[0],
        build_durations[runs - 1]
    );
    println!(
        "update_transcript_cache (append 1 line incremental): median = {:?} (min: {:?}, max: {:?})",
        median_inc,
        inc_durations[0],
        inc_durations[runs - 1]
    );
    println!("======================================\n");
}

fn transcript_lines_to_plain(lines: &[Line<'_>]) -> Vec<String> {
    lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn append_only_incremental_rebuild_matches_cold_rebuild() {
    let lines = generate_realistic_transcript(1000);
    let mut app = sample_app(&[]);
    let deque: VecDeque<String> = lines.into();
    app.state.transcripts.insert("ses_test".into(), deque);
    let id = "ses_test".to_string();
    let width = 90;

    // Build initial cache
    crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    assert!(app.md_cache.is_some());

    // Append several new lines (mix of markdown, link, tool)
    let new_lines = [
        "### Newly Appended Heading",
        "Here is new text with [new link](https://example.com/new).",
        "▸ read_file: path=\"new_file.rs\"",
        "  ✓ read 50 lines",
        "Final trailing note.",
    ];
    for nl in &new_lines {
        app.state
            .transcripts
            .get_mut(&id)
            .unwrap()
            .push_back(nl.to_string());
    }

    // Incremental rebuild
    crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    let cache = app.md_cache.as_ref().unwrap();

    // Cold full rebuild
    let (cold_lines, cold_links, _) = crate::draw::build_transcript_lines(&app, &id, width);

    // Compare lines
    let inc_text = transcript_lines_to_plain(&cache.lines);
    let cold_text = transcript_lines_to_plain(&cold_lines);
    assert_eq!(inc_text, cold_text, "Rendered line text must match exactly");

    // Compare links
    assert_eq!(
        cache.links, cold_links,
        "Extracted links and line indexes must match exactly"
    );
}

#[test]
fn streaming_line_changed_in_place_same_length_invalidates_and_updates() {
    let mut app = sample_app(&["first line", "", "initial line content ABC"]);
    let id = "ses_test".to_string();
    let width = 80;

    crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    let initial_stamp = app.md_cache.as_ref().unwrap().stamp;
    let initial_text = transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines);
    assert!(initial_text
        .iter()
        .any(|l| l.contains("initial line content ABC")));

    // Change last line in place with EXACT same length
    let last = app
        .state
        .transcripts
        .get_mut(&id)
        .unwrap()
        .back_mut()
        .unwrap();
    *last = "initial line content XYZ".to_string(); // ABC -> XYZ, same length!

    let new_stamp = crate::draw::transcript_stamp(&app, &id);
    assert_ne!(
        initial_stamp, new_stamp,
        "Stamp must change even when length is identical"
    );

    // Rebuild cache
    crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    let updated_text = transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines);
    assert!(
        !updated_text.iter().any(|l| l.contains("ABC")),
        "Old text must be gone"
    );
    assert!(
        updated_text.iter().any(|l| l.contains("XYZ")),
        "New in-place text must appear"
    );
}

#[test]
fn rebuild_on_width_change_session_switch_and_toggles_match_cold_rebuild() {
    let lines = generate_realistic_transcript(200);
    let mut app = sample_app(&[]);
    let deque: VecDeque<String> = lines.into();
    app.state.transcripts.insert("ses_test".into(), deque);
    let id = "ses_test".to_string();

    // 1. Initial build at width 100
    crate::draw::update_transcript_cache(&mut app, &id, 100, 100);

    // 2. Width change to 60
    crate::draw::update_transcript_cache(&mut app, &id, 60, 60);
    let (cold_lines_w, cold_links_w, _) = crate::draw::build_transcript_lines(&app, &id, 60);
    assert_eq!(
        transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines),
        transcript_lines_to_plain(&cold_lines_w)
    );
    assert_eq!(app.md_cache.as_ref().unwrap().links, cold_links_w);

    // 3. Raw mode toggle
    app.raw_md = true;
    crate::draw::update_transcript_cache(&mut app, &id, 60, 60);
    let (cold_lines_raw, _, _) = crate::draw::build_transcript_lines(&app, &id, 60);
    assert_eq!(
        transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines),
        transcript_lines_to_plain(&cold_lines_raw)
    );
    app.raw_md = false;

    // 4. show_tools toggle
    app.show_tools = true;
    crate::draw::update_transcript_cache(&mut app, &id, 60, 60);
    let (cold_lines_tools, _, _) = crate::draw::build_transcript_lines(&app, &id, 60);
    assert_eq!(
        transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines),
        transcript_lines_to_plain(&cold_lines_tools)
    );
    app.show_tools = false;

    // 5. show_thoughts toggle
    app.show_thoughts = true;
    crate::draw::update_transcript_cache(&mut app, &id, 60, 60);
    let (cold_lines_thoughts, _, _) = crate::draw::build_transcript_lines(&app, &id, 60);
    assert_eq!(
        transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines),
        transcript_lines_to_plain(&cold_lines_thoughts)
    );
    app.show_thoughts = false;

    // 6. Session switch
    let id2 = "ses_test2".to_string();
    let s2 = app.state.sessions.get("ses_test").unwrap().clone();
    app.state.sessions.insert(id2.clone(), s2);
    app.state.transcripts.insert(
        id2.clone(),
        VecDeque::from(vec!["hello from ses2".to_string()]),
    );
    crate::draw::update_transcript_cache(&mut app, &id2, 60, 60);
    let (cold_lines_s2, _, _) = crate::draw::build_transcript_lines(&app, &id2, 60);
    assert_eq!(
        transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines),
        transcript_lines_to_plain(&cold_lines_s2)
    );
}

#[test]
fn tool_folding_identical_for_show_tools_false() {
    let mut app = sample_app(&[
        "header text",
        "",
        "▸ read_file: a",
        "  ✓ 1",
        "▸ read_file: b",
        "  ✓ 2",
        "▸ run_cmd: cargo test",
        "  ✓ 3",
        "trailing prose",
    ]);
    let id = "ses_test".to_string();
    let width = 80;

    app.show_tools = false;
    crate::draw::update_transcript_cache(&mut app, &id, width, width as u16);
    let cache_text = transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines);
    let (cold_lines, _, _) = crate::draw::build_transcript_lines(&app, &id, width);
    let cold_text = transcript_lines_to_plain(&cold_lines);

    assert_eq!(cache_text, cold_text);
    assert!(cache_text
        .iter()
        .any(|l| l == "▸ 3 個工具 · run_cmd: cargo test"));
}

#[test]
fn test_resolve_active_project_precedence() {
    let tmp = std::env::temp_dir();
    let dir_flag = ertangle_test_support::temp_dir("flag");
    let dir_cwd = ertangle_test_support::temp_dir("cwd");
    let canon_flag = dir_flag.canonicalize().unwrap();
    let canon_cwd = dir_cwd.canonicalize().unwrap();

    // 1. Flag takes precedence over startup directory.
    assert_eq!(
        crate::app::resolve_active_project(Some(&dir_flag), &dir_cwd),
        canon_flag
    );
    // 2. Invalid flag falls back to startup directory.
    let bad_flag = tmp.join("nonexistent_flag_dir");
    assert_eq!(
        crate::app::resolve_active_project(Some(&bad_flag), &dir_cwd),
        canon_cwd
    );
    // 3. No flag: use startup directory (not overwritten by previously switched projects).
    assert_eq!(
        crate::app::resolve_active_project(None, &dir_cwd),
        canon_cwd
    );
}

#[test]
fn test_app_set_active_project_state_transition() {
    let mut app = test_app();
    let tmp = std::env::temp_dir();
    let target = ertangle_test_support::temp_dir("proj_target");
    let canon = target.canonicalize().unwrap();

    app.scope_here = false;
    app.selection = Some(((1, 0), (2, 5)));
    app.selected = 5;

    let res = app.set_active_project(&target);
    assert!(res.is_ok());
    assert_eq!(app.active_project, canon);
    assert_eq!(app.home_project, canon.to_string_lossy());
    assert!(
        app.scope_here,
        "set_active_project should set scope_here = true"
    );
    assert_eq!(app.selected, 0, "selected session should be reset to 0");
    assert!(app.selection.is_none(), "text selection should be reset");
    assert!(app.rebuild_pending, "rebuild_pending should be armed");

    // Invalid path returns Err and leaves state untouched
    let non_existent = tmp.join("non_existent_sub_path");
    let err = app.set_active_project(&non_existent);
    assert!(err.is_err());
    assert_eq!(
        app.active_project, canon,
        "active_project unchanged on error"
    );
}

#[test]
fn test_resume_picker_scope_filtering_and_parent_resolution() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();

    let now = ertangle_core::now_millis();

    // Live parent session in /work/alpha
    let s_parent_live = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_parent_live".into(),
        kind: AgentKind::OpenCode,
        label: "coord/alpha".into(),
        cwd: "/work/alpha".into(),
        branch: None,
        role: Role::Coordinator,
        status: SessionStatus::Busy,
        model: Some("o3".into()),
        cost: Cost::default(),
        parent: None,
        created_ms: now.saturating_sub(100_000),
        transport: "acp".into(),
        status_note: None,
        repo_root: Some("/work/alpha".into()),
        context: None,
        native_id: Some("n_p_live".into()),
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };
    app.state
        .sessions
        .insert("ses_parent_live".into(), s_parent_live.clone());

    // Ended child session in /work/alpha with live parent
    let mut s_child_alpha = s_parent_live.clone();
    s_child_alpha.id = "ses_child_alpha".into();
    s_child_alpha.label = "worker/alpha-1".into();
    s_child_alpha.status = SessionStatus::Exited;
    s_child_alpha.parent = Some("ses_parent_live".into());
    s_child_alpha.native_id = Some("n_child_a".into());
    s_child_alpha.created_ms = now.saturating_sub(50_000);
    app.state
        .sessions
        .insert("ses_child_alpha".into(), s_child_alpha);

    // Ended session in /work/alpha with unknown parent id
    let mut s_unknown_parent = s_parent_live.clone();
    s_unknown_parent.id = "ses_unk".into();
    s_unknown_parent.label = "worker/alpha-unk".into();
    s_unknown_parent.status = SessionStatus::Exited;
    s_unknown_parent.parent = Some("ses_9876543210".into());
    s_unknown_parent.native_id = Some("n_unk".into());
    s_unknown_parent.created_ms = now.saturating_sub(40_000);
    app.state
        .sessions
        .insert("ses_unk".into(), s_unknown_parent);

    // Archived session in /work/beta (different project)
    let mut s_arch_beta = s_parent_live.clone();
    s_arch_beta.id = "ses_arch_beta".into();
    s_arch_beta.label = "worker/beta-arch".into();
    s_arch_beta.cwd = "/work/beta".into();
    s_arch_beta.repo_root = Some("/work/beta".into());
    s_arch_beta.status = SessionStatus::Idle;
    s_arch_beta.native_id = Some("n_beta".into());
    s_arch_beta.created_ms = now.saturating_sub(30_000);
    app.state
        .archived_sessions
        .insert("ses_arch_beta".into(), s_arch_beta);

    // 1. In ResumeScope::Here: only sessions in /work/alpha, no project prefix, parent annotation resolved
    let items_here = crate::menu::rebuild_resume_items(&app, crate::menu::ResumeScope::Here);
    let ids_here: Vec<_> = items_here.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids_here, vec!["ses_unk", "ses_child_alpha"]);

    // Verify parent label for live parent: ↳ coord/alpha
    let child_row = items_here
        .iter()
        .find(|(_, id)| id == "ses_child_alpha")
        .unwrap();
    assert!(
        child_row.0.contains("↳ coord/alpha"),
        "Should resolve live parent label: {}",
        child_row.0
    );
    assert!(
        !child_row.0.starts_with('['),
        "Here scope should NOT prefix project name: {}",
        child_row.0
    );

    // Verify parent label for unknown parent: short id ↳ 987654
    let unk_row = items_here.iter().find(|(_, id)| id == "ses_unk").unwrap();
    assert!(
        unk_row.0.contains("↳ 987654"),
        "Should fallback to short parent id: {}",
        unk_row.0
    );

    // 2. In ResumeScope::All: includes /work/beta, has project prefixes
    let items_all = crate::menu::rebuild_resume_items(&app, crate::menu::ResumeScope::All);
    let ids_all: Vec<_> = items_all.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids_all, vec!["ses_arch_beta", "ses_unk", "ses_child_alpha"]);

    let beta_row = items_all
        .iter()
        .find(|(_, id)| id == "ses_arch_beta")
        .unwrap();
    assert!(
        beta_row.0.starts_with("[beta]"),
        "All scope should prefix project name: {}",
        beta_row.0
    );
}

#[test]
fn test_resume_picker_tab_toggle_and_project_command() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.scope_here = true;

    let now = ertangle_core::now_millis();
    let s_ended = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_ended".into(),
        kind: AgentKind::OpenCode,
        label: "worker/alpha".into(),
        cwd: "/work/alpha".into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Exited,
        model: None,
        cost: Cost::default(),
        parent: None,
        created_ms: now,
        transport: "acp".into(),
        status_note: None,
        repo_root: Some("/work/alpha".into()),
        context: None,
        native_id: Some("n_end".into()),
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };
    app.state.sessions.insert("ses_ended".into(), s_ended);

    // Open resume picker
    crate::menu::start_resume_picker(&mut app);
    assert_eq!(app.mode, Mode::Pick);
    let p = app.picker.as_ref().unwrap();
    assert_eq!(p.resume_scope, crate::menu::ResumeScope::Here);

    let (mut w, _peer) = pair_writer();

    // Tab key toggles scope to All
    let tab_key = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    crate::menu::handle_pick_key(&mut app, &mut w, tab_key).unwrap();
    assert_eq!(
        app.picker.as_ref().unwrap().resume_scope,
        crate::menu::ResumeScope::All,
        "Tab should toggle resume scope to All"
    );

    // Tab key toggles back to Here
    crate::menu::handle_pick_key(&mut app, &mut w, tab_key).unwrap();
    assert_eq!(
        app.picker.as_ref().unwrap().resume_scope,
        crate::menu::ResumeScope::Here,
        "Tab should toggle resume scope back to Here"
    );

    // Esc closes picker
    let esc_key = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    crate::menu::handle_pick_key(&mut app, &mut w, esc_key).unwrap();
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Normal);

    // Test :project commands
    // 1. :project here / all / toggle
    crate::commands::execute_command(&mut app, &mut w, "project here").unwrap();
    assert!(app.scope_here);
    crate::commands::execute_command(&mut app, &mut w, "project all").unwrap();
    assert!(!app.scope_here);
    crate::commands::execute_command(&mut app, &mut w, "project").unwrap();
    assert!(app.scope_here);

    // 2. :project open <path>
    let p_dir = ertangle_test_support::temp_dir("open_proj");
    let canon = p_dir.canonicalize().unwrap();

    crate::commands::execute_command(
        &mut app,
        &mut w,
        &format!("project open {}", p_dir.display()),
    )
    .unwrap();
    assert_eq!(app.active_project, canon);
    assert!(app.scope_here);

    // 3. :project open without path opens project picker
    crate::commands::execute_command(&mut app, &mut w, "project open").unwrap();
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Project)
    ));
}

#[test]
fn test_question_picker_single_and_multi_select() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let s = Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_q".into(),
        kind: AgentKind::OpenCode,
        label: "worker/q".into(),
        cwd: "/work".into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Busy,
        model: None,
        cost: Cost::default(),
        parent: None,
        created_ms: ertangle_core::now_millis(),
        transport: "acp".into(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    };
    app.state.sessions.insert("ses_q".into(), s);
    app.selected = 0;

    let q = ertangle_core::UserQuestion {
        id: "qst_1".into(),
        session: "ses_q".into(),
        question: "Select flavor".into(),
        header: Some("Flavor".into()),
        options: vec![
            ertangle_core::QuestionOption::plain("Vanilla"),
            ertangle_core::QuestionOption::plain("Chocolate"),
        ],
        multi_select: true,
        custom: true,
        group: None,
    };
    app.state
        .pending_questions
        .insert("qst_1".into(), q.clone());

    assert_eq!(app.selected_question().unwrap().id, "qst_1");

    crate::menu::start_question_picker(&mut app, &q);
    assert_eq!(app.mode, Mode::Pick);
    let p = app.picker.as_ref().unwrap();
    assert_eq!(p.items.len(), 2);

    // Toggle first option with Space
    let space_key = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
    crate::menu::handle_pick_key(&mut app, &mut w, space_key).unwrap();
    if let crate::menu::PickStage::Question { selected, .. } = &app.picker.as_ref().unwrap().stage {
        assert!(selected.contains("Vanilla"));
    } else {
        panic!("unexpected stage");
    }

    // Press Enter to submit
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    crate::menu::handle_pick_key(&mut app, &mut w, enter_key).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.picker.is_none());
}

#[test]
fn test_q_key_quits_even_when_question_is_pending() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    app.state
        .sessions
        .insert("ses_q".into(), make_test_session("ses_q"));
    app.selected = 0;

    let q = ertangle_core::UserQuestion {
        id: "qst_pending".into(),
        session: "ses_q".into(),
        question: "Pending question".into(),
        header: None,
        options: Vec::new(),
        multi_select: false,
        custom: true,
        group: None,
    };
    app.state.pending_questions.insert("qst_pending".into(), q);

    assert!(app.selected_question().is_some());

    // Press 'q' in normal mode: must quit, not open picker!
    let q_key = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    crate::input::handle_key(&mut app, &mut w, q_key).unwrap();
    assert!(
        app.should_quit,
        "q key must set should_quit even when a question is pending"
    );
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn test_ctrl_c_quits_in_question_picker() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let q = ertangle_core::UserQuestion {
        id: "qst_pick_quit".into(),
        session: "ses_q".into(),
        question: "Question".into(),
        header: None,
        options: vec![ertangle_core::QuestionOption::plain("Opt 1")],
        multi_select: false,
        custom: true,
        group: None,
    };
    crate::menu::start_question_picker(&mut app, &q);
    assert_eq!(app.mode, Mode::Pick);

    // Press Ctrl+C in picker
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    crate::menu::handle_pick_key(&mut app, &mut w, ctrl_c).unwrap();
    assert!(app.should_quit, "Ctrl+C in picker must set should_quit");
}

#[test]
fn test_multiple_questions_per_session_answered_sequentially() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    app.state
        .sessions
        .insert("ses_multi_q".into(), make_test_session("ses_multi_q"));
    app.selected = 0;

    let q1 = ertangle_core::UserQuestion {
        id: "qst_seq_1".into(),
        session: "ses_multi_q".into(),
        question: "Question 1".into(),
        header: Some("First".into()),
        options: vec![ertangle_core::QuestionOption::plain("Choice A")],
        multi_select: false,
        custom: true,
        group: None,
    };
    let q2 = ertangle_core::UserQuestion {
        id: "qst_seq_2".into(),
        session: "ses_multi_q".into(),
        question: "Question 2".into(),
        header: Some("Second".into()),
        options: vec![ertangle_core::QuestionOption::plain("Choice B")],
        multi_select: false,
        custom: true,
        group: None,
    };

    app.state
        .pending_questions
        .insert("qst_seq_1".into(), q1.clone());
    app.state
        .pending_questions
        .insert("qst_seq_2".into(), q2.clone());

    // First question is available
    let active_q1 = app.selected_question().unwrap();
    assert_eq!(active_q1.id, "qst_seq_1");

    // Open picker for q1 and submit
    crate::menu::start_question_picker(&mut app, &active_q1);
    let enter_key = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    crate::menu::handle_pick_key(&mut app, &mut w, enter_key).unwrap();
    assert_eq!(app.mode, Mode::Normal);

    // Simulate daemon resolving q1 and removing it from state
    app.state.pending_questions.remove("qst_seq_1");

    // Next question is now available on the same session
    let active_q2 = app.selected_question().unwrap();
    assert_eq!(active_q2.id, "qst_seq_2");

    // Open picker for q2 and submit
    crate::menu::start_question_picker(&mut app, &active_q2);
    crate::menu::handle_pick_key(&mut app, &mut w, enter_key).unwrap();
    app.state.pending_questions.remove("qst_seq_2");

    assert!(app.selected_question().is_none());
}

fn make_test_session(id: &str) -> Session {
    Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: id.into(),
        kind: AgentKind::OpenCode,
        label: format!("worker/{id}"),
        cwd: "/work".into(),
        branch: None,
        role: Role::Worker,
        status: SessionStatus::Busy,
        model: None,
        cost: Cost::default(),
        parent: None,
        created_ms: ertangle_core::now_millis(),
        transport: "acp".into(),
        status_note: None,
        repo_root: None,
        context: None,
        native_id: None,
        permission: Default::default(),
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        handed_off_to: None,
        scratch: false,
        effort: None,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        ended_ms: None,
        channels: Default::default(),
    }
}

// ---- question picker usability ----

fn qpick_q(
    id: &str,
    multi: bool,
    custom: bool,
    group: Option<&str>,
) -> ertangle_core::UserQuestion {
    ertangle_core::UserQuestion {
        id: id.into(),
        session: "ses_q".into(),
        question: format!("question {id}"),
        header: None,
        options: vec![
            ertangle_core::QuestionOption::plain("Vanilla"),
            ertangle_core::QuestionOption::plain("Chocolate"),
            ertangle_core::QuestionOption::plain("Mango"),
        ],
        multi_select: multi,
        custom,
        group: group.map(str::to_string),
    }
}

fn qpick_key(app: &mut App, w: &mut HostRouter, code: KeyCode) {
    crate::menu::handle_pick_key(app, w, KeyEvent::new(code, KeyModifiers::NONE)).unwrap();
}

fn qpick_type(app: &mut App, w: &mut HostRouter, text: &str) {
    for c in text.chars() {
        qpick_key(app, w, KeyCode::Char(c));
    }
}

fn qpick_sent(peer: &mut std::os::unix::net::UnixStream) -> String {
    use std::io::Read;
    let mut buf = String::new();
    let _ = peer.read_to_string(&mut buf);
    buf
}

#[test]
fn question_picker_custom_answer_keeps_spaces_and_is_not_filtered() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let q = qpick_q("qst_c", false, true, None);
    crate::menu::start_question_picker(&mut app, &q);
    // Jump to the custom row (4th) and type text that partially matches "Vanilla".
    qpick_key(&mut app, &mut w, KeyCode::Char('4'));
    qpick_type(&mut app, &mut w, "van with spaces");
    // Typing never filters the option list.
    assert_eq!(app.picker.as_ref().unwrap().visible().len(), 3);
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    let sent = qpick_sent(&mut peer);
    assert!(sent.contains("van with spaces"), "{sent}");
    assert!(!sent.contains("\"Vanilla\""), "{sent}");
}

#[test]
fn question_picker_no_custom_row_when_custom_disabled() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_n", false, false, None));
    // '4' is out of range; typed text is ignored; Enter sends the highlighted option.
    qpick_type(&mut app, &mut w, "4xyz");
    assert!(app.picker.is_some());
    qpick_key(&mut app, &mut w, KeyCode::Down);
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(qpick_sent(&mut peer).contains("Chocolate"));
}

#[test]
fn question_picker_digit_selects_single_option() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_d", false, true, None));
    qpick_key(&mut app, &mut w, KeyCode::Char('3'));
    assert!(app.picker.is_none());
    assert!(qpick_sent(&mut peer).contains("Mango"));
}

#[test]
fn question_picker_multi_select_with_custom_and_fallback() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_m", true, true, None));
    qpick_key(&mut app, &mut w, KeyCode::Char('3')); // toggles Mango
    qpick_key(&mut app, &mut w, KeyCode::Char('1')); // toggles Vanilla
    qpick_key(&mut app, &mut w, KeyCode::Char('4')); // custom mode
    qpick_type(&mut app, &mut w, "plus me");
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    let sent = qpick_sent(&mut peer);
    let (v, m, c) = (
        sent.find("Vanilla").unwrap(),
        sent.find("Mango").unwrap(),
        sent.find("plus me").unwrap(),
    );
    assert!(v < m && m < c, "options in order, custom last: {sent}");

    // Nothing checked: Enter sends the highlighted option.
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_m2", true, true, None));
    qpick_key(&mut app, &mut w, KeyCode::Down);
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    let sent = qpick_sent(&mut peer);
    assert!(
        sent.contains("Chocolate") && !sent.contains("Vanilla"),
        "{sent}"
    );
}

#[test]
fn question_picker_esc_keeps_question_pending() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let q = qpick_q("qst_e", false, true, None);
    app.state.pending_questions.insert(q.id.clone(), q.clone());
    crate::menu::start_question_picker(&mut app, &q);
    qpick_key(&mut app, &mut w, KeyCode::Esc);
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.state.pending_questions.contains_key("qst_e"));
    assert!(qpick_sent(&mut peer).is_empty());
}

#[test]
fn question_picker_custom_mode_esc_returns_to_options() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_x", false, true, None));
    qpick_key(&mut app, &mut w, KeyCode::Char('4'));
    qpick_type(&mut app, &mut w, "abc");
    qpick_key(&mut app, &mut w, KeyCode::Esc);
    assert!(app.picker.is_some());
    qpick_key(&mut app, &mut w, KeyCode::Char('2'));
    assert!(qpick_sent(&mut peer).contains("Chocolate"));
}

#[test]
fn question_picker_group_walks_sequentially_and_sends_together() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    app.state
        .sessions
        .insert("ses_q".into(), make_test_session("ses_q"));
    app.selected = 0;
    let q2 = qpick_q("qst_g2", false, true, Some("g"));
    let q1 = qpick_q("qst_g1", false, true, Some("g"));
    app.state.pending_questions.insert(q2.id.clone(), q2);
    app.state.pending_questions.insert(q1.id.clone(), q1);
    // Deterministic order: lowest id first.
    let first = app.selected_question().unwrap();
    assert_eq!(first.id, "qst_g1");
    crate::menu::start_question_picker(&mut app, &first);
    assert!(app.picker.as_ref().unwrap().title.contains("1/2"));
    qpick_key(&mut app, &mut w, KeyCode::Char('1'));
    // Not sent yet: still walking through the group.
    assert!(qpick_sent(&mut peer).is_empty());
    assert!(app.picker.as_ref().unwrap().title.contains("2/2"));
    qpick_key(&mut app, &mut w, KeyCode::Char('3'));
    assert!(app.picker.is_none());
    let sent = qpick_sent(&mut peer);
    let (a, b) = (sent.find("qst_g1").unwrap(), sent.find("qst_g2").unwrap());
    assert!(a < b);
    assert!(sent.contains("Vanilla") && sent.contains("Mango"), "{sent}");
}

#[test]
fn question_picker_group_skip_sends_empty_answer_but_not_all_skipped() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let q1 = qpick_q("qst_s1", false, true, Some("g"));
    let q2 = qpick_q("qst_s2", false, true, Some("g"));
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    // Skipping every question is refused on the last one.
    crate::menu::start_question_picker(&mut app, &q1);
    qpick_ctrl(&mut app, &mut w, KeyCode::Char('s'));
    qpick_ctrl(&mut app, &mut w, KeyCode::Char('s'));
    assert!(app.picker.is_some());
    assert!(qpick_sent(&mut peer).is_empty());
    qpick_key(&mut app, &mut w, KeyCode::Char('2'));
    assert!(app.picker.is_none());
    let sent = qpick_sent(&mut peer);
    assert_eq!(sent.matches("answer_question").count(), 2, "{sent}");
    assert!(sent.contains("Chocolate"), "{sent}");
    assert!(sent.contains("\"answers\":[]"), "{sent}");
}

#[test]
fn question_picker_group_free_form_only_empty_enter_skips() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let q1 = qpick_q("qst_f1", false, false, Some("g"));
    let mut q2 = qpick_q("qst_f2", false, true, Some("g"));
    q2.options.clear();
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    crate::menu::start_question_picker(&mut app, &q1);
    qpick_key(&mut app, &mut w, KeyCode::Char('1'));
    // Free-form-only optional field: empty Enter skips and finishes the group.
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    let sent = qpick_sent(&mut peer);
    assert_eq!(sent.matches("answer_question").count(), 2, "{sent}");
    assert!(sent.contains("\"answers\":[]"), "{sent}");
}

#[test]
fn question_picker_group_all_empty_is_not_sent() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let mut q1 = qpick_q("qst_z1", false, true, Some("g"));
    q1.options.clear();
    let mut q2 = q1.clone();
    q2.id = "qst_z2".into();
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    crate::menu::start_question_picker(&mut app, &q1);
    qpick_key(&mut app, &mut w, KeyCode::Enter); // skip first
    qpick_key(&mut app, &mut w, KeyCode::Enter); // last: refused
    assert!(app.picker.is_some());
    assert!(qpick_sent(&mut peer).is_empty());
    qpick_type(&mut app, &mut w, "hello world");
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    let sent = qpick_sent(&mut peer);
    assert!(
        sent.contains("hello world") && sent.contains("\"answers\":[]"),
        "{sent}"
    );
}

fn auto_open_app() -> (App, ertangle_core::UserQuestion) {
    let mut app = test_app();
    app.state
        .sessions
        .insert("ses_q".into(), make_test_session("ses_q"));
    app.selected = 0;
    let q = qpick_q("qst_auto", false, true, None);
    app.state.pending_questions.insert(q.id.clone(), q.clone());
    (app, q)
}

#[test]
fn question_auto_opens_in_normal_mode() {
    let (mut app, _q) = auto_open_app();
    app.auto_open_question();
    assert_eq!(app.mode, Mode::Pick);
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Question { .. })
    ));
}

#[test]
fn question_does_not_auto_open_while_typing() {
    let (mut app, _q) = auto_open_app();
    app.mode = Mode::Prompt;
    app.auto_open_question();
    assert_eq!(app.mode, Mode::Prompt);
    assert!(app.picker.is_none());
}

#[test]
fn question_esc_dismisses_and_enter_reopens() {
    let (mut app, _q) = auto_open_app();
    let (mut w, _peer) = pair_writer();
    app.auto_open_question();
    qpick_key(&mut app, &mut w, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    app.auto_open_question();
    assert!(app.picker.is_none(), "dismissed question must not re-open");
    // Manual Enter in normal mode re-opens it.
    crate::input::handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);
    // Once the daemon resolves it, the dismissed id is forgotten.
    app.picker = None;
    app.mode = Mode::Normal;
    app.state.pending_questions.clear();
    app.auto_open_question();
    assert!(app.dismissed_questions.is_empty());
}

#[test]
fn question_answered_does_not_reopen_before_daemon_clears_it() {
    let (mut app, _q) = auto_open_app();
    let (mut w, _peer) = pair_writer();
    app.auto_open_question();
    qpick_key(&mut app, &mut w, KeyCode::Char('1'));
    app.auto_open_question();
    assert!(app.picker.is_none());
}

#[test]
fn question_docked_above_input_hides_selected_banner() {
    use ratatui::{backend::TestBackend, Terminal};
    let (mut app, _q) = auto_open_app();
    app.home_project = app.state.sessions["ses_q"].project_root().to_string(); // no strip mark
    app.auto_open_question();
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| crate::draw::draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer().clone();
    let row = |y: u16| -> String { (0..100).map(|x| buf[(x, y)].symbol()).collect() };
    let all: Vec<String> = (0..30).map(row).collect();
    let top = all
        .iter()
        .position(|r| r.contains("question qst_auto"))
        .unwrap();
    assert!(top > 15, "picker should sit near the bottom, got row {top}");
    assert!(
        !all.iter().any(|r| r.contains("◆")),
        "banner for the open question must be hidden"
    );
}

#[test]
fn restart_needs_confirmation_while_sessions_are_live() {
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    peer.set_nonblocking(true).unwrap();
    crate::commands::execute_command(&mut app, &mut w, "restart").unwrap();
    assert!(app.status.contains(":restart!"), "{}", app.status);
    let mut buf = [0u8; 16];
    assert!(
        std::io::Read::read(&mut peer, &mut buf).is_err(),
        "nothing sent yet"
    );
    crate::commands::execute_command(&mut app, &mut w, "restart!").unwrap();
    assert!(!app.should_quit, "restart keeps the TUI alive to reconnect");
    peer.set_nonblocking(false).unwrap();
    let n = std::io::Read::read(&mut peer, &mut buf).unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("restart"));
}

fn custom_state(app: &App) -> (String, usize) {
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Question {
            custom_text,
            custom_cursor,
            ..
        } => (custom_text.clone(), *custom_cursor),
        _ => panic!("not a question picker"),
    }
}

fn open_custom(app: &mut App, w: &mut HostRouter) {
    crate::menu::start_question_picker(app, &qpick_q("qst_ed", false, true, None));
    qpick_key(app, w, KeyCode::Char('4'));
}

#[test]
fn question_custom_edits_in_middle_with_cjk() {
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    open_custom(&mut app, &mut w);
    qpick_type(&mut app, &mut w, "你好世界");
    qpick_key(&mut app, &mut w, KeyCode::Left);
    qpick_key(&mut app, &mut w, KeyCode::Left);
    qpick_type(&mut app, &mut w, "X");
    assert_eq!(custom_state(&app), ("你好X世界".to_string(), 3));
    qpick_key(&mut app, &mut w, KeyCode::Backspace);
    qpick_key(&mut app, &mut w, KeyCode::Delete);
    assert_eq!(custom_state(&app), ("你好界".to_string(), 2));
}

#[test]
fn question_custom_home_end_and_ctrl_keys() {
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    open_custom(&mut app, &mut w);
    qpick_type(&mut app, &mut w, "foo bar baz");
    qpick_key(&mut app, &mut w, KeyCode::Home);
    assert_eq!(custom_state(&app).1, 0);
    qpick_key(&mut app, &mut w, KeyCode::End);
    assert_eq!(custom_state(&app).1, 11);
    // Ctrl+W deletes the previous word.
    crate::menu::handle_pick_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(custom_state(&app), ("foo bar ".to_string(), 8));
    // Ctrl+A then Ctrl+U is a no-op at start; Ctrl+E + Ctrl+U clears.
    crate::menu::handle_pick_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(custom_state(&app), (String::new(), 0));
}

#[test]
fn question_custom_paste_inserts_at_cursor() {
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    open_custom(&mut app, &mut w);
    qpick_type(&mut app, &mut w, "ad");
    qpick_key(&mut app, &mut w, KeyCode::Left);
    crate::input::handle_paste(&mut app, "b\nc");
    assert_eq!(custom_state(&app), ("ab cd".to_string(), 4));
}

#[test]
fn question_resolved_remotely_closes_picker() {
    let (mut app, q) = auto_open_app();
    app.auto_open_question();
    assert!(app.picker.is_some());
    app.state.pending_questions.remove(&q.id);
    assert!(crate::menu::reconcile_question_picker(&mut app));
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Normal);
    // Resolved question must not auto-reopen.
    app.auto_open_question();
    assert!(app.picker.is_none());
}

#[test]
fn question_group_remote_resolution_advances_without_sending() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    app.state
        .sessions
        .insert("ses_q".into(), make_test_session("ses_q"));
    app.selected = 0;
    for id in ["qst_g1", "qst_g2", "qst_g3"] {
        let q = qpick_q(id, false, true, Some("g"));
        app.state.pending_questions.insert(q.id.clone(), q);
    }
    let first = app.selected_question().unwrap();
    crate::menu::start_question_picker(&mut app, &first);
    qpick_key(&mut app, &mut w, KeyCode::Char('1'));
    // Now on g2; web resolves g2 and g1.
    app.state.pending_questions.remove("qst_g2");
    app.state.pending_questions.remove("qst_g1");
    assert!(crate::menu::reconcile_question_picker(&mut app));
    let p = app.picker.as_ref().unwrap();
    assert!(
        matches!(&p.stage, crate::menu::PickStage::Question { id, questions, collected, .. }
        if id == "qst_g3" && questions.len() == 1 && collected.is_empty())
    );
    qpick_key(&mut app, &mut w, KeyCode::Char('2'));
    let sent = qpick_sent(&mut peer);
    assert!(sent.contains("qst_g3") && !sent.contains("qst_g1") && !sent.contains("qst_g2"));
}

fn app_with_ended() -> App {
    let mut app = sample_app(&[]);
    app.hosts.clear();
    add_session(&mut app, "ses_done1", "done1", 10);
    add_session(&mut app, "ses_done2", "done2", 11);
    for id in ["ses_done1", "ses_done2"] {
        app.state.sessions.get_mut(id).unwrap().status = SessionStatus::Exited;
    }
    app
}

#[test]
fn ended_sessions_are_folded_by_default_and_counted() {
    let app = app_with_ended();
    assert_eq!(app.ended_count(), 2);
    let ids = app.session_ids();
    assert!(ids.contains(&"ses_test".to_string()));
    assert!(!ids.iter().any(|id| id.starts_with("ses_done")));
}

#[test]
fn ended_group_expands_at_the_bottom_and_toggle_keeps_selection() {
    let mut app = app_with_ended();
    toggle_ended(&mut app, None);
    let ids = app.session_ids();
    assert_eq!(ids.len(), 3);
    assert_eq!(ids[0], "ses_test", "live sessions stay first");
    assert!(ids[1..].iter().all(|id| id.starts_with("ses_done")));

    app.selected = 2;
    let kept = app.selected_id();
    toggle_ended(&mut app, Some(false));
    assert!(!app.show_ended);
    // The selected ended session disappeared: selection falls back to the first row.
    assert_eq!(app.selected, 0);
    assert_ne!(app.selected_id(), kept);
}

#[test]
fn ended_group_header_is_rendered_with_count() {
    let mut app = app_with_ended();
    let (_, collapsed) = render_size(&mut app, 120, 30);
    assert!(
        collapsed.contains("▸ ") && collapsed.contains("(2)"),
        "{collapsed}"
    );
    app.show_ended = true;
    let (_, expanded) = render_size(&mut app, 120, 30);
    assert!(expanded.contains('▾') && expanded.contains("done1"));
}

#[test]
fn prune_command_sends_scoped_request_and_ended_command_toggles() {
    let mut app = app_with_ended();
    let (mut w, peer) = pair_writer();
    app.scope_here = false;
    crate::commands::execute_command(&mut app, &mut w, "prune").unwrap();
    let mut buf = String::new();
    std::io::Read::read_to_string(&mut &peer, &mut buf).ok();
    assert!(
        buf.contains("\"op\":\"prune\"") && buf.contains("null"),
        "{buf}"
    );

    app.scope_here = true;
    crate::commands::execute_command(&mut app, &mut w, "prune").unwrap();
    let mut buf = String::new();
    std::io::Read::read_to_string(&mut &peer, &mut buf).ok();
    assert!(
        buf.contains(&app.home_project),
        "scope_here limits to project: {buf}"
    );

    crate::commands::execute_command(&mut app, &mut w, "ended show").unwrap();
    assert!(app.show_ended);
    crate::commands::execute_command(&mut app, &mut w, "ended hide").unwrap();
    assert!(!app.show_ended);
    assert!(crate::commands::command_hints("prune")
        .iter()
        .any(|(n, _)| *n == "prune"));
}

// ---- T74a: shell command execution (!cmd / :exec cmd / ! shortcut) ----

#[test]
fn tui_bang_prompt_sends_exec_request() {
    use std::io::{BufRead, BufReader};
    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    crate::commands::submit_prompt_or_route(&mut app, &mut w, "!  echo hello ").unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
    match ertangle_protocol::decode_line(&line).unwrap() {
        Request::Exec {
            session,
            command,
            attach_to_prompt,
            ..
        } => {
            assert_eq!(session, "ses_test");
            assert_eq!(command, "echo hello");
            assert!(!attach_to_prompt);
        }
        other => panic!("expected Exec request, got {other:?}"),
    }
    assert!(app.status.contains("echo hello"), "{}", app.status);
}

#[test]
fn tui_double_bang_prompt_and_command_set_attach_to_prompt() {
    use std::io::{BufRead, BufReader};
    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    crate::commands::submit_prompt_or_route(&mut app, &mut w, "!!  cargo test ").unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
    match ertangle_protocol::decode_line(&line).unwrap() {
        Request::Exec {
            session,
            command,
            attach_to_prompt,
            ..
        } => {
            assert_eq!(session, "ses_test");
            assert_eq!(command, "cargo test");
            assert!(attach_to_prompt);
        }
        other => panic!("expected Exec request with attach_to_prompt, got {other:?}"),
    }
    assert!(app.status.contains("!! cargo test"), "{}", app.status);

    for input in ["!!echo hi", "!! echo hi"] {
        let mut app = sample_app(&[]);
        let (mut w, peer) = pair_writer();
        crate::commands::execute_command(&mut app, &mut w, input).unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
        match ertangle_protocol::decode_line(&line).unwrap() {
            Request::Exec {
                session,
                command,
                attach_to_prompt,
                ..
            } => {
                assert_eq!(session, "ses_test", "input: {input}");
                assert_eq!(command, "echo hi", "input: {input}");
                assert!(attach_to_prompt, "input: {input}");
            }
            other => panic!("expected Exec request for {input}, got {other:?}"),
        }
    }
}

#[test]
fn tui_double_bang_empty_or_no_session_is_rejected() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    let (mut w, mut peer) = pair_writer();
    crate::commands::submit_prompt_or_route(&mut app, &mut w, "!!   ").unwrap();
    let mut byte = [0u8; 1];
    assert!(matches!(
        peer.read(&mut byte),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert!(app.status.contains("命令不可為空"), "{}", app.status);

    let mut no_ses_app = sample_app(&[]);
    no_ses_app.state.sessions.clear();
    no_ses_app.selected = 0;
    let (mut w2, mut peer2) = pair_writer();
    crate::commands::submit_prompt_or_route(&mut no_ses_app, &mut w2, "!! echo hi").unwrap();
    assert!(matches!(
        peer2.read(&mut byte),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert!(
        no_ses_app.status.contains("沒有選取的 session"),
        "{}",
        no_ses_app.status
    );
}

#[test]
fn tui_exec_and_bang_command_aliases_send_exec_request() {
    use std::io::{BufRead, BufReader};
    for input in ["exec echo hi", "sh echo hi", "!echo hi", "! echo hi"] {
        let mut app = sample_app(&[]);
        let (mut w, peer) = pair_writer();
        crate::commands::execute_command(&mut app, &mut w, input).unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
        match ertangle_protocol::decode_line(&line).unwrap() {
            Request::Exec {
                session,
                command,
                attach_to_prompt,
                ..
            } => {
                assert_eq!(session, "ses_test", "input: {input}");
                assert_eq!(command, "echo hi", "input: {input}");
                assert!(!attach_to_prompt, "input: {input}");
            }
            other => panic!("expected Exec request for {input}, got {other:?}"),
        }
    }
}

#[test]
fn tui_empty_shell_command_is_rejected_without_request() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    let (mut w, mut peer) = pair_writer();
    crate::commands::exec_shell_command(&mut app, &mut w, "   ").unwrap();
    let mut byte = [0u8; 1];
    assert!(matches!(
        peer.read(&mut byte),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert!(app.status.contains("命令不可為空"), "{}", app.status);
}

#[test]
fn tui_bang_key_prefills_prompt_shell_mode() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('!'));
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "!");
    assert_eq!(app.input_cursor, 1);
    assert!(app.status.contains("shell 命令"), "{}", app.status);
}

// ---- T76b: Flow view ----

fn flow_node(id: &str, label: &str, depth: usize, status: SessionStatus) -> crate::flow::FlowNode {
    crate::flow::FlowNode {
        at_limit: false,
        id: id.into(),
        label: label.into(),
        status,
        depth,
        unread: 0,
        queued: 0,
        questions: 0,
        permissions: 0,
        tasks: Vec::new(),
    }
}

fn flow_msg_edge(from: &str, to: crate::flow::FlowEndpoint, ts: u64) -> crate::flow::FlowEdge {
    crate::flow::FlowEdge {
        from: from.into(),
        to,
        kind: crate::flow::FlowEdgeKind::Message(ertangle_core::MsgKind::Chat),
        count: 3,
        last_ts: ts,
        preview: "hello there".into(),
    }
}

fn flow_model() -> crate::flow::FlowModel {
    let mut root = flow_node("a", "root-agent", 0, SessionStatus::Busy);
    root.unread = 2;
    root.queued = 1;
    let child = flow_node("b", "child-agent", 1, SessionStatus::WaitingApproval);
    crate::flow::FlowModel {
        nodes: vec![root, child],
        ended_folded: 4,
        edges: vec![
            crate::flow::FlowEdge {
                from: "b".into(),
                to: crate::flow::FlowEndpoint::Unassigned,
                kind: crate::flow::FlowEdgeKind::BlockedBy {
                    task: "T9".into(),
                    dep: "T8".into(),
                },
                count: 1,
                last_ts: 0,
                preview: String::new(),
            },
            flow_msg_edge("a", crate::flow::FlowEndpoint::Session("b".into()), 99_000),
            flow_msg_edge(
                "b",
                crate::flow::FlowEndpoint::Channel("ops".into()),
                10_000,
            ),
            flow_msg_edge("a", crate::flow::FlowEndpoint::Broadcast, 10_000),
        ],
        edges_truncated: 2,
        now_ms: 100_000,
    }
}

fn render_flow(model: &crate::flow::FlowModel, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| {
        crate::flow::draw_flow(
            f,
            f.area(),
            model,
            1,
            true,
            0,
            &crate::theme::Theme::default(),
        )
    })
    .unwrap();
    buffer_text(&term)
}

#[test]
fn flow_renders_sections() {
    // Wide glyphs leave filler cells in the buffer dump; compare without spaces.
    let text = render_flow(&flow_model(), 100, 24).replace(' ', "");
    for want in [
        "Flow",
        "root-agent",
        "✉2",
        "⧗1",
        "4個已結束",
        "┄┄blockedby┄┄▶",
        "T9←T8",
        "(未指派)",
        "#ops",
        "*",
        "chat×3",
        "\"hellothere\"",
        "+2筆更多",
    ] {
        assert!(text.contains(want), "missing {want:?} in {text}");
    }
    assert!(text.contains("◆child-agent"));
}

#[test]
fn flow_pulse_only_on_recent_edge() {
    let text = render_flow(&flow_model(), 100, 24);
    assert_eq!(text.matches('⚡').count(), 1, "{text}");
}

#[test]
fn flow_narrow_hides_badges_and_preview() {
    let text = render_flow(&flow_model(), 50, 14);
    assert!(text.contains("✉2"));
    assert!(!text.contains("⧗1"));
    assert!(!text.contains("hello there"));
}

#[test]
fn flow_tiny_sizes_do_not_panic() {
    let m = flow_model();
    for (w, h) in [
        (80, 24),
        (50, 12),
        (20, 5),
        (1, 1),
        (3, 2),
        (10, 9),
        (0, 0),
        (200, 3),
    ] {
        let _ = render_flow(&m, w, h);
        let _ = render_flow(&crate::flow::FlowModel::default(), w, h);
    }
}

#[test]
fn flow_f_key_and_command_toggle_restore_view() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.view = CenterView::Diff;
    key(&mut app, &mut w, KeyCode::Char('F'));
    assert_eq!(app.view, CenterView::Flow);
    key(&mut app, &mut w, KeyCode::Char('F'));
    assert_eq!(app.view, CenterView::Diff);
    app.view = CenterView::Tasks;
    crate::commands::execute_command(&mut app, &mut w, "flow").unwrap();
    assert_eq!(app.view, CenterView::Flow);
    crate::commands::execute_command(&mut app, &mut w, "flow").unwrap();
    assert_eq!(app.view, CenterView::Tasks);
}

#[test]
fn flow_esc_returns_and_enter_goes_to_transcript() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.view = CenterView::Worktrees;
    key(&mut app, &mut w, KeyCode::Char('F'));
    key(&mut app, &mut w, KeyCode::Char('j'));
    key(&mut app, &mut w, KeyCode::Down);
    key(&mut app, &mut w, KeyCode::Char('k'));
    assert_eq!(app.view, CenterView::Flow);
    key(&mut app, &mut w, KeyCode::Esc);
    assert_eq!(app.view, CenterView::Worktrees);
    key(&mut app, &mut w, KeyCode::Char('F'));
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.view, CenterView::Transcript);
}

#[test]
fn tab_returns_to_overview_from_every_view_and_stays_there() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Tab);
    assert_eq!(app.view, CenterView::Transcript, "Overview stays");
    for view in [
        CenterView::Flow,
        CenterView::Diff,
        CenterView::Worktrees,
        CenterView::Tasks,
        CenterView::Grid,
    ] {
        app.view = view;
        key(&mut app, &mut w, KeyCode::Tab);
        assert_eq!(app.view, CenterView::Transcript, "from {view:?}");
    }
}

#[test]
fn flow_keeps_bus_toggle() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.view = CenterView::Flow;
    let before = (app.bus_overlay, app.right_bus);
    key(&mut app, &mut w, KeyCode::Char('b'));
    assert_ne!((app.bus_overlay, app.right_bus), before);
    assert_eq!(app.view, CenterView::Flow);
}

#[test]
fn flow_view_renders_through_main_draw() {
    let mut app = sample_app(&[]);
    app.view = CenterView::Flow;
    let text = render(&mut app);
    assert!(text.contains("Flow"));
}

#[test]
fn flow_real_model_lists_session_and_enter_selects_it() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('F'));
    let text = render(&mut app);
    assert!(
        text.contains("worker"),
        "node label rendered from real model"
    );
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.view, CenterView::Transcript);
    assert_eq!(app.selected_id().as_deref(), Some("ses_test"));
}

#[test]
fn flow_l_toggles_graph_and_list() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('F'));
    let graph = render(&mut app);
    assert!(graph.contains('╭'), "graph mode draws the cursor box");
    key(&mut app, &mut w, KeyCode::Char('l'));
    assert!(app.flow_list);
    let list = render(&mut app);
    assert!(!list.contains('╭'));
    assert!(list.contains("worker"));
    key(&mut app, &mut w, KeyCode::Char('l'));
    assert!(!app.flow_list);
}

fn question_for(session: &str, id: &str) -> ertangle_core::UserQuestion {
    ertangle_core::UserQuestion {
        id: id.into(),
        session: session.into(),
        question: "Allow?".into(),
        header: None,
        options: Vec::new(),
        multi_select: false,
        custom: true,
        group: None,
    }
}

#[test]
fn w_jumps_to_next_pending_session_and_cycles() {
    let mut app = sample_app(&["hi"]);
    add_session(&mut app, "ses_a", "a", 1);
    add_session(&mut app, "ses_b", "b", 2);
    add_session(&mut app, "ses_c", "c", 3);
    let ids = app.session_ids();
    let pos = |id: &str| ids.iter().position(|s| s == id).unwrap();
    app.selected = pos("ses_a");

    assert!(!app.jump_to_pending(), "沒有待處理時不跳轉");
    assert_eq!(app.selected, pos("ses_a"));

    app.state
        .pending_questions
        .insert("q1".into(), question_for("ses_c", "q1"));
    app.state.pending_permissions.insert(
        "r1".into(),
        ertangle_core::PermissionRequest {
            req: "r1".into(),
            session: "ses_b".into(),
            title: "Bash".into(),
            detail: "x".into(),
            risks: Vec::new(),
            note: None,
            once_only: false,
        },
    );
    app.mode = Mode::Command; // Prevent auto-opening picker from affecting order checks.
    assert!(app.jump_to_pending());
    let first = app.selected_id().unwrap();
    assert!(app.jump_to_pending());
    let second = app.selected_id().unwrap();
    assert!(app.jump_to_pending());
    let third = app.selected_id().unwrap();
    assert_ne!(first, second);
    assert_eq!(first, third, "只有兩個待處理，第三次要循環回第一個");
    assert!(["ses_b", "ses_c"].contains(&first.as_str()));
    assert!(["ses_b", "ses_c"].contains(&second.as_str()));
}

/// App scoped to `/work/alpha` with a `ses_beta` session in `/work/beta`.
fn scoped_app_with_other_project() -> App {
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/alpha".into();
    add_session(&mut app, "ses_beta", "beta-worker", 2);
    app.state.sessions.get_mut("ses_beta").unwrap().cwd = "/work/beta".into();
    app.scope_here = true;
    assert!(!app.session_ids().contains(&"ses_beta".to_string()));
    app.selected = 0;
    app
}

#[test]
fn w_unlocks_scope_for_permission_in_other_project() {
    let mut app = scoped_app_with_other_project();
    app.state.pending_permissions.insert(
        "r1".into(),
        ertangle_core::PermissionRequest {
            req: "r1".into(),
            session: "ses_beta".into(),
            title: "Bash".into(),
            detail: "x".into(),
            risks: Vec::new(),
            note: None,
            once_only: false,
        },
    );
    let banner = render(&mut app);
    assert!(banner.contains("beta-worker"), "{banner}");
    assert!(app.jump_to_pending());
    assert!(!app.scope_here, "跨專案跳轉應切換為顯示全部專案");
    assert_eq!(app.selected_id().as_deref(), Some("ses_beta"));
    assert!(app.status.contains("beta-worker"), "{}", app.status);
}

#[test]
fn w_unlocks_scope_for_question_in_other_project() {
    let mut app = scoped_app_with_other_project();
    app.state
        .pending_questions
        .insert("q1".into(), question_for("ses_beta", "q1"));
    app.dismissed_questions.insert("q1".into());
    app.mode = Mode::Normal;
    let banner = render(&mut app);
    assert!(banner.contains("beta-worker"), "{banner}");
    assert!(app.jump_to_pending());
    assert!(!app.scope_here);
    assert_eq!(app.selected_id().as_deref(), Some("ses_beta"));
    assert!(app.picker.is_some(), "跳過去應直接開啟提問選擇器");
}

#[test]
fn w_keeps_scope_when_nothing_pending_anywhere() {
    let mut app = scoped_app_with_other_project();
    assert!(!app.jump_to_pending());
    assert!(app.scope_here);
    assert_eq!(app.selected, 0);
}

#[test]
fn jump_to_pending_reopens_dismissed_question_picker() {
    let mut app = sample_app(&["hi"]);
    add_session(&mut app, "ses_q", "q", 5);
    app.state
        .pending_questions
        .insert("q1".into(), question_for("ses_q", "q1"));
    app.dismissed_questions.insert("q1".into());
    app.mode = Mode::Normal;
    assert!(app.jump_to_pending());
    assert!(app.picker.is_some(), "跳過去應直接開啟提問選擇器");
}

#[test]
fn subcommand_candidates_complete_via_tab_and_hints() {
    let mut app = test_app();
    for (input, expected) in [
        (":project op", "open"),
        (":scope a", "all"),
        (":layout t", "tabs"),
        (":layout a", "auto"),
        (":notify o", "on"),
        (":web st", "status"),
        (":ended sh", "show"),
        (":queue c", "clear"),
        (":task-status bl", "blocked"),
        (":merge --dr", "--dry-run"),
        (":hosts pa", "pair"),
        (":hosts dis", "disable"),
    ] {
        let (_, cands) = crate::commands::arg_candidates(&app, input).unwrap();
        assert!(
            cands.iter().any(|(v, _)| v == expected),
            "input {input} should offer {expected}, got {cands:?}"
        );
        app.input = input.to_string();
        app.input_cursor = app.input.chars().count();
        let hints = crate::commands::line_hints(&app);
        assert!(
            hints.iter().any(|(v, _)| v == expected),
            "hints for {input} should contain {expected}"
        );
    }

    for (input, expected) in [
        (":project op", ":project open "),
        (":scope a", ":scope all "),
    ] {
        app.input = input.to_string();
        app.input_cursor = app.input.chars().count();
        crate::input::complete_command_for_test(&mut app);
        assert_eq!(app.input, expected);
    }
}

#[test]
fn project_open_path_candidates_complete_directories() {
    let app = test_app();
    let tmp = ertangle_test_support::temp_dir("path_cands");
    let alpha = tmp.join("alpha");
    let beta = tmp.join("beta");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::create_dir_all(&beta).unwrap();

    let prefix = format!(":project open {}/a", tmp.display());
    let (_, cands) = crate::commands::arg_candidates(&app, &prefix).unwrap();
    assert!(
        cands
            .iter()
            .any(|(v, _)| v.as_str() == format!("{}/alpha/", tmp.display())),
        "expected alpha directory candidate, got {cands:?}"
    );
}

#[test]
fn space_p_opens_project_picker() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let root = crate::menu::menu_items(&[]).unwrap().1;
    assert!(
        root.iter().any(|item| item.key == 'P'),
        "SPC P must be listed in the root which-key menu"
    );
    key(&mut app, &mut w, KeyCode::Char(' '));
    assert_eq!(app.mode, Mode::Menu);
    key(&mut app, &mut w, KeyCode::Char('P'));
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Project)
    ));
}

#[test]
fn project_folder_browser_is_separate_from_project_list() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("folder_pick");
    let child = tmp.join("child_dir");
    std::fs::create_dir_all(&child).unwrap();
    app.active_project = tmp.clone();

    // Project list no longer includes a "Browse folder" row.
    crate::commands::execute_command(&mut app, &mut w, "project open").unwrap();
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Project)
    ));
    assert!(app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .all(|(l, _)| !l.contains("瀏覽資料夾")));
    key(&mut app, &mut w, KeyCode::Esc);

    // Space p directly opens the folder browser.
    key(&mut app, &mut w, KeyCode::Char(' '));
    key(&mut app, &mut w, KeyCode::Char('p'));
    assert!(matches!(
        &app.picker.as_ref().unwrap().stage,
        crate::menu::PickStage::Directory { current } if current == &tmp
    ));

    let target = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|(_, v)| v == "child_dir")
        .unwrap();
    app.picker.as_mut().unwrap().cursor = target;
    // Tab drills into the folder; Backspace goes back to parent; Enter directly opens it.
    key(&mut app, &mut w, KeyCode::Tab);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &child),
        _other => panic!("expected directory stage"),
    }

    key(&mut app, &mut w, KeyCode::Backspace);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &tmp),
        _other => panic!("expected directory stage"),
    }

    let target = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|(_, v)| v == "child_dir")
        .unwrap();
    app.picker.as_mut().unwrap().cursor = target;
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.active_project, child.canonicalize().unwrap());

    // `:project browse` also opens the browser directly and allows selecting the current folder.
    app.active_project = tmp.clone();
    crate::commands::execute_command(&mut app, &mut w, "project browse").unwrap();
    let select = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|(_, v)| v == crate::menu::SELECT_VALUE)
        .unwrap();
    app.picker.as_mut().unwrap().cursor = select;
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.active_project, tmp.canonicalize().unwrap());
}

#[test]
fn directory_items_put_use_current_folder_first() {
    let tmp = ertangle_test_support::temp_dir("dir_items");
    std::fs::create_dir_all(tmp.join("sub")).unwrap();
    let items = crate::menu::directory_items(&tmp);
    assert_eq!(items[0].1, crate::menu::SELECT_VALUE);
    let parent = items
        .iter()
        .position(|(_, v)| v == crate::menu::PARENT_VALUE)
        .unwrap();
    if let Some(home) = items.iter().position(|(_, v)| v == crate::menu::HOME_VALUE) {
        assert_eq!(home, 1, "家目錄緊接在選取列之後");
        assert_eq!(parent, home + 1, "家目錄在上層之上");
    } else {
        assert_eq!(parent, 1);
    }
    assert!(items.iter().any(|(_, v)| v == "sub"));
}

fn open_browser_at(app: &mut App, w: &mut HostRouter, dir: &std::path::Path) {
    app.active_project = dir.to_path_buf();
    crate::commands::execute_command(app, w, "project browse").unwrap();
}

#[test]
fn folder_browser_filters_subfolders_and_backspace_edits_filter() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("dir_filter");
    for d in ["alpha", "beta", "alphabet"] {
        std::fs::create_dir_all(tmp.join(d)).unwrap();
    }
    open_browser_at(&mut app, &mut w, &tmp);

    for c in "alph".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    let visible: Vec<String> = app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(
        visible,
        ["alpha", "alphabet"],
        "只比對資料夾名稱，捷徑列隱藏"
    );

    // Backspace deletes filter text instead of going to parent.
    key(&mut app, &mut w, KeyCode::Backspace);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &tmp),
        _ => panic!("expected directory stage"),
    }
    assert_eq!(app.picker.as_ref().unwrap().filter, "alp");

    // Esc clears filter first; when filter is already empty, Esc closes.
    key(&mut app, &mut w, KeyCode::Esc);
    assert!(app.picker.as_ref().unwrap().filter.is_empty());
    assert!(
        app.picker.as_ref().unwrap().visible().len() >= 5,
        "捷徑列與子資料夾都回來"
    );
    key(&mut app, &mut w, KeyCode::Esc);
    assert!(app.picker.is_none());

    // Tab drills into the first filtered folder; Enter directly opens it as the active project.
    open_browser_at(&mut app, &mut w, &tmp);
    for c in "beta".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Tab);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &tmp.join("beta")),
        _ => panic!("expected directory stage"),
    }
    key(&mut app, &mut w, KeyCode::Esc);

    open_browser_at(&mut app, &mut w, &tmp);
    for c in "beta".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert_eq!(app.active_project, tmp.join("beta").canonicalize().unwrap());
}

#[test]
fn folder_browser_searches_nested_and_absolute_paths() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("dir_path_search");
    let nested = tmp.join("Development/ertangle/crates/ertangle-tui");
    std::fs::create_dir_all(&nested).unwrap();

    // Nested relative path (`dev/ert/tui`) finds `Development/ertangle/crates/ertangle-tui/`,
    // Tab drills into it, and Enter directly opens it.
    open_browser_at(&mut app, &mut w, &tmp);
    for c in "dev/ert/tui".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    let visible: Vec<String> = app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .map(|(_, v)| v.clone())
        .collect();
    assert!(
        visible
            .first()
            .is_some_and(|v| v == "Development/ertangle/crates/ertangle-tui/"),
        "nested path search should rank closest match first, got {visible:?}"
    );
    key(&mut app, &mut w, KeyCode::Tab);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &nested),
        _ => panic!("expected directory stage"),
    }
    key(&mut app, &mut w, KeyCode::Esc);

    open_browser_at(&mut app, &mut w, &tmp);
    for c in "dev/ert/tui".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert_eq!(app.active_project, nested.canonicalize().unwrap());

    // Absolute path with fuzzy segments (`<tmp>/dev/ert`) opens `<tmp>/Development/ertangle` directly on Enter.
    open_browser_at(&mut app, &mut w, &tmp);
    let q_abs = format!("{}/dev/ert", tmp.display());
    for c in q_abs.chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert_eq!(
        app.active_project,
        tmp.join("Development/ertangle").canonicalize().unwrap()
    );

    // Esc clears filter and restores direct children + shortcuts.
    open_browser_at(&mut app, &mut w, &tmp);
    for c in "dev/ert".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Esc);
    assert!(app.picker.as_ref().unwrap().filter.is_empty());
    assert!(app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .any(|(_, v)| v == crate::menu::SELECT_VALUE));
}

#[test]
fn project_picker_searches_local_paths_and_opens_directly() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("proj_path_search");
    let known = tmp.join("known_proj");
    let fresh = tmp.join("Development/new_app");
    std::fs::create_dir_all(&known).unwrap();
    std::fs::create_dir_all(&fresh).unwrap();
    app.active_project = tmp.clone();
    app.switch_to_project_root(&known.to_string_lossy(), "known_proj");

    // Typing an explicit path in PickStage::Project suggests and opens the typed directory
    // instead of hijacking to a fuzzy-matched known project.
    crate::menu::start_project_picker(&mut app);
    let query = format!("{}/dev/new", tmp.display());
    for c in query.chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    let vis: Vec<String> = app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .map(|(_, v)| v.clone())
        .collect();
    assert!(
        vis.iter()
            .any(|v| v.trim_end_matches('/') == fresh.to_string_lossy()),
        "project picker should suggest local directory, got {vis:?}"
    );
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert_eq!(app.active_project, fresh.canonicalize().unwrap());

    // Invalid typed path keeps PickStage::Project open and reports an error.
    app.active_project = tmp.clone();
    crate::menu::start_project_picker(&mut app);
    for c in "/nonexistent_ertangle_path_xyz".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Project)
    ));
    key(&mut app, &mut w, KeyCode::Esc);

    // Ctrl-B in PickStage::Project switches into the folder browser.
    app.active_project = tmp.clone();
    crate::menu::start_project_picker(&mut app);
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Directory { .. })
    ));
}

#[test]
fn folder_browser_tilde_shortcut_jumps_to_home() {
    let Some(home) = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|h| h.is_dir())
    else {
        return;
    };
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("dir_home");

    // Shortcut row.
    open_browser_at(&mut app, &mut w, &tmp);
    let row = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|(_, v)| v == crate::menu::HOME_VALUE)
        .expect("應有家目錄捷徑列");
    app.picker.as_mut().unwrap().cursor = row;
    key(&mut app, &mut w, KeyCode::Enter);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &home),
        _ => panic!("expected directory stage"),
    }

    // Type ~ then Enter.
    open_browser_at(&mut app, &mut w, &tmp);
    key(&mut app, &mut w, KeyCode::Char('~'));
    key(&mut app, &mut w, KeyCode::Enter);
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &home),
        _ => panic!("expected directory stage"),
    }
}

#[test]
fn directory_items_share_a_two_column_gutter() {
    let tmp = ertangle_test_support::temp_dir("dir_align");
    std::fs::create_dir_all(tmp.join("sub")).unwrap();
    for (label, _) in crate::menu::directory_items(&tmp) {
        let mut chars = label.chars();
        chars.next();
        assert_eq!(
            chars.next(),
            Some(' '),
            "第二欄必須是空白，名稱才對齊：{label:?}"
        );
        // Use ASCII icons so East Asian Ambiguous-width chars don't take 2 cells and misalign in CJK terminals.
        assert!(
            label.chars().next().is_some_and(|c| c.is_ascii()),
            "{label:?}"
        );
    }
}

#[test]
fn picker_filter_is_a_text_input_with_cursor_and_placeholder() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("pick_input");
    open_browser_at(&mut app, &mut w, &tmp);

    // Empty input shows hint; title no longer embeds "type to filter".
    let (_, text) = render_size(&mut app, 100, 30);
    assert!(
        squash(&text).contains(&squash("輸入過濾資料夾")),
        "placeholder missing"
    );
    assert!(!app.picker.as_ref().unwrap().title.contains("輸入過濾"));

    for c in "ac".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    let (_, text) = render_size(&mut app, 100, 30);
    assert!(
        !squash(&text).contains(&squash("輸入過濾資料夾")),
        "打字後提示要消失"
    );

    // Move cursor left and insert in the middle.
    key(&mut app, &mut w, KeyCode::Left);
    key(&mut app, &mut w, KeyCode::Char('b'));
    assert_eq!(app.picker.as_ref().unwrap().filter, "abc");
    // Home / Delete removes the first char; Backspace at start of line does not go to parent.
    key(&mut app, &mut w, KeyCode::Home);
    key(&mut app, &mut w, KeyCode::Delete);
    assert_eq!(app.picker.as_ref().unwrap().filter, "bc");
    key(&mut app, &mut w, KeyCode::Backspace);
    assert_eq!(app.picker.as_ref().unwrap().filter, "bc");
    match &app.picker.as_ref().unwrap().stage {
        crate::menu::PickStage::Directory { current } => assert_eq!(current, &tmp),
        _ => panic!("expected directory stage"),
    }
    // Ctrl-U clears to start of line; paste inserts into input box.
    key(&mut app, &mut w, KeyCode::End);
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert!(app.picker.as_ref().unwrap().filter.is_empty());
    handle_paste(&mut app, "x\ny");
    assert_eq!(app.picker.as_ref().unwrap().filter, "x y");
}

#[test]
fn folder_browser_hides_home_row_in_home_and_lists_keys_on_status_line() {
    let mut app = test_app();
    let (mut w, _rx) = pair_writer();
    let tmp = ertangle_test_support::temp_dir("dir_hint");

    // The keys of the browser are on the status line.
    open_browser_at(&mut app, &mut w, &tmp);
    let (term, _) = render_size(&mut app, 100, 30);
    let status = squash(&row_text(&term, 29));
    assert!(
        status.contains(&squash("Enter 開啟 · Esc 取消 · Tab 進入")),
        "{status}"
    );
    assert!(!app.picker.as_ref().unwrap().title.contains("Enter"));
    key(&mut app, &mut w, KeyCode::Esc);

    // Omit `~/` when already in the home directory.
    let Some(home) = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|h| h.is_dir())
    else {
        return;
    };
    open_browser_at(&mut app, &mut w, &home);
    assert!(app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .all(|(_, v)| v != crate::menu::HOME_VALUE));
}

#[test]
fn right_pane_renders_flow_graph_and_scoped_title() {
    let mut app = sample_app(&["echo 1"]);
    app.layout = LayoutMode::Three;
    app.right_bus = true;

    // Default scope: "Flow" title and session label in right pane.
    let (_, text) = render_size(&mut app, 140, 40);
    assert!(text.contains("Flow"), "right pane contains Flow: {text}");
    assert!(
        text.contains("Bus / Tasks"),
        "right pane contains Bus / Tasks: {text}"
    );
    assert!(text.contains("worker"), "session node rendered: {text}");

    // Project scope: title reflects project scope.
    app.home_project = "/work/test".into();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = "/work/test".into();
    }
    app.scope_here = true;
    let (_, scoped_text) = render_size(&mut app, 140, 40);
    assert!(
        squash(&scoped_text).contains(&squash("Flow · 本專案")),
        "scoped title rendered: {scoped_text}"
    );
    assert!(scoped_text.contains("worker"));

    // List mode toggle: flow_list falls back to node list.
    app.flow_list = true;
    let (_, list_text) = render_size(&mut app, 140, 40);
    assert!(squash(&list_text).contains(&squash("Flow · 本專案")));
    assert!(list_text.contains("worker"));
}

#[test]
fn bus_overlay_and_pending_banner_with_flow_pane() {
    let mut app = sample_app(&["echo 1"]);
    app.layout = LayoutMode::Two;
    app.bus_overlay = true;

    // Bus overlay renders Flow pane.
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(text.contains("Flow"), "overlay contains Flow: {text}");
    assert!(
        text.contains("Bus / Tasks"),
        "overlay contains Bus / Tasks: {text}"
    );
    assert!(text.contains("worker"), "overlay contains session: {text}");

    // Pending permissions / questions stay visible even when right_bus is on in Three mode.
    app.layout = LayoutMode::Three;
    app.right_bus = true;
    app.state.pending_permissions.insert(
        "p1".into(),
        ertangle_core::PermissionRequest {
            req: "p1".into(),
            session: "ses_test".into(),
            title: "Exec".into(),
            detail: "cargo test".into(),
            risks: Vec::new(),
            note: None,
            once_only: false,
        },
    );
    let (_, text_with_perm) = render_size(&mut app, 140, 40);
    assert!(
        text_with_perm.contains("Exec"),
        "pending banner rendered with right_bus: {text_with_perm}"
    );
    assert!(
        text_with_perm.contains("Flow"),
        "Flow pane rendered alongside banner: {text_with_perm}"
    );
    assert!(
        text_with_perm.contains("Bus / Tasks"),
        "Bus pane rendered alongside banner: {text_with_perm}"
    );
}

#[test]
fn right_pane_split_flow_and_bus_under_threshold() {
    let mut app = sample_app(&["echo 1"]);
    app.layout = LayoutMode::Three;
    app.right_bus = true;

    // Height < 16 for right pane area (total terminal height 20 -> chunks[1].height is 14)
    let (_, short_text) = render_size(&mut app, 140, 20);
    assert!(short_text.contains("Flow"));
    assert!(!short_text.contains("Bus / Tasks"));

    // Height >= 16 for right pane area (total terminal height 24 -> chunks[1].height is 18)
    let (_, tall_text) = render_size(&mut app, 140, 24);
    assert!(tall_text.contains("Flow"));
    assert!(tall_text.contains("Bus / Tasks"));
}

#[test]
fn toggle_bus_flow_status_messages() {
    let mut app = sample_app(&[]);
    app.toggle_bus();
    assert_eq!(app.status, "Flow：顯示 (b 或 Esc 關閉)");
    assert!(app.bus_overlay);
    app.toggle_bus();
    assert_eq!(app.status, "Flow：隱藏");
    assert!(!app.bus_overlay);
}

#[test]
fn quota_spans_ignores_3p_windows() {
    let mut app = sample_app(&[]);
    let q = ertangle_core::Quota {
        agent: "antigravity".into(),
        warning: false,
        reached: false,
        updated_ms: 0,
        windows: vec![
            ertangle_core::QuotaWindow {
                name: "3p-7d".into(),
                used_percent: 90.0,
                resets_at_ms: None,
            },
            ertangle_core::QuotaWindow {
                name: "5h".into(),
                used_percent: 40.0,
                resets_at_ms: None,
            },
        ],
    };
    app.state.quotas.insert("antigravity".into(), q);
    let spans = crate::draw::quota_spans(&app);
    let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(!text.contains("3p-7d"), "3p window must be ignored: {text}");
    assert!(text.contains("5h"), "normal window must be shown: {text}");
}

#[test]
fn header_shows_the_way_back_only_outside_overview() {
    let mut app = sample_app(&[]);
    let (term, _) = render_size(&mut app, 120, 29);
    assert_eq!(row_text(&term, 1).trim(), "");
    assert!(app.view_tab_areas.is_empty());

    app.view = CenterView::Flow;
    let (term, _) = render_size(&mut app, 120, 29);
    let row = row_text(&term, 1);
    assert_eq!(row.trim(), "‹ Overview", "{row}");
    assert_eq!(app.view_tab_areas.len(), 1);
}

/// Text of the two header rows.
fn header_rows(term: &Terminal<TestBackend>) -> String {
    format!("{}\n{}", row_text(term, 0), row_text(term, 1))
}

#[test]
fn header_is_two_rows_with_and_without_the_strip() {
    let mut app = many_projects_app(3);
    app.home_project = "/work/p01".into();
    app.scope_here = true;
    app.set_layout(LayoutMode::Two);
    let (term, _) = render_size(&mut app, 120, 29);
    let scope = row_text(&term, 0);
    assert!(scope.contains("  1 p01 "), "{scope}");
    assert!(!scope.contains("live") && !scope.contains('$'), "{scope}");
    let views = row_text(&term, 1);
    assert_eq!(views.trim(), "", "blank while there is nothing to say");
    let header = header_rows(&term);
    assert!(!header.contains("ertangle"), "no product badge: {header}");
    assert_eq!(header.matches("p01").count(), 1, "{header}");
    assert_eq!(app.sessions_area.y, 2, "the main area starts on row 2");
    assert!(app.strip_areas.iter().all(|(r, _)| r.y == 0));
    assert!(app.view_tab_areas.is_empty(), "no way back from Overview");

    // One project: no strip, the name as plain text, still two rows.
    app.state.sessions.retain(|id, _| id == "ses_p01");
    let (term, _) = render_size(&mut app, 120, 29);
    assert!(app.strip_areas.is_empty());
    let scope = row_text(&term, 0);
    assert!(scope.starts_with("  p01 "), "{scope}");
    assert!(!scope.contains("live") && !scope.contains('$'), "{scope}");
    let header = header_rows(&term);
    assert_eq!(header.matches("p01").count(), 1, "{header}");
    assert_eq!(row_text(&term, 1).trim(), "");
    assert_eq!(app.sessions_area.y, 2);

    // A tall screen has one blank row above the scope.
    let (term, _) = render_size(&mut app, 120, 30);
    assert_eq!(row_text(&term, 0).trim(), "");
    assert!(row_text(&term, 1).starts_with("  p01 "));
    assert_eq!(row_text(&term, 2).trim(), "");
    assert_eq!(app.sessions_area.y, 3);
}

#[test]
fn header_quota_is_clickable_and_drops_when_it_does_not_fit() {
    use ertangle_core::{Quota, QuotaWindow};
    let mut app = many_projects_app(1);
    app.home_project = "/work/p01".into();
    app.scope_here = true;
    let now = ertangle_core::now_millis();
    for (agent, used) in [("claude", 42.0), ("codex", 95.0)] {
        app.state.quotas.insert(
            agent.into(),
            Quota {
                agent: agent.into(),
                windows: vec![QuotaWindow {
                    name: "5h".into(),
                    used_percent: used,
                    resets_at_ms: Some(now + 3_600_000),
                }],
                reached: false,
                warning: false,
                updated_ms: now,
            },
        );
    }
    let quota = "claude:5h 剩58% · codex:5h 剩5%";
    // "  p01", a two-column gap, then the quotas and its trailing space.
    let full_w = 5 + 2 + unicode_width::UnicodeWidthStr::width(quota) as u16 + 1;
    for (width, want) in [(full_w, quota), (full_w - 1, "p01")] {
        let (term, _) = render_size(&mut app, width, 29);
        let scope = squash(&row_text(&term, 0));
        assert!(scope.ends_with(&squash(want)), "{width}: {scope}");
        assert!(
            !row_text(&term, 1).contains("5h"),
            "{width}: quota left row 2"
        );
    }
    let (term, _) = render_size(&mut app, full_w, 29);
    let cell = |x: u16, y: u16| term.backend().buffer()[(x, y)].clone();
    // The quota is the click target for the panel and keeps its warning colour when low.
    let q = app.quota_area;
    assert!(q.width > 0 && q.y == 0, "{q:?}");
    assert_eq!(cell(q.x, 0).symbol(), "c");
    let low_x = (q.x..q.right())
        .find(|x| cell(*x, 0).symbol() == "5" && cell(x + 1, 0).symbol() == "%")
        .unwrap();
    assert_eq!(cell(low_x, 0).fg, app.theme.error);
    assert_eq!(cell(q.x, 0).fg, app.theme.label);
    // Dropped: nothing to click.
    let (_term, _) = render_size(&mut app, full_w - 1, 29);
    assert_eq!(app.quota_area.width, 0);
}

#[test]
fn header_back_label_shortens_before_extras_are_cut() {
    let mut app = sample_app(&[]);
    app.raw_md = true;
    app.view = CenterView::Worktrees;
    let (term, _) = render_size(&mut app, 120, 29);
    let row = row_text(&term, 1);
    assert!(
        row.contains(" ‹ Overview ") && row.contains("[raw]"),
        "{row}"
    );

    let (term, _) = render_size(&mut app, 14, 29);
    let row = row_text(&term, 1);
    assert!(!row.contains("Overview"), "{row}");
    assert!(row.contains('‹') && row.contains("[raw]"), "{row}");
    assert_eq!(app.view_tab_areas.len(), 1);
}

#[test]
fn header_back_label_click_leaves_the_current_view() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    for view in [CenterView::Diff, CenterView::Flow] {
        app.view = view;
        let _ = render_size(&mut app, 120, 30);
        let (area, _) = *app
            .view_tab_areas
            .iter()
            .find(|(_, v)| *v == CenterView::Transcript)
            .unwrap();
        handle_mouse(&mut app, &mut w, click_at(area.x + 1, area.y)).unwrap();
        assert_eq!(app.view, CenterView::Transcript, "from {view:?}");
    }
}

#[test]
fn header_keeps_the_host_filter_visible() {
    let mut app = two_host_app();
    app.host_filter = Some("remote_box".into());
    let (term, _) = render_size(&mut app, 140, 29);
    let scope = row_text(&term, 0);
    assert!(scope.contains("@remote_box"), "{scope}");
    assert!(app.header_host_areas.iter().all(|(r, _)| r.y == 0));

    app.host_filter = None;
    let (term, _) = render_size(&mut app, 140, 29);
    assert!(!row_text(&term, 0).contains('@'));
}

#[test]
fn wide_auto_layout_docks_the_right_column_only_on_request() {
    let mut app = sample_app(&["echo 1"]);
    app.scope_here = true;
    app.home_project = "/tmp".into();
    let shows_flow = |text: &str| squash(text).contains(&squash("Flow ·"));

    // The transcript has the room to itself, however wide the terminal is.
    let (_, calm) = render_size(&mut app, 160, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Two);
    assert!(!shows_flow(&calm), "{calm}");
    let full = app.transcript_area.width;

    // Asked for, the right column sits beside the transcript.
    app.toggle_bus();
    let (_, docked) = render_size(&mut app, 160, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Three);
    assert!(shows_flow(&docked), "{docked}");
    assert!(app.transcript_area.width < full);

    // Too narrow to dock, or a chosen two-column layout: it overlays instead.
    let (_, narrow) = render_size(&mut app, 129, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Two);
    assert!(shows_flow(&narrow), "{narrow}");
    app.set_layout(LayoutMode::Two);
    let _ = render_size(&mut app, 160, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Two);
    assert_eq!(app.transcript_area.width, full);
}

#[test]
fn project_strip_summarizes_every_project_state() {
    let mut app = many_projects_app(3);
    app.scope_here = true;
    app.home_project = "/work/p01".into();
    // p02 waits on a question, p03 failed; p01 is running and in scope.
    app.state.sessions.get_mut("ses_p02").unwrap().status = SessionStatus::Idle;
    let mut q = qpick_q("qst_strip", false, true, None);
    q.session = "ses_p02".into();
    app.state.pending_questions.insert(q.id.clone(), q);
    app.state.sessions.get_mut("ses_p03").unwrap().status = SessionStatus::Failed;

    let entries = crate::strip::entries(&app);
    let got: Vec<(&str, usize, usize, usize, bool)> = entries
        .iter()
        .skip(1)
        .map(|e| {
            let c = e.counts;
            (e.name.as_str(), c.waiting, c.failed, c.running, e.current)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("p01", 0, 0, 1, true),
            ("p02", 1, 0, 0, false),
            ("p03", 0, 1, 0, false),
        ]
    );
    assert!(!entries[0].current, "\"all\" is not the scope here");

    // Every layout shows the strip on the header's first row, waiting filled with the warning
    // colour.
    for layout in [LayoutMode::Two, LayoutMode::Tabs, LayoutMode::Three] {
        app.set_layout(layout);
        let (term, _) = render_size(&mut app, 100, 29);
        let row = row_text(&term, 0);
        assert!(row.contains("1 p01 "), "{layout:?}: {row}");
        assert!(!row.contains('['), "{layout:?}: {row}");
        assert!(
            row.contains("2 p02 ") && row.contains("◆1"),
            "{layout:?}: {row}"
        );
        assert!(
            row.contains("3 p03 ") && row.contains('✗'),
            "{layout:?}: {row}"
        );
        let (area, _) = app
            .strip_areas
            .iter()
            .find(|(_, t)| *t == crate::strip::Target::Root("/work/p02".into()))
            .unwrap();
        assert_eq!(
            term.backend().buffer()[(area.x + 1, area.y)].bg,
            app.theme.warn
        );
        // The current project is a raised cell with a bold name, not an accent pill.
        let (current, _) = app
            .strip_areas
            .iter()
            .find(|(_, t)| *t == crate::strip::Target::Root("/work/p01".into()))
            .unwrap();
        let buf = term.backend().buffer();
        for x in current.x..current.right() {
            assert_eq!(buf[(x, current.y)].bg, app.theme.surface, "column {x}");
        }
        let name = &buf[(current.x + 4, current.y)];
        assert_eq!(name.symbol(), "p");
        assert_eq!(name.fg, app.theme.text);
        assert!(name.modifier.contains(Modifier::BOLD));
    }

    // A single project has no strip.
    app.state.sessions.retain(|id, _| id == "ses_p01");
    app.state.pending_questions.clear();
    assert!(crate::strip::entries(&app).is_empty());
    let _ = render_size(&mut app, 100, 29);
    assert!(app.strip_areas.is_empty());
}

#[test]
fn project_strip_overflow_keeps_projects_needing_attention() {
    let mut app = many_projects_app(12);
    for s in app.state.sessions.values_mut() {
        s.cwd = format!("{}-long-project-name", s.cwd);
        s.status = SessionStatus::Idle;
    }
    app.state.sessions.get_mut("ses_p11").unwrap().status = SessionStatus::WaitingApproval;
    app.scope_here = true;
    app.home_project = "/work/p07-long-project-name".into();
    let entries = crate::strip::entries(&app);

    let text = |width| {
        crate::strip::fit(&entries, width)
            .iter()
            .map(crate::strip::Cell::text)
            .collect::<String>()
    };
    // Wide: full names. Narrower: shortened, nothing hidden.
    let wide = text(400);
    assert!(
        wide.contains("p11-long-project-name") && wide.contains("◆1"),
        "{wide}"
    );
    let short = text(200);
    assert!(short.contains('…') && !short.contains('+'), "{short}");
    // Narrow: waiting and current stay, the rest are counted.
    let narrow = text(36);
    assert!(
        narrow.contains("p11-lon") && narrow.contains("◆1"),
        "{narrow}"
    );
    assert!(narrow.contains("p07-lon"), "{narrow}");
    assert!(narrow.contains('+'), "{narrow}");
    assert!(
        unicode_width::UnicodeWidthStr::width(narrow.as_str()) <= 36,
        "{narrow}"
    );
    // Too narrow even for the waiting one: the marker still says something waits.
    assert!(text(14).contains('◆'), "{}", text(14));
}

#[test]
fn project_tabs_are_equally_wide_and_shrink_together() {
    let mut app = many_projects_app(3);
    app.scope_here = true;
    app.home_project = "/work/p01".into();
    let entries = crate::strip::entries(&app);
    let widths = |width| -> Vec<usize> {
        crate::strip::fit(&entries, width)
            .iter()
            .map(|c| unicode_width::UnicodeWidthStr::width(c.text().as_str()))
            .collect()
    };
    // Short names: every tab has the minimum full width, however wide the terminal.
    assert_eq!(widths(400), vec![16; 4]);
    // Less room: all tabs shrink by the same amount before any is hidden. The text stays in
    // line with the sidebar below, so only the right padding gives way.
    assert_eq!(widths(48), vec![12; 4]);
    assert!(crate::strip::fit(&entries, 48)
        .iter()
        .all(|c| c.text().starts_with("  ") && !c.text().starts_with("   ")));

    // A long name widens every tab, up to the maximum, and is cut beyond it.
    app.state.sessions.get_mut("ses_p02").unwrap().cwd =
        "/work/p02-a-very-long-project-directory-name".into();
    let entries = crate::strip::entries(&app);
    let cells = crate::strip::fit(&entries, 400);
    assert!(cells
        .iter()
        .all(|c| unicode_width::UnicodeWidthStr::width(c.text().as_str()) == 28));
    assert!(cells.iter().any(|c| c.text().contains('…')));
}

#[test]
fn project_tab_padding_is_part_of_the_click_target() {
    let mut app = many_projects_app(2);
    let (mut w, _peer) = pair_writer();
    app.scope_here = true;
    app.home_project = "/work/p01".into();
    let _ = render_size(&mut app, 120, 30);
    let (area, _) = app
        .strip_areas
        .iter()
        .find(|(_, t)| *t == crate::strip::Target::Root("/work/p02".into()))
        .cloned()
        .unwrap();
    assert_eq!(area.width, 16);
    handle_mouse(&mut app, &mut w, click_at(area.right() - 1, area.y)).unwrap();
    assert_eq!(app.home_project, "/work/p02");
}

#[test]
fn project_strip_keys_cycle_the_scope() {
    let mut app = many_projects_app(2);
    let (mut w, _peer) = pair_writer();
    // The sample app's home project is the directory the tests run in: pin it.
    app.home_project = "/work/p01".into();
    app.scope_here = false;
    let mut press = |app: &mut App, c| handle_key(app, &mut w, kev(KeyCode::Char(c))).unwrap();
    press(&mut app, '.');
    assert!(app.scope_here);
    assert_eq!(app.home_project, "/work/p01");
    press(&mut app, '.');
    assert_eq!(app.home_project, "/work/p02");
    press(&mut app, '.');
    assert!(!app.scope_here, "wraps to all projects");
    press(&mut app, ',');
    assert_eq!(app.home_project, "/work/p02");
}

#[test]
fn project_strip_digit_keys_jump_to_the_numbered_project() {
    let mut app = many_projects_app(11);
    let (mut w, _peer) = pair_writer();
    app.home_project = "/work/p01".into();
    app.scope_here = false;
    let keys: Vec<Option<char>> = crate::strip::entries(&app).iter().map(|e| e.key).collect();
    assert_eq!(keys.first(), Some(&Some('0')), "all projects is 0");
    assert_eq!(keys.get(9), Some(&Some('9')));
    assert_eq!(
        keys.get(10),
        Some(&None),
        "only the first nine are numbered"
    );
    let (term, _) = render_size(&mut app, 200, 29);
    let row = row_text(&term, 0);
    assert!(row.contains("  2 p02 "), "{row}");

    // Space then the digit, from the which-key menu.
    fn press(app: &mut App, w: &mut HostRouter, c: char) {
        for c in [' ', c] {
            handle_key(app, w, kev(KeyCode::Char(c))).unwrap();
        }
        assert_eq!(app.mode, Mode::Normal, "the menu closes");
    }
    press(&mut app, &mut w, '2');
    assert!(app.scope_here);
    assert_eq!(app.home_project, "/work/p02");
    press(&mut app, &mut w, '9');
    assert_eq!(app.home_project, "/work/p09");
    press(&mut app, &mut w, '0');
    assert!(!app.scope_here, "0 is all projects");

    // A bare digit is not a project key.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('3'))).unwrap();
    assert!(!app.scope_here);

    // A digit no chip carries only reports that nothing has that number.
    let mut few = many_projects_app(2);
    let before = (few.scope_here, few.home_project.clone());
    press(&mut few, &mut w, '9');
    assert_eq!((few.scope_here, few.home_project.clone()), before);
    assert!(few.status.contains('9'), "{}", few.status);
}

#[test]
fn project_strip_switches_logical_projects_across_hosts() {
    let mut app = two_host_app();
    let entries = crate::strip::entries(&app);
    let target = crate::strip::Target::Logical("proj".into());
    assert!(entries.iter().any(|e| e.target == target), "{entries:?}");
    crate::strip::switch(&mut app, &target);
    assert_eq!(app.effective_project_scope().as_deref(), Some("proj"));
    assert!(crate::strip::entries(&app)
        .iter()
        .any(|e| e.target == target && e.current));
    crate::strip::switch(&mut app, &crate::strip::Target::All);
    assert_eq!(app.effective_project_scope(), None);
}

fn click_at(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn wheel_at(up: bool, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: if up {
            MouseEventKind::ScrollUp
        } else {
            MouseEventKind::ScrollDown
        },
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// Row index of the picker item whose value is `value`.
fn picker_index(app: &App, value: &str) -> usize {
    app.picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|(_, v)| v == value)
        .unwrap()
}

/// Screen row of picker item `idx` (requires a render after opening the picker).
fn picker_row(app: &App, idx: usize) -> u16 {
    app.picker_list_y + (idx - app.picker_list_start) as u16
}

#[test]
fn t110_clicking_project_strip_switches_project_and_scope() {
    let mut app = sample_app(&["echo 1"]);
    app.home_project = "/work/alpha".into();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = "/work/alpha".into();
    }
    let mut s_other = app.state.sessions.get("ses_test").unwrap().clone();
    s_other.id = "ses_other".into();
    s_other.cwd = "/work/beta".into();
    s_other.label = "other-worker".into();
    s_other.status = SessionStatus::Busy;
    app.state.sessions.insert("ses_other".into(), s_other);

    app.scope_here = true;
    app.layout = LayoutMode::Two;
    let _ = render_size(&mut app, 120, 40);
    let (mut w, _peer) = pair_writer();

    let chip = |app: &App, target: crate::strip::Target| {
        let (area, _) = app.strip_areas.iter().find(|(_, t)| *t == target).unwrap();
        click_at(area.x + 1, area.y)
    };
    let ev = chip(&app, crate::strip::Target::Root("/work/beta".into()));
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.home_project, "/work/beta");
    assert!(app.scope_here);

    let _ = render_size(&mut app, 120, 40);
    let ev = chip(&app, crate::strip::Target::All);
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert!(!app.scope_here);
    assert_eq!(app.mode, Mode::Normal);

    // Picking "All Projects" again keeps All Projects (no toggling back).
    handle_key(&mut app, &mut w, kev(KeyCode::Char('p'))).unwrap();
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.picker.as_ref().unwrap().cursor, 0);
    let row = picker_row(&app, 0);
    let ev = click_at(app.picker_area.x + 4, row);
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert!(!app.scope_here);
}

#[test]
fn t88_submitting_prompt_to_exited_session_opens_confirm_picker() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    app.show_ended = true;
    let (mut w, mut peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Exited;
        s.native_id = Some("native_conv_1".into());
    }
    app.mode = Mode::Prompt;
    app.input = "hello world".into();
    app.input_cursor = "hello world".chars().count();

    // Submit prompt by pressing Enter
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();

    // Verify no Request::Prompt was sent to peer directly
    let mut byte = [0u8; 1];
    assert!(matches!(
        peer.read(&mut byte),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    // Verify picker is open with ConfirmResumePrompt
    assert_eq!(app.mode, Mode::Pick);
    let p = app.picker.as_ref().expect("picker must be open");
    assert!(matches!(
        &p.stage,
        crate::menu::PickStage::ConfirmResumePrompt {
            session,
            status: SessionStatus::Exited,
            resumable: true,
            text,
            ..
        } if session == "ses_test" && text == "hello world"
    ));
    assert_eq!(p.items.len(), 2);
    assert_eq!(p.items[0].1, "confirm");
    assert_eq!(p.items[1].1, "cancel");
}

#[test]
fn t88_confirming_resume_sends_resume_request() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    app.show_ended = true;
    let (mut w, mut peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Exited;
        s.native_id = Some("native_conv_1".into());
    }
    app.mode = Mode::Prompt;
    app.input = "resume with this prompt".into();
    app.input_cursor = app.input.chars().count();

    // Press Enter to open confirmation picker
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);

    // Press Enter on the first option ("confirm")
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.picker.is_none());

    let mut buf = [0u8; 1024];
    let n = peer.read(&mut buf).unwrap();
    let msg = String::from_utf8_lossy(&buf[..n]);
    assert!(msg.contains("\"resume\""), "got: {msg}");
    assert!(msg.contains("resume with this prompt"), "got: {msg}");
    assert!(msg.contains("ses_test"), "got: {msg}");
}

#[test]
fn t88_confirming_resume_with_attachments_sends_resume_then_prompt() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    app.show_ended = true;
    let (mut w, mut peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Exited;
        s.native_id = Some("native_conv_1".into());
    }

    // Directly invoke start_confirm_resume_prompt with an attachment
    let att = ertangle_core::Attachment {
        name: "test.txt".into(),
        mime: "text/plain".into(),
        text: Some("hello attachment".into()),
        ..Default::default()
    };
    crate::menu::start_confirm_resume_prompt(
        &mut app,
        "ses_test".into(),
        "worker".into(),
        SessionStatus::Exited,
        true,
        "prompt text".into(),
        vec![att],
    );
    assert_eq!(app.mode, Mode::Pick);

    // Confirm
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.picker.is_none());

    let mut buf = [0u8; 2048];
    let n = peer.read(&mut buf).unwrap();
    let msg = String::from_utf8_lossy(&buf[..n]);
    // Should have Resume with prompt: None, followed by Prompt with attachments
    assert!(msg.contains("\"resume\""), "got: {msg}");
    assert!(msg.contains("\"prompt\""), "got: {msg}");
    assert!(msg.contains("prompt text"), "got: {msg}");
    assert!(msg.contains("test.txt"), "got: {msg}");
}

#[test]
fn t88_confirming_sleeping_sends_wake_and_prompt() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    let (mut w, mut peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Sleeping;
    }
    app.mode = Mode::Prompt;
    app.input = "wake up agent".into();
    app.input_cursor = app.input.chars().count();

    // Press Enter to open confirmation picker
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);

    // Confirm
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Normal);

    let mut buf = [0u8; 1024];
    let n = peer.read(&mut buf).unwrap();
    let msg = String::from_utf8_lossy(&buf[..n]);
    assert!(msg.contains("\"wake\""), "got: {msg}");
    assert!(msg.contains("\"prompt\""), "got: {msg}");
    assert!(msg.contains("wake up agent"), "got: {msg}");
}

#[test]
fn t88_cancelling_confirm_picker_restores_draft_and_prompt_mode() {
    let mut app = sample_app(&[]);
    app.show_ended = true;
    let (mut w, _peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Exited;
        s.native_id = Some("native_conv_1".into());
    }
    app.mode = Mode::Prompt;
    app.input = "important draft text".into();
    app.input_cursor = app.input.chars().count();

    // Enter to open picker
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert!(app.input.is_empty(), "input was cleared when submitted");

    // Press Esc to cancel
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "important draft text");
    assert_eq!(app.input_cursor, "important draft text".chars().count());
    assert!(app.picker.is_none());

    // Enter again to open picker
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);

    // Select second option ("cancel") via Down arrow then Enter
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .unwrap();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "important draft text");
    assert_eq!(app.input_cursor, "important draft text".chars().count());
    assert!(app.picker.is_none());
}

#[test]
fn t88_non_resumable_exited_session_only_allows_cancel() {
    let mut app = sample_app(&[]);
    app.show_ended = true;
    let (mut w, _peer) = pair_writer();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Failed;
        s.native_id = None;
    }
    app.mode = Mode::Prompt;
    app.input = "text for failed non-resumable".into();
    app.input_cursor = app.input.chars().count();

    // Enter to open picker
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);

    let p = app.picker.as_ref().unwrap();
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].1, "cancel");

    // Enter on the only option cancels and restores draft
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "text for failed non-resumable");
    assert!(app.picker.is_none());
}

#[test]
fn t86_layout_cycling_and_auto_sync() {
    let mut app = sample_app(&["echo 1"]);
    let (mut w, _peer) = pair_writer();

    // The automatic layout stays at two columns until `b` docks the right one.
    assert_eq!(app.layout, LayoutMode::Two);
    assert!(!app.layout_pinned);
    let _ = render_size(&mut app, 130, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Two);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('b'))).unwrap();
    let _ = render_size(&mut app, 130, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Three);

    // `Esc` hides it as well.
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    let _ = render_size(&mut app, 130, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Two);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('b'))).unwrap();
    let _ = render_size(&mut app, 130, 40);

    // Docked, `b` hides the whole column again instead of switching to Project.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('b'))).unwrap();
    let _ = render_size(&mut app, 130, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Two);
    handle_key(&mut app, &mut w, kev(KeyCode::Char('b'))).unwrap();
    let _ = render_size(&mut app, 130, 40);

    // Pressing 'L' cycles from rendered_layout (Three): Three.next() == Two.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('L'))).unwrap();
    assert_eq!(app.layout, LayoutMode::Two);
    assert!(app.layout_pinned);

    // Next 'L': Two.next() == Tabs.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('L'))).unwrap();
    assert_eq!(app.layout, LayoutMode::Tabs);

    // Next 'L': Tabs.next() == Three.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('L'))).unwrap();
    assert_eq!(app.layout, LayoutMode::Three);

    // :layout auto unpins layout and resets to Two.
    execute_command(&mut app, &mut w, "/layout auto").unwrap();
    assert!(!app.layout_pinned);
    assert_eq!(app.layout, LayoutMode::Two);

    // The docked column comes back with the automatic layout.
    let _ = render_size(&mut app, 130, 40);
    assert_eq!(app.rendered_layout, LayoutMode::Three);
}

#[test]
fn t87_sidebar_keyboard_navigation_and_focus() {
    let mut app = sample_app(&["echo 1"]);
    let (mut w, _peer) = pair_writer();
    app.home_project = "/work/alpha".into();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = "/work/alpha".into();
    }
    // Add an ended session in /work/alpha.
    let mut s_ended = app.state.sessions.get("ses_test").unwrap().clone();
    s_ended.id = "ses_ended".into();
    s_ended.cwd = "/work/alpha".into();
    s_ended.label = "ended-worker".into();
    s_ended.status = SessionStatus::Exited;
    app.state.sessions.insert("ses_ended".into(), s_ended);

    // Add a session in another project /work/beta.
    let mut s_other = app.state.sessions.get("ses_test").unwrap().clone();
    s_other.id = "ses_other".into();
    s_other.cwd = "/work/beta".into();
    s_other.label = "other-worker".into();
    s_other.status = SessionStatus::Busy;
    app.state.sessions.insert("ses_other".into(), s_other);

    app.scope_here = true;
    app.show_ended = false;
    assert_eq!(app.visible_sessions().len(), 1);
    assert_eq!(app.ended_count(), 1);

    // Initially at session 0, sidebar_focus is None.
    assert_eq!(app.selected, 0);
    assert_eq!(app.sidebar_focus, None);

    // Moving up at session 0 stays there.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('k'))).unwrap();
    assert_eq!(app.sidebar_focus, None);
    assert_eq!(app.selected, 0);

    // Moving down past the last visible session enters EndedFold.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('j'))).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));

    // Moving down at collapsed EndedFold stays at EndedFold.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('j'))).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));

    // Moving up from EndedFold returns to last visible session.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('k'))).unwrap();
    assert_eq!(app.sidebar_focus, None);
    assert_eq!(app.selected, 0);

    // 'p' opens the project picker directly; Esc closes it.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('p'))).unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Project)
    ));
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.sidebar_focus, None);

    // Esc clears sidebar_focus if active.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('j'))).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    assert_eq!(app.sidebar_focus, None);
}

#[test]
fn t87_sidebar_activation_and_project_switch() {
    let mut app = sample_app(&["echo 1"]);
    let (mut w, _peer) = pair_writer();
    app.home_project = "/work/alpha".into();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = "/work/alpha".into();
    }
    let mut s_ended = app.state.sessions.get("ses_test").unwrap().clone();
    s_ended.id = "ses_ended".into();
    s_ended.cwd = "/work/alpha".into();
    s_ended.label = "ended-worker".into();
    s_ended.status = SessionStatus::Exited;
    app.state.sessions.insert("ses_ended".into(), s_ended);

    let mut s_other = app.state.sessions.get("ses_test").unwrap().clone();
    s_other.id = "ses_other".into();
    s_other.cwd = "/work/beta".into();
    s_other.label = "other-worker".into();
    s_other.status = SessionStatus::Busy;
    app.state.sessions.insert("ses_other".into(), s_other);

    app.scope_here = true;
    app.show_ended = false;

    // Navigate to EndedFold and activate with 'l' / Enter.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('j'))).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));
    handle_key(&mut app, &mut w, kev(KeyCode::Char('l'))).unwrap();
    assert!(app.show_ended);
    assert_eq!(app.sidebar_focus, None);
    assert_eq!(app.selected, 1, "focuses the first ended session");

    // The fold header sits above the expanded ended sessions: row 1 of the list, ended at row 2.
    assert_eq!(
        app.sidebar_rows(),
        [
            crate::app::SidebarRow::Session(0),
            crate::app::SidebarRow::EndedFold,
            crate::app::SidebarRow::Session(1),
        ]
    );

    // Navigate up onto EndedFold again and collapse with 'h'.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('k'))).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));
    // Down from the fold re-enters the first ended session below it.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('j'))).unwrap();
    assert_eq!((app.sidebar_focus.clone(), app.selected), (None, 1));
    handle_key(&mut app, &mut w, kev(KeyCode::Char('k'))).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));
    handle_key(&mut app, &mut w, kev(KeyCode::Char('h'))).unwrap();
    assert!(!app.show_ended);

    // Open the picker with `p`.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('p'))).unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert_eq!(app.sidebar_focus, None);

    // Choose beta in the picker with the keyboard.
    let beta = picker_index(&app, "/work/beta");
    app.picker.as_mut().unwrap().cursor = beta;
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.home_project, "/work/beta");
    assert_eq!(app.sidebar_focus, None);
    assert_eq!(app.selected, 0);
    assert_eq!(app.selected_id().as_deref(), Some("ses_other"));
}

#[test]
fn t87_sidebar_zero_live_sessions_navigation() {
    let mut app = sample_app(&["echo 1"]);
    let (mut w, _peer) = pair_writer();
    app.home_project = "/work/alpha".into();
    // Mark the only session in /work/alpha as Exited so live sessions count is 0.
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = "/work/alpha".into();
        s.status = SessionStatus::Exited;
    }
    // Add another project session.
    let mut s_other = app.state.sessions.get("ses_test").unwrap().clone();
    s_other.id = "ses_other".into();
    s_other.cwd = "/work/beta".into();
    s_other.label = "beta-worker".into();
    s_other.status = SessionStatus::Busy;
    app.state.sessions.insert("ses_other".into(), s_other);

    app.scope_here = true;
    app.show_ended = false;
    assert_eq!(app.visible_sessions().len(), 0);

    // Down or j navigates onto EndedFold even when live sessions is 0.
    handle_key(&mut app, &mut w, kev(KeyCode::Down)).unwrap();
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));

    // The picker still switches projects from here.
    handle_key(&mut app, &mut w, kev(KeyCode::Char('p'))).unwrap();
    assert_eq!(app.mode, Mode::Pick);
    let beta = picker_index(&app, "/work/beta");
    app.picker.as_mut().unwrap().cursor = beta;
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.home_project, "/work/beta");
    assert_eq!(app.sidebar_focus, None);
    assert_eq!(app.selected, 0);
}

#[test]
fn resuming_ended_session_keeps_selection_and_shows_user_prompt() {
    let mut app = sample_app(&[]);
    app.show_ended = true;
    // Add an exited session ("ses_end_1") and another exited session ("ses_end_2") sorted before it.
    let mut s1 = ertangle_core::Session {
        title: None,
        remote_parent: None,
        last_turn_ms: None,
        quota_wait: None,
        quota_streak: None,
        prompt_suggestion: None,
        merged_tip: None,
        id: "ses_end_1".into(),
        label: "ended-one".into(),
        kind: AgentKind::ClaudeCode,
        role: Role::Worker,
        parent: None,
        cwd: app.home_project.clone(),
        repo_root: None,
        branch: None,
        transport: "structured".into(),
        permission: PermissionPolicy::Auto,
        model: None,
        effort: None,
        status: SessionStatus::Exited,
        status_note: None,
        cost: ertangle_core::Cost::default(),
        context: None,
        budget_usd: None,
        over_budget: false,
        limit_hit: None,
        token_limit: None,
        token_limit_manual: false,
        native_id: Some("nat_1".into()),
        handed_off_to: None,
        scratch: false,
        slash_commands: Vec::new(),
        command_info: Vec::new(),
        active_tools: Vec::new(),
        bg_procs: Vec::new(),
        tool_calls: 0,
        created_ms: 1,
        ended_ms: Some(2),
        channels: Default::default(),
    };
    let mut s2 = s1.clone();
    s2.id = "ses_end_2".into();
    s2.label = "ended-two".into();
    s2.created_ms = 2;
    s1.created_ms = 3;
    app.state.sessions.insert(s1.id.clone(), s1);
    app.state.sessions.insert(s2.id.clone(), s2);

    // Select `ses_end_1` (which is at the ended section).
    app.select_or_pend("ses_end_1");
    assert_eq!(app.selected_id().as_deref(), Some("ses_end_1"));

    // Simulate daemon emitting SessionStatus(Idle) + UserPrompt when resumed.
    let host = app.active_host().to_string();
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 10,
                ts: 100,
                event: ertangle_core::Event::SessionStatus {
                    session: "ses_end_1".into(),
                    status: SessionStatus::Idle,
                },
            }),
        },
    );
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 11,
                ts: 101,
                event: ertangle_core::Event::UserPrompt {
                    session: "ses_end_1".into(),
                    text: "resumed prompt text".into(),
                    from: None,
                    pending: false,
                    sent_ms: None,
                    shell: false,
                },
            }),
        },
    );

    // Selection must remain on `ses_end_1` even after it moved from ended to live section.
    assert_eq!(app.selected_id().as_deref(), Some("ses_end_1"));
    let (_, rendered) = render_size(&mut app, 100, 30);
    assert!(
        rendered.contains("resumed prompt text"),
        "transcript should display the resumed prompt: {rendered}"
    );
}

#[test]
fn t94_shift_enter_and_ctrl_enter_newline() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "hello".into();
    app.input_cursor = 5;

    // Shift+Enter inserts newline in multiline mode (Prompt)
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "hello\n");
    assert_eq!(app.input_cursor, 6);

    // Ctrl+Enter also inserts newline
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "hello\n\n");
    assert_eq!(app.input_cursor, 7);

    // Ctrl+J fallback inserts newline
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input, "hello\n\n\n");
    assert_eq!(app.input_cursor, 8);
}

#[test]
fn multiline_arrow_keys_move_rows_in_all_multiline_modes() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.input_inner_w = 40;
    for mode in [Mode::Prompt, Mode::Spawn, Mode::Message, Mode::Review] {
        app.mode = mode;
        app.input = "first\nsecond".into();
        app.input_cursor = 12; // end of "second"

        handle_key(&mut app, &mut w, kev(KeyCode::Up)).unwrap();
        assert_eq!(
            app.input_cursor, 5,
            "Up should move to end of first line in {mode:?}"
        );

        handle_key(&mut app, &mut w, kev(KeyCode::Down)).unwrap();
        assert_eq!(
            app.input_cursor, 11,
            "Down should preserve column 5 on second line in {mode:?}"
        );
    }

    // Repeat events should also move cursor rows
    app.mode = Mode::Prompt;
    app.input = "first\nsecond".into();
    app.input_cursor = 12;
    let mut repeat_up = kev(KeyCode::Up);
    repeat_up.kind = crossterm::event::KeyEventKind::Repeat;
    handle_event(&mut app, &mut w, CtEvent::Key(repeat_up));
    assert_eq!(app.input_cursor, 5);
}

#[test]
fn t94_option_left_right_and_b_f() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "hello world 你好 測試".into();
    app.input_cursor = 0;

    // Option+Right word forward
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 5); // after "hello"

    // Alt+f word forward
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 11); // after "world"

    // Ctrl+Right word forward
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 14); // after "你好"

    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Right, KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 17); // after "測試"

    // Option+Left word backward
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Left, KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 15); // before "測試"

    // Alt+b word backward
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 12); // before "你好"

    // Ctrl+Left word backward
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 6); // before "world"

    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 0); // before "hello"

    // Ensure Alt+b/f did not insert literal characters
    assert_eq!(app.input, "hello world 你好 測試");
}

#[test]
fn t94_option_backspace_ctrl_w_and_option_delete_d() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "first second third".into();
    app.input_cursor = 18;

    // Option+Backspace deletes previous word
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input, "first second ");
    assert_eq!(app.input_cursor, 13);

    // Ctrl+W deletes previous word
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input, "first ");
    assert_eq!(app.input_cursor, 6);

    // Ctrl+Backspace deletes previous word
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input, "");
    assert_eq!(app.input_cursor, 0);

    // Forward deletion: Option+Delete and Option+d
    app.input = "alpha beta gamma".into();
    app.input_cursor = 0;

    // Option+Delete deletes forward word
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Delete, KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input, " beta gamma");
    assert_eq!(app.input_cursor, 0);

    // Alt+d deletes forward word
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT),
    )
    .unwrap();
    assert_eq!(app.input, " gamma");
    assert_eq!(app.input_cursor, 0);

    // Ctrl+Delete deletes forward word
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input, "");
    assert_eq!(app.input_cursor, 0);
}

#[test]
fn t94_ctrl_k_delete_to_line_end() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "hello world\nsecond line".into();
    app.input_cursor = 5;

    // Ctrl+K deletes from cursor to line end
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input, "hello\nsecond line");
    assert_eq!(app.input_cursor, 5);

    // Ctrl+K at line end deletes newline (joins lines)
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.input, "hellosecond line");
    assert_eq!(app.input_cursor, 5);
}

#[test]
fn t94_cmd_shortcuts_super_modifier() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "line 1\nsecond line here\nline 3".into();
    app.input_cursor = 19;

    // Cmd+Left moves to line start
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Left, KeyModifiers::SUPER),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 7); // start of "second line here"

    // Cmd+Right moves to line end
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Right, KeyModifiers::SUPER),
    )
    .unwrap();
    assert_eq!(app.input_cursor, 23); // end of "second line here"

    // Cmd+Backspace deletes to line start
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::SUPER),
    )
    .unwrap();
    assert_eq!(app.input, "line 1\n\nline 3");
    assert_eq!(app.input_cursor, 7);
}

#[test]
fn t96_no_session_plain_prompt_opens_picker_without_resumable() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    app.state.sessions.clear();
    app.state.archived_sessions.clear();
    let (mut w, mut peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "fix the build".into();
    app.input_cursor = app.input.chars().count();

    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();

    let mut byte = [0u8; 1];
    assert!(matches!(
        peer.read(&mut byte),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));

    assert_eq!(app.mode, Mode::Pick);
    let p = app.picker.as_ref().expect("picker must be open");
    assert!(matches!(
        &p.stage,
        crate::menu::PickStage::NoSessionPrompt {
            text,
            can_resume: false,
            ..
        } if text == "fix the build"
    ));
    assert_eq!(p.items.len(), 2);
    assert_eq!(p.items[0].1, "create");
    assert_eq!(p.items[1].1, "cancel");
}

#[test]
fn t96_no_session_with_resumable_resumes_and_sends_prompt() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    if let Some(mut s) = app.state.sessions.remove("ses_test") {
        s.status = SessionStatus::Exited;
        s.native_id = Some("native_conv_1".into());
        app.state.archived_sessions.insert("ses_test".into(), s);
    }
    let (mut w, mut peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "continue work".into();
    app.input_cursor = app.input.chars().count();

    // Open NoSessionPrompt
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    let p = app.picker.as_ref().expect("picker must be open");
    assert_eq!(p.items.len(), 3);
    assert_eq!(p.items[1].1, "resume");

    // Select "resume" (Down + Enter)
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    )
    .unwrap();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();

    // Now in PickStage::Resume; press Enter to resume the session
    let p = app.picker.as_ref().expect("resume picker must be open");
    assert!(matches!(p.stage, crate::menu::PickStage::Resume));
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.picker.is_none());

    let mut buf = [0u8; 1024];
    let n = peer.read(&mut buf).unwrap();
    let msg = String::from_utf8_lossy(&buf[..n]);
    assert!(msg.contains("\"resume\""), "got: {msg}");
    assert!(msg.contains("continue work"), "got: {msg}");
    assert!(msg.contains("ses_test"), "got: {msg}");
}

#[test]
fn t96_no_session_create_carries_prompt_into_spawn_and_sends_once() {
    use std::io::Read;
    let mut app = sample_app(&[]);
    app.state.sessions.clear();
    let (mut w, mut peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "scaffold new api".into();
    app.input_cursor = app.input.chars().count();

    // Open NoSessionPrompt and choose "create"
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();

    // Finish agent/model picker into Mode::Spawn
    crate::menu::finish_picker(
        &mut app,
        &mut w,
        AgentKind::parse("claude").unwrap(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Spawn);
    assert_eq!(app.input, "scaffold new api");

    // Submit spawn
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Normal);

    let mut buf = [0u8; 2048];
    let n = peer.read(&mut buf).unwrap();
    let msg = String::from_utf8_lossy(&buf[..n]);
    assert!(msg.contains("\"spawn\""), "got: {msg}");
    assert!(msg.contains("scaffold new api"), "got: {msg}");
}

#[test]
fn t96_no_session_cancel_and_esc_restore_draft() {
    for use_esc in [true, false] {
        let mut app = sample_app(&[]);
        app.state.sessions.clear();
        let (mut w, _peer) = pair_writer();
        app.mode = Mode::Prompt;
        app.input = "keep my draft".into();
        app.input_cursor = app.input.chars().count();

        handle_key(
            &mut app,
            &mut w,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .unwrap();
        assert_eq!(app.mode, Mode::Pick);

        if use_esc {
            handle_key(
                &mut app,
                &mut w,
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            )
            .unwrap();
        } else {
            // Down to "cancel" then Enter
            handle_key(
                &mut app,
                &mut w,
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            )
            .unwrap();
            handle_key(
                &mut app,
                &mut w,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            )
            .unwrap();
        }

        assert_eq!(app.mode, Mode::Prompt);
        assert!(app.picker.is_none());
        assert_eq!(app.input, "keep my draft");
        assert_eq!(app.input_cursor, "keep my draft".chars().count());
    }
}

#[test]
fn t96_no_session_routed_commands_do_not_open_picker() {
    for input in ["@coord hello", "#general hi", "/help"] {
        let mut app = sample_app(&[]);
        app.state.sessions.clear();
        let (mut w, _peer) = pair_writer();
        app.mode = Mode::Prompt;
        app.input = input.into();
        app.input_cursor = app.input.chars().count();

        handle_key(
            &mut app,
            &mut w,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .unwrap();
        assert_ne!(
            app.mode,
            Mode::Pick,
            "routed input {input} should not open picker"
        );
    }
}

#[test]
fn bare_at_or_hash_prompt_is_not_routed_to_bus() {
    use std::io::{BufRead, BufReader};
    for input in ["@ 選擇附檔", "# 說明"] {
        let mut app = sample_app(&[]);
        let (mut w, peer) = pair_writer();
        crate::commands::submit_prompt_or_route(&mut app, &mut w, input).unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
        match ertangle_protocol::decode_line(&line).unwrap() {
            Request::Prompt { session, text, .. } => {
                assert_eq!(session, "ses_test");
                assert_eq!(text, input);
            }
            other => panic!("expected Prompt for {input:?}, got {other:?}"),
        }
    }
}

#[test]
fn at_suggestions_browse_directories_and_fuzzy_filter() {
    let d = temp_dir_with(&[("top.txt", b"t")]);
    std::fs::create_dir_all(d.join("src/deep")).unwrap();
    std::fs::write(d.join("src/deep/needle.rs"), "fn x(){}").unwrap();
    std::fs::write(d.join("src/other.rs"), "").unwrap();

    // Empty query lists root: directories first, files after.
    let root_entries = crate::attach::suggestions(&d, "", 50);
    assert_eq!(root_entries, vec!["src/", "top.txt"]);

    // Trailing `/` on a folder lists children at that level.
    let src_entries = crate::attach::suggestions(&d, "src/", 50);
    assert_eq!(src_entries, vec!["src/deep/", "src/other.rs"]);

    // Fuzzy search includes both directories and files.
    let deep_hits = crate::attach::suggestions(&d, "deep", 50);
    assert!(
        deep_hits.contains(&"src/deep/".to_string()),
        "{deep_hits:?}"
    );

    // Tab accepts a folder without trailing space to continue browsing; accepts a file with trailing space.
    let mut app = sample_app(&[]);
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = d.to_string_lossy().to_string();
    }
    let (mut w, _peer) = pair_writer();
    app.mode = Mode::Prompt;
    app.input = "@".into();
    app.input_cursor = 1;
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "@src/");

    // Press Tab again to enter `src/deep/`.
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "@src/deep/");

    // Press Tab again to select `src/deep/needle.rs` with trailing space.
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "@src/deep/needle.rs ");

    // Pressing Enter while the suggestion overlay is open should also enter folder / select file instead of sending `@`.
    app.input = "@".into();
    app.input_cursor = 1;
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Prompt);
    assert_eq!(app.input, "@src/");

    // Local absolute path `/` browsing and fuzzy filtering, plus folder paths with spaces (use a new dir to avoid 5s FILE_CACHE).
    let d2 = temp_dir_with(&[("top.txt", b"t")]);
    std::fs::create_dir_all(d2.join("my dir")).unwrap();
    std::fs::write(d2.join("my dir/hello world.txt"), "hi").unwrap();
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = d2.to_string_lossy().to_string();
    }
    let abs_prefix = format!("{}/", d2.display());
    let abs_hits = crate::attach::suggestions(&d2, &abs_prefix, 50);
    assert!(
        abs_hits.iter().any(|h| h.ends_with("my dir/")),
        "{abs_hits:?}"
    );
    let abs_filtered = crate::attach::suggestions(&d2, &format!("{abs_prefix}top"), 50);
    assert_eq!(abs_filtered, vec![format!("{abs_prefix}top.txt")]);

    app.input = "@my".into();
    app.input_cursor = 3;
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "@\"my dir/");
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.input, "@\"my dir/hello world.txt\" ");
}

#[test]
fn t104_grid_click_slot_keys_titles_and_cache() {
    let mut app = sample_app(&[]);
    add_session(&mut app, "ses_b", "worker/b", 20);
    if let Some(s) = app.state.sessions.get_mut("ses_b") {
        s.status = SessionStatus::WaitingApproval;
        s.status_note = Some("needs ok".into());
        s.context = Some(ertangle_core::ContextUsage {
            used: 42,
            window: Some(100),
        });
    }
    app.view = CenterView::Grid;
    let (_, text) = render_size(&mut app, 120, 40);
    // Enriched titles include slot numbers, pending approval badge, status note, and context %.
    assert!(text.contains("[1]"), "{text}");
    assert!(text.contains("[2]"), "{text}");
    assert!(text.contains("[!]"), "{text}");
    assert!(text.contains("needs ok"), "{text}");
    assert!(text.contains("42%"), "{text}");
    assert_eq!(app.grid_areas.len(), 2);
    assert_eq!(app.grid_cache.len(), 2);

    // Pressing '2' selects the second pane; pressing '1' returns to the first.
    let (mut w, _peer) = pair_writer();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.selected_id().as_deref(), Some("ses_b"));
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.selected_id().as_deref(), Some("ses_test"));

    // Clicking the second Grid cell selects ses_b.
    let (rect_b, id_b) = app.grid_areas[1].clone();
    assert_eq!(id_b, "ses_b");
    crate::mouse::handle_mouse(
        &mut app,
        &mut w,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: rect_b.x + 1,
            row: rect_b.y + 1,
            modifiers: KeyModifiers::NONE,
        },
    )
    .unwrap();
    assert_eq!(app.selected_id().as_deref(), Some("ses_b"));
}

#[test]
fn t106_diff_e_sets_pending_editor_with_exact_line() {
    let d = temp_dir_with(&[("top.txt", b"line1\nline2\n")]);
    let mut app = sample_app(&[]);
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.cwd = d.to_string_lossy().to_string();
    }
    app.view = CenterView::Diff;
    app.diff_lines = vec![
        "diff --git a/top.txt b/top.txt".into(),
        "--- a/top.txt".into(),
        "+++ b/top.txt".into(),
        "@@ -10,2 +10,3 @@".into(),
        " context".into(),
        "-deleted".into(),
        "+added".into(),
    ];
    app.diff_cursor = 6; // `+added` -> new-file line 11

    let (mut w, _peer) = pair_writer();
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE),
    )
    .unwrap();
    assert_eq!(app.pending_editor, Some((d.join("top.txt"), Some(11))));
}

fn ended_session(id: &str, label: &str, created_ms: u64, ended_ms: Option<u64>) -> Session {
    let mut s = sample_app(&[]).state.sessions.remove("ses_test").unwrap();
    s.id = id.into();
    s.label = label.into();
    s.branch = None;
    s.status = SessionStatus::Exited;
    s.native_id = Some(format!("nav_{id}"));
    s.created_ms = created_ms;
    s.ended_ms = ended_ms;
    s
}

#[test]
fn resume_picker_sorts_by_ended_time_and_shows_summary() {
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    let now = ertangle_core::now_millis();
    // Session created earlier but ended more recently should sort first.
    let mut early = ended_session(
        "ses_early",
        "worker/early",
        now - 500_000,
        Some(now - 1_000),
    );
    early.status_note = Some("  整理   README\n文件  ".into());
    let mut late = ended_session("ses_late", "worker/late", now - 100_000, Some(now - 90_000));
    // Generic :resume restart prompt should be ignored in favor of the last prompt in the transcript.
    late.status_note = Some("daemon 重啟中斷，可用 :resume 接續".into());
    let plain = ended_session(
        "ses_plain",
        "worker/plain",
        now - 300_000,
        Some(now - 200_000),
    );
    app.state.sessions.insert(early.id.clone(), early);
    app.state.sessions.insert(late.id.clone(), late);
    app.state.sessions.insert(plain.id.clone(), plain);
    let long_prompt = "x".repeat(60);
    app.state.transcripts.insert(
        "ses_late".into(),
        [
            "❯ 第一則".to_string(),
            "回覆".to_string(),
            format!("❯ 修正 parser {long_prompt}"),
            "完成".to_string(),
        ]
        .into_iter()
        .collect(),
    );

    let items = crate::menu::rebuild_resume_items(&app, crate::menu::ResumeScope::All);
    let ids: Vec<&str> = items.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids, ["ses_early", "ses_late", "ses_plain"]);
    assert!(
        items[0].0.ends_with("  — 整理 README 文件"),
        "{}",
        items[0].0
    );
    let expected: String = format!("修正 parser {long_prompt}")
        .chars()
        .take(48)
        .collect();
    assert!(
        items[1].0.ends_with(&format!("  — {expected}…")),
        "{}",
        items[1].0
    );
    assert!(items[2].0.ends_with("  ↻"), "{}", items[2].0);

    // Picker can filter by summary text.
    crate::menu::start_resume_picker(&mut app);
    for c in "readme".chars() {
        handle_key(&mut app, &mut w, kev(KeyCode::Char(c))).unwrap();
    }
    // Fuzzy matching may also match scattered characters in other summaries, but consecutive matches rank first.
    let p = app.picker.as_ref().unwrap();
    assert!(!p.visible().is_empty());
    assert_eq!(p.visible()[0].1, "ses_early");
}

#[test]
fn rename_and_label_commands_send_session_label() {
    for cmd in ["rename", "label"] {
        let mut app = sample_app(&["hi"]);
        let (mut w, mut peer) = pair_writer();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        crate::commands::execute_command(&mut app, &mut w, cmd).unwrap();
        assert!(app.status.contains(":rename"), "{}", app.status);

        crate::commands::execute_command(&mut app, &mut w, &format!("{cmd} 新名稱")).unwrap();
        assert!(app.status.contains("新名稱"));
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut peer), &mut line).unwrap();
        let req: Request = serde_json::from_str(line.trim()).unwrap();
        match req {
            Request::SessionLabel { session, label } => {
                assert_eq!(session, "ses_test");
                assert_eq!(label, "新名稱");
            }
            other => panic!("應送出 SessionLabel，得到 {other:?}"),
        }
    }
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    crate::commands::execute_command(&mut app, &mut w, "rename x").unwrap();
    assert!(app.status.contains("沒有選取"));
}

// ---- question picker: IME bursts and popup sizing ----

fn qpick_ctrl(app: &mut App, w: &mut HostRouter, code: KeyCode) {
    crate::menu::handle_pick_key(app, w, KeyEvent::new(code, KeyModifiers::CONTROL)).unwrap();
}

fn qpick_repeat(app: &mut App, w: &mut HostRouter, code: KeyCode) {
    let mut key = KeyEvent::new(code, KeyModifiers::NONE);
    key.kind = crossterm::event::KeyEventKind::Repeat;
    crate::menu::handle_pick_key(app, w, key).unwrap();
}

/// Pretend the arm delay has elapsed for the current question.
fn qpick_arm(app: &mut App) {
    if let Some(crate::menu::PickStage::Question { armed_at, .. }) =
        app.picker.as_mut().map(|p| &mut p.stage)
    {
        *armed_at = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap();
    }
}

fn qpick_custom_text(app: &App) -> String {
    match app.picker.as_ref().map(|p| &p.stage) {
        Some(crate::menu::PickStage::Question { custom_text, .. }) => custom_text.clone(),
        _ => String::new(),
    }
}

#[test]
fn question_picker_ignores_ime_burst_right_after_open() {
    let mut app = test_app();
    app.question_arm_delay = std::time::Duration::from_secs(60);
    let (mut w, mut peer) = pair_writer();
    let q = qpick_q("qst_ime", false, true, None);
    crate::menu::start_question_picker(&mut app, &q);
    // An IME commit leaks Enter and candidate digits right as the picker opens.
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    qpick_key(&mut app, &mut w, KeyCode::Char('2'));
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_some(), "burst must not answer the question");
    assert!(qpick_sent(&mut peer).is_empty());
    // Navigation still works while arming.
    qpick_key(&mut app, &mut w, KeyCode::Down);
    assert_eq!(app.picker.as_ref().unwrap().cursor, 1);
    // Once armed, a deliberate Enter answers.
    qpick_arm(&mut app);
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert!(qpick_sent(&mut peer).contains("Chocolate"));
}

#[test]
fn question_picker_rearms_for_next_question_in_group() {
    let mut app = test_app();
    app.question_arm_delay = std::time::Duration::from_secs(60);
    let (mut w, mut peer) = pair_writer();
    let q1 = qpick_q("qst_r1", false, true, Some("g"));
    let q2 = qpick_q("qst_r2", false, true, Some("g"));
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    crate::menu::start_question_picker(&mut app, &q1);
    qpick_arm(&mut app);
    qpick_key(&mut app, &mut w, KeyCode::Char('1'));
    // A second Enter from the same burst lands on question 2 and must be ignored.
    qpick_key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_some());
    assert!(qpick_sent(&mut peer).is_empty());
}

#[test]
fn question_picker_rejects_repeated_answer_keys() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let q1 = qpick_q("qst_k1", false, true, Some("g"));
    let q2 = qpick_q("qst_k2", false, true, Some("g"));
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    crate::menu::start_question_picker(&mut app, &q1);
    qpick_repeat(&mut app, &mut w, KeyCode::Enter);
    qpick_repeat(&mut app, &mut w, KeyCode::Char('1'));
    assert_eq!(
        app.picker.as_ref().unwrap().title,
        tr!("問題 ({n}/{total})", n = 1, total = 2),
        "repeat keys must not advance the group"
    );
    // Repeated Down still navigates.
    qpick_repeat(&mut app, &mut w, KeyCode::Down);
    assert_eq!(app.picker.as_ref().unwrap().cursor, 1);
    // Custom mode: a repeated Enter must not send the typed text either.
    qpick_key(&mut app, &mut w, KeyCode::Char('4'));
    qpick_type(&mut app, &mut w, "x");
    qpick_repeat(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(qpick_custom_text(&app), "x");
    assert!(qpick_sent(&mut peer).is_empty());
}

#[test]
fn question_picker_skip_needs_ctrl_s() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let q1 = qpick_q("qst_p1", false, true, Some("g"));
    let q2 = qpick_q("qst_p2", false, true, Some("g"));
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    crate::menu::start_question_picker(&mut app, &q1);
    // A stray `s` (e.g. pinyin leaking from an IME) no longer skips.
    qpick_key(&mut app, &mut w, KeyCode::Char('s'));
    assert_eq!(
        app.picker.as_ref().unwrap().title,
        tr!("問題 ({n}/{total})", n = 1, total = 2)
    );
    qpick_ctrl(&mut app, &mut w, KeyCode::Char('s'));
    assert_eq!(
        app.picker.as_ref().unwrap().title,
        tr!("問題 ({n}/{total})", n = 2, total = 2)
    );
    assert!(qpick_sent(&mut peer).is_empty());
}

#[test]
fn question_picker_custom_typing_never_triggers_shortcuts() {
    let mut app = test_app();
    let (mut w, mut peer) = pair_writer();
    let mut q1 = qpick_q("qst_t1", false, true, Some("g"));
    q1.options.clear();
    let q2 = qpick_q("qst_t2", false, true, Some("g"));
    app.state
        .pending_questions
        .insert(q1.id.clone(), q1.clone());
    app.state.pending_questions.insert(q2.id.clone(), q2);
    crate::menu::start_question_picker(&mut app, &q1);
    qpick_type(&mut app, &mut w, "1s 2 ");
    qpick_ctrl(&mut app, &mut w, KeyCode::Char('s'));
    assert_eq!(qpick_custom_text(&app), "1s 2 ");
    assert_eq!(
        app.picker.as_ref().unwrap().title,
        tr!("問題 ({n}/{total})", n = 1, total = 2)
    );
    assert!(qpick_sent(&mut peer).is_empty());
}

#[test]
fn question_layout_caps_height_and_keeps_question_rows() {
    use crate::draw::question_layout;
    // Everything fits: popup is exactly as tall as its content.
    let l = question_layout(40, 35, 2, 4);
    assert_eq!(l.height, 8);
    assert!(!l.indicator);
    // Long question on a tall screen: capped at 18 rows, never half the screen more.
    let l = question_layout(60, 55, 40, 10);
    assert_eq!(l.height, 18);
    assert!(l.indicator);
    assert_eq!(l.question_rows + l.body_rows, 16);
    assert!(l.question_text_rows() >= 4, "{l:?}");
    assert!(l.body_rows >= 5, "{l:?}");
    // Small screen: at most half of it (but at least the minimum).
    let l = question_layout(20, 15, 40, 10);
    assert_eq!(l.height, 10);
    // Never taller than the room above the input box.
    let l = question_layout(40, 5, 40, 10);
    assert_eq!(l.height, 5);
}

#[test]
fn question_picker_long_question_stays_readable_and_scrolls() {
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    let mut q = qpick_q("qst_long", false, true, None);
    q.header = Some("HEADERX".into());
    q.question = (0..40)
        .map(|i| format!("line{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    q.options = (0..8)
        .map(|i| ertangle_core::QuestionOption::plain(format!("opt{i}")))
        .collect();
    crate::menu::start_question_picker(&mut app, &q);
    // Move to the last option: the question header must remain visible.
    for _ in 0..7 {
        qpick_key(&mut app, &mut w, KeyCode::Down);
    }
    let (term, text) = render_size(&mut app, 100, 50);
    assert!(text.contains("HEADERX"), "{text}");
    assert!(text.contains("opt7"), "{text}");
    assert!(text.contains("PgUp/PgDn"), "{text}");
    let popup_rows = (0..50)
        .filter(|&y| row_text(&term, y).contains("line") || row_text(&term, y).contains("opt"))
        .count();
    assert!(popup_rows <= 16, "popup too tall: {popup_rows}");
    assert!(!text.contains("line39"));
    // PgDn scrolls the question text; the selection stays put.
    for _ in 0..20 {
        qpick_key(&mut app, &mut w, KeyCode::PageDown);
    }
    let (_, text) = render_size(&mut app, 100, 50);
    assert!(text.contains("line39"), "{text}");
    assert!(!text.contains("HEADERX"));
    assert_eq!(app.picker.as_ref().unwrap().cursor, 7);
    // PgUp brings the header back even after over-scrolling.
    for _ in 0..20 {
        qpick_key(&mut app, &mut w, KeyCode::PageUp);
    }
    let (_, text) = render_size(&mut app, 100, 50);
    assert!(text.contains("HEADERX"), "{text}");
}

/// App with `n` busy sessions, each in its own project `/work/pNN`.
fn many_projects_app(n: usize) -> App {
    let mut app = sample_app(&["echo 1"]);
    let template = app.state.sessions.get("ses_test").unwrap().clone();
    app.state.sessions.clear();
    app.recent_projects.clear();
    for i in 1..=n {
        let mut s = template.clone();
        s.id = format!("ses_p{i:02}");
        s.cwd = format!("/work/p{i:02}");
        s.label = format!("worker-{i:02}");
        s.created_ms = i as u64;
        s.status = SessionStatus::Busy;
        app.state.sessions.insert(s.id.clone(), s);
    }
    app
}

#[test]
fn t112_project_picker_lists_all_projects_recency_and_counts() {
    let mut app = many_projects_app(3);
    app.switch_to_project_root("/work/p01", "p01");
    app.switch_to_project_root("/work/p03", "p03");
    crate::menu::start_project_picker(&mut app);
    let p = app.picker.as_ref().unwrap();
    let (label0, value0) = &p.items[0];
    assert_eq!(value0, crate::menu::ALL_PROJECTS_VALUE);
    assert!(label0.contains("全部專案") && label0.contains("(3 live / 3)"));
    assert!(
        !label0.contains('✓'),
        "All Projects is not active: {label0}"
    );
    let pos = |v: &str| p.items.iter().position(|(_, x)| x == v).unwrap();
    assert!(pos("/work/p03") < pos("/work/p01"));
    assert!(pos("/work/p01") < pos("/work/p02"));
    let active = &p.items[pos("/work/p03")].0;
    assert!(active.contains('✓') && active.contains("(1 live / 1)"));
    assert_eq!(
        p.cursor,
        pos("/work/p03"),
        "cursor starts on the active project"
    );

    // In All Projects mode the cursor starts on row 0, which carries the check mark.
    app.picker = None;
    app.scope_here = false;
    crate::menu::start_project_picker(&mut app);
    let p = app.picker.as_ref().unwrap();
    assert_eq!(p.cursor, 0);
    assert!(p.items[0].0.contains('✓'));
}

#[test]
fn t112_project_picker_shows_range_and_scrollbar_when_overflowing() {
    let mut app = many_projects_app(30);
    app.scope_here = false;
    crate::menu::start_project_picker(&mut app);
    let total = app.picker.as_ref().unwrap().visible().len();
    let (term, text) = render_size(&mut app, 120, 40);
    assert!(app.picker_list_rows > 0 && app.picker_list_rows < total);
    assert!(
        text.contains(&format!("1–{}/{total}", app.picker_list_rows)),
        "visible range in title: {text}"
    );
    let area = app.picker_area;
    let sb_x = area.x + area.width - 1;
    let buf = term.backend().buffer();
    let thumb = (app.picker_list_y..app.picker_list_y + app.picker_list_rows as u16)
        .any(|y| buf[(sb_x, y)].symbol() == "┃");
    assert!(thumb, "scrollbar thumb on the right border");

    // A short list shows the total count without a range.
    let mut small = many_projects_app(2);
    small.scope_here = false;
    crate::menu::start_project_picker(&mut small);
    let n = small.picker.as_ref().unwrap().visible().len();
    let (_, text) = render_size(&mut small, 120, 40);
    assert!(
        text.contains(&format!("({n})")),
        "total count in title: {text}"
    );
}

#[test]
fn t112_picker_mouse_wheel_scrolls_cursor_and_outside_click_dismisses() {
    let mut app = many_projects_app(3);
    app.scope_here = false;
    let (mut w, _peer) = pair_writer();
    let _ = render_size(&mut app, 120, 40);
    let sessions = app.sessions_area;
    let transcript_before = app.transcript_offset;
    crate::menu::start_project_picker(&mut app);
    let _ = render_size(&mut app, 120, 40);
    let (cx, cy) = (app.picker_area.x + 2, app.picker_area.y + 2);

    // Wheel moves the picker cursor, clamped at both ends; nothing else scrolls.
    handle_mouse(&mut app, &mut w, wheel_at(false, cx, cy)).unwrap();
    assert_eq!(app.picker.as_ref().unwrap().cursor, 1);
    for _ in 0..10 {
        handle_mouse(&mut app, &mut w, wheel_at(false, cx, cy)).unwrap();
    }
    let last = app.picker.as_ref().unwrap().visible().len() - 1;
    assert_eq!(app.picker.as_ref().unwrap().cursor, last);
    handle_mouse(&mut app, &mut w, wheel_at(true, cx, cy)).unwrap();
    assert_eq!(app.picker.as_ref().unwrap().cursor, last - 1);
    assert_eq!(app.transcript_offset, transcript_before);
    assert_eq!(app.selected, 0);

    // Clicking the picker border (inside, but not on a row) keeps it open.
    let ev = click_at(cx, app.picker_area.y);
    handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.mode, Mode::Pick);

    // Clicking a session row outside the overlay only dismisses the picker.
    let selected_before = app.selected;
    let row = sessions.y + 2;
    handle_mouse(&mut app, &mut w, click_at(sessions.x + 2, row)).unwrap();
    assert!(app.picker.is_none());
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.selected, selected_before, "no click bleed-through");
    assert!(!app.scope_here, "scope unchanged");
}

#[test]
fn t112_mouse_wheel_over_sessions_moves_selection() {
    let mut app = sample_app(&["echo 1"]);
    add_session(&mut app, "ses_b", "second", 2);
    add_session(&mut app, "ses_c", "third", 3);
    let (mut w, _peer) = pair_writer();
    let _ = render_size(&mut app, 120, 40);
    let area = app.sessions_area;
    assert!(area.width > 0);
    let (x, y) = (area.x + 2, area.y + 2);
    let before = app.transcript_offset;
    handle_mouse(&mut app, &mut w, wheel_at(false, x, y)).unwrap();
    assert_eq!(app.selected, 1);
    handle_mouse(&mut app, &mut w, wheel_at(false, x, y)).unwrap();
    assert_eq!(app.selected, 2);
    handle_mouse(&mut app, &mut w, wheel_at(true, x, y)).unwrap();
    assert_eq!(app.selected, 1);
    assert_eq!(app.transcript_offset, before, "center view does not scroll");
}

#[test]
fn t112_projects_sorted_by_most_recently_opened() {
    let mut app = sample_app(&["echo 1"]);
    let template = app.state.sessions.get("ses_test").unwrap().clone();
    app.state.sessions.clear();
    app.home_project.clear();
    app.recent_projects.clear();

    for (id, cwd, created_ms) in [
        ("ses_a", "/work/alpha", 100),
        ("ses_b", "/work/beta", 300),
        ("ses_c", "/work/gamma", 200),
    ] {
        let mut s = template.clone();
        s.id = id.into();
        s.cwd = cwd.into();
        s.created_ms = created_ms;
        s.status = SessionStatus::Busy;
        app.state.sessions.insert(s.id.clone(), s);
    }

    // Before explicit switches, ordered by latest session created_ms descending.
    let names: Vec<String> = app
        .all_project_roots()
        .into_iter()
        .map(|(_, n, _, _)| n)
        .collect();
    assert_eq!(names, vec!["beta", "gamma", "alpha"]);

    // Switching projects places the most recently opened project first.
    app.switch_to_project_root("/work/alpha", "alpha");
    app.switch_to_project_root("/work/gamma", "gamma");
    let names: Vec<String> = app
        .all_project_roots()
        .into_iter()
        .map(|(_, n, _, _)| n)
        .collect();
    assert_eq!(names, vec!["gamma", "alpha", "beta"]);
}

fn model_test_app() -> App {
    let mut app = sample_app(&[]);
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.kind = AgentKind::ClaudeCode;
        s.model = Some("opus".into());
    }
    app.selected = 0;
    app
}

fn model_picker(items: &[&str], filter: &str) -> crate::menu::Picker {
    crate::menu::Picker {
        stage: crate::menu::PickStage::Agent,
        resume_scope: Default::default(),
        title: "t".into(),
        items: items
            .iter()
            .map(|v| (v.to_string(), v.to_string()))
            .collect(),
        base_items: vec![],
        search_root: Default::default(),
        filter: filter.into(),
        filter_cursor: filter.chars().count(),
        cursor: 0,
        pending: None,
        loading: false,
        group_effort: false,
        variants: Default::default(),
        project_rows: Default::default(),
        load_error: None,
    }
}

fn read_peer(peer: &mut std::os::unix::net::UnixStream) -> String {
    use std::io::Read;
    let mut bytes = [0u8; 4096];
    let n = peer.read(&mut bytes).unwrap_or(0);
    String::from_utf8_lossy(&bytes[..n]).to_string()
}

#[test]
fn fuzzy_score_matches_subsequences_case_insensitively() {
    use crate::menu::fuzzy_score;
    assert_eq!(fuzzy_score("", "anything"), Some(0));
    assert!(fuzzy_score("g25p", "gemini-2.5-pro").is_some());
    assert!(fuzzy_score("son4", "claude-sonnet-4-5").is_some());
    assert!(fuzzy_score("OPUS", "claude-opus-5-5").is_some());
    assert_eq!(fuzzy_score("xyz", "claude-opus-5-5"), None);
    // Out-of-order characters do not match.
    assert_eq!(fuzzy_score("po", "op"), None);
}

#[test]
fn fuzzy_score_ranks_tighter_matches_higher() {
    use crate::menu::fuzzy_score;
    let exact = fuzzy_score("opus", "opus").unwrap();
    let prefix = fuzzy_score("opus", "opus-plan").unwrap();
    let substring = fuzzy_score("opus", "claude-opus-5-5").unwrap();
    let scattered = fuzzy_score("opus", "o-p-u-s").unwrap();
    assert!(exact > prefix, "{exact} > {prefix}");
    assert!(prefix > substring, "{prefix} > {substring}");
    assert!(substring > scattered, "{substring} > {scattered}");
    // Word-start matches rank ahead of mid-word scattered matches.
    let boundary = fuzzy_score("cs", "claude-sonnet").unwrap();
    let inner = fuzzy_score("cs", "xcxxsx").unwrap();
    assert!(boundary > inner, "{boundary} > {inner}");
}

#[test]
fn picker_visible_fuzzy_filters_and_sorts_by_score() {
    let p = model_picker(&["o-p-u-s", "claude-opus-5-5", "gpt-5", "opus"], "opus");
    let vis: Vec<&str> = p.visible().iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(vis, ["opus", "claude-opus-5-5", "o-p-u-s"]);

    let p = model_picker(&["gpt-5", "gemini-2.5-pro", "gemini-2.5-flash"], "g25p");
    let vis: Vec<&str> = p.visible().iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(vis, ["gemini-2.5-pro"]);

    // Blank filter keeps original order.
    let p = model_picker(&["b", "a", "c"], "  ");
    let vis: Vec<&str> = p.visible().iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(vis, ["b", "a", "c"]);
}

#[test]
fn space_s_m_opens_model_switcher_and_enter_sends_session_config() {
    let mut app = model_test_app();
    let (mut w, mut peer) = pair_writer();
    for c in [' ', 's', 'm'] {
        handle_key(&mut app, &mut w, kev(KeyCode::Char(c))).unwrap();
    }
    assert_eq!(app.mode, Mode::Pick);
    let p = app.picker.as_ref().unwrap();
    assert!(matches!(
        p.stage,
        crate::menu::PickStage::SwitchModel { .. }
    ));
    assert!(p.items.iter().all(|(_, v)| !v.is_empty()));
    // Cursor pre-positions on the current model.
    assert_eq!(p.items[p.cursor].1, "opus");

    for c in "son46".chars() {
        handle_key(&mut app, &mut w, kev(KeyCode::Char(c))).unwrap();
    }
    let first = app.picker.as_ref().unwrap().visible()[0].1.clone();
    assert_eq!(first, "claude-sonnet-4-6");
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.picker.is_none());
    let sent = read_peer(&mut peer);
    assert!(
        sent.contains("session_config") && sent.contains("claude-sonnet-4-6"),
        "got {sent}"
    );
}

#[test]
fn model_command_without_args_opens_picker_and_accepts_custom_name() {
    let mut app = model_test_app();
    let (mut w, mut peer) = pair_writer();
    execute_command(&mut app, &mut w, "model").unwrap();
    assert_eq!(app.mode, Mode::Pick);
    assert!(matches!(
        app.picker.as_ref().unwrap().stage,
        crate::menu::PickStage::SwitchModel { .. }
    ));
    for c in "zzq-custom".chars() {
        handle_key(&mut app, &mut w, kev(KeyCode::Char(c))).unwrap();
    }
    assert!(app.picker.as_ref().unwrap().visible().is_empty());
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert!(app.picker.is_none());
    let sent = read_peer(&mut peer);
    assert!(sent.contains("zzq-custom"), "got {sent}");
}

#[test]
fn model_switcher_requires_selected_session() {
    let mut app = test_app();
    crate::menu::start_model_picker(&mut app);
    assert!(app.picker.is_none());
    assert!(!app.status.is_empty());
}

#[test]
fn model_arg_candidates_use_fuzzy_matching() {
    let app = model_test_app();
    let (cur, cands) = crate::commands::arg_candidates(&app, ":model son46").unwrap();
    assert_eq!(cur, "son46");
    assert_eq!(
        cands.first().map(|(v, _)| v.as_str()),
        Some("claude-sonnet-4-6")
    );
    let (_, cands) = crate::commands::arg_candidates(&app, ":set model son46").unwrap();
    assert_eq!(
        cands.first().map(|(v, _)| v.as_str()),
        Some("claude-sonnet-4-6")
    );
    // Other commands keep prefix matching.
    let (_, cands) = crate::commands::arg_candidates(&app, ":effort ih").unwrap();
    assert!(cands.is_empty());
}

#[test]
fn model_tab_completion_keeps_query_on_fuzzy_multi_match() {
    let mut app = model_test_app();
    app.mode = Mode::Command;
    app.input = "model son46".into();
    app.input_cursor = app.input.chars().count();
    crate::input::complete_command_for_test(&mut app);
    let (_, cands) = crate::commands::arg_candidates(&app, "model son46").unwrap();
    if cands.len() == 1 {
        assert_eq!(app.input, "model claude-sonnet-4-6 ");
    } else {
        assert_eq!(app.input, "model son46");
        assert!(app.status.contains("claude-sonnet-4-6"));
    }

    // Do not clear input when multiple fuzzy candidates match.
    app.input = "model son".into();
    app.input_cursor = app.input.chars().count();
    crate::input::complete_command_for_test(&mut app);
    assert!(app.input.starts_with("model "), "got {}", app.input);
    assert!(
        app.input.len() > "model ".len(),
        "query was wiped: {}",
        app.input
    );
}

#[test]
fn antigravity_model_switcher_groups_effort_variants() {
    let mut app = sample_app(&["hi"]);
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.kind = AgentKind::Antigravity;
        s.model = Some("gemini-4-neon".into());
    }
    crate::menu::start_model_picker(&mut app);
    let p = app.picker.as_mut().unwrap();
    assert!(p.group_effort);
    let (tx, rx) = std::sync::mpsc::channel();
    p.pending = Some(rx);
    p.items.clear();
    tx.send(ertangle_adapter::models::ModelQuery {
        models: vec![
            (
                "gemini-4-hydrogen-low  (Gemini 4 Hydrogen (Low))".into(),
                "gemini-4-hydrogen-low".into(),
            ),
            (
                "gemini-4-hydrogen-medium  (Gemini 4 Hydrogen (Medium))".into(),
                "gemini-4-hydrogen-medium".into(),
            ),
            (
                "gemini-4-hydrogen-high  (Gemini 4 Hydrogen (High))".into(),
                "gemini-4-hydrogen-high".into(),
            ),
        ],
        problem: None,
    })
    .unwrap();
    p.poll_pending();
    let values: Vec<&str> = p.items.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(values, vec!["gemini-4-hydrogen"]);
}

#[test]
fn quota_ui_copilot_window_labels() {
    use ertangle_core::{Quota, QuotaWindow};
    let now = 1_000_000;
    let w = |name: &str| QuotaWindow {
        name: name.into(),
        used_percent: 10.0,
        resets_at_ms: None,
    };
    let q = Quota {
        agent: "copilot".into(),
        windows: vec![w("premium_interactions"), w("chat"), w("completions")],
        reached: false,
        warning: false,
        updated_ms: now,
    };
    let s: String =
        crate::quota::agent_lines("copilot", Some(&q), now, &crate::theme::Theme::default())
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
    for label in ["Premium", "Chat", "Completions"] {
        assert!(s.contains(label), "{s}");
    }
    assert!(!s.contains("premium_interactions"), "{s}");
}

#[test]
fn t116_tasks_in_scope() {
    use ertangle_core::TaskStatus::{Doing, Done, Todo};
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/work/alpha".into();

    // 1. Explicit project_root matching home_project
    add_task(&mut app, "tsk_pr_ok", "explicit-ok", Todo, None, &[]);
    app.state.tasks.get_mut("tsk_pr_ok").unwrap().project_root = Some("/work/alpha".into());

    // 2. Explicit project_root from another project (wins even if assignee is local)
    add_task(
        &mut app,
        "tsk_pr_other",
        "explicit-other",
        Doing,
        Some("ses_test"),
        &[],
    );
    app.state
        .tasks
        .get_mut("tsk_pr_other")
        .unwrap()
        .project_root = Some("/work/beta".into());

    // 3. Legacy task with live session in home_project
    add_task(
        &mut app,
        "tsk_leg_live",
        "legacy-live",
        Todo,
        Some("ses_test"),
        &[],
    );

    // 4. Legacy task with archived session from another project (not in sessions) -> excluded
    add_task(
        &mut app,
        "tsk_leg_arch",
        "legacy-archived",
        Doing,
        Some("ses_gone"),
        &[],
    );

    // 5. Human-created unscoped task (no project_root, no assignee, no created_by) -> kept
    add_task(&mut app, "tsk_human", "human-unscoped", Todo, None, &[]);

    // 6. Done task in home_project -> in scope
    add_task(&mut app, "tsk_done", "done-local", Done, None, &[]);
    app.state.tasks.get_mut("tsk_done").unwrap().project_root = Some("/work/alpha".into());

    app.scope_here = true;
    let visible = crate::tasks::visible_task_ids(&app);
    assert!(visible.contains(&"tsk_pr_ok".to_string()));
    assert!(visible.contains(&"tsk_leg_live".to_string()));
    assert!(visible.contains(&"tsk_human".to_string()));
    assert!(visible.contains(&"tsk_done".to_string()));
    assert!(!visible.contains(&"tsk_pr_other".to_string()));
    assert!(!visible.contains(&"tsk_leg_arch".to_string()));

    app.scope_here = false;
}

#[test]
fn t116_active_bus_task_ids_and_draw_bus_only_shows_active() {
    use ertangle_core::TaskStatus::{Blocked, Doing, Done, Review, Todo};
    let mut app = sample_app(&["hi"]);
    app.layout = LayoutMode::Three;
    app.right_bus = true;
    app.scope_here = false;

    add_task(&mut app, "tsk_doing", "bus-doing", Doing, None, &[]);
    add_task(&mut app, "tsk_review", "bus-review", Review, None, &[]);
    add_task(&mut app, "tsk_blocked", "bus-blocked", Blocked, None, &[]);
    add_task(&mut app, "tsk_todo", "bus-todo", Todo, None, &[]);
    add_task(&mut app, "tsk_done", "bus-done", Done, None, &[]);

    let active = crate::tasks::active_bus_task_ids(&app);
    assert_eq!(active, vec!["tsk_doing", "tsk_review", "tsk_blocked"]);

    let (_, text) = render_size(&mut app, 140, 40);
    assert!(text.contains("bus-doing"), "{text}");
    assert!(text.contains("bus-review"), "{text}");
    assert!(text.contains("bus-blocked"), "{text}");
    assert!(!text.contains("bus-todo"), "{text}");
    assert!(!text.contains("bus-done"), "{text}");

    // When only Todo and Done remain, the tasks section & divider are omitted from Bus / Tasks.
    app.state.tasks.remove("tsk_doing");
    app.state.tasks.remove("tsk_review");
    app.state.tasks.remove("tsk_blocked");
    assert!(crate::tasks::active_bus_task_ids(&app).is_empty());

    let (_, text_no_active) = render_size(&mut app, 140, 40);
    assert!(!text_no_active.contains("bus-todo"), "{text_no_active}");
    assert!(!text_no_active.contains("bus-done"), "{text_no_active}");
    assert!(!text_no_active.contains("[todo]"), "{text_no_active}");
    assert!(!text_no_active.contains("[done]"), "{text_no_active}");
}

#[test]
fn t116_task_command_list_and_create_with_project_root() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 1024];

    execute_command(&mut app, &mut w, "task list").unwrap();
    assert_eq!(app.view, CenterView::Tasks);
    assert!(
        peer.read(&mut buf).is_err(),
        ":task list must not create a task"
    );

    app.view = CenterView::Transcript;
    execute_command(&mut app, &mut w, "task").unwrap();
    assert_eq!(app.view, CenterView::Tasks);
    assert!(peer.read(&mut buf).is_err(), ":task must not create a task");

    execute_command(&mut app, &mut w, "task build feature").unwrap();
    let n = peer.read(&mut buf).unwrap();
    let sent = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(
        sent.contains("build feature") && sent.contains("/work/alpha"),
        "{sent}"
    );
}

#[test]
fn t116_delete_selected_task_via_command_and_x_key() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    add_task(
        &mut app,
        "tsk_del",
        "obsolete",
        ertangle_core::TaskStatus::Todo,
        None,
        &[],
    );
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 512];

    // Outside Tasks view: :task-delete does nothing, and 'x' still cancels the session.
    execute_command(&mut app, &mut w, "task-delete").unwrap();
    assert!(peer.read(&mut buf).is_err());

    key(&mut app, &mut w, KeyCode::Char('x'));
    let n = peer.read(&mut buf).unwrap();
    let sent = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(sent.contains("\"op\":\"cancel\""), "{sent}");

    // Inside Tasks view: :task-delete and 'x' both send TaskDelete for the selected task.
    app.view = CenterView::Tasks;
    execute_command(&mut app, &mut w, "task-delete").unwrap();
    let n = peer.read(&mut buf).unwrap();
    let sent = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(
        sent.contains("\"op\":\"task_delete\"") && sent.contains("tsk_del"),
        "{sent}"
    );

    key(&mut app, &mut w, KeyCode::Char('x'));
    let n = peer.read(&mut buf).unwrap();
    let sent = String::from_utf8_lossy(&buf[..n]).to_string();
    assert!(
        sent.contains("\"op\":\"task_delete\"") && sent.contains("tsk_del"),
        "{sent}"
    );
    assert!(COMMANDS.iter().any(|(n, _)| *n == "task-delete"));
}

#[test]
fn web_pair_link_scopes_project_by_name_not_full_path() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    app.home_project = "/home/someone/private/alpha/".into();
    app.scope_here = true;
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 256];
    let host = app.active_host.clone();
    execute_command(&mut app, &mut w, "web copy").unwrap();
    let _ = peer.read(&mut buf).unwrap();
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::WebPairLink {
            url: "http://127.0.0.1:7421/#pair=fake-secret".into(),
        },
    );
    assert_eq!(
        crate::clipboard::take_test_clipboard(),
        ["http://127.0.0.1:7421/#pair=fake-secret&project=alpha"],
        "the link must not reveal the local path"
    );
}

#[test]
fn qr_modal_r_refreshes_pairing_link_without_copying() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 256];
    let host = app.active_host.clone();

    execute_command(&mut app, &mut w, "web qr").unwrap();
    let _ = peer.read(&mut buf).unwrap();
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::WebPairLink {
            url: "http://127.0.0.1:7421/#pair=fake-one".into(),
        },
    );
    assert_eq!(app.mode, Mode::Qr);
    let _ = crate::clipboard::take_test_clipboard();

    // Live link: the countdown and the refresh key are shown.
    let (_, live) = render_size(&mut app, 100, 40);
    let live: String = live.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(live.contains("有效") && live.contains("r更新"), "{live}");

    // `r` asks the daemon for a new link; the answer replaces the code in place.
    crate::input::handle_key(
        &mut app,
        &mut w,
        crossterm::event::KeyEvent::from(crossterm::event::KeyCode::Char('r')),
    )
    .unwrap();
    let n = peer.read(&mut buf).unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("web_pair_link"));
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::WebPairLink {
            url: "http://127.0.0.1:7421/#pair=fake-two".into(),
        },
    );
    assert_eq!(app.mode, Mode::Qr);
    let modal = app.qr_modal.as_ref().unwrap();
    assert!(modal.url.ends_with("fake-two") && !modal.copied);
    assert!(
        crate::clipboard::take_test_clipboard().is_empty(),
        "refresh must not overwrite the clipboard"
    );

    // An expired link says so.
    if let Some(p) = app.qr_modal.as_mut().and_then(|m| m.pairing.as_mut()) {
        p.issued_at = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(6 * 60))
            .unwrap();
    }
    let (_, expired) = render_size(&mut app, 100, 40);
    let expired: String = expired.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(expired.contains("已過期"), "{expired}");
}

#[test]
fn qr_modal_renders_copy_hints_and_web_copy_does_not_open_modal() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 256];
    let host = app.active_host.clone();

    // `:web copy` asks the daemon for a one-time link and copies it without opening the modal.
    execute_command(&mut app, &mut w, "web copy").unwrap();
    let n = peer.read(&mut buf).unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("web_pair_link"));
    assert!(crate::clipboard::take_test_clipboard().is_empty());
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::WebPairLink {
            url: "http://127.0.0.1:7421/#pair=fake-secret".into(),
        },
    );
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.qr_modal.is_none());
    assert!(
        !app.status.contains("fake-secret"),
        "status: {}",
        app.status
    );
    assert_eq!(
        crate::clipboard::take_test_clipboard(),
        ["http://127.0.0.1:7421/#pair=fake-secret"],
        "no token may be embedded"
    );

    // An unrequested link is ignored.
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::WebPairLink {
            url: "http://127.0.0.1:7421/#pair=other".into(),
        },
    );
    assert!(crate::clipboard::take_test_clipboard().is_empty());

    // `:web qr` also opens the QR modal.
    execute_command(&mut app, &mut w, "web qr").unwrap();
    app.apply_host_frame(
        &host,
        ertangle_protocol::Frame::WebPairLink {
            url: "http://127.0.0.1:7421/#pair=fake-secret".into(),
        },
    );
    assert_eq!(app.mode, Mode::Qr);
    assert!(app.qr_modal.as_ref().is_some_and(|m| m.copied));
    assert_eq!(crate::clipboard::take_test_clipboard().len(), 1);

    // QR modal shows distinct copy hints before and after copy.
    app.qr_modal = Some(crate::app::QrModal {
        title: "Web 版 QR Code".into(),
        url: "http://127.0.0.1:8787/?token=abc".into(),
        qr_lines: vec!["██".into()],
        copied: false,
        pairing: None,
    });
    app.mode = Mode::Qr;
    let (_, uncopied) = render_size(&mut app, 100, 30);
    let uncopied_compact: String = uncopied.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        uncopied_compact.contains("c複製網址")
            && uncopied_compact.contains("http://127.0.0.1:8787/?token=abc"),
        "expected uncopied hint and full URL: {uncopied}"
    );

    if let Some(m) = app.qr_modal.as_mut() {
        m.copied = true;
    }
    let (_, copied) = render_size(&mut app, 100, 30);
    let copied_compact: String = copied.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        copied_compact.contains("已複製網址到剪貼簿"),
        "expected copied hint: {copied}"
    );

    // Pressing Esc closes the QR modal cleanly.
    key(&mut app, &mut w, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.qr_modal.is_none());
}

#[test]
fn visible_transcript_folds_long_prompts_and_shell_output() {
    let mut src: Vec<String> = vec!["» [coord] [Attached shell output]".into()];
    src.extend((0..20).map(|i| format!("  row {i}")));
    src.push("answer".into());
    src.push("❯ ! seq 20".into());
    src.push("```text".into());
    src.extend((1..=20).map(|i| i.to_string()));
    src.push("```".into());
    src.push("[exit 0]".into());

    let folded =
        crate::app::visible_transcript(src.iter(), &filter(false, false, false), Now::default());
    assert_eq!(folded.len(), 5, "{folded:?}");
    assert!(folded[0].starts_with("» [coord] ⋯ "), "{folded:?}");
    assert!(folded[0].contains("21"), "{folded:?}");
    assert!(folded[0].contains("[Attached shell output]"), "{folded:?}");
    assert_eq!(folded[1], "answer");
    assert_eq!(folded[2], "❯ ! seq 20");
    assert!(folded[3].contains("23"), "{folded:?}");
    assert_eq!(folded[4], "[exit 0]");

    let full =
        crate::app::visible_transcript(src.iter(), &filter(false, false, true), Now::default());
    assert_eq!(full, src);
}

#[test]
fn visible_transcript_keeps_short_and_unterminated_blocks() {
    let mut src: Vec<String> = vec!["❯ short".into()];
    src.extend((1..crate::app::LONG_BLOCK_LINES).map(|i| format!("  {i}")));
    src.push("```text".into());
    src.extend((0..20).map(|i| i.to_string()));
    src.push("```".into());
    src.push("not an exit line".into());
    let out =
        crate::app::visible_transcript(src.iter(), &filter(false, false, false), Now::default());
    assert_eq!(out, src);
}

#[test]
fn shift_u_toggles_long_messages() {
    let mut app = test_app();
    let (mut w, _peer) = pair_writer();
    let key = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('U'),
        crossterm::event::KeyModifiers::SHIFT,
    );
    handle_key(&mut app, &mut w, key).unwrap();
    assert!(app.show_long);
    handle_key(&mut app, &mut w, key).unwrap();
    assert!(!app.show_long);
}

fn filter(show_thoughts: bool, show_tools: bool, show_long: bool) -> crate::app::TranscriptFilter {
    crate::app::TranscriptFilter {
        show_thoughts,
        show_tools,
        show_long,
    }
}

fn shell_transcript(output: &[&str]) -> Vec<String> {
    let mut src: Vec<String> = vec!["❯ ! cat README.md".into(), "```text".into()];
    src.extend(output.iter().map(|l| l.to_string()));
    src.extend((0..20).map(|i| format!("row {i}")));
    src.push("```".into());
    src.push("[exit 0]".into());
    src
}

#[test]
fn visible_transcript_folds_shell_output_containing_fences() {
    for inner in [
        &["```", "code", "```"][..],
        &["```bash", "ls", "```"],
        &["```text", "x", "```"],
        &["```"],
    ] {
        let src = shell_transcript(inner);
        let out = crate::app::visible_transcript(
            src.iter(),
            &filter(false, false, false),
            Now::default(),
        );
        assert_eq!(out.len(), 3, "{inner:?}: {out:?}");
        assert_eq!(out[2], "[exit 0]");
    }
}

#[test]
fn shell_block_len_stops_at_next_prompt() {
    let src: Vec<String> = ["```text", "a", "```", "❯ next", "```", "[exit 0]"]
        .map(String::from)
        .into();
    assert_eq!(crate::app::shell_block_len(src.iter()), 0);
    assert_eq!(crate::app::shell_block_len(src[..0].iter()), 0);
}

#[test]
fn safe_boundary_does_not_split_shell_output_containing_fences() {
    let src = shell_transcript(&["```bash", "ls", "", "```", ""]);
    let end = src.len();
    let mut buf: std::collections::VecDeque<String> = src.into();
    buf.extend(["after".to_string(), "tail".to_string()]);
    let boundary = crate::draw::find_safe_boundary(&buf);
    assert!(boundary <= 1 || boundary >= end, "boundary {boundary}");
}

#[test]
fn clipboard_furl_output_accepts_only_local_images() {
    use crate::clipboard_image::furl_image;
    let dir = std::env::temp_dir().join(ertangle_core::new_id("t123furl"));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("my shot.png");
    std::fs::write(&img, PNG_HEAD).unwrap();
    let txt = dir.join("note.png");
    std::fs::write(&txt, "not an image").unwrap();
    let line = |p: &std::path::Path| format!("{}\n", p.display()).into_bytes();

    assert_eq!(furl_image(&line(&img)), Some(img.clone()));
    assert_eq!(furl_image(&line(&txt)), None);
    assert_eq!(furl_image(&line(&dir.join("missing.png"))), None);
    assert_eq!(furl_image(b"relative.png\n"), None);
    assert_eq!(furl_image(b""), None);
    assert_eq!(furl_image(&[0xFF, 0xFE]), None);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn t128_send_command_parses_project_scoped_targets() {
    use std::io::Read;
    let mut app = sample_app(&["hi"]);
    let (mut w, mut peer) = pair_writer();
    let mut buf = [0u8; 1024];

    execute_command(&mut app, &mut w, "send ertangle:#api hello").unwrap();
    let n = peer.read(&mut buf).unwrap();
    let line = String::from_utf8_lossy(&buf[..n]);
    let req: ertangle_protocol::Request = serde_json::from_str(line.trim()).unwrap();
    match req {
        ertangle_protocol::Request::BusSend {
            to, body, project, ..
        } => {
            assert_eq!(project.as_deref(), Some("ertangle"));
            assert_eq!(to, Target::Channel("api".into()));
            assert_eq!(body, "hello");
        }
        other => panic!("expected BusSend, got {other:?}"),
    }

    execute_command(&mut app, &mut w, "send ertangle:coordinator hi").unwrap();
    let n = peer.read(&mut buf).unwrap();
    let line = String::from_utf8_lossy(&buf[..n]);
    let req: ertangle_protocol::Request = serde_json::from_str(line.trim()).unwrap();
    match req {
        ertangle_protocol::Request::BusSend {
            to, body, project, ..
        } => {
            assert_eq!(project.as_deref(), Some("ertangle"));
            assert_eq!(to, Target::Direct("coordinator".into()));
            assert_eq!(body, "hi");
        }
        other => panic!("expected BusSend, got {other:?}"),
    }
}

#[test]
fn t128_bus_project_badge_renders_for_cross_project_and_broadcast() {
    let mut app = sample_app(&["hi"]);
    app.home_project = "/work/alpha".into();
    app.scope_here = false;
    if let Some(s) = app.state.sessions.values_mut().next() {
        s.cwd = "/work/alpha".into();
    }

    let mk = |id: &str, to: Target, project_root: Option<&str>| ertangle_core::BusMessage {
        id: id.into(),
        ts: 1,
        from: "ses_other".into(),
        to,
        kind: ertangle_core::MsgKind::Chat,
        body: "ping".into(),
        reply_to: None,
        project_root: project_root.map(str::to_string),
    };

    let cross_direct = mk("m1", Target::Direct("ses_a".into()), Some("/work/beta"));
    let same_direct = mk("m2", Target::Direct("ses_a".into()), Some("/work/alpha"));
    let same_chan = mk("m3", Target::Channel("api".into()), Some("/work/alpha"));

    assert_eq!(
        app.bus_project_badge(&cross_direct).as_deref(),
        Some("[beta] ")
    );
    assert_eq!(app.bus_project_badge(&same_direct), None);
    assert_eq!(
        app.bus_project_badge(&same_chan).as_deref(),
        Some("[alpha] ")
    );

    app.state.messages.push(cross_direct);
    app.bus_overlay = true;
    let (_, rendered) = render_size(&mut app, 120, 30);
    assert!(rendered.contains("[beta]"), "rendered:\n{rendered}");
}

#[test]
fn sanitize_display_text_strips_ansi_control_and_expands_tabs() {
    use std::borrow::Cow;

    assert!(matches!(
        crate::sanitize_display_text("hello 世界"),
        Cow::Borrowed("hello 世界")
    ));
    assert_eq!(crate::sanitize_display_text("\x1b[41;37merr\x1b[0m"), "err");
    assert_eq!(
        crate::sanitize_display_text("\x1b]0;title\x07ok\x1b]9;hi\x1b\\!"),
        "ok!"
    );
    assert_eq!(
        crate::sanitize_display_text("\x1bPq#0;2;0;0;0\x1b\\\x1b(Bplain\u{009b}"),
        "plain"
    );
    assert_eq!(crate::sanitize_display_text("a\tb"), "a   b");
    assert_eq!(crate::sanitize_display_text("\t\tx"), "        x");
    assert_eq!(crate::sanitize_display_text("line\r\x00end"), "lineend");
}

#[test]
fn render_snapshot_detects_view_and_overlay_switches() {
    let mut app = App::new();
    let s0 = app.render_snapshot((120, 40));
    assert_eq!(s0, app.render_snapshot((120, 40)));

    app.view = CenterView::Diff;
    let s1 = app.render_snapshot((120, 40));
    assert_ne!(s0, s1);

    app.bus_overlay = true;
    let s2 = app.render_snapshot((120, 40));
    assert_ne!(s1, s2);

    app.right_bus = !app.right_bus;
    let s3 = app.render_snapshot((120, 40));
    assert_ne!(s2, s3);

    assert_ne!(s3, app.render_snapshot((140, 40)));

    // Moving the session selection must not force a full clear.
    app.selected = app.selected.saturating_add(1);
    assert_eq!(s3, app.render_snapshot((120, 40)));
}

fn slow_branch_lookup(_: &std::path::Path) -> Option<String> {
    std::thread::sleep(std::time::Duration::from_millis(300));
    Some("feat".to_string())
}

#[test]
fn branch_cache_lookup_does_not_block_caller() {
    let mut cache = crate::app::BranchCache::default();
    let started = std::time::Instant::now();
    assert_eq!(cache.get("/repo", slow_branch_lookup), None);
    // A second call while the lookup is in flight must not spawn or wait either.
    assert_eq!(cache.get("/repo", slow_branch_lookup), None);
    assert!(started.elapsed() < std::time::Duration::from_millis(200));

    let mut got = None;
    for _ in 0..100 {
        got = cache.get("/repo", slow_branch_lookup);
        if got.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(got.as_deref(), Some("feat"));
}

fn t146_row(name: &str, path: &str, live: usize, total: usize) -> crate::menu::ProjectRow {
    crate::menu::ProjectRow {
        name: name.into(),
        path: path.into(),
        host: None,
        live,
        total,
        active: false,
    }
}

/// Display-column offset where each span starts.
fn t146_span_offsets(spans: &[ratatui::text::Span<'_>]) -> Vec<usize> {
    let mut acc = 0usize;
    spans
        .iter()
        .map(|s| {
            let start = acc;
            acc += UnicodeWidthStr::width(s.content.as_ref());
            start
        })
        .collect()
}

#[test]
fn t146_project_rows_align_mixed_ascii_and_cjk_names() {
    let rows = [
        t146_row("ertangle", "/home/u/dev/ertangle", 2, 5),
        t146_row("全部專案中文名稱", "/home/u/dev/中文專案", 0, 3),
        t146_row(
            "2d-pixel-art-anitmation-extra-long",
            "/mnt/disk/Development/2d-pixel-art-anitmation-extra-long",
            0,
            0,
        ),
    ];
    for width in [90usize, 60] {
        let lines: Vec<_> = rows
            .iter()
            .map(|r| {
                crate::draw::project_row_spans(
                    r,
                    width,
                    Some("/home/u"),
                    &crate::theme::Theme::default(),
                )
            })
            .collect();
        let offsets: Vec<_> = lines.iter().map(|l| t146_span_offsets(l)).collect();
        assert!(offsets.iter().all(|o| o == &offsets[0]), "{offsets:?}");
        for l in &lines {
            let total: usize = l
                .iter()
                .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            assert_eq!(total, width, "row fills exactly {width} columns: {l:?}");
        }
    }
    let wide = crate::draw::project_row_spans(
        &rows[0],
        90,
        Some("/home/u"),
        &crate::theme::Theme::default(),
    );
    let text: String = wide.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        text.contains("2 live / 5") && text.contains("~/dev/ertangle"),
        "{text}"
    );
    assert!(wide[2].style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(
        wide.last().unwrap().style.fg,
        Some(crate::theme::Theme::default().muted)
    );
    let inactive =
        crate::draw::project_row_spans(&rows[1], 90, None, &crate::theme::Theme::default());
    let text: String = inactive.iter().map(|s| s.content.as_ref()).collect();
    assert!(text.contains("(3)") && !text.contains("live"), "{text}");
}

#[test]
fn t146_project_rows_truncate_on_narrow_widths() {
    let row = t146_row(
        "很長的中文專案名稱很長的中文專案名稱",
        "/mnt/disk/Development/very/deep/nested/path/project",
        12,
        34,
    );
    for width in 0..40usize {
        let spans =
            crate::draw::project_row_spans(&row, width, None, &crate::theme::Theme::default());
        let total: usize = spans
            .iter()
            .map(|s| UnicodeWidthStr::width(s.content.as_ref()))
            .sum();
        assert!(total <= width.max(4), "width {width}: {total} {spans:?}");
    }
    assert_eq!(
        crate::draw::middle_truncate("/mnt/disk/Development/project", 12),
        "/mnt/…roject"
    );
    assert_eq!(crate::draw::middle_truncate("/a/b", 10), "/a/b");
    assert_eq!(crate::draw::middle_truncate("/a/b/c", 0), "");
    assert_eq!(
        crate::draw::tilde_path("/home/u/dev/x", Some("/home/u/")),
        "~/dev/x"
    );
    assert_eq!(
        crate::draw::tilde_path("/home/user2/x", Some("/home/u")),
        "/home/user2/x"
    );

    // Rendering the full picker in a tiny terminal must not panic or overflow.
    let mut app = many_projects_app(3);
    crate::menu::start_project_picker(&mut app);
    let _ = render_size(&mut app, 24, 12);
    let (_, text) = render_size(&mut app, 120, 40);
    assert!(text.contains("● "), "styled project rows: {text}");
    assert_eq!(app.picker_area.width, 96, "project picker uses wide modal");
}

#[test]
fn t146_project_picker_orders_active_first_and_filters_name_and_path() {
    let mut app = many_projects_app(2);
    app.scope_here = false;
    // Inactive roots come from archived sessions (no live sessions).
    let template = app.state.sessions.get("ses_p01").unwrap().clone();
    for (i, cwd) in ["/work/idle_zz", "/data/中文庫"].iter().enumerate() {
        let mut s = template.clone();
        s.id = format!("ses_arch{i}");
        s.cwd = (*cwd).into();
        app.state.archived_sessions.insert(s.id.clone(), s);
    }
    crate::menu::start_project_picker(&mut app);
    let p = app.picker.as_ref().unwrap();
    let values: Vec<&str> = p.items.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(values.first(), Some(&crate::menu::ALL_PROJECTS_VALUE));
    let pos = |v: &str| values.iter().position(|x| *x == v).unwrap();
    let last_live = pos("/work/p01").max(pos("/work/p02"));
    assert!(
        last_live < pos("/work/idle_zz") && last_live < pos("/data/中文庫"),
        "{values:?}"
    );
    assert_eq!(p.project_rows.get("/work/p01").map(|r| r.live), Some(1));

    let (mut w, _peer) = pair_writer();
    for c in "中文庫".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    let vis: Vec<String> = app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(
        vis.first().map(String::as_str),
        Some("/data/中文庫"),
        "name match: {vis:?}"
    );
    key(&mut app, &mut w, KeyCode::Esc);

    crate::menu::start_project_picker(&mut app);
    for c in "data".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    let vis: Vec<String> = app
        .picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(
        vis.first().map(String::as_str),
        Some("/data/中文庫"),
        "path match: {vis:?}"
    );
}

// ---- T141: suspend-TUI interactive passthrough ----

#[test]
fn t141_login_maps_builtin_agents_to_allowlisted_commands() {
    use crate::passthrough::{login_command_for, parse_login};
    assert_eq!(
        login_command_for(&AgentKind::ClaudeCode),
        Some(("claude", &["/login"][..]))
    );
    assert_eq!(
        login_command_for(&AgentKind::Codex),
        Some(("codex", &["login"][..]))
    );
    assert_eq!(
        login_command_for(&AgentKind::OpenCode),
        Some(("opencode", &["auth", "login"][..]))
    );
    assert_eq!(
        login_command_for(&AgentKind::Copilot).map(|c| c.0),
        Some("copilot")
    );
    assert_eq!(
        login_command_for(&AgentKind::Antigravity).map(|c| c.0),
        Some("agy")
    );
    assert_eq!(login_command_for(&AgentKind::Custom("evil".into())), None);

    let cmd = parse_login("codex").unwrap();
    assert_eq!(cmd.program, "codex");
    assert_eq!(cmd.args, vec!["login".to_string()]);
    assert!(cmd.refresh_auth);
    // Aliases resolve through AgentKind::parse.
    assert_eq!(parse_login("agy").unwrap().program, "agy");
    assert!(parse_login("").is_err());
    assert!(parse_login("rm -rf /").is_err());
}

#[test]
fn t141_interactive_parsing_uses_shell_and_dash_c() {
    use crate::passthrough::parse_interactive;
    let bare = parse_interactive("  ", Some("/usr/bin/zsh"));
    assert_eq!(bare.program, "/usr/bin/zsh");
    assert!(bare.args.is_empty());
    assert!(!bare.refresh_auth);

    let with_cmd = parse_interactive("htop -d 5", Some("/bin/bash"));
    assert_eq!(with_cmd.program, "/bin/bash");
    assert_eq!(
        with_cmd.args,
        vec!["-c".to_string(), "htop -d 5".to_string()]
    );

    assert_eq!(parse_interactive("", None).program, "/bin/sh");
    assert_eq!(parse_interactive("", Some("")).program, "/bin/sh");
}

#[test]
fn t141_passthrough_blocked_on_remote() {
    use crate::passthrough::passthrough_blocked;
    assert!(!passthrough_blocked("local", false));
    assert!(passthrough_blocked("gpu", false));
    assert!(passthrough_blocked("local", true));
}

#[test]
fn t141_commands_queue_or_reject_interactive_passthrough() {
    let (mut w, _peer) = pair_writer();
    let mut app = test_app();
    // Remote host selected: both commands refuse and leave nothing queued.
    app.active_host = "gpu".into();
    crate::commands::execute_command(&mut app, &mut w, "login claude").unwrap();
    assert!(app.pending_interactive.is_none());
    assert!(app.status.contains(":login"));
    crate::commands::execute_command(&mut app, &mut w, "shell").unwrap();
    assert!(app.pending_interactive.is_none());

    if ertangle_core::env_var_os("ERTANGLE_REMOTE").is_some() {
        return;
    }
    app.active_host = "local".into();
    crate::commands::execute_command(&mut app, &mut w, "login codex").unwrap();
    let queued = app.pending_interactive.take().unwrap();
    assert_eq!(queued.program, "codex");
    assert!(queued.refresh_auth);

    crate::commands::execute_command(&mut app, &mut w, "login nope").unwrap();
    assert!(app.pending_interactive.is_none());

    crate::commands::execute_command(&mut app, &mut w, "interactive vim notes.md").unwrap();
    let queued = app.pending_interactive.take().unwrap();
    assert_eq!(queued.args.last().map(String::as_str), Some("vim notes.md"));
    assert!(!queued.refresh_auth);
}

fn t147_app() -> (App, std::path::PathBuf) {
    let mut app = many_projects_app(2);
    app.scope_here = false;
    let dir = ertangle_test_support::temp_dir("t147-cfg");
    app.global_config_path = dir.join("config.toml");
    // p02 is idle (ended session), p01 stays live.
    if let Some(s) = app.state.sessions.get_mut("ses_p02") {
        s.status = SessionStatus::Exited;
    }
    (app, dir)
}

fn project_values(app: &App) -> Vec<String> {
    app.picker
        .as_ref()
        .map(|p| p.visible().iter().map(|(_, v)| v.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn t147_project_picker_removes_idle_project_and_refuses_live() {
    let (mut app, _dir) = t147_app();
    let (mut w, _rx) = pair_writer();
    std::fs::write(
        &app.global_config_path,
        "[tui]\nprojects = [\"/work/p02\", \"/keep\"]\nlast_project = \"/work/p02\"\n",
    )
    .unwrap();
    app.switch_to_project_root("/work/p02", "p02");
    crate::menu::start_project_picker(&mut app);
    assert!(project_values(&app).contains(&"/work/p02".to_string()));
    let hint = app
        .picker
        .as_ref()
        .map(|p| p.hints().join(" · "))
        .unwrap_or_default();
    assert!(hint.contains("Ctrl-D"), "footer shows delete hint: {hint}");

    // Live project: refused, stays listed.
    let live_idx = project_values(&app)
        .iter()
        .position(|v| v == "/work/p01")
        .unwrap();
    app.picker.as_mut().unwrap().cursor = live_idx;
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert!(project_values(&app).contains(&"/work/p01".to_string()));
    assert!(app.status.contains("p01"), "refusal status: {}", app.status);

    // "All Projects" row cannot be removed.
    app.picker.as_mut().unwrap().cursor = 0;
    key(&mut app, &mut w, KeyCode::Delete);
    assert!(project_values(&app).contains(&crate::menu::ALL_PROJECTS_VALUE.to_string()));

    // Idle active project: removed, view switches to All Projects, persisted as hidden.
    let idx = project_values(&app)
        .iter()
        .position(|v| v == "/work/p02")
        .unwrap();
    app.picker.as_mut().unwrap().cursor = idx;
    key(&mut app, &mut w, KeyCode::Delete);
    assert!(!project_values(&app).contains(&"/work/p02".to_string()));
    assert!(!app.scope_here, "switched to All Projects");
    assert!(!app.recent_projects.contains(&"/work/p02".to_string()));
    assert!(app
        .all_project_roots()
        .iter()
        .all(|(r, _, _, _)| r != "/work/p02"));
    let cfg = ertangle_daemon::config::Config::load_file(&app.global_config_path);
    assert_eq!(cfg.tui.projects, vec!["/keep"]);
    assert_eq!(cfg.tui.last_project, None);
    assert_eq!(cfg.tui.hidden_projects, vec!["/work/p02"]);

    // Typing `d` still filters instead of removing.
    key(&mut app, &mut w, KeyCode::Char('d'));
    assert_eq!(app.picker.as_ref().unwrap().filter, "d");

    // Explicitly reopening un-hides it.
    key(&mut app, &mut w, KeyCode::Esc);
    app.switch_to_project_root("/work/p02", "p02");
    assert!(app.hidden_projects.is_empty());
    let cfg = ertangle_daemon::config::Config::load_file(&app.global_config_path);
    assert!(cfg.tui.hidden_projects.is_empty());
}

#[test]
fn t147_startup_prompt_only_for_unknown_directory() {
    // Known project (has sessions): no prompt.
    let (mut app, _dir) = t147_app();
    app.startup_project_check = Some("/work/p01".into());
    app.check_startup_project(&[]);
    assert!(app.picker.is_none());
    assert!(app.startup_project_check.is_none());

    // Registered in [tui].projects: no prompt.
    let (mut app, _dir) = t147_app();
    app.startup_project_check = Some("/repo/registered".into());
    app.check_startup_project(&["/repo/registered".to_string()]);
    assert!(app.picker.is_none());

    // Explicit --project leaves the check unset: no prompt.
    let (mut app, _dir) = t147_app();
    app.startup_project_check = None;
    app.check_startup_project(&[]);
    assert!(app.picker.is_none());

    // Unknown system dir: prompt with warning, safer row preselected.
    let (mut app, _dir) = t147_app();
    app.startup_project_check = Some("/tmp".into());
    app.check_startup_project(&[]);
    let p = app.picker.as_ref().unwrap();
    assert!(matches!(
        p.stage,
        crate::menu::PickStage::ConfirmStartupProject {
            warn: true,
            others: 2,
            ..
        }
    ));
    assert_eq!(p.cursor, 1);
    assert!(p.items.iter().any(|(l, _)| l.contains("⚠")));
    let _ = render_size(&mut app, 120, 40);
}

#[test]
fn t147_startup_prompt_open_or_pick_another() {
    let (mut w, _rx) = pair_writer();

    // (a) Open current directory as a project.
    let (mut app, _dir) = t147_app();
    app.home_project = "/repo/newapp".into();
    app.scope_here = true;
    app.startup_project_check = Some("/repo/newapp".into());
    app.check_startup_project(&[]);
    let p = app.picker.as_ref().unwrap();
    assert!(matches!(
        p.stage,
        crate::menu::PickStage::ConfirmStartupProject { warn: false, .. }
    ));
    assert_eq!(p.cursor, 0, "plain repo: Enter opens it directly");
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert!(app.scope_here);
    assert_eq!(app.home_project, "/repo/newapp");
    let cfg = ertangle_daemon::config::Config::load_file(&app.global_config_path);
    assert_eq!(cfg.tui.projects, vec!["/repo/newapp"]);

    // (b) Choose another project: opens the project picker without the unknown dir.
    let (mut app, _dir) = t147_app();
    app.home_project = "/home/someone".into();
    app.scope_here = true;
    app.recent_projects = vec!["/home/someone".into()];
    app.startup_project_check = Some("/home/someone".into());
    app.check_startup_project(&[]);
    app.picker.as_mut().unwrap().cursor = 1;
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(!app.scope_here);
    assert!(matches!(
        app.picker.as_ref().map(|p| &p.stage),
        Some(crate::menu::PickStage::Project)
    ));
    assert!(!project_values(&app).contains(&"/home/someone".to_string()));
    let cfg = ertangle_daemon::config::Config::load_file(&app.global_config_path);
    assert!(
        cfg.tui.projects.is_empty(),
        "declining does not persist anything"
    );

    // Esc: All Projects, no picker.
    let (mut app, _dir) = t147_app();
    app.startup_project_check = Some("/".into());
    app.check_startup_project(&[]);
    key(&mut app, &mut w, KeyCode::Esc);
    assert!(app.picker.is_none());
    assert!(!app.scope_here);

    // No other projects: "choose another" falls back to All Projects.
    let mut app = test_app();
    app.state.sessions.clear();
    app.global_config_path = ertangle_test_support::temp_dir("t147-none").join("config.toml");
    app.startup_project_check = Some("/srv/x".into());
    app.check_startup_project(&[]);
    app.picker.as_mut().unwrap().cursor = 1;
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.picker.is_none());
    assert!(!app.scope_here);
}

#[test]
fn t147_home_or_system_dir_detection() {
    use crate::app::is_home_or_system_dir;
    let home = std::path::Path::new("/home/u");
    for d in ["/", "/etc", "/usr", "/tmp", "/var/", "/opt", "/home/u"] {
        assert!(is_home_or_system_dir(d, Some(home)), "{d}");
    }
    for d in ["/home/u/dev/app", "/tmp/x", "/srv/x"] {
        assert!(!is_home_or_system_dir(d, Some(home)), "{d}");
    }
}

#[test]
fn connect_failure_records_reason_and_retry_time() {
    let mut app = two_host_app();
    app.set_host_error(
        "remote_box",
        "connection refused",
        std::time::Duration::from_secs(15),
    );
    let h = &app.hosts["remote_box"];
    assert_eq!(h.last_error.as_deref(), Some("connection refused"));
    assert!(h.next_retry.is_some());
    app.set_host_status("remote_box", crate::hosts::HostStatus::Connected);
    assert!(app.hosts["remote_box"].next_retry.is_none());
}

/// Paired hosts as the daemon would report them for [`two_host_app`] (`remote_box` is dialable).
fn host_peers() -> Vec<ertangle_protocol::PeerInfo> {
    let peer = |host: &str, addr: Option<&str>, disabled| ertangle_protocol::PeerInfo {
        host: host.into(),
        addr: addr.map(str::to_string),
        disabled,
        ..Default::default()
    };
    vec![
        peer("laptop", None, false),
        peer("nas", Some("10.0.0.5:7420"), true),
        peer("remote_box", Some("10.0.0.2:7420"), false),
    ]
}

/// Opens `:hosts` on [`two_host_app`] and feeds it the daemon's answer.
fn open_hosts(app: &mut App, w: &mut HostRouter) {
    crate::commands::execute_command(app, w, "hosts").unwrap();
    assert_eq!(app.mode, Mode::Hosts);
    assert!(sent_xhost_ops(app).concat().contains("\"list\""));
    crate::host_panel::on_peers(app, host_peers());
}

#[test]
fn hosts_panel_queues_connect_disconnect_retry() {
    use crate::host_panel::HostRequest;
    use crate::hosts::HostControl;
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    open_hosts(&mut app, &mut w);
    let buf = render(&mut app);
    assert!(
        buf.contains("remote_box") && buf.contains("laptop"),
        "{buf}"
    );
    assert!(buf.contains("10.0.0.5:7420"), "{buf}");

    // `laptop` has no TUI connection: nothing is queued.
    key(&mut app, &mut w, KeyCode::Char('d'));
    assert!(app.host_requests.is_empty());
    // Rows are ordered by name: laptop, nas, remote_box.
    key(&mut app, &mut w, KeyCode::Char('j'));
    key(&mut app, &mut w, KeyCode::Char('j'));
    key(&mut app, &mut w, KeyCode::Char('d'));
    key(&mut app, &mut w, KeyCode::Char('r'));
    key(&mut app, &mut w, KeyCode::Char('c'));
    let ctl = |c| HostRequest::Control {
        host: "remote_box".into(),
        ctl: c,
    };
    assert_eq!(
        app.host_requests,
        vec![
            ctl(HostControl::Disconnect),
            ctl(HostControl::Retry),
            ctl(HostControl::Connect)
        ]
    );
    key(&mut app, &mut w, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.hosts_panel.is_none());
}

#[test]
fn hosts_panel_mouse_wheel_click_and_outside_close() {
    use crate::app::Mode;
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    open_hosts(&mut app, &mut w);
    render(&mut app);
    let (area, rows) = {
        let p = app.hosts_panel.as_ref().unwrap();
        (p.area, p.host_rows.clone())
    };
    assert_eq!(rows.len(), 3, "each host has a recorded row");
    // Click on the second host row selects it.
    let ev = click_at(area.x + 4, rows[1]);
    crate::mouse::handle_mouse(&mut app, &mut w, ev).unwrap();
    assert_eq!(app.hosts_panel.as_ref().unwrap().cursor, 1);
    assert_eq!(app.mode, Mode::Hosts);
    // Wheel up moves back.
    let wheel = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: area.x + 4,
        row: rows[0],
        modifiers: KeyModifiers::NONE,
    };
    crate::mouse::handle_mouse(&mut app, &mut w, wheel).unwrap();
    assert_eq!(app.hosts_panel.as_ref().unwrap().cursor, 0);
    // Click outside closes the panel.
    crate::mouse::handle_mouse(&mut app, &mut w, click_at(0, 0)).unwrap();
    assert!(app.hosts_panel.is_none());
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn hosts_pair_command_validates_and_starts_pairing() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    for bad in ["hosts pair box noport", "hosts pair local 10.0.0.9:7420"] {
        crate::commands::execute_command(&mut app, &mut w, bad).unwrap();
        assert!(app.xhost.begin.is_none(), "{bad}");
    }
    crate::commands::execute_command(&mut app, &mut w, "hosts pair box 10.0.0.9:7420").unwrap();
    assert_eq!(
        app.xhost.begin,
        Some(("box".into(), "10.0.0.9:7420".into()))
    );
    assert!(
        app.host_requests.is_empty(),
        "nothing connects before pairing"
    );
}

#[test]
fn hosts_panel_pair_form_accepts_paste_and_validates() {
    use crate::input::handle_paste;
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    open_hosts(&mut app, &mut w);
    // Paste outside the form is ignored (no hidden input-box writes).
    handle_paste(&mut app, "ignored");
    assert!(app.input.is_empty());
    key(&mut app, &mut w, KeyCode::Char('a'));
    handle_paste(&mut app, "  remote_box\n");
    key(&mut app, &mut w, KeyCode::Tab);
    handle_paste(&mut app, "100.64.0.9:7420\r\n");
    let form = app
        .hosts_panel
        .as_ref()
        .and_then(|p| p.form.clone())
        .unwrap();
    assert_eq!(
        (form.name.as_str(), form.addr.as_str()),
        ("remote_box", "100.64.0.9:7420")
    );
    assert!(app.input.is_empty());

    // A name that already exists is refused and the form stays open.
    key(&mut app, &mut w, KeyCode::Enter);
    assert!(app.xhost.begin.is_none());
    assert!(app.hosts_panel.as_ref().is_some_and(|p| p.form.is_some()));

    key(&mut app, &mut w, KeyCode::BackTab);
    for _ in 0.."remote_box".len() {
        key(&mut app, &mut w, KeyCode::Backspace);
    }
    for c in "gpu".chars() {
        key(&mut app, &mut w, KeyCode::Char(c));
    }
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(
        app.xhost.begin,
        Some(("gpu".into(), "100.64.0.9:7420".into()))
    );
    assert!(
        app.hosts_panel.is_none(),
        "the panel closes once pairing starts"
    );
}

#[test]
fn hosts_panel_disables_enables_and_forgets_through_the_daemon() {
    use crate::host_panel::HostRequest;
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    open_hosts(&mut app, &mut w);

    // `laptop` (reverse only) is enabled: `v` disables it at the daemon.
    key(&mut app, &mut w, KeyCode::Char('v'));
    let ops = sent_xhost_ops(&mut app).concat();
    assert!(ops.contains("disable") && ops.contains("laptop"), "{ops}");
    assert!(app.host_requests.is_empty(), "it has no TUI connection");

    // Disabling a connected host also drops its TUI connection.
    key(&mut app, &mut w, KeyCode::Char('j'));
    key(&mut app, &mut w, KeyCode::Char('j'));
    key(&mut app, &mut w, KeyCode::Char('v'));
    assert!(sent_xhost_ops(&mut app).concat().contains("remote_box"));
    assert_eq!(
        app.host_requests,
        vec![HostRequest::Remove {
            name: "remote_box".into()
        }]
    );
    app.host_requests.clear();

    // Forgetting needs a confirmation; `Esc` only cancels it.
    key(&mut app, &mut w, KeyCode::Char('x'));
    key(&mut app, &mut w, KeyCode::Esc);
    assert!(sent_xhost_ops(&mut app).is_empty());
    assert_eq!(app.mode, Mode::Hosts);
    key(&mut app, &mut w, KeyCode::Char('x'));
    key(&mut app, &mut w, KeyCode::Char('y'));
    let ops = sent_xhost_ops(&mut app).concat();
    assert!(
        ops.contains("forget") && ops.contains("remote_box"),
        "{ops}"
    );
}

#[test]
fn hosts_panel_rename_prefills_the_command() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    open_hosts(&mut app, &mut w);
    key(&mut app, &mut w, KeyCode::Char('n'));
    assert_eq!(app.mode, Mode::Command);
    assert_eq!(app.input, "hosts rename laptop ");
}

#[test]
fn hosts_panel_devices_tab_lists_only_web_devices() {
    let mut app = test_app();
    let press = |app: &mut App, code| {
        crate::host_panel::handle_key(app, KeyEvent::new(code, KeyModifiers::NONE))
    };
    crate::host_panel::open(&mut app);
    let mut peers = host_peers();
    peers.push(ertangle_protocol::PeerInfo {
        host: "web:1".into(),
        source: Some(ertangle_protocol::WEB_DEVICE_SOURCE.into()),
        name: Some("phone".into()),
        ..Default::default()
    });
    crate::host_panel::on_peers(&mut app, peers);
    assert_eq!(app.hosts_panel.as_ref().unwrap().visible().len(), 3);
    press(&mut app, KeyCode::Tab);
    let panel = app.hosts_panel.as_ref().unwrap();
    assert!(panel.devices);
    assert_eq!(panel.visible().len(), 1);
    // Pairing, rename and connect keys belong to the hosts tab.
    press(&mut app, KeyCode::Char('a'));
    assert!(app.hosts_panel.as_ref().is_some_and(|p| p.form.is_none()));
    press(&mut app, KeyCode::Char('v'));
    let ops = sent_xhost_ops(&mut app).concat();
    assert!(ops.contains("disable") && ops.contains("web:1"), "{ops}");
    press(&mut app, KeyCode::Tab);
    assert!(app.hosts_panel.as_ref().is_some_and(|p| !p.devices));
}

#[test]
fn multi_host_pending_banner_badge_and_status_prefix() {
    let mut app = two_host_app();
    // Both sessions idle initially -> no waiting prefix.
    app.hosts
        .get_mut("local")
        .unwrap()
        .state
        .sessions
        .get_mut("ses_local_1")
        .unwrap()
        .status = SessionStatus::Idle;
    app.state = app.hosts["local"].state.clone();
    app.hosts
        .get_mut("remote_box")
        .unwrap()
        .state
        .sessions
        .get_mut("ses_remote_1")
        .unwrap()
        .status = SessionStatus::Idle;
    assert_eq!(crate::status_prefix(&app), "");

    // Add a pending permission and a pending question on remote_box.
    {
        let remote = app.hosts.get_mut("remote_box").unwrap();
        remote.state.pending_permissions.insert(
            "r_remote".into(),
            ertangle_core::PermissionRequest {
                req: "r_remote".into(),
                session: "ses_remote_1".into(),
                title: "Bash".into(),
                detail: "ls -la".into(),
                risks: Vec::new(),
                note: None,
                once_only: false,
            },
        );
        remote
            .state
            .pending_questions
            .insert("q_remote".into(), question_for("ses_remote_1", "q_remote"));
    }

    assert_eq!(
        app.all_pending_sessions(),
        vec![("remote_box".to_string(), "ses_remote_1".to_string())]
    );
    assert_eq!(crate::status_prefix(&app), "◆ ");

    let buf = render(&mut app);
    assert!(
        buf.contains("[remote_box] remote_api"),
        "top banner should prefix [remote_box]: {buf}"
    );
}

#[test]
fn w_cycles_across_hosts_and_clears_filter() {
    let mut app = two_host_app();
    // Add pending permission on local and pending question on collapsed, filtered remote_box.
    app.state.pending_permissions.insert(
        "r_local".into(),
        ertangle_core::PermissionRequest {
            req: "r_local".into(),
            session: "ses_local_1".into(),
            title: "Bash".into(),
            detail: "pwd".into(),
            risks: Vec::new(),
            note: None,
            once_only: false,
        },
    );
    app.hosts
        .get_mut("local")
        .unwrap()
        .state
        .pending_permissions = app.state.pending_permissions.clone();
    app.hosts
        .get_mut("remote_box")
        .unwrap()
        .state
        .pending_questions
        .insert("q_remote".into(), question_for("ses_remote_1", "q_remote"));
    app.host_filter = Some("local".into());
    app.selected = 0;

    // First `w` from local's pending session jumps to remote_box, expanding it and clearing filter.
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('w'));
    assert_eq!(app.active_host, "remote_box");
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.host_filter, None);
    assert!(app.picker.is_some(), "question picker should auto-open");

    // Dismiss picker with Esc and press `w` again to cycle back to local.
    key(&mut app, &mut w, KeyCode::Esc);
    assert_eq!(app.mode, Mode::Normal);
    key(&mut app, &mut w, KeyCode::Char('w'));
    assert_eq!(app.active_host, "local");
    assert_eq!(app.selected_id().as_deref(), Some("ses_local_1"));
}

#[test]
fn t149_picker_lists_and_selects_remote_project_and_guards_local_browse() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();

    crate::menu::start_project_picker(&mut app);
    let picker = app.picker.as_ref().unwrap();
    assert!(
        picker
            .items
            .iter()
            .any(|(label, val)| val == "__logical__:proj" && label.contains("@remote_box")),
        "picker items: {:?}",
        picker.items
    );

    // Select the logical project in the picker: updates project_scope without hijacking active_host.
    let idx = picker
        .items
        .iter()
        .position(|(_, val)| val == "__logical__:proj")
        .unwrap();
    app.picker.as_mut().unwrap().cursor = idx;
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.project_scope.as_deref(), Some("proj"));
    assert_eq!(app.active_host, "remote_box");
    let (_, text) = render_size(&mut app, 160, 40);
    assert!(text.contains("proj"), "{text}");
    assert!(!text.contains("他案"), "{text}");

    // Local-only browse/open guards when active host is remote.
    crate::commands::execute_command(&mut app, &mut w, "project browse").unwrap();
    assert!(app.status.contains("本機"), "status: {}", app.status);
    assert!(app.picker.is_none());

    crate::commands::execute_command(&mut app, &mut w, "project open /tmp/other").unwrap();
    assert!(app.status.contains("本機"), "status: {}", app.status);

    crate::menu::start_project_picker(&mut app);
    crate::input::handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('b'), crossterm::event::KeyModifiers::CONTROL),
    )
    .unwrap();
    assert!(app.status.contains("本機"), "status: {}", app.status);

    // Selecting All Projects clears project_scope.
    app.picker.as_mut().unwrap().cursor = 0;
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.project_scope, None);
    assert!(!app.scope_here);
}

#[test]
fn spawn_backtab_cycles_permission_and_ctrl_e_moves_cursor_to_eol() {
    use ertangle_core::PermissionPolicy;

    let mut app = test_app();
    let mut w = crate::hosts::HostRouter::new();
    app.mode = Mode::Spawn;
    app.spawn_target = Some((ertangle_core::AgentKind::ClaudeCode, None));
    app.input = "hello".into();
    app.input_cursor = 0;
    assert_eq!(app.spawn_permission, None);

    // BackTab cycles None -> Ask -> Auto -> Bypass -> None.
    key(&mut app, &mut w, KeyCode::BackTab);
    assert_eq!(app.spawn_permission, Some(PermissionPolicy::Ask));
    assert!(
        app.status.contains("ask") && (app.status.contains("權限") || app.status.contains("perm")),
        "status should show permission: {}",
        app.status
    );

    key(&mut app, &mut w, KeyCode::BackTab);
    assert_eq!(app.spawn_permission, Some(PermissionPolicy::Auto));

    key(&mut app, &mut w, KeyCode::BackTab);
    assert_eq!(app.spawn_permission, Some(PermissionPolicy::Bypass));

    // BackTab resets spawn_bypass_armed.
    app.spawn_bypass_armed = true;
    key(&mut app, &mut w, KeyCode::BackTab);
    assert_eq!(app.spawn_permission, None);
    assert!(!app.spawn_bypass_armed);

    // Ctrl-E no longer changes spawn_permission; it moves cursor to end-of-line.
    crate::input::handle_key(
        &mut app,
        &mut w,
        crossterm::event::KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
    )
    .expect("handle_key");
    assert_eq!(app.spawn_permission, None);
    assert_eq!(app.input_cursor, 5);
}

#[test]
fn t158_resolve_logical_project_is_the_directory_basename() {
    // The same project on different hosts groups together by name.
    assert_eq!(crate::app::resolve_logical_project("/work/foo"), "foo");
    assert_eq!(crate::app::resolve_logical_project("/srv/foo"), "foo");
    assert_eq!(crate::app::resolve_logical_project(""), "");
}

#[test]
fn t158_scope_mode_flat_grouped_and_cursor_never_hijacks_scope_box() {
    use crate::app::SidebarRow;
    let mut app = two_host_app();
    // Local /work/common and remote /remote/common are the same logical project "common",
    // plus an unrelated remote session in /remote/other.
    for (host, sid, root) in [
        ("local", "ses_local_1", "/work/common"),
        ("remote_box", "ses_remote_1", "/remote/common"),
    ] {
        if let Some(sess) = app
            .hosts
            .get_mut(host)
            .and_then(|h| h.state.sessions.get_mut(sid))
        {
            sess.cwd = root.into();
            sess.repo_root = Some(root.into());
        }
    }
    app.state = app.hosts["local"].state.clone();
    app.project_scope = Some("common".to_string());
    app.scope_here = true;

    let mut s_other = app.hosts["remote_box"].state.sessions["ses_remote_1"].clone();
    s_other.id = "ses_remote_other".into();
    s_other.label = "other_task".into();
    s_other.cwd = "/remote/other".into();
    s_other.repo_root = Some("/remote/other".into());
    app.hosts
        .get_mut("remote_box")
        .unwrap()
        .state
        .sessions
        .insert("ses_remote_other".into(), s_other);

    // Offline host must be omitted from Scope mode sidebar.
    let mut off_host = crate::app::HostData::new("gpu_off");
    off_host.status = crate::hosts::HostStatus::Disconnected;
    app.hosts.insert("gpu_off".into(), off_host);

    // Scoped to "common": flat list of 2 matching sessions (no duplicate project header, no unrelated remote).
    let vis = app.visible_sessions();
    assert_eq!(
        vis,
        vec![
            ("local".to_string(), "ses_local_1".into()),
            ("remote_box".to_string(), "ses_remote_1".into()),
        ]
    );
    assert_eq!(
        app.sidebar_rows(),
        vec![SidebarRow::Session(0), SidebarRow::Session(1)]
    );

    // Move cursor onto remote session: active_host switches, but the strip keeps "common" current.
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('j'));
    assert_eq!(app.active_host, "remote_box");
    let (_, text) = render_size(&mut app, 140, 40);
    assert!(text.contains("2 common "), "{text}");
    assert!(crate::strip::entries(&app)
        .iter()
        .any(|e| e.name == "common" && e.current));
    assert!(text.contains("@remote_box"), "{text}");
    assert!(!text.contains("◌ gpu_off ("), "{text}");
    assert!(!text.contains("other_task"), "{text}");

    // Toggle to All Projects (`P`): groups by logical project across hosts, includes ended flat at bottom.
    let mut ended = app.hosts["remote_box"].state.sessions["ses_remote_1"].clone();
    ended.id = "ses_remote_ended".into();
    ended.label = "remote_done".into();
    ended.status = SessionStatus::Exited;
    app.hosts
        .get_mut("remote_box")
        .unwrap()
        .state
        .sessions
        .insert("ses_remote_ended".into(), ended);

    key(&mut app, &mut w, KeyCode::Char('P'));
    assert_eq!(app.project_scope, None);
    assert_eq!(
        app.sidebar_rows(),
        vec![
            SidebarRow::LogicalProject("common".into()),
            SidebarRow::Session(0),
            SidebarRow::Session(1),
            SidebarRow::LogicalProject("other".into()),
            SidebarRow::Session(2),
            SidebarRow::Blank,
            SidebarRow::EndedFold,
        ]
    );
    app.show_ended = true;
    let (_, text_all) = render_size(&mut app, 140, 70);
    assert!(text_all.contains("▾ ■ common (2)"), "{text_all}");
    assert!(text_all.contains("▾ ■ other (1)"), "{text_all}");
    // The ended row may be truncated to the column width.
    assert!(text_all.contains("remote_d"), "{text_all}");
}

#[test]
fn header_names_only_hosts_that_are_not_connected() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    let (term, _) = render_size(&mut app, 140, 29);
    assert_eq!(row_text(&term, 1).trim(), "", "all is well");
    assert_eq!(app.hosts_area, Rect::default());

    let mut data = app.hosts.remove("remote_box").unwrap();
    data.status = crate::hosts::HostStatus::Reconnecting("refused".into());
    app.hosts.insert("MacBook.local".into(), data);
    let (term, _) = render_size(&mut app, 140, 29);
    let row = row_text(&term, 1).replace(' ', "");
    assert_eq!(row, "◌MacBook未連線");
    // At the right edge, clear of the session list and the title below.
    assert_eq!(app.hosts_area.right(), 139);
    let x = app.hosts_area.x;
    handle_mouse(&mut app, &mut w, click_at(x, 1)).unwrap();
    assert_eq!(app.mode, Mode::Hosts);
}

#[test]
fn a_click_on_the_host_filter_clears_it() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();
    app.host_filter = Some("remote_box".into());
    let (term, _) = render_size(&mut app, 140, 29);
    let (rect, _) = app.header_host_areas.first().unwrap().clone();
    let shown: String = (rect.x..rect.right())
        .map(|x| term.backend().buffer()[(x, rect.y)].symbol())
        .collect();
    assert_eq!(shown, " @remote_box");
    handle_mouse(&mut app, &mut w, click_at(rect.x + 1, rect.y)).unwrap();
    assert_eq!(app.host_filter, None);
}

#[test]
fn t158_logical_project_picker_and_spawn_target_resolution() {
    let mut app = two_host_app();
    let (mut w, _peer) = pair_writer();

    // "shared" lives at /work/shared locally and /srv/shared on remote_box.
    add_session_at(&mut app, "local", "ses_shared_loc", "/work/shared", 300);
    add_session_at(&mut app, "remote_box", "ses_shared_rem", "/srv/shared", 300);
    app.state = app.hosts["local"].state.clone();

    // Filter to local, then pick remote-only "proj" via `p` -> clears incompatible host_filter.
    app.host_filter = Some("local".to_string());
    crate::menu::start_project_picker(&mut app);
    let idx = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .position(|(_, v)| v == "__logical__:proj")
        .unwrap();
    app.picker.as_mut().unwrap().cursor = idx;
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.project_scope.as_deref(), Some("proj"));
    assert_eq!(app.host_filter, None);

    // Spawn target resolution in Scope mode:
    // 1) host_filter = Some("remote_box") + project_scope = Some("shared") -> ("remote_box", Some("/srv/shared"))
    app.project_scope = Some("shared".to_string());
    app.host_filter = Some("remote_box".to_string());
    assert_eq!(
        app.resolve_spawn_target(),
        ("remote_box".to_string(), Some("/srv/shared".to_string()))
    );

    // 2) host_filter = None, no selected session in "shared" -> defaults to "local" with "/work/shared"
    app.host_filter = None;
    assert_eq!(
        app.resolve_spawn_target(),
        ("local".to_string(), Some("/work/shared".to_string()))
    );
}

#[test]
fn help_underline_and_key_column_use_theme_accent() {
    let mut app = sample_app(&["x"]);
    let theme = crate::theme::Theme::builtin("amber").expect("amber preset");
    assert_eq!(theme.accent, Color::Rgb(234, 154, 102));
    app.theme = theme.clone();
    app.theme_name = "amber".to_string();
    crate::help::open_help(&mut app);
    help_key(&mut app, KeyCode::Tab);
    assert_eq!(
        app.help_tab, 1,
        "tab 1 is active so its underline is checked"
    );
    let (term, _text) = render_size(&mut app, 120, 40);
    let (rect, _) = app
        .help_tab_areas
        .iter()
        .find(|(_, i)| *i == 1)
        .copied()
        .expect("help tab rect");
    let buf = term.backend().buffer();
    let underline_y = rect.y + 1;
    for x in rect.x..rect.x + rect.width {
        assert_eq!(
            buf[(x, underline_y)].fg,
            theme.accent,
            "underline cell {x} uses theme.accent"
        );
    }
    // Left key column is painted with the same accent (and bold).
    let key_y = (0..buf.area.height)
        .find(|&y| row_text(&term, y).contains("Ctrl-K"))
        .expect("a key row");
    let row = row_text(&term, key_y);
    let key_x = row.find("Ctrl-K").expect("key x") as u16;
    assert_eq!(buf[(key_x, key_y)].fg, theme.accent);
    assert!(buf[(key_x, key_y)].modifier.contains(Modifier::BOLD));
}

#[test]
fn theme_command_switches_and_rejects_unknown_names() {
    let mut app = sample_app(&["x"]);
    let (mut w, _peer) = pair_writer();
    app.theme = crate::theme::Theme::builtin("amber").expect("amber");
    app.theme_name = "amber".into();

    crate::commands::execute_command(&mut app, &mut w, "theme light").unwrap();
    assert_eq!(app.theme_name, "light");
    assert_eq!(
        app.theme.bg,
        crate::theme::Theme::builtin("light").unwrap().bg
    );
    assert_ne!(app.theme.bg, Color::Reset);

    crate::commands::execute_command(&mut app, &mut w, "theme not-a-theme").unwrap();
    assert_eq!(
        app.theme_name, "light",
        "unknown theme must not change current"
    );
    assert!(app.status.contains("未知的主題"), "{}", app.status);

    crate::commands::execute_command(&mut app, &mut w, "theme").unwrap();
    assert!(app.status.contains("目前主題：light"), "{}", app.status);
    assert!(app.status.contains("amber"), "{}", app.status);
}

#[test]
fn light_theme_paints_an_explicit_background() {
    let assert_explicit_colors = |buf: &ratatui::buffer::Buffer, w: usize, ctx: &str| {
        let mut bad_bg = Vec::new();
        let mut bad_fg = Vec::new();
        for (i, cell) in buf.content.iter().enumerate() {
            let x = i % w;
            // TestBackend leaves trailing continuation cells of 2-column CJK glyphs at Reset.
            let is_wide_tail = x > 0
                && buf
                    .content
                    .get(i - 1)
                    .is_some_and(|prev| UnicodeWidthStr::width(prev.symbol()) > 1);
            if is_wide_tail {
                continue;
            }
            if cell.bg == Color::Reset && bad_bg.len() < 5 {
                bad_bg.push((x, i / w, cell.symbol(), cell.fg, cell.bg));
            }
            if cell.fg == Color::Reset && bad_fg.len() < 5 {
                bad_fg.push((x, i / w, cell.symbol(), cell.fg, cell.bg));
            }
        }
        assert!(bad_bg.is_empty(), "{ctx}: Reset bg cells: {bad_bg:?}");
        assert!(bad_fg.is_empty(), "{ctx}: Reset fg cells: {bad_fg:?}");
    };

    let mut app = sample_app(&["hello"]);
    let light = crate::theme::Theme::builtin("light").expect("light preset");
    app.theme = light.clone();
    assert_ne!(light.bg, Color::Reset);

    let (term, _) = render_size(&mut app, 100, 30);
    assert_explicit_colors(term.backend().buffer(), 100, "main view");

    // Overlays using clear_overlay must also keep explicit bg/fg under light theme.
    crate::help::open_help(&mut app);
    let (term, _) = render_size(&mut app, 100, 30);
    assert_explicit_colors(term.backend().buffer(), 100, "help overlay");
}

#[test]
fn settings_theme_previews_reverts_and_persists() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let dir = ertangle_test_support::temp_dir("ertangle-theme-settings");
    let cfg_path = dir.join("ertangle").join("config.toml");
    std::fs::create_dir_all(cfg_path.parent().expect("config dir")).unwrap();
    std::fs::write(&cfg_path, "[tui]\ntheme = \"amber\"\n").unwrap();

    let mut app = test_app();
    app.global_config_path = cfg_path.clone();
    app.theme = crate::theme::Theme::builtin("amber").expect("amber");
    app.theme_name = "amber".into();
    crate::settings::open(&mut app);
    let theme_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::Theme)
        .expect("Theme item");
    app.settings.as_mut().unwrap().cursor = theme_idx;
    assert!(
        !crate::settings::Item::Theme.is_project_overridable(),
        "theme is global-only"
    );
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);

    // Enter opens the picker at the current theme; Down previews the next one live.
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    assert!(app.settings.as_ref().unwrap().sub.is_some());
    crate::settings::handle_key(&mut app, None, key(KeyCode::Down));
    assert_eq!(
        app.theme_name, "monochrome",
        "live preview follows the cursor"
    );

    // Esc restores the theme that was active when the panel opened.
    crate::settings::handle_key(&mut app, None, key(KeyCode::Esc));
    assert!(app.settings.as_ref().unwrap().sub.is_none());
    assert_eq!(app.theme_name, "amber");
    assert_eq!(
        app.theme.accent,
        crate::theme::Theme::builtin("amber").unwrap().accent
    );

    // Enter again, pick the next theme and commit it with Enter.
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    crate::settings::handle_key(&mut app, None, key(KeyCode::Down));
    crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
    let saved = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(saved.tui.theme.as_deref(), Some("monochrome"));
    assert_eq!(app.theme_name, "monochrome");
}

#[test]
fn settings_theme_preview_is_dropped_on_navigation_and_blocked_in_project_scope() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let dir = ertangle_test_support::temp_dir("ertangle-theme-revert");
    let cfg_path = dir.join("config.toml");

    let mut app = test_app();
    app.global_config_path = cfg_path.clone();
    app.theme = crate::theme::Theme::builtin("mint").expect("mint");
    app.theme_name = "mint".into();
    crate::settings::open(&mut app);
    let theme_idx = crate::settings::ITEMS
        .iter()
        .position(|i| *i == crate::settings::Item::Theme)
        .expect("Theme item");
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);

    for leave in [
        KeyCode::Down,
        KeyCode::Tab,
        KeyCode::Char('s'),
        KeyCode::Esc,
    ] {
        crate::settings::open(&mut app);
        app.settings.as_mut().unwrap().cursor = theme_idx;
        crate::settings::handle_key(&mut app, None, key(KeyCode::Right));
        assert_eq!(app.theme_name, "amber", "{leave:?}");
        crate::settings::handle_key(&mut app, None, key(leave));
        assert_eq!(app.theme_name, "mint", "{leave:?}");
    }

    crate::settings::open(&mut app);
    app.settings.as_mut().unwrap().cursor = theme_idx;
    crate::settings::handle_key(&mut app, None, key(KeyCode::Char('s')));
    for code in [KeyCode::Right, KeyCode::Enter] {
        crate::settings::handle_key(&mut app, None, key(code));
        assert_eq!(app.theme_name, "mint", "{code:?}");
        assert!(app.settings.as_ref().unwrap().sub.is_none(), "{code:?}");
    }
    assert!(!cfg_path.exists(), "previews never write config");
}

#[test]
fn set_theme_creates_missing_config_and_rejects_unloadable_names() {
    let dir = ertangle_test_support::temp_dir("ertangle-theme-set");
    let cfg_path = dir.join("nested").join("config.toml");
    let mut app = test_app();
    app.global_config_path = cfg_path.clone();
    let before = app.theme_name.clone();

    assert!(!app.set_theme("no-such-theme"));
    assert!(!cfg_path.exists());
    assert_eq!(app.theme_name, before);

    assert!(app.set_theme("light"));
    let saved = ertangle_daemon::config::Config::load_file(&cfg_path);
    assert_eq!(saved.tui.theme.as_deref(), Some("light"));
}

fn make_scoped_session(
    id: &str,
    label: &str,
    root: &str,
    status: SessionStatus,
    native_id: Option<&str>,
    created_ms: u64,
) -> Session {
    let mut s = make_test_session(id);
    s.label = label.into();
    s.cwd = root.into();
    s.repo_root = Some(root.into());
    s.status = status;
    s.native_id = native_id.map(str::to_string);
    s.created_ms = created_ms;
    s
}

#[test]
fn pending_select_resolves_from_non_active_host_and_switches_active_host() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.project_scope = None;
    app.scope_here = true;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let s_local = make_scoped_session(
        "ses_local_1",
        "local-w",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        10,
    );
    local_data
        .state
        .sessions
        .insert(s_local.id.clone(), s_local);

    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");
    assert_eq!(app.active_host(), "remote_box");
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));

    // Spawned session is on non-active "local" host; pending_select waits for SessionStarted.
    app.select_or_pend("ses_new_local");
    assert_eq!(app.pending_select.as_deref(), Some("ses_new_local"));

    let new_session = make_scoped_session(
        "ses_new_local",
        "new-local",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        30,
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 30,
                event: ertangle_core::Event::SessionStarted {
                    session: new_session,
                },
            }),
        },
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 2,
                ts: 31,
                event: ertangle_core::Event::UserPrompt {
                    session: "ses_new_local".into(),
                    text: "hello from local spawn".into(),
                    from: None,
                    pending: false,
                    sent_ms: None,
                    shell: false,
                },
            }),
        },
    );

    assert_eq!(app.pending_select, None);
    assert_eq!(app.selected_id().as_deref(), Some("ses_new_local"));
    assert_eq!(app.active_host(), "local");
    let rendered = render(&mut app);
    assert!(
        rendered.contains("hello from local spawn"),
        "transcript should reflect switched active host: {rendered}"
    );
}

#[test]
fn pending_select_unfolds_collapsed_groups_on_arrival() {
    // 1. Multi-host Scope mode (one project) pending select.
    let mut app = test_app();
    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        10,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);
    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("local");

    app.select_or_pend("ses_new_remote");
    assert_eq!(app.pending_select.as_deref(), Some("ses_new_remote"));

    let new_remote = make_scoped_session(
        "ses_new_remote",
        "new-remote",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    app.apply_host_frame(
        "remote_box",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 20,
                event: ertangle_core::Event::SessionStarted {
                    session: new_remote,
                },
            }),
        },
    );

    assert_eq!(app.pending_select, None);
    assert_eq!(app.selected_id().as_deref(), Some("ses_new_remote"));
    assert_eq!(app.active_host(), "remote_box");

    // 2. Multi-host Scope mode (All projects) with collapsed_logical_projects.
    app.scope_here = false;
    app.collapsed_logical_projects.insert("beta".into());
    app.select_or_pend("ses_new_beta");
    let new_beta = make_scoped_session(
        "ses_new_beta",
        "new-beta",
        "/work/beta",
        SessionStatus::Idle,
        None,
        30,
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 30,
                event: ertangle_core::Event::SessionStarted { session: new_beta },
            }),
        },
    );
    assert_eq!(app.pending_select, None);
    assert!(!app.collapsed_logical_projects.contains("beta"));
    assert_eq!(app.selected_id().as_deref(), Some("ses_new_beta"));
    assert_eq!(app.active_host(), "local");
}

#[test]
fn resume_picker_here_respects_logical_project_switch_and_all_shows_host() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.project_scope = None;
    app.scope_here = true;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    local_data.state.sessions.insert(
        "ses_old_alpha".into(),
        make_scoped_session(
            "ses_old_alpha",
            "alpha-ended",
            "/work/alpha",
            SessionStatus::Exited,
            Some("n_alpha"),
            10,
        ),
    );
    local_data.state.sessions.insert(
        "ses_local_beta".into(),
        make_scoped_session(
            "ses_local_beta",
            "beta-local",
            "/work/beta",
            SessionStatus::Exited,
            Some("n_beta_l"),
            20,
        ),
    );

    let mut gpu_data = crate::app::HostData::new("gpu");
    gpu_data.status = crate::hosts::HostStatus::Connected;
    gpu_data.state.sessions.insert(
        "ses_gpu_beta".into(),
        make_scoped_session(
            "ses_gpu_beta",
            "beta-gpu",
            "/srv/beta",
            SessionStatus::Exited,
            Some("n_beta_g"),
            30,
        ),
    );

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("gpu".into(), gpu_data);
    app.switch_active_host("local");

    // Switch logical project to "beta" (home_project remains "/work/alpha").
    app.switch_to_logical_project("beta");
    crate::menu::start_resume_picker(&mut app);
    let picker = app.picker.as_ref().expect("resume picker opened");
    assert_eq!(picker.resume_scope, crate::menu::ResumeScope::Here);

    let here_ids: Vec<&str> = picker.items.iter().map(|(_, id)| id.as_str()).collect();
    assert!(
        !here_ids.contains(&"ses_old_alpha"),
        "Here should exclude old home_project after switching logical project: {here_ids:?}"
    );
    assert!(
        here_ids.contains(&"ses_local_beta") && here_ids.contains(&"ses_gpu_beta"),
        "Here should include same logical project across hosts: {here_ids:?}"
    );
    let here_label = |id: &str| {
        picker
            .items
            .iter()
            .find(|(_, item_id)| item_id == id)
            .map(|(label, _)| label.clone())
            .expect("here row")
    };
    let gpu_here = here_label("ses_gpu_beta");
    assert!(
        gpu_here.starts_with("[@gpu] "),
        "Here label should flag remote host: {gpu_here}"
    );
    let local_here = here_label("ses_local_beta");
    assert!(
        !local_here.starts_with('['),
        "Here label should not tag local sessions: {local_here}"
    );

    // All-scope labels include logical project name + @host in multi-host mode.
    let all_items = crate::menu::rebuild_resume_items(&app, crate::menu::ResumeScope::All);
    let gpu_row = all_items
        .iter()
        .find(|(_, id)| id == "ses_gpu_beta")
        .expect("gpu beta row");
    assert!(
        gpu_row.0.starts_with("[beta@gpu] "),
        "All label should prefix [logical@host]: {}",
        gpu_row.0
    );
    let alpha_row = all_items
        .iter()
        .find(|(_, id)| id == "ses_old_alpha")
        .expect("local alpha row");
    assert!(
        alpha_row.0.starts_with("[alpha@local] "),
        "All label should prefix [logical@local]: {}",
        alpha_row.0
    );
}

#[test]
fn pending_spawn_focuses_new_session_and_switches_active_host() {
    let (local_w, _local_r) = std::os::unix::net::UnixStream::pair().unwrap();
    let (remote_w, _remote_r) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut router = crate::hosts::HostRouter::single(ertangle_daemon::ConnStream::Unix(local_w));
    router.set_writer("remote_box", ertangle_daemon::ConnStream::Unix(remote_w));

    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.project_scope = None;
    app.scope_here = true;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");
    router.update_from_app(&app);
    assert_eq!(app.active_host(), "remote_box");
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));

    crate::commands::submit_spawn(
        &mut app,
        &mut router,
        "claude --host local hello from local spawn",
    )
    .unwrap();
    let pending = app.pending_spawn.as_ref().expect("pending_spawn set");
    assert_eq!(pending.host, "local");
    assert_eq!(pending.kind, Some(AgentKind::ClaudeCode));

    let mut new_session = make_scoped_session(
        "ses_new_local",
        "new-local",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        30,
    );
    new_session.kind = AgentKind::ClaudeCode;
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 30,
                event: ertangle_core::Event::SessionStarted {
                    session: new_session,
                },
            }),
        },
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 2,
                ts: 31,
                event: ertangle_core::Event::UserPrompt {
                    session: "ses_new_local".into(),
                    text: "hello from local spawn".into(),
                    from: None,
                    pending: false,
                    sent_ms: None,
                    shell: false,
                },
            }),
        },
    );

    assert!(app.pending_spawn.is_none());
    assert_eq!(app.pending_select, None);
    assert_eq!(app.selected_id().as_deref(), Some("ses_new_local"));
    assert_eq!(app.active_host(), "local");
    let rendered = render(&mut app);
    assert!(
        rendered.contains("hello from local spawn"),
        "transcript should reflect switched active host: {rendered}"
    );
}

#[test]
fn non_active_host_session_started_without_pending_spawn_preserves_selection() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.project_scope = None;
    app.scope_here = false;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");
    assert_eq!(app.selected, 0);
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");
    assert!(app.pending_spawn.is_none());

    // Unrelated session starts on "local" (which sorts before "remote_box").
    let other_local = make_scoped_session(
        "ses_other_local",
        "other-local",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        30,
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 30,
                event: ertangle_core::Event::SessionStarted {
                    session: other_local,
                },
            }),
        },
    );

    assert_eq!(
        app.selected, 1,
        "selection index should follow ses_remote_1"
    );
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");
}

#[test]
fn pending_spawn_incremental_render_updates_transcript_on_same_terminal() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.project_scope = None;
    app.scope_here = true;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);
    remote_data.state.apply(&ertangle_core::Record {
        seq: 1,
        ts: 21,
        event: ertangle_core::Event::UserPrompt {
            session: "ses_remote_1".into(),
            text: "remote transcript line".into(),
            from: None,
            pending: false,
            sent_ms: None,
            shell: false,
        },
    });

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");

    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    assert!(buffer_text(&term).contains("remote transcript line"));
    assert_eq!(
        app.md_cache.as_ref().map(|c| c.session.as_str()),
        Some("ses_remote_1")
    );

    app.pending_spawn = Some(crate::app::PendingSpawn::new(
        "local",
        Some(AgentKind::ClaudeCode),
    ));
    let mut new_session = make_scoped_session(
        "ses_new_local",
        "new-local",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        30,
    );
    new_session.kind = AgentKind::ClaudeCode;
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 30,
                event: ertangle_core::Event::SessionStarted {
                    session: new_session,
                },
            }),
        },
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 2,
                ts: 31,
                event: ertangle_core::Event::UserPrompt {
                    session: "ses_new_local".into(),
                    text: "local incremental prompt".into(),
                    from: None,
                    pending: false,
                    sent_ms: None,
                    shell: false,
                },
            }),
        },
    );

    term.draw(|f| draw(f, &mut app)).unwrap();
    assert_eq!(app.selected_id().as_deref(), Some("ses_new_local"));
    assert_eq!(app.active_host(), "local");
    assert_eq!(
        app.md_cache.as_ref().map(|c| c.session.as_str()),
        Some("ses_new_local")
    );
    let after = buffer_text(&term);
    assert!(
        after.contains("local incremental prompt"),
        "incremental render should show new local session transcript: {after}"
    );
}

#[test]
fn pending_spawn_ok_note_with_annotation_focuses_exact_id() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.scope_here = true;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");

    app.pending_spawn = Some(crate::app::PendingSpawn::new(
        "local",
        Some(AgentKind::ClaudeCode),
    ));
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Ok {
            note: Some("已建立 session ses_exact_123(權限由 bypass 調降為 workspace-write)".into()),
        },
    );
    assert!(app.pending_spawn.is_none());
    assert_eq!(app.pending_select.as_deref(), Some("ses_exact_123"));

    let mut spawned = make_scoped_session(
        "ses_exact_123",
        "exact",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        30,
    );
    spawned.kind = AgentKind::Codex;
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 30,
                event: ertangle_core::Event::SessionStarted { session: spawned },
            }),
        },
    );
    assert_eq!(app.selected_id().as_deref(), Some("ses_exact_123"));
    assert_eq!(app.active_host(), "local");
}

#[test]
fn pending_spawn_cleared_by_matching_host_error_only() {
    let mut app = test_app();
    app.pending_spawn = Some(crate::app::PendingSpawn::new(
        "local",
        Some(AgentKind::ClaudeCode),
    ));

    app.apply_host_frame(
        "remote_box",
        ertangle_protocol::Frame::Error {
            message: "unrelated".into(),
        },
    );
    assert!(app.pending_spawn.is_some());

    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Error {
            message: "spawn failed".into(),
        },
    );
    assert!(app.pending_spawn.is_none());
}

#[test]
fn pending_spawn_expires_after_timeout() {
    let mut app = test_app();
    let mut pending = crate::app::PendingSpawn::new("local", Some(AgentKind::ClaudeCode));
    pending.since = std::time::Instant::now()
        - (crate::app::PENDING_SPAWN_TIMEOUT + std::time::Duration::from_secs(1));
    app.pending_spawn = Some(pending);

    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Ok {
            note: Some("已建立 session ses_late_1".into()),
        },
    );
    assert!(app.pending_spawn.is_none());
    assert!(app.pending_select.is_none());
}

#[test]
fn pending_spawn_fallback_ignores_mismatched_host_kind_and_child_sessions() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.scope_here = false;
    app.hosts
        .insert("local".into(), crate::app::HostData::new("local"));
    app.hosts
        .insert("remote_box".into(), crate::app::HostData::new("remote_box"));
    app.pending_spawn = Some(crate::app::PendingSpawn::new(
        "local",
        Some(AgentKind::ClaudeCode),
    ));

    // Wrong host.
    let mut s1 = make_scoped_session(
        "ses_wrong_host",
        "w1",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        10,
    );
    s1.kind = AgentKind::ClaudeCode;
    app.apply_host_frame(
        "remote_box",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 10,
                event: ertangle_core::Event::SessionStarted { session: s1 },
            }),
        },
    );
    assert!(app.pending_spawn.is_some());

    // Wrong kind.
    let mut s2 = make_scoped_session(
        "ses_wrong_kind",
        "w2",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        11,
    );
    s2.kind = AgentKind::Codex;
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 2,
                ts: 11,
                event: ertangle_core::Event::SessionStarted { session: s2 },
            }),
        },
    );
    assert!(app.pending_spawn.is_some());

    // Child session.
    let mut s3 = make_scoped_session(
        "ses_child",
        "w3",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        12,
    );
    s3.kind = AgentKind::ClaudeCode;
    s3.parent = Some("ses_parent".into());
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 3,
                ts: 12,
                event: ertangle_core::Event::SessionStarted { session: s3 },
            }),
        },
    );
    assert!(app.pending_spawn.is_some());
    assert!(app.pending_select.is_none());
}

#[test]
fn pending_spawn_with_none_kind_focuses_playbook_main_member_via_ok_id() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.hosts
        .insert("local".into(), crate::app::HostData::new("local"));
    app.pending_spawn = Some(crate::app::PendingSpawn::new("local", None));

    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Ok {
            note: Some("已建立 session ses_pb_lead (權限：workspace-write)".into()),
        },
    );
    assert!(app.pending_spawn.is_none());
    assert_eq!(app.pending_select.as_deref(), Some("ses_pb_lead"));

    let lead = make_scoped_session(
        "ses_pb_lead",
        "lead",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 20,
                event: ertangle_core::Event::SessionStarted { session: lead },
            }),
        },
    );
    assert_eq!(app.selected_id().as_deref(), Some("ses_pb_lead"));
}

#[test]
fn try_select_session_widens_host_filter_when_adjust_scope_is_true() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.scope_here = false;
    app.host_filter = Some("local".into());

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let s_local = make_scoped_session(
        "ses_local_1",
        "local-w",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        10,
    );
    local_data
        .state
        .sessions
        .insert(s_local.id.clone(), s_local);

    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("local");

    app.pending_select = Some("ses_remote_1".into());
    app.apply_host_frame(
        "remote_box",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 1,
                ts: 21,
                event: ertangle_core::Event::SessionStatus {
                    session: "ses_remote_1".into(),
                    status: SessionStatus::Busy,
                },
            }),
        },
    );
    assert!(app.host_filter.is_none());
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");
}

#[test]
fn single_host_resume_picker_disambiguates_basenames_and_uses_scope_here() {
    let mut app = test_app();
    app.home_project = "/work/a/app".into();
    app.scope_here = true;

    let mut s1 = make_scoped_session(
        "ses_a",
        "alpha",
        "/work/a/app",
        SessionStatus::Exited,
        Some("nat_a"),
        10,
    );
    s1.ended_ms = Some(100);
    let mut s2 = make_scoped_session(
        "ses_b",
        "beta",
        "/work/b/app",
        SessionStatus::Exited,
        Some("nat_b"),
        20,
    );
    s2.ended_ms = Some(200);
    app.state.sessions.insert(s1.id.clone(), s1);
    app.state.sessions.insert(s2.id.clone(), s2);

    crate::menu::start_resume_picker(&mut app);
    let picker = app.picker.as_ref().expect("resume picker opened");
    assert_eq!(picker.resume_scope, crate::menu::ResumeScope::Here);
    assert_eq!(picker.items.len(), 1);
    assert_eq!(picker.items[0].1, "ses_a");

    let all_items = crate::menu::rebuild_resume_items(&app, crate::menu::ResumeScope::All);
    assert_eq!(all_items.len(), 2);
    assert_ne!(all_items[0].0, all_items[1].0);
    assert!(all_items.iter().any(|(l, _)| l.contains("[a/app]")));
    assert!(all_items.iter().any(|(l, _)| l.contains("[b/app]")));
}

#[test]
fn snapshot_and_output_from_non_active_host_preserve_selection_and_host() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.scope_here = false;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    let s_local = make_scoped_session(
        "ses_local_1",
        "local-w",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        10,
    );
    local_data
        .state
        .sessions
        .insert(s_local.id.clone(), s_local);

    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");

    // Snapshot from non-active host adds another session before remote_box.
    let mut local_snap = ertangle_core::State::default();
    let s_local_2 = make_scoped_session(
        "ses_local_2",
        "local-2",
        "/work/alpha",
        SessionStatus::Idle,
        None,
        15,
    );
    local_snap.sessions.insert(s_local_2.id.clone(), s_local_2);
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Snapshot {
            state: Box::new(local_snap),
        },
    );
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");

    // Streaming Output from non-active host must not move selection or active_host.
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 2,
                ts: 25,
                event: ertangle_core::Event::Output {
                    session: "ses_local_2".into(),
                    text: "streaming chunk".into(),
                },
            }),
        },
    );
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");
}

#[test]
fn session_exit_on_non_active_host_keeps_selected_session() {
    let mut app = test_app();
    app.home_project = "/work/alpha".into();
    app.scope_here = false;

    let mut local_data = crate::app::HostData::new("local");
    local_data.status = crate::hosts::HostStatus::Connected;
    for (id, ts) in [("ses_local_a", 10), ("ses_local_b", 12)] {
        let s = make_scoped_session(id, id, "/work/alpha", SessionStatus::Idle, None, ts);
        local_data.state.sessions.insert(s.id.clone(), s);
    }
    let mut remote_data = crate::app::HostData::new("remote_box");
    remote_data.status = crate::hosts::HostStatus::Connected;
    let s_remote = make_scoped_session(
        "ses_remote_1",
        "remote-w",
        "/srv/alpha",
        SessionStatus::Idle,
        None,
        20,
    );
    remote_data
        .state
        .sessions
        .insert(s_remote.id.clone(), s_remote);

    app.hosts.insert("local".into(), local_data);
    app.hosts.insert("remote_box".into(), remote_data);
    app.switch_active_host("remote_box");
    app.select_or_pend("ses_remote_1");
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));

    // A local session exiting moves it out of the live list and shifts indexes.
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Record {
            record: Box::new(ertangle_core::Record {
                seq: 3,
                ts: 30,
                event: ertangle_core::Event::SessionExited {
                    session: "ses_local_a".into(),
                    code: Some(0),
                },
            }),
        },
    );
    assert_eq!(app.selected_id().as_deref(), Some("ses_remote_1"));
    assert_eq!(app.active_host(), "remote_box");
}

#[test]
fn session_less_pairing_questions_render() {
    let notice = ertangle_core::UserQuestion {
        id: "qst_a".into(),
        session: "xhost-pair".into(),
        header: Some("pairing".into()),
        question: "code: 482913".into(),
        options: vec![ertangle_core::QuestionOption::new("close", None)],
        multi_select: false,
        custom: false,
        group: None,
    };
    let entry = ertangle_core::UserQuestion {
        question: "type the code shown on gpu".into(),
        options: Vec::new(),
        custom: true,
        ..notice.clone()
    };
    for q in [notice, entry] {
        let mut app = App::new();
        app.state.pending_questions.insert(q.id.clone(), q.clone());
        app.auto_open_question();
        assert_eq!(app.mode, crate::app::Mode::Pick);
        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| crate::draw::draw(f, &mut app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains(&q.question), "{text}");
    }
}

#[test]
fn pairing_result_connects_the_saved_host() {
    let dir = ertangle_test_support::temp_dir("ertangle-tui-pairing");
    let path = dir.join("config.toml");
    let token_file = ertangle_daemon::config::write_remote_token_file(&path, "box", "k").unwrap();
    std::fs::write(
        &path,
        format!(
            "[hosts.box]\naddr = \"10.0.0.9:7420\"\npublic_key = \"a2V5\"\ntoken_file = \"{}\"\n",
            token_file.display()
        ),
    )
    .unwrap();
    let mut app = two_host_app();
    app.global_config_path = path;

    // A failed pairing connects nothing.
    app.xhost.pairing = Some("box".into());
    crate::xhost::on_pair(&mut app, false, None, None);
    assert!(app.host_requests.is_empty());

    app.xhost.pairing = Some("box".into());
    crate::xhost::on_pair(&mut app, true, None, None);
    assert!(app.hosts.contains_key("box"));
    assert!(matches!(
        app.host_requests.as_slice(),
        [crate::host_panel::HostRequest::Add { name, token: Some(token), .. }]
            if name == "box" && token == "k"
    ));
}

fn sent_xhost_ops(app: &mut App) -> Vec<String> {
    std::mem::take(&mut app.xhost.requests)
        .iter()
        .map(|r| serde_json::to_string(r).unwrap_or_default())
        .collect()
}

#[test]
fn hosts_rename_command_parses_both_names() {
    use crate::xhost::{parse, HostsCmd};
    assert_eq!(
        parse("rename gpu box"),
        Ok(HostsCmd::Rename {
            host: "gpu".into(),
            new_name: "box".into()
        })
    );
    assert!(parse("rename gpu").is_err());
}

/// `two_host_app` where `ses_remote_1` was spawned by `ses_local_1`.
fn cross_spawn_app() -> App {
    let mut app = two_host_app();
    let local = app.hosts.get_mut("local").expect("local host");
    local.state.remote_workers = vec![ertangle_core::RemoteWorkerInfo {
        session_id: "ses_remote_1".into(),
        host: "remote_box".into(),
        label: "remote_api".into(),
        parent: Some("ses_local_1".into()),
        scratch: false,
    }];
    app.state = app.hosts["local"].state.clone();
    app
}

fn row(host: &str, id: &str) -> (String, String) {
    (host.into(), id.into())
}

#[test]
fn connected_cross_host_worker_nests_under_its_parent() {
    let mut app = cross_spawn_app();
    let nested = vec![
        row("local", "ses_local_1"),
        row("remote_box", "ses_remote_1"),
    ];

    // The parent's project scope applies although the worker's project differs.
    assert_eq!(app.visible_sessions(), nested);
    assert_eq!(app.session_tree_depth("remote_box", "ses_remote_1"), 1);
    let (term, text) = render_size(&mut app, 160, 40);
    assert!(text.contains("@remote_box"), "{text}");
    let column = |label: &str| {
        let list = app.sessions_area;
        (list.y..list.bottom())
            .find_map(|y| {
                let row: String = row_text(&term, y).chars().take(list.width.into()).collect();
                row.find(label).map(|at| row[..at].chars().count())
            })
            .unwrap()
    };
    assert_eq!(
        column("remote_api"),
        column("local_worker") + 2,
        "a child is one tree level in"
    );
    assert!(
        text.contains("└─"),
        "a tree line leads to the worker: {text}"
    );

    app.scope_here = false;
    app.project_scope = None;
    assert_eq!(app.visible_sessions(), nested);
    let groups = app.scope_logical_project_groups();
    assert_eq!(
        groups.len(),
        1,
        "emptied remote group is dropped: {groups:?}"
    );

    assert_eq!(app.visible_sessions(), nested);
    let session_rows = app
        .sidebar_rows()
        .iter()
        .filter(|r| matches!(r, crate::app::SidebarRow::Session(_)))
        .count();
    assert_eq!(session_rows, 2);

    let collab = app.collab_rows();
    assert_eq!(collab.len(), 2);
    assert_eq!(collab[1].1.as_deref(), Some("ses_local_1"));
}

#[test]
fn unreachable_cross_host_worker_shows_a_placeholder_child() {
    let mut app = cross_spawn_app();
    let offline = crate::app::HostData::new("remote_box").status;
    app.hosts.get_mut("remote_box").expect("remote").status = offline;
    let nested = vec![row("local", "ses_local_1"), row("local", "ses_remote_1")];

    assert_eq!(app.visible_sessions(), nested);
    assert!(app.is_remote_placeholder("local", "ses_remote_1"));
    assert_eq!(app.session_tree_depth("local", "ses_remote_1"), 1);
    let label = app
        .row_session("local", "ses_remote_1")
        .map(|s| s.label.clone());
    assert_eq!(label.as_deref(), Some("remote_api@remote_box"));
    let (_, text) = render_size(&mut app, 160, 40);
    assert!(text.contains("remote_api@remote_box"), "{text}");

    // Same when the TUI is not connected to that host at all.
    app.hosts.remove("remote_box");
    assert_eq!(app.visible_sessions(), nested);
}

#[test]
fn cross_host_worker_of_an_ended_parent_stays_where_it_is() {
    let mut app = cross_spawn_app();
    app.project_scope = None;
    app.scope_here = false;
    if let Some(s) = app.state.sessions.get_mut("ses_local_1") {
        s.status = SessionStatus::Exited;
    }
    app.hosts.get_mut("local").expect("local").state = app.state.clone();

    assert_eq!(
        app.visible_sessions_with(false),
        vec![row("remote_box", "ses_remote_1")]
    );
    assert_eq!(app.session_tree_depth("remote_box", "ses_remote_1"), 0);
}

#[test]
fn state_from_an_older_daemon_has_no_remote_workers() {
    let mut json = serde_json::to_value(ertangle_core::State::default()).expect("serialize");
    assert!(json.get("remote_workers").is_none());
    json.as_object_mut().expect("object").remove("project_map");
    let state: ertangle_core::State = serde_json::from_value(json).expect("deserialize");
    assert!(state.remote_workers.is_empty());
}

fn from_other_host(mut s: Session) -> Session {
    s.remote_parent = Some(ertangle_core::RemoteParent {
        host: "laptop".into(),
        session: "ses_boss".into(),
        label: "boss".into(),
        project: "/home/u/app".into(),
    });
    s
}

fn other_project_session(id: &str, status: SessionStatus) -> Session {
    make_scoped_session(id, id, "/state/scratch/x", status, None, 300)
}

#[test]
fn scope_here_lists_live_sessions_spawned_from_another_host() {
    let mut app = test_app();
    app.home_project = "/work/app".into();
    app.scope_here = true;
    for s in [
        make_scoped_session(
            "ses_home",
            "home",
            "/work/app",
            SessionStatus::Idle,
            None,
            900,
        ),
        from_other_host(other_project_session("ses_spawned", SessionStatus::Idle)),
        other_project_session("ses_other", SessionStatus::Idle),
    ] {
        app.state.sessions.insert(s.id.clone(), s);
    }
    app.hosts.get_mut("local").expect("local host").state = app.state.clone();

    let ids: Vec<String> = app
        .visible_sessions()
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(ids, ["ses_home", "ses_spawned"]);
    let (_, text) = render_size(&mut app, 160, 40);
    assert!(text.contains("@laptop"), "{text}");
}

#[test]
fn scope_here_hides_ended_sessions_spawned_from_another_host() {
    let mut app = test_app();
    app.home_project = "/work/app".into();
    app.scope_here = true;
    let s = from_other_host(other_project_session("ses_spawned", SessionStatus::Exited));
    app.state.sessions.insert(s.id.clone(), s);
    app.hosts.get_mut("local").expect("local host").state = app.state.clone();

    assert!(app.visible_sessions_with(true).is_empty());
    assert_eq!(app.ended_count(), 0);
}

#[test]
fn multi_host_scope_lists_sessions_spawned_from_another_host() {
    let mut app = two_host_app();
    let remote = app.hosts.get_mut("remote_box").expect("remote host");
    for s in [
        from_other_host(other_project_session("ses_spawned", SessionStatus::Idle)),
        from_other_host(other_project_session("ses_done", SessionStatus::Exited)),
        other_project_session("ses_other", SessionStatus::Idle),
    ] {
        remote.state.sessions.insert(s.id.clone(), s);
    }

    assert_eq!(
        app.visible_sessions_with(true),
        vec![
            row("local", "ses_local_1"),
            row("remote_box", "ses_spawned")
        ]
    );
}

#[test]
fn a_pairing_saved_by_our_daemon_adds_the_host_with_or_without_an_address() {
    let dir = ertangle_test_support::temp_dir("ertangle-tui-pair-saved");
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        "[hosts.box]\naddr = \"10.0.0.9:7420\"\n[hosts.laptop]\npublic_key = \"bGFw\"\n",
    )
    .unwrap();
    let mut app = two_host_app();
    app.global_config_path = path;

    let saved = |name: &str| ertangle_protocol::Frame::Record {
        record: Box::new(ertangle_core::Record {
            seq: 1,
            ts: 0,
            event: ertangle_core::Event::XHostAudit {
                audit: ertangle_core::XHostAudit {
                    op: "pair_saved".into(),
                    host: name.into(),
                    project: String::new(),
                    target: String::new(),
                    outcome: "ok".into(),
                    reason: None,
                    size: None,
                    sha256: None,
                    id: None,
                },
            },
        }),
    };
    app.apply_host_frame("local", saved("laptop"));
    assert!(matches!(
        app.host_requests.as_slice(),
        [crate::host_panel::HostRequest::Add { name, addr, .. }]
            if name == "laptop" && addr.is_empty()
    ));
    app.host_requests.clear();
    app.apply_host_frame("local", saved("box"));
    assert!(app.hosts.contains_key("box"));
    assert!(matches!(
        app.host_requests.as_slice(),
        [crate::host_panel::HostRequest::Add { name, .. }] if name == "box"
    ));
}

#[test]
fn input_is_a_separator_and_a_prompt_coloured_by_state() {
    let mut app = sample_app(&[]);
    app.home_project = "/work/alpha".into();
    // Wide characters leave a blank continuation cell in `row_text`.
    let squash = |row: String| row.split_whitespace().collect::<String>();
    let cell =
        |term: &Terminal<TestBackend>, x: u16, y: u16| term.backend().buffer()[(x, y)].clone();

    // Normal mode: a plain separator in the border colour, the prompt and the placeholder.
    let (term, _) = render_size(&mut app, 100, 24);
    let area = app.input_area;
    assert_eq!(area.height, 2, "separator plus one text row");
    let sep = row_text(&term, area.y);
    // Plain line, joined once by the line right of the Sessions list.
    assert!(sep.chars().all(|c| c == '─' || c == '┴'), "{sep}");
    assert_eq!(sep.matches('┴').count(), 1, "{sep}");
    assert_eq!(cell(&term, 0, area.y).fg, app.theme.border);
    let text = row_text(&term, area.y + 1);
    assert!(text.starts_with("  > "), "{text}");
    assert!(squash(text.clone()).starts_with(">按"), "{text}");
    assert!(!text.contains('│'), "no box edges: {text}");

    // A nudge colours the separator and the prompt with the warning colour.
    app.input_nudge = Some(std::time::Instant::now());
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(cell(&term, 0, area.y).fg, app.theme.warn);
    assert_eq!(cell(&term, 2, area.y + 1).fg, app.theme.warn);
    let nudge = row_text(&term, area.y + 1);
    assert!(squash(nudge.clone()).contains("請先按"), "{nudge}");
    app.input_nudge = None;

    // An input mode: accent colour; the mode hint is the placeholder of an empty input...
    app.mode = Mode::Message;
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(cell(&term, 0, area.y).fg, app.theme.accent);
    assert_eq!(cell(&term, 2, area.y + 1).fg, app.theme.accent);
    assert!(row_text(&term, area.y + 1).contains('→'));
    // ...and moves onto the separator once there is text.
    app.input = "help".into();
    app.input_cursor = 4;
    let (term, _) = render_size(&mut app, 100, 24);
    assert!(row_text(&term, area.y).contains('→'));
    assert!(row_text(&term, area.y + 1).starts_with("  > help"));

    // The command line is elsewhere, so the box is quiet while it is open.
    app.open_command_line("zzz".into());
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(cell(&term, 0, area.y).fg, app.theme.border);
    assert!(!row_text(&term, area.y + 1).contains("zzz"));
    assert!(row_text(&term, 23).starts_with("  :zzz"));
}

/// Column `x` is a line in the `rule` colour from the header to the input, joined there, with a
/// blank column on both sides.
fn assert_divided(term: &Terminal<TestBackend>, app: &App, x: u16) {
    let buf = term.backend().buffer();
    for y in app.transcript_area.y..app.input_area.y {
        assert_eq!(buf[(x, y)].symbol(), "│", "row {y}");
        assert_eq!(buf[(x, y)].fg, app.theme.rule, "row {y}");
        assert_eq!(buf[(x - 1, y)].symbol(), " ", "row {y}");
        assert_eq!(buf[(x + 1, y)].symbol(), " ", "row {y}");
    }
    assert_eq!(buf[(x, app.input_area.y)].symbol(), "┴");
}

/// Three projects in the `Two` layout, scope on p01, every session listed.
fn borderless_app() -> App {
    let mut app = many_projects_app(3);
    app.home_project = "/work/p01".into();
    app.scope_here = false;
    app.set_layout(LayoutMode::Two);
    app
}

#[test]
fn borderless_panels_gain_rows_at_100x24() {
    let mut app = borderless_app();
    let (term, _) = render_size(&mut app, 100, 24);
    // Boxes, the input box and the strip row under the header used to leave 15 rows of
    // transcript at 100x24: 24 - 2 header - 1 strip - 3 input - 1 status - 2 borders. Now two
    // more: the blank row under the input takes one of the three gained rows back.
    assert_eq!(app.transcript_viewport, 17);
    assert_eq!(app.transcript_area.y, 2);
    // Sessions: a row per session down to the separator above the input.
    let list = crate::draw::sessions_list_area(app.sessions_area);
    assert_eq!(list.bottom(), app.input_area.y);
    assert!(row_text(&term, list.y).contains("worker-01"));
    // A faint line between the panels, with a blank column on both sides.
    assert_divided(&term, &app, app.sessions_area.right() - 1);
    let main_rows: String = (2..app.input_area.y).map(|y| row_text(&term, y)).collect();
    assert!(
        !main_rows.contains(['┌', '┐', '└', '┘']),
        "no boxes: {main_rows}"
    );
}

#[test]
fn borderless_panels_show_focus_on_the_title() {
    let mut app = borderless_app();
    let title_cell = |term: &Terminal<TestBackend>, text: &str, y: u16| {
        let row = row_text(term, y);
        let col = row.find(text).unwrap();
        let x = row[..col].chars().count() as u16;
        term.backend().buffer()[(x, y)].clone()
    };
    let (term, _) = render_size(&mut app, 100, 24);
    let y = app.transcript_area.y;
    let label = title_cell(&term, "worker-01 · ", y);
    assert_eq!(label.fg, app.theme.accent, "the Transcript has the focus");
    assert!(label.modifier.contains(Modifier::BOLD));

    // The cursor on a sidebar fold row takes the focus from the Transcript.
    app.state.sessions.get_mut("ses_p03").unwrap().status = SessionStatus::Exited;
    app.sidebar_focus = Some(crate::app::SidebarFocus::EndedFold);
    let (term, _) = render_size(&mut app, 100, 24);
    assert_ne!(title_cell(&term, "worker-01 · ", y).fg, app.theme.accent);
}

#[test]
fn borderless_sessions_clicks_skip_the_title_and_the_gap() {
    let mut app = borderless_app();
    let (mut w, _peer) = pair_writer();
    let _ = render_size(&mut app, 100, 24);
    let list = crate::draw::sessions_list_area(app.sessions_area);
    let gap = app.sessions_area.right() - 1;
    assert!(list.right() <= gap);

    // The second row selects the second session.
    handle_mouse(&mut app, &mut w, click_at(list.x + 2, list.y + 1)).unwrap();
    assert_eq!(app.selected, 1);
    // The title row and the gap select nothing.
    handle_mouse(&mut app, &mut w, click_at(list.x + 2, list.y - 1)).unwrap();
    handle_mouse(&mut app, &mut w, click_at(gap, list.y)).unwrap();
    assert_eq!(app.selected, 1);
}

#[test]
fn borderless_transcript_selection_excludes_the_separator() {
    let mut app = borderless_app();
    let lines: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    for l in &lines {
        app.state
            .transcripts
            .entry("ses_p01".into())
            .or_default()
            .push_back(l.clone());
    }
    let _ = render_size(&mut app, 100, 24);
    let separator = app.sessions_area.right() - 1;
    let area = app.transcript_area;
    assert_eq!(
        area.x,
        separator + 1,
        "the separator belongs to the Sessions column"
    );
    let y = area.y + 2;
    // No selection starts on the separator or the title row; a drag past it clamps to col 0.
    assert_eq!(transcript_pos(&app, separator, y, false), None);
    assert_eq!(transcript_pos(&app, area.x + 3, area.y, false), None);
    assert!(transcript_pos(&app, area.x + 1, y, false).is_some_and(|(_, c)| c == 0));
    assert!(transcript_pos(&app, separator, y, true).is_some_and(|(_, c)| c == 0));
}

#[test]
fn borderless_gap_never_cuts_wide_characters() {
    let mut app = borderless_app();
    app.state.sessions.get_mut("ses_p02").unwrap().label =
        "中文標籤很長很長很長很長很長很長很長很長很長".into();
    // The sidebar is as wide as the screen allows; the name is shortened before the gap.
    for width in [70u16, 100, 120] {
        let (term, _) = render_size(&mut app, width, 24);
        let list = crate::draw::sessions_list_area(app.sessions_area);
        let buf = term.backend().buffer();
        for y in app.sessions_area.y..app.sessions_area.bottom() {
            assert_eq!(
                buf[(list.right(), y)].symbol(),
                " ",
                "width {width} row {y}"
            );
        }
        assert_divided(&term, &app, app.sessions_area.right() - 1);
    }
}

#[test]
fn borderless_three_layout_divides_the_columns_with_faint_lines() {
    let mut app = borderless_app();
    app.set_layout(LayoutMode::Three);
    app.right_bus = true;
    let (term, _) = render_size(&mut app, 140, 40);
    let buf = term.backend().buffer();
    let input_y = app.input_area.y;
    let right = app.transcript_area.right();
    assert_eq!(
        app.panel_dividers,
        [app.sessions_area.right() - 1, right + 1]
    );
    for &x in &app.panel_dividers {
        assert_divided(&term, &app, x);
    }
    // A blank row above the Bus title.
    assert!(row_text(&term, 3).contains(" Flow"));
    let bus_y = (3..input_y)
        .find(|&y| row_text(&term, y).contains(" Bus / Tasks"))
        .unwrap();
    for x in right + crate::ui::PANEL_GAP..buf.area.width {
        assert_eq!(buf[(x, bus_y - 1)].symbol(), " ", "column {x}");
    }
    let main_rows: String = (3..input_y).map(|y| row_text(&term, y)).collect();
    assert!(
        !main_rows.contains(['┌', '┐', '└', '┘', '├']),
        "{main_rows}"
    );

    // Clicks in the Sessions column still select.
    let (mut w, _peer) = pair_writer();
    let list = crate::draw::sessions_list_area(app.sessions_area);
    handle_mouse(&mut app, &mut w, click_at(list.x + 1, list.y + 2)).unwrap();
    assert_eq!(app.selected, 2);
}

#[test]
fn borderless_tabs_layout_has_no_dividers() {
    let mut app = borderless_app();
    app.set_layout(LayoutMode::Tabs);
    let (term, _) = render_size(&mut app, 100, 24);
    assert!(app.panel_dividers.is_empty());
    assert!(!row_text(&term, app.input_area.y).contains('┴'));
    // Session tabs on the first main row, the Transcript title under them.
    assert!(row_text(&term, 2).contains("worker-01"));
    assert_eq!(app.transcript_area.y, 3);
    assert_eq!(app.transcript_viewport, 16);
    let (mut w, _peer) = pair_writer();
    let (tab, _) = *app.tab_areas.iter().find(|(_, i)| *i == 1).unwrap();
    handle_mouse(&mut app, &mut w, click_at(tab.x, tab.y)).unwrap();
    assert_eq!(app.selected, 1);
}

#[test]
fn borderless_grid_cells_divide_with_lines_and_show_state_on_the_title() {
    let mut app = borderless_app();
    app.view = CenterView::Grid;
    app.selected = 0;
    app.state.sessions.get_mut("ses_p02").unwrap().status = SessionStatus::WaitingApproval;
    let (term, _) = render_size(&mut app, 120, 30);
    let buf = term.backend().buffer();
    assert_eq!(app.grid_areas.len(), 3);
    let (first, first_id) = app.grid_areas[0].clone();
    // A cell left of another ends at the dividing line, which no cell claims.
    let line_x = first.right();
    assert_eq!(buf[(line_x, first.y + 1)].symbol(), "│");
    assert!(app
        .grid_areas
        .iter()
        .all(|(r, _)| !r.contains((line_x, first.y + 1).into())));
    // Selected cell: accent title; a waiting one: warning title.
    let title_fg = |r: &Rect| buf[(r.x + 1, r.y)].fg;
    assert_eq!(title_fg(&first), app.theme.accent);
    let (waiting, _) = app
        .grid_areas
        .iter()
        .find(|(_, id)| id == "ses_p02")
        .unwrap();
    assert_eq!(title_fg(waiting), app.theme.warn);

    // Clicks select a cell; the line selects nothing.
    let (mut w, _peer) = pair_writer();
    let (second, second_id) = app.grid_areas[1].clone();
    handle_mouse(&mut app, &mut w, click_at(second.x + 2, second.y + 2)).unwrap();
    assert_eq!(app.selected_id(), Some(second_id.clone()));
    handle_mouse(&mut app, &mut w, click_at(line_x, first.y + 2)).unwrap();
    assert_eq!(app.selected_id(), Some(second_id));
    assert_ne!(first_id, "ses_p02");
}

#[test]
fn grid_cells_mark_the_selection_and_show_the_last_line() {
    let mut app = borderless_app();
    app.view = CenterView::Grid;
    app.selected = 0;
    let id = app.selected_id().unwrap();
    let body = (0..80).map(|i| format!("line-{i}\n")).collect::<Vec<_>>();
    app.state.transcripts.insert(id, VecDeque::from(body));
    let (term, text) = render_size(&mut app, 120, 30);
    let buf = term.backend().buffer();
    assert!(
        text.contains("line-79"),
        "the newest line is visible: {text}"
    );
    assert!(squash(&text).contains("(尚無輸出)"), "{text}");

    let (first, _) = app.grid_areas[0].clone();
    assert_eq!(buf[(first.x, first.y)].symbol(), "▌");
    for x in first.x..first.right() {
        assert_eq!(buf[(x, first.y)].bg, app.theme.surface, "column {x}");
    }
    // The others end in a rule, which divides the lower row from the upper one.
    for (r, _) in app.grid_areas.iter().skip(1) {
        assert_eq!(buf[(r.right() - 1, r.y)].symbol(), "─");
        assert_ne!(buf[(r.x, r.y)].bg, app.theme.surface);
    }
}

#[test]
fn borderless_center_views_keep_a_title_row_and_no_box() {
    use ertangle_core::TaskStatus::*;
    let mut app = borderless_app();
    app.diff_lines = (0..60)
        .map(|i| format!("+{}", "x".repeat(150 + i)))
        .collect();
    add_task(&mut app, "tsk_a1", "first-task", Doing, None, &[]);
    add_task(&mut app, "tsk_b2", "second-task", Todo, None, &[]);
    for (view, title) in [
        (CenterView::Diff, "Diff"),
        (CenterView::Worktrees, "Worktrees"),
        (CenterView::Tasks, "Tasks (2)"),
        (CenterView::Flow, "Flow"),
    ] {
        app.view = view;
        let (term, _) = render_size(&mut app, 100, 30);
        let buf = term.backend().buffer();
        let center_x = app.sessions_area.right();
        let row = row_text(&term, 3);
        let at = row.find(title).unwrap_or_else(|| panic!("{view:?}: {row}"));
        let x = row[..at].chars().count() as u16;
        assert!(x > center_x, "{view:?}: title in the center: {row}");
        assert_eq!(buf[(x, 3)].fg, app.theme.accent, "{view:?}: focused title");
        let main_rows: String = (3..app.input_area.y).map(|y| row_text(&term, y)).collect();
        assert!(
            !main_rows.contains(['┌', '┐', '└', '┘']),
            "{view:?}: {main_rows}"
        );
    }

    // Diff: the right column is the scrollbar's, text never reaches it.
    app.view = CenterView::Diff;
    let (term, _) = render_size(&mut app, 100, 30);
    let buf = term.backend().buffer();
    for y in 5..app.input_area.y {
        assert_ne!(buf[(99, y)].symbol(), "x", "row {y}");
        assert_eq!(buf[(98, y)].symbol(), "x", "row {y}");
    }

    // Tasks: rows under the title are clickable; the detail sits under a titled line.
    app.view = CenterView::Tasks;
    let (term, text) = render_size(&mut app, 100, 30);
    assert!(squash(&text).contains("任務說明──"), "{text}");
    let (mut w, _peer) = pair_writer();
    let target = app.task_rows.iter().position(|r| *r == Some(1)).unwrap() as u16;
    let y = app.tasks_area.y + 2 + target;
    assert!(row_text(&term, y).contains("second-task"));
    let x = app.tasks_area.x + 4;
    handle_mouse(&mut app, &mut w, click_at(x, y)).unwrap();
    assert_eq!(app.task_cursor, 1);
}

#[test]
fn lines_above_and_below_enclose_the_input() {
    let mut app = many_projects_app(2);
    app.home_project = "/work/p01".into();
    let (term, _) = render_size(&mut app, 100, 24);
    // Bottom up: status, the line below the input, the input row, the line above it.
    assert!(!row_text(&term, 23).trim().is_empty());
    let below = row_text(&term, 22);
    assert!(below.chars().all(|c| c == '─'), "{below}");
    assert!(row_text(&term, 21).contains('>'), "{}", row_text(&term, 21));
    let buf = term.backend().buffer();
    assert_eq!(buf[(50, 20)].symbol(), "─");
    assert_eq!(buf[(50, 22)].fg, buf[(50, 20)].fg);
    assert_ne!(
        buf[(60, 23)].bg,
        app.theme.surface,
        "the status row is not tinted"
    );

    // While typing, both lines take the accent, also around several rows of text.
    app.mode = Mode::Prompt;
    app.input = "one\ntwo".into();
    let (term, _) = render_size(&mut app, 100, 24);
    for y in [19, 22] {
        let cell = &term.backend().buffer()[(99, y)];
        assert_eq!((cell.symbol(), cell.fg), ("─", app.theme.accent), "row {y}");
    }
}

#[test]
fn project_strip_stops_reporting_a_failure_once_it_was_looked_at() {
    let mut app = many_projects_app(3);
    app.home_project = "/work/p01".into();
    app.scope_here = true;
    app.state.sessions.get_mut("ses_p03").unwrap().status = SessionStatus::Failed;
    let failed = |app: &App| {
        crate::strip::entries(app)
            .iter()
            .find(|e| e.name == "p03")
            .map(|e| e.counts.failed)
    };

    // Out of scope: reported, and drawing does not clear it.
    render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(1));

    // Looking at the project clears it, and it stays cleared after leaving.
    crate::strip::switch(&mut app, &crate::strip::Target::Root("/work/p03".into()));
    render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(0));
    crate::strip::switch(&mut app, &crate::strip::Target::Root("/work/p01".into()));
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(0));
    assert!(!row_text(&term, 0).contains('✗'), "{}", row_text(&term, 0));

    // A session that ran again and failed again is a new failure.
    app.state.sessions.get_mut("ses_p03").unwrap().status = SessionStatus::Busy;
    render_size(&mut app, 100, 24);
    app.state.sessions.get_mut("ses_p03").unwrap().status = SessionStatus::Failed;
    render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(1));
}

#[test]
fn project_strip_counts_only_what_waits() {
    let mut app = many_projects_app(3);
    app.home_project = "/work/p01".into();
    app.scope_here = true;
    let mut q = qpick_q("qst_count", false, true, None);
    q.session = "ses_p02".into();
    app.state.pending_questions.insert(q.id.clone(), q);
    let (term, _) = render_size(&mut app, 100, 24);
    let row = row_text(&term, 0);
    assert!(
        row.contains("2 p02     ◆1"),
        "waiting keeps its count: {row}"
    );
    assert!(
        row.contains("1 p01      ●  "),
        "running is a mark without a number: {row}"
    );
}

#[test]
fn looked_at_failures_survive_a_restart_of_the_tui() {
    let dir = std::env::temp_dir().join(format!("ertangle-seen-{}", std::process::id()));
    let path = dir.join("tui-seen-failures.json");
    let _ = std::fs::remove_dir_all(&dir);
    let failed = |app: &App| {
        crate::strip::entries(app)
            .iter()
            .find(|e| e.name == "p03")
            .map(|e| e.counts.failed)
    };
    let fresh = || {
        let mut app = many_projects_app(3);
        app.home_project = "/work/p01".into();
        app.scope_here = true;
        app.state.sessions.get_mut("ses_p03").unwrap().status = SessionStatus::Failed;
        app
    };

    let mut app = fresh();
    crate::strip::load_seen_failures(&mut app, path.clone());
    render_size(&mut app, 100, 24);
    assert_eq!(
        failed(&app),
        Some(1),
        "a missing file means nothing was seen"
    );
    crate::strip::switch(&mut app, &crate::strip::Target::Root("/work/p03".into()));
    render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(0));

    // A new TUI reads the file: the failure stays quiet, also before the state has arrived.
    let mut app = fresh();
    let sessions = std::mem::take(&mut app.state.sessions);
    crate::strip::load_seen_failures(&mut app, path.clone());
    render_size(&mut app, 100, 24);
    app.state.sessions = sessions;
    render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(0));

    // Nothing changes while the TUI just redraws: the file is not written again.
    std::fs::remove_file(&path).unwrap();
    for _ in 0..3 {
        render_size(&mut app, 100, 24);
    }
    assert!(!path.exists(), "an unchanged set must not be written");

    // Ids another TUI wrote meanwhile are kept when this one writes.
    std::fs::write(&path, r#"["ses_other"]"#).unwrap();
    let mut app = fresh();
    crate::strip::load_seen_failures(&mut app, path.clone());
    std::fs::write(&path, r#"["ses_other","ses_late"]"#).unwrap();
    crate::strip::switch(&mut app, &crate::strip::Target::Root("/work/p03".into()));
    render_size(&mut app, 100, 24);
    let kept: Vec<String> = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // Ids of sessions that still exist come first (the cap drops the others first).
    assert_eq!(kept, ["ses_p03", "ses_late", "ses_other"]);

    // An unreadable file is ignored.
    std::fs::write(&path, "not json").unwrap();
    let mut app = fresh();
    crate::strip::load_seen_failures(&mut app, path.clone());
    render_size(&mut app, 100, 24);
    assert_eq!(failed(&app), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn selected_rows_are_tinted_and_marked_with_an_accent_bar() {
    let mut app = crate::screenshots::demo_app();
    app.view = CenterView::Tasks;
    let (term, _) = render_size(&mut app, 140, 38);
    let buf = term.backend().buffer();
    let list = crate::draw::sessions_list_area(app.sessions_area);
    for area in [list, app.tasks_area] {
        let bars: Vec<(u16, u16)> = (area.y..area.bottom())
            .flat_map(|y| (area.x..area.x + 2).map(move |x| (x, y)))
            .filter(|&pos| buf[pos].symbol() == "▌")
            .collect();
        assert_eq!(bars.len(), 1, "one selected row in {area:?}");
        let (x, y) = bars[0];
        assert_eq!(buf[(x, y)].fg, app.theme.accent);
        for x in x + 1..area.right() - 1 {
            assert_eq!(buf[(x, y)].bg, app.theme.surface, "column {x}");
            assert!(!buf[(x, y)].modifier.contains(Modifier::REVERSED));
        }
    }
}

#[test]
fn diff_cursor_row_is_tinted_without_reversing_its_colours() {
    let mut app = sample_app(&[]);
    app.view = CenterView::Diff;
    app.diff_lines = vec!["-old".into(), "+new".into()];
    app.diff_gutter = vec![(Some(1), None), (None, Some(1))];
    app.diff_cursor = 0;
    let (term, _) = render_size(&mut app, 100, 24);
    let buf = term.backend().buffer();
    let y = (0..24)
        .find(|&y| row_text(&term, y).contains("-old"))
        .expect("diff row");
    // Only the Diff panel's part of the row: from its cursor mark to the right edge.
    let from = (app.sessions_area.right()..100)
        .find(|&x| buf[(x, y)].symbol() == "▌")
        .expect("cursor mark");
    let cells: Vec<_> = (from..100u16).map(|x| &buf[(x, y)]).collect();
    assert!(
        cells.iter().any(|c| c.bg == app.theme.surface),
        "the cursor row is tinted"
    );
    assert!(
        cells
            .iter()
            .all(|c| !c.modifier.contains(Modifier::REVERSED)),
        "no reverse video on the cursor row"
    );
    assert!(
        cells.iter().all(|c| c.bg != app.theme.diff_del),
        "the old line number is not a red block"
    );
}

#[test]
fn review_comment_location_uses_the_file_line_number() {
    let mut app = sample_app(&[]);
    app.diff_lines = vec![
        "+++ b/src/auth.rs".into(),
        "@@ -1,2 +1,2 @@".into(),
        "-old".into(),
        "+new".into(),
    ];
    app.diff_gutter = vec![(None, None), (None, None), (Some(7), None), (None, Some(9))];
    app.diff_cursor = 3;
    assert_eq!(app.current_diff_location(), "src/auth.rs (L9: +new)");
    app.diff_cursor = 2;
    assert_eq!(app.current_diff_location(), "src/auth.rs (old L7: -old)");
    app.diff_cursor = 1;
    assert_eq!(app.current_diff_location(), "src/auth.rs (@@ -1,2 +1,2 @@)");
}

#[test]
fn queued_prompts_render_dimmed_after_transcript_and_clear() {
    let mut app = sample_app(&["❯ first prompt", "agent reply"]);
    let (term_empty, _) = render_size(&mut app, 120, 24);
    let empty_text = buffer_text(&term_empty).replace(' ', "");
    assert!(!empty_text.contains("[排隊中]"));

    app.state.queues.insert(
        "ses_test".into(),
        vec!["second prompt".into(), "third line 1\nthird line 2".into()],
    );
    let (term, _) = render_size(&mut app, 120, 24);
    let area = app.transcript_area;
    let reply_y = (area.y + 1..area.y + area.height)
        .find(|&y| row_text(&term, y).contains("agent reply"))
        .expect("reply row");
    let q1_y = (area.y + 1..area.y + area.height)
        .find(|&y| row_text(&term, y).contains("second prompt"))
        .expect("first queued prompt row");
    let q2_y = (area.y + 1..area.y + area.height)
        .find(|&y| row_text(&term, y).contains("third line 1…"))
        .expect("second queued prompt row");
    assert!(
        reply_y < q1_y && q1_y < q2_y,
        "queued prompts appear in order after transcript"
    );

    let q1_row = row_text(&term, q1_y);
    assert!(q1_row.contains("┃ second prompt"), "{q1_row}");
    assert!(q1_row.replace(' ', "").contains("[排隊中]"), "{q1_row}");
    let q2_row = row_text(&term, q2_y);
    assert!(q2_row.contains("┃ third line 1…"), "{q2_row}");
    assert!(q2_row.replace(' ', "").contains("[排隊中]"), "{q2_row}");
    assert!(
        !q2_row.contains("third line 2"),
        "multiline queued prompt shows only first line"
    );

    let buf = term.backend().buffer();
    let mark_x = (area.x..area.x + area.width)
        .find(|&x| buf[(x, q1_y)].symbol() == "┃")
        .expect("prompt mark cell");
    let cell = &buf[(mark_x, q1_y)];
    assert_eq!(cell.fg, app.theme.muted);
    assert!(cell.modifier.contains(Modifier::DIM));

    // Raw mode shows queued prompts too.
    app.raw_md = true;
    let (term_raw, _) = render_size(&mut app, 120, 24);
    let raw_text = buffer_text(&term_raw);
    assert!(raw_text.contains("┃ second prompt"));
    assert!(raw_text.replace(' ', "").contains("[排隊中]"));
    app.raw_md = false;

    // Grid view shows queued prompts too.
    app.view = CenterView::Grid;
    let (term_grid, _) = render_size(&mut app, 120, 24);
    let grid_text = buffer_text(&term_grid);
    assert!(grid_text.contains("┃ second prompt"));
    assert!(grid_text.replace(' ', "").contains("[排隊中]"));
    app.view = CenterView::Transcript;

    // Clearing the queue removes the dim lines on the next frame without stale cache.
    app.state.queues.remove("ses_test");
    let (term_cleared, _) = render_size(&mut app, 120, 24);
    let cleared_text = buffer_text(&term_cleared);
    assert!(!cleared_text.contains("second prompt"));
    assert!(!cleared_text.replace(' ', "").contains("[排隊中]"));
}

#[test]
fn queued_prompts_are_set_apart_from_the_text_and_each_other() {
    let mut app = sample_app(&["reply"]);
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Idle;
    app.state
        .queues
        .insert("ses_test".into(), vec!["a".into(), "b".into()]);
    let mut rows = |height: u16| {
        let (term, _) = render_size(&mut app, 120, height);
        transcript_rows(&app, &term)
    };
    let starts = |rows: &[String], want: &[&str]| {
        for (row, want) in rows.iter().zip(want) {
            assert!(
                row.starts_with(want) && row.is_empty() == want.is_empty(),
                "{rows:?}"
            );
        }
    };
    starts(
        &rows(crate::ui::AIRY_MIN_HEIGHT),
        &["", "reply", "", "┃ a", "", "┃ b"],
    );
    starts(
        &rows(crate::ui::AIRY_MIN_HEIGHT - 1),
        &["reply", "┃ a", "", "┃ b"],
    );
}

#[test]
fn queued_prompts_follow_mode_and_selection() {
    let lines: Vec<String> = (0..40).map(|i| format!("transcript line {i:02}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut app = sample_app(&refs);
    app.state.queues.insert(
        "ses_test".into(),
        vec!["queued alpha".into(), "queued omega".into()],
    );

    // Follow mode keeps the last queued prompt visible even when transcript exceeds viewport.
    app.transcript_scroll = None;
    let (term, _) = render_size(&mut app, 120, 24);
    let area = app.transcript_area;
    let visible_rows: Vec<String> = (area.y + 1..area.y + area.height)
        .map(|y| row_text(&term, y))
        .collect();
    assert!(
        visible_rows
            .iter()
            .any(|r| r.contains("┃ queued omega") && r.replace(' ', "").contains("[排隊中]")),
        "last queued prompt must be visible in follow mode: {visible_rows:?}"
    );
    // 40 lines, two prompts and the row that keeps their bars apart.
    assert_eq!(app.transcript_total, 43);

    // Selecting earlier transcript text still copies the exact transcript line.
    app.transcript_scroll = Some(0);
    let _ = render_size(&mut app, 120, 24);
    app.selection = Some(((3, 0), (3, 17)));
    assert_eq!(crate::mouse::selection_text(&app), "transcript line 03");

    // Dragging selection past the transcript into queued lines ignores queued lines.
    app.selection = Some(((39, 0), (41, 5)));
    assert_eq!(crate::mouse::selection_text(&app), "transcript line 39");
}

#[test]
fn pending_prompt_is_dim_until_the_agent_takes_it() {
    let mut app = sample_app(&["❯ first prompt", "agent reply"]);
    let apply = |app: &mut App, seq, event| {
        app.state
            .apply(&ertangle_core::Record { seq, ts: 1, event });
    };
    apply(
        &mut app,
        10,
        ertangle_core::Event::SessionStatus {
            session: "ses_test".into(),
            status: SessionStatus::Busy,
        },
    );
    apply(
        &mut app,
        11,
        ertangle_core::Event::UserPrompt {
            session: "ses_test".into(),
            text: "steer this".into(),
            from: None,
            pending: true,
            sent_ms: None,
            shell: false,
        },
    );
    app.state
        .queues
        .insert("ses_test".into(), vec!["queued later".into()]);
    let (term, _) = render_size(&mut app, 120, 24);
    let area = app.transcript_area;
    let find = |term: &ratatui::Terminal<TestBackend>, needle: &str| {
        (area.y + 1..area.y + area.height).find(|&y| row_text(term, y).contains(needle))
    };
    let reply_y = find(&term, "agent reply").expect("reply row");
    let pending_y = find(&term, "┃ steer this").expect("pending row");
    let queued_y = find(&term, "┃ queued later").expect("queued row");
    assert!(
        reply_y < pending_y && pending_y < queued_y,
        "pending before queued"
    );
    let pending_row = row_text(&term, pending_y);
    assert!(
        pending_row
            .replace(' ', "")
            .contains("[等待送達·S立即送出]"),
        "{pending_row}"
    );
    let buf = term.backend().buffer();
    let mark_x = (area.x..area.x + area.width)
        .find(|&x| buf[(x, pending_y)].symbol() == "┃")
        .expect("prompt mark cell");
    assert!(buf[(mark_x, pending_y)].modifier.contains(Modifier::DIM));
    // Not part of the transcript: search does not find it.
    assert!(!app.state.transcripts["ses_test"]
        .iter()
        .any(|l| l.contains("steer this")));

    // The agent took it after a tool ran: a normal prompt line after the tool output.
    apply(
        &mut app,
        12,
        ertangle_core::Event::Output {
            session: "ses_test".into(),
            text: "tool output\n".into(),
        },
    );
    apply(
        &mut app,
        13,
        ertangle_core::Event::PromptDelivered {
            session: "ses_test".into(),
            text: "steer this".into(),
            new_turn: false,
        },
    );
    app.md_cache = None;
    let (term, _) = render_size(&mut app, 120, 24);
    let text = buffer_text(&term).replace(' ', "");
    assert!(!text.contains("[等待送達·S立即送出]"), "{text}");
    let tool_y = find(&term, "tool output").expect("tool output row");
    let line_y = find(&term, "steer this").expect("delivered prompt row");
    assert!(tool_y < line_y);
    let buf = term.backend().buffer();
    let mark_x = (area.x..area.x + area.width)
        .find(|&x| buf[(x, line_y)].symbol() == "┃")
        .expect("prompt mark cell");
    assert!(!buf[(mark_x, line_y)].modifier.contains(Modifier::DIM));
}

#[test]
fn send_now_key_command_and_pending_tag() {
    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();

    // Normal-mode `S` sends Request::SendNow for the selected session.
    key(&mut app, &mut w, KeyCode::Char('S'));
    // `:sendnow` command sends Request::SendNow.
    crate::commands::execute_command(&mut app, &mut w, "sendnow").unwrap();

    let mut reader = std::io::BufReader::new(peer);
    let mut line1 = String::new();
    let mut line2 = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line1).unwrap();
    std::io::BufRead::read_line(&mut reader, &mut line2).unwrap();
    let req: Request = ertangle_protocol::decode_line(&line1).unwrap();
    let req2: Request = ertangle_protocol::decode_line(&line2).unwrap();
    assert!(matches!(req, Request::SendNow { ref session } if session == "ses_test"));
    assert!(matches!(req2, Request::SendNow { ref session } if session == "ses_test"));

    // Pending tag shows `等待送達 · S 立即送出`, while queued tag remains `排隊中`.
    app.state.pending_prompts.insert(
        "ses_test".into(),
        vec![ertangle_core::PendingPrompt {
            text: "wait".into(),
            from: None,
            sent_ms: None,
        }],
    );
    app.state
        .queues
        .insert("ses_test".into(), vec!["queued".into()]);
    let lines = crate::draw::queued_prompt_lines(&app, &"ses_test".into(), 80);
    let joined: String = lines
        .iter()
        .map(|l| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("等待送達 · S 立即送出"), "{joined}");
    assert!(joined.contains("[排隊中]"), "{joined}");
}

/// Marks the sample session as stopped at `kind` after using `spent` of `limit`.
fn stop_sample_at_limit(app: &mut App, kind: ertangle_core::LimitKind, spent: f64, limit: f64) {
    let s = app.state.sessions.get_mut("ses_test").unwrap();
    s.status = SessionStatus::Idle;
    s.over_budget = true;
    s.limit_hit = Some(ertangle_core::LimitHit {
        kind,
        spent,
        limit,
        interrupted: true,
    });
}

#[test]
fn enter_on_a_session_stopped_at_its_token_limit_raises_it() {
    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    stop_sample_at_limit(
        &mut app,
        ertangle_core::LimitKind::Tokens,
        12_100_000.0,
        12_000_000.0,
    );
    let screen = render_size(&mut app, 120, 40).1;
    assert!(screen.replace(' ', "").contains("12.1M/12M，按Enter處理"));
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    handle_key(&mut app, &mut w, enter).unwrap();
    assert_eq!(app.mode, Mode::Pick);
    let screen = render_size(&mut app, 120, 40).1;
    assert!(screen.replace(' ', "").contains("已達token上限12.1M/12M"));
    let choices: Vec<&str> = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(
        choices,
        ["tokens:24000000", "tokens:0", "prompt", "handoff", "kill"]
    );

    handle_key(&mut app, &mut w, enter).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
    assert!(matches!(
        ertangle_protocol::decode_line::<Request>(&line).unwrap(),
        Request::SessionTokenLimit { ref session, tokens: 24_000_000 } if session == "ses_test"
    ));
}

#[test]
fn budget_without_arguments_opens_the_limit_menu_only_at_a_limit() {
    let mut app = sample_app(&[]);
    let (mut w, peer) = pair_writer();
    execute_command(&mut app, &mut w, "budget").unwrap();
    assert!(app.picker.is_none());
    assert!(app.status.contains(":budget"));

    stop_sample_at_limit(&mut app, ertangle_core::LimitKind::Usd, 5.05, 5.0);
    execute_command(&mut app, &mut w, "budget").unwrap();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    handle_key(&mut app, &mut w, enter).unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(peer), &mut line).unwrap();
    assert!(matches!(
        ertangle_protocol::decode_line::<Request>(&line).unwrap(),
        Request::SessionBudget { budget_usd, .. } if budget_usd == 10.0
    ));
}

#[test]
fn a_tree_limit_leads_to_the_settings_panel() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    stop_sample_at_limit(&mut app, ertangle_core::LimitKind::TreeUsd, 15.2, 15.0);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    handle_key(&mut app, &mut w, enter).unwrap();
    handle_key(&mut app, &mut w, enter).unwrap();
    assert_eq!(app.mode, Mode::Settings);
    let cursor = app.settings.as_ref().unwrap().cursor;
    assert_eq!(
        crate::settings::ITEMS[cursor],
        crate::settings::Item::LimitTreeUsd
    );
}

#[test]
fn reaching_a_limit_is_announced_in_the_status_line() {
    let mut app = sample_app(&[]);
    let over = |ts| ertangle_protocol::Frame::Record {
        record: Box::new(ertangle_core::Record {
            seq: 1,
            ts,
            event: ertangle_core::Event::SessionOverBudget {
                session: "ses_test".into(),
                spent: 30_100_000.0,
                limit: 30_000_000.0,
                limit_kind: ertangle_core::LimitKind::Tokens,
                interrupted: true,
            },
        }),
    };
    app.hosts.get_mut("local").expect("local").state = app.state.clone();
    app.status.clear();
    app.apply_host_frame("local", over(1));
    assert_eq!(app.status, "", "history is not announced");
    app.apply_host_frame("local", over(ertangle_core::now_millis()));
    assert!(app.status.contains("已達 token 上限 30.1M/30M"));
}

#[test]
fn context_usage_is_coloured_only_when_nearly_full() {
    let theme = crate::theme::Theme::default();
    let colour = |used, window| {
        crate::draw::context_style(&ertangle_core::ContextUsage { used, window }, &theme).fg
    };
    assert_eq!(colour(79, Some(100)), Some(theme.muted));
    assert_eq!(colour(80, Some(100)), Some(theme.warn));
    assert_eq!(colour(92, Some(100)), Some(theme.error));
    assert_eq!(colour(900_000, None), Some(theme.muted), "unknown window");
}

#[test]
fn transcript_title_shows_the_cache_hit_rate_only_when_low() {
    let mut app = sample_app(&[]);
    let session = app.state.sessions.get_mut("ses_test").expect("session");
    session.cost = Cost {
        usd: 0.1,
        input_tokens: 1_000,
        output_tokens: 50,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    };
    let s = app.state.sessions.get("ses_test").expect("session");
    let no_cache: String = draw::transcript_title(&app, Some(s), None, 200)
        .spans
        .iter()
        .map(|sp| sp.content.as_ref())
        .collect();
    assert!(!no_cache.contains("CR "));

    let session = app.state.sessions.get_mut("ses_test").expect("session");
    session.cost = Cost {
        usd: 0.5,
        input_tokens: 100_000,
        output_tokens: 500,
        cache_read_tokens: 95_000,
        cache_write_tokens: 5_000,
        pending_tokens: 0,
        ..Default::default()
    };
    let s = app.state.sessions.get("ses_test").expect("session");
    let high_line = draw::transcript_title(&app, Some(s), None, 200);
    assert!(
        !high_line.to_string().contains("CR "),
        "a healthy cache is not news: {high_line}"
    );

    let session = app.state.sessions.get_mut("ses_test").expect("session");
    session.cost = Cost {
        usd: 0.5,
        input_tokens: 60_000,
        output_tokens: 500,
        cache_read_tokens: 18_000,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    };
    let s = app.state.sessions.get("ses_test").expect("session");
    let low_line = draw::transcript_title(&app, Some(s), None, 200);
    let low_span = low_line
        .spans
        .iter()
        .find(|sp| sp.content.contains("CR 30%"))
        .expect("expected CR 30% badge");
    assert_eq!(low_span.style.fg, Some(app.theme.warn));
}

#[test]
fn quota_total_cost_line_avoids_dilution_and_warns_when_low() {
    let mut app = sample_app(&[]);
    app.state
        .sessions
        .get_mut("ses_test")
        .expect("session")
        .cost = Cost {
        usd: 0.5,
        input_tokens: 100_000,
        output_tokens: 1_000,
        cache_read_tokens: 90_000,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    };
    let mut non_reporting = app.state.sessions.get("ses_test").expect("session").clone();
    non_reporting.id = "ses_no_cache".into();
    non_reporting.cost = Cost {
        usd: 0.5,
        input_tokens: 900_000,
        output_tokens: 2_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    };
    app.state
        .sessions
        .insert(non_reporting.id.clone(), non_reporting);

    // Non-reporting session (900k input, 0 cache) must not dilute 90% down to 9%.
    let line = quota::total_cost_line(&app);
    let cr_span = line
        .spans
        .iter()
        .find(|sp| sp.content.contains("CR 90%"))
        .expect("expected undiluted CR 90%");
    assert_eq!(cr_span.style.fg, Some(app.theme.label));

    // Low cache hit rate on reporting sessions triggers warn color.
    app.state
        .sessions
        .get_mut("ses_test")
        .expect("session")
        .cost = Cost {
        usd: 0.5,
        input_tokens: 100_000,
        output_tokens: 1_000,
        cache_read_tokens: 40_000,
        cache_write_tokens: 0,
        pending_tokens: 0,
        ..Default::default()
    };
    let warn_line = quota::total_cost_line(&app);
    let warn_span = warn_line
        .spans
        .iter()
        .find(|sp| sp.content.contains("CR 40%"))
        .expect("expected CR 40%");
    assert_eq!(warn_span.style.fg, Some(app.theme.warn));
}

#[test]
fn transcript_title_displays_cold_badge_when_cache_expired() {
    let mut app = sample_app(&[]);
    let s = app.state.sessions.get_mut("ses_test").expect("session");
    s.kind = AgentKind::ClaudeCode;
    s.status = SessionStatus::Idle;
    s.context = Some(ertangle_core::ContextUsage {
        used: 160_000,
        window: Some(1_000_000),
    });
    s.last_turn_ms = Some(1_000_000);

    let session = app.state.sessions.get("ses_test").expect("session");
    let warm_text: String =
        draw::transcript_title_at(&app, Some(session), None, 200, 1_000_000 + 3_599_999)
            .spans
            .iter()
            .map(|sp| sp.content.as_ref())
            .collect();
    assert!(!warm_text.contains("cold"));

    let cold_line =
        draw::transcript_title_at(&app, Some(session), None, 200, 1_000_000 + 3_600_000);
    let cold_span = cold_line
        .spans
        .iter()
        .find(|sp| sp.content.as_ref() == "cold")
        .expect("expected cold badge");
    assert_eq!(cold_span.style.fg, Some(app.theme.warn));

    // Raising cold_hint_min_tokens hides the badge below the new threshold.
    app.cold_hint_min_tokens = 200_000;
    let session = app.state.sessions.get("ses_test").expect("session");
    let hidden_text: String =
        draw::transcript_title_at(&app, Some(session), None, 200, 1_000_000 + 3_600_000)
            .spans
            .iter()
            .map(|sp| sp.content.as_ref())
            .collect();
    assert!(!hidden_text.contains("cold"));
}

#[test]
fn cold_hint_uses_the_threshold_of_the_sessions_own_project() {
    let dir = ertangle_test_support::temp_dir("cold-hint-project");
    std::fs::create_dir_all(dir.join(".ertangle")).unwrap();
    std::fs::write(
        dir.join(".ertangle/config.toml"),
        "[auto_compact]\ncold_hint_min_tokens = 80000\n",
    )
    .unwrap();
    let mut app = sample_app(&[]);
    app.global_config_path = dir.join("global.toml");
    let s = app.state.sessions.get_mut("ses_test").unwrap();
    s.kind = AgentKind::ClaudeCode;
    s.status = SessionStatus::Idle;
    s.cwd = dir.to_string_lossy().into_owned();
    s.repo_root = None;
    s.context = Some(ertangle_core::ContextUsage {
        used: 90_000,
        window: Some(1_000_000),
    });
    s.last_turn_ms = Some(0);
    let s = s.clone();
    let later = ertangle_core::CACHE_COLD_TTL_MS;

    app.scope_here = false;
    assert!(!app.is_cache_cold_hint(&s, later), "startup threshold");
    render_size(&mut app, 120, 30);
    assert!(app.is_cache_cold_hint(&s, later), "project threshold");
}

/// Two paired hosts show the same projects: one removed from the list on its own host does not
/// stay listed on the other.
#[test]
fn both_hosts_list_the_same_projects_after_one_is_removed() {
    let ended = |root: &str| {
        let mut s = sample_app(&[]).state.sessions["ses_test"].clone();
        s.id = "ses_old".into();
        s.cwd = root.into();
        s.repo_root = None;
        s.status = SessionStatus::Exited;
        s
    };
    let names = |app: &App| -> Vec<String> {
        let mut v: Vec<String> = app
            .all_logical_project_entries()
            .into_iter()
            .map(|e| e.name)
            .collect();
        v.sort();
        v
    };
    let mut owner = two_host_app();
    owner.home_project = "/work/app".into();
    owner
        .state
        .sessions
        .insert("ses_old".into(), ended("/work/old"));
    owner.global_config_path = std::env::temp_dir().join(format!(
        "ertangle-project-lists-{}.toml",
        std::process::id()
    ));
    owner.remove_project("/work/old").unwrap();
    // Registered without any session, and what the owner's daemon publishes from its config.
    let cfg = ertangle_daemon::config::Config::load_file(&owner.global_config_path);
    let _ = std::fs::remove_file(&owner.global_config_path); // best effort clean-up
    owner.state.apply(&ertangle_core::Record {
        seq: 1,
        ts: 1,
        event: ertangle_core::Event::ProjectLists {
            registered: vec!["/work/empty".into()],
            hidden: cfg.tui.hidden_projects,
        },
    });

    // The other end: its own project is `proj`, and `remote_box` is the owner above.
    let mut viewer = two_host_app();
    viewer.home_project = "/remote/proj".into();
    viewer.state = owner.hosts["remote_box"].state.clone();
    viewer.hosts.get_mut("local").unwrap().state = viewer.state.clone();
    viewer.hosts.get_mut("remote_box").unwrap().state = owner.state.clone();

    assert_eq!(names(&owner), ["app", "empty", "proj"]);
    assert_eq!(names(&viewer), names(&owner));

    // The picker, which adds registered and archived projects, agrees too.
    let remote = &mut viewer.hosts.get_mut("remote_box").unwrap().state;
    let old = remote.sessions.remove("ses_old").unwrap();
    remote.archived_sessions.insert("ses_old".into(), old);
    crate::menu::start_project_picker(&mut viewer);
    assert!(!project_values(&viewer).iter().any(|v| v.ends_with("old")));

    // Viewing the project keeps it listed.
    viewer.switch_to_logical_project("old");
    assert!(!viewer.is_project_hidden_on("remote_box", "/work/old"));
}

/// The OSC 8 sequences of a full draw.
fn osc8_cells(app: &mut App) -> Vec<String> {
    let mut terminal = hover_terminal();
    let frame = terminal.draw(|f| crate::draw::draw(f, app)).unwrap();
    frame
        .buffer
        .content
        .iter()
        .filter(|c| c.symbol().contains("\x1b]8;id="))
        .map(|c| c.symbol().to_string())
        .collect()
}

fn osc8_app(transcript: &str) -> App {
    let mut app = sample_app(&[transcript]);
    app.osc8 = Some(crate::hyperlink::Osc8 {
        file_host: Some("box".into()),
    });
    app
}

#[test]
fn osc8_links_cover_the_transcript_and_preview_but_not_what_is_under_it() {
    let dir = ertangle_test_support::temp_dir("ertangle-osc8-preview");
    let under = "go https://under.example/a now";
    let mut app = osc8_app(under);
    let linked = osc8_cells(&mut app);
    assert_eq!(linked.len(), "https://under.example/a".len());

    for (name, text) in [
        ("a.md", "see [it](https://rendered.example/) here\n"),
        ("a.txt", "see https://raw.example/ here\n"),
    ] {
        let file = dir.join(name);
        std::fs::write(&file, text).unwrap();
        let mut app = osc8_app(under);
        app.file_preview =
            Some(crate::preview::FilePreview::open(file.to_str().unwrap(), None).unwrap());
        let cells = osc8_cells(&mut app);
        assert!(!cells.is_empty(), "{name}");
        let host = if name == "a.md" { "rendered" } else { "raw" };
        assert!(cells.iter().all(|c| c.contains(host)), "{name}: {cells:?}");
    }
}

#[test]
fn sessions_on_another_host_get_no_file_links() {
    let dir = ertangle_test_support::temp_dir("ertangle-osc8-remote");
    let file = dir.join("a.md");
    std::fs::write(&file, "[b](/tmp/b.rs)\n").unwrap();
    for (host, expected) in [("local", true), ("box", false)] {
        let mut app = osc8_app("see [a](/tmp/a.rs) now");
        app.active_host = host.into();
        let file_links = |app: &mut App| osc8_cells(app).iter().any(|c| c.contains("file://"));
        assert_eq!(file_links(&mut app), expected, "transcript {host}");
        let mut preview = crate::preview::FilePreview::open(file.to_str().unwrap(), None).unwrap();
        preview.owner_remote = app.session_is_remote(app.selected_id().as_deref());
        app.file_preview = Some(preview);
        assert_eq!(file_links(&mut app), expected, "preview {host}");
    }
}

/// Draw `app` and return the screen position of the first cell of `needle`.
fn draw_and_find(
    terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    app: &mut App,
    needle: &str,
) -> (u16, u16) {
    let frame = terminal.draw(|f| crate::draw::draw(f, app)).unwrap();
    let area = frame.buffer.area;
    (0..area.height)
        .find_map(|y| {
            let row: Vec<&str> = (0..area.width)
                .map(|x| frame.buffer[(x, y)].symbol())
                .collect();
            let text: String = row.concat();
            let at = text.find(needle)?;
            let mut seen = 0;
            let x = row.iter().position(|s| {
                let hit = seen == at;
                seen += s.len();
                hit
            })?;
            Some((x as u16, y))
        })
        .unwrap_or_else(|| panic!("{needle} is not on screen"))
}

/// The text drawn in the hover style.
fn hovered_text(
    terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    app: &mut App,
) -> String {
    let frame = terminal.draw(|f| crate::draw::draw(f, app)).unwrap();
    let style = ratatui::style::Modifier::UNDERLINED | ratatui::style::Modifier::BOLD;
    frame
        .buffer
        .content
        .iter()
        .filter(|c| c.modifier.contains(style) && c.fg == app.theme.info)
        .map(|c| c.symbol())
        .collect()
}

fn hover_terminal() -> ratatui::Terminal<ratatui::backend::TestBackend> {
    ratatui::Terminal::new(ratatui::backend::TestBackend::new(70, 30)).unwrap()
}

#[test]
fn hover_marks_each_link_kind_and_only_redraws_on_change() {
    let dir = ertangle_test_support::temp_dir("ertangle-hover");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/here.rs"), "x\n").unwrap();
    let long = format!("https://example.com/{}/end", "long/".repeat(20));
    let mut app = sample_app(&[
        "see [the docs](https://example.com/docs) now",
        "open src/here.rs or shortened.rs:12",
        "not missing.bin or words",
        &long,
    ]);
    let id = app.selected_id().unwrap();
    app.state.sessions.get_mut(&id).unwrap().cwd = dir.display().to_string();
    app.status.clear();
    let mut terminal = hover_terminal();

    for (needle, shown, status) in [
        ("the docs", "the docs", "https://example.com/docs"),
        ("src/here.rs", "src/here.rs", "src/here.rs"),
        ("shortened.rs", "shortened.rs:12", "shortened.rs:12"),
        ("https://example.com/long", long.as_str(), long.as_str()),
    ] {
        let (x, y) = draw_and_find(&mut terminal, &mut app, needle);
        assert!(crate::hover::on_move(&mut app, x + 1, y), "{needle}");
        assert!(!crate::hover::on_move(&mut app, x + 2, y), "{needle}");
        assert_eq!(app.status, status, "{needle}");
        assert_eq!(hovered_text(&mut terminal, &mut app), shown);
    }

    // Leaving the link restores the status, and moving between non-links changes nothing.
    for needle in ["missing.bin", "words"] {
        let (x, y) = draw_and_find(&mut terminal, &mut app, needle);
        crate::hover::on_move(&mut app, x, y);
        assert!(!crate::hover::on_move(&mut app, x + 1, y), "{needle}");
    }
    assert_eq!(app.status, "");
    assert_eq!(hovered_text(&mut terminal, &mut app), "");
}

#[test]
fn hover_is_cleared_by_changes_and_never_marks_covered_text() {
    let mut app = sample_app(&["go https://example.com/a now"]);
    app.status = "important".into();
    let mut terminal = hover_terminal();
    let (x, y) = draw_and_find(&mut terminal, &mut app, "https://");
    let (mut w, _peer) = pair_writer();
    let hover = |app: &mut App| {
        app.mode = Mode::Normal;
        app.view = CenterView::Transcript;
        app.mouse_capture = true;
        app.selection = None;
        hovered_text(&mut hover_terminal(), app);
        crate::hover::on_move(app, x, y)
    };

    let changes: [fn(&mut App); 4] = [
        |app| app.mode = Mode::Help,
        |app| app.view = CenterView::Tasks,
        |app| app.selection = Some(((0, 0), (0, 3))),
        |app| app.mouse_capture = false,
    ];
    for change in changes {
        assert!(hover(&mut app));
        assert_eq!(app.status, "important", "the hint must not replace news");
        change(&mut app);
        assert_eq!(hovered_text(&mut terminal, &mut app), "");
    }

    // An overlay on top: nothing under it can be hovered.
    app.mode = Mode::Help;
    app.mouse_capture = true;
    hovered_text(&mut terminal, &mut app);
    assert!(!crate::hover::on_move(&mut app, x, y));

    // Events other than a move drop the hover, and a run of moves counts once.
    assert!(hover(&mut app));
    let moved = |column| {
        crossterm::event::Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column,
            row: y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        })
    };
    assert!(!crate::handle_batch(&mut app, &mut w, vec![moved(0), moved(x + 1)]).unwrap());
    assert!(crate::handle_batch(&mut app, &mut w, vec![moved(x), moved(0)]).unwrap());
    assert!(hover(&mut app));
    crate::handle_batch(&mut app, &mut w, vec![crossterm::event::Event::FocusLost]).unwrap();
    assert_eq!(hovered_text(&mut terminal, &mut app), "");
}

#[test]
fn hover_marks_links_in_the_preview_overlay() {
    let dir = ertangle_test_support::temp_dir("ertangle-hover-preview");
    let file = dir.join("a.md");
    std::fs::write(&file, "[sibling](b.md)\n").unwrap();
    let mut app = sample_app(&["x"]);
    app.status.clear();
    app.file_preview =
        Some(crate::preview::FilePreview::open(file.to_str().unwrap(), None).unwrap());
    let mut terminal = hover_terminal();
    let (x, y) = draw_and_find(&mut terminal, &mut app, "sibling");
    assert!(crate::hover::on_move(&mut app, x, y));
    assert_eq!(app.status, "b.md");
    assert_eq!(hovered_text(&mut terminal, &mut app), "sibling");
    app.file_preview = None;
    assert_eq!(hovered_text(&mut terminal, &mut app), "");
    assert_eq!(app.status, "");
}

#[test]
fn the_project_name_of_a_sessions_row_has_no_fill() {
    for name in crate::theme::BUILTIN_THEMES {
        let mut app = sample_app(&[]);
        app.theme = crate::theme::Theme::builtin(name).unwrap();
        app.scope_here = false;
        add_session(&mut app, "ses_second", "second", 2);
        app.selected = 0;
        let (term, _) = render_size(&mut app, 120, 40);
        let id = app.visible_sessions()[1].1.clone();
        let root = app.state.sessions[&id].project_root().to_string();
        let area = app.sessions_area;
        let buf = term.backend().buffer();
        let selected = (area.y..area.bottom())
            .find(|y| buf[(area.x, *y)].symbol() == "▌")
            .unwrap();
        let cell = &buf[(area.x + 2, selected + 1)];
        assert_ne!(cell.symbol(), " ", "{name}");
        let color = crate::app::project_color_index(&root);
        assert_eq!(cell.fg, app.theme.project_color(color), "{name}");
        assert_eq!(cell.bg, buf[(area.x + 1, selected + 1)].bg, "{name}");
    }
}

/// The `ready` frame as v1.16.0 writes it.
fn old_ready(version: &str) -> ertangle_protocol::Frame {
    ertangle_protocol::decode_line(&format!(
        r#"{{"ev":"ready","pid":7,"version":"{version}","epoch":"e1","cold_hint_min_tokens":150000}}"#
    ))
    .unwrap()
}

fn unknown_request_error() -> ertangle_protocol::Frame {
    ertangle_protocol::Frame::error("無法解析請求：unknown variant `frob`, expected `hello`")
}

#[test]
fn basic_frames_of_the_previous_release_are_understood() {
    let mut app = test_app();
    app.status = "connecting".into();
    app.apply_host_frame("local", old_ready("1.16.0+abc1234"));
    assert_eq!(app.status, "", "connected is the normal case, not news");
    app.apply_host_frame(
        "local",
        ertangle_protocol::Frame::Snapshot {
            state: Box::default(),
        },
    );
    let (mut w, mut peer) = pair_writer();
    crate::commands::execute_command(&mut app, &mut w, "restart").unwrap();
    let mut buf = [0u8; 64];
    let n = std::io::Read::read(&mut peer, &mut buf).unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains(r#""op":"restart""#));
    assert!(app.restart_issued);
}

#[test]
fn an_older_daemons_unknown_request_error_asks_for_a_restart() {
    let mut app = test_app();
    app.apply_host_frame("local", old_ready("0.9.0+abc1234"));
    app.apply_host_frame("local", unknown_request_error());
    assert!(app.status.contains("0.9.0"), "{}", app.status);
    assert!(app.status.contains(":restart"), "{}", app.status);
    assert!(!app.status.contains("unknown variant"), "{}", app.status);

    app.apply_host_frame("box", old_ready("0.9.0"));
    app.apply_host_frame("box", unknown_request_error());
    assert!(app.status.contains("box"), "{}", app.status);
    assert!(!app.status.contains(":restart"), "{}", app.status);
}

#[test]
fn an_equal_version_daemon_keeps_its_error() {
    let mut app = test_app();
    app.apply_host_frame("local", old_ready(env!("CARGO_PKG_VERSION")));
    app.apply_host_frame("local", unknown_request_error());
    assert!(app.status.contains("unknown variant"), "{}", app.status);
}

#[test]
fn a_replaced_binary_reloads_only_the_issuing_tui_with_an_empty_input() {
    let dir = ertangle_test_support::temp_dir("ertangle-tui-reload");
    let path = dir.join("bin");
    std::fs::write(&path, "old").unwrap();
    let stamp = crate::reload::BinaryStamp::of(path.clone()).unwrap();
    std::fs::write(&path, "newer").unwrap();

    let reconnect = |issued: bool, input: &str| {
        let mut app = test_app();
        app.binary = Some(stamp.clone());
        app.restart_issued = issued;
        app.input = input.into();
        app.local_reconnected = true;
        app.apply_host_frame("local", old_ready("1.16.0"));
        app
    };
    assert!(reconnect(true, "").reload_requested);
    for app in [reconnect(true, "draft"), reconnect(false, "")] {
        assert!(!app.reload_requested);
        assert_eq!(
            crate::notice::current(&app),
            Some(crate::notice::Notice::ReopenTui)
        );
    }

    // An open form or mode holds text outside the input box.
    for mode in [Mode::Search, Mode::Settings, Mode::Pick, Mode::PairCode] {
        let mut app = test_app();
        app.binary = Some(stamp.clone());
        app.restart_issued = true;
        app.mode = mode;
        app.local_reconnected = true;
        app.apply_host_frame("local", old_ready("1.16.0"));
        assert!(!app.reload_requested, "{mode:?}");
        assert!(app.reopen_needed, "{mode:?}");
    }
}

#[test]
fn the_reopen_notice_outlives_later_status_messages() {
    let mut app = test_app();
    app.reopen_needed = true;
    app.apply_host_frame("local", old_ready("1.16.0"));
    let backend = ratatui::backend::TestBackend::new(200, 1);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|f| crate::draw::draw_status(f, f.area(), &app))
        .unwrap();
    let line: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .filter(|s| *s != " ")
        .collect();
    let notice = crate::notice::Notice::ReopenTui.text().replace(' ', "");
    assert!(line.starts_with(&notice), "{line}");
}

#[test]
fn the_installed_notice_lasts_until_the_daemon_catches_up() {
    use crate::notice::Notice;
    let installed = |use_cli| {
        Some(Notice::Installed {
            version: "1.17.0".into(),
            use_cli,
        })
    };
    let mut app = test_app();
    app.upgrader.installed = ertangle_daemon::update::Version::parse("1.17.0");
    app.reopen_needed = true;
    app.apply_host_frame("local", old_ready("1.16.0+abc"));
    assert_eq!(crate::notice::current(&app), installed(false));
    app.active_host = "box".into();
    assert_eq!(crate::notice::current(&app), installed(true));
    app.apply_host_frame("local", old_ready("1.17.0+def"));
    assert_eq!(crate::notice::current(&app), Some(Notice::ReopenTui));

    app.apply_host_frame("local", old_ready("1.16.0"));
    app.remote_addr = Some("far:7000".into());
    assert_eq!(crate::notice::current(&app), Some(Notice::ReopenTui));
}

#[test]
fn a_listener_warning_of_the_daemon_is_the_notice() {
    let mut app = test_app();
    app.reopen_needed = true;
    app.state
        .listener_warnings
        .insert("web".into(), "port taken".into());
    assert_eq!(
        crate::notice::current(&app),
        Some(crate::notice::Notice::Listener("port taken".into()))
    );
    app.state.listener_warnings.clear();
    assert_eq!(
        crate::notice::current(&app),
        Some(crate::notice::Notice::ReopenTui)
    );
}

#[test]
fn the_new_version_notice_has_the_lowest_priority() {
    use crate::notice::Notice;
    let parse = ertangle_daemon::update::Version::parse;
    let mut app = test_app();
    app.apply_host_frame("local", old_ready("1.16.0"));
    assert_eq!(crate::notice::current(&app), None);
    app.upgrader.latest = parse("1.18.0");
    let new = Some(Notice::NewVersion("1.18.0".into()));
    assert_eq!(crate::notice::current(&app), new);
    app.reopen_needed = true;
    assert_eq!(crate::notice::current(&app), Some(Notice::ReopenTui));
    app.reopen_needed = false;
    app.upgrader.installed = parse("1.18.0");
    assert!(matches!(
        crate::notice::current(&app),
        Some(Notice::Installed { .. })
    ));
    app.apply_host_frame("local", old_ready("1.18.0"));
    assert_eq!(crate::notice::current(&app), None);
}

#[test]
fn a_local_old_daemon_with_another_host_active_names_the_cli_command() {
    let mut app = test_app();
    app.apply_host_frame("local", old_ready("0.9.0"));
    app.active_host = "box".into();
    app.apply_host_frame("local", unknown_request_error());
    assert!(app.status.contains("ertangle restart"), "{}", app.status);

    app.remote_addr = Some("far:7000".into());
    app.apply_host_frame("local", unknown_request_error());
    assert!(app.status.contains("far:7000"), "{}", app.status);
}

fn draw_settings_screen(app: &mut App) {
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| draw(f, app)).unwrap();
}

/// Settings open over a session list, with its own config file.
fn settings_mouse_app() -> App {
    let dir = ertangle_test_support::temp_dir("ertangle-settings-mouse");
    let mut app = test_app();
    app.global_config_path = dir.join("config.toml");
    crate::settings::open(&mut app);
    draw_settings_screen(&mut app);
    app
}

fn settings_cursor(app: &App) -> usize {
    app.settings.as_ref().unwrap().cursor
}

fn click_area(app: &mut App, w: &mut HostRouter, area: ratatui::layout::Rect) {
    handle_mouse(app, w, click_at(area.x, area.y)).unwrap();
    draw_settings_screen(app);
}

#[test]
fn settings_wheel_moves_the_cursor_without_reaching_the_sessions() {
    let mut app = settings_mouse_app();
    let (mut w, _peer) = pair_writer();
    let (start, selected) = (settings_cursor(&app), app.selected);
    let row = app.settings_row_areas.first().unwrap().0;

    handle_mouse(&mut app, &mut w, wheel_at(false, row.x, row.y)).unwrap();
    assert_ne!(settings_cursor(&app), start);
    handle_mouse(&mut app, &mut w, wheel_at(true, row.x, row.y)).unwrap();
    assert_eq!(settings_cursor(&app), start);
    // Outside the panel, where the session list is: nothing moves at all.
    handle_mouse(&mut app, &mut w, wheel_at(false, 0, 2)).unwrap();
    assert_eq!((settings_cursor(&app), app.selected), (start, selected));
    assert_eq!(app.mode, Mode::Settings);
}

#[test]
fn settings_tab_click_switches_tab() {
    let mut app = settings_mouse_app();
    let (mut w, _peer) = pair_writer();
    let (area, tab) = *app.settings_tab_areas.get(1).unwrap();

    click_area(&mut app, &mut w, area);

    let s = app.settings.as_ref().unwrap();
    assert_eq!(s.item().unwrap().tab(), tab);
}

#[test]
fn settings_row_click_selects_then_activates_and_titles_are_ignored() {
    let mut app = settings_mouse_app();
    let (mut w, _peer) = pair_writer();
    let start = settings_cursor(&app);
    let first = app.settings_row_areas.first().unwrap().0;
    // The line above the first row is blank and the one above that is its section title.
    for dy in [1, 2] {
        handle_mouse(&mut app, &mut w, click_at(first.x, first.y - dy)).unwrap();
        assert_eq!(settings_cursor(&app), start);
        assert!(app.settings.as_ref().unwrap().sub.is_none());
    }

    let (area, item) = *app
        .settings_row_areas
        .iter()
        .find(|(_, i)| *i != start && !crate::settings::ITEMS[*i].is_toggle())
        .unwrap();
    click_area(&mut app, &mut w, area);
    assert_eq!(settings_cursor(&app), item);
    assert!(app.settings.as_ref().unwrap().sub.is_none());

    let area = app
        .settings_row_areas
        .iter()
        .find(|(_, i)| *i == item)
        .unwrap()
        .0;
    click_area(&mut app, &mut w, area);
    assert!(app.settings.as_ref().unwrap().sub.is_some());
}

#[test]
fn settings_sub_list_click_confirms_and_outside_click_closes() {
    use crate::settings::{Item, ITEMS};
    let mut app = settings_mouse_app();
    let (mut w, _peer) = pair_writer();
    let theme = ITEMS.iter().position(|i| *i == Item::Theme).unwrap();
    app.settings.as_mut().unwrap().cursor = theme;
    draw_settings_screen(&mut app);
    let row = app
        .settings_row_areas
        .iter()
        .find(|(_, i)| *i == theme)
        .unwrap()
        .0;

    // A click outside the list closes only the list.
    click_area(&mut app, &mut w, row);
    handle_mouse(&mut app, &mut w, click_at(0, 0)).unwrap();
    assert!(app.settings.as_ref().unwrap().sub.is_none());
    assert_eq!(app.mode, Mode::Settings);

    draw_settings_screen(&mut app);
    click_area(&mut app, &mut w, row);
    let cursor = app.settings.as_ref().unwrap().sub.as_ref().unwrap().cursor;
    handle_mouse(&mut app, &mut w, wheel_at(false, row.x, row.y)).unwrap();
    let moved = app.settings.as_ref().unwrap().sub.as_ref().unwrap().cursor;
    assert_eq!((moved, settings_cursor(&app)), (cursor + 1, theme));
    draw_settings_screen(&mut app);
    let (entry, index) = *app.settings_sub_row_areas.last().unwrap();
    let want = app.settings.as_ref().unwrap().sub_visible()[index]
        .0
        .clone();
    click_area(&mut app, &mut w, entry);
    let s = app.settings.as_ref().unwrap();
    assert!(s.sub.is_none());
    assert_eq!(s.saved_theme_name(), want);

    // With the list closed, a click outside the panel closes Settings.
    handle_mouse(&mut app, &mut w, click_at(0, 0)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.settings.is_none());
}

#[test]
fn web_settings_that_cannot_be_saved_say_so_and_leave_the_daemon_alone() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let key = |c| KeyEvent::new(c, KeyModifiers::NONE);
    for (item, choice) in [
        (crate::settings::Item::WebCompanion, "127"),
        (crate::settings::Item::WebPort, "8080"),
    ] {
        let dir = ertangle_test_support::temp_dir("ertangle-web-unsaved");
        let mut app = test_app();
        app.global_config_path = dir.join("config.toml");
        // A mistyped key elsewhere in the file makes every write fail.
        let bad = "[agent_spawn]\nallowed_models = \"opus\"\n";
        std::fs::write(&app.global_config_path, bad).unwrap();
        crate::settings::open(&mut app);
        app.settings.as_mut().unwrap().cursor = crate::settings::ITEMS
            .iter()
            .position(|i| *i == item)
            .unwrap();
        crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));
        for c in choice.chars() {
            crate::settings::handle_key(&mut app, None, key(KeyCode::Char(c)));
        }

        crate::settings::handle_key(&mut app, None, key(KeyCode::Enter));

        assert!(app.status.contains("寫入設定失敗"), "{}", app.status);
        let kept = std::fs::read_to_string(&app.global_config_path).unwrap();
        assert_eq!(kept, bad);
    }
}

#[test]
fn quota_panel_lists_what_the_transcript_title_leaves_out() {
    let mut app = sample_app(&[]);
    let s = app.state.sessions.get_mut("ses_test").unwrap();
    s.effort = Some("high".into());
    s.role = Role::Reviewer;
    s.transport = "acp".into();
    let line = quota::session_line(&app).unwrap().to_string();
    assert_eq!(
        line,
        "worker · $0.0000 · @ertangle/x · effort high · role reviewer · acp"
    );

    app.state.sessions.clear();
    assert!(quota::session_line(&app).is_none());
}

#[test]
fn model_name_names_the_agent_once() {
    let mut app = sample_app(&[]);
    let s = app.state.sessions.get_mut("ses_test").unwrap();
    s.kind = ertangle_core::AgentKind::Codex;
    for (model, want) in [
        (Some("gpt-5"), "codex:gpt-5"),
        (Some("codex-mini"), "codex-mini"),
        (Some(""), "codex"),
        (None, "codex"),
    ] {
        s.model = model.map(Into::into);
        assert_eq!(draw::model_name(s), want);
    }
}

#[test]
fn only_a_branch_the_name_does_not_tell_is_unusual() {
    for (branch, label, unusual) in [
        ("main", "coord", false),
        ("master", "coord", false),
        ("ertangle/api", "api", false),
        ("feature/login", "api", true),
    ] {
        assert_eq!(draw::is_unusual_branch(branch, label), unusual, "{branch}");
    }
}

#[test]
fn status_row_lists_view_keys_only_while_they_work() {
    let mut app = sample_app(&[]);
    app.status.clear();
    let (term, _) = render_size(&mut app, 100, 24);
    assert!(squash(&row_text(&term, 23)).starts_with("Space選單"));

    // Typing: the letters go into the input, so the keys would be a lie.
    app.mode = Mode::Prompt;
    let (term, _) = render_size(&mut app, 100, 24);
    assert!(squash(&row_text(&term, 23)).starts_with("Enter送出·Esc離開"));
}

/// Transcript rows below the title, trailing spaces removed.
fn transcript_rows(app: &App, term: &Terminal<TestBackend>) -> Vec<String> {
    let area = app.transcript_area;
    (area.y + 1..area.bottom())
        .map(|y| {
            let row: String = (area.x + 1..area.right() - 1)
                .map(|x| term.backend().buffer()[(x, y)].symbol())
                .collect();
            row.trim_end().to_string()
        })
        .collect()
}

#[test]
fn a_tall_screen_sets_prompts_and_replies_apart() {
    let mut app = sample_app(&["❯ one", "reply one", "", "❯ two", "❯ three", "reply two"]);
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Idle;
    let (term, _) = render_size(&mut app, 120, crate::ui::AIRY_MIN_HEIGHT);
    let rows = transcript_rows(&app, &term);
    assert_eq!(
        rows[..11],
        [
            "",
            "┃ one",
            "",
            "reply one",
            "",
            "",
            "┃ two",
            "",
            "┃ three",
            "",
            "reply two"
        ]
    );

    // A click lands on the text it points at, not on the gap below the title.
    let area = app.transcript_area;
    assert_eq!(transcript_pos(&app, area.x + 1, area.y + 1, false), None);
    assert_eq!(
        transcript_pos(&app, area.x + 1, area.y + 2, false),
        Some((0, 0))
    );
    // Blank rows added for spacing are not copied.
    app.selection = Some(((0, 0), (9, 20)));
    assert_eq!(
        crate::mouse::selection_text(&app),
        "one\nreply one\n\ntwo\nthree\nreply two"
    );

    // A short screen keeps every row for text.
    let (term, _) = render_size(&mut app, 120, crate::ui::AIRY_MIN_HEIGHT - 1);
    let rows = transcript_rows(&app, &term);
    assert_eq!(
        rows[..7],
        [
            "┃ one",
            "reply one",
            "",
            "┃ two",
            "",
            "┃ three",
            "reply two"
        ]
    );
}

#[test]
fn command_output_stays_attached_to_its_command() {
    let mut app = sample_app(&["done", "❯ [ertangle] /compact", "⎿ Compacted", "", "❯ next"]);
    app.state.sessions.get_mut("ses_test").unwrap().status = SessionStatus::Idle;
    let (term, _) = render_size(&mut app, 120, crate::ui::AIRY_MIN_HEIGHT);
    let rows = transcript_rows(&app, &term);
    let at = rows.iter().position(|r| r.contains("/compact")).unwrap();
    assert!(rows[at + 1].starts_with("⎿ Compacted"), "{rows:?}");
    assert_eq!(rows[at + 2..at + 4], ["", ""]);
    assert!(rows[at + 4].contains("next"), "{rows:?}");
}

#[test]
fn spacing_is_the_same_streamed_or_at_once() {
    for airy in [true, false] {
        let mut app = sample_app(&[]);
        app.airy = airy;
        let id: SessionId = "ses_test".into();
        for i in 0..120 {
            let line = match i % 7 {
                0 | 6 => format!("❯ prompt {i}"),
                1 => "  more of it".to_string(),
                2 if i % 3 == 0 => format!("⎿ output {i}"),
                4 if i % 2 == 0 => String::new(),
                _ => format!("reply {i}"),
            };
            app.state
                .transcripts
                .entry(id.clone())
                .or_default()
                .push_back(line);
            crate::draw::update_transcript_cache(&mut app, &id, 80, 80);
            let (at_once, _, _) = crate::draw::build_transcript_lines(&app, &id, 80);
            assert_eq!(
                app.md_cache.as_ref().unwrap().lines,
                at_once,
                "line {i}, airy {airy}"
            );
        }
    }
}

#[test]
fn prose_uses_the_whole_width_of_the_transcript() {
    let words = "word ".repeat(60);
    let mut app = sample_app(&[words.trim_end()]);
    let _ = render_size(&mut app, 200, 40);
    let rows = &app.md_cache.as_ref().unwrap().lines;
    let widest = rows.iter().map(Line::width).max().unwrap();
    // A word is 5 columns, so less than one word of room is left.
    assert!(widest + 5 > app.transcript_inner_w, "{widest}");
    assert!(widest > 140, "{widest}");

    // Copying a wrapped paragraph gives the original line.
    app.selection = Some(((0, 0), (2, 199)));
    assert_eq!(crate::mouse::selection_text(&app), words.trim_end());
}

#[test]
fn sidebar_is_as_wide_as_the_longest_name() {
    let mut app = sample_app(&["hi"]);
    let width = |app: &mut App, label: &str, screen: u16| {
        app.state.sessions.get_mut("ses_test").unwrap().label = label.into();
        let _ = render_size(app, screen, 40);
        app.sessions_area.width
    };
    assert_eq!(width(&mut app, "ui", 160), 20);
    let medium = width(&mut app, "a-longer-name", 160);
    assert!((21..41).contains(&medium), "{medium}");
    assert_eq!(width(&mut app, &"long".repeat(20), 160), 41);
    assert_eq!(width(&mut app, &"long".repeat(20), 80), 23);
}

/// The sidebar rows as text, without the selection bar column and trailing spaces.
fn sidebar_text(term: &Terminal<TestBackend>, app: &App) -> Vec<String> {
    let list = app.sessions_area;
    (list.y..list.bottom())
        .map(|y| {
            let row: String = row_text(term, y)
                .chars()
                .take(usize::from(list.width.saturating_sub(crate::ui::PANEL_GAP)))
                .skip(1)
                .collect();
            row.trim_end().to_string()
        })
        .collect()
}

/// `ses_test` with three workers (one of them nested), a plain session and an ended one.
fn tree_app() -> App {
    let mut app = sample_app(&[]);
    app.scope_here = true;
    app.home_project = "/tmp".into();
    app.state.sessions.get_mut("ses_test").unwrap().label = "boss".into();
    for (n, (id, label, parent)) in [
        ("ses_w1", "w1", "ses_test"),
        ("ses_n1", "nested", "ses_w1"),
        ("ses_w2", "w2", "ses_test"),
        ("ses_solo", "solo", ""),
        ("ses_old", "old", "ses_test"),
    ]
    .into_iter()
    .enumerate()
    {
        add_session(&mut app, id, label, n as u64 + 2);
        let s = app.state.sessions.get_mut(id).unwrap();
        s.parent = (!parent.is_empty()).then(|| parent.into());
        s.cwd = "/tmp".into();
        if id == "ses_old" {
            s.status = SessionStatus::Exited;
        }
    }
    app.state.sessions.get_mut("ses_test").unwrap().cwd = "/tmp".into();
    app
}

/// `text` without its state glyph, which spins for a busy session.
fn without_glyph(text: &str, label: &str) -> String {
    let at = text.find(label).unwrap();
    let mut head: Vec<char> = text[..at].chars().collect();
    head.truncate(head.len().saturating_sub(2));
    head.into_iter().collect()
}

#[test]
fn sidebar_draws_tree_lines_under_the_parent_glyph() {
    let mut app = tree_app();
    let (term, _) = render_size(&mut app, 130, 40);
    let rows = sidebar_text(&term, &app);
    let lead = |label: &str| {
        let row = rows.iter().find(|r| r.contains(label)).unwrap();
        without_glyph(row, label)
    };
    assert_eq!(lead("boss"), " ");
    assert_eq!(lead("w1"), " ├─");
    assert_eq!(lead("nested"), " │ └─");
    // The ended sibling is in the fold, so `w2` closes the line.
    assert_eq!(lead("w2"), " └─");
    assert_eq!(lead("solo"), " ");
    let stroke =
        term.backend().buffer()[(app.sessions_area.x + 2, app.sessions_area.y + 1)].clone();
    assert_eq!(stroke.symbol(), "├");
    assert_eq!(stroke.fg, app.theme.muted);

    // Under the fold the worker's parent is not there, so it gets no line.
    app.show_ended = true;
    let (term, _) = render_size(&mut app, 130, 40);
    let old = sidebar_text(&term, &app)
        .into_iter()
        .find(|r| r.contains("old"))
        .unwrap();
    assert!(!old.contains(['└', '├', '│']), "{old}");
}

#[test]
fn sidebar_blank_rows_are_skipped_by_keys_and_ignore_clicks() {
    let mut app = tree_app();
    let (mut w, _peer) = pair_writer();
    let (term, _) = render_size(&mut app, 130, 40);
    let rows = sidebar_text(&term, &app);
    let blank = rows.iter().position(|r| r.is_empty()).unwrap();
    assert_eq!(blank, 4, "{rows:?}");
    assert!(rows[blank + 1].contains("solo"));
    assert_eq!(rows[blank + 2], "", "a blank row before the fold");
    assert!(rows[blank + 3].contains("▸"), "{rows:?}");

    let list = app.sessions_area;
    app.selected = 0;
    let row = |n: usize| list.y + n as u16;
    handle_mouse(&mut app, &mut w, click_at(list.x + 3, row(blank))).unwrap();
    assert_eq!((app.selected, app.sidebar_focus.clone()), (0, None));
    // A row below a blank one selects what is drawn there.
    handle_mouse(&mut app, &mut w, click_at(list.x + 3, row(blank + 1))).unwrap();
    assert_eq!(app.selected_id().as_deref(), Some("ses_solo"));

    // The keyboard steps over the blank rows, both ways.
    key(&mut app, &mut w, KeyCode::Char('j'));
    assert_eq!(app.sidebar_focus, Some(SidebarFocus::EndedFold));
    key(&mut app, &mut w, KeyCode::Char('k'));
    assert_eq!(app.selected_id().as_deref(), Some("ses_solo"));
    key(&mut app, &mut w, KeyCode::Char('k'));
    assert_eq!(app.selected_id().as_deref(), Some("ses_w2"));
}

#[test]
fn sidebar_has_no_blank_rows_on_a_short_screen_or_when_they_do_not_fit() {
    let mut app = tree_app();
    let (term, _) = render_size(&mut app, 130, 24);
    let rows = sidebar_text(&term, &app);
    assert!(rows[..6].iter().all(|r| !r.is_empty()), "{rows:?}");
    assert!(!app.sidebar_rows().contains(&crate::app::SidebarRow::Blank));

    // Tall, but too many sessions for the blank rows to fit.
    for n in 0..30 {
        let id = format!("ses_more{n}");
        add_session(&mut app, &id, &format!("more{n}"), 100 + n);
        app.state.sessions.get_mut(id.as_str()).unwrap().cwd = "/tmp".into();
    }
    let _ = render_size(&mut app, 130, 30);
    assert!(!app.sidebar_rows().contains(&crate::app::SidebarRow::Blank));
}

#[test]
fn sidebar_click_maps_to_the_drawn_row_when_scrolled() {
    let mut app = tree_app();
    let (mut w, _peer) = pair_writer();
    for n in 0..40 {
        let id = format!("ses_more{n}");
        add_session(&mut app, &id, &format!("more{n}"), 100 + n);
        app.state.sessions.get_mut(id.as_str()).unwrap().cwd = "/tmp".into();
    }
    app.selected = 40;
    let (term, _) = render_size(&mut app, 130, 30);
    assert!(app.sessions_offset > 0);
    let rows = sidebar_text(&term, &app);
    let (n, label) = rows
        .iter()
        .enumerate()
        .find_map(|(n, r)| {
            r.split_whitespace()
                .last()
                .filter(|l| l.starts_with("more"))
                .map(|l| (n, l.to_string()))
        })
        .unwrap();
    let list = app.sessions_area;
    handle_mouse(&mut app, &mut w, click_at(list.x + 3, list.y + n as u16)).unwrap();
    let id = app.selected_id().unwrap();
    assert_eq!(app.state.sessions[&id].label, label);
}

/// Sample app with an unsent draft for its session, back in `Normal` mode.
fn app_with_draft(text: &str) -> (App, HostRouter, std::os::unix::net::UnixStream) {
    let mut app = app_with_agent_commands();
    let (mut w, peer) = pair_writer();
    press(&mut app, &mut w, 'i');
    type_keys(&mut app, &mut w, text);
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    assert_eq!(app.mode, Mode::Normal);
    (app, w, peer)
}

#[test]
fn the_command_line_leaves_the_input_box_as_it_was() {
    let (mut app, mut w, _peer) = app_with_draft("half a thought");
    let (term, _) = render_size(&mut app, 100, 24);
    let area = app.input_area;
    assert!(row_text(&term, area.y + 1).contains("half a thought"));

    press(&mut app, &mut w, ':');
    type_keys(&mut app, &mut w, "zzz");
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(app.input_area, area, "same place and height");
    assert!(row_text(&term, area.y + 1).contains("half a thought"));
    assert!(row_text(&term, 23).starts_with("  :zzz"));

    // However long the command is, the box does not grow.
    app.open_command_line("spawn claude ".repeat(20));
    render_size(&mut app, 100, 24);
    assert_eq!(app.input_area, area);

    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    press(&mut app, &mut w, 'i');
    assert_eq!(app.input, "half a thought");
}

#[test]
fn command_candidates_open_right_above_the_bottom_line() {
    let mut app = app_with_agent_commands();
    app.open_command_line("cop".into());
    let (term, _) = render_size(&mut app, 100, 24);
    assert!(row_text(&term, 22).contains('╰'), "box ends above the line");
    assert!(row_text(&term, 21).contains("copy"));
}

#[test]
fn slash_keeps_the_draft_when_the_command_is_sent() {
    let (mut app, mut w, peer) = app_with_draft("half a thought");
    sent_requests(&peer);
    press(&mut app, &mut w, '/');
    assert_eq!(app.input, "/");
    type_keys(&mut app, &mut w, "compact");
    handle_key(&mut app, &mut w, kev(KeyCode::Enter)).unwrap();
    assert_eq!(sent_prompt_texts(&peer), ["/compact"]);
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    press(&mut app, &mut w, 'i');
    assert_eq!(app.input, "half a thought");
}

#[test]
fn slash_keeps_the_draft_when_it_is_cancelled() {
    for typed in ["", "comp"] {
        let (mut app, mut w, peer) = app_with_draft("half a thought");
        sent_requests(&peer);
        press(&mut app, &mut w, '/');
        type_keys(&mut app, &mut w, typed);
        handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
        assert!(sent_prompt_texts(&peer).is_empty());
        press(&mut app, &mut w, 'i');
        assert_eq!(app.input, "half a thought", "after /{typed}");
    }
}

#[test]
fn a_lone_slash_is_no_draft() {
    let mut app = app_with_agent_commands();
    let (mut w, _peer) = pair_writer();
    press(&mut app, &mut w, '/');
    handle_key(&mut app, &mut w, kev(KeyCode::Esc)).unwrap();
    assert!(app.drafts.is_empty());
}

#[test]
fn a_narrow_command_line_drops_the_keys_and_then_the_status() {
    let mut app = sample_app(&[]);
    app.open_command_line("copy".into());
    app.status = "STATUS".into();
    let row = |app: &mut App, width: u16| {
        let (term, _) = render_size(app, width, 24);
        row_text(&term, 23)
    };
    let wide = row(&mut app, 100);
    assert!(wide.contains("STATUS") && wide.contains("Esc"), "{wide}");
    let narrow = row(&mut app, 30);
    assert!(
        narrow.contains("STATUS") && !narrow.contains("Esc"),
        "{narrow}"
    );
    app.input = "copy a rather long command".into();
    app.input_cursor = app.input.chars().count();
    let full = row(&mut app, 30);
    assert!(
        full.contains("command") && !full.contains("STATUS"),
        "{full}"
    );
}

#[test]
fn a_click_on_the_command_line_places_the_cursor() {
    let mut app = sample_app(&[]);
    let (mut w, _peer) = pair_writer();
    app.open_command_line("copy last".into());
    render_size(&mut app, 100, 24);
    let (text_x, box_y) = (app.command_area.x, app.input_area.y);
    let click = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    crate::mouse::handle_mouse(&mut app, &mut w, click(text_x + 4, 23)).unwrap();
    assert_eq!((app.mode, app.input_cursor), (Mode::Command, 4));
    // The input box is idle meanwhile.
    crate::mouse::handle_mouse(&mut app, &mut w, click(10, box_y + 1)).unwrap();
    assert_eq!((app.mode, app.input_cursor), (Mode::Command, 4));
    assert_eq!(app.input, "copy last");
}

#[test]
fn a_notice_waits_until_the_command_line_closes() {
    let mut app = test_app();
    app.reopen_needed = true;
    let (term, _) = render_size(&mut app, 200, 24);
    let notice = row_text(&term, 23);
    app.open_command_line("copy".into());
    let (term, _) = render_size(&mut app, 200, 24);
    assert!(row_text(&term, 23).starts_with("  :copy"));
    app.mode = Mode::Normal;
    app.input.clear();
    let (term, _) = render_size(&mut app, 200, 24);
    assert_eq!(row_text(&term, 23), notice);
}

#[test]
fn the_command_line_scrolls_to_keep_the_cursor_in_view() {
    use crate::inputbox::{line_window, row_text};
    let shown = |text: &str, width, cursor| row_text(text, line_window(text, width, cursor));
    assert_eq!(shown("copy", 10, 4), "copy");
    assert_eq!(shown("abcdefghij", 5, 0), "abcde");
    // One column stays free for a cursor behind the text.
    assert_eq!(shown("abcdefghij", 5, 10), "ghij");
    // Wide characters are never cut in half.
    assert_eq!(shown("一二三四五", 6, 5), "四五");
    assert_eq!(shown("一二三四五", 5, 0), "一二");
    assert_eq!(shown("", 5, 0), "");
    assert_eq!(shown("abc", 0, 3), "");
}

fn status_line_at(app: &mut App, w: u16, h: u16) -> String {
    let (term, _) = render_size(app, w, h);
    row_text(&term, h - 1)
}

#[test]
fn ended_fold_counts_the_failed_sessions_it_covers() {
    let mut app = app_with_ended();
    let (_, clean) = render_size(&mut app, 120, 30);
    assert!(squash(&clean).contains("已結束(2)E"), "{clean}");

    app.state.sessions.get_mut("ses_done1").unwrap().status = SessionStatus::Failed;
    assert_eq!(app.ended_failed_count(), 1);
    let (term, text) = render_size(&mut app, 120, 30);
    let fold = (0..30)
        .map(|y| row_text(&term, y))
        .find(|r| r.contains('▸'));
    assert!(squash(&text).contains("已結束(2)✗1E"), "{fold:?}");
    let y = (0..30).find(|&y| row_text(&term, y).contains('✗')).unwrap();
    let x = row_text(&term, y).chars().position(|c| c == '✗').unwrap() as u16;
    assert_eq!(term.backend().buffer()[(x, y)].fg, app.theme.error);
}

#[test]
fn an_overlay_leaves_the_input_box_as_it_was() {
    let mut app = sample_app(&[]);
    app.status.clear();
    let box_rows = |app: &mut App| {
        let (term, _) = render_size(app, 100, 30);
        let area = app.input_area;
        (0..area.height.min(2))
            .map(|dy| {
                let y = area.y + dy;
                let cell = &term.backend().buffer()[(1, y)];
                (row_text(&term, y), cell.fg)
            })
            .collect::<Vec<_>>()
    };
    app.input = "half typed".into();
    let before = box_rows(&mut app);
    for mode in [
        Mode::Menu,
        Mode::Help,
        Mode::Settings,
        Mode::Quota,
        Mode::Hosts,
        Mode::Pick,
        Mode::Qr,
        Mode::Ps,
    ] {
        app.mode = mode;
        // The overlays cover the middle of the screen, never the input box of this size.
        let after = box_rows(&mut app);
        assert_eq!(after[1], before[1], "{mode:?}");
        // A tall overlay may cover the line above the box.
        if !after[0].0.contains('╰') {
            assert_eq!(after[0], before[0], "{mode:?}");
        }
    }
    app.mode = Mode::Prompt;
    assert_eq!(box_rows(&mut app)[1].1, app.theme.accent);
}

#[test]
fn the_line_above_the_prompt_names_only_the_receiver() {
    let mut app = sample_app(&[]);
    app.start_prompt();
    app.input = "hi".into();
    app.input_cursor = 2;
    let (term, _) = render_size(&mut app, 120, 30);
    let line = row_text(&term, app.input_area.y);
    assert!(line.contains("─ → ") && line.contains("worker"), "{line}");
    assert!(
        !line.contains("Enter") && !line.contains("prompt"),
        "{line}"
    );
    let keys = status_line_at(&mut app, 120, 30);
    assert!(squash(&keys).starts_with("Enter送出·Esc離開"), "{keys}");
}

#[test]
fn hints_are_on_the_status_line_and_never_cut() {
    let (mut app, _dir) = t147_app();
    crate::host_panel::open(&mut app);
    for devices in [false, true] {
        app.hosts_panel.as_mut().unwrap().devices = devices;
        let hints = crate::hints::current(&app);
        app.status.clear();
        for w in [80, 130, 200] {
            let row = status_line_at(&mut app, w, 24);
            let shown: Vec<&str> = row.trim().split(" · ").collect();
            assert!(!shown.is_empty());
            for (got, want) in shown.iter().zip(&hints) {
                assert_eq!(squash(got), squash(want), "width {w}: {row}");
            }
        }
        let (_, text) = render_size(&mut app, 80, 24);
        let body: String = text.chars().take(80 * 23).collect();
        for leftover in ["Esc/q關閉", "Esc關閉", "↑↓移動", "x忘記"] {
            assert!(!squash(&body).contains(leftover), "{leftover}: {text}");
        }
    }
    // Help and settings keep the status line free too.
    app.hosts_panel = None;
    app.mode = Mode::Help;
    let row = status_line_at(&mut app, 80, 12);
    assert!(squash(&row).starts_with("Esc關閉·Tab/1-9分類"), "{row}");
    let (_, text) = render_size(&mut app, 100, 30);
    let body: String = text.chars().take(100 * 29).collect();
    assert!(!squash(&body).contains("Esc關閉·"), "{text}");
}

#[test]
fn hosts_and_quota_tabs_use_the_shared_underline_and_number_keys() {
    let (mut app, _dir) = t147_app();
    let (mut w, _rx) = pair_writer();
    crate::host_panel::open(&mut app);
    let (_, text) = render_size(&mut app, 100, 30);
    assert!(text.contains('━'), "{text}");
    key(&mut app, &mut w, KeyCode::Char('2'));
    assert!(app.hosts_panel.as_ref().unwrap().devices);
    key(&mut app, &mut w, KeyCode::Char('1'));
    assert!(!app.hosts_panel.as_ref().unwrap().devices);

    app.hosts_panel = None;
    app.quota_agents = vec!["claude".into(), "codex".into()];
    app.mode = Mode::Quota;
    key(&mut app, &mut w, KeyCode::Char('3'));
    assert_eq!(app.quota_tab, 2);
    key(&mut app, &mut w, KeyCode::Char('9'));
    assert_eq!(app.quota_tab, 2);
    let (_, text) = render_size(&mut app, 100, 30);
    assert!(text.contains('━'), "{text}");
}

#[test]
fn center_views_have_a_blank_row_under_the_title_on_tall_screens() {
    let mut app = sample_app(&[]);
    for (view, title) in [
        (CenterView::Flow, "Flow"),
        (CenterView::Diff, "Diff"),
        (CenterView::Tasks, "Tasks"),
        (CenterView::Worktrees, "Worktrees"),
    ] {
        app.view = view;
        let (term, _) = render_size(&mut app, 100, 30);
        let center = app.sessions_area.right() + 1;
        let text_of = |y: u16| {
            row_text(&term, y)
                .chars()
                .skip(usize::from(center))
                .collect::<String>()
        };
        assert!(text_of(3).contains(title), "{view:?}");
        assert_eq!(text_of(4).trim(), "", "{view:?}");
        // The way back is over the title, not against the session list.
        let back = row_text(&term, 2);
        let back_x = back.chars().position(|c| c == '‹').unwrap();
        let title_x = row_text(&term, 3).find(title).unwrap();
        let title_x = row_text(&term, 3)[..title_x].chars().count();
        assert_eq!(back_x, title_x, "{view:?}: {back}");
    }
}

#[test]
fn help_says_what_p_does() {
    let lines = crate::help::filtered_help_lines(0, "");
    let (_, _, desc) = lines.iter().find(|(_, k, _)| k == "p").unwrap();
    assert!(desc.contains("專案選擇器"), "{desc}");
}

#[test]
fn shutdown_restart_and_update_are_in_the_system_menu() {
    let (_, root) = crate::menu::menu_items(&[]).unwrap();
    for gone in ['Q', 'R', 'U'] {
        assert!(!root.iter().any(|i| i.key == gone), "{gone}");
    }
    let (_, system) = crate::menu::menu_items(&['d']).unwrap();
    let commands: Vec<_> = system
        .iter()
        .filter_map(|i| match i.act {
            crate::menu::Act::Cmd(c) => Some((i.key, c)),
            _ => None,
        })
        .collect();
    assert_eq!(
        commands,
        [('Q', "shutdown"), ('R', "restart"), ('U', "update")]
    );
    let mut app = sample_app(&[]);
    let (mut w, _rx) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char(' '));
    key(&mut app, &mut w, KeyCode::Char('d'));
    let (_, text) = render_size(&mut app, 100, 30);
    assert!(squash(&text).contains("SPCd·系統"), "{text}");
}

#[test]
fn an_empty_transcript_says_what_to_do_once() {
    let mut app = test_app();
    let (_, text) = render_size(&mut app, 120, 30);
    assert_eq!(squash(&text).matches("按n建立").count(), 1, "{text}");
}

#[test]
fn task_rows_and_details_state_the_status_once() {
    let mut app = sample_app(&[]);
    let task = |id: &str, status, depends_on: &[&str]| {
        crate::screenshots::task(id, "title", status, "ses_test", depends_on, 0)
    };
    let first = task("task_aaaaaa", ertangle_core::TaskStatus::Todo, &[]);
    let second = task(
        "task_bbbbbb",
        ertangle_core::TaskStatus::Blocked,
        &["task_aaaaaa"],
    );
    app.state.tasks.insert(first.id.clone(), first);
    app.state.tasks.insert(second.id.clone(), second);
    app.view = CenterView::Tasks;
    app.task_cursor = 0;
    let (_, text) = render_size(&mut app, 120, 40);
    let text = squash(&text);
    assert!(
        !text.contains("[todo]") && !text.contains("[blocked]"),
        "{text}"
    );
    assert!(text.contains("⧗aaaaaa"), "{text}");
}

#[test]
fn choosing_a_model_leaves_the_spawn_keys_visible() {
    let mut app = sample_app(&[]);
    let (mut w, _rx) = pair_writer();
    app.status = "stale".into();
    crate::menu::finish_picker(&mut app, &mut w, AgentKind::ClaudeCode, None, None).unwrap();
    assert!(app.status.is_empty(), "{}", app.status);
    let row = squash(&status_line_at(&mut app, 80, 24));
    assert!(row.contains("Ctrl-Tworktree"), "{row}");
}

#[test]
fn opening_an_overlay_drops_a_stale_status_but_keeps_its_own() {
    let mut app = sample_app(&[]);
    let (mut w, _rx) = pair_writer();
    let press = |app: &mut App, w: &mut HostRouter, c| {
        let ev = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        crate::handle_event(app, w, CtEvent::Key(ev));
    };
    app.status = "stale".into();
    press(&mut app, &mut w, '?');
    assert_eq!(app.mode, Mode::Help);
    assert!(app.status.is_empty(), "{}", app.status);
    // A message that arrives while the overlay is open stays.
    app.status = "new".into();
    press(&mut app, &mut w, 'j');
    assert_eq!(app.status, "new");
}

#[test]
fn hints_match_what_the_keys_do() {
    let mut app = sample_app(&[]);
    let (mut w, _rx) = pair_writer();
    let has = |app: &App, hint: &str| crate::hints::current(app).iter().any(|h| h == hint);
    app.mode = Mode::Help;
    assert!(has(&app, "Esc 關閉"));
    app.help_search = "x".into();
    assert!(has(&app, "Esc 清除搜尋") && !has(&app, "Esc 關閉"));

    let tmp = ertangle_test_support::temp_dir("hint_filter");
    open_browser_at(&mut app, &mut w, &tmp);
    assert!(has(&app, "Esc 取消"));
    app.picker.as_mut().unwrap().filter = "a".into();
    assert!(has(&app, "Esc 清除過濾") && !has(&app, "Esc 取消"));

    let mut q = qpick_q("qst_free", false, true, None);
    q.options.clear();
    crate::menu::start_question_picker(&mut app, &q);
    assert!(has(&app, "Esc 稍後回答") && !has(&app, "Esc 返回選項"));
}

#[test]
fn hosts_hints_follow_the_selected_row() {
    let (mut app, _dir) = t147_app();
    crate::host_panel::open(&mut app);
    let hints = |app: &App| crate::hints::current(app).join(" · ");
    crate::host_panel::on_peers(&mut app, Vec::new());
    assert_eq!(hints(&app), "Esc 關閉 · a 配對 · Tab Web");

    let peer = |host: &str, disabled| ertangle_protocol::PeerInfo {
        host: host.into(),
        disabled,
        connected: false,
        last_seen_ms: None,
        paired_at: None,
        addr: None,
        source: None,
        name: None,
        fingerprint: None,
    };
    crate::host_panel::on_peers(&mut app, vec![peer("nas", true)]);
    assert_eq!(
        hints(&app),
        "Esc 關閉 · a 配對 · Tab Web · v 啟用 · n 改名 · x 忘記"
    );
    // The longest list, a reconnecting host among several: every row key fits 80 columns.
    crate::host_panel::on_peers(&mut app, vec![peer("nas", false), peer("pi", false)]);
    app.add_remote_host("nas", "nas:7000");
    app.hosts.get_mut("nas").unwrap().status =
        crate::hosts::HostStatus::Reconnecting("refused".into());
    let row = squash(&status_line_at(&mut app, 80, 24));
    for hint in ["r重試", "d中斷", "v停用", "n改名", "x忘記"] {
        assert!(row.contains(hint), "{hint}: {row}");
    }
    let (mut w, _rx) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('x'));
    assert_eq!(hints(&app), "y 確認 · 其他鍵取消");
}

#[test]
fn every_picker_stage_lists_its_keys() {
    use crate::menu::PickStage;
    let mut app = test_app();
    crate::menu::start_spawn_picker(&mut app);
    let mut picker = app.picker.take().unwrap();
    let session: SessionId = "ses_1".into();
    let cases = [
        (PickStage::Project, "Ctrl-B 瀏覽資料夾"),
        (
            PickStage::ConfirmStartupProject {
                root: "/a".into(),
                warn: false,
                others: 1,
            },
            "Esc 全部專案",
        ),
        (
            PickStage::SwitchModel {
                session: session.clone(),
                kind: AgentKind::ClaudeCode,
            },
            "Enter 切換",
        ),
        (
            PickStage::LimitReached {
                session: session.clone(),
            },
            "Enter 選擇",
        ),
        (PickStage::Resume, "Tab 切換專案範圍"),
        (PickStage::Model(AgentKind::ClaudeCode), "打字過濾"),
        (PickStage::Agent, "Enter 確認"),
        (
            PickStage::SkillTarget {
                base: "/a".into(),
                global: false,
                action: crate::commands::SkillAction::Install,
            },
            "Esc 取消",
        ),
        (
            PickStage::NoSessionPrompt {
                text: String::new(),
                attachments: Vec::new(),
                can_resume: true,
            },
            "Enter 選擇",
        ),
        (
            PickStage::ConfirmResumePrompt {
                session: session.clone(),
                label: String::new(),
                status: SessionStatus::Exited,
                resumable: true,
                text: String::new(),
                attachments: Vec::new(),
            },
            "Enter 選擇",
        ),
    ];
    for (stage, want) in cases {
        picker.stage = stage;
        assert!(picker.hints().iter().any(|h| h == want), "{want}");
    }
}

#[test]
fn every_settings_picker_lists_its_keys() {
    use crate::settings::{Item, ListKey};
    let mut app = test_app();
    crate::settings::open(&mut app);
    let s = app.settings.as_mut().unwrap();
    let cases = [
        (Item::List(ListKey::ThemeColors), None, "Enter 選顏色"),
        (
            Item::List(ListKey::ThemeColors),
            Some("accent"),
            "Esc 上一步",
        ),
        (Item::List(ListKey::HandoffFallback), None, "Enter 選模型"),
        (Item::List(ListKey::SymlinkPaths), None, "Enter 新增"),
        (Item::DefaultAgent, None, "Enter 選定"),
    ];
    for (item, step, want) in cases {
        s.cursor = s.items().iter().position(|i| *i == item).unwrap();
        s.sub = Some(crate::settings::Sub {
            step: step.map(String::from),
            ..Default::default()
        });
        let hints = s.sub_hints();
        assert!(hints.iter().any(|h| h == want), "{want}: {hints:?}");
    }
}

#[test]
fn the_move_picker_keeps_the_draft_in_the_box() {
    let mut app = sample_app(&[]);
    let (mut w, _rx) = pair_writer();
    let mut other = app.state.sessions.values().next().unwrap().clone();
    other.id = "ses_other".into();
    app.state.sessions.insert(other.id.clone(), other);
    app.start_prompt();
    app.input = "first\nsecond".into();
    app.input_cursor = 0;
    render_size(&mut app, 100, 30);
    let before = app.input_area;
    handle_key(
        &mut app,
        &mut w,
        KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL),
    )
    .unwrap();
    assert_eq!(app.mode, Mode::Pick);
    let (_, text) = render_size(&mut app, 100, 30);
    assert_eq!(app.input_area, before);
    assert!(squash(&text).contains("second"), "{text}");
    assert!(app.picker.as_ref().unwrap().hints()[0].contains("移過去"));
}

#[test]
fn nudge_colour_is_only_for_the_plain_view() {
    let mut app = sample_app(&[]);
    let (mut w, _rx) = pair_writer();
    key(&mut app, &mut w, KeyCode::Char('Z'));
    assert!(app.input_nudging());
    let colour = |app: &mut App| {
        let (term, _) = render_size(app, 100, 30);
        term.backend().buffer()[(1, app.input_area.y + 1)].fg
    };
    assert_eq!(colour(&mut app), app.theme.warn);
    app.mode = Mode::Help;
    assert_ne!(colour(&mut app), app.theme.warn);
}

#[test]
fn tasks_offer_show_all_only_when_the_scope_hides_some() {
    let mut app = sample_app(&[]);
    app.view = CenterView::Tasks;
    app.scope_here = true;
    let shows_all = |app: &App| crate::hints::current(app).iter().any(|h| h == "P 顯示全部");
    assert!(!shows_all(&app));
    let mut hidden = task("task_1", "t", ertangle_core::TaskStatus::Todo, "ses_x");
    hidden.project_root = Some("/elsewhere".into());
    app.state.tasks.insert(hidden.id.clone(), hidden);
    assert!(shows_all(&app));
}

#[test]
fn an_empty_flow_view_says_what_to_do_next() {
    let mut app = test_app();
    app.view = CenterView::Flow;
    let (_, text) = render_size(&mut app, 100, 30);
    assert!(squash(&text).contains("尚無session。按n建立"), "{text}");
}

#[test]
fn the_first_tab_sits_under_the_overlay_title_whether_or_not_the_tabs_scroll() {
    let theme = test_app().theme.clone();
    let labels: Vec<String> = ["aaaa", "bbbb"].map(String::from).to_vec();
    for width in [40, 12] {
        let mut areas = Vec::new();
        let (tabs, _) = crate::draw::underline_tab_rows(
            &labels,
            0,
            Rect::new(0, 0, width, 2),
            0,
            &theme,
            Some(&mut areas),
        );
        let text = lines_text(&[tabs]);
        assert!(text.starts_with(" 1 aaaa"), "width {width}: {text:?}");
        assert_eq!(areas.first().map(|(r, _)| r.x), Some(1), "width {width}");
    }
}

#[test]
fn question_hints_follow_the_kind_of_question() {
    let has = |app: &App, hint: &str| {
        let hints = app.picker.as_ref().map(|p| p.hints()).unwrap_or_default();
        hints.iter().any(|h| h == hint)
    };
    let mut app = test_app();
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_one", false, false, None));
    assert!(has(&app, "1-9 直接選擇") && !has(&app, "Ctrl+S 跳過此題"));
    let mut app = test_app();
    crate::menu::start_question_picker(&mut app, &qpick_q("qst_many", true, false, None));
    assert!(has(&app, "1-9/Space 勾選"));
    let mut app = test_app();
    for id in ["qst_a", "qst_b"] {
        let q = qpick_q(id, false, false, Some("g"));
        app.state.pending_questions.insert(q.id.clone(), q);
    }
    let first = qpick_q("qst_a", false, false, Some("g"));
    crate::menu::start_question_picker(&mut app, &first);
    assert!(has(&app, "Ctrl+S 跳過此題"));
}

/// A `/` prompt with `text` typed, in a session that reported `cmds`.
fn slash_app(cmds: &[&str], text: &str) -> App {
    let mut app = sample_app(&[]);
    app.state.apply(&ertangle_core::Record {
        seq: 1,
        ts: 1,
        event: ertangle_core::Event::SessionCommands {
            session: "ses_test".into(),
            commands: cmds.iter().map(|c| c.to_string()).collect(),
            details: Vec::new(),
        },
    });
    app.selected = 0;
    app.start_prompt();
    app.input = text.into();
    app.input_cursor = text.chars().count();
    app
}

fn slash_names(app: &App) -> Vec<String> {
    crate::commands::slash_list(app).map_or_else(Vec::new, |list| list.names)
}

const CMDS: &[&str] = &["clear", "compact", "cost", "foo:bar"];

#[test]
fn slash_matches_ignore_case_and_list_prefixes_first() {
    let app = slash_app(&["foo:compact", "Compact", "model"], "/com");
    assert_eq!(slash_names(&app), ["Compact", "foo:compact"]);
    assert_eq!(slash_names(&slash_app(CMDS, "/pact")), ["compact"]);
    assert_eq!(slash_names(&slash_app(CMDS, "/bar")), ["foo:bar"]);
    // The exact name comes first, so it is the row selected by default.
    let app = slash_app(&["model-x", "model"], "/model");
    assert_eq!(slash_names(&app), ["model", "model-x"]);
}

#[test]
fn a_half_typed_command_is_completed_and_never_sent() {
    let mut app = slash_app(CMDS, "/cl");
    let (mut w, peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.input, "/clear ");
    assert!(sent_prompt_texts(&peer).is_empty());
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(sent_prompt_texts(&peer), ["/clear"]);
}

#[test]
fn enter_sends_an_exact_command_unless_the_selection_moved() {
    let (mut w, peer) = pair_writer();
    let mut app = slash_app(CMDS, "/cost");
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(sent_prompt_texts(&peer), ["/cost"]);

    let mut app = slash_app(&["model", "model-x"], "/model");
    key(&mut app, &mut w, KeyCode::Down);
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.input, "/model-x ");
    assert!(sent_prompt_texts(&peer).is_empty());

    // Moving away and back is a choice too.
    let mut app = slash_app(&["model", "model-x"], "/model");
    key(&mut app, &mut w, KeyCode::Down);
    key(&mut app, &mut w, KeyCode::Up);
    key(&mut app, &mut w, KeyCode::Enter);
    assert_eq!(app.input, "/model ");
    assert!(sent_prompt_texts(&peer).is_empty());
}

#[test]
fn enter_without_a_match_and_with_two_slashes_sends_as_typed() {
    let (mut w, peer) = pair_writer();
    for text in ["/nope", "//cl"] {
        let mut app = slash_app(CMDS, text);
        assert!(slash_names(&app).is_empty(), "{text}");
        key(&mut app, &mut w, KeyCode::Enter);
    }
    assert_eq!(sent_prompt_texts(&peer), ["/nope", "/cl"]);
}

#[test]
fn slash_arrows_wrap_and_the_selection_resets_with_the_name() {
    let mut app = slash_app(CMDS, "/c");
    let (mut w, _peer) = pair_writer();
    let selected = |app: &App| crate::commands::slash_list(app).unwrap().selected;
    assert_eq!(selected(&app), 0);
    key(&mut app, &mut w, KeyCode::Up);
    assert_eq!(selected(&app), slash_names(&app).len() - 1);
    key(&mut app, &mut w, KeyCode::Down);
    assert_eq!(selected(&app), 0);
    let ctrl = |app: &mut App, w: &mut HostRouter, c| {
        handle_key(
            app,
            w,
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
        )
        .unwrap();
    };
    ctrl(&mut app, &mut w, 'n');
    assert_eq!(selected(&app), 1);
    ctrl(&mut app, &mut w, 'p');
    ctrl(&mut app, &mut w, 'n');
    press(&mut app, &mut w, 'o');
    assert_eq!(selected(&app), 0);
    key(&mut app, &mut w, KeyCode::Backspace);
    assert_eq!(selected(&app), 0);
    key(&mut app, &mut w, KeyCode::Down);
    key(&mut app, &mut w, KeyCode::Tab);
    assert_eq!(app.input, "/compact ");
}

#[test]
fn a_recalled_slash_entry_does_not_trap_the_arrows() {
    let mut app = slash_app(CMDS, "");
    app.prompt_history.push_unsent("older");
    app.prompt_history.push_unsent("/c");
    let (mut w, _peer) = pair_writer();
    key(&mut app, &mut w, KeyCode::Up);
    assert_eq!(app.input, "/c");
    assert!(slash_names(&app).is_empty());
    assert!(crate::commands::line_hints(&app).is_empty());
    key(&mut app, &mut w, KeyCode::Up);
    assert_eq!(app.input, "older");
    key(&mut app, &mut w, KeyCode::Down);
    assert_eq!(app.input, "/c");
    // Editing it opens the list again.
    press(&mut app, &mut w, 'o');
    assert_eq!(slash_names(&app), ["compact", "cost"]);
}

#[test]
fn slash_hints_say_what_enter_does() {
    let hints = |text| crate::hints::current(&slash_app(CMDS, text)).join(" · ");
    assert_eq!(hints("/cl"), "Enter/Tab 選用 · ↑↓ 選 · Esc 離開");
    assert_eq!(hints("/clear"), "Enter 送出 · Tab 選用 · ↑↓ 選 · Esc 離開");
    assert!(hints("/nope").starts_with("Enter 送出"));
}

#[test]
fn the_slash_list_scrolls_with_a_position_in_the_title() {
    let cmds: Vec<String> = (0..30).map(|i| format!("cmd{i:02}")).collect();
    let cmds: Vec<&str> = cmds.iter().map(String::as_str).collect();
    let mut app = slash_app(&cmds, "/");
    let (mut w, _peer) = pair_writer();
    let (_, text) = render_size(&mut app, 80, 24);
    assert!(text.contains("(1/30)") && !text.contains("cmd29"), "{text}");
    key(&mut app, &mut w, KeyCode::Up);
    let (_, text) = render_size(&mut app, 80, 24);
    assert!(text.contains("(30/30)") && text.contains("cmd29"), "{text}");
}

#[test]
fn the_slash_list_shows_the_agents_descriptions_cut_to_one_row() {
    let mut app = slash_app(&["compact", "clear"], "/c");
    app.state.apply(&ertangle_core::Record {
        seq: 2,
        ts: 2,
        event: ertangle_core::Event::SessionCommands {
            session: "ses_test".into(),
            commands: vec!["compact".into(), "clear".into()],
            details: vec![ertangle_core::CommandInfo::new(
                "compact",
                &"long ".repeat(40),
                "<focus>",
            )],
        },
    });
    let rows = crate::commands::line_hints(&app);
    assert!(rows[0].1.starts_with("<focus>  long"), "{rows:?}");
    assert!(rows[1].1.is_empty(), "{rows:?}");
    let (term, _) = render_size(&mut app, 80, 24);
    let shown: Vec<String> = (0..24)
        .map(|y| row_text(&term, y))
        .filter(|r| r.contains("long"))
        .collect();
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].contains('…'), "{shown:?}");
}

#[test]
fn the_sidebar_shows_the_title_of_an_unnamed_session() {
    let mut app = sample_app(&[]);
    let s = app.state.sessions.get_mut("ses_test").unwrap();
    s.label = ertangle_core::default_label(&s.role, &s.id);
    s.title = Some("Fix the login flow".into());
    let (_, text) = render_size(&mut app, 160, 40);
    assert!(text.contains("Fix the login flow"), "{text}");

    let s = app.state.sessions.get_mut("ses_test").unwrap();
    s.label = "backend".into();
    let (_, text) = render_size(&mut app, 160, 40);
    assert!(!text.contains("Fix the login flow"), "{text}");
}

/// A session without a chosen label that sent a prompt to the selected one.
fn app_with_titled_sender(title: &str) -> App {
    let label = ertangle_core::default_label(&Role::Coordinator, "ses_boss");
    let mut app = sample_app(&[&format!("» [{label}] please review"), "ok"]);
    add_session(&mut app, "ses_boss", &label, 2);
    let boss = app.state.sessions.get_mut("ses_boss").unwrap();
    boss.role = Role::Coordinator;
    boss.title = Some(title.into());
    app.selected = app
        .visible_sessions()
        .iter()
        .position(|(_, id)| id == "ses_test")
        .unwrap();
    app
}

#[test]
fn the_transcript_names_a_sender_like_the_sidebar_does() {
    let mut app = app_with_titled_sender("Fix [auth] flow");
    let shown = |app: &mut App| {
        render_size(app, 160, 40);
        transcript_lines_to_plain(&app.md_cache.as_ref().unwrap().lines).join("\n")
    };
    let text = shown(&mut app);
    assert!(text.contains("[Fix (auth) flow] please review"), "{text}");

    // A new title shows although the transcript has not changed.
    app.state.sessions.get_mut("ses_boss").unwrap().title = Some("x".repeat(60));
    let text = shown(&mut app);
    assert!(text.contains("xxx…] please review"), "{text}");
    assert!(
        !text.contains(&"x".repeat(crate::ui::TITLE_WIDTH)),
        "{text}"
    );

    // A chosen label is the name everywhere.
    app.state.sessions.get_mut("ses_boss").unwrap().label = "boss".into();
    assert!(shown(&mut app).contains("[coordinator/"));
}

#[test]
fn a_prompt_still_to_be_delivered_names_its_sender_by_title() {
    let mut app = app_with_titled_sender("Fix the login flow");
    app.state.pending_prompts.insert(
        "ses_test".into(),
        vec![ertangle_core::PendingPrompt {
            from: Some("ses_boss".into()),
            text: "hurry".into(),
            sent_ms: None,
        }],
    );
    let id: SessionId = "ses_test".into();
    let text = lines_text(&crate::draw::queued_prompt_lines(&app, &id, 100));
    assert!(text.contains("[Fix the login flow] hurry"), "{text}");
}

#[test]
fn a_long_title_does_not_widen_the_sidebar_as_a_long_label_does() {
    let width = |app: &mut App| {
        render_size(app, 160, 40);
        app.sessions_area.width
    };
    let mut app = app_with_titled_sender(&"x".repeat(crate::ui::TITLE_WIDTH));
    let capped = width(&mut app);
    app.state.sessions.get_mut("ses_boss").unwrap().title = Some("x".repeat(60));
    assert_eq!(width(&mut app), capped);
    app.state.sessions.get_mut("ses_boss").unwrap().label = "x".repeat(60);
    assert!(width(&mut app) > capped);
}

#[test]
fn the_text_of_the_bottom_lines_starts_under_the_sidebar_text() {
    let mut app = sample_app(&["hi"]);
    let first =
        |term: &Terminal<TestBackend>, y: u16| row_text(term, y).chars().position(|c| c != ' ');
    app.status = "saved".into();
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(first(&term, 23), Some(2), "status");
    assert_eq!(first(&term, app.input_area.y + 1), Some(2), "prompt");
    app.status.clear();
    let (term, _) = render_size(&mut app, 100, 24);
    assert_eq!(first(&term, 23), Some(2), "keys");
    for mode in [Mode::Search, Mode::Jump, Mode::Command] {
        app.mode = mode;
        let (term, _) = render_size(&mut app, 100, 24);
        assert_eq!(first(&term, 23), Some(2), "{mode:?}");
    }
}

/// An idle session with a suggestion, its input empty.
fn app_with_suggestion() -> App {
    let mut app = sample_app(&["hi"]);
    app.prompt_suggestions = true;
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.status = SessionStatus::Idle;
        s.prompt_suggestion = Some("run the tests".into());
    }
    app
}

#[test]
fn an_empty_input_shows_the_suggestion_unless_something_matters_more() {
    let mut app = app_with_suggestion();
    assert!(render(&mut app).contains("run the tests"));
    app.mode = Mode::Prompt;
    assert!(render(&mut app).contains("run the tests"));

    app.input = "typed".into();
    assert!(!render(&mut app).contains("run the tests"));
    app.input.clear();

    app.mode = Mode::Normal;
    crate::drafts::add(&mut app, Some("ses_test".into()), "my draft".into());
    assert!(!render(&mut app).contains("run the tests"));
    app.drafts = Default::default();

    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.over_budget = true;
    }
    assert!(!render(&mut app).contains("run the tests"));

    let mut app = app_with_suggestion();
    app.cold_hint_min_tokens = 0;
    if let Some(s) = app.state.sessions.get_mut("ses_test") {
        s.kind = AgentKind::ClaudeCode;
        s.last_turn_ms = Some(1);
        s.context = Some(ertangle_core::ContextUsage {
            used: 500_000,
            window: Some(1_000_000),
        });
    }
    app.cold_hint_by_project.clear();
    assert!(!render(&mut app).contains("run the tests"));
    assert_eq!(crate::suggest::offered(&app), None);
}

#[test]
fn tab_and_right_take_the_suggestion_into_an_empty_input() {
    for code in [KeyCode::Tab, KeyCode::Right] {
        let mut app = app_with_suggestion();
        let (mut w, _peer) = pair_writer();
        app.mode = Mode::Prompt;
        key(&mut app, &mut w, code);
        assert_eq!(app.input, "run the tests", "{code:?}");
        assert_eq!(app.input_cursor, app.input.chars().count());

        app.input = "a".into();
        app.input_cursor = 0;
        key(&mut app, &mut w, code);
        assert_eq!(app.input, "a", "{code:?}");
    }
}
