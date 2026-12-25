#!/usr/bin/env bash
# Tests .github/scripts/ose/check-arch.sh (#1300): every Mach-O file in a built tree must contain
# the target arch, wherever it sits (bundled node, build/Release/*.node, a prebuilt bin/rg,
# prebuilds/<platform>-<arch>/), and non-Mach-O files are skipped. Runs on any OS: stand-in
# `file` and `lipo` on PATH read a fixture line "MACHO <archs>" or "ELF" from each file.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
check="$root/.github/scripts/ose/check-arch.sh"
tmp="${RUNNER_TEMP:-$root/.scratch}"; mkdir -p "$tmp"
work="$(mktemp -d "$tmp/check-arch.XXXXXX")"
trap 'rm -rf "$work"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok    $*"; }

mkdir -p "$work/bin"
cat > "$work/bin/file" <<'SH'
#!/usr/bin/env bash
case "$(head -c 5 "$2")" in MACHO) echo "Mach-O 64-bit executable" ;; *) echo "ELF 64-bit LSB" ;; esac
SH
cat > "$work/bin/lipo" <<'SH'
#!/usr/bin/env bash
read -r tag archs < "$2"; [ "$tag" = MACHO ] || exit 1; echo "$archs"
SH
chmod +x "$work/bin/file" "$work/bin/lipo"
export PATH="$work/bin:$PATH"

tree() {  # tree <dir> <path>=<content>...
  local d="$1"; shift; rm -rf "$d"; mkdir -p "$d"
  for kv in "$@"; do mkdir -p "$d/$(dirname "${kv%%=*}")"; echo "${kv#*=}" > "$d/${kv%%=*}"; done
}
good=(node="MACHO arm64" "node_modules/x/build/Release/x.node=MACHO arm64"
      "node_modules/@vscode/ripgrep/bin/rg=MACHO x86_64 arm64"
      "node_modules/y/prebuilds/linux-x64/y.node=ELF" "out/main.js=ELF")

tree "$work/t" "${good[@]}"
out="$("$check" "$work/t" arm64)" || fail "a clean tree failed: $out"
[[ "$out" == *"all 3 Mach-O files contain arm64"* ]] || fail "unexpected output: $out"
ok "clean tree passes; universal binaries pass; ELF skipped"

for stray in "node_modules/@vscode/ripgrep/bin/rg" "node_modules/z/prebuilds/darwin-x64/z.node" \
             "node_modules/w/lib/w.dylib" "node"; do
  tree "$work/t" "${good[@]}" "$stray=MACHO x86_64"
  if out="$("$check" "$work/t" arm64)"; then fail "x86_64 $stray passed"; fi
  [[ "$out" == *"not arm64 (x86_64): $stray"* ]] || fail "$stray not named: $out"
  ok "x86_64-only $stray fails"
done

tree "$work/t" "out/main.js=ELF"
if "$check" "$work/t" arm64 2>/dev/null; then fail "a tree with no Mach-O passed"; fi
ok "a tree with no Mach-O files fails"
