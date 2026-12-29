//! Offline migration regression. No daemon startup, transport activation or
//! accepted-state writer. Signing seeds below are test-only fixtures.
#![cfg(feature = "pulsehash-study")]

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use ed25519_dalek::SigningKey;
use libp2p::{identity, PeerId};
use pulsedag_core::{
    block_envelope_v3::{
        inspect_dormant_native_hybrid_witness_root_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    candidate_context_v3::preview_authenticated_pulsehash_d8_template,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    hybrid_authorization::{sign_hybrid, HybridAuthSignature},
    ml_dsa_65,
    pow::{canonical_pow_engine, PowEngine},
    pow_v3::{pulsehash_cpu_study::CpuProfile, v3_pow_preimage_bytes},
    pqc::{
        address_from_hybrid_public_key_v1, encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    },
    pulsehash_startup_study::{AuthenticatedD8Startup, D8StartupPin},
    tx_v3::{compute_txid_v3, signing_message_v3},
    types::{OutPoint, Transaction, TxInput, TxOutput},
    ChainBindingV3,
};
use pulsedag_p2p::messages::{
    direct_getblock_v1::{DirectGetBlockRequestV1, DIRECT_GETBLOCK_PROTOCOL_V1},
    native_v3_getblock_candidate_v1::{
        decode_native_v3_getblock_d8_candidate_response as decode,
        encode_native_v3_getblock_d8_candidate_response as encode,
        NativeV3GetBlockCandidateResponse as Response, NATIVE_V3_GETBLOCK_CANDIDATE_MAX_BYTES,
    },
    native_v3_getblock_correlation_v1::{
        NativeV3GetBlockCorrelationBookV1 as Book,
        NativeV3GetBlockCorrelationError as CorrelationError,
    },
    native_v3_pulsehash_d8_preflight::preflight_d8_staged_candidate as preflight,
    native_v3_sync_recovery_v1::{
        NativeV3SyncError as SyncError, NativeV3SyncRecovery as Recovery,
        NATIVE_V3_SYNC_MAX_KNOWN_HASHES,
    },
};
use serde::Deserialize;

const BUDGET: DormantNativeHybridBodyBudgetV3 =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;

fn bytes32(s: &str) -> [u8; 32] {
    hex::decode(s).unwrap().try_into().unwrap()
}

struct Identity {
    pin: D8StartupPin,
    pq: Vec<u8>,
    signature: HybridAuthSignature,
}

impl Identity {
    fn new(binding: ChainBindingV3, ns: u64) -> Self {
        let pin = D8StartupPin::new(
            binding,
            bytes32("70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"),
            bytes32("aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6"),
            [3; 32],
            ns,
        )
        .unwrap();
        let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
        let signature = sign_hybrid(&[73; 32], &secret, pin.payload()).unwrap();
        Self {
            pin,
            pq: pq.to_vec(),
            signature,
        }
    }

    fn authenticated(&self) -> AuthenticatedD8Startup<'_> {
        self.pin
            .authenticate(
                self.pin.payload(),
                &SigningKey::from_bytes(&[73; 32]).verifying_key().to_bytes(),
                &self.pq,
                &self.signature,
            )
            .unwrap()
    }
}

#[derive(Deserialize)]
struct Fixture {
    chain: String,
    root: String,
    genesis: BlockHeaderV3,
    base: Vec<BlockEnvelopeV3>,
}

impl Fixture {
    fn new() -> Self {
        serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"
        ))
        .unwrap()
    }
    fn binding(&self) -> ChainBindingV3 {
        ChainBindingV3::new(&self.chain, bytes32(&self.root)).unwrap()
    }
    fn identity(&self) -> Identity {
        Identity::new(self.binding(), self.genesis.timestamp_ns)
    }
    fn local_genesis(&self) -> BTreeMap<String, BlockEnvelopeV3> {
        BTreeMap::from([(
            self.root.clone(),
            dormant_native_genesis_envelope_v3_ns(&self.chain, self.genesis.timestamp_ns).unwrap(),
        )])
    }
}

fn peer() -> PeerId {
    PeerId::from(identity::Keypair::generate_ed25519().public())
}

