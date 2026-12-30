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
    fn storage_key(startup: &AuthenticatedD8Startup<'_>, hash: &str) -> Result<String, PulseError> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid_record("invalid D8 recovery key"));
        }
        let pin = hex::encode(startup.payload());
        Ok(format!("study/d8-block/v1/{pin}/{hash}"))
    }

    /// Build a single offline cache entry after checking both records.
    /// The caller owns durability. This does not update the accepted journal.
    pub fn recovery_batch(
        block: &pulsedag_core::block_envelope_v3::BlockEnvelopeV3,
        startup: &AuthenticatedD8Startup<'_>,
        genesis: &BlockHeaderV3,
        history: &[BlockHeaderV3],
        now_ns: u64,
        budget: pulsedag_core::block_envelope_v3::DormantNativeHybridBodyBudgetV3,
    ) -> Result<rocksdb::WriteBatch, PulseError> {
        use pulsedag_core::pow_v3::pulsehash_cpu_study::CpuProfile;

        let key = Self::storage_key(startup, &block.hash)?;
        let header = Self::encode(startup, genesis, history, &block.header, now_ns)?;
        let binding = startup.binding();
        let profile = CpuProfile::new(binding.chain_id())?;
        let body = crate::PulseHashHybridEnvelopeFrame::encode_verified(
            block,
            &profile,
            binding,
            block.header.difficulty,
            budget,
        )?;
        let length = u32::try_from(header.len()).map_err(|e| invalid_record(e.to_string()))?;
        let mut bytes = Vec::with_capacity(4 + header.len() + body.len());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(&body);
        let mut batch = rocksdb::WriteBatch::default();
        batch.put(key, bytes);
        Ok(batch)
    }

    /// Read one pinned value, never a header and body from separate DB views.
    /// Splitting borrows the value and never allocates from the stored length.
    pub fn recover_cached(
        db: &rocksdb::DB,
        expected_hash: &str,
        startup: &AuthenticatedD8Startup<'_>,
        genesis: &BlockHeaderV3,
        history: &[BlockHeaderV3],
        now_ns: u64,
        budget: pulsedag_core::block_envelope_v3::DormantNativeHybridBodyBudgetV3,
    ) -> Result<crate::PulseHashHybridEnvelopeFrame, PulseError> {
        let key = Self::storage_key(startup, expected_hash)?;
        let bytes = db
            .get_pinned(key)
            .map_err(|e| invalid_record(e.to_string()))?
            .ok_or_else(|| invalid_record("missing D8 recovery record"))?;
        let (prefix, payload) = bytes
            .split_first_chunk::<4>()
            .ok_or_else(|| invalid_record("truncated D8 recovery prefix"))?;
        let length = u32::from_le_bytes(*prefix) as usize;
        let (header, body) = payload
            .split_at_checked(length)
            .ok_or_else(|| invalid_record("truncated D8 recovery header"))?;
        if body.is_empty() || body.len() > crate::MAX_NATIVE_V3_ENVELOPE_RESTORE_RECORD_BYTES {
            return Err(invalid_record("invalid D8 recovery body length"));
        }
        Self::decode_with_body(
            (header, body),
            expected_hash,
            startup,
            genesis,
            history,
            now_ns,
            budget,
        )
    }

    /// Recover two separately bounded records from offline storage. The D8
    /// check supplies the target before the hybrid body is verified. This
    /// grants neither UTXO ownership nor accepted-state membership.
    pub fn decode_with_body(
        records: (&[u8], &[u8]),
        expected_hash: &str,
        startup: &AuthenticatedD8Startup<'_>,
        genesis: &BlockHeaderV3,
        history: &[BlockHeaderV3],
        now_ns: u64,
        budget: pulsedag_core::block_envelope_v3::DormantNativeHybridBodyBudgetV3,
    ) -> Result<crate::PulseHashHybridEnvelopeFrame, PulseError> {
        use pulsedag_core::pow_v3::pulsehash_cpu_study::CpuProfile;

        let (header_bytes, body_bytes) = records;
        let header = Self::decode(
            header_bytes,
            expected_hash,
            startup,
            genesis,
            history,
            now_ns,
        )?;
        let binding = startup.binding();
        let profile = CpuProfile::new(binding.chain_id())?;
        let frame = crate::PulseHashHybridEnvelopeFrame::decode_verified(
            body_bytes,
            &profile,
            binding,
            header.difficulty,
            budget,
        )?;
        let block = frame.envelope();
        if block.hash != expected_hash || block.header != header {
            return Err(invalid_record("D8 header and hybrid envelope differ"));
        }
        Ok(frame)
    }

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
        pow::{canonical_pow_engine, PowEngine},
        pow_v3::{pulsehash_cpu_study::CpuProfile, v3_pow_preimage_bytes},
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
    fn d8_header_restore_binds_signed_body() {
        use pulsedag_core::{
            block_envelope_v3::{
                inspect_dormant_native_hybrid_witness_root_v3, BlockEnvelopeV3,
                DormantNativeHybridBodyBudgetV3,
            },
            encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
            pqc::pq_address_from_commitment_v1,
            tx_v3::{compute_txid_v3, signing_message_v3, TRANSACTION_VERSION_V3},
            tx_v3_bin::compute_reward_claim_id_v3_bin,
            types::{OutPoint, Transaction, TxInput, TxOutput},
        };

        let (pin, genesis, root) = fixture(3);
        let startup = authenticate(&pin);
        let binding = startup.binding();
        let chain = binding.chain_id();
        let profile = CpuProfile::new(chain).unwrap();
        let budget = DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
        let now = TIME + 250_000_000;
        let mut claim = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![],
            outputs: vec![TxOutput {
                address: pq_address_from_commitment_v1(&[34; 32]),
                amount: 0,
            }],
            fee: 0,
            nonce: 1,
        };
        claim.txid = compute_reward_claim_id_v3_bin(&claim, binding).unwrap();
        let seed = [48; 32];
        let ed = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        let (pq, secret) = ml_dsa_65::keygen_from_seed(&[49; 32]);
        let mut spend = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "55".repeat(32),
                    index: 0,
                },
                public_key: encode_hybrid_public_key_v1(&ed, &pq).unwrap(),
                signature: String::new(),
            }],
            outputs: vec![TxOutput {
                address: pq_address_from_commitment_v1(&[51; 32]),
                amount: 1,
            }],
            fee: 0,
            nonce: 2,
        };
        let message = signing_message_v3(&spend, binding).unwrap();
        let sig = sign_hybrid(&seed, &secret, &message).unwrap();
        let signature = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
        spend.inputs[0].signature = signature;
        spend.txid = compute_txid_v3(&spend, binding).unwrap();
        let transactions = vec![claim, spend];
        let mut header = child(&genesis, vec![root], now, 1, 1, INITIAL);
        header.merkle_root =
            inspect_dormant_native_hybrid_witness_root_v3(&transactions, binding, budget).unwrap();
        let seal = |candidate| {
            let header = mine(&profile, candidate);
            BlockEnvelopeV3 {
                chain_id: chain.into(),
                hash: compute_block_hash_v3(&header, chain).unwrap(),
                header,
                transactions: transactions.clone(),
            }
        };
        let first = seal(header.clone());
        header.state_root = "44".repeat(32);
        let other = seal(header);
        let encode = crate::PulseHashHybridEnvelopeFrame::encode_verified;
        let body = encode(&first, &profile, binding, INITIAL, budget).unwrap();
        let swapped = encode(&other, &profile, binding, INITIAL, budget).unwrap();
        let write = PulseHashD8HeaderFrame::encode;
        let raw = write(&startup, &genesis, &[], &first.header, now).unwrap();
        let recover = |bytes: &[u8], cap| {
            PulseHashD8HeaderFrame::decode_with_body(
                (&raw, bytes),
                &first.hash,
                &startup,
                &genesis,
                &[],
                now,
                cap,
            )
        };
        let frame = recover(&body, budget).unwrap();
        assert_eq!(frame.envelope().transactions.len(), 2);
        assert!(recover(&swapped, budget).is_err());
        let mut limited = budget;
        limited.max_transactions = 1;
        assert!(recover(&body, limited).is_err());

        let build = PulseHashD8HeaderFrame::recovery_batch;
        let batch = build(&first, &startup, &genesis, &[], now, budget).unwrap();
        assert!(build(&first, &startup, &genesis, &[], now, limited).is_err());
        let key = PulseHashD8HeaderFrame::storage_key(&startup, &first.hash).unwrap();
        let read = PulseHashD8HeaderFrame::recover_cached;
        let load = |db: &rocksdb::DB| read(db, &first.hash, &startup, &genesis, &[], now, budget);
        let id = std::process::id();
        let path = std::env::temp_dir().join(format!("pulsedag-d8-{id}-{}", first.hash));
        std::fs::create_dir(&path).unwrap();
        {
            let db = rocksdb::DB::open_default(&path).unwrap();
            assert!(load(&db).is_err());
            let mut options = rocksdb::WriteOptions::default();
            options.set_sync(true);
            db.write_opt(batch, &options).unwrap();
        }
        {
            let db = rocksdb::DB::open(&rocksdb::Options::default(), &path).unwrap();
            let recovered = load(&db).unwrap();
            assert_eq!(recovered.envelope().hash, first.hash);
            assert_eq!(recovered.envelope().transactions.len(), 2);
            let mut bytes = db.get(&key).unwrap().unwrap();
            for end in [0, 3, 4, 4 + raw.len(), bytes.len() - 1] {
                db.put(&key, &bytes[..end]).unwrap();
                assert!(load(&db).is_err());
            }
            bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
            db.put(&key, &bytes).unwrap();
            assert!(load(&db).is_err());
            let foreign = build(&other, &startup, &genesis, &[], now, budget).unwrap();
            db.write(foreign).unwrap();
            let other_key = PulseHashD8HeaderFrame::storage_key(&startup, &other.hash).unwrap();
            db.put(&key, db.get(other_key).unwrap().unwrap()).unwrap();
            assert!(load(&db).is_err());
        }
        std::fs::remove_dir_all(path).unwrap();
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
                canonical_pow_engine()
                    .evaluate_pre_pow_bytes_with_nonce(
                        &v3_pow_preimage_bytes(&old, chain).unwrap(),
                        *nonce,
                        old.difficulty,
                    )
                    .accepted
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
