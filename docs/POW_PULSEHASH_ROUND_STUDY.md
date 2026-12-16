# PulseHash round-count diagnostic study

Research only, stacked on #1704. Compare standard SHAKE256 (24 rounds) with TurboSHAKE256 (12 rounds), both using the same Rust `sha3` crate, 32-byte outputs, identical explicit prefix framing and a prehash that can be cached per template. This is not a proposed protocol identity; no active PoW change.

`XOF("PulseDAG/PulseHash/round-study/v1" || stage || message, 32)`, stages 1 (preimage), 2 (prehash || u64le nonce), 3 (nonce digest). Turbo uses suffix 0x1f; SHAKE uses its standardized suffix. Both run the same framed study. Raw preimage identity remains an external prerequisite.

Reproducibility: `node scripts/pulsehash_round_study.mjs` verifies all ten prior matrix-free rows and generates/checks the ten new rows with independent BigInt Keccak lane-cycle code. KATs: RFC9861, SHA3-256, SHAKE256. Rust verifies 60 stage outputs and benchmarks 5 alternating rounds with 100k nonce hashes and 10k synthetic 150-byte fresh headers each. Compare within this diagnostic implementation only. CI pending. No power measurement.

Security tradeoff: full-round SHAKE256 offers a larger permutation round count and a standardized FIPS 202 primitive; this is not proof of superior security for either composed PoW. Reduced-round TurboSHAKE256 is a standardized IRTF construction; do not infer security loss as a linear function of rounds. Neither two-stage composition nor 256-bit output alone proves ASIC resistance, quantum resistance, or mining economics. Generic ideal search at acceptance probability p costs order 1/p classical queries or order 1/sqrt(p) ideal quantum queries; realistic reversible circuit costs and network target/retarget assumptions remain open. No selected algorithm, no release authorization.
