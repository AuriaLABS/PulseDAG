//! Reproduce the offline Python vector using the actual native-v3 constructor.
//! This label, timestamp and unsigned study pin carry no network authority.
#![cfg(feature = "pulsehash-study")]

use pulsedag_core::genesis_v3::dormant_native_genesis_envelope_v3_ns as genesis;
use pulsedag_core::ghostdag_index_v3::{
    GHOSTDAG_K_V3, MAX_DIRECT_PARENTS_V3, PROVISIONAL_MAX_MERGE_SET_V3,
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

const LABEL: &str = "offline-genesis-1049";
const NS: u64 = 1_800_000_000_123_456_789;
const DOMAIN: &[u8] = b"PulseDAG/PulseHash/pre-genesis-public-testnet/v1";
const SPEC: &str = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
const WORK: &str = include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt");
const VECTOR: &str = include_str!("../../../docs/fixtures/offline_genesis_1049.json");

fn lp(out: &mut Vec<u8>, field: &[u8]) {
    out.extend(u32::try_from(field.len()).unwrap().to_le_bytes());
    out.extend_from_slice(field);
}

fn config(spec: [u8; 32], work: [u8; 32]) -> Vec<u8> {
    let mut out = Vec::new();
    lp(&mut out, b"PulseDAG/PulseHash/config-rehearsal/v1");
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
    out
}

#[test]
fn offline_genesis_and_unsigned_d8_pin_match_python() {
    let vector: serde_json::Value = serde_json::from_str(VECTOR).unwrap();
    assert_eq!(vector["status"], "OFFLINE TEST ONLY / NO-GO");
    let spec = Sha256::digest(SPEC.replace("\r\n", "\n").as_bytes()).into();
    let work = Sha256::digest(WORK.replace("\r\n", "\n").as_bytes()).into();
    let bytes = config(spec, work);
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(vector["config_hex"], hex::encode(bytes));
    assert_eq!(vector["config_sha256"], hex::encode(digest));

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
}
