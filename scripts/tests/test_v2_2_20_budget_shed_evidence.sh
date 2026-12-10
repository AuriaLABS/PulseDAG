#!/usr/bin/env bash
# Classification of per-node unique-block budget evidence in
# quiescence-metrics.json (budget_shed_node_json in the 5N/4M rehearsal).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRIPT="$ROOT_DIR/scripts/v2_2_20_private_5n_4m_rehearsal.sh"

# Load only the function under test; the script itself runs a rehearsal.
eval "$(awk '/^budget_shed_node_json\(\)\{/,/^}/' "$SCRIPT")"
declare -F budget_shed_node_json >/dev/null

check(){
  local expected="$1"; shift
  local out
  out="$(budget_shed_node_json "$@")"
  jq -e --arg expected "$expected" '.assessment == $expected' <<<"$out" >/dev/null || {
    echo "expected assessment=$expected for args: $*" >&2
    echo "got: $out" >&2
    exit 1
  }
}

# node pre post pre_pending post_pending post_lag post_distinct_tips
check none             n1 0  0  0 0 0 1
check shed_recovered   n2 3  7  2 0 0 1
check shed_unrecovered n3 3  7  2 4 0 1   # requests still pending
check shed_unrecovered n4 0  5  0 0 67 1  # node still lagging
check shed_unrecovered n5 0  5  0 0 0 2   # network not converged
check counter_reset    n1 9  2  0 0 0 1   # node restarted between samples
check unavailable      n2 unavailable unavailable 0 0 0 1
check unavailable      n3 4  unavailable 0 0 0 1

# Delta is reported only when both samples are comparable.
out="$(budget_shed_node_json n2 3 7 2 0 0 1)"
jq -e '.shed_delta_during_quiescence == 4 and .pre_quiescence_shed_total == 3
  and .post_quiescence_shed_total == 7 and .post_quiescence_pending_block_requests == 0
  and .post_quiescence_lag_from_max_height == 0 and .node == "n2"' <<<"$out" >/dev/null
out="$(budget_shed_node_json n1 9 2 0 0 0 1)"
jq -e '.shed_delta_during_quiescence == null' <<<"$out" >/dev/null

# Generic GetBlock registration counters are passed through as reported;
# absent or malformed input becomes null and never changes the assessment.
out="$(budget_shed_node_json n2 3 7 2 0 0 1 \
  '{"registered_total":5,"exempt_answers_total":3,"released_total":2,"registrations_live":0}')"
jq -e '.assessment == "shed_recovered" and .generic_getblock.exempt_answers_total == 3
  and .generic_getblock.registrations_live == 0' <<<"$out" >/dev/null
out="$(budget_shed_node_json n2 3 7 2 0 0 1)"
jq -e '.generic_getblock == null and .assessment == "shed_recovered"' <<<"$out" >/dev/null
out="$(budget_shed_node_json n2 3 7 2 0 0 1 'not-json')"
jq -e '.generic_getblock == null and .assessment == "shed_recovered"' <<<"$out" >/dev/null

echo "PASS: budget shed evidence classification"
