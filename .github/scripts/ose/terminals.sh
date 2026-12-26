#!/usr/bin/env bash
# Persistent terminals on the OSE path, end to end (SPEC FR-P9 acceptance (6), #1238).
#
#   .github/scripts/ose/terminals.sh <unpacked OSE build dir> <core darkpyonix binary>
#
# 1. Starts the core DarkPyonix manager (`darkpyonix manager --dedicated`) on loopback with its
#    own DARKPYONIX_HOME. No Ember server or node runs in steps 1 to 3.
# 2. terminals/window.mjs: the OSE editor server with the built-in vscode-darkpyonix (cliPath and
#    home pointed at that manager's `darkpyonix`), its workbench in headless Chromium, one terminal
#    from the extension's New command; it must be a keeper that survives a window reload and an
#    editor server restart, re-attached each time.
# 3. The Ember half: ember-client's `fr_p9_the_client_lists_and_kills_a_vscode_terminal` starts
#    ember-server (EMBER_SERVER_BIN) whose local node uses the same `darkpyonix` and home; the
#    client lists the terminal as `ide-vscode` and kills it.
#
# Environment: EMBER_SERVER_BIN (step 3), OSE_TERM_CARGO_ARGS (extra `cargo test` arguments, e.g.
# the mock renderer on an Intel Mac), OSE_TERM_PLAYWRIGHT (Playwright version, default below).
# Needs node (>= 18), npm, python3 and cargo. Unix only, as the other OSE live checks.
# At exit every keeper in its home is killed and every process it started is stopped.
set -euo pipefail

dir="${1:?usage: $0 <OSE build dir> <darkpyonix binary>}"
dpx="${2:?usage: $0 <OSE build dir> <darkpyonix binary>}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
pw_version="${OSE_TERM_PLAYWRIGHT:-1.49.1}"

server_bin="$dir/bin/dpx-ose-server"
[ -x "$server_bin" ] || { echo "FAIL: no server launcher at $server_bin" >&2; exit 1; }
[ -x "$dpx" ] || { echo "FAIL: $dpx is not an executable darkpyonix" >&2; exit 1; }
dpx="$(cd "$(dirname "$dpx")" && pwd)/$(basename "$dpx")"

# A short work dir: the keepers' unix sockets live under DARKPYONIX_HOME and must fit sun_path.
base="${RUNNER_TEMP:-$repo/.scratch/ose-terminals}"
mkdir -p "$base"
work="$(mktemp -d "$base/fr-p9.XXXXXX")"
work="$(cd "$work" && pwd -P)"
export DARKPYONIX_HOME="$work/h"
mkdir -p "$DARKPYONIX_HOME" "$work/ws" "$work/ext"
chmod 700 "$DARKPYONIX_HOME"

manager_pid=""
cleanup() {
  set +e
  # Every keeper this run made: kill, then remove its record.
  if ids="$("$dpx" term list --json 2>/dev/null | python3 -c 'import json,sys;[print(k["term_id"]) for k in json.load(sys.stdin)]' 2>/dev/null)"; then
    for id in $ids; do "$dpx" term kill "$id" >/dev/null 2>&1; done
    sleep 1
    for id in $ids; do "$dpx" term rm "$id" >/dev/null 2>&1; done
  fi
  [ -n "$manager_pid" ] && kill "$manager_pid" 2>/dev/null
  wait 2>/dev/null
  if [ -f "$work/server.log" ]; then echo "== editor server log (tail)"; tail -n 60 "$work/server.log"; fi
  rm -rf "$work"
}
trap cleanup EXIT

echo "== 1. the DarkPyonix manager alone"
port="$(python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])')"
python3 -c 'import secrets;print(secrets.token_hex(16))' > "$work/manager-token"
chmod 600 "$work/manager-token"
"$dpx" manager --dedicated --host 127.0.0.1 --port "$port" --token-file "$work/manager-token" > "$work/manager.log" 2>&1 &
manager_pid=$!
for _ in $(seq 1 60); do
  if python3 -c 'import socket,sys;socket.create_connection(("127.0.0.1",int(sys.argv[1])),1)' "$port" 2>/dev/null; then break; fi
  kill -0 "$manager_pid" 2>/dev/null || { echo "FAIL: the manager exited"; cat "$work/manager.log"; exit 1; }
  sleep 1
