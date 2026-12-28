#!/usr/bin/env bash
# Tests .github/scripts/checks/elf-glibc.py against hand-built ELF files (NFR-R3, #1566).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../checks/elf-glibc.py"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# make <file> <function=version>...: a 64-bit ELF file that uses these functions
make() {
  python3 -I - "$@" <<'PY'
import struct, sys
path, uses = sys.argv[1], [u.split("=") for u in sys.argv[2:]]
strings = bytearray(b"\0libc.so.6\0")
def put(s):
    at = len(strings); strings.extend(s.encode() + b"\0"); return at
versions = sorted({v for _, v in uses})
symbols, table = bytearray(24), bytearray(2)
for name, version in uses:
    symbols += struct.pack("<IBBHQQ", put(name), 0x12, 0, 0, 0, 0)
    table += struct.pack("<H", 2 + versions.index(version))
need = bytearray(struct.pack("<HHIII", 1, len(versions), 1, 16, 0))
for i, version in enumerate(versions):
    need += struct.pack("<IHHII", 0, 0, 2 + i, put(version), 16 if i + 1 < len(versions) else 0)
parts = [(0, b"", 0), (3, strings, 0), (11, symbols, 1), (0x6FFFFFFF, table, 2), (0x6FFFFFFE, need, 1)]
body, headers = bytearray(), b""
for kind, data, link in parts:
    headers += struct.pack("<IIQQQQIIQQ", 0, kind, 0, 0, 64 + len(body), len(data), link, 0, 0, 0)
    body += data
start = b"\x7fELF\x02\x01\x01".ljust(16, b"\0")
start += struct.pack("<HHIQQQIHHHHHH", 3, 62, 1, 0, 0, 64 + len(body), 0, 64, 0, 0, 64, len(parts), 0)
open(path, "wb").write(start + body + headers)
PY
}

fail=0
ok() { echo "ok    $1"; }
bad() { echo "FAIL  $1" >&2; fail=1; }
# refuses <what> <file> <text of the error>
refuses() {
  if python3 "$script" "$2" >/dev/null 2>"$tmp/err"; then bad "$1"
  elif grep -qF -- "$3" "$tmp/err"; then ok "$1"
  else bad "$1: $(cat "$tmp/err")"; fi
}

make "$tmp/old" read=GLIBC_2.2.5 hypot=GLIBC_2.35 new=GLIBCXX_3.4.30
python3 "$script" "$tmp/old" >/dev/null && ok "glibc 2.35 and GLIBCXX_3.4.30 pass" || bad "glibc 2.35 and GLIBCXX_3.4.30 pass"
make "$tmp/new" read=GLIBC_2.2.5 strtol=GLIBC_2.38 spawn=GLIBC_2.39
refuses "a newer glibc is refused with its function" "$tmp/new" "asks for GLIBC_2.38: strtol"
refuses "every newer version is named" "$tmp/new" "asks for GLIBC_2.39: spawn"
make "$tmp/cxx" init=GLIBCXX_3.4.32
refuses "a newer libstdc++ is refused" "$tmp/cxx" "asks for GLIBCXX_3.4.32: init"
echo text > "$tmp/text"
refuses "a file that is no ELF file is refused" "$tmp/text" "not a 64-bit little-endian ELF file"
if python3 "$script" "$tmp/old" "$tmp/new" >/dev/null 2>&1; then bad "one bad program of two fails"; else ok "one bad program of two fails"; fi

# A folder: its ELF files are read, whatever they are called.
mkdir "$tmp/pack" "$tmp/none"
cp "$tmp/old" "$tmp/pack/ember-server"; cp "$tmp/old" "$tmp/pack/helper"
echo '[Unit]' > "$tmp/pack/ember-server.service"
printf '#!/bin/sh\n' > "$tmp/pack/install.sh"; chmod +x "$tmp/pack/install.sh"
if out="$(python3 "$script" "$tmp/pack" 2>&1)" && [ "$(grep -c '^ok: ' <<<"$out")" = 2 ]; then ok "a folder's programs are read, its text files are not"
else bad "a folder's programs are read, its text files are not: $out"; fi
cp "$tmp/new" "$tmp/pack/helper"
refuses "a folder with one bad program fails" "$tmp/pack" "helper asks for GLIBC_2.38: strtol"
cp "$tmp/old" "$tmp/pack/helper"
: > "$tmp/pack/ember-shim"; chmod +x "$tmp/pack/ember-shim"
refuses "an empty program is not passed over" "$tmp/pack" "ember-shim: executable, but neither an ELF file nor a script"
echo '[Unit]' > "$tmp/none/ember-server.service"
refuses "a folder without a program is refused" "$tmp/none" "holds no ELF file"
if python3 "$script" "$tmp/old" "$tmp/none" >/dev/null 2>&1; then bad "one empty folder of two fails"; else ok "one empty folder of two fails"; fi
if python3 "$script" >/dev/null 2>&1; then bad "no program at all is an error"; else ok "no program at all is an error"; fi
exit "$fail"
