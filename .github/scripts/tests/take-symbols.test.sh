#!/usr/bin/env bash
# Tests .github/scripts/release/take-symbols.sh (SPEC NFR-R1 (S), #1563): the released program still
# runs and no longer names its functions, and the archive beside the release does.
set -euo pipefail

script="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)/.github/scripts/release/take-symbols.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }

# A program of this system, with one function that nothing outside it can call.
case "$(uname -s)" in
    Darwin) target=macos-arm64; held='one.dSYM/Contents/Resources/DWARF/one' ;;
    Linux) target=linux-x86_64; held='one.debug' ;;
    *) fail "run this test on macOS or Linux" ;;
esac
cat > "$work/one.c" <<'C'
#include <stdio.h>
static __attribute__((noinline)) int ember_probe_function(int n) { printf("ran %d\n", n); return 0; }
int main(int argc, char **argv) { (void)argv; return ember_probe_function(argc); }
C
mkdir "$work/bin"
cc -o "$work/bin/one" "$work/one.c"
cp "$work/bin/one" "$work/bin/two"
nm "$work/bin/one" | grep -q ember_probe_function || fail "the test program has no name to take"

bash "$script" "$target" "$work/out.tar.gz" "$work/bin/one" "$work/bin/two" >/dev/null
[ "$("$work/bin/one")" = "ran 1" ] || fail "the program does not run any more"
ok "the program runs"
for p in one two; do
    if nm "$work/bin/$p" 2>/dev/null | grep -q ember_probe_function; then fail "$p still names its function"; fi
done
ok "the programs no longer name their functions"
mkdir "$work/x"
tar -xzf "$work/out.tar.gz" -C "$work/x"
nm "$work/x/$held" | grep -q ember_probe_function || fail "the archive has no function names"
[ -e "$work/x/${held/#one/two}" ] || [ -e "$work/x/two.dSYM" ] || fail "the archive lacks the second program"
ok "the archive names them"

# The two belong together: a debugger finds the file by this.
if [ "$target" = macos-arm64 ]; then
    id() { dwarfdump --uuid "$1" | cut -d' ' -f2; }
    [ "$(id "$work/bin/one")" = "$(id "$work/x/one.dSYM")" ] || fail "the program and its dSYM have other UUIDs"
    codesign --verify "$work/bin/one" || fail "the program is not signed"
else
    readelf --string-dump=.gnu_debuglink "$work/bin/one" | grep -q 'one\.debug' || fail "the program does not name its .debug file"
fi
ok "the program and its symbols belong together"

# A program whose names are already gone has nothing to keep, and the release must say so.
if bash "$script" "$target" "$work/again.tar.gz" "$work/bin/one" >/dev/null 2>"$work/err"; then fail "a program without names was accepted"; fi
grep -q 'bin/one has no function names' "$work/err" || fail "the message does not say why: $(cat "$work/err")"
ok "a program without names fails"

# Windows keeps the names in a .pdb beside the program; rustc writes ember-app's as ember_app.pdb.
mkdir "$work/win"
echo exe > "$work/win/ember-app.exe"
if bash "$script" windows-x86_64 "$work/win.tar.gz" "$work/win/ember-app.exe" >/dev/null 2>"$work/err"; then fail "a missing .pdb was accepted"; fi
grep -q 'ember_app\.pdb' "$work/err" || fail "the message does not name the .pdb: $(cat "$work/err")"
echo pdb > "$work/win/ember_app.pdb"
bash "$script" windows-x86_64 "$work/win.tar.gz" "$work/win/ember-app.exe" >/dev/null
[ "$(tar -tzf "$work/win.tar.gz")" = ember_app.pdb ] || fail "the archive does not hold ember_app.pdb alone"
[ "$(cat "$work/win/ember-app.exe")" = exe ] || fail "the .exe was changed"
ok "Windows: the .pdb is kept and the program is left as it is"
