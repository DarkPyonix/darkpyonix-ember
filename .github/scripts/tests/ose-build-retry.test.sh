#!/usr/bin/env bash
# Check the OSE build's network retry (#1463): retry_net passes once its command passes, gives up
# after its last attempt with a failure, and build.sh fetches the source and runs npm ci through it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."

ose=.github/scripts/ose
fail() { echo "FAIL: $*" >&2; exit 1; }

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
# No waiting in the test; the waits themselves are checked from the messages below.
export OSE_RETRY_WAIT=0
[ -f "$ose/retry.sh" ] || fail "the retry helper $ose/retry.sh is missing"
# shellcheck source=/dev/null
. "$ose/retry.sh"

# A command that fails twice and then passes: three calls, and retry_net passes.
echo 0 > "$tmp/calls"
flaky() { local n; n=$(($(cat "$tmp/calls") + 1)); echo "$n" > "$tmp/calls"; [ "$n" -ge 3 ]; }
out="$(retry_net "the flaky step" flaky 2>&1)" || fail "retry_net must pass once its command passes"
[ "$(cat "$tmp/calls")" = 3 ] || fail "expected 3 calls, saw $(cat "$tmp/calls")"
grep -q "the flaky step failed (attempt 1 of 4)" <<< "$out" || fail "the first failure is not reported: $out"
grep -q "the flaky step failed (attempt 2 of 4)" <<< "$out" || fail "the second failure is not reported: $out"

# A command that never passes: four calls, then a failure that names the step.
echo 0 > "$tmp/calls"
dead() { echo $(($(cat "$tmp/calls") + 1)) > "$tmp/calls"; return 7; }
if out="$(retry_net "the dead step" dead 2>&1)"; then fail "retry_net must fail when its command never passes"; fi
[ "$(cat "$tmp/calls")" = 4 ] || fail "expected 4 calls, saw $(cat "$tmp/calls")"
grep -q "the dead step failed 4 times" <<< "$out" || fail "giving up is not reported: $out"

# A command that passes at once is called once and says nothing.
echo 0 > "$tmp/calls"
fine() { echo $(($(cat "$tmp/calls") + 1)) > "$tmp/calls"; }
out="$(retry_net "the fine step" fine 2>&1)" || fail "retry_net must pass a passing command"
[ "$(cat "$tmp/calls")" = 1 ] && [ -z "$out" ] || fail "a passing command runs once, silently"

# The default wait grows: 30 s, 60 s, 120 s between the four attempts.
out="$(unset OSE_RETRY_WAIT; sleep() { echo "sleep $1"; }; . "$ose/retry.sh"; retry_net "x" false 2>&1 || true)"
[ "$(grep '^sleep ' <<< "$out" | tr '\n' ' ')" = "sleep 30 sleep 60 sleep 120 " ] || fail "the waits are not 30, 60, 120: $out"

# build.sh uses it for both network steps, and has no other clone or npm ci.
grep -q '^\. "\$here/retry.sh"$' "$ose/build.sh" || fail "build.sh must source retry.sh"
grep -q 'retry_net "the microsoft/vscode clone" clone_source' "$ose/build.sh" || fail "build.sh must clone through retry_net"
grep -q 'retry_net "npm ci" install_modules' "$ose/build.sh" || fail "build.sh must run npm ci through retry_net"
[ "$(grep -c ' clone --depth 1 ' "$ose/build.sh")" = 1 ] || fail "build.sh has one clone, inside clone_source"
[ "$(grep -c '&& npm ci)' "$ose/build.sh")" = 1 ] || fail "build.sh has one npm ci, inside install_modules"

echo "ok: the OSE build retries its source clone and npm ci"
