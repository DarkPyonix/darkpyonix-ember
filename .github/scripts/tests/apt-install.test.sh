#!/usr/bin/env bash
# Tests .github/scripts/release/apt-install.sh with a stand-in apt-get.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/../release/apt-install.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
# apt-get fails its first $FAIL installs; every call is written down
cat > "$tmp/bin/apt-get" <<'S'
#!/usr/bin/env bash
echo "$1" >> "$LOG"
[ "$1" = update ] || { echo "$*" >> "$LOG.args"; [ "$(grep -c install "$LOG")" -gt "$FAIL" ]; }
S
printf '#!/usr/bin/env bash\nexec "$@"\n' > "$tmp/bin/sudo"
chmod +x "$tmp/bin/"*
export PATH="$tmp/bin:$PATH" LOG="$tmp/log" APT_INSTALL_WAIT=0
fail=0
# try <what> <failed installs> <expected exit> <expected calls>
try() {
  rm -f "$LOG" "$LOG.args"; code=0
  FAIL="$2" bash "$script" rpm patchelf >/dev/null 2>&1 || code=$?
  calls="$(tr '\n' ' ' < "$LOG" 2>/dev/null || true)"
  if [ "$code" = "$3" ] && [ "$calls" = "$4" ]; then echo "ok    $1"; else echo "FAIL  $1: exit $code, calls: $calls" >&2; fail=1; fi
}
try "the list is read again before an install" 0 0 "update install "
try "a failed install reads the list again" 1 0 "update install update install "
try "three failures are an error" 9 1 "update install update install update install "
if grep -q -- '--no-install-recommends rpm patchelf$' "$LOG.args" 2>/dev/null; then echo "ok    the packages are passed on"; else echo "FAIL  the packages are passed on" >&2; fail=1; fi
if bash "$script" >/dev/null 2>&1; then echo "FAIL  no package is an error" >&2; fail=1; else echo "ok    no package is an error"; fi
exit "$fail"
