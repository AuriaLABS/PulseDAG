#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use pulsedag_core::{
    block_envelope_v3::{build_block_envelope_v3, BlockEnvelopeV3},
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    pow_v3::evaluate_v3_header_pow,
    protocol::BLOCK_HEADER_VERSION_V3,
    reward_settlement_v3::{
        build_reward_claim_transaction_v3, validate_reward_claim_transaction_v3,
    },
    tx::{compute_txid_v2, TRANSACTION_VERSION_V2},
    types::{compute_merkle_root, OutPoint, Transaction, TxInput, TxOutput},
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
    block: BlockEnvelopeV3,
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
        let block = response.block.clone().expect("fixture block");
        Fixture {
            request,
            valid,
            block,
        }
    })
}

fn check(bytes: &[u8], request: &DirectGetBlockRequestV1) {
    let Ok(decoded) =
        decode_native_v3_getblock_candidate_response(bytes, request, CHAIN, "peerA", "peerB")
    else {
        return;
    };
    assert!(!bytes.is_empty() && bytes.len() <= NATIVE_V3_GETBLOCK_CANDIDATE_MAX_BYTES);
    assert_eq!(decoded.block_hash, request.block_hash);
    assert_eq!(decoded.responding_peer_id, "peerB");
    accepted_invariants(&decoded);
    // Accepted candidates are canonical: re-encoding yields an accepted value.
    let again =
        encode_native_v3_getblock_candidate_response(&decoded, request, CHAIN, "peerA", "peerB")
            .expect("accepted candidate re-encodes");
    decode_native_v3_getblock_candidate_response(&again, request, CHAIN, "peerA", "peerB")
        .expect("re-encoded candidate decodes");
    // Bound to the authenticated responder.
    assert!(
        decode_native_v3_getblock_candidate_response(bytes, request, CHAIN, "peerA", "peerC")
            .is_err()
    );
}

/// Reads fuzz bytes as structured choices; returns zero once exhausted.
struct Choices<'a>(&'a [u8]);

impl Choices<'_> {
    fn byte(&mut self) -> u8 {
        let Some((first, rest)) = self.0.split_first() else {
            return 0;
        };
        self.0 = rest;
        *first
    }
    fn u64(&mut self) -> u64 {
        (0..8).fold(0, |acc, _| (acc << 8) | u64::from(self.byte()))
    }
    fn flag(&mut self) -> bool {
        self.byte() & 1 == 1
    }
}

fn recompute_txid(tx: &mut Transaction) {
    if let Ok(txid) = compute_txid_v2(tx, CHAIN) {
        tx.txid = txid;
    }
}

