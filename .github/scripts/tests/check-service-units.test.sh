#!/usr/bin/env bash
# Tests .github/scripts/checks/check-service-units.sh (SPEC FR-P6, FR-S8): it must fail when a
# service file or a required key is missing, and pass on the real files. Shell only.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/checks/check-service-units.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }
fresh() {
    rm -rf "$work/r"
    for unit in node server; do
        mkdir -p "$work/r/ember-units/ember-$unit"
        cp -R "$root/ember-units/ember-$unit/service" "$work/r/ember-units/ember-$unit/service"
    done
}
run() { (cd "$work/r" && bash "$script" >/dev/null 2>&1); }

# 1. the real files pass
fresh
run || fail "the real files should pass"
ok "the real files pass"

for unit in node server; do
    dir="ember-units/ember-$unit/service"
    # 2. a missing file fails, and 3. so does each key that is removed
    for pair in "ember-$unit.service:KillMode=process" "ember.$unit.plist:AbandonProcessGroup"; do
        f="${pair%%:*}"; key="${pair##*:}"
        fresh; rm "$work/r/$dir/$f"
        run && fail "a missing $f should fail"
        ok "a missing $f fails"
        fresh; grep -v "$key" "$root/$dir/$f" > "$work/r/$dir/$f"
        run && fail "$f without $key should fail"
        ok "$f without $key fails"
    done
done
