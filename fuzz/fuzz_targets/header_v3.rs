#![no_main]

use libfuzzer_sys::fuzz_target;
use pulsedag_core::{
    header_v3::{
        canonical_block_header_bytes_v3, canonical_mining_preimage_bytes_v3,
        compute_block_hash_v3, validate_block_header_v3_shape, BlockHeaderV3,
    },
    pow_v3::evaluate_v3_header_pow,
};

const CHAIN: &str = "pulsedag-testnet-v3";

// Untrusted native v3 header JSON: decode, round-trip, shape gate, canonical
// encoding, block hash and PoW evaluation must never panic, and a shape-valid
// header must always encode and hash.
fuzz_target!(|data: &[u8]| {
    let Ok(header) = serde_json::from_slice::<BlockHeaderV3>(data) else {
        return;
    };
    let again: BlockHeaderV3 =
        serde_json::from_slice(&serde_json::to_vec(&header).expect("decoded header re-encodes"))
            .expect("re-encoded header decodes");
    assert_eq!(again, header);

    if validate_block_header_v3_shape(&header, CHAIN).is_ok() {
        let canonical = canonical_block_header_bytes_v3(&header, CHAIN)
            .expect("shape-valid header has canonical bytes");
        let preimage = canonical_mining_preimage_bytes_v3(&header, CHAIN)
            .expect("shape-valid header has a mining preimage");
        assert!(!canonical.is_empty() && !preimage.is_empty());
        compute_block_hash_v3(&header, CHAIN).expect("shape-valid header hashes");
        assert_ne!(
            canonical_block_header_bytes_v3(&header, "pulsedag-foreign-v3").ok(),
            Some(canonical),
            "canonical bytes must bind the chain id"
        );
    }
    let _ = evaluate_v3_header_pow(&header, CHAIN);
});
