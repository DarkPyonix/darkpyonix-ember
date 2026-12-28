#!/usr/bin/env bash
# Installs Ubuntu packages on a CI machine: apt-install.sh <package>...
#
# The machine's own package list is as old as its image, and a mirror no longer holds the versions
# it names (404). So the list is read right before, and read again when an install fails.
set -euo pipefail
[ $# -gt 0 ] || { echo "usage: apt-install.sh <package>..." >&2; exit 2; }
for try in 1 2 3; do
    if sudo apt-get update && sudo apt-get install -y --no-install-recommends "$@"; then exit 0; fi
    echo "apt: try $try of 3 failed" >&2
    [ "$try" = 3 ] || sleep "${APT_INSTALL_WAIT:-20}"
done
exit 1
