#!/usr/bin/env bash
# SPEC FR-D6: the full ember-client test run shows zero ignored tests. Scans non-comment lines of
# ember-units/ember-client/src and tests for `#[ignore`. A hit passes only as a recorded wait: its
# reason starts `SPEC <ID> wait:` and docs/SPEC.md has a row `| **<ID>** |`. Anything else fails:
# a test that needs a real OSE build is a `live-ose` feature target, a child-process body runs
# from a `harness = false` binary.
#
# `--self-test` runs the check on planted trees that must fail and clean trees that must pass.
# `CHECK_ROOT` overrides the repository root (the self-test uses it).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  repo="$(cd "$here/../../.." && pwd)"
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-d6.XXXXXX")"
  trap '[ -n "${tmp:-}" ] && [ -d "$tmp" ] && rm -rf "$tmp"' EXIT
  for t in ok wait bad badid; do
    mkdir -p "$tmp/$t/ember-units/ember-client/src" "$tmp/$t/ember-units/ember-client/tests" "$tmp/$t/docs"
    printf '| **FR-Z1** | a wait on a toolkit fix |\n' > "$tmp/$t/docs/SPEC.md"
    printf '// #[ignore] named in a comment only\n#[test]\nfn f() {}\n' > "$tmp/$t/ember-units/ember-client/src/lib.rs"
  done
  printf '#[test]\n#[ignore = "SPEC FR-Z1 wait: the toolkit fix"]\nfn w() {}\n' > "$tmp/wait/ember-units/ember-client/tests/w.rs"
  printf '#[test]\n#[ignore = "needs a server"]\nfn g() {}\n' > "$tmp/bad/ember-units/ember-client/tests/g.rs"
  printf '#[test]\n#[ignore]\nfn h() {}\n' > "$tmp/bad/ember-units/ember-client/src/h.rs"
  printf '#[test]\n#[ignore = "SPEC FR-Z9 wait: no such row"]\nfn i() {}\n' > "$tmp/badid/ember-units/ember-client/tests/i.rs"
  for t in ok wait; do
    CHECK_ROOT="$tmp/$t" bash "${BASH_SOURCE[0]}" >/dev/null \
      || { echo "self-test FAILED: the clean tree '$t' was rejected" >&2; exit 1; }
  done
  for t in bad badid; do
    if CHECK_ROOT="$tmp/$t" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
      echo "self-test FAILED: the planted ignore in '$t' was not detected" >&2
      exit 1
    fi
  done
  echo "self-test OK: clean trees pass, planted ignores fail"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
cd "$root"

dirs=()
for d in ember-units/ember-client/src ember-units/ember-client/tests; do
  [ -d "$d" ] && dirs+=("$d")
done
if [ "${#dirs[@]}" -eq 0 ]; then
  echo "no ember-client sources on this ref; skipping"
  exit 0
fi

hits="$(
  find "${dirs[@]}" -type f -name '*.rs' -print0 \
  | xargs -0 grep -n '#\[ignore' /dev/null 2>/dev/null \
  | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' || true
)"

bad=""
while IFS= read -r line; do
  [ -n "$line" ] || continue
  id="$(printf '%s\n' "$line" | sed -nE 's/.*#\[ignore[[:space:]]*=[[:space:]]*"SPEC ([A-Z]+-[A-Za-z0-9.]+) wait:.*/\1/p')"
  if [ -n "$id" ] && grep -qF "| **$id** |" docs/SPEC.md 2>/dev/null; then
    continue
  fi
  bad="$bad$line"$'\n'
done <<< "$hits"

if [ -n "$bad" ]; then
  echo "FR-D6 violation: an ignored test that is not a SPEC-recorded wait (reason \"SPEC <ID> wait: ...\"):" >&2
  printf '%s' "$bad" >&2
  exit 1
fi
echo "no-ignored-tests OK: no ignored test in ember-client outside a SPEC-recorded wait (FR-D6)"
