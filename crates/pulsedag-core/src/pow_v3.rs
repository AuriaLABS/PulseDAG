//! Dormant v3 PoW adapter using chain-bound, nanosecond header material.
//!
//! PulseHash v1.1 is the only proof of a native v3 header. KHeavyHash remains
//! the proof of v1/v2 headers and can never satisfy a v3 check. The module is
//! deliberately not connected to network/mined block acceptance, mining RPC,
//! persistence, or daemon startup. No v3 protocol is activated by this module.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
};

use crate::{
    errors::PulseError,
    header_v3::{canonical_mining_preimage_bytes_v3, compute_block_hash_v3, BlockHeaderV3},
    pow::{bits_from_target, compare_pow_hash_to_target, target_from_bits},
    pow_pulsehash_v1::PulseHashV1Chain,
    retarget::{consensus_min_target, consensus_pow_limit_target},
    types::BlockId,
};

/// Reserved offline identity derived by scripts/pulsehash_k32_settlement.py.
/// Never allow a legacy caller to validate this chain, even in a build
/// without the PulseHash study. This is not a public network identifier.
pub const K32_SETTLEMENT_CHAIN: &str =
    "cf99e35ee6e13da3e053efe9f0e97601d615f126940f7faf7074dc0d2745d6ef";

// Dedicated D=8 identities, in fixture order. The generic check below trusts
// the bits that a header claims, so it must fail closed for these even when
// the study feature is absent: their target comes from the D=8 rule only.
// This list grants no authority to activate a chain.
pub(crate) const PULSEHASH_ONLY_STUDIES: [&str; 9] = [
    // K=3 zero-issuance writer and first maturity, respectively.
    "b060fc7c2ad4341a6e082c0a1255d4b262b277ab95e47326069b89f77a1e5c83",
    "f7ec60dd0e44806bedbbef2bea2e612894f615c99e26b33572b320a426cb0b97",
    // K=32 header boundary and signed settlement, respectively.
    "57189fcfe11bcbc263b69f27fb2841cbccf1dc5a0effb8565f5e3e8b2a4ac708",
    K32_SETTLEMENT_CHAIN,
    // Offline genesis #1049: historical flat root, tree root, settlement
    // rules, merge depth and blue-counting difficulty. Reserve even the
    // retired identities so an obsolete pin cannot fall back to generic PoW.
    "9d0044e72d56f94c58c7eb8ae337264f4587818cd4f344f7caa029b3540c6228",
    "b3c116f0cc51d8887ce5707cafc62be11f914809d8d6ed2b7737a6d73b6f7ce4",
    "c8469658b66bf8c7ee4255fb633c4f6b9bed0177d621d83b49a517216156b760",
    "f6bb3363ba16ab47765cfa840b7c53623fd1bc36cc0b45f81d42a30d6f844597",
    "849885ebcb7bff051d14a8814f0c9d4b0b7b55bb1be48f5453965e9229d96baf",
];

/// A single chain-bound v3 PoW evaluation. Block hash (SHA-256 of the header)
/// and PoW digest (PulseHash of nonce-free v3 preimage + nonce) are distinct
/// commitments. Neither should be substituted for the other.
#[derive(Debug, Clone)]
pub struct V3HeaderPowEvaluation {
    pub block_hash: BlockId,
    pub pow: V3PowDigest,
}

/// PulseHash digest of a v3 header, compared in full 256-bit width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V3PowDigest {
    pub hash: [u8; 32],
    pub hash_hex: String,
    pub accepted: bool,
}

/// Matrices kept for the generic check. A node follows one chain, so this only
/// needs to cover tests and tools that compare a few identities.
const MAX_CACHED_CHAINS: usize = 8;

