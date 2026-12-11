#!/usr/bin/env bash
# Classification of per-node unique-block budget evidence in
# quiescence-metrics.json (budget_shed_node_json in the 5N/4M rehearsal).
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRIPT="$ROOT_DIR/scripts/v2_2_20_private_5n_4m_rehearsal.sh"

# Load only the function under test; the script itself runs a rehearsal.
eval "$(awk '/^budget_shed_node_json\(\)\{/,/^}/' "$SCRIPT")"
eval "$(awk '/^generic_getblock_counters_json\(\)\{/,/^}/' "$SCRIPT")"
declare -F budget_shed_node_json generic_getblock_counters_json >/dev/null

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

# Generic GetBlock registration counters: pre/post samples, strict schema,
# deltas only when comparable. Never changes the assessment.
c(){ printf '{"registrations_committed_total":%s,"registrations_consumed_total":%s,"exempt_saturated_deliveries_total":%s,"released_total":%s,"registrations_held":%s}' "$@"; }
out="$(budget_shed_node_json n2 3 7 2 0 0 1 "$(c 5 3 1 2 0)" "$(c 9 6 4 3 1)")"
jq -e '.assessment == "shed_recovered" and .generic_getblock.status == "observed"
  and .generic_getblock.delta_during_quiescence == {"registrations_committed_total":4,
    "registrations_consumed_total":3,"exempt_saturated_deliveries_total":3,"released_total":1}
  and .generic_getblock.post_quiescence.registrations_held == 1' <<<"$out" >/dev/null
# A counter that went down means a restart: inconclusive, no delta.
out="$(budget_shed_node_json n2 3 7 2 0 0 1 "$(c 5 3 1 2 0)" "$(c 9 2 4 3 0)")"
jq -e '.generic_getblock.status == "inconclusive" and .generic_getblock.reason == "reset"
  and .generic_getblock.delta_during_quiescence == null and .assessment == "shed_recovered"' <<<"$out" >/dev/null
# A held gauge going down is not a reset.
out="$(budget_shed_node_json n2 3 7 2 0 0 1 "$(c 5 3 1 2 4)" "$(c 5 3 1 2 0)")"
jq -e '.generic_getblock.status == "observed"' <<<"$out" >/dev/null
# Missing samples, missing fields, negative, fractional or string values.
for bad in "" "null" "not-json" '{"registrations_committed_total":1}' "$(c -1 0 0 0 0)" "$(c 1.5 0 0 0 0)" "$(c '"3"' 0 0 0 0)"; do
  out="$(budget_shed_node_json n2 3 7 2 0 0 1 "$(c 1 1 1 1 1)" "$bad")"
  jq -e '.generic_getblock.status == "inconclusive" and .generic_getblock.reason == "missing"
    and .generic_getblock.post_quiescence == null and .assessment == "shed_recovered"' <<<"$out" >/dev/null || {
    echo "expected missing for post sample: $bad" >&2; echo "$out" >&2; exit 1; }
done
out="$(budget_shed_node_json n2 3 7 2 0 0 1)"
jq -e '.generic_getblock.status == "inconclusive" and .generic_getblock.reason == "missing"' <<<"$out" >/dev/null

echo "PASS: budget shed evidence classification"
