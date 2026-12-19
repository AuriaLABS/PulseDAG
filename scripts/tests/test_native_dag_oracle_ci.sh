#!/usr/bin/env bash
# Replay valid and invalid libtest results through the actual CI driver.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
sandbox=$(mktemp -d)
trap 'rm -rf "$sandbox"' EXIT
cd "$sandbox"
export PATH="$sandbox:$PATH"

cat > cargo <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1 $2 $3 $4 $5" == 'test --locked -p pulsedag-core --lib' && "$7 $8" == '-- --nocapture' ]] || exit 2
selector=$6
case "$selector" in
  native_anticone_matrix_v3::tests::) label=anticone count=6 ;;
  native_dag_relation_v3::tests::) label=pairwise count=5 ;;
  native_merge_set_v3::tests::verified_merge_set_survives_index_rebuild_and_out_of_order_side_history) label=arrival-order count=1; [[ "${9:-}" == '--exact' ]] || exit 2 ;;
  native_topological_evaluation_v3::tests::) label=topology count=4 ;;
  native_merge_set_v3::tests::all_comparison_) label=all-parent count=4 ;;
  native_merge_set_v3::tests::) label=merge-set count=14 ;;
  *) exit 2 ;;
esac
echo "$label" >> calls
pass="test result: ok. $count passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
if [[ $label == "$target" ]]; then
  case "$scenario" in
    absent) exit 0 ;;
    empty) echo 'test result: ok. 0 passed; 0 failed; 0 ignored;'; exit ;;
    short) count=$((count-1)); pass="test result: ok. $count passed; 0 failed; 0 ignored;" ;;
    ignored) echo "test result: ok. $count passed; 0 failed; 1 ignored;"; exit ;;
    wrong) echo 'test unrelated::tests::other ... ok'; echo "$pass"; exit ;;
    duplicate) echo "$pass" ;;
    failure) echo "$pass"; exit 101 ;;
    interrupted) echo "$pass"; exit 130 ;;
    repeated-name) echo "test ${selector}fixture1 ... ok"; echo "test ${selector}fixture1 ... ok"; echo "$pass"; exit ;;
  esac
fi
for ((i=1;i<=count;i++)); do
  if [[ $label == arrival-order ]]; then echo "test $selector ... ok"
  else echo "test ${selector}fixture$i ... ok"; fi
done
echo "$pass"
STUB
chmod +x cargo
printf '%s\n' anticone pairwise arrival-order topology all-parent merge-set > expected
export target scenario
target=valid scenario=valid
bash "$root/scripts/run_native_dag_oracle_tests.sh" > result 2>&1
diff -u expected calls
while IFS= read -r target; do
  for scenario in absent empty short ignored wrong duplicate failure interrupted repeated-name; do
    : > calls
    if bash "$root/scripts/run_native_dag_oracle_tests.sh" > result 2>&1; then
      echo "unexpected success for $target/$scenario" >&2
      exit 1
    fi
    grep -Fq '1 native DAG oracle scopes failed' result
    diff -u expected calls
  done
done < expected
echo 'PASS: six DAG selectors reject 54 invalid named test outcomes'
