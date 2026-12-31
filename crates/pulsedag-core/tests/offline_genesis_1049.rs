//! Reproduce the offline Python vector using the actual native-v3 constructor.
//! This label, timestamp and unsigned study pin carry no network authority.
#![cfg(feature = "pulsehash-study")]

use pulsedag_core::genesis_v3::dormant_native_genesis_envelope_v3_ns as genesis;
use pulsedag_core::ghostdag_index_v3::{
    GHOSTDAG_K_V3, MAX_DIRECT_PARENTS_V3, MERGE_DEPTH_V3, PROVISIONAL_MAX_MERGE_SET_V3,
};
use pulsedag_core::header_v3::canonical_block_header_bytes_v3 as encode;
use pulsedag_core::monetary_v3::{
    monetary_cadence_fingerprint_v3, monetary_policy_fingerprint_v3, GENESIS_ISSUANCE_ATOMS,
    PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3, PRODUCTION_CADENCE_V3,
};
use pulsedag_core::pow_pulsehash_v1::PulseHashV1Chain;
use pulsedag_core::protocol::BLOCK_HEADER_VERSION_V3;
use pulsedag_core::pulsehash_startup_study::D8StartupPin;
use pulsedag_core::retarget::{CONSENSUS_MIN_TARGET_BITS, CONSENSUS_POW_LIMIT_BITS};
use pulsedag_core::retarget_v3::{
    PRODUCTION_V3_MAX_FUTURE_DRIFT_NS, PRODUCTION_V3_RETARGET_WINDOW,
};
use pulsedag_core::tx_v3_bin::{MAX_INPUTS_V3_BIN, MAX_OUTPUTS_V3_BIN, TX_SIGNATURE_V3_DOMAIN};
use pulsedag_core::ChainBindingV3;
use sha2::{Digest, Sha256};

#[path = "offline_genesis_1049/authenticated.rs"]
mod authenticated;

const LABEL: &str = "offline-genesis-1049";
const NS: u64 = 1_800_000_000_123_456_789;
const DOMAIN: &[u8] = b"PulseDAG/PulseHash/pre-genesis-public-testnet/v1";
const SPEC: &str = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
const WORK: &str = include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt");
const BLUE_WORK: &str =
    include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt");
const FLAT: &str = include_str!("../../../docs/fixtures/offline_genesis_1049.json");
const VECTOR: &str = include_str!("../../../docs/fixtures/offline_genesis_1049_tree.json");
const RULES: &str = include_str!("../../../docs/fixtures/offline_genesis_1049_rules.json");
const DEPTH: &str = include_str!("../../../docs/fixtures/offline_genesis_1049_depth.json");
const BLUE: &str = include_str!("../../../docs/fixtures/offline_genesis_1049_blue.json");

fn lp(out: &mut Vec<u8>, field: &[u8]) {
    out.extend(u32::try_from(field.len()).unwrap().to_le_bytes());
    out.extend_from_slice(field);
}

fn config(spec: [u8; 32], work: [u8; 32], settlement: Option<[u8; 32]>) -> Vec<u8> {
    let mut out = Vec::new();
    let schema = if settlement.is_some() {
        b"PulseDAG/PulseHash/config-rehearsal/v2"
    } else {
        b"PulseDAG/PulseHash/config-rehearsal/v1"
    };
    lp(&mut out, schema);
    lp(&mut out, LABEL.as_bytes());
    lp(&mut out, b"offline:1049:d9");
    lp(&mut out, TX_SIGNATURE_V3_DOMAIN);
    out.extend(spec);
    out.extend(work);
    out.extend(hex::decode(monetary_policy_fingerprint_v3()).unwrap());
    let cadence = monetary_cadence_fingerprint_v3(&PRODUCTION_CADENCE_V3).unwrap();
    out.extend(hex::decode(cadence).unwrap());
    out.extend(BLOCK_HEADER_VERSION_V3.to_le_bytes());
    out.extend(CONSENSUS_MIN_TARGET_BITS.to_le_bytes());
    out.extend(CONSENSUS_POW_LIMIT_BITS.to_le_bytes());
    out.extend(PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3.to_le_bytes());
    out.extend((PRODUCTION_V3_RETARGET_WINDOW as u32).to_le_bytes());
    out.extend(PRODUCTION_V3_MAX_FUTURE_DRIFT_NS.to_le_bytes());
    out.extend((GHOSTDAG_K_V3 as u32).to_le_bytes());
    out.extend((MAX_DIRECT_PARENTS_V3 as u32).to_le_bytes());
    out.extend((PROVISIONAL_MAX_MERGE_SET_V3 as u32).to_le_bytes());
    out.extend(MAX_INPUTS_V3_BIN.to_le_bytes());
    out.extend(MAX_OUTPUTS_V3_BIN.to_le_bytes());
    out.extend(NS.to_le_bytes());
    let rules = b"GD08-eligible-only/D9-Ed25519+ML-DSA-65/bin1/contracts-off";
    lp(&mut out, rules);
    if let Some(digest) = settlement {
        out.extend(digest);
    }
    out
}

