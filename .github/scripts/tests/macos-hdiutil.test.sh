#!/usr/bin/env bash
# Tests .github/scripts/release/macos/hdiutil (SPEC NFR-R2, #880): an image made from a folder gets a
# size of its own, every other call goes on unchanged, and a failure says how full the disks are.
# `stat -f %z` is the macOS form, so a stand-in answers it here.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/release/macos/hdiutil"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$work/bin" "$work/src/a b"
printf '#!/bin/sh\nshift 2\nfor f; do wc -c < "$f"; done\n' > "$work/bin/stat"
printf '#!/bin/sh\necho "$*" > "%s/asked"\nexit "${RESULT:-0}"\n' "$work" > "$work/real"
chmod +x "$work/bin/stat" "$work/real"
export PATH="$work/bin:$PATH" HDIUTIL="$work/real"
head -c 4194304 /dev/zero > "$work/src/a b/program"
echo notes > "$work/src/notes.txt"
ln -s /Applications "$work/src/Applications"

"$script" create -volname Ember -srcfolder "$work/src" -ov -format UDZO out.dmg
# 4096 KB and 1 KB, a quarter more, 65536 KB.
[ "$(cat "$work/asked")" = "create -size 70657k -volname Ember -srcfolder $work/src -ov -format UDZO out.dmg" ] || fail "$(cat "$work/asked")"
echo "ok    an image made from a folder gets a size with room to spare"

for call in "attach out.dmg -nobrowse" "create -size 5m -srcfolder $work/src out.dmg" "create -size 5m -volname x out.dmg"; do
    # shellcheck disable=SC2086
    "$script" $call
    [ "$(cat "$work/asked")" = "$call" ] || fail "changed: $(cat "$work/asked")"
done
echo "ok    every other call goes on unchanged"

if RESULT=1 "$script" create -srcfolder "$work/src" out.dmg 2> "$work/err"; then fail "a failure was lost"; fi
grep -q '4097 KB' "$work/err" && grep -qi 'avail' "$work/err" || fail "$(cat "$work/err")"
echo "ok    a failure is passed on with the sizes"
