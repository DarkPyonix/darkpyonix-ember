#!/usr/bin/env bash
# SPEC FR-D6 (#1426): the tests that drive the real agent CLIs, run before each release on the Mac
# where the CLIs are signed in. No account credential goes into GitHub, so CI only compiles them.
#
# THIS SPENDS ACCOUNT USAGE: every test but live_codex_steer asks a real model.
#
# Usage: live-cli.sh [--list | --check] [<test> ...]
#   (none)    every test; this is the run a release needs
#   <test>    only the tests named; the summary says that it is a partial run
#   --list    the tests, one a line: <test> TAB <CLI> TAB <variable that names another binary>
#   --check   only looks for the CLIs and prints their versions; builds and spends nothing
#
# A missing CLI stops the run before anything is built. A failed test does not stop the others; the
# exit code is 1 when any failed. The folder .scratch/live-cli/<time>/ (LIVE_CLI_OUT names another)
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

# Every CLI is there before anything is built or spent.
missing=0
versions=
while IFS="$tab" read -r name cli var; do
  bin="${!var:-$cli}"
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "error: $name needs $cli, which is not on PATH ($var names another binary)" >&2
    missing=$((missing + 1))
    continue
  fi
  version="$("$bin" --version </dev/null 2>/dev/null | head -n 1 || true)"
  [ -n "$version" ] || version="unknown version"
  echo "$name: $version"
  versions="$versions$name$tab$version
"
done <<< "$tests"
[ "$missing" = 0 ] || exit 1
[ -z "$check" ] || exit 0

out="${LIVE_CLI_OUT:-$root/.scratch/live-cli/$(date -u +%Y%m%dT%H%M%SZ)}"
mkdir -p "$out"
commit="$(git -C "$root" rev-parse HEAD)"
[ -z "$(git -C "$root" status --porcelain --untracked-files=no)" ] || commit="$commit with local changes"

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
cd "$root/ember-units/ember-server"
targets=()
while IFS="$tab" read -r name _; do targets+=(--test "$name"); done <<< "$tests"
cargo test --locked --features live-cli --no-run "${targets[@]}" </dev/null

{
  echo "### Real agent CLIs"
  echo
  echo "Commit $commit, $(date -u '+%Y-%m-%d %H:%M UTC'), $(uname -sm)."
  [ -z "$partial" ] || echo "Partial run: not every test, so not the run a release needs."
  echo
  echo "| Test | CLI | Result |"
  echo "| --- | --- | --- |"
} > "$out/summary.md"

failed=0
while IFS="$tab" read -r name version; do
  [ -n "$name" ] || continue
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
done <<< "$versions"

echo
cat "$out/summary.md"
[ "$failed" = 0 ] || { echo "error: $failed live test(s) failed" >&2; exit 1; }
