//! Offline D8 header recovery. Local startup and ancestry are required on
//! each read. A recovered header grants no membership or monetary authority.

use super::{invalid_record, validate_record_size, StorageHeaderV3V2};
use pulsedag_core::{
    candidate_context_v3::preflight_authenticated_pulsehash_d8_candidate,
    errors::PulseError,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    pulsehash_startup_study::AuthenticatedD8Startup,
};
use serde::{Deserialize, Serialize};

const SCHEMA: &str = "pulsehash-d8-header-study-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    schema: String,
    startup_pin: String,
    block_hash: String,
    header: StorageHeaderV3V2,
}

/// A stateless codec. The caller supplies the expected ID from local context
/// to prevent swapping two independently valid records on disk.
pub struct PulseHashD8HeaderFrame;

impl PulseHashD8HeaderFrame {
    pub fn encode(
        startup: &AuthenticatedD8Startup<'_>,
        genesis: &BlockHeaderV3,
        history: &[BlockHeaderV3],
        header: &BlockHeaderV3,
        now_ns: u64,
    ) -> Result<Vec<u8>, PulseError> {
        let hash = compute_block_hash_v3(header, startup.binding().chain_id())?;
        preflight_authenticated_pulsehash_d8_candidate(
            startup, genesis, history, header, &hash, now_ns,
        )?;
        let frame = Frame {
            schema: SCHEMA.into(),
            startup_pin: hex::encode(startup.payload()),
            block_hash: hash,
            header: header.into(),
        };
        let bytes = serde_json::to_vec(&frame).map_err(|e| invalid_record(e.to_string()))?;
        validate_record_size(&bytes)?;
        Ok(bytes)
    }

