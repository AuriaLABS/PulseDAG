# Fuzz regressions (ENG-02)

Every input here is replayed on each fuzz smoke run and before every scheduled
campaign. A replay fails the job if any input panics, so a fixed bug cannot
silently come back.

Layout: one directory per target, `fuzz/regressions/<target>/<name>`. Names
describe what the input exercises; crash inputs keep the libFuzzer hash as a
suffix.

## Turning a crash into a regression

1. Download the crash from the failed job's artifact (`fuzz/artifacts/<target>/crash-*`).
2. Reproduce locally: `cargo +nightly-2026-06-15 fuzz run <target> <crash-file>`.
3. Fix the node (or the harness, if the harness was wrong) in a reviewed PR.
4. Promote the input in the same PR:
   `fuzz/promote_crash.sh <target> <crash-file> <short-description>`.
5. Confirm it replays cleanly: `fuzz/replay_regressions.sh <target>`.

## Boundary inputs

Inputs that are not crashes but pin a hard-to-reach state also live here, so
the replay checks them on every run:

- `getblock_candidate/structured-reaches-pow-gate-*`: structured mutation of a
  valid candidate with recomputed commitments; one is rejected at the PoW gate,
  one is accepted (independent re-checks run on it).
- `p2p_sessions/in-flight-quota-abandon-disconnect`: drives one peer past the
  64-entry in-flight quota, abandons, re-registers and disconnects.

## Replay self-test

The `replay-selftest` job in `native-decoder-fuzz.yml` runs `replay_regressions.sh`
with the pinned toolchain against the test-only `replay_selftest` target. Each input
declares its own length, so any truncation panics. Complete empty, small and
1,500,000-byte inputs must replay cleanly; a 1,500,000-byte input whose crash marker
is its final byte must make the replay exit nonzero, and no temporary directory may
remain. `replay_selftest` is not part of the smoke matrix or the scheduled campaigns,
and its inputs are generated in CI, not committed.