fn response(block: &BlockEnvelopeV3) -> (DirectGetBlockRequestV1, Response) {
    let request = DirectGetBlockRequestV1 {
        version: DIRECT_GETBLOCK_PROTOCOL_V1,
        chain_id: block.chain_id.clone(),
        request_id: format!("getblock:peerA:{}:1", block.hash),
        requesting_peer_id: "peerA".into(),
        requested_peer_id: "peerB".into(),
        block_hash: block.hash.clone(),
    };
    let response = response_for(&request, block);
    (request, response)
}

fn response_for(request: &DirectGetBlockRequestV1, block: &BlockEnvelopeV3) -> Response {
    Response {
        version: 3,
        chain_id: block.chain_id.clone(),
        request_id: request.request_id.clone(),
        responding_peer_id: request.requested_peer_id.clone(),
        block_hash: block.hash.clone(),
        block: Some(block.clone()),
    }
}

fn staging(startup: &AuthenticatedD8Startup<'_>, block: &BlockEnvelopeV3) -> bool {
    let (request, response) = response(block);
    // Raw serialization deliberately bypasses the encoder's validation.
    let raw = serde_json::to_vec(&response).unwrap();
    decode(&raw, &request, startup, "peerA", "peerB").is_ok()
}

fn solve(block: &mut BlockEnvelopeV3, binding: &ChainBindingV3) {
    block.header.merkle_root =
        inspect_dormant_native_hybrid_witness_root_v3(&block.transactions, binding, BUDGET)
            .unwrap();
    let profile = CpuProfile::new(binding.chain_id()).unwrap();
    let job = profile
        .prepare(&block.header, block.header.difficulty)
        .unwrap();
    block.header.nonce = (0..4096)
        .find(|n| job.meets_target(*n))
        .expect("bounded fixture nonce");
    block.hash = compute_block_hash_v3(&block.header, binding.chain_id()).unwrap();
}

fn child(
    f: &Fixture,
    startup: &AuthenticatedD8Startup<'_>,
    parent: &BlockEnvelopeV3,
) -> BlockEnvelopeV3 {
    let mut block = parent.clone();
    block.header.parents = vec![parent.hash.clone()];
    block.header.height += 1;
    block.header.timestamp_ns += 500_000_000;
    block.header.nonce = 0;
    block.header.state_root = "00".repeat(32);
    let preview = preview_authenticated_pulsehash_d8_template(
        startup,
        &f.genesis,
        std::slice::from_ref(&parent.header),
        &block.header,
        block.header.timestamp_ns,
    )
    .unwrap();
    block.header.blue_score = preview.blue_score;
    block.header.difficulty = preview.expected_bits;
    block.header.state_root = f.genesis.state_root.clone();
    solve(&mut block, &f.binding());
    block
}

#[test]
fn authenticated_pin_both_components_and_correlated_hybrid_bytes() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let block = &f.base[0];
    let (request, response) = response(block);
    let raw = encode(&response, &request, &startup, "peerA", "peerB").unwrap();
    assert_eq!(
        decode(&raw, &request, &startup, "peerA", "peerB")
            .unwrap()
            .block
            .unwrap()
            .hash,
        block.hash
    );
    assert!(decode(&raw, &request, &startup, "peerA", "peerC").is_err());
    for component in [0, 1] {
        let mut signature = identity.signature.clone();
        if component == 0 {
            signature.ed25519[0] ^= 1;
        } else {
            signature.ml_dsa_65[0] ^= 1;
        }
        assert!(identity
            .pin
            .authenticate(
                identity.pin.payload(),
                &SigningKey::from_bytes(&[73; 32]).verifying_key().to_bytes(),
                &identity.pq,
                &signature
            )
            .is_none());
    }
    let mut unknown = serde_json::to_value(&response).unwrap();
    unknown["block"]["transactions"][0]["unknown"] = true.into();
    assert!(decode(
        &serde_json::to_vec(&unknown).unwrap(),
        &request,
        &startup,
        "peerA",
        "peerB"
    )
    .is_err());
    assert!(decode(
        &vec![0; NATIVE_V3_GETBLOCK_CANDIDATE_MAX_BYTES + 1],
        &request,
        &startup,
        "peerA",
        "peerB"
    )
    .is_err());
    let mut missing = response.clone();
    missing.block = None;
    let raw = encode(&missing, &request, &startup, "peerA", "peerB").unwrap();
    assert!(decode(&raw, &request, &startup, "peerA", "peerB")
        .unwrap()
        .block
        .is_none());
    let other =
        dormant_native_genesis_envelope_v3_ns(&"ac".repeat(32), f.genesis.timestamp_ns).unwrap();
    let foreign = Identity::new(
        ChainBindingV3::new(&other.chain_id, bytes32(&other.hash)).unwrap(),
        f.genesis.timestamp_ns,
    );
    assert!(decode(&raw, &request, &foreign.authenticated(), "peerA", "peerB").is_err());
    assert!(Recovery::new_d8(&startup, f.genesis.timestamp_ns + 1).is_err());
}

