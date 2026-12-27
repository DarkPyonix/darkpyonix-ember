#!/usr/bin/env bash
# SPEC NFR-R1, FR-S8 (#1544): a packed ember-server or ember-node archive holds every program its
# crate builds, and the packed server starts with the programs it looks for beside itself.
#
# The programs are read from the crate (its own name, `src/bin/*.rs` and the `[[bin]]` names), not
# from a list, so a program added later cannot be left out of a release unnoticed.
#
# Usage: check-program-archives.sh <server|node> <archive.tar.gz> [--start]
#   --start  also starts the packed server on a loopback port with a data folder of its own and
#            fails when it does not answer, or runs its agents without the session shim.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
unit="${1:?usage: check-program-archives.sh <server|node> <archive> [--start]}"
archive="${2:?usage: check-program-archives.sh <server|node> <archive> [--start]}"
start="${3:-}"
crate="${EMBER_UNITS_DIR:-$root/ember-units}/ember-$unit"
[ -f "$crate/Cargo.toml" ] || { echo "error: no crate at $crate" >&2; exit 1; }
[ -f "$archive" ] || { echo "error: $archive not found" >&2; exit 1; }

programs() {
    {
        echo "ember-$unit"
        for f in "$crate"/src/bin/*.rs; do [ -f "$f" ] && basename "$f" .rs; done
        awk '/^\[/ { bin = ($0 == "[[bin]]") } bin && /^name *=/ { gsub(/^name *= *"|".*$/, ""); print }' "$crate/Cargo.toml"
    } | LC_ALL=C sort -u
}

work="$(mktemp -d)"
pid=""
cleanup() {
    if [ -n "$pid" ]; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
    rm -rf "$work"
}
trap cleanup EXIT

mkdir "$work/x"
tar -C "$work/x" -xzf "$archive"
dir="$work/x/$(basename "$archive" .tar.gz)"
[ -d "$dir" ] || { echo "error: $archive does not hold the folder $(basename "$archive" .tar.gz)" >&2; exit 1; }

missing=0
for p in $(programs); do
    [ -f "$dir/$p" ] && [ -x "$dir/$p" ] && continue
    echo "error: $(basename "$archive") does not hold the program $p" >&2
    missing=$((missing + 1))
done
[ "$missing" = 0 ] || exit 1
echo "ok: $(basename "$archive") holds $(programs | tr '\n' ' ')"

[ "$start" = --start ] || exit 0
[ "$unit" = server ] || { echo "error: --start is for the server" >&2; exit 1; }
port="${EMBER_CHECK_PORT:-47990}"
if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then echo "error: port $port is in use" >&2; exit 1; fi
log="$work/server.log"
mkdir "$work/home"
env -u EMBER_SESSION_SHIM -u EMBER_SHIM_BIN HOME="$work/home" EMBER_DATA_DIR="$work/data" \
    EMBER_LISTEN="127.0.0.1:$port" EMBER_KEYSTORE=file EMBER_HUB_URL=off NO_COLOR=1 \
    "$dir/ember-server" >"$log" 2>&1 </dev/null &
pid=$!
up=0
for _ in $(seq 1 120); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then up=1; break; fi
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.25
done
if [ "$up" = 0 ]; then
    echo "error: the packed ember-server does not answer on port $port" >&2
    cat "$log" >&2
    exit 1
fi
if grep -q 'session shims off' "$log"; then
    echo "error: the packed ember-server runs without the session shim (FR-S8)" >&2
    exit 1
fi
echo "ok: the packed ember-server starts and runs its agents under ember-shim"
