#!/usr/bin/env bash
# SPEC FR-N5: no letify-link type appears outside the transport module, and iroh is gone.
# The network driver is one crate, drivers/ember-network/ (INTENT D58), and the transport is its
# module drivers/ember-network/src/transport/. Fails if "letify-link" or "letify_link" is
# mentioned in a .rs file outside that folder, or in a Cargo.toml other than
# drivers/ember-network/Cargo.toml (the one manifest that depends on it). The backend feature
# `letify` that the server, node and client crates pass through to ember-network is the one
# allowed mention elsewhere: a Cargo feature name, not a type.
# The transport's own integration tests (drivers/ember-network/tests/) may say "letify-link" in
# prose, because they describe the backend they run against; the Rust path `letify_link` is
# refused there too.
# The legacy iroh backend is removed (#1163): iroh may not be a dependency of any crate, the
# network crate included, and no .rs file outside drivers/ember-network/src/transport/ may name it.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
cd "$root"

transport=./drivers/ember-network/src/transport
network_manifest=./drivers/ember-network/Cargo.toml
network_tests=./drivers/ember-network/tests

hits="$(
  find . \
    \( -path "$transport" -o -path ./.git -o -path '*/target' -o -path ./.claude -o -path ./.scratch -o -path '*/node_modules' \) -prune -o \
    -type f -name '*.rs' -print0 \
  | xargs -0 grep -n -i -w 'iroh' /dev/null 2>/dev/null || true
)"
# No crate depends on iroh any more (#1163), the network crate included.
hits_dep="$(
  find . \
    \( -path ./.git -o -path '*/target' -o -path ./.claude -o -path ./.scratch -o -path '*/node_modules' \) -prune -o \
    -type f -name 'Cargo.toml' -print0 \
  | xargs -0 grep -n -i -E '(^|[^_a-z])iroh([-_][a-z]+)?[[:space:]]*=' /dev/null 2>/dev/null || true
)"
# Also catch iroh-* crate names and iroh_* paths (word-boundary misses "iroh_relay").
hits2="$(
  find . \
    \( -path "$transport" -o -path ./.git -o -path '*/target' -o -path ./.claude -o -path ./.scratch -o -path '*/node_modules' \) -prune -o \
    -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -print0 \
  | xargs -0 grep -n -i -E 'iroh[-_]' /dev/null 2>/dev/null || true
)"
# letify-link: the crate name or its Rust path. The pass-through feature (`letify = [...]`) does
# not match: it names the Cargo feature, not the library.
hits3="$(
  find . \
    \( -path "$transport" -o -path "$network_tests" -o -path "$network_manifest" -o -path ./.git -o -path '*/target' -o -path ./.claude -o -path ./.scratch -o -path '*/node_modules' \) -prune -o \
    -type f \( -name '*.rs' -o -name 'Cargo.toml' \) -print0 \
  | xargs -0 grep -n -i -E 'letify[-_]link' /dev/null 2>/dev/null || true
)"
# The network crate's tests: prose may name the backend, code may not.
hits4="$(
  find "$network_tests" -type f -name '*.rs' -print0 \
  | xargs -0 grep -n -E 'letify_link' /dev/null 2>/dev/null || true
)"
all="$(printf '%s\n%s\n%s\n%s\n%s\n' "$hits" "$hits_dep" "$hits2" "$hits3" "$hits4" | sed '/^$/d' | sort -u)"

if [ -n "$all" ]; then
  echo "FR-N5 violation: iroh referenced (removed, #1163) or letify-link outside drivers/ember-network/src/transport/ (use ember_network::transport's API):" >&2
  echo "$all" >&2
  exit 1
fi
echo "transport isolation OK: no iroh dependency, no iroh or letify-link references outside drivers/ember-network/src/transport/"
