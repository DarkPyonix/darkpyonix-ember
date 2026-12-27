#!/usr/bin/env bash
# SPEC FR-D6 (#1426): the tests that drive the real agent CLIs, run by the owner on the Mac where
# the CLIs are signed in. A release before 1.0 does not wait for them. No account credential goes into GitHub, so CI only compiles them.
#
# THIS SPENDS ACCOUNT USAGE: every test but live_codex_steer asks a real model.
#
# Usage: live-cli.sh [--list | --check] [<test> ...]
#   (none)    every test
#   <test>    only the tests named; the summary says that it is a partial run
#   --list    the tests, one a line: <test> TAB <CLI> TAB <variable that names another binary>
#   --check   only looks for the CLIs and prints their versions; builds and spends nothing
#
# A test whose CLI is not installed is recorded as "not run" and the others still run. A failed test
# does not stop the others either. Exit codes: 0 every test passed, 1 a test failed, 3 none failed
# but some were not run, which is not a full pass. The folder .scratch/live-cli/<time>/ (LIVE_CLI_OUT names another)
# gets a log for each test and summary.md, which goes into the release notes. The logs hold what the
# agents said and stay on this machine.
# The build uses two jobs (CARGO_BUILD_JOBS).
set -euo pipefail

tab="$(printf '\t')"
tests="live_claude_code${tab}claude${tab}EMBER_CLAUDE_BIN
live_codex${tab}codex${tab}EMBER_CODEX_BIN
live_codex_steer${tab}codex${tab}EMBER_CODEX_BIN
acp_omp${tab}omp${tab}EMBER_OMP_BIN
acp_gemini${tab}gemini${tab}EMBER_GEMINI_BIN
live_antigravity${tab}agy${tab}EMBER_AGY_BIN"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
check=
case "${1:-}" in
  --list) printf '%s\n' "$tests"; exit 0 ;;
  --check) check=1; shift ;;
esac

partial=
if [ "$#" -gt 0 ]; then
  partial=1
  chosen=
  for name in "$@"; do
    row="$(printf '%s\n' "$tests" | grep "^$name$tab")" || { echo "error: no live test $name (see --list)" >&2; exit 2; }
    chosen="$chosen$row
"
  done
  tests="${chosen%?}"
fi

# <test> TAB <CLI version, - when it is not installed> TAB <CLI>, a line each.
missing=0
targets=()
rows=
while IFS="$tab" read -r name cli var; do
  bin="${!var:-$cli}"
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "$name: not run, $cli is not on PATH ($var names another binary)" >&2
    missing=$((missing + 1))
    rows="$rows$name$tab-$tab$cli
"
    continue
  fi
  version="$("$bin" --version </dev/null 2>/dev/null | head -n 1 || true)"
  [ -n "$version" ] || version="unknown version"
  echo "$name: $version"
  targets+=(--test "$name")
  rows="$rows$name$tab$version$tab$cli
"
done <<< "$tests"
if [ -n "$check" ]; then
  [ "$missing" = 0 ] || exit 3
  exit 0
fi

out="${LIVE_CLI_OUT:-$root/.scratch/live-cli/$(date -u +%Y%m%dT%H%M%SZ)}"
mkdir -p "$out"
commit="$(git -C "$root" rev-parse HEAD)"
[ -z "$(git -C "$root" status --porcelain --untracked-files=no)" ] || commit="$commit with local changes"

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
cd "$root/ember-units/ember-server"
[ "${#targets[@]}" = 0 ] || cargo test --locked --features live-cli --no-run "${targets[@]}" </dev/null

{
  echo "### Real agent CLIs"
  echo
  echo "Commit $commit, $(date -u '+%Y-%m-%d %H:%M UTC'), $(uname -sm)."
  [ "$missing" = 0 ] || echo "Not a full pass: $missing test(s) were not run because their CLI is not installed."
  [ -z "$partial" ] || echo "Partial run: not every test, so not the run a release needs."
  echo
  echo "| Test | CLI | Result |"
  echo "| --- | --- | --- |"
} > "$out/summary.md"

failed=0
while IFS="$tab" read -r name version cli; do
  [ -n "$name" ] || continue
  if [ "$version" = - ]; then
    echo "| \`$name\` | $cli | not run: $cli is not installed |" >> "$out/summary.md"
    continue
  fi
  echo "running $name ..."
  result=FAILED
  # A target that ran no test ends with "ok. 0 passed", which is not a pass.
  if cargo test --locked --features live-cli --test "$name" -- --nocapture --test-threads=1 \
    </dev/null > "$out/$name.log" 2>&1 && grep -Eq '^test result: ok\. [1-9][0-9]* passed' "$out/$name.log"; then
    result=passed
  else
    failed=$((failed + 1))
  fi
  echo "  $result ($out/$name.log)"
  echo "| \`$name\` | $version | $result |" >> "$out/summary.md"
done <<< "$rows"

echo
cat "$out/summary.md"
[ "$failed" = 0 ] || { echo "error: $failed live test(s) failed" >&2; exit 1; }
[ "$missing" = 0 ] || { echo "not a full pass: $missing live test(s) were not run" >&2; exit 3; }
