#!/usr/bin/env bash
# Tests .github/scripts/checks/pe-icon.py against hand-built program files (#1448).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../checks/pe-icon.py"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
py=python3; command -v python3 >/dev/null || py=python

# Writes an icon of two pictures, a program with both, one with a picture changed, one with none.
"$py" - "$tmp" <<'PY'
import struct, sys
from pathlib import Path
out = Path(sys.argv[1])
pictures = [b"small picture", b"a larger picture"]
line = lambda p, i: struct.pack("<BBBBHHI", 16 * (i + 1), 16 * (i + 1), 0, 0, 1, 32, len(p))
ico, offset = struct.pack("<HHH", 0, 1, 2), 6 + 16 * 2
for i, p in enumerate(pictures):
    ico += line(p, i) + struct.pack("<I", offset)
    offset += len(p)
(out / "app.ico").write_bytes(ico + b"".join(pictures))

def program(pictures):
    rva, raw, pe = 0x3000, 0x400, 0x80
    head = bytearray(raw)
    head[0:2] = b"MZ"
    struct.pack_into("<I", head, 0x3C, pe)
    head[pe:pe + 4] = b"PE\0\0"
    struct.pack_into("<H", head, pe + 6, 1)
    struct.pack_into("<H", head, pe + 20, 240)
    struct.pack_into("<H", head, pe + 24, 0x20B)
    if not pictures:
        return bytes(head)
    struct.pack_into("<II", head, pe + 24 + 112 + 16, rva, 0x1000)
    group = struct.pack("<HHH", 0, 1, len(pictures)) + b"".join(line(p, i) + struct.pack("<H", i + 1) for i, p in enumerate(pictures))
    data = bytearray()
    def table(rows):
        at = len(data)
        data.extend(struct.pack("<IIHHHH", 0, 0, 0, 0, 0, len(rows)) + bytes(8 * len(rows)))
        return at
    def fill(at, rows):
        for i, (number, to) in enumerate(rows):
            struct.pack_into("<II", data, at + 16 + 8 * i, number, to)
    root = table([0, 0])
    kinds = []
    for kind, items in ((3, pictures), (14, [group])):
        kind_at = table(items)
        names = []
        for i, item in enumerate(items):
            language = table([0])
            leaf = len(data)
            data.extend(struct.pack("<IIII", rva + leaf + 16, len(item), 0, 0) + item)
            fill(language, [(0x409, leaf)])
            names.append((i + 1, 0x80000000 | language))
        fill(kind_at, names)
        kinds.append((kind, 0x80000000 | kind_at))
    fill(root, kinds)
    struct.pack_into("<IIII", head, pe + 24 + 240 + 8, len(data), rva, len(data), raw)
    return bytes(head + data)

(out / "good.exe").write_bytes(program(pictures))
(out / "other.exe").write_bytes(program([pictures[0], b"another picture!"]))
(out / "none.exe").write_bytes(program([]))
PY

fail=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1" >&2; fail=1; }

"$py" "$script" "$tmp/good.exe" "$tmp/app.ico" | grep -q "carries the 2 pictures" \
  && ok "a program with the icon passes" || bad "a program with the icon passes"
for refused in none other; do
  if "$py" "$script" "$tmp/$refused.exe" "$tmp/app.ico" >/dev/null 2>"$tmp/err"; then bad "$refused.exe is refused"
  else grep -q "icon pictures, not the 2" "$tmp/err" && ok "$refused.exe is refused" || bad "$refused.exe is refused"; fi
done
printf 'not an executable' > "$tmp/text.exe"
if "$py" "$script" "$tmp/text.exe" "$tmp/app.ico" >/dev/null 2>&1; then bad "a file that is not a program is an error"; else ok "a file that is not a program is an error"; fi

exit "$fail"
