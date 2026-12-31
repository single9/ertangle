#!/bin/sh
# 假的 claude stream-json agent：每收到一行 stdin 就回一段輸出與 result。
# 帶 `--resume <id>` 啟動時，`init` 回報同一個 id，並多輸出一行 `resumed <id>`。
sid="fake-new"
resumed=""
suggest=""
if [ "$1" = "--help" ]; then
  echo "Usage: claude [options]"
  if [ -z "$FAKE_CLAUDE_NO_SUGGESTIONS" ]; then
    echo "  --prompt-suggestions [value]"
  fi
  exit 0
fi
while [ $# -gt 0 ]; do
  if [ "$1" = "--prompt-suggestions=true" ]; then
    suggest=1
  fi
  if [ "$1" = "--resume" ]; then
    sid="$2"
    resumed="resumed $2\\n"
    shift
  fi
  shift
done
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*)
      printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ertangle-init","response":{"commands":[{"name":"compact","description":"Summarize the conversation","argumentHint":"<focus>"},{"name":"context"}]}}}'
      continue
      ;;
    *'"subtype":"generate_session_title"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
      case "$line" in
        *title-silent*) ;;
        *title-error*)
          printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"'"$id"'","error":"Unsupported control request subtype"}}'
          ;;
        *)
          printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"'"$id"'","response":{"title":"Fake title"}}}'
          ;;
      esac
      continue
      ;;
  esac
  printf '%s\n' '{"type":"system","subtype":"init","session_id":"'"$sid"'","model":"fake-model","tools":[]}'
  printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"'"$resumed"'pong from fake\n"}}}'
  printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.25,"usage":{"input_tokens":3,"output_tokens":4}}'
  if [ -n "$suggest" ]; then
    printf '%s\n' '{"type":"prompt_suggestion","suggestion":"   "}'
    printf '%s\n' '{"type":"prompt_suggestion","suggestion":" run the tests "}'
  fi
  case "$line" in
    *bgtask*)
      # A background task finished after the turn: Claude starts a turn by itself, without a prompt.
      sleep 0.3
      printf '%s\n' '{"type":"system","subtype":"task_notification","task_id":"t1","status":"completed"}'
      printf '%s\n' '{"type":"system","subtype":"init","session_id":"'"$sid"'","model":"fake-model","tools":[]}'
      printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"task finished\n"}}}'
      printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.5,"usage":{"input_tokens":6,"output_tokens":8}}'
      ;;
  esac
done
