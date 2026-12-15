# Native decoder fuzzing (ENG-02, #1622)

Initial isolated cargo-fuzz workspace, stacked on #1618. No dependency added to the production workspace. Pinned cargo-fuzz 0.13.1, libfuzzer-sys 0.4.10 and nightly-2026-06-15. Install the executable on stable Rust 1.91.0 and run instrumented targets on the pinned nightly. `fuzz/Cargo.lock` is committed and CI resolves with `--locked`; update it deliberately when the workspace lock changes. No local compilation or campaign success is claimed.

From repository root:

```sh
rustup toolchain install 1.91.0 --profile minimal
rustup toolchain install nightly-2026-06-15 --profile minimal
cargo +1.91.0 install cargo-fuzz --version 0.13.1 --locked
cargo +nightly-2026-06-15 metadata --locked --manifest-path fuzz/Cargo.toml --format-version 1 >/dev/null
python3 fuzz/seed_corpus.py
cargo +nightly-2026-06-15 fuzz run tx_v3_bin -- -max_total_time=60 -seed=1622 -max_len=400000 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run p2p_message -- -max_total_time=60 -seed=1622 -max_len=524288 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run direct_getblock -- -max_total_time=60 -seed=1622 -max_len=524288 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run header_v3 -- -max_total_time=60 -seed=1622 -max_len=65536 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run p2p_carriers -- -max_total_time=60 -seed=1622 -max_len=131072 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run p2p_sessions -- -max_total_time=60 -seed=1622 -max_len=4096 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run getblock_candidate -- -max_total_time=60 -seed=1622 -max_len=2097152 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run p2p_dispatch -- -max_total_time=60 -seed=1622 -max_len=65536 -timeout=5 -rss_limit_mb=2048
```

Generated seeds are structural, not signed or consensus-authorized. Preserve the exact crashing input and SHA; reproduce with the same target, minimize using cargo fuzz tmin, fix and add a deterministic regression. PR smoke is not evidence of exhaustive safety. P2P smoke cap is 512 KiB, not the full response limit; longer campaigns, raw transport framing, full size boundary coverage, block bodies and resource/mutation invariants remain outstanding. `header_v3` covers native v3 header JSON (round-trip, shape gate, canonical bytes, chain binding, hash and PoW evaluation); `p2p_carriers` covers the compact-relay, protocol-sync and fast-sync carrier decoders, including announcement validation and reconstruction planning. `p2p_sessions` drives sequences of inbound carriers from several peers, route authorization, disconnects, and registration/abandonment of genuine compact-block reconstruction states (more than the per-peer quota, including large states that approach retained-byte budgets) against the real compact-relay and fast-sync session books. It checks that gated routes never mutate sessions, registration requires an authorized session and moves the per-peer count by exactly one, quota errors happen only at the quota, abandon accounting is exact, in-flight state never outlives its session, and disconnects clear it. `getblock_candidate` covers the native-v3 GetBlock candidate decoder in three modes: raw bytes, byte patches over a valid candidate, and structured field mutations (reward claim, extra and duplicate transactions, header bits, nonce, height, state root, parents) with txids, Merkle root, block hash and the correlated request recomputed so mutated bodies reach the envelope, reward-claim and PoW gates; accepted candidates are re-checked independently. `p2p_dispatch` drives sequences of untrusted wire messages from several peers (author and forwarding transport chosen independently) through the real inbound dispatch path (`dispatch_network_message_with_transport_peer`, reached through `pulsedag_p2p::fuzz_dispatch`, compiled only for tests and `cfg(fuzzing)`) on one shared state: raw bytes, patched structural seeds for every inbound message kind, and seeds bound to another chain. Identity state (known block hashes and seen message ids) is compared as exact sets, not counts; telemetry counters and peer scores are deliberately excluded because they legitimately move on rejection. Each message must emit at most one inbound event; known blocks are never removed or replaced; a message rejected for decoding or for its chain emits nothing and leaves both identity sets exactly unchanged; a well-formed message for another chain must decode and then be rejected for its chain (not fail decoding). The same invariants run as an ordinary unit test (`dispatch_invariants_hold_for_mutated_and_random_wire_messages`). Not yet covered: block bodies outside the GetBlock candidate path. Keep all existing tests. No network activity or launch activation.

## Regressions and scheduled campaigns

- `fuzz/regressions/<target>/` holds inputs replayed on every smoke run and before every
  campaign (`fuzz/replay_regressions.sh [target...]`). See `fuzz/regressions/README.md` for
  the crash-to-regression procedure (`fuzz/promote_crash.sh`).
- `.github/workflows/native-decoder-fuzz-campaign.yml` runs a daily coverage-guided campaign
  per target (30 minutes by default, configurable on manual dispatch). The corpus persists
  between runs through the Actions cache and is minimized with `cargo fuzz cmin` after each
  successful run. Crashes fail the job and are uploaded as artifacts for 30 days. Scheduled
  runs only start once the workflow is on the default branch.
