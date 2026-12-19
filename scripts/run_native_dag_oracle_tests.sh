#!/usr/bin/env bash
# Preserve the original six selectors, including the narrower merge-set checks.
set -euo pipefail

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
failures=0
run_scope() {
  local label=$1 count=$2 mode=$3 name=$4
  shift 4
  local log="$logs/$label.log"
  echo "::group::Native DAG oracle $label"
  if ! cargo test --locked -p pulsedag-core --lib "$name" -- --nocapture "$@" 2>&1 | tee "$log"; then
    echo "::error::Cargo failed for $label"
    failures=$((failures + 1))
  elif ! awk -v count="$count" -v mode="$mode" -v name="$name" '
    /^test result:/ {
      summaries++
      if ($0 ~ /^test result: ok\. [0-9]+ passed; 0 failed; 0 ignored;/) {
        passed = $4
        clean++
      }
    }
    /^test [^ ]+ \.\.\. ok$/ {
      if (index($2, name) != 1 || seen[$2]++) bad++
      if (mode == "exact-name" && $2 != name) bad++
      named++
    }
    END {
      enough = (mode == "minimum" ? passed >= count : passed == count)
      exit !(summaries == 1 && clean == 1 && enough && named == passed && bad == 0)
    }
  ' "$log"; then
    echo "::error::Invalid named test results for $label"
    failures=$((failures + 1))
  fi
  echo "::endgroup::"
}

run_scope anticone 6 exact-count native_anticone_matrix_v3::tests::
run_scope pairwise 5 minimum native_dag_relation_v3::tests::
run_scope arrival-order 1 exact-name native_merge_set_v3::tests::verified_merge_set_survives_index_rebuild_and_out_of_order_side_history --exact
run_scope topology 4 exact-count native_topological_evaluation_v3::tests::
run_scope all-parent 4 exact-count native_merge_set_v3::tests::all_comparison_
run_scope merge-set 14 minimum native_merge_set_v3::tests::

if (( failures > 0 )); then
  echo "::error::$failures native DAG oracle scopes failed"
  exit 1
fi
