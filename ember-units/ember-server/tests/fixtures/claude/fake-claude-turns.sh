#!/bin/sh
# Fake `claude` that answers every message with one short turn until its stdin closes (FR-S6).
# Per start it adds a line to ./agent.pids and to ./args.log; per message one to ./stdin.log.
if [ "$1" = "--version" ]; then echo "9.9.9 (Claude Code)"; exit 0; fi
echo $$ >> agent.pids
echo "$@" >> args.log
while read -r line; do
  echo "$line" >> stdin.log
  echo '{"type":"system","subtype":"init","session_id":"fake-session"}'
  echo '{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":1,"output_tokens":1}}'
done
