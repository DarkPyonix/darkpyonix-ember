#!/usr/bin/env bash
# Tests .github/scripts/release/pack-velopack.sh (SPEC NFR-R1, #1629): which of vpk's files a release
# gets. compose-rust's packager and gh are stand-ins.
set -euo pipefail

script="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)/.github/scripts/release/pack-velopack.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$work/bin" "$work/compose-rust/scripts"
printf '#!/bin/sh\necho "no release" >&2\nexit 1\n' > "$work/bin/gh"; chmod +x "$work/bin/gh"
cat > "$work/compose-rust/scripts/package-velopack.py" <<'P'
import pathlib, sys
args = dict(zip(sys.argv[1::2], sys.argv[2::2]))
out, channel, version = pathlib.Path(args["--output-dir"]), args["--channel"], args["--pack-version"]
app = "dev.darkpyonix.ember"
names = [f"{app}-{version}-{channel}-full.nupkg", f"releases.{channel}.json", f"{app}-{channel}-Portable.zip"]
names += {"osx": [f"{app}-{channel}.dmg"], "win": [f"{app}-{channel}-Setup.exe", f"{app}-{channel}.msi"], "linux": [f"{app}-{channel}.AppImage"]}[channel.split("-")[0]]
for name in names:
    (out / name).write_text(name)
P
pack() { # channel -> the names in the release folder
    rm -rf "$work/dist" "$work/velopack"
    PATH="$work/bin:$PATH" COMPOSE_RUST_DIR="$work/compose-rust" EXECUTABLE=ember-app EXTRA_EXECUTABLES=ember-ide-webview \
        PACK_VERSION=9.8.7 CHANNEL="$1" OUT_DIR="$work/dist" WORK_DIR="$work/velopack" bash "$script" > "$work/log" 2>&1 || fail "$(cat "$work/log")"
    ls "$work/dist" | LC_ALL=C sort | tr '\n' ' '
}

got="$(pack osx-arm64)"
[ "$got" = "Ember-9.8.7-macos-arm64.dmg dev.darkpyonix.ember-9.8.7-osx-arm64-full.nupkg releases.osx-arm64.json " ] || fail "macOS: $got"
[ "$(cat "$work/dist/Ember-9.8.7-macos-arm64.dmg")" = dev.darkpyonix.ember-osx-arm64.dmg ] || fail "the download is not Velopack's disk image"
echo "ok    macOS has one download, and the update files keep their names"

got="$(pack win-x64)"
[ "$got" = "dev.darkpyonix.ember-9.8.7-win-x64-full.nupkg dev.darkpyonix.ember-win-x64-Portable.zip dev.darkpyonix.ember-win-x64-Setup.exe dev.darkpyonix.ember-win-x64.msi releases.win-x64.json " ] || fail "Windows: $got"
got="$(pack linux-x64)"
[ "$got" = "dev.darkpyonix.ember-9.8.7-linux-x64-full.nupkg dev.darkpyonix.ember-linux-x64-Portable.zip dev.darkpyonix.ember-linux-x64.AppImage releases.linux-x64.json " ] || fail "Linux: $got"
echo "ok    Windows and Linux keep all of theirs"
