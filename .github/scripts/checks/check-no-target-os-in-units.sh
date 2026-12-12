#!/usr/bin/env bash
# SPEC FR-D3: OS differences live in drivers/ember-platform, so unit code has no cfg(target_os).
# Scans non-comment lines of ember-units/*/src for `target_os` (cfg, cfg!, cfg_attr, not(...)).
# Any hit fails: a unit asks the driver (`ember_platform::os::current()` and the driver's
# modules) instead. There is no allow-list (#1194 moved every former hit into the driver).
#
# `--self-test` runs the check on a planted tree that must fail and a clean tree that must pass.
# `CHECK_ROOT` overrides the repository root (the self-test uses it).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  repo="$(cd "$here/../../.." && pwd)"
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-d3.XXXXXX")"
  trap '[ -n "${tmp:-}" ] && [ -d "$tmp" ] && rm -rf "$tmp"' EXIT
  for t in ok bad; do
    mkdir -p "$tmp/$t/ember-units/ember-node/src"
    printf '// #[cfg(target_os = "linux")] named in a comment only\nfn f() {}\n' > "$tmp/$t/ember-units/ember-node/src/lib.rs"
  done
  printf '#[cfg(target_os = "macos")]\nfn g() {}\nfn h() -> bool { cfg!(target_os = "windows") }\n' > "$tmp/bad/ember-units/ember-node/src/os.rs"
  CHECK_ROOT="$tmp/ok" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: the clean tree was rejected" >&2; exit 1; }
  if CHECK_ROOT="$tmp/bad" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
    echo "self-test FAILED: the planted target_os was not detected" >&2
    exit 1
  fi
  echo "self-test OK: clean tree passes, planted target_os fails"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
cd "$root"

dirs=()
for d in ember-units/*/src; do
  [ -d "$d" ] && dirs+=("$d")
done
if [ "${#dirs[@]}" -eq 0 ]; then
  echo "no unit sources on this ref; skipping"
  exit 0
fi

hits="$(
  find "${dirs[@]}" -type f -name '*.rs' -print0 \
  | xargs -0 grep -n 'target_os' /dev/null 2>/dev/null \
  | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' || true
)"

if [ -n "$hits" ]; then
  echo "FR-D3 violation: cfg(target_os) in unit code; OS code belongs in drivers/ember-platform:" >&2
  echo "$hits" >&2
  exit 1
fi
echo "no-target-os-in-units OK: no cfg(target_os) in unit code (FR-D3)"
