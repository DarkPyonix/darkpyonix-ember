#!/usr/bin/env bash
# SPEC FR-D6: every file in ember-units/ember-client/tests/ runs in exactly one test program. The
# crate has `autotests = false`, so cargo runs only what Cargo.toml lists: a file is a module of
# tests/together/*.rs, or a `[[test]]` of its own. One in neither would never run, unnoticed.
#
# `--self-test` runs the check on planted crates. `CHECK_CRATE` names another crate folder.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-client-tests.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT
  plant() {
    mkdir -p "$tmp/$1/tests/together"
    touch "$tmp/$1/tests/a.rs" "$tmp/$1/tests/b.rs"
    printf '#[path = "../a.rs"]\nmod a;\n' > "$tmp/$1/tests/together/all.rs"
    printf 'autotests = false\n[[test]]\npath = "tests/together/all.rs"\n[[test]]\npath = "tests/b.rs"\n' > "$tmp/$1/Cargo.toml"
  }
  for t in ok missing twice unlisted auto; do plant "$t"; done
  touch "$tmp/missing/tests/c.rs"
  printf '[[test]]\npath = "tests/a.rs"\n' >> "$tmp/twice/Cargo.toml"
  touch "$tmp/unlisted/tests/together/more.rs"
  sed -i.bak '/autotests/d' "$tmp/auto/Cargo.toml"
  CHECK_CRATE="$tmp/ok" bash "${BASH_SOURCE[0]}" > /dev/null || { echo "self-test FAILED: the clean crate was rejected" >&2; exit 1; }
  for t in missing twice unlisted auto; do
    if CHECK_CRATE="$tmp/$t" bash "${BASH_SOURCE[0]}" > /dev/null 2>&1; then
      echo "self-test FAILED: '$t' was not detected" >&2
      exit 1
    fi
  done
  echo "self-test OK"
  exit 0
fi

cd "${CHECK_CRATE:-$repo/ember-units/ember-client}"
fail=0
say() { echo "$1" >&2; fail=1; }

grep -qx 'autotests = false' Cargo.toml || say "Cargo.toml has no 'autotests = false': each file would be a program again"
listed="$(sed -n 's/^path = "\(tests\/.*\.rs\)"$/\1/p' Cargo.toml)"
modules="$(sed -n 's/^#\[path = "\.\.\/\([^/]*\.rs\)"\]$/tests\/\1/p' tests/together/*.rs)"
for f in tests/*.rs; do
  n="$(printf '%s\n%s\n' "$listed" "$modules" | grep -cxF "$f" || true)"
  [ "$n" = 1 ] || say "$f is in $n test programs, not 1: add it to a file of tests/together/ (or, when it needs a process of its own, to Cargo.toml as a [[test]])"
done
for f in tests/together/*.rs; do
  printf '%s\n' "$listed" | grep -qxF "$f" || say "$f is not a [[test]] of Cargo.toml"
done
[ "$fail" = 0 ] && echo "every client test file is in one test program"
exit "$fail"