    pub fn decode(
        bytes: &[u8],
        expected_hash: &str,
        startup: &AuthenticatedD8Startup<'_>,
        genesis: &BlockHeaderV3,
        history: &[BlockHeaderV3],
        now_ns: u64,
    ) -> Result<BlockHeaderV3, PulseError> {
        validate_record_size(bytes)?;
        let frame: Frame =
            serde_json::from_slice(bytes).map_err(|e| invalid_record(e.to_string()))?;
        if frame.schema != SCHEMA
            || frame.startup_pin != hex::encode(startup.payload())
            || frame.block_hash != expected_hash
        {
            return Err(invalid_record("D8 header schema, startup or ID mismatch"));
        }
        let header = frame.header.into();
        preflight_authenticated_pulsehash_d8_candidate(
            startup,
            genesis,
            history,
            &header,
            expected_hash,
            now_ns,
        )?;
        Ok(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use pulsedag_core::{
        genesis_v3::dormant_native_genesis_envelope_v3_ns,
        hybrid_authorization::sign_hybrid,
        ml_dsa_65,
        pow_v3::{evaluate_v3_header_pow, pulsehash_cpu_study::CpuProfile},
        pulsehash_startup_study::D8StartupPin,
        ChainBindingV3,
    };

    const TIME: u64 = 1_800_000_000_000_000_001;
    const INITIAL: u32 = 0x207f_ffff;
    const D8: u32 = 0x2071_c778;

    fn fixture(config: u8) -> (D8StartupPin, BlockHeaderV3, String) {
        let chain = "ac".repeat(32);
        let genesis = dormant_native_genesis_envelope_v3_ns(&chain, TIME).unwrap();
        let digest = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
        let binding = ChainBindingV3::new(chain, digest(&genesis.hash)).unwrap();
        let pin = D8StartupPin::new(
            binding,
            digest("70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"),
            digest("aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6"),
            [config; 32],
            TIME,
        )
        .unwrap();
        (pin, genesis.header, genesis.hash)
    }

    fn authenticate(pin: &D8StartupPin) -> AuthenticatedD8Startup<'_> {
        let seed = [73; 32];
        let ed = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
        let signature = sign_hybrid(&seed, &secret, pin.payload()).unwrap();
        pin.authenticate(pin.payload(), &ed, &pq, &signature)
            .unwrap()
    }

    fn child(
        genesis: &BlockHeaderV3,
        parents: Vec<String>,
        time: u64,
        height: u64,
        score: u64,
        bits: u32,
    ) -> BlockHeaderV3 {
        BlockHeaderV3 {
            parents,
            timestamp_ns: time,
            height,
            blue_score: score,
            difficulty: bits,
            nonce: 0,
            merkle_root: "22".repeat(32),
            state_root: "33".repeat(32),
            ..genesis.clone()
        }
    }

    fn mine(profile: &CpuProfile, mut header: BlockHeaderV3) -> BlockHeaderV3 {
        let nonce = {
            let job = profile.prepare(&header, header.difficulty).unwrap();
            (0..512).find(|nonce| job.meets_target(*nonce)).unwrap()
        };
        header.nonce = nonce;
        header
    }

    #[test]
    fn d8_header_restore_rechecks_context_and_pin() {
        let (pin, genesis, root) = fixture(3);
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let first = mine(
            &profile,
            child(&genesis, vec![root], TIME + 250_000_000, 1, 1, INITIAL),
        );
        let id = compute_block_hash_v3(&first, chain).unwrap();
        let now = TIME + 500_000_000;
        let next = mine(&profile, child(&genesis, vec![id], now, 2, 2, D8));
        let hash = compute_block_hash_v3(&next, chain).unwrap();
        let prior = std::slice::from_ref(&first);
        let bytes = PulseHashD8HeaderFrame::encode(&startup, &genesis, prior, &next, now).unwrap();
        let read =
            |raw: &[u8]| PulseHashD8HeaderFrame::decode(raw, &hash, &startup, &genesis, prior, now);
        let restored = read(&bytes).unwrap();
        assert_eq!(compute_block_hash_v3(&restored, chain).unwrap(), hash);
        let (other, _, _) = fixture(4);
        let other = authenticate(&other);
        let decode = PulseHashD8HeaderFrame::decode;
        assert!(decode(&bytes, &hash, &other, &genesis, prior, now).is_err());
        assert!(decode(&bytes, &hash, &startup, &genesis, &[], now).is_err());
        assert!(decode(&bytes, &first.parents[0], &startup, &genesis, prior, now).is_err());
        assert!(decode(
            &bytes,
            &hash,
            &startup,
            &genesis,
            prior,
            now - 2_000_000_000
        )
        .is_err());
        assert!(read(&[]).is_err());
        let limit = super::super::MAX_NATIVE_V3_HEADER_RESTORE_RECORD_BYTES;
        assert!(read(&vec![0; limit + 1]).is_err());
        let mut data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        data["header"]["unexpected"] = true.into();
        assert!(read(&serde_json::to_vec(&data).unwrap()).is_err());
        let mut frame: Frame = serde_json::from_slice(&bytes).unwrap();
        frame.header.nonce ^= 1;
        assert!(read(&serde_json::to_vec(&frame).unwrap()).is_err());
    }

    #[test]
    fn d8_header_restore_rejects_rehashed_wrong_target_and_old_work() {
        let (pin, genesis, root) = fixture(3);
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let now = TIME + 500_000_000;
        let mut old = child(&genesis, vec![root], now, 1, 1, INITIAL);
        let reject = |header: &BlockHeaderV3| {
            let hash = compute_block_hash_v3(header, chain).unwrap();
            let raw = serde_json::to_vec(&Frame {
                schema: SCHEMA.into(),
                startup_pin: hex::encode(pin.payload()),
                block_hash: hash.clone(),
                header: header.into(),
            })
            .unwrap();
            assert!(PulseHashD8HeaderFrame::encode(&startup, &genesis, &[], header, now).is_err());
            let decode = PulseHashD8HeaderFrame::decode;
            assert!(decode(&raw, &hash, &startup, &genesis, &[], now).is_err());
        };
        let mut forged = old.clone();
        forged.difficulty = D8;
        reject(&mine(&profile, forged));
        let nonce = (0..512)
            .find(|nonce| {
                old.nonce = *nonce;
                evaluate_v3_header_pow(&old, chain).unwrap().pow.accepted
                    && !profile.evaluate_header(&old, INITIAL).unwrap().accepted
            })
            .unwrap();
        old.nonce = nonce;
        reject(&old);
    }

    #[test]
    fn d8_header_restore_requires_both_branches() {
        let (pin, genesis, root) = fixture(3);
        let startup = authenticate(&pin);
        let chain = startup.binding().chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let left = mine(
            &profile,
            child(&genesis, vec![root], TIME + 250_000_000, 1, 1, INITIAL),
        );
        let mut right = left.clone();
        right.merkle_root = "44".repeat(32);
        let right = mine(&profile, right);
        let mut parents = vec![
            compute_block_hash_v3(&left, chain).unwrap(),
            compute_block_hash_v3(&right, chain).unwrap(),
        ];
        parents.sort();
        let now = TIME + 500_000_000;
        let join = mine(&profile, child(&genesis, parents, now, 2, 3, D8));
        let hash = compute_block_hash_v3(&join, chain).unwrap();
        let mut history = [left, right];
        let raw = PulseHashD8HeaderFrame::encode(&startup, &genesis, &history, &join, now).unwrap();
        let restore = |prior: &[BlockHeaderV3]| {
            PulseHashD8HeaderFrame::decode(&raw, &hash, &startup, &genesis, prior, now)
        };
        assert!(restore(&history[..1]).is_err());
        assert!(restore(&history[1..]).is_err());
        history.reverse();
        assert!(restore(&history).is_ok());
        history[0].nonce ^= 1;
        assert!(restore(&history).is_err());
    }
}
