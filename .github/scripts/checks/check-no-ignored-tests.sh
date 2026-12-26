#!/usr/bin/env bash
# SPEC FR-D6: the full `cargo test` of every unit (ember-units/*/) and driver (drivers/*/) shows
# zero ignored tests. Scans non-comment lines of each crate's src and tests.
#
# - A doc example fenced ```ignore (or ```rust,ignore) always fails: cargo test reports it as
#   ignored; an example that is not code is fenced ```text.
# - `#[ignore` passes only as a recorded wait: its reason starts `SPEC <ID> wait:`.
# - A test behind the feature `live-cli` (a real agent CLI, ember-server; run before each release by
#   .github/scripts/release/live-cli.sh) passes only when the nearest non-blank line above its
#   `#[cfg(feature = "live-cli")]` or `#![cfg(feature = "live-cli")]` is a comment
#   `// SPEC <ID> release run: <reason>`.
# docs/SPEC.md must have a row `| **<ID>** |` whose text says `<ID> wait:` or `<ID> release run:`,
# the same words as the test.
# Anything else fails: a test that needs a real OSE build is a `live-ose` feature target, a
# measurement is a `measure` feature target with its bound asserted, a child-process body runs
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
  for t in ok wait live bad badid driver nowait liveid livebare livewait doc; do
    mkdir -p "$tmp/$t/ember-units/ember-client/src" "$tmp/$t/ember-units/ember-server/tests" \
      "$tmp/$t/drivers/ember-network/tests" "$tmp/$t/docs"
    printf '| **FR-Z1** | a feature | FR-Z1 wait: a toolkit fix |\n| **FR-Z2** | no wait here |\n| **FR-Z3** | FR-Z3 release run: a login |\n' > "$tmp/$t/docs/SPEC.md"
    printf '// #[ignore] named in a comment only\n#[test]\nfn f() {}\n' > "$tmp/$t/ember-units/ember-client/src/lib.rs"
  done
  printf '#[test]\n#[ignore = "SPEC FR-Z1 wait: the toolkit fix"]\nfn w() {}\n' > "$tmp/wait/ember-units/ember-server/tests/w.rs"
  printf '//! A live test.\n// SPEC FR-Z3 release run: a login\n\n#![cfg(feature = "live-cli")]\n' > "$tmp/live/ember-units/ember-server/tests/l.rs"
  printf '// SPEC FR-Z3 release run: a login\n#[cfg(feature = "live-cli")]\n#[test]\nfn l() {}\n' >> "$tmp/live/ember-units/ember-server/tests/l2.rs"
  printf '#[test]\n#[ignore = "needs a server"]\nfn g() {}\n' > "$tmp/bad/ember-units/ember-server/tests/g.rs"
  printf '#[test]\n#[ignore]\nfn h() {}\n' > "$tmp/bad/ember-units/ember-client/src/h.rs"
  printf '#[test]\n#[ignore = "SPEC FR-Z9 wait: no such row"]\nfn i() {}\n' > "$tmp/badid/ember-units/ember-client/src/i.rs"
  printf '#[tokio::test]\n#[ignore = "measurement"]\nasync fn m() {}\n' > "$tmp/driver/drivers/ember-network/tests/m.rs"
  printf '#[test]\n#[ignore = "SPEC FR-Z2 wait: the row does not say so"]\nfn n() {}\n' > "$tmp/nowait/ember-units/ember-server/tests/n.rs"
  printf '// SPEC FR-Z9 release run: no such row\n#![cfg(feature = "live-cli")]\n' > "$tmp/liveid/ember-units/ember-server/tests/l.rs"
  printf '// SPEC FR-Z1 release run: the row says wait\n#![cfg(feature = "live-cli")]\n' > "$tmp/livewait/ember-units/ember-server/tests/l.rs"
  printf '#[cfg(feature = "live-cli")]\n#[test]\nfn b() {}\n' > "$tmp/livebare/ember-units/ember-server/tests/b.rs"
  printf '/// An example.\n///\n/// ```ignore\n/// f();\n/// ```\npub fn d() {}\n' > "$tmp/doc/ember-units/ember-client/src/d.rs"
  printf '/// An example.\n///\n/// ```text\n/// f();\n/// ```\npub fn d() {}\n' >> "$tmp/ok/ember-units/ember-client/src/lib.rs"
  for t in ok wait live; do
    CHECK_ROOT="$tmp/$t" bash "${BASH_SOURCE[0]}" >/dev/null \
      || { echo "self-test FAILED: the clean tree '$t' was rejected" >&2; exit 1; }
  done
  for t in bad badid driver nowait liveid livebare livewait doc; do
    if CHECK_ROOT="$tmp/$t" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
      echo "self-test FAILED: the planted ignore in '$t' was not detected" >&2
      exit 1
    fi
  done
  echo "self-test OK: clean trees pass, planted ignores and unrecorded live tests fail"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
