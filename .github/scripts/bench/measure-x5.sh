#!/usr/bin/env bash
# FR-X5 / NFR-X1 (#81): runs ember-node's test `record_per_session_cost`, built with the feature `measure`
# (ember-units/ember-node/tests/memory.rs) in a release build and prints a SPEC-ready line with
# the environment (OS, CPU, memory, rustc, git commit).
#
# The test runs the node in-process on the in-memory transport. Each session is one file write
# (64 KiB), a read with hash, a stat and a list. It prints CSV `sessions,rss_kib,cpu_ms` after 0,
# 10, 50, 100, 200, 500 and 1000 cumulative sessions; RSS is the whole test process, CPU is user
# plus system time from getrusage.
#
# Usage:
#   measure-x5.sh                 build and run (heavy: run it under the heavy lock), then report
#   measure-x5.sh --parse FILE    report from recorded test output (no cargo; used by the test)
#
# Environment overrides (for the test, or to describe a machine by hand): X5_OS, X5_CPU, X5_MEM,
# X5_RUSTC, X5_COMMIT, X5_DATE. When the script runs cargo, the raw output is kept in .scratch/x5/.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"

os_name() {
    if [[ $(uname -s) == Darwin ]]; then
        echo "macOS $(sw_vers -productVersion)"
    elif [[ -r /etc/os-release ]]; then
        (. /etc/os-release; echo "${PRETTY_NAME:-Linux}")
    else
        uname -sr
    fi
}
cpu_name() {
    if [[ $(uname -s) == Darwin ]]; then
        sysctl -n machdep.cpu.brand_string
    else
        local m
        m="$(awk -F': ' '/^model name/ {print $2; exit}' /proc/cpuinfo 2>/dev/null || true)"
        # Raspberry Pi and other ARM boards name the board in /proc/device-tree/model.
        if [[ -z $m && -r /proc/device-tree/model ]]; then m="$(tr -d '\0' </proc/device-tree/model)"; fi
        echo "${m:-$(uname -m)}"
    fi
}
mem_gib() {
    local kib
    if [[ $(uname -s) == Darwin ]]; then
        kib=$(( $(sysctl -n hw.memsize) / 1024 ))
    else
        kib=$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)
    fi
    awk -v k="$kib" 'BEGIN { printf "%.0f GiB RAM", k / 1048576 }'
}

if [[ ${1:-} == --parse ]]; then
    raw="${2:?--parse needs a file}"
else
    mkdir -p "$repo/.scratch/x5"
    raw="$repo/.scratch/x5/record-$(date +%Y%m%d-%H%M%S).txt"
    set +e
    (
        cd "$repo/ember-units/ember-node"
        CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" cargo test --release --locked --features measure \
            --test memory -- --nocapture --exact record_per_session_cost
    ) 2>&1 | tee "$raw"
    status=${PIPESTATUS[0]}
    set -e
    if [[ $status -ne 0 ]]; then echo "measure-x5: cargo test failed, output in $raw" >&2; exit 1; fi
fi

os="${X5_OS:-$(os_name)}"
cpu="${X5_CPU:-$(cpu_name)}"
mem="${X5_MEM:-$(mem_gib)}"
rustc="${X5_RUSTC:-$(rustc -V 2>/dev/null | awk '{print $2}')}"
commit="${X5_COMMIT:-$(git -C "$repo" rev-parse --short HEAD 2>/dev/null)}"
day="${X5_DATE:-$(date +%Y-%m-%d)}"

awk -v env="$cpu, $mem, $os, rustc $rustc, commit $commit, release build" -v day="$day" '
function grp(n,   s, neg) {
    neg = n < 0; if (neg) n = -n; s = ""; n = n ""
    while (length(n) > 3) { s = "," substr(n, length(n) - 2) s; n = substr(n, 1, length(n) - 3) }
    return (neg ? "-" : "") n s
}
/^[0-9]+,[0-9]+,[0-9]+$/ { split($0, f, ","); n++; ses[n] = f[1]; rss[n] = f[2]; cpu[n] = f[3] }
END {
    if (n < 3 || ses[1] != 0) { print "measure-x5: no sessions,rss_kib,cpu_ms rows found" > "/dev/stderr"; exit 1 }
    rows = ""
    for (i = 1; i <= n; i++) rows = rows (i > 1 ? ", " : "") "`" grp(ses[i]) ": " grp(rss[i]) " KiB / " grp(cpu[i]) " ms`"
    # Warm-up ends at 50 sessions (the row after it is where SPEC counts growth from).
    w = 2; for (i = 1; i <= n; i++) if (ses[i] == 50) w = i
    growth = rss[n] - rss[w]
    printf "Measured %s (%s): `record_per_session_cost` recorded %s (%s%s KiB over %s post-warmup sessions, ~%.1f ms CPU/session).\n", \
        day, env, rows, (growth >= 0 ? "+" : ""), grp(growth), grp(ses[n] - ses[w]), (cpu[n] - cpu[1]) / ses[n]
}' "$raw"
