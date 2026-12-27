#!/usr/bin/env bash
# SPEC NFR-R1 (#1563): the released ember-ide-webview does not hold the UI toolkit, whose renderer
# made up nearly all of the program.
#
# 1. With the features the release builds it with, no toolkit crate is in its dependency graph.
# 2. The release builds it with those features.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"

manifest=ember-units/ember-client/Cargo.toml
workflow=.github/workflows/publish-release.yml
features=(--no-default-features --features ide-webview)
toolkit_re='^(compose-rust|dioxus-compose)(-.*)?$'

toolkit_crates() {
  cargo tree --locked --manifest-path "$manifest" --target all --edges normal,build --prefix none --format '{p}' "$@" \
    | awk '{print $1}' | sort -u | { grep -E "$toolkit_re" || true; }
}

fail=0
# The app does hold it: an empty answer here means the names above are out of date.
if [ -z "$(toolkit_crates)" ]; then
  echo "error: no toolkit crate found in ember-app's dependency graph; the names in $0 are out of date" >&2
  fail=1
fi
found="$(toolkit_crates "${features[@]}")"
if [ -n "$found" ]; then
  echo "error: ember-ide-webview holds the UI toolkit:" >&2
  echo "$found" >&2
  fail=1
fi
if ! grep -qF -- "cargo build --release --locked ${features[*]} --bin ember-ide-webview" "$workflow"; then
  echo "error: $workflow must build ember-ide-webview with: ${features[*]}" >&2
  fail=1
fi

[ "$fail" -eq 0 ] || exit 1
echo "ide-window-no-toolkit OK: ember-ide-webview is built without the UI toolkit (NFR-R1)"
