#!/usr/bin/env bash
# SPEC NFR-R1 (#880): the release tag's version must equal the version of every released crate.
# The app shows CARGO_PKG_VERSION in 설정 while its Velopack package carries the tag's version,
# and the update check compares the two, so a mismatch would offer the same release forever.
# The server and the node tell the hub and the enrolment theirs, which is how a computer that
# runs an old one is told apart.
#
# Usage: check-tag-version.sh <tag> [<Cargo.toml> ...]
#   <tag>          like v0.1.0
#   <Cargo.toml>   default: those of ember-client, ember-server and ember-node
set -euo pipefail

tag="${1:?usage: check-tag-version.sh <tag> [<Cargo.toml> ...]}"
shift
[ $# -gt 0 ] || set -- ember-units/ember-client/Cargo.toml ember-units/ember-server/Cargo.toml ember-units/ember-node/Cargo.toml

want="${tag#v}"
if ! printf '%s\n' "$want" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    echo "error: tag $tag is not vMAJOR.MINOR.PATCH" >&2
    exit 1
fi

fail=0
for manifest in "$@"; do
    [ -f "$manifest" ] || { echo "error: $manifest not found" >&2; fail=1; continue; }
    # The first `version = "..."` inside [package].
    have="$(awk '
        /^\[/ { in_pkg = ($0 == "[package]") ; next }
        in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
            sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit
        }
    ' "$manifest")"
    if [ -z "$have" ]; then
        echo "error: no [package] version in $manifest" >&2
        fail=1
    elif [ "$have" != "$want" ]; then
        echo "error: tag $tag is version $want but $manifest says $have; bump the crate or tag $have" >&2
        fail=1
    else
        echo "ok: tag $tag matches $manifest version $have"
    fi
done
exit "$fail"
