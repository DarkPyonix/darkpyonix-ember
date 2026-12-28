#!/usr/bin/env bash
# SPEC FR-D1 test (1): no unit names another unit. For each unit (ember-units/<unit>/), its
# Cargo.toml (any section: dependencies, dev-dependencies, build-dependencies, targets) must not
# name another unit's package, and no Rust file under it may use another unit's crate
# (`ember_client`, `ember_server`, `ember_node`; comments are ignored).
#
# The one exception (owner, 2026-11-30, "이거만 예외로 허용", #1183): ember-server's binary
# entry composes this machine's node. ember-units/ember-server/Cargo.toml may name ember-node
# only as `ember-node = { path = "../ember-node", optional = true }` in [dependencies] and in the
# feature `local-node = ["dep:ember-node"]`, and only the binary's composition may use
# `ember_node`: ember-units/ember-server/src/main.rs, src/main/ (its modules and the
# `ember-server-cli` shim the composed node links to) and tests/composed/
# (the tests of that composition, each built only with `local-node`). Anything else fails.
#
# Test (3), the part a script can say: ember-client starts no process of an agent and reaches a
# computer only through the server.
# - Its [dependencies] take ember-platform with `default-features = false` and without `host` (the
#   feature with the PTY and the process launch), no feature turns `host` on, and `portable-pty` is
#   not named. Its tests may use `host`. check-no-agent-launch.sh (FR-A12) reads the sources.
# - Outside test modules only src/app/device_link.rs, the link to the main server, makes an `Api`
#   over the transport (`over_transport`, defined in src/core/api.rs).
#
# `--self-test` runs the check on planted trees. `CHECK_ROOT` overrides the repository root.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
units="ember-client ember-server ember-node"

if [ "${1:-}" = "--self-test" ]; then
  repo="$(cd "$here/../../.." && pwd)"
  mkdir -p "$repo/.scratch"
  tmp="$(mktemp -d "$repo/.scratch/selftest-d1.XXXXXX")"
  trap '[ -n "${tmp:-}" ] && [ -d "$tmp" ] && rm -rf "$tmp"' EXIT
  plant() { # $1 tree
    for u in $units; do
      mkdir -p "$tmp/$1/ember-units/$u/src"
      printf '[package]\nname = "%s"\n\n[dependencies]\nember-network = { path = "../../drivers/ember-network" }\n' "$u" > "$tmp/$1/ember-units/$u/Cargo.toml"
      echo '// ember_node named in a comment only' > "$tmp/$1/ember-units/$u/src/lib.rs"
    done
    printf 'ember-node = { path = "../ember-node", optional = true }\n\n[features]\nlocal-node = ["dep:ember-node"]\n' >> "$tmp/$1/ember-units/ember-server/Cargo.toml"
    printf 'ember-platform = { path = "../../drivers/ember-platform", default-features = false, features = ["keychain"] }\n\n[dev-dependencies]\nember-platform = { path = "../../drivers/ember-platform", features = ["test-support"] }\n' >> "$tmp/$1/ember-units/ember-client/Cargo.toml"
    mkdir -p "$tmp/$1/ember-units/ember-client/src/app" "$tmp/$1/ember-units/ember-client/src/core"
    echo 'pub fn over_transport(network: Network) -> Api {}' > "$tmp/$1/ember-units/ember-client/src/core/api.rs"
    echo 'fn api() -> Api { Api::over_transport(n, a) }' > "$tmp/$1/ember-units/ember-client/src/app/device_link.rs"
    printf '// Api::over_transport(n, a)\n#[cfg(test)]\nmod tests {\n    fn f() { Api::over_transport(n, a); }\n}\n' > "$tmp/$1/ember-units/ember-client/src/app/screen.rs"
    echo 'use ember_node::api::Node;' > "$tmp/$1/ember-units/ember-server/src/main.rs"
    mkdir -p "$tmp/$1/ember-units/ember-server/src/main" "$tmp/$1/ember-units/ember-server/tests/composed"
    echo 'use ember_node::work;' > "$tmp/$1/ember-units/ember-server/src/main/local_node.rs"
    echo 'use ember_node::api;' > "$tmp/$1/ember-units/ember-server/tests/composed/t.rs"
  }
  plant ok
  CHECK_ROOT="$tmp/ok" bash "${BASH_SOURCE[0]}" >/dev/null \
    || { echo "self-test FAILED: the clean tree (with the one exception) was rejected" >&2; exit 1; }
  bad() { # $1 name, then a command that spoils the tree
    local name="$1"; shift
    plant "$name"
    ( cd "$tmp/$name" && eval "$*" )
    if CHECK_ROOT="$tmp/$name" bash "${BASH_SOURCE[0]}" >/dev/null 2>&1; then
      echo "self-test FAILED: $name was not detected" >&2
      exit 1
    fi
  }
  bad client-dev 'printf "ember-server = { path = \"../ember-server\" }\n" >> ember-units/ember-client/Cargo.toml'
  bad node-dep 'printf "ember-client = { path = \"../ember-client\" }\n" >> ember-units/ember-node/Cargo.toml'
  bad server-feature 'printf "other = [\"dep:ember-node\"]\n" >> ember-units/ember-server/Cargo.toml'
  bad server-required 'sed -i.bak "s/, optional = true//" ember-units/ember-server/Cargo.toml'
  bad server-dev 'printf "\n[dev-dependencies]\nember-node = { path = \"../ember-node\" }\n" >> ember-units/ember-server/Cargo.toml'
  bad server-lib 'echo "use ember_node::work;" > ember-units/ember-server/src/lib.rs'
  bad server-test 'mkdir -p ember-units/ember-server/tests && echo "use ember_node::api;" > ember-units/ember-server/tests/t.rs'
  bad server-other-bin 'mkdir -p ember-units/ember-server/src/bin && echo "use ember_node::api;" > ember-units/ember-server/src/bin/x.rs'
  bad server-composed-elsewhere 'mkdir -p ember-units/ember-server/tests/other && echo "use ember_node::api;" > ember-units/ember-server/tests/other/t.rs'
  bad client-src 'echo "fn f() { ember_server::run(); }" > ember-units/ember-client/src/lib.rs'
  bad client-host 'sed -i.bak "s/\"keychain\"/\"keychain\", \"host\"/" ember-units/ember-client/Cargo.toml'
  bad client-default 'sed -i.bak "s/ default-features = false,//" ember-units/ember-client/Cargo.toml'
  bad client-host-feature 'printf "\n[features]\nx = [\"ember-platform/host\"]\n" >> ember-units/ember-client/Cargo.toml'
  bad client-pty 'sed -i.bak "s/^\[dependencies\]/[dependencies]\nportable-pty = \"0.9\"/" ember-units/ember-client/Cargo.toml'
  bad client-second-link 'echo "fn f() { Api::over_transport(n, a); }" >> ember-units/ember-client/src/app/screen.rs'
  echo "self-test OK: the one exception passes, every other use fails"
  exit 0
