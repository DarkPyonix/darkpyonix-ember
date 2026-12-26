#!/bin/sh
# Fake `agy` for FR-P8: one process per turn, the conversation kept on disk under its id, so
# --conversation=<id> goes on where the last one stopped. Every prompt is answered with
# "<conversation id>: message <N>". Lists Ember's hook the way agy 1.2.16 does.
if [ "$1" = "--version" ]; then echo "1.2.16"; exit 0; fi
root=""; prompt=""; prev=""; c=agy-native
for a in "$@"; do
  case "$prev" in --add-dir) root="$a" ;; -p) prompt="$a" ;; esac
  case "$a" in --conversation=*) c=${a#--conversation=}; [ -f "$c.history" ] || exit 1 ;; esac
  prev="$a"
done
if [ "$prompt" = "/hooks" ]; then
  hooks="$root/.agents/hooks.json"
  t=$(tr -d ' \n' < "$hooks" | sed -n 's/.*"timeout":\([0-9]*\).*/\1/p')
  printf '{"conversation_id":"","status":"SUCCESS","response":"","command":{"name":"hooks","data":{"hooks":[{"name":"ember-approvals","enabled":true,"source":"%s","actions":[{"event":"PreToolUse","matcher":"*","type":"command","command":"sh","timeout_seconds":%s}]}]}}}\n' "$hooks" "${t:-30}"
  exit 0
fi
echo m >> "$c.history"
n=$(($(wc -l < "$c.history")))
echo '{"event":"init","conversation_id":"'$c'","init":{"model":"m","cwd":".","tools":["run_command"],"permission_mode":"request-review"}}'
echo '{"event":"result","result":{"conversation_id":"'$c'","status":"SUCCESS","response":"'$c': message '$n'","num_turns":1,"usage":{"input_tokens":1,"output_tokens":1}}}'
