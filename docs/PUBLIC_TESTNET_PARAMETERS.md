# Public testnet parameters: what is settled and what is open

Status: inventory of 31 December 2026 for a joint decision. It freezes nothing.
TESTNET NO-GO / MAINNET NO-GO / monetary mining OFF / contracts INACTIVE.

## In the code and approved for integration

| Parameter | Value |
| --- | --- |
| Supply, half-life | 1,000,000,000 PDG, 3 years, no tail emission, no premine |
| Economic time of a blue block | 500 ms |
| Reward maturity | 7,200 blue blocks |
| Proof | PulseHash matrix v1.1, Q64 work |
| Authorization | Ed25519 and ML-DSA-65, both always |
| Contracts | Off |

## Approved for the study only

| Parameter | Value | Before it is public |
| --- | --- | --- |
| K | 32 | At two blocks per second it leaves ample room; measure real delays |
| Direct parents | 8 | Same measurement |
| Merge set | 256 | Work limit against hostile merges |
| Merge depth | 4,800 | 40 minutes at two blocks per second, not 10 |
| Finality depth | 28,800 | 4 hours at two blocks per second, not 1 |
| Block budget | PQ-10 provisional for 500 ms | Several blocks per 500 ms use a multiple of it |

## Open

| Decision | Proposal |
| --- | --- |
| Difficulty follows the selected chain, issuance follows blue blocks | Count blue blocks in both, see `GD08_BLOCK_RATE.md`. **Decide first: it changes the work-rule digest** |
| Largest timestamp ahead of the clock | 1 s in `retarget_v3.rs`, 2 s in the study node. Use one value, and tie it to clock errors and not to the block interval |
| Provenance of spent coins | Move to disk; about 400 bytes per block without spends, or 70 MB a day |
| New nodes | Signed checkpoint: who signs, how it is served, and comparison of several peers |
| Genesis timestamp, labels, chain ID | Last, once every line above is fixed |
| Bootnodes, endpoints, operators, signing keys | Owner |

## Order

1. Difficulty rule, with its attack trial.
2. Measured delays between real machines; then K, parents, merge set, depths and block budget.
3. Canonical configuration that names every rule and value, in Rust and Python.
4. Genesis, identity, signature.
5. Launch evidence and the separate decision in #781.
