//! Dormant, versioned v3 block envelope.
//!
//! An ordinary `types::Block` has a Unix-**seconds** v1/v2 header. It must
//! never be cast, serialized, or reinterpreted as a nanosecond v3 block.
//! This standalone envelope is not accepted by mining, P2P, RPC, storage,
//! state replay or production startup. Validation here is necessary, but not
//! sufficient for consensus admission: PoW, parent selection, retarget,
//! contracts-disabled policy, monetary rewards and state transitions require
//! separate authoritative gates.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    errors::PulseError,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    reward_settlement_v3::validate_reward_claim_transaction_v3,
    tx::{compute_txid_v2, TRANSACTION_VERSION_V2},
    types::{compute_merkle_root, BlockId, Transaction},
};

pub(crate) const WITNESS_ROOT_V3_DOMAIN: &[u8] =
    b"PulseDAG:UNAPPROVED:native-hybrid-witness-root:v1";

/// A candidate nanosecond block, with its chain identity authenticated by
/// the v3 hash domain. No implicit conversion to or from `types::Block`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockEnvelopeV3 {
    pub chain_id: String,
    pub hash: BlockId,
    pub header: BlockHeaderV3,
    pub transactions: Vec<Transaction>,
}

fn invalid(message: impl Into<String>) -> PulseError {
    PulseError::InvalidBlock(message.into())
}

/// Stateless envelope/transaction-commitment preflight only.
///
/// This does *not* make a block acceptable on any network. In particular,
/// parent existence and authority, height, timestamp drift, PoW, transaction
/// signatures, UTXO conflicts and deterministic state replay are *not*
/// established here.
pub fn validate_block_envelope_v3(
    candidate: &BlockEnvelopeV3,
    expected_chain_id: &str,
) -> Result<(), PulseError> {
    if candidate.chain_id != expected_chain_id {
        return Err(PulseError::ChainIdMismatch);
    }

    let expected_hash = compute_block_hash_v3(&candidate.header, expected_chain_id)?;
    if candidate.hash != expected_hash {
        return Err(invalid(
            "v3 envelope hash does not match chain-bound v3 header",
        ));
    }

    // Genesis in v3.0 is strictly zero-allocation. This guard does not
    // replace verification against the frozen genesis identity/timestamp.
    if candidate.header.height == 0 && !candidate.transactions.is_empty() {
        return Err(invalid(
            "v3 zero-allocation genesis cannot contain transactions",
        ));
    }

    let mut seen_txids = BTreeSet::new();
    for tx in &candidate.transactions {
        // The currently implemented v3 monetary path retains version-2
        // transactions. Do not silently accept a v1 or speculative v3 format.
        if tx.version != TRANSACTION_VERSION_V2 {
            return Err(invalid(format!(
                "v3 envelope requires transaction protocol v2, got {}",
                tx.version
            )));
        }
        if tx.txid != compute_txid_v2(tx, expected_chain_id)? {
            return Err(invalid(
                "v3 envelope transaction has invalid chain-bound v2 txid",
            ));
        }
        if !seen_txids.insert(tx.txid.as_str()) {
            return Err(invalid("v3 envelope contains duplicate transaction IDs"));
        }
    }
    if candidate.header.merkle_root != compute_merkle_root(&candidate.transactions) {
        return Err(invalid("v3 envelope transaction Merkle root mismatch"));
    }
    Ok(())
}

/**
 * Stateless monetary-v3 body guard for a native nanosecond envelope.
 *
 * This rejects missing/invalid amountless reward claims and any additional
 * inputless transaction which could otherwise become a hidden issuance path.
 * Unlike the legacy `types::Block` staging guard, it takes a genuine
 * `BlockEnvelopeV3`, NOT a seconds-based block.
 *
 * This is an INERT prerequisite, NOT monetary consensus admission. It does
 * NOT verify PoW, ancestry, K, selected-parent, retarget, ordinary Ed25519
 * signatures, UTXO availability, fees, reward settlement, state roots or
 * contract inactivity. Neither mining nor P2P calls this function.
 */
pub fn validate_dormant_native_v3_monetary_body_preflight(
    candidate: &BlockEnvelopeV3,
    expected_chain_id: &str,
) -> Result<(), PulseError> {
    validate_block_envelope_v3(candidate, expected_chain_id)?;
    if candidate.header.height == 0 {
        // The envelope validator has already enforced zero-allocation genesis.
        return Ok(());
    }
    let claim = candidate
        .transactions
        .first()
        .ok_or_else(|| invalid("native-v3 monetary block lacks its reward claim"))?;
    validate_reward_claim_transaction_v3(claim, expected_chain_id).map_err(|error| {
        invalid(format!(
            "invalid native-v3 amountless reward claim: {error}"
        ))
    })?;
    if let Some(hidden) = candidate
        .transactions
        .iter()
        .skip(1)
        .find(|tx| tx.inputs.is_empty())
    {
        return Err(invalid(format!(
            "native-v3 block has additional inputless transaction {}",
            hidden.txid
        )));
    }
    Ok(())
}

/// Build a candidate envelope with the canonical v3 header hash and frozen
/// v2 transaction commitments. It is still unmined/unaccepted.
pub fn build_block_envelope_v3(
    chain_id: &str,
    header: BlockHeaderV3,
    transactions: Vec<Transaction>,
) -> Result<BlockEnvelopeV3, PulseError> {
    let hash = compute_block_hash_v3(&header, chain_id)?;
    let candidate = BlockEnvelopeV3 {
        chain_id: chain_id.to_owned(),
        hash,
        header,
        transactions,
    };
    validate_block_envelope_v3(&candidate, chain_id)?;
    Ok(candidate)
}

