#!/usr/bin/env bash
# SPEC NFR-R3 (#1566): runs a build command in Ubuntu 22.04, the oldest Linux that Ember supports,
# so that the programs ask for its glibc and not for the build machine's, and the .deb for its packages.
#
#   oldest-linux.sh <command> [argument...]
#
# It runs in the current folder, as the current user, with the machine's own Rust toolchain and
# cargo folder. The repository is at the same path inside.
set -euo pipefail
[ $# -gt 0 ] || { sed -n '2,8p' "$0" >&2; exit 2; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
cargo="${CARGO_HOME:-$HOME/.cargo}"
rustup="${RUSTUP_HOME:-$HOME/.rustup}"
docker build --quiet --tag ember-oldest-linux - < "$here/oldest-linux.Dockerfile" >&2
exec docker run --rm --user "$(id -u):$(id -g)" \
    --volume "$root:$root" --volume "$cargo:$cargo" --volume "$rustup:$rustup" --workdir "$PWD" \
    --env HOME=/tmp --env CARGO_HOME="$cargo" --env RUSTUP_HOME="$rustup" \
    --env PATH="$cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    --env CARGO_BUILD_JOBS --env CARGO_TERM_COLOR --env CARGO_INCREMENTAL --env RUSTUP_TOOLCHAIN \
    --env SOURCE_DATE_EPOCH \
    ember-oldest-linux "$@"
