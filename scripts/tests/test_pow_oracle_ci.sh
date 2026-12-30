#!/usr/bin/env bash
# Exercise the real test driver with a deterministic libtest fixture.
set -euo pipefail
root=$(git rev-parse --show-toplevel)
sandbox=$(mktemp -d)
trap 'rm -rf "$sandbox"' EXIT
cd "$sandbox"
export PATH="$sandbox:$PATH"

cat > cargo <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1 $2 $3 $4 $5" == 'test --locked -p pulsedag-core --lib' && "$7 $8 $9" == '-- --exact --nocapture' ]] || exit 2
name=$6
printf '%s\n' "$name" >> calls
pass="test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
if [[ $name == "$target" ]]; then
  case "$scenario" in
    absent) exit 0 ;;
    empty) echo 'test result: ok. 0 passed; 0 failed; 0 ignored;'; exit ;;
    wrong) echo 'test wrong::tests::unrelated ... ok'; echo "$pass"; exit ;;
    ignored) echo "test $name ... ignored"; echo 'test result: ok. 0 passed; 0 failed; 1 ignored;'; exit ;;
    duplicate) echo "$pass" ;;
    failure) echo "test $name ... ok"; echo "$pass"; exit 101 ;;
    interrupted) echo "test $name ... ok"; echo "$pass"; exit 130 ;;
  esac
fi
echo "test $name ... ok"
echo "$pass"
STUB
chmod +x cargo
cat > expected <<'NAMES'
pow_v3::tests::native_v3_compact_target_matches_independent_full_256_bit_vectors
header_v3::tests::matches_independent_native_v3_sha256_header_and_preimage_vectors
header_v3::tests::maximum_parent_window_has_a_bounded_canonical_envelope
pow_v3::tests::independent_kheavyhash_work_never_decides_a_v3_header
NAMES
export target scenario
target=valid scenario=valid
bash "$root/scripts/run_pow_oracle_tests.sh" > result 2>&1
diff -u expected calls
while IFS= read -r target; do
  for scenario in absent empty wrong ignored duplicate failure interrupted; do
    : > calls
    if bash "$root/scripts/run_pow_oracle_tests.sh" > result 2>&1; then
      echo "unexpected success for $target/$scenario" >&2
      exit 1
    fi
    grep -Fq '1 PoW oracle scopes failed' result
    diff -u expected calls
  done
done < expected
echo 'PASS: four exact oracle selectors reject 28 invalid test outcomes'
