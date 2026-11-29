#!/usr/bin/env bash
# SPEC FR-D3: OS differences live in drivers/ember-platform, so unit code has no cfg(target_os).
# Scans non-comment lines of ember-units/*/src for `target_os` (cfg, cfg!, cfg_attr, not(...)).
#
# Known violations are listed in check-no-target-os-in-units.allow (one `path<TAB>count<TAB>#issue`
# per line) until their code moves into the platform driver. A file not on the list must have no
# hit. A listed file must have exactly its count: fewer hits fail too, so the list only shrinks
# (lower the count or delete the line).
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
    : > "$tmp/$t/allow"
    printf '// #[cfg(target_os = "linux")] named in a comment only\nfn f() {}\n' > "$tmp/$t/ember-units/ember-node/src/lib.rs"
  done
  printf '#[cfg(target_os = "macos")]\nfn g() {}\nfn h() -> bool { cfg!(target_os = "windows") }\n' > "$tmp/bad/ember-units/ember-node/src/os.rs"
  CHECK_ROOT="$tmp/ok" ALLOW="$tmp/ok/allow" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: the clean tree was rejected" >&2; exit 1; }
  if CHECK_ROOT="$tmp/bad" ALLOW="$tmp/bad/allow" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
    echo "self-test FAILED: the planted target_os was not detected" >&2
    exit 1
  fi
  # A listed file whose count dropped must also fail (the list only shrinks).
  printf 'ember-units/ember-node/src/os.rs\t5\t#0\n' > "$tmp/bad/allow"
  if CHECK_ROOT="$tmp/bad" ALLOW="$tmp/bad/allow" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
    echo "self-test FAILED: a stale allow-list count was accepted" >&2
    exit 1
  fi
  printf 'ember-units/ember-node/src/os.rs\t2\t#0\n' > "$tmp/bad/allow"
  CHECK_ROOT="$tmp/bad" ALLOW="$tmp/bad/allow" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: an exact allow-list entry was rejected" >&2; exit 1; }
  echo "self-test OK: clean tree passes, planted target_os fails, the allow-list only shrinks"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
allow="${ALLOW:-$here/check-no-target-os-in-units.allow}"
cd "$root"

dirs=()
for d in ember-units/*/src; do
  [ -d "$d" ] && dirs+=("$d")
done
if [ "${#dirs[@]}" -eq 0 ]; then
  echo "no unit sources on this ref; skipping"
  exit 0
fi

counts="$(
  find "${dirs[@]}" -type f -name '*.rs' -print0 \
  | xargs -0 grep -n 'target_os' /dev/null 2>/dev/null \
  | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//' \
  | cut -d: -f1 | sort | uniq -c | awk '{print $2 "\t" $1}' || true
)"

fail=0
while IFS=$'\t' read -r path n; do
  [ -z "$path" ] && continue
  allowed="$(awk -F'\t' -v p="$path" '$1 == p {print $2}' "$allow" 2>/dev/null || true)"
  if [ -z "$allowed" ]; then
    echo "FR-D3 violation: $path has $n target_os line(s); OS code belongs in drivers/ember-platform:" >&2
    grep -n 'target_os' "$path" | grep -vE '^[0-9]+:[[:space:]]*//' >&2 || true
    fail=1
  elif [ "$n" -gt "$allowed" ]; then
    echo "FR-D3 violation: $path has $n target_os line(s), the allow-list permits $allowed" >&2
    fail=1
  elif [ "$n" -lt "$allowed" ]; then
    echo "FR-D3: $path has $n target_os line(s), the allow-list says $allowed; lower the count in $(basename "$allow")" >&2
    fail=1
  fi
done <<< "$counts"

if [ -f "$allow" ]; then
  while IFS=$'\t' read -r path n issue; do
    case "$path" in ''|'#'*) continue ;; esac
    if ! printf '%s\n' "$counts" | awk -F'\t' -v p="$path" '$1 == p {f=1} END {exit !f}'; then
      echo "FR-D3: $path is on the allow-list but has no hit; delete its line from $(basename "$allow")" >&2
      fail=1
    fi
  done < "$allow"
fi

[ "$fail" -eq 0 ] || exit 1
echo "no-target-os-in-units OK: no cfg(target_os) in unit code beyond the allow-list (FR-D3)"
