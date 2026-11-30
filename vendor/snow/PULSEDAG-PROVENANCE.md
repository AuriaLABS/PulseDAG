# Snow 0.10.0 — temporary reviewed source dependency

- Original crates.io archive: https://static.crates.io/crates/snow/snow-0.10.0.crate
- SHA-256: `599b506ccc4aff8cf7844bc42cf783009a434c1e26c964432560fb6d6ad02d82`
- Upstream commit: https://github.com/mcginty/snow/commit/4bb43f50370bdb3e8b1b57814ac662864db2704f (archive VCS metadata).
- Original MIT/Apache licenses retained. Every runtime Rust file, build script, README and security notice verified byte-identical to the release archive via Git object hashes.
- Manifest based on upstream Cargo.toml: pin optional curve25519-dalek to =5.1.0, publish=false, remove development-only dependencies, bench and test profile. All features, runtime/build dependencies (except the pin), lints and cryptographic implementation remain unchanged. Library-only source, excluded from root workspace membership; upstream test suites and vector data are exercised independently from the complete checksum-verified archive, not vendored into production.
- Successful disposable test: https://github.com/AuriaLABS/PulseDAG/actions/runs/46363825657/job/141664785992; artifact 15351718389. Generated Cargo.lock Git blob dfc6def9ee7420f299f3a9bf912aed888fcfd89d. All four native Noise tests and public-root compile passed; exact committed candidate still needs full validation.
- The root raw audit remains strict. An additional registry-identity audit covers Snow itself, and the source verification job compares every committed runtime file and runtime manifest with the official release.
- Issue #1577. Retire this temporary patch in favor of a reviewed patched upstream registry release when available. No production activation or advisory waiver.
