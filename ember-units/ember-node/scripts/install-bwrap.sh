#!/usr/bin/env bash
# Installs bubblewrap (bwrap), which a Linux ember-node requires to run Codex's sandboxed commands
# (docs/SPEC.md FR-X9l). Ships in the Linux ember-node release archive; run it once per computer:
#
#   ./install-bwrap.sh          install the distribution's bubblewrap package with sudo, then check it
#   ./install-bwrap.sh --check  only check that bwrap runs and can create a sandbox
#
# It uses the first package manager it finds (apt-get, dnf, yum, zypper, pacman, apk) and prints
# each privileged command before running it. The check runs `true` under the namespaces every
# sandbox uses; when it fails, the kernel stops unprivileged user namespaces (on Ubuntu 24.04 and
# later: sysctl kernel.apparmor_restrict_unprivileged_userns=0, or an AppArmor profile for bwrap).
# Without a working bwrap the node still serves unsandboxed work and refuses sandboxed commands
# with SANDBOX_UNAVAILABLE.
set -euo pipefail

log() { echo "install-bwrap: $*" >&2; }
die() { log "error: $*"; exit 1; }

[ "$(uname -s)" = Linux ] || die "bubblewrap is for Linux nodes; this is $(uname -s)"

check() {
  local bwrap truth
  bwrap="${EMBER_NODE_BWRAP:-$(command -v bwrap || true)}"
  [ -n "$bwrap" ] && [ -x "$bwrap" ] || die "bwrap is not installed"
  truth="$(command -v true)"
  if ! "$bwrap" --unshare-user --unshare-pid --unshare-ipc --unshare-net --ro-bind / / \
      --dev /dev --proc /proc --die-with-parent -- "$truth"; then
    die "$bwrap cannot create a sandbox: the kernel must allow unprivileged user namespaces \
(on Ubuntu: sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0)"
  fi
  log "ok: $bwrap creates sandboxes"
}

if [ "${1:-}" = "--check" ]; then
  check
  exit 0
fi

run() {
  log "+ sudo $*"
  sudo "$@"
}

if [ -n "${EMBER_NODE_BWRAP:-}" ]; then
  log "EMBER_NODE_BWRAP names $EMBER_NODE_BWRAP; checking it instead of installing"
elif ! command -v bwrap >/dev/null 2>&1; then
  if command -v apt-get >/dev/null 2>&1; then
    run apt-get update
    run apt-get install -y --no-install-recommends bubblewrap
  elif command -v dnf >/dev/null 2>&1; then
    run dnf install -y bubblewrap
  elif command -v yum >/dev/null 2>&1; then
    run yum install -y bubblewrap
  elif command -v zypper >/dev/null 2>&1; then
    run zypper --non-interactive install bubblewrap
  elif command -v pacman >/dev/null 2>&1; then
    run pacman -S --noconfirm --needed bubblewrap
  elif command -v apk >/dev/null 2>&1; then
    run apk add bubblewrap
  else
    die "no known package manager; install bubblewrap by hand"
  fi
else
  log "bwrap is already installed"
fi
check
