#!/usr/bin/env bash
# SPEC FR-N5 and FR-D2: no letify-link type appears outside the transport module, and iroh is gone.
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
# SPEC FR-D2: the same scan covers every unit and every driver (drivers/ember-platform included),
# so letify-link is reachable only through drivers/ember-network.
#
# SPEC FR-D2 (1): a unit is given an `ember_network::Network` and never builds its own network. In
# the units listed in $network_units, no file under src/ names `Transport::bind` or
# `TransportConfig`, and only the unit's entry names `Network::start` (`entry_of` below).
#
# `--self-test` runs the check on a clean tree that must pass and on planted trees (a driver
# module outside transport/, a unit manifest, a unit that builds its own network) that must fail. `CHECK_ROOT` overrides the root.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "${1:-}" = "--self-test" ]; then
  repo="$(cd "$here/../../.." && pwd)"
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-d2.XXXXXX")"
  trap '[ -n "${tmp:-}" ] && [ -d "$tmp" ] && rm -rf "$tmp"' EXIT
  for t in ok bad-driver bad-unit bad-platform bad-bind bad-config bad-start bad-server bad-client bad-client-start; do
    mkdir -p "$tmp/$t/drivers/ember-network/src/transport" "$tmp/$t/drivers/ember-network/src/hub" \
             "$tmp/$t/drivers/ember-network/tests" "$tmp/$t/drivers/ember-platform/src" \
             "$tmp/$t/ember-units/ember-node/src" "$tmp/$t/ember-units/ember-server/src" \
             "$tmp/$t/ember-units/ember-client/src/app"
    echo 'use letify_link::Link;' > "$tmp/$t/drivers/ember-network/src/transport/mod.rs"
    printf '[dependencies]\nletify-link = "1"\n' > "$tmp/$t/drivers/ember-network/Cargo.toml"
    printf '[features]\nletify = ["ember-network/letify"]\n' > "$tmp/$t/ember-units/ember-node/Cargo.toml"
    echo 'fn main() {}' > "$tmp/$t/ember-units/ember-node/src/lib.rs"
    echo 'fn main() { Network::start(config); }' > "$tmp/$t/ember-units/ember-node/src/main.rs"
    echo 'fn main() { Network::start(config); }' > "$tmp/$t/ember-units/ember-server/src/main.rs"
    echo 'fn prepare() { Network::start(config); }' > "$tmp/$t/ember-units/ember-client/src/app/mod.rs"
  done
  echo 'use letify_link::Link;' > "$tmp/bad-driver/drivers/ember-network/src/hub/mod.rs"
  printf '[dependencies]\nletify-link = "1"\n' > "$tmp/bad-unit/ember-units/ember-node/Cargo.toml"
  echo 'use letify_link::Link;' > "$tmp/bad-platform/drivers/ember-platform/src/lib.rs"
  echo 'fn own() { Transport::bind(config); }' > "$tmp/bad-bind/ember-units/ember-node/src/lib.rs"
  echo 'use ember_network::transport::TransportConfig;' > "$tmp/bad-config/ember-units/ember-node/src/main.rs"
  echo 'fn own() { Network::start(config); }' > "$tmp/bad-start/ember-units/ember-node/src/lib.rs"
  echo 'fn own() { Transport::bind(config); }' > "$tmp/bad-server/ember-units/ember-server/src/lib.rs"
  echo 'fn own() { Transport::bind(config); }' > "$tmp/bad-client/ember-units/ember-client/src/app/mod.rs"
  echo 'fn own() { Network::start(config); }' > "$tmp/bad-client-start/ember-units/ember-client/src/lib.rs"
  CHECK_ROOT="$tmp/ok" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: the clean tree was rejected" >&2; exit 1; }
  for t in bad-driver bad-unit bad-platform bad-bind bad-config bad-start bad-server bad-client bad-client-start; do
    if CHECK_ROOT="$tmp/$t" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
      echo "self-test FAILED: the planted violation in $t was not detected" >&2
      exit 1
    fi
  done
  echo "self-test OK: clean tree passes; letify-link outside transport/ (driver module, unit manifest, other driver) and a unit that builds its own network fail"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
cd "$root"

transport=./drivers/ember-network/src/transport
network_manifest=./drivers/ember-network/Cargo.toml
network_tests=./drivers/ember-network/tests
network_units=(./ember-units/ember-node ./ember-units/ember-server ./ember-units/ember-client)
# The file where a unit starts its network. The app's is src/app/mod.rs: the desktop and the phone
# apps all start there, and a phone app has no main.rs.
entry_of() {
  case "$1" in
    */ember-client) echo "$1/src/app/mod.rs" ;;
    *) echo "$1/src/main.rs" ;;
  esac
}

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

own_network="$(
  for unit in "${network_units[@]}"; do
    [ -d "$unit/src" ] || { echo "$unit/src: missing, so this check would look at nothing"; continue; }
    grep -rnE --include='*.rs' '\bTransport::bind\b|\bTransportConfig\b' "$unit/src" || true
    grep -rnE --include='*.rs' '\bNetwork::start\b' "$unit/src" | grep -v "^$(entry_of "$unit"):" || true
  done
)"
if [ -n "$own_network" ]; then
  echo "FR-D2 violation: a unit builds its own network. It is given an ember_network::Network, which only its entry starts (src/main.rs; src/app/mod.rs in ember-client):" >&2
  echo "$own_network" >&2
  exit 1
fi
echo "transport isolation OK: no iroh dependency, no iroh or letify-link references outside drivers/ember-network/src/transport/; these units build no network of their own: ${network_units[*]}"
