# PulseHash matrix-free diagnostic evidence (POW-01)

Status: research only; no algorithm selection or activation. Based on #1703 at `ec7c1e66a943e8c215d61684f21d99efd880fba5`. Independent JavaScript BigInt Keccak-p implementation using a lane-cycle permutation passed RFC 9861 TurboSHAKE256 empty-message KAT and SHA3-256 empty-message sanity check; produced ten P/A/B pins from the existing algorithm fixture, including rate boundaries and maximum nonce. Python verification uses the existing independent oracle's primitive only. Run `python3 scripts/pulsehash_matrix_controls.py`.

## Observed same-run benchmark (2026-12-13)

| Platform | A ns/hash | B ns/hash | C ns/hash | B ns/header | C ns/header |
|---|---:|---:|---:|---:|---:|
| x86-64 | 143.5 | 278.1 | 390.0 | 448.6 | 560.6 |
| ARM64 | 103.7 | 204.4 | 398.2 | 325.6 | 525.7 |

Source: [#1703 cross-check](https://github.com/AuriaLABS/PulseDAG/actions/runs/49071525798), jobs 150945986180 and 150945985960. Both checked merge commit ad37887ae083aab9061c93502b2fbfcd3c57413d, zero tree differences from candidate head. Each logged 31 oracle passes and 12 Rust tests passed. Energy not measured. B removes matrix/XOR; not evidence of security superiority, network-wide energy reduction or ASIC resistance.

## Scope and next decision

The controls use existing diagnostic domains 0x11/0x12/0x13 and raw preimages, not a new selected algorithm ID. Identical raw preimage/nonce yields identical A/B despite different fixture chain labels; deterministic network binding requires canonical encoded identity/ancestry. Do not reuse these controls as a public PoW without a separately frozen noncircular identity/algorithm domain, consensus header and target validation, comparative cryptanalysis and explicit owner decision. Evaluate full-round standardized SHAKE256 alongside reduced-round TurboSHAKE256 before recommendation. No external outreach, no production changes, no GO.
