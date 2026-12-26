#!/bin/sh
# Fake `codex app-server` for FR-P8: a thread kept on disk under its id, so `thread/resume` in a
# new process goes on where the killed one stopped. Every message is answered with
# "<thread id>: message <N>".
if [ "$1" = "--version" ]; then echo "codex-cli 9.9.9"; exit 0; fi
tid=codex-native
while read -r l; do
  id=$(printf '%s' "$l" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$l" in
    *'"method":"initialize"'*) echo '{"id":'$id',"result":{"userAgent":"fake"}}' ;;
    *'"method":"thread/start"'*) echo '{"id":'$id',"result":{"thread":{"id":"'$tid'"}}}' ;;
    *'"method":"thread/resume"'*)
      tid=$(printf '%s' "$l" | sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
      if [ -f "$tid.history" ]; then echo '{"id":'$id',"result":{"thread":{"id":"'$tid'"}}}'
      else echo '{"id":'$id',"error":{"code":-32600,"message":"no rollout found for thread id '$tid'"}}'; fi ;;
    *'"method":"turn/start"'*)
      echo m >> "$tid.history"
      n=$(($(wc -l < "$tid.history")))
      turn='"threadId":"'$tid'","turn":{"id":"turn-'$n'"'
      echo '{"id":'$id',"result":{"turn":{"id":"turn-'$n'"}}}'
      echo '{"method":"turn/started","params":{'$turn'}}}'
      echo '{"method":"item/completed","params":{"threadId":"'$tid'","turnId":"turn-'$n'","item":{"type":"agentMessage","id":"m'$n'","text":"'$tid': message '$n'"}}}'
      echo '{"method":"turn/completed","params":{'$turn',"status":"completed"}}}' ;;
  esac
done
