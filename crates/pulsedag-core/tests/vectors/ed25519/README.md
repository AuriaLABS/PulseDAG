# Third-party Ed25519 edge-case vectors

Copied byte for byte for `tests/ed25519_consensus_edge_cases.rs`, which also pins
each file's SHA-256. Both upstream projects are Apache-2.0.

| File | Upstream | Commit | SHA-256 |
| --- | --- | --- | --- |
| `wycheproof_ed25519_test.json` | C2SP/wycheproof `testvectors_v1/ed25519_test.json` | `c0cfeee0654850a5f407628a00381e6e685227cd` | `ea80ffebac085e21cb9d3e903e7fa2b448d96702da5b31f061d0b83b430b74b3` |
| `speccheck_cases.txt` | novifinancial/ed25519-speccheck `cases.txt` | `65519336fda78a3d016e947df6d82848aca0c9da` | `db14ccd6953ffa79c81586da8f4ab41dd893f7efd07af97d027a27c179b3ab6b` |
