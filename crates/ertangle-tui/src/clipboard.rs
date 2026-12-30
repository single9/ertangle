//! Clipboard support: native CLI tools (pbcopy / wl-copy / xclip / xsel) and OSC 52 (with tmux passthrough).

use std::io::{self, Write};
use tr::tr;

use crate::app::{main_pane_text, strip_thought_prefix, App, CenterView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipBackend {
    WlCopy,
    Xclip,
    Xsel,
    Pbcopy,
    Osc52,
}

impl std::fmt::Display for ClipBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WlCopy => write!(f, "wl-copy"),
            Self::Xclip => write!(f, "xclip"),
            Self::Xsel => write!(f, "xsel"),
            Self::Pbcopy => write!(f, "pbcopy"),
            Self::Osc52 => write!(f, "OSC 52"),
        }
    }
}

/// Pick the first native backend accepted by `have`, in platform preference order.
/// Returns `None` for remote sessions, which must use OSC 52.
pub(crate) fn choose_native(
    remote: bool,
    macos: bool,
    wayland: bool,
    have: impl Fn(&str) -> bool,
) -> Option<ClipBackend> {
    if remote {
        return None;
    }
    if macos && have("pbcopy") {
        return Some(ClipBackend::Pbcopy);
    }
    if wayland && have("wl-copy") {
        return Some(ClipBackend::WlCopy);
    }
    if have("xclip") {
        return Some(ClipBackend::Xclip);
    }
    if have("xsel") {
        return Some(ClipBackend::Xsel);
    }
    None
}

pub(crate) fn osc52_sequence(text: &str, in_tmux: bool) -> Vec<u8> {
    let b64 = base64_encode(text.as_bytes());
    if in_tmux {
        format!("\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\").into_bytes()
    } else {
        format!("\x1b]52;c;{b64}\x07").into_bytes()
    }
}

/// Only SSH counts as "remote". Local tmux can still use native tools (X11/Wayland clipboard is independent of tmux),
/// falling back to OSC 52 with tmux passthrough only when native tools are unavailable.
pub(crate) fn is_remote() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some_and(|v| !v.is_empty())
        || std::env::var_os("SSH_TTY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("SSH_CLIENT").is_some_and(|v| !v.is_empty())
}

fn is_tmux() -> bool {
    std::env::var_os("TMUX").is_some()
}

fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn try_command(program: &str, args: &[&str], text: &str) -> bool {
    use std::process::{Command, Stdio};
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };

    if let Some(mut stdin) = child.stdin.take() {
        if stdin.write_all(text.as_bytes()).is_err() {
            // Force-kill and reap the clipboard helper process on write failure.
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
    }

    match child.wait() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

#[cfg(test)]
thread_local! {
    static TEST_CLIPBOARD: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Drain and return texts "copied" on this thread by the fake test clipboard.
#[cfg(test)]
pub(crate) fn take_test_clipboard() -> Vec<String> {
    TEST_CLIPBOARD.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// Tests must never reach the real tty/stdout or native clipboard tools: record into a
/// thread-local sink instead so tests can inspect what would have been copied.
#[cfg(test)]
fn record_test_clipboard(text: &str) -> bool {
    TEST_CLIPBOARD.with(|c| c.borrow_mut().push(text.to_string()));
    true
}

#[cfg(not(test))]
fn record_test_clipboard(_text: &str) -> bool {
    false
}

/// Longest OSC 52 sequence sent beside a native tool. Terminals may drop or cut longer ones, which
/// must not replace what the tool copied.
const OSC52_NOTICE_MAX: usize = 74_994;

/// Write text to the system clipboard.
///
/// The terminal always gets an OSC 52 sequence, so that it shows its own notice about the copy.
/// Outside SSH a native tool (pbcopy, wl-copy, xclip or xsel) copies the text as well, since not
/// every terminal supports OSC 52.
pub(crate) fn write_clipboard(text: &str) -> io::Result<ClipBackend> {
    if record_test_clipboard(text) {
        return Ok(ClipBackend::Osc52);
    }
    // "Having" a backend means it accepted the text, so a failing tool falls through to the next.
    let copy = |program: &str| {
        let args: &[&str] = match program {
            "xclip" => &["-selection", "clipboard"],
            "xsel" => &["--clipboard", "--input"],
            _ => &[],
        };
        try_command(program, args, text)
    };
    let native = || choose_native(is_remote(), cfg!(target_os = "macos"), is_wayland(), copy);
    let sequence = osc52_sequence(text, is_tmux());
    copy_both_ways(&sequence, &mut io::stdout().lock(), native)
}

/// Send `sequence` to the terminal and copy with `native`, which goes last because its copy
/// outlives the terminal. Returns the backend that can be relied on.
pub(crate) fn copy_both_ways(
    sequence: &[u8],
    terminal: &mut impl Write,
    native: impl FnOnce() -> Option<ClipBackend>,
) -> io::Result<ClipBackend> {
    let mut send = || terminal.write_all(sequence).and_then(|()| terminal.flush());
    let sent = (sequence.len() <= OSC52_NOTICE_MAX).then(&mut send);
    // With a native copy the sequence only makes the terminal show its notice, so failing to
    // write it loses nothing.
    if let Some(backend) = native() {
        return Ok(backend);
    }
    sent.unwrap_or_else(send)?;
    Ok(ClipBackend::Osc52)
}

/// Minimal base64 encoder (needed for OSC 52; avoids pulling in an extra dependency).
pub(crate) fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk.first().copied().unwrap_or(0);
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | b2 as u32;
        if let Some(&c) = TABLE.get(((n >> 18) as usize) & 63) {
            out.push(c as char);
        }
        if let Some(&c) = TABLE.get(((n >> 12) as usize) & 63) {
            out.push(c as char);
        }
        out.push(if chunk.len() > 1 {
            TABLE
                .get(((n >> 6) as usize) & 63)
                .map_or('=', |&c| c as char)
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE.get((n as usize) & 63).map_or('=', |&c| c as char)
        } else {
            '='
        });
    }
    out
}

/// Minimal base64 decoder (for tests and verification).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "供單元測試與剪貼簿驗證使用之解碼函式")
)]
pub(crate) fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for &b in input.as_bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

