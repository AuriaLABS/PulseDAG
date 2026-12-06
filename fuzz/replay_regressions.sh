#!/usr/bin/env bash
# Replay committed regression inputs for one fuzz target, or for all targets.
# Individual-file mode preserves complete inputs; any panic fails the job.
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
  # Replay each file individually: corpus-mode length inference can truncate
  # large regressions. Use an isolated copy and an explicit full byte length.
  work=$(mktemp -d)
  trap 'rm -rf -- "$work"' EXIT
  while IFS= read -r -d '' input; do
    cp -- "$input" "$work/input"
    size=$(wc -c < "$work/input")
    max_len=$((size > 0 ? size : 1))
    echo "replay ${target}: ${input} (${size} bytes)"
    cargo fuzz run "$target" "$work/input" -- -runs=1 -max_len="$max_len" -timeout=10 -rss_limit_mb=2048
  done < <(find "$dir" -type f -print0 | sort -z)
  rm -rf -- "$work"
  trap - EXIT
done