#[test]
fn noise_ticket_is_consumed_once_and_wrong_peer_cannot_consume_it() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let (local, remote, attacker) = (peer(), peer(), peer());
    let now = Instant::now();
    let mut book = Book::<u64>::new(&f.chain, local).unwrap();
    let ticket = book
        .issue_with(&remote, &f.base[0].hash, true, now, |_, _| 7)
        .unwrap();
    let response = response_for(book.expected_request(&ticket).unwrap(), &f.base[0]);
    let raw = serde_json::to_vec(&response).unwrap();
    assert_eq!(
        book.complete_d8_from_noise(&ticket, &attacker, &raw, now, &startup)
            .unwrap_err(),
        CorrelationError::WrongAuthenticatedPeer
    );
    assert_eq!(book.len(), 1);
    assert!(book
        .complete_d8_from_noise(&ticket, &remote, &raw, now, &startup)
        .is_ok());
    assert_eq!(
        book.complete_d8_from_noise(&ticket, &remote, &raw, now, &startup)
            .unwrap_err(),
        CorrelationError::UnknownTransportId
    );
    let ticket = book
        .issue_with(&remote, &f.base[0].hash, true, now, |_, _| 8)
        .unwrap();
    assert!(book
        .complete_d8_from_noise(&ticket, &remote, b"invalid", now, &startup)
        .is_err());
    assert!(book.is_empty());
}

#[test]
fn child_stays_staged_until_local_parents_and_independent_commit() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let parent = &f.base[0];
    let child = child(&f, &startup, parent);
    let now = Instant::now();
    let remote = peer();
    let mut recovery = Recovery::new_d8(&startup, f.genesis.timestamp_ns).unwrap();
    recovery.enqueue_missing(&child.hash, now).unwrap();
    assert_eq!(recovery.plan_fetches(&[remote], now, &|_| false).len(), 1);
    recovery
        .on_candidate(&child.hash, &remote, Some(child.clone()), now, &|_| false)
        .unwrap();
    assert_eq!(recovery.report().awaiting_consensus, 1);
    assert!(recovery.ready_for_consensus(&|_| false).is_empty());
    assert!(preflight(
        &startup,
        &f.local_genesis(),
        &child,
        child.header.timestamp_ns
    )
    .is_err());
    let assignments = recovery.plan_fetches(&[remote], now, &|_| false);
    assert_eq!(assignments[0].hash, parent.hash);
    recovery
        .on_candidate(&parent.hash, &remote, Some(parent.clone()), now, &|_| false)
        .unwrap();
    assert_eq!(recovery.ready_for_consensus(&|_| false).len(), 1);
    preflight(
        &startup,
        &f.local_genesis(),
        parent,
        child.header.timestamp_ns,
    )
    .unwrap();
    assert_eq!(
        recovery.consensus_committed(&parent.hash, &|_| false),
        Err(SyncError::NotInAcceptedStore)
    );
    // This test double represents a separate successful atomic store commit.
    recovery
        .consensus_committed(&parent.hash, &|hash| hash == parent.hash)
        .unwrap();
    let local = {
        let mut rows = f.local_genesis();
        rows.insert(parent.hash.clone(), parent.clone());
        rows
    };
    assert_eq!(
        recovery.ready_for_consensus(&|hash| hash == parent.hash)[0].hash,
        child.hash
    );
    let report = preflight(&startup, &local, &child, child.header.timestamp_ns).unwrap();
    assert_eq!(report.header.selected_parent, parent.hash);
    assert_eq!(
        report.header.expected_difficulty_bits,
        child.header.difficulty
    );
    assert_eq!(report.projection.rewards.economic_score, 2);
    assert_eq!(
        recovery.report().accepted,
        1,
        "preflight does not commit the child"
    );
}

