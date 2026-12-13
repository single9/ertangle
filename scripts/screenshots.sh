#!/bin/sh
# Regenerate the README screenshots in docs/images/ from the demo state in
# crates/ertangle-tui/src/screenshots.rs: render HTML with the ignored test, then
# screenshot each page with headless Chrome. Needs Chrome or Chromium and the
# "Hack Nerd Font Mono" font (falls back to DejaVu Sans Mono / Noto Sans Mono CJK).
set -eu

cd "$(dirname "$0")/.."
out="docs/images"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

chrome=""
for c in google-chrome google-chrome-stable chromium chromium-browser /snap/bin/chromium; do
    if command -v "$c" >/dev/null 2>&1; then chrome="$c"; break; fi
done
if [ -z "$chrome" ]; then
    echo "screenshots: Chrome or Chromium not found" >&2
    exit 1
fi
if command -v fc-list >/dev/null 2>&1 && ! fc-list | grep -q "Hack Nerd Font Mono"; then
    echo "screenshots: warning: Hack Nerd Font Mono not installed, using fallback fonts" >&2
fi

ERTANGLE_SCREENSHOT_DIR="$tmp" cargo test -q -p ertangle-tui --lib -- \
    --ignored --exact screenshots::export >/dev/null

size="$(cat "$tmp/size")"
for html in "$tmp"/*.html; do
    name="$(basename "$html" .html)"
    "$chrome" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
        --window-size="$size" --screenshot="$tmp/$name.png" "file://$html" >/dev/null 2>&1
    cp "$tmp/$name.png" "$out/$name.png"
    echo "screenshots: $out/$name.png ($size)"
done