/// Matrix of a chain. `chain_id` is the caller's own configured identity: the
/// v3 header does not carry one, so a peer cannot make this rebuild a matrix.
fn chain_matrix(chain_id: &str) -> Result<Arc<PulseHashV1Chain>, PulseError> {
    type Cache = Mutex<VecDeque<(String, Arc<PulseHashV1Chain>)>>;
    static CACHE: Cache = Mutex::new(VecDeque::new());

    let lock = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, matrix)) = lock().iter().find(|(id, _)| id == chain_id) {
        return Ok(Arc::clone(matrix));
    }
    // Built without the lock, so a new chain never delays the others.
    let matrix = Arc::new(PulseHashV1Chain::new(chain_id).map_err(|error| {
        PulseError::InvalidBlock(format!("PulseHash v3 chain identity: {error:?}"))
    })?);
    let mut cache = lock();
    if !cache.iter().any(|(id, _)| id == chain_id) {
        if cache.len() == MAX_CACHED_CHAINS {
            cache.pop_front();
        }
        cache.push_back((chain_id.to_owned(), Arc::clone(&matrix)));
    }
    Ok(matrix)
}

/// Reject noncanonical or out-of-bounds target encoding before hashing so
/// accepted/mined versions cannot disagree about a compact representation.
pub fn validate_v3_pow_target(bits: u32) -> Result<(), PulseError> {
    let target = target_from_bits(bits);
    if bits != bits_from_target(&target)
        || target < consensus_min_target()
        || target > consensus_pow_limit_target()
    {
        return Err(PulseError::InvalidBlock(format!(
            "v3 PoW target bits {bits:#010x} are noncanonical or out of consensus bounds"
        )));
    }
    Ok(())
}

/// The nonce-independent, chain-domain-separated material used for v3 PoW.
/// This is a separate format from all legacy/v2 header encodings.
pub fn v3_pow_preimage_bytes(
    header: &BlockHeaderV3,
    chain_id: &str,
) -> Result<Vec<u8>, PulseError> {
    validate_v3_pow_target(header.difficulty)?;
    canonical_mining_preimage_bytes_v3(header, chain_id)
}

/// Evaluate the PulseHash proof of one v3 header against the bits it claims.
/// This helper only evaluates the header; it does not authorize a mined/P2P
/// block.
pub fn evaluate_v3_header_pow(
    header: &BlockHeaderV3,
    chain_id: &str,
) -> Result<V3HeaderPowEvaluation, PulseError> {
    if PULSEHASH_ONLY_STUDIES.contains(&chain_id) {
        return Err(PulseError::InvalidBlock(
            "generic v3 proof check forbidden for a dedicated PulseHash D=8 study".into(),
        ));
    }
    let preimage = v3_pow_preimage_bytes(header, chain_id)?;
    let block_hash = compute_block_hash_v3(header, chain_id)?;
    let hash = chain_matrix(chain_id)?.digest(&preimage, header.nonce);
    let pow = V3PowDigest {
        hash,
        hash_hex: hex::encode(hash),
        accepted: compare_pow_hash_to_target(&hash, &target_from_bits(header.difficulty)),
    };
    Ok(V3HeaderPowEvaluation { block_hash, pow })
}

/// Validate a standalone v3 PoW digest, not a consensus DAG admission. Future
/// mined/P2P admission MUST also validate selected parent, timestamp drift,
/// difficulty, state root, monetary reward and protocol activation identity.
pub fn verify_v3_header_pow(
    header: &BlockHeaderV3,
    chain_id: &str,
) -> Result<V3HeaderPowEvaluation, PulseError> {
    let evaluation = evaluate_v3_header_pow(header, chain_id)?;
    if !evaluation.pow.accepted {
        return Err(PulseError::InvalidBlock(
            "v3 PoW hash exceeds the canonical compact target".into(),
        ));
    }
    Ok(evaluation)
}

/// Offline PulseHash CPU work. This feature exposes job preparation and proof
/// checks to the inter-crate study. Callers must supply locally trusted work.
#[cfg(any(test, feature = "pulsehash-study"))]
pub mod pulsehash_cpu_study {
    use super::*;
    use crate::pow_pulsehash_v1::PulseHashV1Template;

    /// Header proof result only; not monetary or DAG acceptance.
    #[derive(Debug, Clone)]
    pub struct PulseHashHeaderEvaluation {
        pub block_hash: BlockId,
        pub digest: [u8; 32],
        pub accepted: bool,
    }

    pub struct CpuProfile {
        chain_id: String,
        matrix: PulseHashV1Chain,
    }

