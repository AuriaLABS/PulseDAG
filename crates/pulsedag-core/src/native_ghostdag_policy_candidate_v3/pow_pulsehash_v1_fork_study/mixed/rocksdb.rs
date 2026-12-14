//! Run before and after the storage crate's RocksDB restart test.

use super::*;
use std::{fs, path::Path};

const SIGNATURE_BYTES: usize = 64 + ml_dsa_65::SIGNATURE_BYTES;
const BLOCK_BYTES: usize = 16 * 1024;

fn seal(case: &Case) -> String {
    format!(
        "pulsehash-rocksdb-study-v1\n{}\n{}\n{}\n",
        case.chain, case.genesis, case.config
    )
}

fn export_case(path: &Path, case: &Case, local: &Local, blocks: &[BlockEnvelopeV3]) {
    fs::create_dir(path).unwrap();
    let (claim, _) = checkpoint(case, local);
    let bytes = serde_json::to_vec(&blocks[..16]).unwrap();
    assert!(bytes.len() <= LIMIT as usize);
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    assert_eq!(digest, raw(&case.snapshot));
    let mut signature = claim.signature.ed25519.to_vec();
    signature.extend(claim.signature.ml_dsa_65);
    assert_eq!(signature.len(), SIGNATURE_BYTES);
    fs::write(path.join("seal"), seal(case)).unwrap();
    fs::write(path.join("checkpoint"), bytes).unwrap();
    fs::write(path.join("signature"), signature).unwrap();
    for (index, block) in blocks.iter().enumerate().skip(16) {
        let bytes = serde_json::to_vec(block).unwrap();
        assert!(bytes.len() <= BLOCK_BYTES);
        fs::write(path.join(format!("block-{}", index + 1)), bytes).unwrap();
    }
    println!(
        "PASS fixture export control={} precision={}",
        case.control, case.precision
    );
}

fn read_signature(bytes: &[u8]) -> HybridAuthSignature {
    assert_eq!(bytes.len(), SIGNATURE_BYTES);
    HybridAuthSignature {
        ed25519: bytes[..64].try_into().unwrap(),
        ml_dsa_65: bytes[64..].to_vec(),
    }
}

fn replay_case(path: &Path, case: &Case, local: &Local, blocks: &[BlockEnvelopeV3]) {
    assert_eq!(fs::read_to_string(path.join("seal")).unwrap(), seal(case));
    let (mut claim, pin) = checkpoint(case, local);
    claim.signature = read_signature(&fs::read(path.join("signature")).unwrap());
    let bytes = fs::read(path.join("checkpoint")).unwrap();
    let token = read(&claim, &pin, None, &bytes[..], LIMIT).unwrap();
    assert!(token.verdict().snapshot_bytes_verified);
    assert!(!token.verdict().checkpoint_restore_authorized);
    let suffix: Vec<BlockEnvelopeV3> = (17..=32)
        .rev()
        .map(|n| {
            let frame = fs::read(path.join(format!("block-{n}"))).unwrap();
            assert!(frame.len() <= BLOCK_BYTES);
            serde_json::from_slice(&frame).unwrap()
        })
        .collect();
    assert_resumed_matches(
        case,
        local,
        blocks,
        &pin.expected_payload,
        token.bytes(),
        suffix.iter().cloned(),
    );

    let corrupted = fs::read(path.join("corrupted-checkpoint")).unwrap();
    assert!(read(&claim, &pin, None, &corrupted[..], LIMIT).is_err());
    let mut corrupt_claim = claim;
    let signature = fs::read(path.join("corrupted-signature")).unwrap();
    corrupt_claim.signature = read_signature(&signature);
    assert!(read(&corrupt_claim, &pin, None, &bytes[..], LIMIT).is_err());

    let mut combined: Vec<BlockEnvelopeV3> = serde_json::from_slice(token.bytes()).unwrap();
    combined.extend(suffix.into_iter().rev());
    let foreign = fs::read(path.join("foreign-17")).unwrap();
    combined[16] = serde_json::from_slice(&foreign).unwrap();
    assert_eq!(verify(local, &combined), Err("envelope"));
    println!(
        "PASS disk replay control={} precision={} tip={} order={} state={}",
        case.control, case.precision, case.tip, case.final_order, case.state
    );
}

#[test]
#[ignore = "run scripts/test_pulsehash_rocksdb.py"]
fn pulsehash_rocksdb_fixture_exchange() {
    let path = std::env::var_os("PULSEHASH_ROCKSDB_EXCHANGE").unwrap();
    let path = Path::new(&path);
    let phase = std::env::var("PULSEHASH_ROCKSDB_PHASE").unwrap();
    let stage = path.join(&phase);
    for (index, case) in cases().iter().chain(conflicts().iter()).enumerate() {
        let (local, blocks) = build(case);
        let fixture = stage.join(index.to_string());
        match phase.as_str() {
            "source" => export_case(&fixture, case, &local, &blocks),
            "restored" => replay_case(&fixture, case, &local, &blocks),
            _ => panic!("unknown RocksDB study phase"),
        }
    }
}