fi

root="${CHECK_ROOT:-$(cd "$here/../../.." && pwd)}"
fail=0
for u in $units; do
  toml="$root/ember-units/$u/Cargo.toml"
  [ -f "$toml" ] || continue
  for other in $units; do
    [ "$other" = "$u" ] && continue
    crate="${other//-/_}"
    while IFS= read -r line; do
      if [ "$u" = ember-server ] && [ "$other" = ember-node ] \
        && [ "$line" = 'ember-node = { path = "../ember-node", optional = true }' ]; then
        # The exception holds only as the optional dependency in [dependencies].
        section="$(awk -v l="$line" '/^\[/{s=$0} $0==l{print s; exit}' "$toml")"
        [ "$section" = "[dependencies]" ] && continue
      fi
      if [ "$u" = ember-server ] && [ "$other" = ember-node ] && [ "$line" = 'local-node = ["dep:ember-node"]' ]; then
        continue
      fi
      echo "FR-D1: ember-units/$u/Cargo.toml names $other: $line" >&2
      fail=1
    done < <(grep -E "^[[:space:]]*\"?$other\"?[[:space:]]*=|\"$other\"|dep:$other|$other/" "$toml" | grep -vE '^[[:space:]]*#' || true)
    while IFS= read -r hit; do
      file="${hit%%:*}"
      if [ "$u" = ember-server ] && [ "$other" = ember-node ]; then
        case "$file" in
          "$root/ember-units/ember-server/src/main.rs" | "$root/ember-units/ember-server/src/main/"* | "$root/ember-units/ember-server/tests/composed/"*) continue ;;
        esac
      fi
      echo "FR-D1: ${hit#"$root/"} uses $crate" >&2
      fail=1
    done < <(find "$root/ember-units/$u" -name '*.rs' -not -path '*/target/*' -print0 \
      | xargs -0 grep -HnE "(^|[^+[:alnum:]_])$crate::|extern crate $crate" 2>/dev/null | grep -vE '^[^:]*:[0-9]+:[[:space:]]*//' || true)
  done
done
if [ "$fail" -ne 0 ]; then
  echo "FR-D1: a unit names another unit (only ember-server's binary composition may name ember-node)" >&2
  exit 1
fi

# Test (3): what ember-client may not have.
client="$root/ember-units/ember-client"
if [ -f "$client/Cargo.toml" ]; then
  while IFS= read -r line; do
    echo "FR-D1: ember-units/ember-client/Cargo.toml gives the client a process host: $line" >&2
    fail=1
  done < <(awk '
    /^[[:space:]]*#/ { next }
    /^\[/ { section = $0; next }
    /portable-pty/ { print; next }
    /"ember-platform\/(host|default)"/ { print; next }
    section !~ /dev-dependencies/ && /^[[:space:]]*"?ember-platform"?[[:space:]]*=/ &&
      ($0 !~ /default-features = false/ || $0 ~ /"(host|default)"/) { print }
  ' "$client/Cargo.toml")
  while IFS= read -r -d '' file; do
    case "$file" in "$client/src/core/api.rs" | "$client/src/app/device_link.rs") continue ;; esac
    while IFS= read -r hit; do
      echo "FR-D1: ${file#"$root/"}:$hit makes a link of its own (only src/app/device_link.rs reaches the server)" >&2
      fail=1
    done < <(awk '
      # A test module at the left edge, up to its closing brace.
      /^#\[cfg\(test\)\]/ { attr = 1; next }
      attr && /^mod .*\{$/ { inside = 1 }
      { attr = 0 }
      inside { if (/^}/) inside = 0; next }
      /^[[:space:]]*\/\// { next }
      /over_transport[[:space:]]*\(/ { print FNR ": " $0 }
    ' "$file")
  done < <(find "$client/src" -name '*.rs' -print0)
fi
if [ "$fail" -ne 0 ]; then
  echo "FR-D1: the client runs no agent and reaches a computer only through the server" >&2
  exit 1
fi
echo "FR-D1: no unit names another unit, apart from the one exception; the client has no process host and one link"