    impl CpuProfile {
        /// Initialize once with the already authenticated local effective ID.
        pub fn new(chain_id: &str) -> Result<Self, PulseError> {
            let matrix = PulseHashV1Chain::new(chain_id).map_err(|error| {
                PulseError::InvalidBlock(format!("PulseHash CPU profile: {error:?}"))
            })?;
            Ok(Self {
                chain_id: chain_id.to_owned(),
                matrix,
            })
        }

        /// Evaluate the selected proof with a locally derived expected target.
        /// This never falls back to KHeavyHash.
        pub fn evaluate_header(
            &self,
            header: &BlockHeaderV3,
            expected_bits: u32,
        ) -> Result<PulseHashHeaderEvaluation, PulseError> {
            let job = self.prepare(header, expected_bits)?;
            let digest = job.digest(header.nonce);
            Ok(PulseHashHeaderEvaluation {
                block_hash: compute_block_hash_v3(header, &self.chain_id)?,
                digest,
                accepted: compare_pow_hash_to_target(&digest, &job.target),
            })
        }

        /// Verify only proof and header framing. Callers must also validate
        /// identity, ancestry, retarget, monetary state and activation.
        pub fn verify_header(
            &self,
            header: &BlockHeaderV3,
            expected_bits: u32,
        ) -> Result<PulseHashHeaderEvaluation, PulseError> {
            let evaluation = self.evaluate_header(header, expected_bits)?;
            if !evaluation.accepted {
                return Err(PulseError::InvalidBlock(
                    "PulseHash header proof exceeds the selected-parent target".into(),
                ));
            }
            Ok(evaluation)
        }

        pub fn chain_id(&self) -> &str {
            &self.chain_id
        }

        /// Encode the offline RPC history pin. The caller must independently
        /// verify the complete set of non-genesis IDs, tip and genesis.
        pub fn history_commitment(
            &self,
            genesis: &str,
            generation: u64,
            tip: &str,
            mut hashes: Vec<&str>,
        ) -> [u8; 32] {
            use sha3::{Digest, Sha3_256};
            hashes.sort_unstable();
            let mut hasher = Sha3_256::new();
            hasher.update(b"PulseDAG/PulseHash-D8/history-study/v1\0");
            hasher.update((self.chain_id.len() as u32).to_le_bytes());
            hasher.update(self.chain_id.as_bytes());
            hasher.update(genesis.as_bytes());
            hasher.update(generation.to_le_bytes());
            hasher.update(tip.as_bytes());
            hasher.update((hashes.len() as u32).to_le_bytes());
            for hash in hashes {
                hasher.update(hash.as_bytes());
            }
            hasher.finalize().into()
        }

