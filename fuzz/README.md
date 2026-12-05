# Native decoder fuzzing (ENG-02, #1622)

Initial isolated cargo-fuzz workspace, stacked on #1618. No dependency added to the production workspace. Pinned cargo-fuzz 0.13.1, libfuzzer-sys 0.4.10 and nightly-2026-06-15. Install the pinned cargo-fuzz executable with stable Rust 1.91.0; execute instrumented fuzz builds with the pinned nightly. The initial CI derives an isolated lock from the repository lock and retains the resolved fuzz/Cargo.lock as evidence. **Review and commit that resolved lock before declaring reproducible final acceptance.** No local compilation or campaign success is claimed.

From repository root:

```sh
rustup toolchain install 1.91.0 --profile minimal
rustup toolchain install nightly-2026-06-15 --profile minimal
cargo +1.91.0 install cargo-fuzz --version 0.13.1 --locked
test -f fuzz/Cargo.lock || cp Cargo.lock fuzz/Cargo.lock
cargo +nightly-2026-06-15 metadata --manifest-path fuzz/Cargo.toml --format-version 1 >/dev/null
python3 fuzz/seed_corpus.py
cargo +nightly-2026-06-15 fuzz run tx_v3_bin -- -max_total_time=60 -seed=1622 -max_len=400000 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run p2p_message -- -max_total_time=60 -seed=1622 -max_len=524288 -timeout=5 -rss_limit_mb=2048
cargo +nightly-2026-06-15 fuzz run direct_getblock -- -max_total_time=60 -seed=1622 -max_len=524288 -timeout=5 -rss_limit_mb=2048
```

Generated seeds are structural, not signed or consensus-authorized. Preserve the exact crashing input and SHA; reproduce with the same target, minimize using cargo fuzz tmin, fix and add a deterministic regression. PR smoke is not evidence of exhaustive safety. P2P smoke cap is 512 KiB, not the full response limit; longer campaigns, raw transport framing, full size boundary coverage, headers/blocks and resource/mutation invariants remain outstanding. Keep all existing tests. No network activity or launch activation.
