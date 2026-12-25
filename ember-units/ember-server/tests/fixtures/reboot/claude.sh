#!/bin/sh
# Fake `claude` for FR-P8: a conversation kept on disk under its session id, as the real CLI keeps
# it, so a new process with --resume=<id> goes on counting where the killed one stopped. Every
# message is answered with "<session id>: message <N>".
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
sid=claude-native
for a in "$@"; do
  case "$a" in --resume=*) sid=${a#--resume=}; [ -f "$sid.history" ] || exit 1 ;; esac
done
while read -r l; do
  case "$l" in
    *'"type":"user"'*)
      echo m >> "$sid.history"
      n=$(($(wc -l < "$sid.history")))
      echo '{"type":"system","subtype":"init","session_id":"'$sid'"}'
      echo '{"type":"assistant","message":{"content":[{"type":"text","text":"'$sid': message '$n'"}]}}'
      echo '{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":1,"output_tokens":1}}' ;;
  esac
done
