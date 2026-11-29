#!/usr/bin/env bash
# Runs the schema benchmark: per format a clean release build (wall time, stripped binary size
# over the no-format baseline, crate count), then the timings with every format, then a
# compile check for the mobile targets given as arguments.
set -euo pipefail
cd "$(dirname "$0")"

echo "BUILD format seconds binary_bytes crates"
for f in none prost capnp flatbuffers postcard bincode rmp cbor json hand; do
  dir="target-$f"
  if [ "$f" = none ]; then feats=(--no-default-features); else feats=(--no-default-features --features "$f"); fi
  start=$(date +%s)
  cargo build --release --quiet "${feats[@]}" --target-dir "$dir"
  seconds=$(( $(date +%s) - start ))
  cp "$dir/release/schema-bench" "bin-$f"
  strip "bin-$f"
  bytes=$(wc -c < "bin-$f" | tr -d ' ')
  crates=$(cargo tree --quiet "${feats[@]}" -e normal,build --prefix none | sed 's/ (\*)//' | sort -u | wc -l | tr -d ' ')
  echo "BUILD $f $seconds $bytes $crates"
  rm -rf "${dir:?}"
done

cargo run --release --quiet --target-dir target-all

for target in "$@"; do
  if cargo check --quiet --release --target "$target" --target-dir target-all; then
    echo "MOBILE $target ok"
  else
    echo "MOBILE $target failed"
  fi
done
