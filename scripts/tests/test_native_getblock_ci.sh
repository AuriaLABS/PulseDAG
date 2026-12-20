#!/usr/bin/env bash
# Drive the actual shell verifier with controlled libtest output. A later
# successful selector must never hide an earlier failure or missing result.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
sandbox=$(mktemp -d)
trap 'rm -rf "$sandbox"' EXIT
cd "$sandbox"
export PATH="$sandbox:$PATH"

cat > cargo <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1 $2 $3 $4 $5" == '+1.91.0 test --locked -p pulsedag-p2p' && "${*: -2}" == '-- --nocapture' ]] || exit 2
case "$7" in
  native_v3_getblock_candidate_v1::tests) label=candidate; count=4 ;;
  native_v3_getblock_correlation_v1) label=correlation; count=4 ;;
  native_v3_sync_recovery_v1) label=recovery; count=11 ;;
  native_v3_noise_pull_controller_v1) label=controller; count=4 ;;
  native_v3_noise_pull_controller_real_swarm) label=real-noise; count=1 ;;
  *) exit 2 ;;
esac
echo "$label" >> calls
pass="test result: ok. $count passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
if [[ $label == "$target" ]]; then
  case "$scenario" in
    missing) exit 0 ;;
    empty) echo 'test result: ok. 0 passed; 0 failed; 0 ignored;'; exit ;;
    short) echo "test result: ok. $((count-1)) passed; 0 failed; 0 ignored;"; exit ;;
    ignored) echo "test result: ok. $count passed; 0 failed; 1 ignored;"; exit ;;
    duplicate) echo "$pass" ;;
    failure) echo "$pass"; exit 101 ;;
    interrupted) echo "$pass"; exit 130 ;;
  esac
fi
echo "$pass"
STUB
chmod +x cargo
printf '%s\n' candidate correlation recovery controller real-noise > expected
export target scenario
target=valid scenario=valid
bash "$root/scripts/run_native_getblock_tests.sh" > result 2>&1
diff -u expected calls
for target in candidate correlation recovery controller real-noise; do
  for scenario in missing empty short ignored duplicate failure interrupted; do
    : > calls
    if bash "$root/scripts/run_native_getblock_tests.sh" > result 2>&1; then
      echo "unexpected success for $target/$scenario" >&2
      exit 1
    fi
    grep -Fq '1 native GetBlock test scopes failed' result
    diff -u expected calls
  done
done
echo 'PASS: all five native selectors reject 35 missing, short, ignored, duplicate, failed or interrupted results'
