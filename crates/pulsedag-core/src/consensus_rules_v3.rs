//! One readable record of every native v3 rule that can make a block valid for one node
//! and invalid for another. See `docs/CONSENSUS_RULES_RECORD_V3.md`.
//!
//! Each value is read from the constant that the code applies. A changed rule therefore
//! changes the record, and a network identity that commits to its digest. Behavior without
//! a constant of its own has a name with a revision, which a change must increase by hand.
//!
//! CANDIDATE: no identity commits to this record yet, and several values are provisional.

use std::fmt::Write;

use sha2::{Digest, Sha256};

use crate::{
    block_envelope_v3::{DormantNativeHybridBodyBudgetV3, WITNESS_ROOT_V3_DOMAIN},
    ghostdag_index_v3::{
        FINALITY_DEPTH_V3, GHOSTDAG_K_V3, MAX_DIRECT_PARENTS_V3, MERGE_DEPTH_V3,
        PROVISIONAL_MAX_MERGE_SET_V3,
    },
    header_v3::BLOCK_HEADER_V3_DOMAIN,
    monetary_v3::{
        monetary_cadence_fingerprint_v3, monetary_policy_fingerprint_v3, COINBASE_MATURITY_NS,
        PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3, PRODUCTION_CADENCE_V3,
    },
    pow_pulsehash_v1::PULSEHASH_V1_NAME,
    pqc::{PQ_ADDRESS_DOMAIN_V1, PQ_ADDRESS_HRP_V1, PQ_ADDRESS_VERSION_V1},
    protocol::BLOCK_HEADER_VERSION_V3,
    retarget::{CONSENSUS_MIN_TARGET_BITS, CONSENSUS_POW_LIMIT_BITS},
    retarget_v3::{
        DEADBAND_BPS, MAX_WORK_MULTIPLIER_BPS, MIN_WORK_MULTIPLIER_BPS,
        PRODUCTION_V3_RETARGET_WINDOW, PULSEHASH_DAMPING_DIVISOR,
    },
    reward_settlement_v3::REWARD_SETTLEMENT_OUTPOINT_DOMAIN_V3,
    state_tree_v3::{KEY_DOMAIN, LEAF_DOMAIN, NODE_DOMAIN, ROOT_DOMAIN},
    tx_v3::TRANSACTION_VERSION_V3,
    tx_v3_bin::{
        ADDRESS_KIND_PULSEQ_V0, AUTH_SUITE_HYBRID_ED25519_ML_DSA_65_V1, MAX_INPUTS_V3_BIN,
        MAX_OUTPUTS_V3_BIN, REWARD_CLAIM_V3_BIN_DOMAIN, TX_SIGNATURE_V3_DOMAIN, TX_V3_BIN_DOMAIN,
        UNSIGNED_TX_V3_BIN_DOMAIN,
    },
    types::{MERKLE_EMPTY_DOMAIN, MERKLE_LEAF_DOMAIN, MERKLE_NODE_DOMAIN},
};

const PROOF_SPEC: &str = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
const WORK_RULES: &str =
    include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt");

