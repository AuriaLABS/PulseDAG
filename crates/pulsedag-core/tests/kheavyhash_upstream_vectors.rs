//! The native KHeavyHash against 480 digests that Kaspa's own code made.
//!
//! The digests were recorded once, so that no build or audit needs Kaspa's dependencies.
//! KHeavyHash proves historical v1 and v2 headers only. Delete this with the native code.

use pulsedag_core::pow::{canonical_pow_engine, PowEngine, PreparedKHeavyHasher};
use sha3::{Digest, Keccak256};

const VECTORS: &str = include_str!("../../../docs/fixtures/kheavyhash_upstream_vectors.txt");

#[test]
fn native_digests_match_the_recorded_ones_of_kaspa() {
    let mut count = 0;
    for line in VECTORS.lines().filter(|line| !line.starts_with('#')) {
        let [index, nonce, expected] = line.split(' ').collect::<Vec<_>>()[..] else {
            panic!("malformed line {line}");
        };
        let nonce: u64 = nonce.parse().unwrap();
        // The order is fixed, so no case can be missing or repeated.
        assert_eq!(index, (count / 5).to_string());
        assert_eq!(
            nonce,
            [0, 1, 17, 0xabcd_ef01_2345_6789, u64::MAX][count % 5]
        );
        let seed = format!("PulseDAG:independent-release-pow-parity:20261110:{index}");
        let preimage: [u8; 32] = Keccak256::digest(seed.as_bytes()).into();
        let engine = canonical_pow_engine();
        let evaluated = engine.evaluate_pre_pow_bytes_with_nonce(&preimage, nonce, 0x207f_ffff);
        assert_eq!(hex::encode(evaluated.hash), expected, "{line}");
        let prepared = PreparedKHeavyHasher::new(&preimage).hash_nonce(nonce);
        assert_eq!(hex::encode(prepared), expected, "{line}");
        count += 1;
    }
    assert_eq!(count, 480);
}