done
kill -0 "$manager_pid" 2>/dev/null || { echo "FAIL: the manager exited"; cat "$work/manager.log"; exit 1; }
echo "manager pid $manager_pid on 127.0.0.1:$port"

echo "== 2. the editor: settings, the probe extension, Playwright"
# Machine settings are what the running server reads; User settings what its CLI reads (smoke.sh).
for scope in Machine User; do
  mkdir -p "$work/data/data/$scope"
  python3 - "$work/data/data/$scope/settings.json" "$dpx" "$DARKPYONIX_HOME" <<'EOF'
import json, sys
json.dump({
    "extensions.verifySignature": False,
    "security.workspace.trust.enabled": False,
    "darkpyonix.cliPath": sys.argv[2],
    "darkpyonix.home": sys.argv[3],
}, open(sys.argv[1], "w"), indent=2)
EOF
done
python3 - "$here/terminals/probe" "$work/probe.vsix" <<'EOF'
import os, sys, zipfile
src, out = sys.argv[1], sys.argv[2]
manifest = '''<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011">
  <Metadata>
    <Identity Language="en-US" Id="fr-p9-terminal-probe" Version="0.0.1" Publisher="ember-test"/>
    <DisplayName>FR-P9 terminal probe</DisplayName>
    <Description>Test probe of .github/scripts/ose/terminals.sh</Description>
  </Metadata>
  <Installation><InstallationTarget Id="Microsoft.VisualStudio.Code"/></Installation>
  <Dependencies/>
  <Assets><Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true"/></Assets>
</PackageManifest>'''
types = '''<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension=".json" ContentType="application/json"/>
  <Default Extension=".js" ContentType="application/javascript"/>
  <Default Extension=".vsixmanifest" ContentType="text/xml"/>
</Types>'''
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    z.writestr("[Content_Types].xml", types)
    z.writestr("extension.vsixmanifest", manifest)
    for name in ("package.json", "extension.js"):
        z.write(os.path.join(src, name), "extension/" + name)
EOF
"$server_bin" --install-extension "$work/probe.vsix" --extensions-dir "$work/ext" \
  --server-data-dir "$work/data" --accept-server-license-terms < /dev/null
# Playwright and its Chromium, outside the repository's packages (a test tool only).
mkdir -p "$work/pw"
(cd "$work/pw" && npm init -y >/dev/null && npm install --no-audit --no-fund "playwright@$pw_version" >/dev/null)
if [ "$(uname -s)" = Linux ]; then
  (cd "$work/pw" && npx --no-install playwright install --with-deps chromium)
else
  (cd "$work/pw" && npx --no-install playwright install chromium)
fi

echo "== 3. a VS Code terminal survives a window reload and an editor server restart"
OSE_TERM_SERVER="$server_bin" OSE_TERM_DPX="$dpx" OSE_TERM_WORK="$work" OSE_TERM_PW="$work/pw" \
  OSE_TERM_OUT="$work/ose-term.env" node "$here/terminals/window.mjs"

echo "== 4. the Ember client lists it and kills it"
[ -n "${EMBER_SERVER_BIN:-}" ] || { echo "FAIL: EMBER_SERVER_BIN is not set" >&2; exit 1; }
set -a
# shellcheck disable=SC1091
. "$work/ose-term.env"
set +a
# shellcheck disable=SC2086
cargo test --locked ${OSE_TERM_CARGO_ARGS:-} --manifest-path "$repo/ember-units/ember-client/Cargo.toml" \
  --features live-ose --test fr_p9_ose_terminals -- --nocapture
echo "PASS: FR-P9 (6) on the OSE path"
