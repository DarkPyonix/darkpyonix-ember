#!/usr/bin/env bash
# Runs the shared transcript vectors (ember-units/ember-server/vectors/transcripts/) against the Rust
# importers in ember-units/ember-server/src/history. (The Python half went with ember/proxy, #1184.)
set -euo pipefail
root="$(cd "$(dirname "$0")/../../.." && pwd)"

echo "== ember-units/ember-server (cargo test history)"
(cd "$root/ember-units/ember-server" && cargo test --lib history)
