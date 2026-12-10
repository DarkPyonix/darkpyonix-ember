#!/usr/bin/env bash
# Tests .github/scripts/ci/select-suites.sh (#1421): ci.yml's `suites` input selects whole suite
# names, `all` selects every suite, and an unknown name fails.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/ci/select-suites.sh"

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }

all_true=$'test=true\nose=true\nwindows-preview=true\nvscode-extension=true\nintellij-plugin=true\npreviews=true'

[[ "$(bash "$script" all)" == "$all_true" ]] || fail "all does not select every suite"
ok "all selects every suite"

[[ "$(bash "$script" '')" == "$all_true" ]] || fail "empty input does not select every suite"
ok "an empty input selects every suite"

out="$(bash "$script" 'ose, previews')"
[[ "$out" == $'test=false\nose=true\nwindows-preview=false\nvscode-extension=false\nintellij-plugin=false\npreviews=true' ]] \
  || fail "comma list: $out"
ok "a comma list selects only its suites, spaces ignored"

out="$(bash "$script" 'windows-preview')"
grep -qx 'previews=false' <<< "$out" || fail "windows-preview selected previews"
grep -qx 'test=false' <<< "$out" || fail "windows-preview selected test"
ok "names match whole, not as substrings"

if err="$(bash "$script" 'test,preview' 2>&1 >/dev/null)"; then fail "unknown name accepted"; fi
[[ "$err" == *"unknown CI suite 'preview'"* ]] || fail "no clear error: $err"
ok "an unknown name fails with a clear error"

if bash "$script" ',' 2>/dev/null; then fail "empty list accepted"; fi
ok "a list with no names fails"

# Every suite the script knows has a job in ci.yml gated on its flag, and the input lists it.
ci="$root/.github/workflows/ci.yml"
while IFS='=' read -r name _; do
  grep -q "needs.suites.outputs\[.$name.\] == 'true'" "$ci" || fail "ci.yml has no job gated on $name"
  grep -q "description:.*\b$name\b" "$ci" || fail "ci.yml's suites description does not list $name"
done <<< "$all_true"
ok "every suite has a gated job in ci.yml and is listed in the input"

echo "ci-suites: all tests passed"