/// Explicit offline resource bounds, not frozen network parameters.
///
/// PQ-10 (#1601, #1655): hybrid authorizations (one per spend input) are bounded
/// separately from outputs, because their CPU cost is orders of magnitude higher
/// and does not depend on how inputs are spread over transactions.
#[derive(Debug, Clone, Copy)]
pub struct DormantNativeHybridBodyBudgetV3 {
    pub max_transactions: usize,
    pub max_inputs_and_outputs: usize,
    pub max_canonical_bytes: usize,
    /// Spend inputs in the body; the reward claim has none.
    pub max_hybrid_authorizations: usize,
    pub max_outputs: usize,
}

impl DormantNativeHybridBodyBudgetV3 {
    /// **Provisional working values** for a 500 ms cadence (PQ-10, #1601,
    /// 2026-12-06): a conservative benchmark starting point, not adopted network
    /// parameters. Transaction, output and byte caps include the reward claim and
    /// all record framing. Halve the authorization and byte caps for 250 ms. Not
    /// wired into any live path.
    pub const PQ10_PROVISIONAL_T0_500MS: Self = Self {
        max_transactions: 129,
        max_inputs_and_outputs: 128 + 1_024,
        max_canonical_bytes: 786_432,
        max_hybrid_authorizations: 128,
        max_outputs: 1_024,
    };
}

/// Resources charged so far to one body, in body order. Validation and block building
/// share it, so a body built within it is never refused for its size.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HybridBodyMeterV3 {
    transactions: usize,
    items: usize,
    authorizations: usize,
    outputs: usize,
    bytes: usize,
}

impl HybridBodyMeterV3 {
    /// The meter after the next record, or why it does not fit.
    pub(crate) fn charge(
        self,
        tx: &Transaction,
        budget: &DormantNativeHybridBodyBudgetV3,
    ) -> Result<Self, PulseError> {
        use crate::tx_v3_bin::{transaction_v3_bin_len, REWARD_CLAIM_V3_BIN_BYTES};

        let add = |a: usize, b: usize, cap: usize, over: &str| {
            a.checked_add(b)
                .filter(|sum| *sum <= cap)
                .ok_or_else(|| invalid(over))
        };
        let items = add(
            tx.inputs.len(),
            tx.outputs.len(),
            usize::MAX,
            "hybrid witness item count overflow",
        )?;
        // PQ-04 D8/§2.1: one dispatch by input count, never by fallback. A zero-input
        // record is the reward claim (fixed 65 bytes) and may only lead the body;
        // anything else is a D8 spend. Record sizes are fixed per tag, so the exact
        // size is charged from the counts (checked) before any allocating encoder.
        let size = || {
            if !tx.inputs.is_empty() {
                transaction_v3_bin_len(tx.inputs.len(), tx.outputs.len())
                    .ok_or_else(|| invalid("hybrid spend counts outside D8 limits"))
            } else if self.transactions == 0 {
                Ok(REWARD_CLAIM_V3_BIN_BYTES)
            } else {
                Err(invalid("hybrid reward record must lead the body"))
            }
        };
        Ok(Self {
            transactions: add(
                self.transactions,
                1,
                budget.max_transactions,
                "hybrid witness candidate budget exceeded",
            )?,
            items: add(
                self.items,
                items,
                budget.max_inputs_and_outputs,
                "hybrid witness item budget exceeded",
            )?,
            authorizations: add(
                self.authorizations,
                tx.inputs.len(),
                budget.max_hybrid_authorizations,
                "hybrid authorization budget exceeded",
            )?,
            outputs: add(
                self.outputs,
                tx.outputs.len(),
                budget.max_outputs,
                "hybrid output budget exceeded",
            )?,
            bytes: add(
                self.bytes,
                size()?,
                budget.max_canonical_bytes,
                "hybrid witness byte budget exceeded",
            )?,
        })
    }
}

/// Compute the proposed first-network witness commitment over ordered
/// D8 `bin1` wtxids (PQ-04 D8). Recompute stable transaction IDs,
/// reject repeated identities even when their signatures differ, and commit
/// witness IDs, not the unsigned txids alone. Preserve the empty-body genesis
/// root to avoid a circular dependence on genesis in its own commitment.
///
/// This is a structural, non-activating candidate. Signature verification,
/// reward/address rules, spent-output validation, finality and consensus
/// resource limits (PQ-10) are separate prerequisites.
pub fn inspect_dormant_native_hybrid_witness_root_v3(
    transactions: &[Transaction],
    binding: &crate::tx_v3::ChainBindingV3,
    budget: DormantNativeHybridBodyBudgetV3,
) -> Result<String, PulseError> {
    use crate::tx_v3::compute_txid_v3;
    use crate::tx_v3_bin::{
        encode_reward_claim_v3_bin, encode_transaction_v3_bin, reward_claim_id_from_record_v3_bin,
        wtxid_from_wire_v3_bin,
    };
    use crate::types::compute_merkle_root_from_txids;
    use sha2::{Digest, Sha256};

    if transactions.len() > budget.max_transactions
        || u32::try_from(budget.max_transactions).is_err()
        || u32::try_from(budget.max_inputs_and_outputs).is_err()
        || u32::try_from(budget.max_canonical_bytes).is_err()
        || u32::try_from(budget.max_hybrid_authorizations).is_err()
        || u32::try_from(budget.max_outputs).is_err()
    {
        return Err(invalid("hybrid witness candidate budget exceeded"));
    }
    // PQ-10: authorizations and outputs are counted separately, before any
    // decoding, allocation or signature work.
    transactions
        .iter()
        .try_fold(HybridBodyMeterV3::default(), |meter, tx| {
            meter.charge(tx, &budget)
        })?;

    let mut seen = BTreeSet::new();
    let mut witness_ids = Vec::with_capacity(transactions.len());
    for tx in transactions {
        // The stable identity is recomputed from the authenticated binding and
        // compared; a carried `txid` is never trusted.
        let (stable_id, witness_id) = if tx.inputs.is_empty() {
            let record = encode_reward_claim_v3_bin(tx)?;
            let id = reward_claim_id_from_record_v3_bin(&record, binding);
            (id.clone(), id)
        } else {
            let wire = encode_transaction_v3_bin(tx)?;
            (
                compute_txid_v3(tx, binding)?,
                wtxid_from_wire_v3_bin(&wire, binding),
            )
        };
        if tx.txid != stable_id {
            return Err(PulseError::InvalidTxid);
        }
        if !seen.insert(stable_id) {
            return Err(invalid("duplicate stable hybrid transaction identity"));
        }
        witness_ids.push(witness_id);
    }
    let inner = compute_merkle_root_from_txids(&witness_ids);
    if witness_ids.is_empty() {
        return Ok(inner);
    }
    let count =
        u64::try_from(witness_ids.len()).map_err(|_| invalid("hybrid witness count overflow"))?;
    let mut hash = Sha256::new();
    hash.update(WITNESS_ROOT_V3_DOMAIN);
    hash.update(count.to_le_bytes());
    hash.update(inner.as_bytes());
    Ok(hex::encode(hash.finalize()))
}

