#!/usr/bin/env bash
# SPEC FR-S13: no test and no script puts a key into the OS keystore of the person who runs it.
# ember-server, ember-node and ember-app use that keystore unless `EMBER_KEYSTORE=file` is set.
#
# - A Rust test starts one of them only with `ember_platform::test_support::ember_program`, which
#   sets it. `Command::new(env!("CARGO_BIN_EXE_ember-server"))` fails (also -node and -app). In a
#   file that reads `"EMBER_SERVER_BIN"` (also NODE and APP), every `Command::new` names its program
#   as a string.
# - A script that sets `EMBER_DATA_DIR` for a program sets `EMBER_KEYSTORE` too.
#
# `--self-test` runs the check on planted trees that must fail and a clean tree that must pass.
# `CHECK_ROOT` overrides the repository root (the self-test uses it).
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  repo="$(cd "$here/../../.." && pwd)"
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-s13.XXXXXX")"
  trap '[ -n "${tmp:-}" ] && [ -d "$tmp" ] && rm -rf "$tmp"' EXIT
  for t in ok direct split bin script; do
    mkdir -p "$tmp/$t/ember-units/ember-server/tests" "$tmp/$t/.github/scripts" "$tmp/$t/drivers"
  done
  T=ember-units/ember-server/tests/t.rs
  printf '// Command::new(env!("CARGO_BIN_EXE_ember-server")) in a comment\nlet a = ember_program(env!("CARGO_BIN_EXE_ember-server"));\nlet b = Command::new(env!("CARGO_BIN_EXE_ember-shim"));\nlet c = std::env::var("EMBER_SERVER_BIN");\nlet d = Command::new("kill");\n' > "$tmp/ok/$T"
  printf 'EMBER_DATA_DIR="$d" EMBER_KEYSTORE=file ember-app\n' > "$tmp/ok/.github/scripts/s.sh"
  printf 'let a = Command::new(env!("CARGO_BIN_EXE_ember-server"));\n' > "$tmp/direct/$T"
  printf 'let a = Command::new(\n    env!("CARGO_BIN_EXE_ember-node"),\n);\n' > "$tmp/split/$T"
  printf 'let b = std::env::var("EMBER_NODE_BIN");\nlet a = Command::new(&b);\n' > "$tmp/bin/$T"
  printf 'EMBER_DATA_DIR="$d" ember-app\n' > "$tmp/script/.github/scripts/s.sh"
  CHECK_ROOT="$tmp/ok" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: the clean tree was rejected" >&2; exit 1; }
  for t in direct split bin script; do
    if CHECK_ROOT="$tmp/$t" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
      echo "self-test FAILED: the planted start in '$t' was not detected" >&2
      exit 1
    fi
  done
  echo "self-test OK: the clean tree passes, planted starts fail"
  exit 0
fi

cd "${CHECK_ROOT:-$here/../../..}"

bad="$(
  find ember-units drivers -name target -prune -o -type f -name '*.rs' -print0 2>/dev/null | xargs -0 perl -0777 -ne '
    s{^[ \t]*//.*$}{}mg;
    my $names = /"EMBER_(?:SERVER|NODE|APP)_BIN"/;
    while (/Command::new\(\s*([^\s)]*)/g) {
      my ($arg, $line) = ($1, 1 + (substr($_, 0, $-[0]) =~ tr/\n//));
      next if $arg =~ /^"/;
      print "$ARGV:$line: Command::new($arg\n"
        if $arg =~ /CARGO_BIN_EXE_ember-(?:server|node|app)"/ || ($names && $arg !~ /CARGO_BIN_EXE_/);
    }'
  find .github/scripts ember-units drivers -name target -prune -o -name node_modules -prune -o -name '*.test.sh' -prune \
    -o -name 'check-test-keystore.sh' -prune -o -type f \( -name '*.sh' -o -name '*.py' -o -name '*.mjs' \) -print0 2>/dev/null |
    xargs -0 perl -0777 -ne '
      s{^[ \t]*(?:#|//).*$}{}mg;
      print "$ARGV: sets EMBER_DATA_DIR and not EMBER_KEYSTORE\n" if /\bEMBER_DATA_DIR["\x27]?\]?\s*[=:]/ && !/\bEMBER_KEYSTORE\b/;'
)"

if [ -n "$bad" ]; then
  echo "FR-S13 violation: a program started without EMBER_KEYSTORE=file would put its keys into the OS keystore; use ember_platform::test_support::ember_program:" >&2
  printf '%s\n' "$bad" >&2
  exit 1
fi
echo "test-keystore OK: every test and script starts Ember's programs with their keys in files (FR-S13)"
