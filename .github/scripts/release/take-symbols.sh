#!/usr/bin/env bash
# SPEC NFR-R1 (S) (#1563): takes the function names out of the released programs and keeps them in one
# archive, which the release publishes beside the programs. A crash report of that version is read
# with it.
#
#   take-symbols.sh <target> <archive.tar.gz> <program>...
#
# macOS: <program>.dSYM, found by the program's UUID. Linux: <program>.debug, found by the name and
# checksum the program keeps. Windows: the .pdb, where the linker put the names already, so the .exe
# is left as it is.
set -euo pipefail
[ $# -ge 3 ] || { sed -n '6p' "$0" >&2; exit 2; }
target="$1"; archive="$2"; shift 2
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "error: $*" >&2; exit 1; }
# Functions that only the program itself can name: what a stripped program lacks.
names() { nm "$1" 2>/dev/null | grep -c ' t ' || true; }
size() { wc -c < "$1" | tr -d ' '; }

for program in "$@"; do
    [ -f "$program" ] || fail "$program not found"
    name="$(basename "$program")"
    before="$(size "$program")"
    case "$target" in
        windows-*)
            pdb="${name%.exe}"; pdb="${pdb//-/_}.pdb"
            [ -f "$(dirname "$program")/$pdb" ] || fail "$program has no $pdb beside it"
            cp "$(dirname "$program")/$pdb" "$work/$pdb"
            continue ;;
    esac
    [ "$(names "$program")" -gt 0 ] || fail "$program has no function names to keep"
    case "$target" in
        macos-*)
            dsymutil "$program" -o "$work/$name.dSYM"
            kept="$work/$name.dSYM/Contents/Resources/DWARF/$name"
            strip "$program"
            # Taking the names out breaks the ad hoc signature, and macOS does not start such a program.
            codesign --force --sign - "$program" ;;
        linux-*)
            kept="$work/$name.debug"
            objcopy --only-keep-debug "$program" "$kept"
            chmod 644 "$kept"
            strip --strip-all "$program"
            objcopy --add-gnu-debuglink="$kept" "$program" ;;
        *) fail "unknown target $target" ;;
    esac
    [ "$(names "$kept")" -gt 0 ] || fail "the symbols of $name hold no function names"
    [ "$(names "$program")" -eq 0 ] || fail "$program still names its functions"
    echo "$name: $before bytes, $(size "$program") without the names"
done
mkdir -p "$(dirname "$archive")"
(cd "$work" && tar -czf - *) > "$archive"
echo "$(basename "$archive"): $(size "$archive") bytes"