cd "$root"

dirs=()
for crate in ember-units/*/ drivers/*/; do
  for sub in src tests; do
    [ -d "$crate$sub" ] && dirs+=("${crate%/}/$sub")
  done
done
if [ "${#dirs[@]}" -eq 0 ]; then
  echo "no unit or driver sources on this ref; skipping"
  exit 0
fi

# docs/SPEC.md has the row of `$1` and the row says `<ID> $2:`.
recorded() {
  local id="$1"
  [ -n "$id" ] && grep -F "| **$id** |" docs/SPEC.md 2>/dev/null | grep -qF "$id $2:"
}

# One line per hit: `<file>:<line>:<SPEC id or empty>:<wait or release run>:<text>`. A comment line is never a hit;
# for a live-cli gate the id comes from the nearest non-blank line above it.
hits="$(
  find "${dirs[@]}" -type f -name '*.rs' -print0 | sort -z | xargs -0 awk '
    FNR == 1 { prev = "" }
    {
      line = $0
      if (line ~ /^[[:space:]]*\/\/[\/!][[:space:]]*```[a-z_,]*ignore/) {
        # a doc example cargo test reports as ignored; one that is not code is a `text` block
        print FILENAME ":" FNR "::wait:" line " (a doc example marked ignore: mark it text or make it run)"
      } else if (line ~ /^[[:space:]]*\/\//) {
        # comment
      } else if (index(line, "#[ignore") > 0) {
        id = ""
        if (match(line, /#\[ignore[[:space:]]*=[[:space:]]*"SPEC [A-Z]+-[A-Za-z0-9.]+ wait:/)) {
          id = substr(line, RSTART, RLENGTH); sub(/.*"SPEC /, "", id); sub(/ wait:$/, "", id)
        }
        print FILENAME ":" FNR ":" id ":wait:" line
      } else if (line ~ /#!?\[cfg\(feature[[:space:]]*=[[:space:]]*"live-cli"\)\]/) {
        id = ""
        if (match(prev, /^[[:space:]]*\/\/ SPEC [A-Z]+-[A-Za-z0-9.]+ release run:/)) {
          id = substr(prev, RSTART, RLENGTH); sub(/.*SPEC /, "", id); sub(/ release run:$/, "", id)
        }
        print FILENAME ":" FNR ":" id ":release run:" line " (needs a \"// SPEC <ID> release run:\" line above it and a SPEC row that says so)"
      }
      if (line ~ /[^[:space:]]/) prev = line
    }'
)"

bad=""
while IFS= read -r hit; do
  [ -n "$hit" ] || continue
  id="$(printf '%s\n' "$hit" | cut -d: -f3)"
  recorded "$id" "$(printf '%s\n' "$hit" | cut -d: -f4)" || bad="$bad$hit"$'\n'
done <<< "$hits"

if [ -n "$bad" ]; then
  echo "FR-D6 violation: an ignored test that is not a SPEC-recorded wait, or a live-cli test that is not a SPEC-recorded release run:" >&2
  printf '%s' "$bad" >&2
  exit 1
fi
echo "no-ignored-tests OK: no ignored test in ember-units or drivers outside a SPEC-recorded wait, and every live-cli test is a recorded release run (FR-D6)"
