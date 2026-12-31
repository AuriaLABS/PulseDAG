#!/usr/bin/env bash
# Run each named oracle comparison against the same locked core build.
set -euo pipefail

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
failures=0
run_exact() {
  local name=$1 log="$logs/$2.log"
  echo "::group::PoW oracle $name"
  if ! cargo test --locked -p pulsedag-core --lib "$name" -- --exact --nocapture 2>&1 | tee "$log"; then
    echo "::error::Cargo failed for $name"
    failures=$((failures + 1))
  elif ! awk -v name="$name" '
    /^test result:/ { summaries++ }
    /^test result: ok\. 1 passed; 0 failed; 0 ignored;/ { clean++ }
    $0 == ("test " name " ... ok") { matches++ }
    END { exit !(summaries == 1 && clean == 1 && matches == 1) }
  ' "$log"; then
    echo "::error::Expected one passing named test and no ignores for $name"
    failures=$((failures + 1))
  fi
  echo "::endgroup::"
}

run_exact pow_v3::tests::native_v3_compact_target_matches_independent_full_256_bit_vectors compact-target
run_exact header_v3::tests::matches_independent_native_v3_sha256_header_and_preimage_vectors header-sha
run_exact header_v3::tests::maximum_parent_window_has_a_bounded_canonical_envelope parent-boundary
run_exact pow_v3::tests::independent_kheavyhash_work_never_decides_a_v3_header legacy-work

if (( failures > 0 )); then
  echo "::error::$failures PoW oracle scopes failed"
  exit 1
fi