/// Split visible transcript lines into message blocks: each prompt (user `❯ ` or other source `» [source] `) starts a new block,
/// and subsequent lines (until the next prompt) belong to that message; any leading non-prompt lines form the first block.
fn transcript_messages(lines: &[String]) -> Vec<Vec<String>> {
    let mut msgs: Vec<Vec<String>> = Vec::new();
    for line in lines {
        if ertangle_core::parse_prompt_line(line).is_some() || msgs.is_empty() {
            msgs.push(vec![line.clone()]);
        } else if let Some(last) = msgs.last_mut() {
            last.push(line.clone());
        }
    }
    msgs.retain(|m| m.iter().any(|l| !l.trim().is_empty()));
    msgs
}

fn copyable_transcript_lines<'a>(lines: impl Iterator<Item = &'a String>) -> Vec<String> {
    lines
        .filter(|line| {
            strip_thought_prefix(line).is_none()
                && !line.starts_with("▸ ")
                && !line.starts_with("  ✓")
        })
        .cloned()
        .collect()
}

fn transcript_lines(app: &App) -> Vec<String> {
    app.selected_id()
        .and_then(|id| app.state.transcripts.get(&id))
        .map(|buf| copyable_transcript_lines(buf.iter()))
        .unwrap_or_default()
}