        pub fn prepare(
            &self,
            header: &BlockHeaderV3,
            expected_bits: u32,
        ) -> Result<CpuJob<'_>, PulseError> {
            CpuJob::prepare(&self.matrix, &self.chain_id, header, expected_bits)
        }
    }

    pub struct CpuJob<'a> {
        preimage: Vec<u8>,
        target: [u8; 32],
        template: PulseHashV1Template<'a>,
    }

    impl<'a> CpuJob<'a> {
        fn prepare(
            matrix: &'a PulseHashV1Chain,
            chain_id: &str,
            header: &BlockHeaderV3,
            expected_bits: u32,
        ) -> Result<Self, PulseError> {
            if header.difficulty != expected_bits {
                return Err(PulseError::InvalidBlock(
                    "PulseHash study job target differs from selected-parent target".into(),
                ));
            }
            let preimage = v3_pow_preimage_bytes(header, chain_id)?;
            let template = matrix.template(&preimage);
            Ok(Self {
                preimage,
                target: target_from_bits(expected_bits),
                template,
            })
        }

        fn digest(&self, nonce: u64) -> [u8; 32] {
            self.template.hash_nonce(nonce)
        }

        pub fn meets_target(&self, nonce: u64) -> bool {
            compare_pow_hash_to_target(&self.digest(nonce), &self.target)
        }

        pub fn matches_candidate(&self, chain_id: &str, header: &BlockHeaderV3) -> bool {
            v3_pow_preimage_bytes(header, chain_id).is_ok_and(|bytes| bytes == self.preimage)
        }

        pub fn accepts_submission(&self, chain_id: &str, header: &BlockHeaderV3) -> bool {
            self.matches_candidate(chain_id, header) && self.meets_target(header.nonce)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pow::{canonical_pow_engine, PowEngine},
        protocol::{BLOCK_HEADER_VERSION_V2, BLOCK_HEADER_VERSION_V3},
        types::{canonical_mining_preimage_bytes, BlockHeader},
    };

    const CHAIN: &str = "pulsedag-v3-pow-candidate";
    const BASE_NS: u64 = 1_800_000_000_000_000_000;

    fn header(timestamp_ns: u64) -> BlockHeaderV3 {
        BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents: vec!["11".repeat(32)],
            timestamp_ns,
            difficulty: 0x207f_ffff,
            nonce: 14,
            merkle_root: "22".repeat(32),
            state_root: "33".repeat(32),
            blue_score: 12,
            height: 5,
        }
    }

    #[test]
    fn dedicated_d8_studies_reject_the_generic_check_even_with_valid_work() {
        let fixtures = [
            include_str!("../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"),
            include_str!("../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"),
            include_str!("../../../docs/fixtures/pulsehash_v1_1_k32_d8.json"),
            include_str!("../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"),
            include_str!("../../../docs/fixtures/offline_genesis_1049.json"),
            include_str!("../../../docs/fixtures/offline_genesis_1049_tree.json"),
            include_str!("../../../docs/fixtures/offline_genesis_1049_rules.json"),
            include_str!("../../../docs/fixtures/offline_genesis_1049_depth.json"),
            include_str!("../../../docs/fixtures/offline_genesis_1049_blue.json"),
        ];
        assert_eq!(PULSEHASH_ONLY_STUDIES.len(), fixtures.len());
        for (index, (chain, raw)) in PULSEHASH_ONLY_STUDIES.into_iter().zip(fixtures).enumerate() {
            let fixture: serde_json::Value = serde_json::from_str(raw).unwrap();
            let id = fixture["chain"]
                .as_str()
                .or_else(|| fixture["effective_id"].as_str())
                .unwrap();
            assert_eq!(id, chain);
            assert!(!PULSEHASH_ONLY_STUDIES[..index].contains(&chain));
            let mut h = header(BASE_NS);
            let profile = pulsehash_cpu_study::CpuProfile::new(chain).unwrap();
            // The identity forbids the generic check whatever the work is.
            let mut seen = [false; 2];
            for nonce in 0..256 {
                h.nonce = nonce;
                let accepted = profile.evaluate_header(&h, h.difficulty).unwrap().accepted;
                assert_eq!(profile.verify_header(&h, h.difficulty).is_ok(), accepted);
                assert!(evaluate_v3_header_pow(&h, chain).is_err());
                assert!(verify_v3_header_pow(&h, chain).is_err());
                seen[usize::from(accepted)] = true;
                if seen == [true; 2] {
                    break;
                }
            }
            assert_eq!(seen, [true; 2], "incomplete proof controls for {chain}");
        }
    }

    #[test]
    fn same_second_distinct_subsecond_headers_have_distinct_v3_pow() {
        let first = header(BASE_NS + 100_000_000);
        let second = header(BASE_NS + 600_000_000);
        assert_eq!(
            first.timestamp_ns / 1_000_000_000,
            second.timestamp_ns / 1_000_000_000
        );
        assert_ne!(
            v3_pow_preimage_bytes(&first, CHAIN).unwrap(),
            v3_pow_preimage_bytes(&second, CHAIN).unwrap()
        );
        let first = evaluate_v3_header_pow(&first, CHAIN).unwrap();
        let second = evaluate_v3_header_pow(&second, CHAIN).unwrap();
        assert_ne!(first.block_hash, second.block_hash);
        assert_ne!(first.pow.hash, second.pow.hash);
    }

    #[test]
    fn chain_identity_is_committed_by_header_and_pow_domains() {
        let candidate = header(BASE_NS);
        let a = evaluate_v3_header_pow(&candidate, "candidate-mainnet").unwrap();
        let b = evaluate_v3_header_pow(&candidate, "candidate-testnet").unwrap();
        assert_ne!(a.block_hash, b.block_hash);
        assert_ne!(a.pow.hash, b.pow.hash);
    }

    #[test]
    fn nonce_is_excluded_from_pow_seed_but_bound_to_both_hashes() {
        let first = header(BASE_NS);
        let mut second = first.clone();
        second.nonce = second.nonce.saturating_add(1);
        assert_eq!(
            v3_pow_preimage_bytes(&first, CHAIN).unwrap(),
            v3_pow_preimage_bytes(&second, CHAIN).unwrap()
        );
        let a = evaluate_v3_header_pow(&first, CHAIN).unwrap();
        let b = evaluate_v3_header_pow(&second, CHAIN).unwrap();
        assert_ne!(a.block_hash, b.block_hash);
        assert_ne!(a.pow.hash, b.pow.hash);
    }

    #[test]
    fn v2_seconds_pow_seed_cannot_alias_v3_nanosecond_domain() {
        let candidate = header(BASE_NS);
        let v2 = BlockHeader {
            version: BLOCK_HEADER_VERSION_V2,
            parents: candidate.parents.clone(),
            timestamp: BASE_NS / 1_000_000_000,
            difficulty: candidate.difficulty,
            nonce: candidate.nonce,
            merkle_root: candidate.merkle_root.clone(),
            state_root: candidate.state_root.clone(),
            blue_score: candidate.blue_score,
            height: candidate.height,
        };
        assert_ne!(
            v3_pow_preimage_bytes(&candidate, CHAIN).unwrap(),
            canonical_mining_preimage_bytes(&v2)
        );
    }

    #[test]
    fn fail_closed_on_invalid_version_header_shape_or_compact_bits() {
        let mut candidate = header(BASE_NS);
        candidate.version = BLOCK_HEADER_VERSION_V2;
        assert!(evaluate_v3_header_pow(&candidate, CHAIN).is_err());
        candidate.version = BLOCK_HEADER_VERSION_V3;
        candidate.timestamp_ns = 0;
        assert!(evaluate_v3_header_pow(&candidate, CHAIN).is_err());
        candidate.timestamp_ns = BASE_NS;
        candidate.difficulty = 0;
        assert!(evaluate_v3_header_pow(&candidate, CHAIN).is_err());
        candidate.difficulty = 0x2100_0000;
        assert!(evaluate_v3_header_pow(&candidate, CHAIN).is_err());
        assert!(evaluate_v3_header_pow(&header(BASE_NS), "").is_err());
    }

    #[test]
    fn pow_decision_uses_full_256_bit_compact_target() {
        let candidate = header(BASE_NS);
        let eval = evaluate_v3_header_pow(&candidate, CHAIN).unwrap();
        assert_eq!(
            eval.pow.accepted,
            compare_pow_hash_to_target(&eval.pow.hash, &target_from_bits(candidate.difficulty))
        );
        assert_eq!(eval.pow.hash_hex, hex::encode(eval.pow.hash));
        if eval.pow.accepted {
            assert!(verify_v3_header_pow(&candidate, CHAIN).is_ok());
        } else {
            assert!(verify_v3_header_pow(&candidate, CHAIN).is_err());
        }
    }

    // Golden targets are computed with an independent Python integer
    // reference, scripts/native_v3_compact_target_oracle.py. These validate
    // compact PoW *comparison*, not KHeavyHash or GHOSTDAG blue work.
    #[test]
    fn native_v3_compact_target_matches_independent_full_256_bit_vectors() {
        use crate::pow::{bits_from_target, compare_pow_hash_to_target, target_from_bits};

        let vectors = [
            (0x207f_ffff, format!("7fffff{}", "00".repeat(29))),
            (0x1f7f_ffff, format!("007fffff{}", "00".repeat(28))),
            (0x1e7f_ffff, format!("00007fffff{}", "00".repeat(27))),
            (0x1d00_ffff, format!("00000000ffff{}", "00".repeat(26))),
            (0x0101_0000, format!("{}01", "00".repeat(31))),
        ];
        for (bits, expected) in vectors {
            let target = target_from_bits(bits);
            assert_eq!(hex::encode(target), expected, "bits={bits:#010x}");
            assert_eq!(bits_from_target(&target), bits);
            validate_v3_pow_target(bits).unwrap();
            assert!(compare_pow_hash_to_target(&target, &target));
        }

        // The low byte alone flips acceptance although the leading u64 is
        // unchanged. No miner or validator may rely on score_u64 instead of
        // the full 256-bit target.
        let target = target_from_bits(0x1f7f_ffff);
        let mut above = target;
        above[31] = 1;
        assert_eq!(&target[..8], &above[..8]);
        assert!(!compare_pow_hash_to_target(&above, &target));
        let mut below = target;
        below[3] -= 1;
        below[31] = 255;
        assert!(compare_pow_hash_to_target(&below, &target));

        for bad in [0, 0x0300_0001, 0x2000_7fff, 0x2100_ffff, 0x2201_0101] {
            assert!(validate_v3_pow_target(bad).is_err(), "bits={bad:#010x}");
        }
    }

    /// The independently derived KHeavyHash vectors freeze the v3 header and
    /// preimage bytes. Their work itself is only a negative control now: no
    /// KHeavyHash digest may decide a v3 header.
    #[test]
    fn independent_kheavyhash_work_never_decides_a_v3_header() {
        use sha2::{Digest, Sha256};

        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/native_v3_kheavyhash_vectors.json"
        ))
        .unwrap();
        assert_eq!(
            cases["schema"].as_str().unwrap(),
            "pulsedag.dormant-v3-independent-kheavyhash-v1"
        );
        let vectors = cases["vectors"].as_array().unwrap();
        assert_eq!(vectors.len(), 7);
        let mut old_work_only = 0;
        for vector in vectors {
            let name = vector["name"].as_str().unwrap();
            let chain_id = vector["chain_id"].as_str().unwrap();
            let header: BlockHeaderV3 = serde_json::from_value(vector["header"].clone()).unwrap();
            assert_ne!(header.height, 0, "{name}: no mined genesis vectors");

            let full =
                crate::header_v3::canonical_block_header_bytes_v3(&header, chain_id).unwrap();
            let seed = v3_pow_preimage_bytes(&header, chain_id).unwrap();
            assert_eq!(
                hex::encode(&full),
                vector["canonical_header_hex"].as_str().unwrap(),
                "{name}: exact independently frozen canonical header bytes"
            );
            assert_eq!(
                hex::encode(&seed),
                vector["canonical_seed_hex"].as_str().unwrap(),
                "{name}: exact independently frozen nonce-free PoW preimage bytes"
            );
            assert_eq!(
                full.len() as u64,
                vector["header_bytes"].as_u64().unwrap(),
                "{name}: canonical header length"
            );
            assert_eq!(
                seed.len() as u64,
                vector["seed_bytes"].as_u64().unwrap(),
                "{name}: nonce-free preimage length"
            );
            assert_eq!(
                compute_block_hash_v3(&header, chain_id).unwrap(),
                vector["expected_header_sha256"].as_str().unwrap(),
                "{name}: canonical SHA-256 block ID"
            );
            assert_eq!(
                hex::encode(Sha256::digest(&seed)),
                vector["expected_seed_sha256"].as_str().unwrap(),
                "{name}: nonce-free seed SHA-256, not PoW"
            );
            assert_eq!(
                hex::encode(target_from_bits(header.difficulty)),
                vector["expected_target_256_hex"].as_str().unwrap(),
                "{name}: full 256-bit compact target"
            );

            let evaluated = evaluate_v3_header_pow(&header, chain_id).unwrap();
            assert_eq!(
                evaluated.block_hash,
                vector["expected_header_sha256"].as_str().unwrap(),
                "{name}: header hash / work digest must differ"
            );
            let old = canonical_pow_engine().evaluate_pre_pow_bytes_with_nonce(
                &seed,
                header.nonce,
                header.difficulty,
            );
            assert_eq!(
                old.hash_hex,
                vector["stages"]["kheavyhash"].as_str().unwrap(),
                "{name}: independent KHeavyHash final digest"
            );
            assert_ne!(evaluated.pow.hash, old.hash, "{name}");
            assert_eq!(
                verify_v3_header_pow(&header, chain_id).is_ok(),
                evaluated.pow.accepted,
                "{name}"
            );
            old_work_only += usize::from(old.accepted && !evaluated.pow.accepted);
        }
        assert!(old_work_only >= 1, "needs old-valid, selected-invalid work");
    }
    #[test]
    fn pulsehash_selected_verifier_matches_independent_header_digests() {
        use super::pulsehash_cpu_study::CpuProfile;

        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_consensus_vectors.json"
        ))
        .unwrap();
        let mut checked = 0;
        for row in fixture["vectors"].as_array().unwrap() {
            let Some(digest) = row["digest"].as_str() else {
                continue;
            };
            let chain = row["chain_id"].as_str().unwrap();
            let header: BlockHeaderV3 = serde_json::from_value(row["header"].clone()).unwrap();
            let profile = CpuProfile::new(chain).unwrap();
            let evaluated = profile.evaluate_header(&header, header.difficulty).unwrap();
            assert_eq!(hex::encode(evaluated.digest), digest);
            assert_eq!(
                evaluated.block_hash,
                compute_block_hash_v3(&header, chain).unwrap()
            );
            // Some diagnostic rows use an arbitrary target. Admission must
            // instead compare against the header's independently expected bits.
            let expected =
                compare_pow_hash_to_target(&evaluated.digest, &target_from_bits(header.difficulty));
            assert_eq!(evaluated.accepted, expected);
            assert_eq!(
                profile.verify_header(&header, header.difficulty).is_ok(),
                expected
            );
            assert_eq!(
                profile
                    .prepare(&header, header.difficulty)
                    .unwrap()
                    .meets_target(header.nonce),
                expected
            );
            assert!(profile.evaluate_header(&header, 0x1f7f_ffff).is_err());
            // The check used by every ordinary build gives the same answer.
            let default = evaluate_v3_header_pow(&header, chain).unwrap();
            assert_eq!(default.pow.hash, evaluated.digest);
            assert_eq!(default.pow.hash_hex, digest);
            assert_eq!(default.block_hash, evaluated.block_hash);
            assert_eq!(default.pow.accepted, expected);
            assert_eq!(verify_v3_header_pow(&header, chain).is_ok(), expected);
            checked += 1;
        }
        assert!(checked >= 4);
    }

    /// More chains than the cache keeps, twice, so every identity is built,
    /// evicted and built again without mixing matrices.
    #[test]
    fn matrix_cache_keeps_every_chain_apart() {
        let candidate = header(BASE_NS);
        for _ in 0..2 {
            for index in 0..MAX_CACHED_CHAINS + 2 {
                let chain = format!("matrix-cache-{index}");
                let expected = PulseHashV1Chain::new(&chain).unwrap().digest(
                    &v3_pow_preimage_bytes(&candidate, &chain).unwrap(),
                    candidate.nonce,
                );
                let evaluated = evaluate_v3_header_pow(&candidate, &chain).unwrap();
                assert_eq!(evaluated.pow.hash, expected);
            }
        }
        // A label outside the PulseHash profile fails instead of falling back.
        assert!(evaluate_v3_header_pow(&candidate, &"x".repeat(65)).is_err());
    }

    #[test]
    fn pulsehash_selected_verifier_never_falls_back_to_old_work() {
        use super::pulsehash_cpu_study::CpuProfile;

        let profile = CpuProfile::new(CHAIN).unwrap();
        let mut candidate = header(BASE_NS);
        let mut found = false;
        for nonce in 0..4096 {
            candidate.nonce = nonce;
            let old = canonical_pow_engine().evaluate_pre_pow_bytes_with_nonce(
                &v3_pow_preimage_bytes(&candidate, CHAIN).unwrap(),
                nonce,
                candidate.difficulty,
            );
            let selected = profile
                .evaluate_header(&candidate, candidate.difficulty)
                .unwrap();
            if old.accepted && !selected.accepted {
                assert!(profile
                    .verify_header(&candidate, candidate.difficulty)
                    .is_err());
                assert!(verify_v3_header_pow(&candidate, CHAIN).is_err());
                found = true;
                break;
            }
        }
        assert!(
            found,
            "fixture must exercise old-valid, selected-invalid work"
        );
        candidate.difficulty = 0;
        assert!(profile.verify_header(&candidate, 0).is_err());
        candidate = header(BASE_NS);
        candidate.version = BLOCK_HEADER_VERSION_V2;
        assert!(profile
            .verify_header(&candidate, candidate.difficulty)
            .is_err());
    }
}
