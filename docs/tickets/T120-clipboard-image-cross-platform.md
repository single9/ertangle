# T120: Cross-platform TUI clipboard image paste and macOS `pbcopy`

Priority: P2 / Scope: `ertangle-tui` / Depends on: T52

## Problem

`Ctrl-V` image paste only worked for PNG on Linux and only inside an input mode. macOS had neither image paste nor a native copy backend.

## Evidence

- `crates/ertangle-tui/src/attach.rs` `clipboard_image` requested `image/png` from `wl-paste` / `xclip` only.
- `crates/ertangle-tui/src/input.rs` handled `Ctrl-V` only in `Prompt`, `Spawn` and `Message` modes.
- `crates/ertangle-tui/src/clipboard.rs` `write_clipboard` had no `pbcopy` backend.

## Analysis / decisions

- Image formats are verified by magic bytes; the extension follows the content.
- A `text/uri-list` entry is used in place (no copy) when it is an existing local image.
- Some terminals send an empty bracketed paste when the clipboard holds an image, so input modes fall back to the clipboard image.
- Not confirmed: manual verification on a real macOS machine and on real Wayland / X11 desktops.

## Implementation

- `attach.rs`: `image_ext`, `uri_list_image`, `linux_clipboard_image`, and a macOS path using `pngpaste`, then `osascript`.
- `input.rs`: `paste_clipboard_image` shared by `Ctrl-V` (including `Normal` mode) and empty paste.
- `clipboard.rs`: `ClipBackend::Pbcopy`, tried first on local macOS.

## Acceptance criteria

- PNG, JPEG, WebP and local image file URIs paste as `@path` on Linux; temp files have mode `0600`.
- `Ctrl-V` in `Normal` mode opens the prompt on success and only reports an error otherwise.
- Copying on local macOS uses `pbcopy`.
