#!/usr/bin/env bash
# Tests the OSE build matrix in .github/workflows/test-ose.yml and the build plan of
# .github/scripts/ose/build.sh (#1300): every target names a build runner and a run runner,
# darwin-arm64 is built on macos-15-intel (cross) and run on macos-15, a target whose runners
# match gets its live checks in its build job, a cross-built target gets them (smoke test first)
# in the live-cross job on its run runner, cross_matrix holds exactly the cross-built targets, and
# build.sh refuses --smoke for a target its host cannot run.
# Reads files only; needs bash and jq.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
wf="$root/.github/workflows/test-ose.yml"
build="$root/.github/scripts/ose/build.sh"

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }

# The target list is the all='[...]' literal of the "Build matrix" step.
all="$(sed -n "/all='\[/,/\]'/p" "$wf" | sed -e "s/^.*all='//" -e "s/'.*$//")"
jq -e 'type == "array" and length > 0' <<< "$all" >/dev/null || fail "no target list found in $wf"

targets="$(jq -r '.[].target' <<< "$all" | sort | tr '\n' ' ')"
[ "$targets" = "darwin-arm64 darwin-x64 linux-arm64 linux-x64 windows-x64 " ] \
    || fail "target list changed: $targets"
ok "five targets: $targets"

jq -e 'all(.[]; (.build_runner | type == "string" and length > 0) and (.run_runner | type == "string" and length > 0))' <<< "$all" >/dev/null \
    || fail "every target needs build_runner and run_runner"
jq -e 'all(.[]; has("runner") | not)' <<< "$all" >/dev/null \
    || fail "the single runner field is replaced by build_runner and run_runner"
ok "every target has build_runner and run_runner"

runner() { jq -r --arg t "$1" --arg k "$2" '.[] | select(.target == $t) | .[$k]' <<< "$all"; }
[ "$(runner darwin-arm64 build_runner)" = macos-15-intel ] || fail "darwin-arm64 must build on macos-15-intel"
[ "$(runner darwin-arm64 run_runner)" = macos-15 ] || fail "darwin-arm64 must run on macos-15"
ok "darwin-arm64 builds on macos-15-intel and runs on macos-15"

expect() { [ "$(runner "$1" build_runner)" = "$2" ] && [ "$(runner "$1" run_runner)" = "$2" ] || fail "$1 must build and run on $2"; }
expect linux-x64 ubuntu-22.04
expect linux-arm64 ubuntu-22.04-arm
expect darwin-x64 macos-15-intel
expect windows-x64 windows-2022
ok "the other targets build and run on one runner"

# Job bodies: from "  <job>:" to the next top-level job.
job() { sed -n "/^  $1:\$/,/^  [a-z][a-z-]*:\$/p" "$wf"; }
build_job="$(job build)"
cross_job="$(job live-cross)"
action="$root/.github/actions/ose-live/action.yml"
[ -n "$build_job" ] && [ -n "$cross_job" ] || fail "build or live-cross job not found"
[ -f "$action" ] || fail "the ose-live action is missing"

grep -q 'runs-on: \${{ matrix.build_runner }}' <<< "$build_job" || fail "Build must run on matrix.build_runner"
grep -q 'runs-on: \${{ matrix.run_runner }}' <<< "$cross_job" || fail "the cross live checks must run on matrix.run_runner"
ok "Build uses build_runner, the cross live checks use run_runner"

build_cmd="$(grep 'ose/build.sh --target' <<< "$build_job")"
grep -q "matrix.build_runner == matrix.run_runner && '--smoke'" <<< "$build_cmd" \
    || fail "Build passes --smoke only when the build runner can run the target: $build_cmd"
ok "Build smoke-tests only a target its runner can run"

# A target whose runners match runs the live checks in its build job, after the upload.
live_line="$(grep -n 'uses: ./.github/actions/ose-live' <<< "$build_job" | head -1 | cut -d: -f1)"
[ -n "$live_line" ] || fail "the build job does not run the live checks"
grep -q "if: matrix.build_runner == matrix.run_runner && runner.os != 'Windows'" \
    <<< "$(sed -n "$((live_line - 2)),${live_line}p" <<< "$build_job")" \
    || fail "the build job's live checks must run exactly for native Unix targets"