/// The canonical bytes: ASCII lines `name=value` in this order, each with a line feed.
pub fn consensus_rules_record_v3() -> String {
    let budget = DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;
    let digest = |text: &str| hex::encode(Sha256::digest(text.replace("\r\n", "\n")));
    let cadence = monetary_cadence_fingerprint_v3(&PRODUCTION_CADENCE_V3)
        .unwrap_or_else(|error| unreachable!("constant cadence: {error}"));
    let maturity = COINBASE_MATURITY_NS / u128::from(PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3);

    let mut record = String::from("PulseDAG:consensus-rules:v3-candidate-1\n");
    let mut line = |name: &str, value: &dyn std::fmt::Display| {
        // Writing to a string cannot fail.
        let _ = writeln!(record, "{name}={value}");
    };
    let text = |bytes: &'static [u8]| String::from_utf8_lossy(bytes);

    // Header and proof.
    line("header_version", &BLOCK_HEADER_VERSION_V3);
    line("header_domain", &text(BLOCK_HEADER_V3_DOMAIN));
    line("proof", &PULSEHASH_V1_NAME);
    line("proof_spec_sha256", &digest(PROOF_SPEC));
    line("work_rules_sha256", &digest(WORK_RULES));
    line("blue_work", &"floor-q64-512bit-v1");
    line("min_target_bits", &CONSENSUS_MIN_TARGET_BITS);
    line("proof_limit_bits", &CONSENSUS_POW_LIMIT_BITS);
    let interval = PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3;
    line("target_interval_ns", &interval);
    line("retarget_window", &PRODUCTION_V3_RETARGET_WINDOW);
    line("retarget_divisor", &PULSEHASH_DAMPING_DIVISOR);
    line("retarget_deadband_bps", &DEADBAND_BPS);
    line("retarget_min_multiplier_bps", &MIN_WORK_MULTIPLIER_BPS);
    line("retarget_max_multiplier_bps", &MAX_WORK_MULTIPLIER_BPS);

    // Graph.
    line("ghostdag_k", &GHOSTDAG_K_V3);
    line("max_direct_parents", &MAX_DIRECT_PARENTS_V3);
    line("max_merge_set", &PROVISIONAL_MAX_MERGE_SET_V3);
    line("merge_depth", &MERGE_DEPTH_V3);
    line("finality_depth", &FINALITY_DEPTH_V3);
    line("finality", &"selected-chain-through-own-point-v1");
    line("parents", &"ascending-distinct-antichain-v1");
    line("time", &"after-every-direct-parent-v1");

    // Bodies.
    line("max_body_transactions", &budget.max_transactions);
    line("max_body_inputs_outputs", &budget.max_inputs_and_outputs);
    line("max_body_bytes", &budget.max_canonical_bytes);
    line("max_body_authorizations", &budget.max_hybrid_authorizations);
    line("max_body_outputs", &budget.max_outputs);
    line("body_root", &"sha256-merkle-of-witness-ids-with-count-v1");
    line("body_root_domain", &text(WITNESS_ROOT_V3_DOMAIN));
    line("merkle_empty_domain", &text(MERKLE_EMPTY_DOMAIN));
    line("merkle_leaf_domain", &text(MERKLE_LEAF_DOMAIN));
    line("merkle_node_domain", &text(MERKLE_NODE_DOMAIN));

    // Transactions and authorization.
    line("transaction_version", &TRANSACTION_VERSION_V3);
    line("transaction_domain", &text(TX_V3_BIN_DOMAIN));
    line(
        "unsigned_transaction_domain",
        &text(UNSIGNED_TX_V3_BIN_DOMAIN),
    );
    line("max_inputs", &MAX_INPUTS_V3_BIN);
    line("max_outputs", &MAX_OUTPUTS_V3_BIN);
    line(
        "authorization_suite",
        &AUTH_SUITE_HYBRID_ED25519_ML_DSA_65_V1,
    );
    line("authorization", &"ed25519-strict-and-ml-dsa-65-v1");
    line("signature_domain", &text(TX_SIGNATURE_V3_DOMAIN));
    line("address_kind", &ADDRESS_KIND_PULSEQ_V0);
    line("address", &"sha3-256-of-framed-hybrid-key-bech32m-v1");
    line("address_domain", &text(PQ_ADDRESS_DOMAIN_V1));
    line("address_prefix", &PQ_ADDRESS_HRP_V1);
    line("address_version", &PQ_ADDRESS_VERSION_V1);

    // Settlement: GD-08 rules 1 to 5, with the approved revision of each. Rule 6 says how a
    // node recovers, which no other node can see.
    line("monetary_policy_sha256", &monetary_policy_fingerprint_v3());
    line("monetary_cadence_sha256", &cadence);
    line("gd08_1_order", &"anchor-role-id-v1");
    line("gd08_2_repetition", &"unsettled-may-repeat-v2");
    line("gd08_3_eligibility", &"selected-and-merge-blue-v1");
    line("gd08_4_allocation", &"subsidy-and-all-fees-to-claim-v1");
    line("gd08_5_maturity", &"release-at-end-of-position-v1");
    line("maturity_eligible_blocks", &maturity);
    line("claim_domain", &text(REWARD_CLAIM_V3_BIN_DOMAIN));
    line(
        "reward_outpoint_domain",
        &text(REWARD_SETTLEMENT_OUTPOINT_DOMAIN_V3),
    );

    // State root.
    line("state_key_domain", &text(KEY_DOMAIN));
    line("state_leaf_domain", &text(LEAF_DOMAIN));
    line("state_node_domain", &text(NODE_DOMAIN));
    line("state_root_domain", &text(ROOT_DOMAIN));

    line("contracts", &"off");
    record
}

pub fn consensus_rules_digest_v3() -> [u8; 32] {
    Sha256::digest(consensus_rules_record_v3()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failure here means that a rule changed. If that was intended and approved, update
    /// the file, its digest here and in Python, and whatever identity commits to it.
    #[test]
    fn the_rules_in_force_are_the_recorded_ones() {
        let published = include_str!("../../../docs/fixtures/native_v3_consensus_rules.txt");
        assert_eq!(consensus_rules_record_v3(), published.replace("\r\n", "\n"));
        assert_eq!(
            hex::encode(consensus_rules_digest_v3()),
            "fde375bb2c6f4342fadaf4df94b80f58246bca96e361d250fc555faf7ab45df6"
        );
    }
}
