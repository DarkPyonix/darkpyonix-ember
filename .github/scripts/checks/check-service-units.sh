#!/usr/bin/env bash
# SPEC FR-P6, FR-P9, FR-S8: stopping ember-node or ember-server as a service must not kill what
# outlives it: the terminal keepers a node starts (core `darkpyonix term new`) and the shims that
# hold a server's agents. systemd needs KillMode=process; launchd needs AbandonProcessGroup true.
# Run from the repository root. Shell only.
set -euo pipefail
fail=0
need() { # file pattern message
    [ -f "$1" ] || { echo "error: $1 missing" >&2; fail=1; return; }
    grep -Eq -e "$2" "$1" || { echo "error: $1: $3" >&2; fail=1; }
}
for unit in node server; do
    svc="ember-units/ember-$unit/service/ember-$unit.service"
    plist="ember-units/ember-$unit/service/ember.$unit.plist"
    need "$svc" '^KillMode=process[[:space:]]*$' 'KillMode=process missing (control-group kills what must go on)'
    need "$svc" "^ExecStart=.*ember-$unit" "ExecStart for ember-$unit missing"
    need "$svc" '^EnvironmentFile=' 'EnvironmentFile (the settings) missing'
    need "$plist" '<key>AbandonProcessGroup</key>' 'AbandonProcessGroup key missing'
    if [ -f "$plist" ]; then
        grep -A1 '<key>AbandonProcessGroup</key>' "$plist" | grep -q '<true/>' || { echo "error: $plist: AbandonProcessGroup must be <true/>" >&2; fail=1; }
    fi
    need "$plist" "<string>dev\.darkpyonix\.ember\.$unit</string>" 'Label missing'
    need "$plist" '<key>ProgramArguments</key>' 'ProgramArguments missing'
done
exit "$fail"
