#!/usr/bin/env bash
# Keep the five original useful native P2P selectors observable on one runner.
set -euo pipefail

evidence=$(mktemp -d)
trap 'rm -rf "$evidence"' EXIT
failures=0
run_scope() {
  local label=$1 minimum=$2
  shift 2
  local log="$evidence/$label.log"
  echo "::group::Native GetBlock $label"
  if ! cargo +1.91.0 test --locked -p pulsedag-p2p "$@" -- --nocapture 2>&1 | tee "$log"; then
    echo "::error::Cargo failed for $label"
    failures=$((failures + 1))
  elif ! awk -v min="$minimum" '
    /^test result:/ { summaries++ }
    /^test result: ok\. [0-9]+ passed; 0 failed; 0 ignored;/ && $4 >= min { clean++ }
    END { exit !(summaries == 1 && clean == 1) }
  ' "$log"; then
    echo "::error::Expected at least $minimum passing tests and no ignores for $label"
    failures=$((failures + 1))
  fi
  echo "::endgroup::"
}

run_scope candidate 4 --lib native_v3_getblock_candidate_v1::tests
run_scope correlation 4 --lib native_v3_getblock_correlation_v1
run_scope recovery 11 --lib native_v3_sync_recovery_v1
run_scope controller 4 --lib native_v3_noise_pull_controller_v1
run_scope real-noise 1 --test native_v3_noise_pull_controller_real_swarm

if (( failures > 0 )); then
  echo "::error::$failures native GetBlock test scopes failed"
  exit 1
fi
