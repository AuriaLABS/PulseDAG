#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use pulsedag_core::{
    block_envelope_v3::build_block_envelope_v3, genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::BlockHeaderV3, pow_v3::evaluate_v3_header_pow, protocol::BLOCK_HEADER_VERSION_V3,
    reward_settlement_v3::build_reward_claim_transaction_v3, types::compute_merkle_root,
};
use pulsedag_p2p::messages::{
    direct_getblock_v1::{DirectGetBlockRequestV1, DIRECT_GETBLOCK_PROTOCOL_V1},
    native_v3_getblock_candidate_v1::{
        decode_native_v3_getblock_candidate_response, encode_native_v3_getblock_candidate_response,
        NativeV3GetBlockCandidateResponse, NATIVE_V3_GETBLOCK_CANDIDATE_MAX_BYTES,
        NATIVE_V3_GETBLOCK_CANDIDATE_VERSION,
    },
};

const CHAIN: &str = "first-public-native-v3-testnet-candidate";
const GENESIS_NS: u64 = 1_800_000_000_500_000_000;

struct Fixture {
    request: DirectGetBlockRequestV1,
    valid: Vec<u8>,
}

/// One valid native-v3 candidate (reward-claim body, real v3 PoW) built once.
fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, GENESIS_NS).expect("genesis");
        let transactions = vec![
            build_reward_claim_transaction_v3("pulse1native-miner", 1, CHAIN)
                .expect("reward claim"),
        ];
        let mut header = BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents: vec![genesis.hash],
            timestamp_ns: GENESIS_NS + 500_000_000,
            difficulty: 0x207f_ffff,
            nonce: 0,
            merkle_root: compute_merkle_root(&transactions),
            state_root: "33".repeat(32),
            blue_score: 1,
            height: 1,
        };
        header.nonce = (0..4096)
            .find(|&nonce| {
                header.nonce = nonce;
                evaluate_v3_header_pow(&header, CHAIN)
                    .expect("pow")
                    .pow
                    .accepted
            })
            .expect("easy-target nonce");
        let block = build_block_envelope_v3(CHAIN, header, transactions).expect("envelope");
        let request = DirectGetBlockRequestV1 {
            version: DIRECT_GETBLOCK_PROTOCOL_V1,
            chain_id: CHAIN.into(),
            request_id: format!("getblock:peerA:{}:1", block.hash),
            requesting_peer_id: "peerA".into(),
            requested_peer_id: "peerB".into(),
            block_hash: block.hash.clone(),
        };
        let response = NativeV3GetBlockCandidateResponse {
            version: NATIVE_V3_GETBLOCK_CANDIDATE_VERSION,
            chain_id: CHAIN.into(),
            request_id: request.request_id.clone(),
            responding_peer_id: "peerB".into(),
            block_hash: block.hash.clone(),
            block: Some(block),
        };
        let valid = encode_native_v3_getblock_candidate_response(
            &response, &request, CHAIN, "peerA", "peerB",
        )
        .expect("valid candidate encodes");
        Fixture { request, valid }
    })
}

fn check(bytes: &[u8], fx: &Fixture) {
    let Ok(decoded) =
        decode_native_v3_getblock_candidate_response(bytes, &fx.request, CHAIN, "peerA", "peerB")
    else {
        return;
    };
    assert!(!bytes.is_empty() && bytes.len() <= NATIVE_V3_GETBLOCK_CANDIDATE_MAX_BYTES);
    assert_eq!(decoded.block_hash, fx.request.block_hash);
    assert_eq!(decoded.responding_peer_id, "peerB");
    if let Some(block) = &decoded.block {
        assert_eq!(block.hash, fx.request.block_hash);
        assert!(block.header.height > 0);
    }
    // Accepted candidates are canonical: re-encoding yields an accepted value.
    let again = encode_native_v3_getblock_candidate_response(
        &decoded,
        &fx.request,
        CHAIN,
        "peerA",
        "peerB",
    )
    .expect("accepted candidate re-encodes");
    decode_native_v3_getblock_candidate_response(&again, &fx.request, CHAIN, "peerA", "peerB")
        .expect("re-encoded candidate decodes");
    // Bound to the authenticated responder and chain.
    assert!(decode_native_v3_getblock_candidate_response(
        bytes,
        &fx.request,
        CHAIN,
        "peerA",
        "peerC"
    )
    .is_err());
}

// The native-v3 GetBlock candidate decoder (up to 2 MiB, full body, reward and
// PoW checks). Input is tried raw, and also as byte patches applied to a valid
// candidate so mutations reach body, reward and PoW validation.
fuzz_target!(|data: &[u8]| {
    let fx = fixture();
    check(data, fx);

    let mut patched = fx.valid.clone();
    for patch in data.chunks_exact(4).take(32) {
        let at = usize::from(u16::from_le_bytes([patch[0], patch[1]])) * 4 % patched.len().max(1);
        match patch[2] {
            0 if patched.len() > 1 => {
                patched.remove(at);
            }
            1 => patched.insert(at, patch[3]),
            _ => patched[at] = patch[3],
        }
    }
    check(&patched, fx);
});
