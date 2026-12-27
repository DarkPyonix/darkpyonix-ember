#!/usr/bin/env bash
# Tests .github/scripts/release/check-program-archives.sh (SPEC NFR-R1, FR-S8, #1544): an archive
# that lacks a program of its crate fails with its name, and so does a server without the shim.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/release/check-program-archives.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }

# pack <unit> <program>...: an archive as publish-release.yml packs it, of stand-in programs.
pack() {
    local unit="$1" name="ember-$1-v0.2.0-linux-x86_64" p; shift
    rm -rf "$work/stage"; mkdir -p "$work/stage/$name"
    for p in "$@"; do cp "$work/program" "$work/stage/$name/$p"; done
    tar -C "$work/stage" -czf "$work/$name.tar.gz" "$name"
    echo "$work/$name.tar.gz"
}
printf '#!/bin/sh\nexit 0\n' > "$work/program"; chmod +x "$work/program"

full="ember-server ember-exec ember-a2a ember-server-cli ember-shim"
bash "$script" server "$(pack server $full)" >/dev/null || fail "a complete server archive refused"
bash "$script" node "$(pack node ember-node ember-server-cli)" >/dev/null || fail "a complete node archive refused"
ok "complete archives pass"

for gone in $full; do
    keep=""; for p in $full; do [ "$p" = "$gone" ] || keep="$keep $p"; done
    if bash "$script" server "$(pack server $keep)" 2>"$work/err" >/dev/null; then fail "an archive without $gone passed"; fi
    grep -q "does not hold the program $gone\$" "$work/err" || fail "$gone not named: $(cat "$work/err")"
done
ok "each missing program fails by name"

a="$(pack server $full)"
if bash "$script" server "$a" --start 2>"$work/err" >/dev/null; then fail "a server that ends at once passed"; fi
grep -q 'does not answer' "$work/err" || fail "$(cat "$work/err")"
ok "a packed server that does not start fails"

# A stand-in server that listens and says what the real one logs.
serve() { # log line
    cat > "$work/program" <<PY
#!/usr/bin/env python3
import os, socket, time
print("$1", flush=True)
host, port = os.environ["EMBER_LISTEN"].split(":")
assert os.environ["EMBER_DATA_DIR"] and "EMBER_SESSION_SHIM" not in os.environ
s = socket.create_server((host, int(port)))
time.sleep(60)
PY
}
port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
serve "WARN ember_server: session shims off; agents stop with the server"
if EMBER_SESSION_SHIM=off EMBER_CHECK_PORT="$port" bash "$script" server "$(pack server $full)" --start 2>"$work/err" >/dev/null; then
    fail "a server without the shim passed"
fi
grep -q 'without the session shim' "$work/err" || fail "$(cat "$work/err")"
serve "INFO ember_server: listening"
EMBER_CHECK_PORT="$port" bash "$script" server "$(pack server $full)" --start >/dev/null || fail "a good server refused"
ok "a packed server without the shim fails, one with it passes"
