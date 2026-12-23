#!/usr/bin/env bash
# Tests .github/scripts/bench/measure-x5.sh (FR-X5, NFR-X1, #81) on recorded test output.
# No cargo: --parse reads the fixture, and X5_* pin the environment.
# The fixture's rows are the ones recorded on 2026-11-22 (Apple M1, SPEC FR-X5); the cargo
# lines around them are the shape `cargo test -- --nocapture` prints.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
script="$here/../measure-x5.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export X5_OS="macOS 26.5.1" X5_CPU="Apple M1" X5_MEM="16 GiB RAM" X5_RUSTC="1.91.0" X5_COMMIT="abc1234" X5_DATE="2026-11-22"

out=""
fail() { echo "FAIL: $*" >&2; echo "$out" >&2; exit 1; }
ok() { echo "ok    $*"; }

out="$(bash "$script" --parse "$here/fixtures/x5-record.txt")"
want='Measured 2026-11-22 (Apple M1, 16 GiB RAM, macOS 26.5.1, rustc 1.91.0, commit abc1234, release build): `record_per_session_cost` recorded `0: 8,560 KiB / 6 ms`, `10: 14,144 KiB / 38 ms`, `50: 14,320 KiB / 163 ms`, `100: 14,400 KiB / 317 ms`, `200: 14,400 KiB / 615 ms`, `500: 14,528 KiB / 1,578 ms`, `1,000: 14,624 KiB / 3,021 ms` (+304 KiB over 950 post-warmup sessions, ~3.0 ms CPU/session).'
[[ $out == "$want" ]] || fail "SPEC line differs; want: $want"
ok "SPEC line: environment, every row with thousands separators, growth after 50 sessions, CPU per session"

# RSS that falls after warm-up is reported as a negative growth, not wrapped.
printf 'sessions,rss_kib,cpu_ms\n0,9000,5\n50,20000,150\n1000,19000,2005\n' > "$work/down.txt"
out="$(bash "$script" --parse "$work/down.txt")"
grep -qF '(-1,000 KiB over 950 post-warmup sessions, ~2.0 ms CPU/session)' <<<"$out" || fail "negative growth"
ok "falling RSS gives a negative growth"

# Output with no CSV rows (a failed or filtered run) is an error, not an empty line.
printf 'running 0 tests\n' > "$work/empty.txt"
if out="$(bash "$script" --parse "$work/empty.txt" 2>&1)"; then fail "no rows should fail"; fi
grep -q 'no sessions,rss_kib,cpu_ms rows found' <<<"$out" || fail "error message"
ok "no rows is an error"