#[test]
fn offline_genesis_and_unsigned_d8_pin_match_python() {
    check_vector(VECTOR, None);
    check_vector(RULES, Some(rules_digest()));
    check_vector(DEPTH, Some(depth_rules_digest()));
    // The same rules with the difficulty that counts blue blocks.
    check_vector_with_work(BLUE, Some(depth_rules_digest()), BLUE_WORK);
}

/// The same rules with the merge depth of #1873, read from the code that applies it. The
/// finality depth is a local rule and stays out.
fn depth_rules_digest() -> [u8; 32] {
    let mut policy = Vec::new();
    lp(&mut policy, b"PulseDAG/GD08/offline-rules/v2");
    policy.extend([1, 1, 2, 2, 3, 1, 4, 1, 5, 1, 6, 1]);
    policy.extend(7_200_u32.to_le_bytes());
    policy.extend(MERGE_DEPTH_V3.to_le_bytes());
    Sha256::digest(&policy).into()
}

fn rules_digest() -> [u8; 32] {
    // Ordered (rule, revision) pairs. Revision 2 of rule 2 is the settlement
    // policy in #1863. The final field counts eligible intervals to maturity.
    let mut policy = Vec::new();
    lp(&mut policy, b"PulseDAG/GD08/offline-rules/v1");
    policy.extend([1, 1, 2, 2, 3, 1, 4, 1, 5, 1, 6, 1]);
    policy.extend(7_200_u32.to_le_bytes());
    Sha256::digest(&policy).into()
}

fn check_vector(json: &str, settlement: Option<[u8; 32]>) -> D8StartupPin {
    check_vector_with_work(json, settlement, WORK)
}

fn check_vector_with_work(json: &str, settlement: Option<[u8; 32]>, work: &str) -> D8StartupPin {
    let vector: serde_json::Value = serde_json::from_str(json).unwrap();
    assert_eq!(vector["status"], "OFFLINE TEST ONLY / NO-GO");
    let spec = Sha256::digest(SPEC.replace("\r\n", "\n").as_bytes()).into();
    let work = Sha256::digest(work.replace("\r\n", "\n").as_bytes()).into();
    let bytes = config(spec, work, settlement);
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(vector["config_hex"], hex::encode(bytes));
    assert_eq!(vector["config_sha256"], hex::encode(digest));

    // The historical flat-root identity must fail canonical genesis validation.
    let old: serde_json::Value = serde_json::from_str(FLAT).unwrap();
    let old_chain = old["effective_id"].as_str().unwrap();
    let old_hash = hex::decode(old["genesis_sha256"].as_str().unwrap()).unwrap();
    let old_config = hex::decode(old["config_sha256"].as_str().unwrap()).unwrap();
    let stale = ChainBindingV3::new(old_chain.to_owned(), old_hash.try_into().unwrap()).unwrap();
    let old_digest = old_config.try_into().unwrap();
    assert!(D8StartupPin::new(stale, spec, work, old_digest, NS).is_none());

    let initial = genesis(LABEL, NS).unwrap();
    let recipe = encode(&initial.header, LABEL).unwrap();
    assert_eq!(vector["recipe_hex"], hex::encode(&recipe));
    let mut frame = Vec::new();
    lp(&mut frame, DOMAIN);
    lp(&mut frame, LABEL.as_bytes());
    frame.extend(spec);
    frame.extend(work);
    frame.extend(digest);
    lp(&mut frame, &recipe);
    assert_eq!(vector["chain_preimage_hex"], hex::encode(&frame));
    let chain = hex::encode(Sha256::digest(frame));
    assert_eq!(vector["effective_id"], chain);
    assert_ne!(chain, old_chain);
    assert_ne!(chain, pulsedag_core::pow_v3::K32_SETTLEMENT_CHAIN);
    assert!(PulseHashV1Chain::new(&chain).is_ok());

    let block = genesis(&chain, NS).unwrap();
    assert_eq!(GENESIS_ISSUANCE_ATOMS, 0);
    assert!(block.transactions.is_empty());
    assert_eq!(block.header, initial.header);
    let header = encode(&block.header, &chain).unwrap();
    assert_eq!(vector["header_hex"], hex::encode(header));
    assert_eq!(vector["genesis_sha256"], block.hash);
    let hash = hex::decode(&block.hash).unwrap().try_into().unwrap();
    let local = ChainBindingV3::new(chain, hash).unwrap();
    let pin = D8StartupPin::new(local.clone(), spec, work, digest, NS).unwrap();
    assert_eq!(vector["unsigned_pin_hex"], hex::encode(pin.payload()));
    assert!(D8StartupPin::new(local, spec, work, digest, NS + 1).is_none());
    let foreign = ChainBindingV3::new("ab".repeat(32), hash).unwrap();
    assert!(D8StartupPin::new(foreign, spec, work, digest, NS).is_none());
    pin
}
