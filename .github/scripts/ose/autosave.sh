#!/usr/bin/env bash
# SPEC FR-P8 (3) (#1618): unsaved text that comes back in a VS Code window is not written to its file
# while the folder's settings are late or unreadable (autosave/restore.mjs).
#
#   .github/scripts/ose/autosave.sh <unpacked OSE build dir>
#
# Environment: OSE_TERM_PLAYWRIGHT (Playwright version, as in terminals.sh), OSE_AUTOSAVE_CHROMIUM
# (an installed Chromium; none is downloaded then). Needs node (>= 20.11) and npm. Unix only.
set -euo pipefail

dir="${1:?usage: $0 <OSE build dir>}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
server_bin="$(cd "$dir" && pwd)/bin/dpx-ose-server"
[ -x "$server_bin" ] || { echo "FAIL: no server launcher at $server_bin" >&2; exit 1; }

base="${RUNNER_TEMP:-$repo/.scratch/ose-autosave}"
mkdir -p "$base"
work="$(mktemp -d "$base/fr-p8.XXXXXX")"
cleanup() {
  local code=$?
  if [ "$code" != 0 ] && [ -f "$work/server.log" ]; then echo "== editor server log (tail)"; tail -n 40 "$work/server.log"; fi
  rm -rf "$work"
}
trap cleanup EXIT

mkdir -p "$work/pw"
cd "$work/pw"
npm init -y >/dev/null
PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm install --no-audit --no-fund "playwright@${OSE_TERM_PLAYWRIGHT:-1.49.1}" >/dev/null
if [ -z "${OSE_AUTOSAVE_CHROMIUM:-}" ]; then
  if [ "$(uname -s)" = Linux ]; then npx --no-install playwright install --with-deps chromium; else npx --no-install playwright install chromium; fi
fi
OSE_AUTOSAVE_SERVER="$server_bin" OSE_AUTOSAVE_WORK="$work" OSE_AUTOSAVE_PW="$work/pw" node "$here/autosave/restore.mjs"
