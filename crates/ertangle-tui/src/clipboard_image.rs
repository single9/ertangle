//! Clipboard images: format detection, `file://` lists, private temp files and per-OS probes.

use std::path::{Path, PathBuf};
use tr::tr;

/// Decode `%XX` escapes as used in `file://` URIs; malformed escapes are kept verbatim.
pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b.get(i) == Some(&b'%') && i + 2 < b.len() {
            if let Some(sub) = s.get(i + 1..i + 3) {
                if let Ok(v) = u8::from_str_radix(sub, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        if let Some(&byte) = b.get(i) {
            out.push(byte);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Detect a supported image format from its magic bytes and return the matching file extension.
pub(crate) fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("webp")
    } else {
        None
    }
}

/// Return the first `file://` entry of a `text/uri-list` payload that points to an existing local image.
pub(crate) fn uri_list_image(list: &str) -> Option<PathBuf> {
    list.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // Only an empty or `localhost` authority refers to this machine.
        .map(|l| l.strip_prefix("localhost").unwrap_or(l))
        .filter(|l| l.starts_with('/'))
        .map(|l| PathBuf::from(percent_decode(l)))
        .find(|p| is_image_file(p))
}

fn is_image_file(path: &Path) -> bool {
    use std::io::Read;
    // `is_file` first: opening a FIFO would block the UI.
    if !path.is_file() {
        return false;
    }
    let mut head = Vec::with_capacity(12);
    std::fs::File::open(path)
        .and_then(|f| f.take(12).read_to_end(&mut head))
        .is_ok()
        && image_ext(&head).is_some()
}

/// Directory for temporary clipboard images: `XDG_RUNTIME_DIR` when usable, else the system temp dir.
fn clip_base_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn clip_path(base_dir: &Path, ext: &str) -> PathBuf {
    base_dir.join(format!("ertangle-{}.{ext}", ertangle_core::new_id("clip")))
}

/// Create a new file readable only by the current user; fails if the path already exists.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Save image bytes under `base_dir`, choosing the extension from the content.
/// Returns `Ok(None)` when the bytes are not a supported image.
pub(crate) fn save_image(base_dir: &Path, bytes: &[u8]) -> Result<Option<PathBuf>, String> {
    use std::io::Write;
    let Some(ext) = image_ext(bytes) else {
        return Ok(None);
    };
    let path = clip_path(base_dir, ext);
    create_private(&path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| tr!("寫入暫存圖片失敗：{e}", e = e))?;
    Ok(Some(path))
}

/// Linux clipboard lookup. `fetch` runs a clipboard tool and returns its stdout on success.
pub(crate) fn linux_clipboard_image(
    base_dir: &Path,
    fetch: impl Fn(&str, &[&str]) -> Option<Vec<u8>>,
) -> Result<Option<PathBuf>, String> {
    const TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "text/uri-list"];
    for mime in TYPES {
        let attempts: [(&str, &[&str]); 2] = [
            ("wl-paste", &["--type", mime]),
            ("xclip", &["-selection", "clipboard", "-t", mime, "-o"]),
        ];
        for (bin, args) in attempts {
            let Some(out) = fetch(bin, args) else {
                continue;
            };
            let found = if mime == "text/uri-list" {
                uri_list_image(&String::from_utf8_lossy(&out))
            } else {
                save_image(base_dir, &out)?
            };
            if found.is_some() {
                return Ok(found);
            }
        }
    }
    Ok(None)
}

fn command_stdout(bin: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = std::process::Command::new(bin)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Run a helper that writes the clipboard image into a pre-created private file.
/// The file is removed unless it ends up holding a supported image.
fn capture_to_file(
    base_dir: &Path,
    ext: &str,
    run: impl FnOnce(&Path) -> bool,
) -> Result<Option<PathBuf>, String> {
    let path = clip_path(base_dir, ext);
    create_private(&path).map_err(|e| tr!("寫入暫存圖片失敗：{e}", e = e))?;
    let ok = run(&path) && is_image_file(&path);
    // Helpers that replace the file atomically would drop the original mode.
    #[cfg(unix)]
    let ok = ok && {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_ok()
    };
    if ok {
        return Ok(Some(path));
    }
    // Best-effort cleanup: a leftover empty temp file is harmless.
    let _ = std::fs::remove_file(&path);
    Ok(None)
}

/// Parse the output of `POSIX path of (the clipboard as «class furl»)`: the path of a
/// Finder-copied file, accepted only when it is a supported local image.
pub(crate) fn furl_image(stdout: &[u8]) -> Option<PathBuf> {
    let text = std::str::from_utf8(stdout).ok()?;
    // Only the line terminator is stripped: file names may end in spaces.
    let path = PathBuf::from(text.trim_end_matches(['\r', '\n']));
    (path.is_absolute() && is_image_file(&path)).then_some(path)
}

/// macOS clipboard lookup: a Finder-copied image file, then `pngpaste` when installed,
/// otherwise image data through the built-in `osascript`.
fn macos_clipboard_image(base_dir: &Path) -> Result<Option<PathBuf>, String> {
    const FURL: &str = "POSIX path of (the clipboard as «class furl»)";
    if let Some(path) = command_stdout("osascript", &["-e", FURL]).and_then(|o| furl_image(&o)) {
        return Ok(Some(path));
    }
    let found = capture_to_file(base_dir, "png", |p| {
        run_quiet(std::process::Command::new("pngpaste").arg(p))
    })?;
    if found.is_some() {
        return Ok(found);
    }
    for (class, ext) in [("«class PNGf»", "png"), ("JPEG picture", "jpg")] {
        let read = format!("set d to the clipboard as {class}");
        let script = [
            "on run argv",
            read.as_str(),
            "set f to open for access (POSIX file (item 1 of argv)) with write permission",
            "set eof f to 0",
            "write d to f",
            "close access f",
            "end run",
        ];
        let found = capture_to_file(base_dir, ext, |p| {
            let mut cmd = std::process::Command::new("osascript");
            for line in script {
                cmd.args(["-e", line]);
            }
            // The path is passed as an argument so it is never interpreted as script source.
            run_quiet(cmd.arg(p))
        })?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn run_quiet(cmd: &mut std::process::Command) -> bool {
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Grab an image from the system clipboard and return a local path to it
/// (a private temp file, or the original file when the clipboard holds a `file://` URI).
pub(crate) fn clipboard_image() -> Result<PathBuf, String> {
    let base_dir = clip_base_dir();
    if cfg!(target_os = "macos") {
        macos_clipboard_image(&base_dir)?.ok_or_else(|| tr!("剪貼簿裡沒有圖片 (支援 PNG 與 JPEG)"))
    } else {
        linux_clipboard_image(&base_dir, command_stdout)?
            .ok_or_else(|| tr!("剪貼簿裡沒有圖片 (需要 wl-paste 或 xclip)"))
    }
}
