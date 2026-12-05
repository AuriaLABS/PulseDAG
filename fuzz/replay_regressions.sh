#!/usr/bin/env bash
# Replay committed regression inputs for one fuzz target, or for all targets.
# Each input is executed once (-runs=0); any panic fails with libFuzzer's exit code.
set -euo pipefail
cd "$(dirname "$0")/.."
targets=("$@")
if [ ${#targets[@]} -eq 0 ]; then
  mapfile -t targets < <(find fuzz/regressions -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort)
fi
for target in "${targets[@]}"; do
  dir="fuzz/regressions/${target}"
  if [ ! -d "$dir" ] || [ -z "$(find "$dir" -type f -print -quit)" ]; then
    echo "replay ${target}: no regression inputs"
    continue
  fi
  count=$(find "$dir" -type f | wc -l)
  echo "replay ${target}: ${count} input(s)"
  # A read-only copy keeps libFuzzer from adding files to the committed directory.
  work=$(mktemp -d)
  cp "$dir"/* "$work"/
  cargo fuzz run "$target" "$work" -- -runs=0 -timeout=10 -rss_limit_mb=2048
  rm -rf "$work"
done
