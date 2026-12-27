#!/usr/bin/env bash
# SPEC NFR-R3 (#1566): the Linux files of a release run on the oldest supported Linux.
#
#   check-oldest-linux.sh programs <server.tar.gz> <node.tar.gz>
#   check-oldest-linux.sh client <ember-app.deb>
#
# Each runs in plain ubuntu:22.04 and debian:12 containers:
#   programs  the packed server answers and finds its shim, and the node stays up
#   client    ember-app draws its first frame on a virtual display, and the web windows find every
#             library they are linked with
set -euo pipefail

if [ "${1:-}" = --inside ]; then
    shift
    case "$1" in
    programs)
        bash /src/.github/scripts/release/check-program-archives.sh server "$2" --start
        mkdir -p /tmp/node/root
        tar -C /tmp/node -xzf "$3"
        env HOME=/tmp/node EMBER_NODE_STATE_DIR=/tmp/node/state EMBER_NODE_ROOTS=/tmp/node/root \
            EMBER_KEYSTORE=file EMBER_HUB_URL=off EMBER_RELAY_URL=none \
            "/tmp/node/$(basename "$3" .tar.gz)/ember-node" > /tmp/node/log 2>&1 < /dev/null &
        pid=$!
        sleep 5
        if ! kill -0 "$pid" 2>/dev/null || [ ! -s /tmp/node/state/transport.key ]; then
            echo "error: the packed ember-node does not run" >&2
            cat /tmp/node/log >&2
            exit 1
        fi
        kill "$pid"
        echo "ok: the packed ember-node runs"
        ;;
    client)
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        # The .deb names no library of its own yet (compose-rust#1323).
        apt-get install -y -qq --no-install-recommends "$2" xvfb xauth libgl1-mesa-dri libgl1 libglx-mesa0 \
            libx11-6 libxext6 libfontconfig1 libfreetype6 libstdc++6 fonts-dejavu-core \
            libwebkit2gtk-4.1-0 libgtk-3-0 > /tmp/apt.log 2>&1 || { tail -20 /tmp/apt.log >&2; exit 1; }
        dir="$(dirname "$(readlink -f "$(command -v ember-app)")")"
        for program in ember-app ember-ide-webview ember-web-window; do
            missing="$(ldd "$dir/$program" 2>&1 | grep 'not found' || true)"
            [ -z "$missing" ] || { printf 'error: %s: %s\n' "$program" "$missing" >&2; exit 1; }
        done
        echo "ok: the programs find every library"
        env HOME=/tmp EMBER_DATA_DIR=/tmp/app EMBER_KEYSTORE=file EMBER_SERVER_URL=http://127.0.0.1:9 \
            xvfb-run -a -s '-screen 0 1280x800x24' "$dir/ember-app" > /tmp/app.log 2>&1 < /dev/null &
        for _ in $(seq 1 120); do
            grep -q 'compose-rust: first frame drawn' /tmp/app.log && { echo "ok: ember-app draws its first frame"; exit 0; }
            sleep 0.5
        done
        echo "error: ember-app draws no frame within 60 s" >&2
        cat /tmp/app.log >&2
        exit 1
        ;;
    esac
    exit 0
fi

case "${1:-}:$#" in programs:3 | client:2) ;; *) sed -n '2,11p' "$0" >&2; exit 2 ;; esac
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
what="$1"; shift
mounts=(--volume "$root:/src:ro")
files=()
for f in "$@"; do
    [ -f "$f" ] || { echo "error: $f not found" >&2; exit 1; }
    mounts+=(--volume "$(cd "$(dirname "$f")" && pwd)/$(basename "$f"):/files/$(basename "$f"):ro")
    files+=("/files/$(basename "$f")")
done
for image in ubuntu:22.04 debian:12; do
    echo "== $image"
    docker run --rm "${mounts[@]}" "$image" bash /src/.github/scripts/release/check-oldest-linux.sh --inside "$what" "${files[@]}" \
        || { echo "error: the $what of this release do not run on $image" >&2; exit 1; }
done
