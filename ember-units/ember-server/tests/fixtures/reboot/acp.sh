#!/bin/sh
# Fake ACP agent for FR-P8: a session kept on disk under its id. `--caps resume` advertises
# session/resume, `--caps load` session/load; a new process that opens the session that way goes on
# where the killed one stopped. Every prompt is answered with "<session id>: message <N>".
for a in "$@"; do
  case "$a" in
    --version) echo "fake-acp 9.9.9"; exit 0 ;;
    resume) caps='"sessionCapabilities":{"resume":{}}' ;;
    load) caps='"loadSession":true' ;;
  esac
done
sid=acp-native
while read -r l; do
  id=$(printf '%s' "$l" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$l" in
    *'"method":"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":1,"agentCapabilities":{'$caps'}}}' ;;
    *'"method":"session/new"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"sessionId":"'$sid'"}}' ;;
    *'"method":"session/resume"'* | *'"method":"session/load"'*)
      sid=$(printf '%s' "$l" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      if [ -f "$sid.history" ]; then echo '{"jsonrpc":"2.0","id":'$id',"result":{}}'
      else echo '{"jsonrpc":"2.0","id":'$id',"error":{"code":-32002,"message":"no session '$sid'"}}'; fi ;;
    *'"method":"session/prompt"'*)
      echo m >> "$sid.history"
      n=$(($(wc -l < "$sid.history")))
      echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"'$sid'","update":{"sessionUpdate":"agent_message_chunk","messageId":"m'$n'","content":{"type":"text","text":"'$sid': message '$n'"}}}}'
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"stopReason":"end_turn"}}' ;;
  esac
done