#[test]
fn claimed_easy_target_valid_digest_is_not_local_expected_target() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let mut parent = f.base[0].clone();
    parent.header.timestamp_ns = f.genesis.timestamp_ns + 250_000_000;
    solve(&mut parent, &f.binding());
    let mut candidate = child(&f, &startup, &parent);
    assert_ne!(candidate.header.difficulty, 0x207f_ffff);
    let mut local = f.local_genesis();
    local.insert(parent.hash.clone(), parent);
    preflight(&startup, &local, &candidate, candidate.header.timestamp_ns).unwrap();
    candidate.header.difficulty = 0x207f_ffff;
    solve(&mut candidate, &f.binding());
    assert!(
        staging(&startup, &candidate),
        "claimed target is only an anti-junk filter"
    );
    let error = preflight(&startup, &local, &candidate, candidate.header.timestamp_ns)
        .unwrap_err()
        .to_string();
    assert!(error.contains("unexpected bits"), "{error}");
}

#[test]
fn legacy_only_proof_bad_nonce_and_unsealed_root_have_no_fallback() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let profile = CpuProfile::new(&f.chain).unwrap();
    let mut block = f.base[0].clone();
    let preimage = v3_pow_preimage_bytes(&block.header, &f.chain).unwrap();
    let proof = profile
        .prepare(&block.header, block.header.difficulty)
        .unwrap();
    block.header.nonce = (0..4096)
        .find(|n| {
            canonical_pow_engine()
                .evaluate_pre_pow_bytes_with_nonce(&preimage, *n, block.header.difficulty)
                .accepted
                && !proof.meets_target(*n)
        })
        .unwrap();
    block.hash = compute_block_hash_v3(&block.header, &f.chain).unwrap();
    assert!(!staging(&startup, &block));
    let remote = peer();
    let now = Instant::now();
    let mut recovery = Recovery::new_d8(&startup, f.genesis.timestamp_ns).unwrap();
    recovery.enqueue_missing(&block.hash, now).unwrap();
    recovery.plan_fetches(&[remote], now, &|_| false);
    assert_eq!(
        recovery.on_candidate(&block.hash, &remote, Some(block.clone()), now, &|_| false),
        Err(SyncError::InvalidCandidate)
    );
    assert_eq!(recovery.report().awaiting_consensus, 0);
    let mut unsealed = f.base[0].clone();
    unsealed.header.state_root = "00".repeat(32);
    solve(&mut unsealed, &f.binding());
    assert!(!staging(&startup, &unsealed));
    assert!(!staging(&startup, &f.local_genesis()[&f.root]));
}

fn signed_spend(binding: &ChainBindingV3, tamper: Option<usize>) -> Transaction {
    let ed = SigningKey::from_bytes(&[21; 32]).verifying_key().to_bytes();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[31; 32]);
    let public = encode_hybrid_public_key_v1(&ed, &pq).unwrap();
    let mut tx = Transaction {
        txid: String::new(),
        version: 3,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: "22".repeat(32),
                index: 0,
            },
            public_key: public.clone(),
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: address_from_hybrid_public_key_v1(&public).unwrap(),
            amount: 1,
        }],
        fee: 0,
        nonce: 9,
    };
    let message = signing_message_v3(&tx, binding).unwrap();
    let mut signature = sign_hybrid(&[21; 32], &secret, &message).unwrap();
    match tamper {
        Some(0) => signature.ed25519[0] ^= 1,
        Some(1) => signature.ml_dsa_65[0] ^= 1,
        _ => {}
    }
    tx.inputs[0].signature =
        encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap();
    tx.txid = compute_txid_v3(&tx, binding).unwrap();
    tx
}

