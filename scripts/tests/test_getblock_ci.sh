#!/usr/bin/env bash
# Exercise the real test driver with deterministic Cargo output. In particular,
# a later success must never hide an earlier failed or missing test.
set -euo pipefail

root=$(git rev-parse --show-toplevel)
sandbox=$(mktemp -d)
trap 'rm -rf "$sandbox"' EXIT
cd "$sandbox"
GIT_DIR="$(git -C "$root" rev-parse --absolute-git-dir)"
export GIT_DIR
export PATH="$sandbox:$PATH"

cat > cargo <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1 $2" == 'test --locked' && "${*: -2}" == '-- --nocapture' ]] || exit 2
echo "$*" >> calls
pass='test result: ok. 20 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
if [[ "$*" == *" --test direct_getblock_noise_roundtrip_v1 "* ]]; then
  case "$scenario" in
    empty) echo 'test result: ok. 0 passed; 0 failed; 0 ignored;'; exit 0 ;;
    partial) echo 'test result: ok. 1 passed; 0 failed; 0 ignored;'; exit 0 ;;
    ignored) echo 'test result: ok. 2 passed; 0 failed; 1 ignored;'; exit 0 ;;
    absent) exit 0 ;;
    duplicate) echo "$pass" ;;
    failure) echo "$pass"; exit 101 ;;
  esac
fi
echo "$pass"
STUB
# The fixture runs before the pinned Rust installation and needs no toolchain.
printf '#!/usr/bin/env bash\necho fixture\n' > rustc
chmod +x cargo rustc
export scenario
for lane in p2p daemon; do
  for scenario in pass empty partial ignored absent duplicate failure; do
    : > calls
    if bash "$root/scripts/run_getblock_tests.sh" "$lane" > result 2>&1; then
      [[ $scenario == pass ]] || { echo "unexpected success for $lane/$scenario"; exit 1; }
    else
      [[ $scenario != pass ]] || { cat result; exit 1; }
      grep -Fq '1 GetBlock test scopes failed' result
    fi
    if [[ $lane == p2p ]]; then
      test "$(wc -l < calls)" -eq 20
      grep -Fq -- '--lib direct_getblock_swarm_bindings_v1 ' calls
    else
      test "$(wc -l < calls)" -eq 4
      grep -Fq -- '--bin pulsedagd direct_getblock_authority ' calls
    fi
  done
done
echo 'PASS: both GetBlock lanes reject empty, partial, ignored, missing, duplicate and failed test results'
