#!/bin/sh
# Build the README demo video (target/demo/ertangle-demo.mp4) from the scripted timeline in
# crates/ertangle-tui/src/demo_video.rs: the ignored test writes HTML sheets of frames plus
# their durations, headless Chrome screenshots each sheet, ffmpeg crops the frames apart and
# stitches them with the concat demuxer. Needs Chrome or Chromium, ffmpeg and the
# "Hack Nerd Font Mono" font. Upload the MP4 by hand (see docs/MAINTAINING.md).
set -eu

cd "$(dirname "$0")/.."
out="target/demo"
work="$out/work"
rm -rf "$work"
mkdir -p "$work"

chrome=""
for c in google-chrome google-chrome-stable chromium chromium-browser /snap/bin/chromium; do
    if command -v "$c" >/dev/null 2>&1; then chrome="$c"; break; fi
done
[ -n "$chrome" ] || { echo "demo-video: Chrome or Chromium not found" >&2; exit 1; }
command -v ffmpeg >/dev/null 2>&1 || { echo "demo-video: ffmpeg not found" >&2; exit 1; }

ERTANGLE_DEMO_DIR="$(pwd)/$work" cargo test -q -p ertangle-tui --lib -- \
    --ignored --exact demo_video::export >/dev/null

read -r w h per < "$work/size"
for html in "$work"/sheet_*.html; do
    k="$(basename "$html" .html)"
    "$chrome" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
        --window-size="$w,$((h * per))" --screenshot="$work/$k.png" "file://$(pwd)/$html" \
        >/dev/null 2>&1 &
done
wait

list="$work/list.txt"
: > "$list"
n=0
last=""
while read -r sheet i ms; do
    frame="$work/frame_$(printf %04d "$n").png"
    ffmpeg -v error -y -i "$work/sheet_$sheet.png" \
        -vf "crop=$w:$h:0:$((i * h))" -frames:v 1 "$frame"
    printf "file '%s'\nduration %s\n" "$(basename "$frame")" \
        "$(awk "BEGIN{printf \"%.3f\", $ms/1000}")" >> "$list"
    last="$(basename "$frame")"
    n=$((n + 1))
done < "$work/frames"
# The concat demuxer ignores the last duration unless the last file is listed again.
printf "file '%s'\n" "$last" >> "$list"

ffmpeg -v error -y -f concat -safe 0 -i "$list" \
    -vf "fps=25,format=yuv420p" -c:v libx264 -preset slow -crf 22 -movflags +faststart \
    "$out/ertangle-demo.mp4"
echo "demo-video: $out/ertangle-demo.mp4 ($n distinct frames)"