#[test]
fn recommitted_hybrid_signatures_and_monetary_provenance_are_separate_gates() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    for tamper in [None, Some(0), Some(1)] {
        let mut candidate = f.base[0].clone();
        candidate
            .transactions
            .push(signed_spend(&f.binding(), tamper));
        solve(&mut candidate, &f.binding());
        assert!(
            staging(&startup, &candidate),
            "commitment and digest are valid, not admission"
        );
        let error = preflight(
            &startup,
            &f.local_genesis(),
            &candidate,
            candidate.header.timestamp_ns,
        )
        .unwrap_err()
        .to_string();
        if tamper.is_none() {
            assert!(error.contains("unknown input provenance"), "{error}");
        } else {
            assert!(error.contains("hybrid signature"), "{error}");
        }
    }
    let mut wrong_root = f.base[0].clone();
    wrong_root.header.state_root = "33".repeat(32);
    solve(&mut wrong_root, &f.binding());
    assert!(staging(&startup, &wrong_root));
    assert!(preflight(
        &startup,
        &f.local_genesis(),
        &wrong_root,
        wrong_root.header.timestamp_ns
    )
    .is_err());
}

#[test]
fn restart_reauthenticates_and_replays_instead_of_trusting_staged_bytes() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let block = &f.base[0];
    let (request, response) = response(block);
    let raw = encode(&response, &request, &startup, "peerA", "peerB").unwrap();
    let before = preflight(
        &startup,
        &f.local_genesis(),
        block,
        block.header.timestamp_ns,
    )
    .unwrap();
    let disk = tempfile::tempdir().unwrap();
    let candidate_path = disk.path().join("staged.json");
    let ancestry_path = disk.path().join("local.json");
    std::fs::write(&candidate_path, raw).unwrap();
    std::fs::write(
        &ancestry_path,
        serde_json::to_vec(&f.local_genesis()).unwrap(),
    )
    .unwrap();
    let raw = std::fs::read(candidate_path).unwrap();
    let reopened_local: BTreeMap<String, BlockEnvelopeV3> =
        serde_json::from_slice(&std::fs::read(ancestry_path).unwrap()).unwrap();
    let fresh_identity = f.identity();
    let fresh_startup = fresh_identity.authenticated();
    let recovered = decode(&raw, &request, &fresh_startup, "peerA", "peerB")
        .unwrap()
        .block
        .unwrap();
    let after = preflight(
        &fresh_startup,
        &reopened_local,
        &recovered,
        recovered.header.timestamp_ns,
    )
    .unwrap();
    assert_eq!(before.header, after.header);
    assert_eq!(
        before.projection.ordinary.order_digest,
        after.projection.ordinary.order_digest
    );
    assert!(preflight(
        &fresh_startup,
        &BTreeMap::new(),
        &recovered,
        recovered.header.timestamp_ns
    )
    .is_err());
    assert!(preflight(
        &fresh_startup,
        &f.local_genesis(),
        &recovered,
        recovered.header.timestamp_ns - 1_000_000_001
    )
    .is_err());
    let mut long = f.local_genesis();
    for i in 0..33 {
        long.insert(format!("{i:064x}"), block.clone());
    }
    assert!(preflight(
        &fresh_startup,
        &long,
        &recovered,
        recovered.header.timestamp_ns
    )
    .is_err());
}

