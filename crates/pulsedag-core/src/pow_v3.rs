//! Dormant v3 PoW adapter using chain-bound, nanosecond header material.
//!
//! This uses the existing deterministic KHeavyHash engine, but NEVER routes a
//! v3 header through the legacy/v2 seconds-based PoW preimage. The module is
//! deliberately not connected to network/mined block acceptance, mining RPC,
//! persistence, or daemon startup. No v3 protocol is activated by this module.

use crate::{
    errors::PulseError,
    header_v3::{canonical_mining_preimage_bytes_v3, compute_block_hash_v3, BlockHeaderV3},
    pow::{
        bits_from_target, canonical_pow_engine, compare_pow_hash_to_target, target_from_bits,
        PowEngine, PowEvaluation,
    },
    retarget::{consensus_min_target, consensus_pow_limit_target},
    types::BlockId,
};

/// Reserved offline identity derived by scripts/pulsehash_k32_settlement.py.
/// Never allow a legacy caller to validate this chain, even in a build
/// without the PulseHash study. This is not a public network identifier.
pub const K32_SETTLEMENT_CHAIN: &str =
    "c3453c5897a7c6517f4db21aa8e82afa49e2dcf534371916ca496c37efbd3f91";

// Dedicated D=8 identities, in fixture order. The historical adapter must
// fail closed for these even when the study feature is absent. This list
// grants no authority to activate a chain or select a replacement engine.
pub(crate) const PULSEHASH_ONLY_STUDIES: [&str; 4] = [
    // K=3 zero-issuance writer and first maturity, respectively.
    "218088d310794843f6215049ccb101ccf8344984eedb62cf585601e416926e4a",
    "87d41b14c78954ef3074c5ce70ed7a23c1666156e12908d48afb905a48aebbc6",
    // K=32 header boundary and signed settlement, respectively.
    "7ea33d8d142845095452a14160dbd86478b415d311dc708398101e0a6cb69be8",
    K32_SETTLEMENT_CHAIN,
];

/// A single chain-bound v3 PoW evaluation. Block hash (SHA-256 of the header)
/// and PoW digest (KHeavyHash of nonce-free v3 preimage + nonce) are distinct
/// commitments. Neither should be substituted for the other.
#[derive(Debug, Clone)]
pub struct V3HeaderPowEvaluation {
    pub block_hash: BlockId,
    pub pow: PowEvaluation,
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

/// Evaluate one v3 header using the exact canonical KHeavyHash implementation
/// from legacy/v2, but on the **v3** nanosecond preimage/domain. This helper
/// only evaluates the header; it does not authorize a mined/P2P block.
pub fn evaluate_v3_header_pow(
    header: &BlockHeaderV3,
    chain_id: &str,
) -> Result<V3HeaderPowEvaluation, PulseError> {
    if PULSEHASH_ONLY_STUDIES.contains(&chain_id) {
        return Err(PulseError::InvalidBlock(
            "legacy v3 proof forbidden for a dedicated PulseHash D=8 study".into(),
        ));
    }
    let preimage = v3_pow_preimage_bytes(header, chain_id)?;
    let block_hash = compute_block_hash_v3(header, chain_id)?;
    let pow = canonical_pow_engine().evaluate_pre_pow_bytes_with_nonce(
        &preimage,
        header.nonce,
        header.difficulty,
    );
    debug_assert_eq!(
        pow.accepted,
        compare_pow_hash_to_target(&pow.hash, &target_from_bits(header.difficulty))
    );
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
    use crate::pow_pulsehash_v1::{PulseHashV1Chain, PulseHashV1Template};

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
        /// This never falls back to the historical canonical engine.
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
    fn dedicated_d8_studies_reject_legacy_work_even_when_both_digests_pass() {
        let fixtures = [
            include_str!("../../../docs/fixtures/pulsehash_v1_1_atomic_d8.json"),
            include_str!("../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"),
            include_str!("../../../docs/fixtures/pulsehash_v1_1_k32_d8.json"),
            include_str!("../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"),
        ];
        assert_eq!(PULSEHASH_ONLY_STUDIES.len(), fixtures.len());
        for (index, (chain, raw)) in PULSEHASH_ONLY_STUDIES.into_iter().zip(fixtures).enumerate() {
            let fixture: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(fixture["chain"], chain);
            assert!(!PULSEHASH_ONLY_STUDIES[..index].contains(&chain));
            let mut h = header(BASE_NS);
            let seed = v3_pow_preimage_bytes(&h, chain).unwrap();
            let profile = pulsehash_cpu_study::CpuProfile::new(chain).unwrap();
            // Exercise a valid historical digest with both possible PulseHash
            // outcomes. The identity forbids the old adapter in either case.
            let mut seen = [false; 2];
            for nonce in 0..256 {
                if !canonical_pow_engine()
                    .evaluate_pre_pow_bytes_with_nonce(&seed, nonce, h.difficulty)
                    .accepted
                {
                    continue;
                }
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

    /// Independently derived full KHeavyHash round outputs from Python/stdlib
    /// Keccak-f1600, SP800-185 cSHAKE256 and xoshiro matrix arithmetic.
    /// This is DORMANT diagnostic evidence, not GHOSTDAG/monetary authorization.
    #[test]
    fn native_v3_matches_independent_kheavyhash_goldens() {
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
        let mut invalid_pow_cases = 0;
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
            assert_eq!(
                evaluated.pow.hash_hex,
                vector["stages"]["kheavyhash"].as_str().unwrap(),
                "{name}: independent KHeavyHash final digest"
            );
            assert_eq!(
                hex::encode(evaluated.pow.hash),
                vector["stages"]["kheavyhash"].as_str().unwrap(),
                "{name}: exact 32-byte PoW digest order"
            );
            let accepted = vector["expected_meets_target"].as_bool().unwrap();
            assert_eq!(evaluated.pow.accepted, accepted, "{name}: PoW outcome");
            if accepted {
                assert!(verify_v3_header_pow(&header, chain_id).is_ok(), "{name}");
            } else {
                invalid_pow_cases += 1;
                assert!(
                    verify_v3_header_pow(&header, chain_id).is_err(),
                    "{name}: header SHA identity cannot excuse bad PoW"
                );
            }
        }
        assert!(invalid_pow_cases >= 2);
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
            checked += 1;
        }
        assert!(checked >= 4);
    }

    #[test]
    fn pulsehash_selected_verifier_never_falls_back_to_old_work() {
        use super::pulsehash_cpu_study::CpuProfile;

        let profile = CpuProfile::new(CHAIN).unwrap();
        let mut candidate = header(BASE_NS);
        let mut found = false;
        for nonce in 0..4096 {
            candidate.nonce = nonce;
            let old = evaluate_v3_header_pow(&candidate, CHAIN).unwrap();
            let selected = profile
                .evaluate_header(&candidate, candidate.difficulty)
                .unwrap();
            if old.pow.accepted && !selected.accepted {
                assert!(profile
                    .verify_header(&candidate, candidate.difficulty)
                    .is_err());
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