upload_line="$(grep -n 'actions/upload-artifact' <<< "$build_job" | head -1 | cut -d: -f1)"
[ "$upload_line" -lt "$live_line" ] || fail "the archive must be uploaded before the live checks"
ok "a native Unix target is live-checked in its build job"

# The cross job smoke-tests first: the action's smoke step, guarded by its input, comes after the
# unpack and before the first cargo test, and the cross job turns it on.
grep -q 'smoke: "true"' <<< "$cross_job" || fail "the cross live checks must smoke-test the archive"
smoke_line="$(grep -n 'ose/smoke.sh' "$action" | head -1 | cut -d: -f1)"
[ -n "$smoke_line" ] || fail "the ose-live action has no smoke.sh step"
grep -q "if: inputs.smoke == 'true'" <<< "$(sed -n "$((smoke_line - 4)),${smoke_line}p" "$action")" \
    || fail "the action's smoke step must run exactly when asked"
grep -q 'steps.ose.outputs.dir' <<< "$(sed -n "${smoke_line}p" "$action")" \
    || fail "the smoke step must test the unpacked archive"
first_cargo="$(grep -n 'cargo test' "$action" | head -1 | cut -d: -f1)"
unpack="$(grep -n 'id: ose$' "$action" | head -1 | cut -d: -f1)"
[ "$unpack" -lt "$smoke_line" ] && [ "$smoke_line" -lt "$first_cargo" ] \
    || fail "the smoke step must come after the unpack and before the live tests"
ok "a cross-built target is smoke-tested first in its live checks"

# cross_matrix: run the step's own jq filter on the full list.
filter="$(grep -o "cross_matrix=\$(jq -c '[^']*'" "$wf" | sed -e "s/^cross_matrix=\$(jq -c '//" -e "s/'\$//")"
[ -n "$filter" ] || fail "cross_matrix filter not found"
cross="$(jq -c "$filter" <<< "$all" | jq -r '.include[].target' | sort | tr '\n' ' ')"
[ "$cross" = "darwin-arm64 " ] || fail "cross_matrix must hold darwin-arm64 alone: $cross"
ok "cross_matrix holds the cross-built target: $cross"

# build.sh --plan: the cross pair is allowed, --smoke on it is refused, others must match the host.
plan="$(bash "$build" --plan --host darwin-x64 --target darwin-arm64)" || fail "darwin-arm64 on darwin-x64 refused"
grep -qx 'cross=1' <<< "$plan" || fail "darwin-arm64 on darwin-x64 is a cross build: $plan"
grep -qx 'smoke=0' <<< "$plan" || fail "no smoke without --smoke: $plan"
ok "build.sh plans darwin-arm64 on darwin-x64 as a cross build"

if err="$(bash "$build" --plan --host darwin-x64 --target darwin-arm64 --smoke 2>&1)"; then
    fail "build.sh accepted --smoke for a cross build"
fi
grep -q 'cannot run' <<< "$err" || fail "the --smoke refusal must say why: $err"
ok "build.sh refuses --smoke for a target the host cannot run"

plan="$(bash "$build" --plan --host darwin-arm64 --target darwin-arm64 --smoke)" || fail "native darwin-arm64 refused"
grep -qx 'cross=0' <<< "$plan" && grep -qx 'smoke=1' <<< "$plan" || fail "native build keeps its smoke: $plan"
ok "build.sh keeps --smoke for a native build"

for pair in "linux-x64 linux-arm64" "darwin-arm64 darwin-x64" "linux-x64 darwin-arm64"; do
    set -- $pair
    if bash "$build" --plan --host "$1" --target "$2" >/dev/null 2>&1; then
        fail "build.sh accepted $2 on a $1 host"
    fi
done
ok "build.sh refuses every other host and target pair"

echo "all ose-runner-matrix tests passed"
