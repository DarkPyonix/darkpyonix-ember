#!/usr/bin/env bash
# Tests .github/scripts/release/check-tag-version.sh (SPEC NFR-R1, #880): the release job stops
# when the tag's version differs from the Cargo.toml of the client, the server or the node.
set -euo pipefail

script="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)/.github/scripts/release/check-tag-version.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }

cat > "$work/Cargo.toml" <<'TOML'
[package]
name = "ember-app"
version = "0.2.0"
edition = "2024"

[dependencies]
serde = { version = "1", features = ["derive"] }
velopack = "1.2.161"
TOML

bash "$script" v0.2.0 "$work/Cargo.toml" >/dev/null || fail "matching tag refused"
ok "a matching tag passes"

if bash "$script" v0.2.1 "$work/Cargo.toml" 2>/dev/null; then fail "different version accepted"; fi
ok "a different version fails"

if bash "$script" 0.2.0-beta "$work/Cargo.toml" 2>/dev/null; then fail "malformed tag accepted"; fi
ok "a tag that is not vMAJOR.MINOR.PATCH fails"

if bash "$script" v0.2.0 "$work/missing.toml" 2>/dev/null; then fail "missing manifest accepted"; fi
ok "a missing manifest fails"

printf '[dependencies]\nversion = "0.2.0"\n' > "$work/NoPkg.toml"
if bash "$script" v0.2.0 "$work/NoPkg.toml" 2>/dev/null; then fail "version outside [package] accepted"; fi
ok "a version outside [package] does not count"

# Every manifest given is compared, and each one that differs is named.
printf '[package]\nname = "ember-server"\nversion = "0.1.0"\n' > "$work/Server.toml"
printf '[package]\nname = "ember-node"\nversion = "0.1.1"\n' > "$work/Node.toml"
if out="$(bash "$script" v0.2.0 "$work/Cargo.toml" "$work/Server.toml" "$work/Node.toml" 2>&1)"; then fail "an old server and node accepted"; fi
case "$out" in *"$work/Server.toml says 0.1.0"*) ;; *) fail "the server is not named: $out" ;; esac
case "$out" in *"$work/Node.toml says 0.1.1"*) ;; *) fail "the node is not named: $out" ;; esac
ok "a server or node of another version fails, and both are named"

# With no manifest named, the client, the server and the node of this repository are compared,
# and all three have the same version.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
v="$(awk '/^\[/{p=($0=="[package]");next} p&&/^version/{sub(/^[^"]*"/,"");sub(/".*$/,"");print;exit}' "$root/ember-units/ember-client/Cargo.toml")"
out="$(cd "$root" && bash "$script" "v$v")" || fail "the units do not all have version $v"
for unit in ember-client ember-server ember-node; do
    case "$out" in *"ember-units/$unit/Cargo.toml version $v"*) ;; *) fail "$unit is not compared: $out" ;; esac
done
ok "the client, the server and the node are compared and agree ($v)"