/// Check the chain-bound header and proposed witness commitment. No legacy
/// transaction fallback. A zero-height envelope must match the independently
/// supplied genesis hash and carry no transactions. This does not establish
/// header ancestry, PoW, reward validity, authorization or accepted membership.
pub fn validate_dormant_native_hybrid_witness_envelope_v3(
    candidate: &BlockEnvelopeV3,
    binding: &crate::tx_v3::ChainBindingV3,
    budget: DormantNativeHybridBodyBudgetV3,
) -> Result<(), PulseError> {
    if candidate.chain_id != binding.chain_id() {
        return Err(PulseError::ChainIdMismatch);
    }
    if candidate.hash != compute_block_hash_v3(&candidate.header, binding.chain_id())? {
        return Err(invalid("hybrid envelope hash mismatch"));
    }
    if candidate.header.height == 0
        && (!candidate.transactions.is_empty()
            || candidate.hash != hex::encode(binding.genesis_hash()))
    {
        return Err(invalid("hybrid envelope genesis mismatch"));
    }
    if candidate.header.height != 0 && candidate.transactions.is_empty() {
        return Err(invalid("empty non-genesis hybrid envelope"));
    }
    let root =
        inspect_dormant_native_hybrid_witness_root_v3(&candidate.transactions, binding, budget)?;
    if root != candidate.header.merkle_root {
        return Err(invalid("hybrid envelope witness root mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        header_v2::compute_block_hash_v2,
        protocol::{BLOCK_HEADER_VERSION_V2, BLOCK_HEADER_VERSION_V3},
        types::{Block, BlockHeader},
    };

    const CHAIN: &str = "pulsedag-v3-envelope-candidate";
    const TS_NS: u64 = 1_800_000_000_500_000_000;

    fn header(height: u64, transactions: &[Transaction]) -> BlockHeaderV3 {
        BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents: if height == 0 {
                vec![]
            } else {
                vec!["11".repeat(32)]
            },
            timestamp_ns: TS_NS,
            difficulty: 0x207f_ffff,
            nonce: 42,
            merkle_root: compute_merkle_root(transactions),
            state_root: "33".repeat(32),
            blue_score: height,
            height,
        }
    }

    fn transaction(nonce: u64) -> Transaction {
        let mut tx = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V2,
            inputs: vec![],
            outputs: vec![],
            fee: 0,
            nonce,
        };
        tx.txid = compute_txid_v2(&tx, CHAIN).unwrap();
        tx
    }

    #[test]
    fn hybrid_witness_root_binds_signatures_and_rejects_duplicate_stable_ids() {
        use crate::{
            encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
            tx_v3::{compute_txid_v3, compute_wtxid_v3, ChainBindingV3, TRANSACTION_VERSION_V3},
            types::{OutPoint, TxInput, TxOutput},
        };

        // Structural fixture only: these are intentionally not valid signatures.
        // Real hybrid signature verification is a separate admission prerequisite.
        let binding = ChainBindingV3::new(CHAIN, [0x11; 32]).unwrap();
        let budget = DormantNativeHybridBodyBudgetV3 {
            max_transactions: 3,
            max_inputs_and_outputs: 6,
            max_canonical_bytes: 64 * 1024,
            max_hybrid_authorizations: 6,
            max_outputs: 6,
        };
        let mut tx = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "22".repeat(32),
                    index: 0,
                },
                public_key: encode_hybrid_public_key_v1(&[0x11; 32], &[0x22; 1952]).unwrap(),
                signature: encode_hybrid_signature_v1(&[0x33; 64], &[0x44; 3309]).unwrap(),
            }],
            outputs: vec![TxOutput {
                // D8 encodes only canonical `pulseq1` outputs.
                address: crate::pqc::pq_address_from_commitment_v1(&[0x66; 32]),
                amount: 42,
            }],
            fee: 1,
            nonce: 7,
        };
        tx.txid = compute_txid_v3(&tx, &binding).unwrap();
        let root = inspect_dormant_native_hybrid_witness_root_v3(
            std::slice::from_ref(&tx),
            &binding,
            budget,
        )
        .unwrap();
        let wtxid = compute_wtxid_v3(&tx, &binding).unwrap();
        let mut other = tx.clone();
        other.inputs[0].signature = encode_hybrid_signature_v1(&[0x33; 64], &[0x55; 3309]).unwrap();
        assert_eq!(compute_txid_v3(&other, &binding).unwrap(), tx.txid);
        assert_ne!(compute_wtxid_v3(&other, &binding).unwrap(), wtxid);
        assert_ne!(
            inspect_dormant_native_hybrid_witness_root_v3(
                std::slice::from_ref(&other),
                &binding,
                budget,
            )
            .unwrap(),
            root
        );
        let mut block = BlockEnvelopeV3 {
            chain_id: CHAIN.to_owned(),
            hash: String::new(),
            header: header(1, std::slice::from_ref(&tx)),
            transactions: vec![tx.clone()],
        };
        block.header.merkle_root = root;
        block.hash = compute_block_hash_v3(&block.header, CHAIN).unwrap();
        validate_dormant_native_hybrid_witness_envelope_v3(&block, &binding, budget).unwrap();
        assert!(validate_block_envelope_v3(&block, CHAIN).is_err());
        block.transactions[0] = other.clone();
        assert!(
            validate_dormant_native_hybrid_witness_envelope_v3(&block, &binding, budget).is_err()
        );
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[tx.clone(), other.clone()],
            &binding,
            budget,
        )
        .is_err());
        other.nonce += 1;
        other.txid = compute_txid_v3(&other, &binding).unwrap();
        assert_ne!(
            inspect_dormant_native_hybrid_witness_root_v3(
                &[tx.clone(), other.clone()],
                &binding,
                budget,
            )
            .unwrap(),
            inspect_dormant_native_hybrid_witness_root_v3(&[other, tx.clone()], &binding, budget)
                .unwrap()
        );
        let reset = ChainBindingV3::new(CHAIN, [0x77; 32]).unwrap();
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            std::slice::from_ref(&tx),
            &reset,
            budget,
        )
        .is_err());
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            std::slice::from_ref(&tx),
            &binding,
            DormantNativeHybridBodyBudgetV3 {
                max_canonical_bytes: 1024,
                ..budget
            },
        )
        .is_err());
        tx.version = TRANSACTION_VERSION_V2;
        assert!(inspect_dormant_native_hybrid_witness_root_v3(&[tx], &binding, budget).is_err());

        let mut genesis = BlockEnvelopeV3 {
            chain_id: CHAIN.to_owned(),
            hash: String::new(),
            header: header(0, &[]),
            transactions: vec![],
        };
        genesis.hash = compute_block_hash_v3(&genesis.header, CHAIN).unwrap();
        let pinned = ChainBindingV3::new(
            CHAIN,
            hex::decode(&genesis.hash).unwrap().try_into().unwrap(),
        )
        .unwrap();
        validate_dormant_native_hybrid_witness_envelope_v3(&genesis, &pinned, budget).unwrap();
        assert!(
            validate_dormant_native_hybrid_witness_envelope_v3(&genesis, &binding, budget).is_err()
        );
    }

    #[test]
    fn v3_envelope_roundtrip_commits_chain_and_nanosecond_header() {
        let txs = vec![transaction(1), transaction(2)];
        let block = build_block_envelope_v3(CHAIN, header(1, &txs), txs).unwrap();
        assert_eq!(block.header.timestamp_ns, TS_NS);
        validate_block_envelope_v3(&block, CHAIN).unwrap();

        let encoded = serde_json::to_vec(&block).unwrap();
        let decoded: BlockEnvelopeV3 = serde_json::from_slice(&encoded).unwrap();
        validate_block_envelope_v3(&decoded, CHAIN).unwrap();
        assert_eq!(decoded.hash, block.hash);

        // Old v2 envelope has `timestamp` in seconds and cannot be
        // deserialized as a v3 envelope.
        let v2 = Block {
            hash: compute_block_hash_v2(
                &BlockHeader {
                    version: BLOCK_HEADER_VERSION_V2,
                    parents: block.header.parents.clone(),
                    timestamp: TS_NS / 1_000_000_000,
                    difficulty: block.header.difficulty,
                    nonce: block.header.nonce,
                    merkle_root: block.header.merkle_root.clone(),
                    state_root: block.header.state_root.clone(),
                    blue_score: block.header.blue_score,
                    height: block.header.height,
                },
                CHAIN,
            )
            .unwrap(),
            header: BlockHeader {
                version: BLOCK_HEADER_VERSION_V2,
                parents: block.header.parents,
                timestamp: TS_NS / 1_000_000_000,
                difficulty: block.header.difficulty,
                nonce: block.header.nonce,
                merkle_root: block.header.merkle_root,
                state_root: block.header.state_root,
                blue_score: block.header.blue_score,
                height: block.header.height,
            },
            transactions: vec![],
        };
        assert!(
            serde_json::from_value::<BlockEnvelopeV3>(serde_json::to_value(v2).unwrap()).is_err()
        );
        assert!(serde_json::from_value::<Block>(serde_json::to_value(decoded).unwrap()).is_err());
    }

    #[test]
    fn envelope_deserialization_rejects_mixed_seconds_and_future_header_fields() {
        let envelope = build_block_envelope_v3(CHAIN, header(1, &[]), vec![]).unwrap();
        let canonical = serde_json::to_value(&envelope).unwrap();
        let decoded: BlockEnvelopeV3 = serde_json::from_value(canonical.clone()).unwrap();
        validate_block_envelope_v3(&decoded, CHAIN).unwrap();
        assert_eq!(decoded.hash, envelope.hash);

        // BlockEnvelopeV3 must not silently accept legacy timestamp fields
        // in its nested BlockHeaderV3 through generic JSON deserialization.
        let mut mixed = canonical.clone();
        mixed["header"]["timestamp"] = serde_json::json!(TS_NS / 1_000_000_000);
        assert!(serde_json::from_value::<BlockEnvelopeV3>(mixed).is_err());

        let mut future = canonical;
        future["header"]["future_consensus_field"] = serde_json::json!(true);
        assert!(serde_json::from_value::<BlockEnvelopeV3>(future).is_err());
    }

    #[test]
    fn wrong_chain_forged_hash_and_tampered_merkle_fail() {
        let txs = vec![transaction(7)];
        let mut block = build_block_envelope_v3(CHAIN, header(1, &txs), txs).unwrap();
        assert!(matches!(
            validate_block_envelope_v3(&block, "another-network"),
            Err(PulseError::ChainIdMismatch)
        ));
        block.hash = "aa".repeat(32);
        assert!(validate_block_envelope_v3(&block, CHAIN).is_err());
        block.hash = compute_block_hash_v3(&block.header, CHAIN).unwrap();
        block.header.merkle_root = "22".repeat(32);
        block.hash = compute_block_hash_v3(&block.header, CHAIN).unwrap();
        assert!(validate_block_envelope_v3(&block, CHAIN).is_err());
    }

    #[test]
    fn duplicate_txid_wrong_txid_and_legacy_tx_protocol_fail() {
        let tx = transaction(9);
        let mut txs = vec![tx.clone(), tx];
        let mut block = BlockEnvelopeV3 {
            chain_id: CHAIN.to_owned(),
            hash: String::new(),
            header: header(1, &txs),
            transactions: txs.clone(),
        };
        block.hash = compute_block_hash_v3(&block.header, CHAIN).unwrap();
        assert!(validate_block_envelope_v3(&block, CHAIN).is_err());

        txs.pop();
        txs[0].txid = "00".repeat(32);
        block.transactions = txs.clone();
        block.header = header(1, &txs);
        block.hash = compute_block_hash_v3(&block.header, CHAIN).unwrap();
        assert!(validate_block_envelope_v3(&block, CHAIN).is_err());

        txs[0].version = 1;
        block.transactions = txs.clone();
        block.header = header(1, &txs);
        block.hash = compute_block_hash_v3(&block.header, CHAIN).unwrap();
        assert!(validate_block_envelope_v3(&block, CHAIN).is_err());
    }

    #[test]
    fn dormant_native_monetary_body_preflight_refuses_missing_or_hidden_issuance() {
        use crate::reward_settlement_v3::build_reward_claim_transaction_v3;

        let claim = build_reward_claim_transaction_v3("pulse1native-miner", 10, CHAIN).unwrap();
        let body = |transactions: Vec<Transaction>| {
            build_block_envelope_v3(CHAIN, header(1, &transactions), transactions).unwrap()
        };
        let valid = body(vec![claim.clone()]);
        validate_dormant_native_v3_monetary_body_preflight(&valid, CHAIN).unwrap();
        assert!(
            validate_dormant_native_v3_monetary_body_preflight(&valid, "foreign-chain").is_err()
        );

        let missing_claim = body(vec![]);
        let error = validate_dormant_native_v3_monetary_body_preflight(&missing_claim, CHAIN)
            .unwrap_err()
            .to_string();
        assert!(error.contains("lacks its reward claim"), "{error}");

        let double_claim = body(vec![
            claim.clone(),
            build_reward_claim_transaction_v3("pulse1hidden-miner", 11, CHAIN).unwrap(),
        ]);
        let error = validate_dormant_native_v3_monetary_body_preflight(&double_claim, CHAIN)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("additional inputless transaction"),
            "{error}"
        );

        let mut minted = claim.clone();
        minted.outputs[0].amount = 999;
        minted.txid = compute_txid_v2(&minted, CHAIN).unwrap();
        let invalid_coinbase = body(vec![minted]);
        let error = validate_dormant_native_v3_monetary_body_preflight(&invalid_coinbase, CHAIN)
            .unwrap_err()
            .to_string();
        assert!(error.contains("reward claim"), "{error}");

        // A different inputless shape is not a legitimate ordinary spend.
        let hidden_no_input = body(vec![claim.clone(), transaction(121)]);
        assert!(
            validate_dormant_native_v3_monetary_body_preflight(&hidden_no_input, CHAIN)
                .unwrap_err()
                .to_string()
                .contains("additional inputless transaction")
        );

        // Explicitly independent of PoW or finality: genesis can be empty,
        // but no positive-height block can skip its amountless reward claim.
        let genesis = build_block_envelope_v3(CHAIN, header(0, &[]), vec![]).unwrap();
        validate_dormant_native_v3_monetary_body_preflight(&genesis, CHAIN).unwrap();
    }

    #[test]
    fn dormant_native_monetary_body_preflight_is_not_signed_utxo_admission() {
        use crate::{
            reward_settlement_v3::build_reward_claim_transaction_v3,
            types::{OutPoint, TxInput, TxOutput},
        };

        let claim = build_reward_claim_transaction_v3("pulse1native-miner", 12, CHAIN).unwrap();
        // Intentionally invalid signature and nonexistent UTXO: the stateless
        // shape/issuance preflight CANNOT authenticate this spend. A separate
        // native-v3 monetary replay MUST reject it before any live admission.
        let mut unverified = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V2,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "ff".repeat(32),
                    index: 0,
                },
                public_key: "aa".repeat(32),
                signature: "bb".repeat(64),
            }],
            outputs: vec![TxOutput {
                address: "pulse1unverified".into(),
                amount: 1,
            }],
            fee: 0,
            nonce: 21,
        };
        unverified.txid = compute_txid_v2(&unverified, CHAIN).unwrap();
        let transactions = vec![claim, unverified];
        let envelope =
            build_block_envelope_v3(CHAIN, header(1, &transactions), transactions).unwrap();
        validate_dormant_native_v3_monetary_body_preflight(&envelope, CHAIN).unwrap();
        assert_eq!(envelope.transactions.len(), 2);

        // Malformed commitment must fail even if the reward claim is valid.
        let mut bad_merkle = envelope;
        bad_merkle.header.merkle_root = "00".repeat(32);
        bad_merkle.hash = compute_block_hash_v3(&bad_merkle.header, CHAIN).unwrap();
        assert!(validate_dormant_native_v3_monetary_body_preflight(&bad_merkle, CHAIN).is_err());
    }

    #[test]
    fn only_empty_zero_allocation_genesis_is_structurally_allowed() {
        let genesis = build_block_envelope_v3(CHAIN, header(0, &[]), vec![]).unwrap();
        assert!(genesis.header.parents.is_empty());
        assert!(genesis.transactions.is_empty());

        let txs = vec![transaction(1)];
        let envelope = BlockEnvelopeV3 {
            chain_id: CHAIN.to_owned(),
            hash: compute_block_hash_v3(&header(0, &txs), CHAIN).unwrap(),
            header: header(0, &txs),
            transactions: txs,
        };
        assert!(validate_block_envelope_v3(&envelope, CHAIN).is_err());
    }

    #[test]
    fn hybrid_witness_root_dispatches_leading_reward_record_once() {
        use crate::{
            encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
            tx_v3::{compute_txid_v3, ChainBindingV3, TRANSACTION_VERSION_V3},
            tx_v3_bin::compute_reward_claim_id_v3_bin,
            types::{OutPoint, TxInput, TxOutput},
        };
        let binding = ChainBindingV3::new(CHAIN, [0x11; 32]).unwrap();
        let budget = DormantNativeHybridBodyBudgetV3 {
            max_transactions: 3,
            max_inputs_and_outputs: 6,
            max_canonical_bytes: 64 * 1024,
            max_hybrid_authorizations: 6,
            max_outputs: 6,
        };
        let beneficiary = crate::pqc::pq_address_from_commitment_v1(&[0x66; 32]);
        // Built by hand: the reward builders stay referenced only from their own
        // module (CI containment guard).
        let mut claim = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: Vec::new(),
            outputs: vec![TxOutput {
                address: beneficiary.clone(),
                amount: 0,
            }],
            fee: 0,
            nonce: 1,
        };
        claim.txid = compute_reward_claim_id_v3_bin(&claim, &binding).unwrap();
        let mut spend = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: "22".repeat(32),
                    index: 0,
                },
                public_key: encode_hybrid_public_key_v1(&[0x11; 32], &[0x22; 1952]).unwrap(),
                signature: encode_hybrid_signature_v1(&[0x33; 64], &[0x44; 3309]).unwrap(),
            }],
            outputs: vec![TxOutput {
                address: beneficiary.clone(),
                amount: 42,
            }],
            fee: 1,
            nonce: 7,
        };
        spend.txid = compute_txid_v3(&spend, &binding).unwrap();

        // Reward witness id = reward id, distinct from any spend domain.
        let root = inspect_dormant_native_hybrid_witness_root_v3(
            &[claim.clone(), spend.clone()],
            &binding,
            budget,
        )
        .unwrap();
        assert_eq!(
            claim.txid,
            compute_reward_claim_id_v3_bin(&claim, &binding).unwrap()
        );
        // A reward record anywhere but first is rejected before encoding.
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[spend.clone(), claim.clone()],
            &binding,
            budget,
        )
        .is_err());
        // A carried identity is never trusted.
        let mut forged = claim.clone();
        forged.txid = spend.txid.clone();
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[forged, spend.clone()],
            &binding,
            budget,
        )
        .is_err());
        // Nonzero reward amount has no reward encoding and is not retried as a spend.
        let mut paid = claim.clone();
        paid.outputs[0].amount = 1;
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[paid, spend.clone()],
            &binding,
            budget,
        )
        .is_err());
        // Another genesis changes the reward identity, so the body no longer matches.
        let reset = ChainBindingV3::new(CHAIN, [0x77; 32]).unwrap();
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[claim.clone(), spend.clone()],
            &reset,
            budget,
        )
        .is_err());
        assert_ne!(
            root,
            inspect_dormant_native_hybrid_witness_root_v3(
                std::slice::from_ref(&spend),
                &binding,
                budget
            )
            .unwrap()
        );
    }

    /// PQ-04 §2.1 item 4: freezes the witness-root framing. Values come from an
    /// independent Python stdlib re-computation from the framing and record layouts
    /// (not from this code). Same author as the D8 golden, so this pins the bytes but
    /// is not third-party evidence. The script reproduces the D8 spend golden
    /// (`tx_v3_bin::golden_d8_vector`) and the independent reward golden.
    ///
    /// Frozen framing:
    /// - leaf = SHA-256(`PulseDAG:merkle-leaf:v1` || 32-byte witness id);
    /// - node = SHA-256(`PulseDAG:merkle-node:v1` || left || right), odd last node paired
    ///   with itself;
    /// - root = SHA-256(`PulseDAG:UNAPPROVED:native-hybrid-witness-root:v1` ||
    ///   u64 LE count || 64 ASCII hex bytes of the inner root);
    /// - empty body = SHA-256(`PulseDAG:merkle-empty:v1`) with no outer framing;
    /// - leaves: spend = D8 wtxid, reward = 65-byte record id (also its stable id).
    ///
    /// Structural fixture only: signatures are placeholders and nothing here
    /// authorizes a transaction or grants consensus authority.
    #[test]
    fn hybrid_witness_root_matches_independent_golden() {
        use crate::{
            encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
            pqc::pq_address_from_commitment_v1,
            tx_v3::{compute_txid_v3, ChainBindingV3, TRANSACTION_VERSION_V3},
            tx_v3_bin::{compute_reward_claim_id_v3_bin, compute_wtxid_v3_bin},
            types::{OutPoint, TxInput, TxOutput},
        };

        let spend = |nonce: u64, binding: &ChainBindingV3| {
            let mut tx = Transaction {
                txid: String::new(),
                version: TRANSACTION_VERSION_V3,
                inputs: vec![TxInput {
                    previous_output: OutPoint {
                        txid: "11".repeat(32),
                        index: 2,
                    },
                    public_key: encode_hybrid_public_key_v1(&[0x20; 32], &[0x21; 1952]).unwrap(),
                    signature: encode_hybrid_signature_v1(&[0x22; 64], &[0x23; 3309]).unwrap(),
                }],
                outputs: vec![
                    TxOutput {
                        address: pq_address_from_commitment_v1(&[0x44; 32]),
                        amount: 42,
                    },
                    TxOutput {
                        address: pq_address_from_commitment_v1(&[0x55; 32]),
                        amount: 7,
                    },
                ],
                fee: 3,
                nonce,
            };
            tx.txid = compute_txid_v3(&tx, binding).unwrap();
            tx
        };
        // Built by hand: reward builders stay inside their module (containment guard).
        let reward = |binding: &ChainBindingV3| {
            let mut tx = Transaction {
                txid: String::new(),
                version: TRANSACTION_VERSION_V3,
                inputs: Vec::new(),
                outputs: vec![TxOutput {
                    address: pq_address_from_commitment_v1(&[0x44; 32]),
                    amount: 0,
                }],
                fee: 0,
                nonce: 9,
            };
            tx.txid = compute_reward_claim_id_v3_bin(&tx, binding).unwrap();
            tx
        };
        let budget = DormantNativeHybridBodyBudgetV3 {
            max_transactions: 4,
            max_inputs_and_outputs: 16,
            max_canonical_bytes: 64 * 1024,
            max_hybrid_authorizations: 16,
            max_outputs: 16,
        };
        let binding = ChainBindingV3::new("pulsedag-testnet-v3", [0xab; 32]).unwrap();
        let root = |body: &[Transaction], binding: &ChainBindingV3| {
            inspect_dormant_native_hybrid_witness_root_v3(body, binding, budget).unwrap()
        };
        let (s, s2, r) = (spend(9, &binding), spend(10, &binding), reward(&binding));

        // Leaf inputs agree with the independent script.
        assert_eq!(
            s.txid,
            "b6d3e2cebb7218a6568eeed4d5130497e77b987daf38556d2350e84345c93bdd"
        );
        assert_eq!(
            compute_wtxid_v3_bin(&s, &binding).unwrap(),
            "c2ae95db157ca90071b799015440d7b72c7acb8373d70fb37556b4c303692513"
        );
        assert_eq!(
            compute_wtxid_v3_bin(&s2, &binding).unwrap(),
            "13cac2407477b6a0a0aa59a97c0cb31c5ee4380cd7251f56c84d5c0642e1d6e2"
        );
        assert_eq!(
            r.txid,
            "f2d255b44d14c93e10aa0cb56a610b95c43601c6656acb16bbb7beb37627e07a"
        );

        assert_eq!(
            root(&[], &binding),
            "45ccf13a3c2275dfd95531e5b4d72eb064cb75c0d25d7cdb98330281ebdaeb14"
        );
        assert_eq!(
            root(std::slice::from_ref(&s), &binding),
            "19b8a5bdbcc0e7f43acab9324a6172fc19dbaee8766a447dbfd102fd3cde858a"
        );
        assert_eq!(
            root(&[r.clone(), s.clone()], &binding),
            "89bb2dabad5fe2994eef477a6a7443bd2e277b68c699db339574304ff8d5b805"
        );
        // Odd count: exercises self-pairing of the last node.
        assert_eq!(
            root(&[r.clone(), s.clone(), s2.clone()], &binding),
            "0304f5386daf1578877e7cddef2346ca13e664ea8266131761345d10ff921860"
        );
        // Order is committed: swapping the two spends changes the root.
        assert_eq!(
            root(&[r.clone(), s2.clone(), s.clone()], &binding),
            "2197b6aa450d60b53e8c196ec1c5ffa66275bde171b592251853e39040816098"
        );
        // Duplicated last leaf: the inner Merkle root cannot tell [r,s,t] from
        // [r,s,t,t]; the outer u64 count does, and the duplicate stable id is
        // rejected before any root is produced. Values cross-checked by both
        // independent Python encoders (#1644).
        let ids = [
            r.txid.clone(),
            compute_wtxid_v3_bin(&s, &binding).unwrap(),
            compute_wtxid_v3_bin(&s2, &binding).unwrap(),
        ];
        let mut duplicated = ids.to_vec();
        duplicated.push(ids[2].clone());
        let inner = crate::types::compute_merkle_root_from_txids(&ids);
        assert_eq!(
            inner,
            crate::types::compute_merkle_root_from_txids(&duplicated)
        );
        let outer = |count: u64, inner: &str| {
            use sha2::{Digest, Sha256};
            let mut hash = Sha256::new();
            hash.update(b"PulseDAG:UNAPPROVED:native-hybrid-witness-root:v1");
            hash.update(count.to_le_bytes());
            hash.update(inner.as_bytes());
            hex::encode(hash.finalize())
        };
        assert_eq!(
            outer(3, &inner),
            "0304f5386daf1578877e7cddef2346ca13e664ea8266131761345d10ff921860"
        );
        assert_eq!(
            outer(4, &inner),
            "fdeb3fc06b92e3e9faa286dbc042c57d2af5c9d8da69451fddfb8264b7e81b03"
        );
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[r, s, s2.clone(), s2],
            &binding,
            budget
        )
        .is_err());
        // Same body shape under another genesis: every leaf and the root change.
        let other = ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; 32]).unwrap();
        assert_eq!(
            root(&[reward(&other), spend(9, &other)], &other),
            "d3b2c0d2b7204365042b40af2835e4e0321c5ea8f85c642a75825c5530aaf768"
        );
    }

    /// PQ-10: authorization and output caps are separate from the item cap and
    /// are enforced from counts alone, before decoding or any signature work
    /// (garbage envelopes never reach the decoder when a cap is exceeded).
    #[test]
    fn hybrid_witness_budget_bounds_authorizations_and_outputs_before_decoding() {
        use crate::{
            pqc::pq_address_from_commitment_v1,
            tx_v3::{ChainBindingV3, TRANSACTION_VERSION_V3},
            tx_v3_bin::{transaction_v3_bin_len, REWARD_CLAIM_V3_BIN_BYTES},
            types::{OutPoint, TxInput, TxOutput},
        };
        let binding = ChainBindingV3::new(CHAIN, [0x11; 32]).unwrap();
        let garbage_spend = |inputs: usize, outputs: usize| Transaction {
            txid: "00".repeat(32),
            version: TRANSACTION_VERSION_V3,
            inputs: (0..inputs)
                .map(|i| TxInput {
                    previous_output: OutPoint {
                        txid: format!("{:064x}", i + 1),
                        index: 0,
                    },
                    public_key: "not-an-envelope".into(),
                    signature: "not-a-signature".into(),
                })
                .collect(),
            outputs: (0..outputs)
                .map(|_| TxOutput {
                    address: pq_address_from_commitment_v1(&[0x66; 32]),
                    amount: 1,
                })
                .collect(),
            fee: 0,
            nonce: 0,
        };
        let budget = DormantNativeHybridBodyBudgetV3 {
            max_transactions: 8,
            max_inputs_and_outputs: 1_000,
            max_canonical_bytes: 4 * 1024 * 1024,
            max_hybrid_authorizations: 3,
            max_outputs: 4,
        };
        let message = |body: &[Transaction]| match inspect_dormant_native_hybrid_witness_root_v3(
            body, &binding, budget,
        ) {
            Err(PulseError::InvalidBlock(message)) => message,
            other => panic!("expected a budget rejection, got {other:?}"),
        };
        // Four authorizations spread over two transactions: rejected by count.
        assert!(message(&[garbage_spend(2, 1), garbage_spend(2, 1)])
            .contains("hybrid authorization budget exceeded"));
        // Five outputs: rejected by count, with few authorizations.
        assert!(message(&[garbage_spend(1, 3), garbage_spend(1, 2)])
            .contains("hybrid output budget exceeded"));
        // The reward claim's output counts toward the output cap: one reward output
        // plus four spend outputs exceed a cap of four.
        let reward = Transaction {
            txid: "00".repeat(32),
            version: TRANSACTION_VERSION_V3,
            inputs: Vec::new(),
            outputs: vec![TxOutput {
                address: pq_address_from_commitment_v1(&[0x66; 32]),
                amount: 0,
            }],
            fee: 0,
            nonce: 1,
        };
        assert!(message(&[reward.clone(), garbage_spend(1, 4)])
            .contains("hybrid output budget exceeded"));
        // And the reward record counts toward the transaction cap.
        let one_tx = DormantNativeHybridBodyBudgetV3 {
            max_transactions: 1,
            ..budget
        };
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[reward, garbage_spend(1, 1)],
            &binding,
            one_tx
        )
        .is_err());
        // Within both caps the same garbage reaches the decoder and fails there.
        assert!(inspect_dormant_native_hybrid_witness_root_v3(
            &[garbage_spend(1, 1), garbage_spend(2, 3)],
            &binding,
            budget
        )
        .is_err());

        // Provisional T0 values: a full 128-authorization body (2 x 64 inputs,
        // one output each, plus the reward record) fits the byte cap; one more
        // authorization does not fit the authorization cap.
        let t0 = DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
        assert_eq!(t0.max_hybrid_authorizations, 128);
        assert_eq!(t0.max_canonical_bytes, 786_432);
        assert_eq!(t0.max_outputs, 1_024);
        assert_eq!(t0.max_transactions, 129);
        let full = 2 * transaction_v3_bin_len(64, 1).unwrap() + REWARD_CLAIM_V3_BIN_BYTES;
        assert!(full <= t0.max_canonical_bytes, "{full}");
        let over = [
            garbage_spend(64, 1),
            garbage_spend(64, 1),
            garbage_spend(1, 1),
        ];
        match inspect_dormant_native_hybrid_witness_root_v3(&over, &binding, t0) {
            Err(PulseError::InvalidBlock(message)) => {
                assert!(
                    message.contains("hybrid authorization budget exceeded"),
                    "{message}"
                )
            }
            other => panic!("expected authorization budget rejection, got {other:?}"),
        }
    }
}
