# Sourced by build.sh. One retry rule for the build's network steps (#1463).
#
# GitHub's hosted runners lose the network for minutes at a time: on 2026-12-13 the darwin-arm64
# build timed out against electronjs.org and nodejs.org in one run and against github.com in the
# next, while the same job passed before and after. A step that reaches the network is tried four
# times, waiting 30 s, 60 s and 120 s in between (OSE_RETRY_WAIT sets the first wait), which
# covers a gap of that length. A dead network still fails the build, after the last attempt.

# retry_net <what the step is called> <command> [arguments...]
retry_net() {
  local what="$1" tries=4 wait="${OSE_RETRY_WAIT:-30}" attempt
  shift
  for attempt in 1 2 3 4; do
    if "$@"; then return 0; fi
    if [ "$attempt" = "$tries" ]; then
      echo "error: $what failed $tries times" >&2
      return 1
    fi
    echo "$what failed (attempt $attempt of $tries), retrying in ${wait}s" >&2
    sleep "$wait"
    wait=$((wait * 2))
  done
}
