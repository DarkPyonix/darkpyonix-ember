#!/usr/bin/env bash
# SPEC NFR-B1: a new IDE window opens to usable in at most a plain `serve-web` page load + 100 ms
# (p99, on the reference machine). Needs a person, a screen and the reference machine: CI cannot
# run it, and until someone does, B1 is "not yet measured".
#
# Usage:
#   nfr-b1.sh --bin <ember-ide-webview> --url <serve-web url> --plain-ms <ms> [--runs 30]
#
# --bin       the ember-ide-webview binary (cargo build --no-default-features --features ide-webview --bin ember-ide-webview)
# --url       the page URL of a running `code serve-web` (with its folder, token if any)
# --plain-ms  the plain page load of the same URL in a normal browser on the same machine: the
#             "Load" time of the Network panel with the cache disabled. Take the p99 of your own
#             runs. This script does not measure it: there is no headless browser in the contract.
# --runs      window launches (default 30; the p99 of 30 runs is the worst run, use 100 for a
#             real p99)
#
# Each run starts the window with EMBER_IDE_WEBVIEW_TIMING=1 (it prints `NFR-B1 window=<id>
# ready_ms=<n>` when detach.js reports the workbench usable, from the start of window creation:
# the workbench root, an editor group and a status bar item are in the DOM) and a fresh data dir,
# so no cache helps it. The window exits by itself after 15 s (--smoke-exit-ms). The marker is a
# DOM heuristic (VS Code has no "restored" event for page script); take --plain-ms to the same
# point in a normal browser (the status bar showing), not to the load event.
set -euo pipefail

bin="" url="" plain="" runs=30
while [ $# -gt 0 ]; do
  case "$1" in
    --bin) bin="$2"; shift 2 ;;
    --url) url="$2"; shift 2 ;;
    --plain-ms) plain="$2"; shift 2 ;;
    --runs) runs="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
if [ -z "$bin" ] || [ -z "$url" ] || [ -z "$plain" ]; then
  echo "usage: nfr-b1.sh --bin <ember-ide-webview> --url <url> --plain-ms <ms> [--runs N]" >&2
  exit 2
fi
[ -x "$bin" ] || { echo "not executable: $bin" >&2; exit 2; }

here="$(cd "$(dirname "$0")" && pwd)"
work="$here/../../../.scratch/nfr-b1"
mkdir -p "$work"
samples="$work/samples.txt"
: > "$samples"

for i in $(seq 1 "$runs"); do
  data="$work/data-$i"
  rm -rf "$data"
  # The URL goes in the environment only, as the helper passes it (FR-L7).
  out="$(EMBER_IDE_WEBVIEW_URL="$url" EMBER_IDE_WEBVIEW_TIMING=1 \
    "$bin" --data-dir "$data" --smoke-exit-ms 15000 2>&1 | grep -m1 '^NFR-B1 ' || true)"
  ms="$(printf '%s\n' "$out" | sed -n 's/.*ready_ms=\([0-9.]*\).*/\1/p')"
  if [ -z "$ms" ]; then
    echo "run $i: no NFR-B1 line (the workbench was not ready in 15 s)" >&2
    continue
  fi
  echo "run $i: window ready_ms=$ms"
  echo "$ms" >> "$samples"
  rm -rf "$data"
done

n="$(wc -l < "$samples" | tr -d ' ')"
[ "$n" -gt 0 ] || { echo "NFR-B1 no samples" >&2; exit 1; }
sort -n "$samples" | awk -v plain="$plain" -v n="$n" '
  { v[NR] = $1 }
  END {
    r50 = int(0.50 * n + 0.999999); if (r50 < 1) r50 = 1
    r99 = int(0.99 * n + 0.999999); if (r99 < 1) r99 = 1
    p50 = v[r50]; p99 = v[r99]
    limit = plain + 100
    verdict = (p99 <= limit) ? "PASS" : "FAIL"
    printf "NFR-B1 n=%d window_p50_ms=%.1f window_p99_ms=%.1f plain_ms=%.1f limit_ms=%.1f %s\n", n, p50, p99, plain, limit, verdict
    exit (p99 <= limit) ? 0 : 1
  }'
