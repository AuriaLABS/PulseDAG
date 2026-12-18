#!/usr/bin/env bash
# Keep each original Cargo selector independently observable, sharing the target
# directory within one runner. An empty filter also exits zero in libtest.
set -euo pipefail

case "${1:-}" in
  p2p) evidence=ci-evidence/getblock-parity ;;
  daemon) evidence=ci-evidence/getblock-daemon ;;
  *) echo "usage: $0 p2p|daemon" >&2; exit 2 ;;
esac
mkdir -p "$evidence"
git rev-parse HEAD | tee "$evidence/sha.txt"
rustc --version | tee "$evidence/rustc.txt"

# The lower bounds are from the ENG-03 baseline. Allow new tests. Require
# one clean summary per selector, including on the two integration targets.
failures=0
run_scope() {
  local label=$1 minimum=$2
  shift 2
  local log="$evidence/$label.log"
  echo "::group::GetBlock $label"
  if ! cargo test --locked "$@" -- --nocapture 2>&1 | tee "$log"; then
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

library_scope() {
  run_scope "$1" "$2" -p pulsedag-p2p --lib "$1"
}

# Both jobs can be dispatched independently. Keep the two original pilot log names.
run_scope noise 2 -p pulsedag-p2p --test direct_getblock_noise_roundtrip_v1
library_scope direct_getblock_response_channel_v1 8

if [[ $1 == daemon ]]; then
  library_scope real_swarm_daemon_response_lane_regressions 2
  run_scope direct_getblock_authority 8 -p pulsedagd --bin pulsedagd direct_getblock_authority
else
  run_scope bindings 15 -p pulsedag-p2p --lib direct_getblock_swarm_bindings_v1
  run_scope full-duplex 4 -p pulsedag-p2p --test direct_getblock_full_duplex_test_only_v1
  library_scope direct_getblock_v1 5
  library_scope direct_getblock_codec_v1 2
  library_scope direct_getblock_pending_v1 5
  library_scope direct_getblock_outbound_v1 6
  library_scope direct_getblock_inbound_v1 4
  library_scope direct_getblock_dispatch_v1 4
  library_scope direct_getblock_accepted_snapshot_v1 3
  library_scope real_runtime_mode_initializes_without_loopback_labeling 1
  library_scope direct_getblock_swarm_event_sanitization_tests 1
  library_scope direct_getblock_live_request_gate_regressions 1
  library_scope peer_addressed_getblock_local_id_regressions 6
  library_scope failed_gossipsub_getblock_publish_releases_only_exact_local_ticket 1
  library_scope completed_getblock_ticket_cannot_be_erased_by_late_publish_failure 1
  library_scope exact_noise_outbound_failure_returns_only_original_daemon_local_request 1
  library_scope unbound_noise_outbound_failure_does_not_invent_a_daemon_request 1
  library_scope failed_noise_request_cleans_only_exact_local_ticket_and_records_transport_error_once 1
fi

if (( failures > 0 )); then
  echo "::error::$failures GetBlock test scopes failed"
  exit 1
fi
