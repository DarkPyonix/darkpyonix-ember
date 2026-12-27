#!/usr/bin/env bash
# Tests .github/scripts/release/check-apk.py (SPEC FR-L36 (2), #1625) on small packages with a real
# binary manifest: the version code follows the version, and only arm64-v8a is packed.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
script="$root/.github/scripts/release/check-apk.py"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# pack <apk> <utf8|utf16> <version code> <version name> <file>...
cat > "$work/pack.py" <<'P'
import struct, sys, zipfile
out, encoding, code, name, files = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], sys.argv[5:]
strings = ["versionCode", "versionName", "http://schemas.android.com/apk/res/android", "manifest", name]
data, offsets = b"", []
for s in strings:
    offsets.append(len(data))
    raw = s.encode("utf-8" if encoding == "utf8" else "utf-16-le")
    data += bytes([len(s), len(raw)]) + raw + b"\0" if encoding == "utf8" else struct.pack("<H", len(s)) + raw + b"\0\0"
data += b"\0" * (-len(data) % 4)
start = 28 + 4 * len(strings)
pool = struct.pack("<HHIIIIII", 1, 28, start + len(data), len(strings), 0, 256 if encoding == "utf8" else 0, start, 0)
pool += struct.pack(f"<{len(strings)}I", *offsets) + data
ids = struct.pack("<HHIII", 0x180, 8, 16, 0x0101021B, 0x0101021C)
none = 0xFFFFFFFF
attributes = struct.pack("<IIIHBBI", 2, 0, none, 8, 0, 0x10, code) + struct.pack("<IIIHBBI", 2, 1, 4, 8, 0, 3, 4)
element = struct.pack("<HHIIIIIHHHHHH", 0x102, 16, 36 + len(attributes), 1, none, none, 3, 20, 20, 2, 0, 0, 0) + attributes
body = pool + ids + element
with zipfile.ZipFile(out, "w") as z:
    z.writestr("AndroidManifest.xml", struct.pack("<HHI", 3, 8, 8 + len(body)) + body)
    for f in files:
        z.writestr(f, b"x")
P
app=lib/arm64-v8a/libmain.so
pack() { python3 "$work/pack.py" "$work/a.apk" "$@"; }
passes() { python3 "$script" "$1" "$work/a.apk" > "$work/out" 2>&1 || { cat "$work/out" >&2; fail "$2"; }; }
refuses() {
    if python3 "$script" "$1" "$work/a.apk" > "$work/out" 2>&1; then fail "$3: accepted"; fi
    grep -qF -- "$2" "$work/out" || { cat "$work/out" >&2; fail "$3: the message does not say '$2'"; }
}

last=0
for pair in 0.5.0:5000 0.5.1:5001 0.6.0:6000 0.6.12:6012 1.0.0:1000000 1.0.1:1000001 12.3.4:12003004; do
    version=${pair%:*} code=${pair#*:}
    [ "$code" -gt "$last" ] || fail "$version does not come after the version before it"
    last=$code
    for encoding in utf8 utf16; do
        pack $encoding "$code" "$version" $app lib/arm64-v8a/libavif_android.so assets/x86/note.txt
        passes "$version" "$version with code $code in $encoding"
    done
done

pack utf8 1 0.5.0 $app
refuses 0.5.0 'version code is 1, not 5000' 'the code every release had until 0.5.0'
pack utf8 5000 0.5.0 $app
refuses 0.5.1 'version name is 0.5.0, not 0.5.1' 'the package of another version'
pack utf8 5000 0.5.0 $app lib/x86_64/libavif_android.so lib/armeabi-v7a/libavif_android.so
refuses 0.5.0 'also holds libraries for armeabi-v7a, x86_64' 'processors the app cannot run on'
pack utf8 5000 0.5.0 lib/arm64-v8a/libavif_android.so
refuses 0.5.0 "no $app" 'a package without the app'
pack utf8 5000 0.5.0-rc.1 $app
refuses 0.5.0-rc.1 'not three numbers' 'a version without a code'
pack utf8 1000000 0.1000.0 $app
refuses 0.1000.0 'above 999' 'a version whose code would be that of another'
echo "ok: check-apk.py"