/// Copy content: in Transcript view, an optional 1-based message index copies that message (defaulting to the latest);
/// other views copy the entire main pane.
pub(crate) fn copy_main_pane(app: &mut App, message: Option<usize>) {
    let is_transcript = app.view == CenterView::Transcript;
    let (text, label) = if is_transcript {
        let lines = transcript_lines(app);
        let msgs = transcript_messages(&lines);
        if msgs.is_empty() {
            app.status = tr!("沒有可複製的內容");
            return;
        }
        match message {
            Some(n) if n == 0 || n > msgs.len() => {
                app.status = tr!(
                    "沒有第 {n} 則訊息 (共 {total} 則)",
                    n = n,
                    total = msgs.len()
                );
                return;
            }
            Some(n) => (
                msgs.get(n.saturating_sub(1))
                    .map_or_else(String::new, |m| m.join("\n")),
                tr!("第 {n} 則訊息", n = n),
            ),
            None => {
                let n = msgs.len();
                (
                    msgs.get(n.saturating_sub(1))
                        .map_or_else(String::new, |m| m.join("\n")),
                    tr!("最新訊息 (第 {n} 則)", n = n),
                )
            }
        }
    } else {
        if message.is_some() {
            app.status = tr!("指定訊息編號僅適用於 Transcript 視圖");
            return;
        }
        let text = main_pane_text(app);
        if text.is_empty() {
            app.status = tr!("沒有可複製的內容");
            return;
        }
        (text, tr!("主要區塊"))
    };

    match write_clipboard(&text) {
        Ok(backend) => {
            let lines = text.lines().count().max(1);
            app.status = tr!(
                "已複製{label} {lines} 行 ({backend})",
                label = label,
                lines = lines,
                backend = backend
            );
        }
        Err(e) => app.status = tr!("複製失敗：{e}", e = e),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    struct Terminal<'a> {
        written: &'a Cell<usize>,
        broken: bool,
    }

    impl std::io::Write for Terminal<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if self.broken {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.written.set(self.written.get() + data.len());
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Outcome of a copy, and the bytes the terminal had when the native tool ran and in the end.
    fn both_ways(
        len: usize,
        broken: bool,
        native: Option<ClipBackend>,
    ) -> (Option<ClipBackend>, usize, usize) {
        let sequence = vec![b'x'; len];
        let written = Cell::new(0);
        let mut terminal = Terminal {
            written: &written,
            broken,
        };
        let mut before = 0;
        let backend = copy_both_ways(&sequence, &mut terminal, || {
            before = written.get();
            native
        });
        (backend.ok(), before, written.get())
    }

    #[test]
    fn copy_both_ways_notifies_the_terminal_and_uses_the_native_tool() {
        let tool = Some(ClipBackend::Xclip);
        let osc = Some(ClipBackend::Osc52);
        assert_eq!(both_ways(10, false, tool), (tool, 10, 10));
        assert_eq!(both_ways(10, false, None), (osc, 10, 10));
        assert_eq!(both_ways(10, true, tool), (tool, 0, 0));
        assert_eq!(both_ways(10, true, None), (None, 0, 0));
    }

    #[test]
    fn copy_both_ways_sends_a_long_sequence_only_without_a_native_tool() {
        let tool = Some(ClipBackend::Xclip);
        let max = OSC52_NOTICE_MAX;
        assert_eq!(both_ways(max, false, tool), (tool, max, max));
        assert_eq!(both_ways(max + 1, false, tool), (tool, 0, 0));
        assert_eq!(
            both_ways(max + 1, false, None),
            (Some(ClipBackend::Osc52), 0, max + 1)
        );
    }

    use super::*;

    #[test]
    fn copyable_transcript_excludes_thoughts_and_tools() {
        let raw = [
            "❯ hello".to_string(),
            "⋯ thinking step 1".to_string(),
            "💭 legacy thought".to_string(),
            "▸ Read foo.rs".to_string(),
            "  ✓ ok".to_string(),
            "Here is the answer.".to_string(),
            "Second line.".to_string(),
        ];
        let filtered = copyable_transcript_lines(raw.iter());
        assert_eq!(
            filtered,
            vec!["❯ hello", "Here is the answer.", "Second line."]
        );
        let msgs = transcript_messages(&filtered);
        assert_eq!(
            msgs,
            vec![vec![
                "❯ hello".to_string(),
                "Here is the answer.".to_string(),
                "Second line.".to_string(),
            ]]
        );
    }

    #[test]
    fn copyable_transcript_drops_thought_only_message() {
        let raw = [
            "❯ first".to_string(),
            "⋯ only thinking".to_string(),
            "❯ second".to_string(),
            "actual reply".to_string(),
        ];
        let filtered = copyable_transcript_lines(raw.iter());
        let msgs = transcript_messages(&filtered);
        assert_eq!(
            msgs,
            vec![
                vec!["❯ first".to_string()],
                vec!["❯ second".to_string(), "actual reply".to_string()],
            ]
        );
    }
}