#[test]
fn d8_recovery_keeps_queue_peer_timeout_and_body_budgets() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let now = Instant::now();
    let remote = peer();
    let mut recovery = Recovery::new_d8(&startup, f.genesis.timestamp_ns).unwrap();
    recovery.enqueue_missing(&f.base[0].hash, now).unwrap();
    recovery.plan_fetches(&[remote], now, &|_| false);
    assert_eq!(
        recovery.on_candidate(
            &f.base[0].hash,
            &peer(),
            Some(f.base[0].clone()),
            now,
            &|_| false
        ),
        Err(SyncError::WrongAuthenticatedPeer)
    );
    let mut oversized = f.base[0].clone();
    oversized.transactions = vec![oversized.transactions[0].clone(); 130];
    assert!(!staging(&startup, &oversized));
    assert_eq!(
        recovery.on_candidate(&f.base[0].hash, &remote, Some(oversized), now, &|_| false),
        Err(SyncError::InvalidCandidate)
    );
    assert_eq!(recovery.report().awaiting_consensus, 0);
    let later = now + Duration::from_secs(2);
    recovery.plan_fetches(&[remote], later, &|_| false);
    assert_eq!(recovery.expire(later + Duration::from_secs(60)), 1);
    let mut full = Recovery::new_d8(&startup, f.genesis.timestamp_ns).unwrap();
    for i in 0..NATIVE_V3_SYNC_MAX_KNOWN_HASHES {
        full.enqueue_missing(&format!("{i:064x}"), now).unwrap();
    }
    assert_eq!(
        full.enqueue_missing(&"ff".repeat(32), now),
        Err(SyncError::QueueFull)
    );
    assert_eq!(full.report().accepted, 0);
    assert_eq!(
        full.enqueue_pow_verified_header_dag(&f.base[0].hash, &BTreeMap::new(), now, &|_| false),
        Err(SyncError::InvalidHeaderDag)
    );
}

#[test]
fn d8_header_first_multiparent_schedule_derives_all_targets_without_admission() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let mut headers = BTreeMap::from([(f.root.clone(), f.genesis.clone())]);
    for block in f.base.iter().rev() {
        headers.insert(block.hash.clone(), block.header.clone());
    }
    let tip = f.base.iter().find(|b| b.header.parents.len() > 1).unwrap();
    let mut recovery = Recovery::new_d8(&startup, f.genesis.timestamp_ns).unwrap();
    let now = Instant::now();
    assert_eq!(
        recovery
            .enqueue_pow_verified_header_dag(&tip.hash, &headers, now, &|_| false)
            .unwrap(),
        f.base.len()
    );
    let peers = [peer(), peer()];
    let plan = recovery.plan_fetches(&peers, now, &|_| false);
    assert_eq!(plan.len(), f.base.len());
    assert_eq!(plan.last().unwrap().hash, tip.hash);
    assert_eq!(recovery.report().accepted, 0);
    headers.remove(&tip.header.parents[0]);
    let mut missing = Recovery::new_d8(&startup, f.genesis.timestamp_ns).unwrap();
    assert_eq!(
        missing.enqueue_pow_verified_header_dag(&tip.hash, &headers, now, &|_| false),
        Err(SyncError::InvalidHeaderDag)
    );
    assert_eq!(missing.report().queued, 0);
}

#[test]
fn multiparent_review_checks_unselected_local_branches_and_map_identity() {
    let f = Fixture::new();
    let identity = f.identity();
    let startup = identity.authenticated();
    let tip = f.base.iter().find(|b| b.header.parents.len() > 1).unwrap();
    let mut local = f.local_genesis();
    for block in f.base.iter().filter(|b| b.hash != tip.hash) {
        local.insert(block.hash.clone(), block.clone());
    }
    let review = preflight(&startup, &local, tip, tip.header.timestamp_ns).unwrap();
    let side_hash = tip
        .header
        .parents
        .iter()
        .find(|h| **h != review.header.selected_parent)
        .unwrap();
    let mut side = local.remove(side_hash).unwrap();
    side.header.blue_score += 1;
    solve(&mut side, &f.binding());
    let mut candidate = tip.clone();
    for parent in &mut candidate.header.parents {
        if parent == side_hash {
            *parent = side.hash.clone();
        }
    }
    candidate.header.parents.sort();
    solve(&mut candidate, &f.binding());
    local.insert(side.hash.clone(), side);
    assert!(staging(&startup, &candidate));
    assert!(preflight(&startup, &local, &candidate, candidate.header.timestamp_ns).is_err());
    let mut wrong_keys = f.local_genesis();
    wrong_keys.insert("ff".repeat(32), f.base[0].clone());
    assert!(preflight(&startup, &wrong_keys, tip, tip.header.timestamp_ns).is_err());
}
