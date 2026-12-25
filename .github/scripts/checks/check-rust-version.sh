#!/usr/bin/env bash
# Every workflow and action installs the same, fixed Rust. With `stable`, a new Rust release brings
# new clippy lints into a pull request that did not touch the code they name. To move to a newer
# Rust, change every `dtolnay/rust-toolchain@` line in one pull request that also fixes its lints.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."

versions="$(git grep -hoE 'dtolnay/rust-toolchain@[^[:space:]]+' -- .github/workflows .github/actions | sort -u)"
if [[ "$(wc -l <<<"$versions")" -ne 1 || ! "$versions" =~ @[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "error: workflows must all install one fixed Rust version (x.y.z); found:" >&2
    echo "$versions" >&2
    exit 1
fi
echo "ok: ${versions#*@}"