/// Builds a mutated candidate whose commitments (txids, Merkle root, block
/// hash and the correlated request) are recomputed unless the input asks to
/// leave one stale, so reward-body and PoW gates see mutated content.
fn structured(data: &[u8], fx: &Fixture) -> (DirectGetBlockRequestV1, Vec<u8>) {
    let mut c = Choices(data);
    let mut block = fx.block.clone();

    let claim = &mut block.transactions[0];
    match c.byte() % 8 {
        1 => claim.outputs[0].address = format!("pulse1fuzz{}", c.u64()),
        2 => claim.outputs[0].address = String::new(),
        3 => claim.outputs[0].amount = c.u64() | 1,
        4 => claim.outputs.push(TxOutput {
            address: "pulse1second".into(),
            amount: 0,
        }),
        5 => claim.version = u32::from(c.byte()),
        6 => claim.nonce = c.u64(),
        _ => {}
    }
    for _ in 0..c.byte() % 4 {
        let mut extra = Transaction {
            txid: String::new(),
            version: if c.flag() {
                TRANSACTION_VERSION_V2
            } else {
                u32::from(c.byte())
            },
            inputs: Vec::new(),
            outputs: vec![TxOutput {
                address: format!("pulse1extra{}", c.byte()),
                amount: c.u64() % 1_000_000,
            }],
            fee: c.u64() % 1_000,
            nonce: c.u64(),
        };
        if c.flag() {
            extra.inputs.push(TxInput {
                previous_output: OutPoint {
                    txid: "ab".repeat(32),
                    index: u32::from(c.byte()),
                },
                public_key: "02".repeat(33),
                signature: "30".repeat(64),
            });
        }
        recompute_txid(&mut extra);
        block.transactions.push(extra);
    }
    match c.byte() % 6 {
        1 => {
            let dup = block.transactions[0].clone();
            block.transactions.push(dup);
        }
        2 => block.transactions.reverse(),
        3 => block.transactions.clear(),
        _ => {}
    }
    let stale_txids = c.byte() % 8 == 0;
    if !stale_txids {
        block.transactions.iter_mut().for_each(recompute_txid);
    }

    let header = &mut block.header;
    header.difficulty = match c.byte() % 6 {
        0 | 1 => 0x207f_ffff,
        2 => 0x1f7f_ffff,
        3 => 0x2080_0000,
        4 => 0x0000_0001,
        _ => (c.u64() & 0xffff_ffff) as u32,
    };
    header.nonce = c.u64();
    match c.byte() % 6 {
        1 => header.height = 0,
        2 => header.state_root = "00".repeat(32),
        3 => header.timestamp_ns = header.timestamp_ns.wrapping_add(c.u64() % 1_000_000_000),
        4 => header.blue_score = c.u64() % 64,
        5 => header.parents.push("ff".repeat(32)),
        _ => {}
    }
    if c.byte() % 8 != 0 {
        header.merkle_root = compute_merkle_root(&block.transactions);
    }
    if let Ok(hash) = compute_block_hash_v3(&block.header, CHAIN) {
        if c.byte() % 8 != 0 {
            block.hash = hash;
        }
    }

    let mut request = fx.request.clone();
    request.block_hash = block.hash.clone();
    request.request_id = format!("getblock:peerA:{}:1", block.hash);
    let response = NativeV3GetBlockCandidateResponse {
        version: NATIVE_V3_GETBLOCK_CANDIDATE_VERSION,
        chain_id: CHAIN.into(),
        request_id: request.request_id.clone(),
        responding_peer_id: "peerB".into(),
        block_hash: block.hash.clone(),
        block: Some(block),
    };
    // Serialize directly: the encoder would refuse invalid candidates.
    let bytes = serde_json::to_vec(&response).expect("candidate serializes");
    (request, bytes)
}

/// Independent re-checks for any candidate the decoder accepted.
fn accepted_invariants(decoded: &NativeV3GetBlockCandidateResponse) {
    let Some(block) = &decoded.block else {
        return;
    };
    assert!(
        evaluate_v3_header_pow(&block.header, CHAIN)
            .expect("accepted header has valid bits")
            .pow
            .accepted
    );
    assert_eq!(
        block.header.merkle_root,
        compute_merkle_root(&block.transactions)
    );
    let claim = block
        .transactions
        .first()
        .expect("accepted block has a claim");
    validate_reward_claim_transaction_v3(claim, CHAIN).expect("accepted claim is valid");
    assert!(block
        .transactions
        .iter()
        .skip(1)
        .all(|tx| !tx.inputs.is_empty()));
    for tx in &block.transactions {
        assert_eq!(tx.txid, compute_txid_v2(tx, CHAIN).expect("accepted txid"));
    }
    assert!(block.header.height > 0 && block.header.state_root != "00".repeat(32));
}

// The native-v3 GetBlock candidate decoder (up to 2 MiB, full body, reward and
// PoW checks), in three modes:
// 1. raw: the input as wire bytes (decoder boundary);
// 2. patched: byte patches over a valid candidate (canonical-JSON boundary);
// 3. structured: field-level mutations with commitments and the correlated
//    request recomputed, so mutated reward bodies and headers reach the
//    envelope, reward-claim and PoW gates.
fuzz_target!(|data: &[u8]| {
    let fx = fixture();
    check(data, &fx.request);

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
    check(&patched, &fx.request);

    let (request, bytes) = structured(data, fx);
    check(&bytes, &request);
});
