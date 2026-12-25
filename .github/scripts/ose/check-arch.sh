#!/usr/bin/env bash
# Usage: check-arch.sh <built-tree> <arch>
#
# Fails when any Mach-O file in <built-tree> lacks <arch> (lipo -archs). A cross build must not
# package host-arch binaries, and they hide in more places than the bundled node and node-gyp
# output (build/Release/*.node): prebuilt tools such as @vscode/ripgrep's bin/rg and
# prebuilds/<platform>-<arch>/ modules are copied in, not compiled. So every regular file is
# classified with `file`, and only Mach-O files (thin or universal) are checked. ELF and PE
# files from other platforms' prebuilds are not Mach-O and are skipped. (#1300)
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 <built-tree> <arch>" >&2; exit 2; }
tree="${1%/}"; want="$2"
[ -d "$tree" ] || { echo "not a directory: $tree" >&2; exit 2; }

bad=0; seen=0
while IFS= read -r -d '' f; do
  case "$(file -b "$f")" in *Mach-O*) ;; *) continue ;; esac
  seen=$((seen + 1))
  archs="$(lipo -archs "$f" 2>/dev/null || true)"
  case " $archs " in *" $want "*) ;; *) echo "not $want (${archs:-unreadable}): ${f#"$tree"/}"; bad=1 ;; esac
done < <(find "$tree" -type f -print0)

[ "$seen" -gt 0 ] || { echo "no Mach-O files in $tree" >&2; exit 1; }
[ "$bad" = 0 ] || exit 1
echo "all $seen Mach-O files contain $want"
