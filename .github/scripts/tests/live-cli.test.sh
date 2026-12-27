#!/usr/bin/env bash
# SPEC FR-D6 (#1426): .github/scripts/release/live-cli.sh against a fake cargo and fake agent CLIs,
# so nothing is built and no account usage is spent.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/release/live-cli.sh"
mkdir -p "$root/.scratch"
tmp="$(mktemp -d "$root/.scratch/live-cli-test.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAILED: $1" >&2; [ -f "$tmp/out" ] && sed 's/^/  | /' "$tmp/out" >&2; exit 1; }

# Every test file behind the feature is in the list, those in tests/composed/ too, and the list
# names no other.
want="$(cd "$root/ember-units/ember-server/tests" && grep -rlE --include='*.rs' '^#!\[cfg\(feature = "live-cli"\)\]' . | sed 's|.*/||; s|\.rs$||' | LC_ALL=C sort)"
have="$(bash "$script" --list | cut -f1 | LC_ALL=C sort)"
[ "$want" = "$have" ] || fail "the script's list is not the live-cli test files: want [$want] have [$have]"

mkdir -p "$tmp/bin"
for cli in claude codex omp gemini agy; do
  printf '#!/bin/sh\necho "%s 1.2.3"\n' "$cli" > "$tmp/bin/$cli"
done
# Fails the test named in FAKE_FAIL, and runs no test at all for the one named in FAKE_EMPTY.
cat > "$tmp/bin/cargo" <<'F'
#!/bin/sh
echo "$*" >> "$FAKE_LOG"
case " $* " in *" --no-run "*) [ -z "${FAKE_BUILD_FAIL:-}" ]; exit ;; esac
name=; prev=
for a in "$@"; do [ "$prev" = --test ] && name=$a; prev=$a; done
[ "$name" = "${FAKE_FAIL:-}" ] && { echo "test result: FAILED. 0 passed; 1 failed"; exit 101; }
[ "$name" = "${FAKE_EMPTY:-}" ] && { echo "test result: ok. 0 passed; 0 failed"; exit 0; }
echo "test result: ok. 1 passed; 0 failed"
F
chmod +x "$tmp/bin/"*

# run <expected exit> [VAR=value ...] -- [script arguments]
run() {
  local expected="$1" got=0 vars=(FAKE=1); shift
  while [ "$1" != -- ]; do vars+=("$1"); shift; done; shift
  : > "$tmp/cargo.log"; rm -rf "$tmp/record"
  env -u EMBER_CLAUDE_BIN -u EMBER_CODEX_BIN -u EMBER_OMP_BIN -u EMBER_GEMINI_BIN -u EMBER_AGY_BIN \
    PATH="$tmp/bin:/usr/bin:/bin" FAKE_LOG="$tmp/cargo.log" LIVE_CLI_OUT="$tmp/record" "${vars[@]}" \
    /bin/bash "$script" "$@" > "$tmp/out" 2>&1 || got=$?
  [ "$got" = "$expected" ] || fail "exit $got, expected $expected: $*"
}
runs() { grep -cv -- '--no-run' "$tmp/cargo.log" || true; }
count="$(printf '%s\n' "$want" | wc -l | tr -d ' ')"

run 0 --
[ "$(runs)" = "$count" ] || fail "every test runs once"
[ "$(grep -c -- '--no-run' "$tmp/cargo.log")" = 1 ] || fail "one build"
[ "$(grep -c '| passed |' "$tmp/record/summary.md")" = "$count" ] || fail "the summary has every test"
grep -q 'claude 1.2.3' "$tmp/record/summary.md" || fail "the summary has the CLI versions"

run 1 FAKE_FAIL=live_codex --
[ "$(runs)" = "$count" ] || fail "the others still run after a failure"
grep -q 'live_codex.*| FAILED |' "$tmp/record/summary.md" || fail "the summary names the failure"

run 1 FAKE_EMPTY=acp_omp --
grep -q 'acp_omp.*| FAILED |' "$tmp/record/summary.md" || fail "a target that ran no test is not a pass"

run 1 FAKE_BUILD_FAIL=1 --
[ "$(runs)" = 0 ] || fail "nothing runs after a failed build"

run 0 -- --check
[ ! -s "$tmp/cargo.log" ] || fail "--check starts no cargo"

rm "$tmp/bin/gemini"
run 3 --
[ "$(runs)" = $((count - 1)) ] || fail "the tests whose CLI is there still run"
! grep -q -- '--test acp_gemini' "$tmp/cargo.log" || fail "a test without its CLI is not started"
grep -q 'acp_gemini.*| not run: gemini is not installed |' "$tmp/record/summary.md" || fail "the summary says what was not run"
grep -q 'Not a full pass' "$tmp/record/summary.md" || fail "a run without every CLI is not a full pass"
run 1 FAKE_FAIL=live_codex --
run 3 -- --check
[ ! -s "$tmp/cargo.log" ] || fail "--check starts no cargo"
run 3 -- acp_gemini
[ ! -s "$tmp/cargo.log" ] || fail "nothing is built when no CLI is there"
grep -q 'not run: gemini' "$tmp/record/summary.md" || fail "a run of nothing is recorded as that"
run 0 EMBER_GEMINI_BIN="$tmp/bin/omp" -- --check
run 0 -- live_codex
[ "$(runs)" = 1 ] || fail "only the named test runs"
grep -q 'Partial run' "$tmp/record/summary.md" || fail "a partial run says so"
run 2 -- no_such_test

echo "ok: live-cli.sh"
