//! Dormant hybrid v3 mempool index keyed by stable txid (PQ-04 §2.1 item 3, #1601).
//!
//! Monetary identity is the **stable txid**, recomputed from the authenticated chain
//! binding and never taken from a peer. The witness id (wtxid) commits to every
//! signature byte and only names a *witness variant* of that identity: a re-signed
//! transaction keeps its txid and gets a new wtxid. Conflicts are detected by spent
//! outpoint.
//!
//! - Admission decodes canonical D8 wire bytes with the exact-length decoder, then
//!   runs `validate_dormant_hybrid_utxo_spend_v3` (ownership, value, stable txid and
//!   the full Ed25519 AND ML-DSA-65 authorization). A structural preflight is never
//!   authority.
//! - Duplicate witnesses, conflicts, the per-txid variant cap and capacity are
//!   rejected **before** any signature verification. Each verification attempt is
//!   charged its authorizations (one per input) against a caller-supplied local
//!   budget first, whether it then succeeds or fails (PQ-10 rule 4).
//! - D8 records have fixed sizes, so every witness variant of a txid has the same
//!   length and fee rate. The first admitted entry is kept; a verified variant is
//!   only recorded, so it is never verified again. There is no replacement.
//! - Only spends of the caller's eligible UTXO view are admitted: no unconfirmed
//!   parents, no orphans. Reward records are not transactions here and fail decoding.
//!
//! In memory and dormant: no runtime, RPC, P2P, block template or `ChainState`
//! consumer. The eligible view must be authenticated by the caller at the score the
//! pool is evaluated against; after a reorg the caller rebuilds the pool.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    tx_v3::{compute_txid_v3, validate_dormant_hybrid_utxo_spend_v3, ChainBindingV3},
    tx_v3_bin::{decode_transaction_v3_bin, wtxid_from_wire_v3_bin},
    types::{OutPoint, Transaction, Utxo},
};

/// Local resource limits of the dormant pool. Policy, not consensus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DormantHybridMempoolLimitsV3 {
    /// Distinct stable txids held.
    pub max_entries: usize,
    /// Sum of the canonical wire lengths of the held entries.
    pub max_total_bytes: u64,
    /// Verified witness variants remembered per txid, including the admitted one.
    pub max_witness_variants_per_txid: usize,
}

/// Attempted-authorization budget for one admission window (PQ-10 rule 4). The
/// caller owns the window and refills it; this module only charges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptedAuthorizationBudgetV3 {
    remaining: u64,
}

impl AttemptedAuthorizationBudgetV3 {
    pub const fn new(authorizations: u64) -> Self {
        Self {
            remaining: authorizations,
        }
    }

    pub const fn remaining(&self) -> u64 {
        self.remaining
    }

    fn try_charge(&mut self, authorizations: usize) -> bool {
        match u64::try_from(authorizations)
            .ok()
            .and_then(|n| self.remaining.checked_sub(n))
        {
            Some(rest) => {
                self.remaining = rest;
                true
            }
            None => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DormantHybridMempoolAdmissionV3 {
    /// A new stable txid entered the pool.
    Admitted { txid: String, wtxid: String },
    /// A verified new witness of a txid already held; the held entry is unchanged.
    WitnessVariantRecorded { txid: String, wtxid: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DormantHybridMempoolRejectV3 {
    /// Not canonical D8 spend wire bytes (includes reward records and oversize input).
    Decode(String),
    /// This exact witness was already verified for this txid. No verification.
    DuplicateWitness,
    /// The txid already has the maximum number of verified variants. No verification.
    WitnessVariantLimit,
    /// Another held txid spends this outpoint. No replacement. No verification.
    Conflict {
        outpoint: OutPoint,
        held_txid: String,
    },
    /// Entry or byte capacity reached. No verification.
    Capacity,
    /// Not enough attempted-authorization budget. No verification.
    AuthorizationBudget { required: usize },
    /// Ownership, value, stable txid or hybrid authorization failed. Charged.
    Invalid(String),
}

#[derive(Debug, Clone)]
struct EntryV3 {
    tx: Transaction,
    wtxid: String,
    wire_len: u64,
    variants: BTreeSet<String>,
}

/// In-memory dormant pool of hybrid v3 spends, keyed by stable txid.
#[derive(Debug, Clone)]
pub struct DormantHybridMempoolV3 {
    binding: ChainBindingV3,
    limits: DormantHybridMempoolLimitsV3,
    entries: BTreeMap<String, EntryV3>,
    spent_by: BTreeMap<OutPoint, String>,
    total_bytes: u64,
}

impl DormantHybridMempoolV3 {
    pub fn new(binding: ChainBindingV3, limits: DormantHybridMempoolLimitsV3) -> Self {
        Self {
            binding,
            limits,
            entries: BTreeMap::new(),
            spent_by: BTreeMap::new(),
            total_bytes: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Held transaction for a stable txid (the first admitted witness).
    pub fn get(&self, txid: &str) -> Option<&Transaction> {
        self.entries.get(txid).map(|entry| &entry.tx)
    }

    /// wtxid of the held witness for a stable txid.
    pub fn held_wtxid(&self, txid: &str) -> Option<&str> {
        self.entries.get(txid).map(|entry| entry.wtxid.as_str())
    }

    /// Number of verified witness variants remembered for a txid.
    pub fn witness_variants(&self, txid: &str) -> usize {
        self.entries
            .get(txid)
            .map_or(0, |entry| entry.variants.len())
    }

    /// Held stable txids in ascending order (deterministic, not a fee order).
    pub fn txids(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Admits canonical D8 wire bytes against an authenticated eligible UTXO view.
    pub fn admit_wire(
        &mut self,
        wire: &[u8],
        eligible_utxos: &BTreeMap<OutPoint, Utxo>,
        budget: &mut AttemptedAuthorizationBudgetV3,
    ) -> Result<DormantHybridMempoolAdmissionV3, DormantHybridMempoolRejectV3> {
        let mut tx = decode_transaction_v3_bin(wire)
            .map_err(|e| DormantHybridMempoolRejectV3::Decode(e.to_string()))?;
        // Identities come from the local binding, never from the peer.
        tx.txid = compute_txid_v3(&tx, &self.binding)
            .map_err(|e| DormantHybridMempoolRejectV3::Decode(e.to_string()))?;
        let wtxid = wtxid_from_wire_v3_bin(wire, &self.binding);
        let wire_len =
            u64::try_from(wire.len()).map_err(|_| DormantHybridMempoolRejectV3::Capacity)?;

        // Every check below runs before any signature verification.
        let variant_of_held = match self.entries.get(&tx.txid) {
            Some(entry) => {
                if entry.variants.contains(&wtxid) {
                    return Err(DormantHybridMempoolRejectV3::DuplicateWitness);
                }
                if entry.variants.len() >= self.limits.max_witness_variants_per_txid {
                    return Err(DormantHybridMempoolRejectV3::WitnessVariantLimit);
                }
                true
            }
            None => {
                for input in &tx.inputs {
                    if let Some(held) = self.spent_by.get(&input.previous_output) {
                        return Err(DormantHybridMempoolRejectV3::Conflict {
                            outpoint: input.previous_output.clone(),
                            held_txid: held.clone(),
                        });
                    }
                }
                let bytes_after = self
                    .total_bytes
                    .checked_add(wire_len)
                    .ok_or(DormantHybridMempoolRejectV3::Capacity)?;
                if self.entries.len() >= self.limits.max_entries
                    || bytes_after > self.limits.max_total_bytes
                    || self.limits.max_witness_variants_per_txid == 0
                {
                    return Err(DormantHybridMempoolRejectV3::Capacity);
                }
                false
            }
        };

        if !budget.try_charge(tx.inputs.len()) {
            return Err(DormantHybridMempoolRejectV3::AuthorizationBudget {
                required: tx.inputs.len(),
            });
        }
        validate_dormant_hybrid_utxo_spend_v3(&tx, &self.binding, eligible_utxos)
            .map_err(|e| DormantHybridMempoolRejectV3::Invalid(e.to_string()))?;

        // All fallible work is done; nothing below can fail.
        let txid = tx.txid.clone();
        if variant_of_held {
            self.entries
                .get_mut(&txid)
                .expect("held entry checked above")
                .variants
                .insert(wtxid.clone());
            return Ok(DormantHybridMempoolAdmissionV3::WitnessVariantRecorded { txid, wtxid });
        }
        for input in &tx.inputs {
            self.spent_by
                .insert(input.previous_output.clone(), txid.clone());
        }
        self.total_bytes += wire_len;
        self.entries.insert(
            txid.clone(),
            EntryV3 {
                tx,
                wtxid: wtxid.clone(),
                wire_len,
                variants: BTreeSet::from([wtxid.clone()]),
            },
        );
        Ok(DormantHybridMempoolAdmissionV3::Admitted { txid, wtxid })
    }

    /// Removes every entry that spends an outpoint spent by an accepted block: the
    /// block's own transactions (whatever witness the block carried) and conflicting
    /// spends. Returns the removed txids in ascending order.
    pub fn remove_spent_by_block(&mut self, block_spent: &BTreeSet<OutPoint>) -> Vec<String> {
        let removed: BTreeSet<String> = block_spent
            .iter()
            .filter_map(|outpoint| self.spent_by.get(outpoint).cloned())
            .collect();
        for txid in &removed {
            if let Some(entry) = self.entries.remove(txid) {
                for input in &entry.tx.inputs {
                    self.spent_by.remove(&input.previous_output);
                }
                self.total_bytes -= entry.wire_len;
            }
        }
        removed.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
        hybrid_authorization::{sign_hybrid, HYBRID_AUTH_FIPS_CONTEXT},
        ml_dsa_65,
        tx_v3::{signing_message_v3, TRANSACTION_VERSION_V3},
        tx_v3_bin::{encode_reward_claim_v3_bin, encode_transaction_v3_bin},
        types::{TxInput, TxOutput},
        GENESIS_HASH_BYTES_V3,
    };

    struct Signer {
        ed25519_secret: [u8; 32],
        ml_dsa_65_secret: Box<[u8; ml_dsa_65::SECRET_KEY_BYTES]>,
        public_key: String,
        address: String,
    }

    fn signer(seed: u8) -> Signer {
        let ed25519_secret = [seed; 32];
        let ed_public = ed25519_dalek::SigningKey::from_bytes(&ed25519_secret)
            .verifying_key()
            .to_bytes();
        let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&[seed ^ 0x5a; 32]);
        let public_key = encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap();
        let address = crate::pqc::address_from_hybrid_public_key_v1(&public_key).unwrap();
        Signer {
            ed25519_secret,
            ml_dsa_65_secret: Box::new(ml_secret),
            public_key,
            address,
        }
    }

    fn binding() -> ChainBindingV3 {
        ChainBindingV3::new("pulsedag-testnet-v3", [0xab; GENESIS_HASH_BYTES_V3]).unwrap()
    }

    fn outpoint(byte: u8, index: u32) -> OutPoint {
        OutPoint {
            txid: format!("{byte:02x}").repeat(32),
            index,
        }
    }

    fn utxo(outpoint: OutPoint, owner: &Signer, amount: u64) -> (OutPoint, Utxo) {
        (
            outpoint.clone(),
            Utxo {
                outpoint,
                address: owner.address.clone(),
                amount,
                coinbase: false,
                height: 1,
            },
        )
    }

    /// Unsigned spend of `spent` (each owned by its signer) paying `pay` to `to`.
    fn spend(spent: &[(&OutPoint, &Signer)], to: &Signer, pay: u64, fee: u64) -> Transaction {
        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: spent
                .iter()
                .map(|(outpoint, owner)| TxInput {
                    previous_output: (*outpoint).clone(),
                    public_key: owner.public_key.clone(),
                    signature: String::new(),
                })
                .collect(),
            outputs: vec![TxOutput {
                address: to.address.clone(),
                amount: pay,
            }],
            fee,
            nonce: 1,
        }
    }

    /// Signs every input; `ml_dsa_rnd` other than zero yields another valid witness.
    fn sign(tx: &mut Transaction, signers: &[&Signer], binding: &ChainBindingV3, ml_dsa_rnd: u8) {
        let message = signing_message_v3(tx, binding).unwrap();
        for (input, signer) in tx.inputs.iter_mut().zip(signers) {
            let base = sign_hybrid(
                &signer.ed25519_secret,
                &signer.ml_dsa_65_secret[..],
                &message,
            )
            .unwrap();
            let ml = ml_dsa_65::sign_with_rnd(
                &signer.ml_dsa_65_secret[..],
                &[ml_dsa_rnd; 32],
                &message,
                HYBRID_AUTH_FIPS_CONTEXT,
            )
            .unwrap();
            input.signature = encode_hybrid_signature_v1(&base.ed25519, &ml).unwrap();
        }
    }

    fn assert_invalid(
        result: Result<DormantHybridMempoolAdmissionV3, DormantHybridMempoolRejectV3>,
        reason: &str,
    ) {
        match result {
            Err(DormantHybridMempoolRejectV3::Invalid(message)) => {
                assert!(message.contains(reason), "unexpected reason: {message}")
            }
            other => panic!("expected Invalid containing {reason:?}, got {other:?}"),
        }
    }

    fn limits() -> DormantHybridMempoolLimitsV3 {
        DormantHybridMempoolLimitsV3 {
            max_entries: 8,
            max_total_bytes: 1 << 20,
            max_witness_variants_per_txid: 2,
        }
    }

    struct Fixture {
        pool: DormantHybridMempoolV3,
        view: BTreeMap<OutPoint, Utxo>,
        alice: Signer,
        bob: Signer,
        a0: OutPoint,
        a1: OutPoint,
        b0: OutPoint,
    }

    fn fixture() -> Fixture {
        let (alice, bob) = (signer(0x21), signer(0x42));
        let (a0, a1, b0) = (outpoint(0xa0, 0), outpoint(0xa1, 3), outpoint(0xb0, 0));
        let view = BTreeMap::from([
            utxo(a0.clone(), &alice, 1_000),
            utxo(a1.clone(), &alice, 500),
            utxo(b0.clone(), &bob, 700),
        ]);
        Fixture {
            pool: DormantHybridMempoolV3::new(binding(), limits()),
            view,
            alice,
            bob,
            a0,
            a1,
            b0,
        }
    }

    fn wire(tx: &Transaction) -> Vec<u8> {
        encode_transaction_v3_bin(tx).unwrap()
    }

    #[test]
    fn hybrid_mempool_keys_by_recomputed_stable_txid() {
        let mut f = fixture();
        let mut tx = spend(&[(&f.a0, &f.alice), (&f.a1, &f.alice)], &f.bob, 1_490, 10);
        sign(&mut tx, &[&f.alice, &f.alice], &binding(), 0);
        // A peer-supplied txid is ignored: the wire carries none.
        tx.txid = "ff".repeat(32);
        let mut budget = AttemptedAuthorizationBudgetV3::new(10);

        let outcome = f.pool.admit_wire(&wire(&tx), &f.view, &mut budget).unwrap();
        let expected_txid = compute_txid_v3(&tx, &binding()).unwrap();
        let expected_wtxid = crate::tx_v3::compute_wtxid_v3(&tx, &binding()).unwrap();
        assert_eq!(
            outcome,
            DormantHybridMempoolAdmissionV3::Admitted {
                txid: expected_txid.clone(),
                wtxid: expected_wtxid.clone(),
            }
        );
        assert_eq!(
            budget.remaining(),
            8,
            "two inputs charge two authorizations"
        );
        assert_eq!(f.pool.get(&expected_txid).unwrap().txid, expected_txid);
        assert_eq!(
            f.pool.held_wtxid(&expected_txid),
            Some(expected_wtxid.as_str())
        );
        assert_eq!(f.pool.total_bytes(), wire(&tx).len() as u64);
        assert_eq!(
            f.pool.txids().collect::<Vec<_>>(),
            vec![expected_txid.as_str()]
        );
    }

    #[test]
    fn hybrid_mempool_records_witness_variants_without_replacement() {
        let mut f = fixture();
        let mut first = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut first, &[&f.alice], &binding(), 0);
        let mut resigned = first.clone();
        sign(&mut resigned, &[&f.alice], &binding(), 7);
        let mut third = first.clone();
        sign(&mut third, &[&f.alice], &binding(), 9);
        let txid = compute_txid_v3(&first, &binding()).unwrap();
        assert_eq!(compute_txid_v3(&resigned, &binding()).unwrap(), txid);
        assert_ne!(wire(&first), wire(&resigned));
        assert_eq!(
            wire(&first).len(),
            wire(&resigned).len(),
            "D8 sizes are fixed"
        );

        let mut budget = AttemptedAuthorizationBudgetV3::new(10);
        f.pool
            .admit_wire(&wire(&first), &f.view, &mut budget)
            .unwrap();
        let held = f.pool.held_wtxid(&txid).unwrap().to_string();

        // A new valid witness is verified (charged) once and only recorded.
        let outcome = f
            .pool
            .admit_wire(&wire(&resigned), &f.view, &mut budget)
            .unwrap();
        assert!(matches!(
            outcome,
            DormantHybridMempoolAdmissionV3::WitnessVariantRecorded { txid: ref t, .. } if *t == txid
        ));
        assert_eq!(budget.remaining(), 8);
        assert_eq!(f.pool.held_wtxid(&txid), Some(held.as_str()));
        assert_eq!(f.pool.witness_variants(&txid), 2);
        assert_eq!(f.pool.len(), 1);
        assert_eq!(f.pool.total_bytes(), wire(&first).len() as u64);

        // Known witnesses are refused before any verification, free of charge.
        for known in [&first, &resigned] {
            assert_eq!(
                f.pool.admit_wire(&wire(known), &f.view, &mut budget),
                Err(DormantHybridMempoolRejectV3::DuplicateWitness)
            );
        }
        // The per-txid variant cap is enforced before verification too.
        assert_eq!(
            f.pool.admit_wire(&wire(&third), &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::WitnessVariantLimit)
        );
        assert_eq!(budget.remaining(), 8);
    }

    #[test]
    fn hybrid_mempool_charges_and_forgets_invalid_witness_variants() {
        let mut f = fixture();
        let mut tx = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut tx, &[&f.alice], &binding(), 0);
        let txid = compute_txid_v3(&tx, &binding()).unwrap();
        let mut budget = AttemptedAuthorizationBudgetV3::new(10);
        f.pool.admit_wire(&wire(&tx), &f.view, &mut budget).unwrap();

        // Same txid, ML-DSA component from another key: decodes, fails AND.
        let mut forged = tx.clone();
        let mallory = signer(0x77);
        let message = signing_message_v3(&forged, &binding()).unwrap();
        let alice_ed = sign_hybrid(
            &f.alice.ed25519_secret,
            &f.alice.ml_dsa_65_secret[..],
            &message,
        )
        .unwrap()
        .ed25519;
        let mallory_ml = sign_hybrid(
            &mallory.ed25519_secret,
            &mallory.ml_dsa_65_secret[..],
            &message,
        )
        .unwrap()
        .ml_dsa_65;
        forged.inputs[0].signature = encode_hybrid_signature_v1(&alice_ed, &mallory_ml).unwrap();
        assert_eq!(compute_txid_v3(&forged, &binding()).unwrap(), txid);

        for _ in 0..2 {
            assert_invalid(
                f.pool.admit_wire(&wire(&forged), &f.view, &mut budget),
                "hybrid signature does not verify",
            );
        }
        assert_eq!(
            budget.remaining(),
            7,
            "one admission and two failed attempts are charged"
        );
        assert_eq!(
            f.pool.witness_variants(&txid),
            1,
            "invalid witnesses are not recorded"
        );
    }

    #[test]
    fn hybrid_mempool_rejects_conflicts_and_capacity_before_verification() {
        let mut f = fixture();
        let mut first = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut first, &[&f.alice], &binding(), 0);
        let mut budget = AttemptedAuthorizationBudgetV3::new(10);
        let first_txid = compute_txid_v3(&first, &binding()).unwrap();
        f.pool
            .admit_wire(&wire(&first), &f.view, &mut budget)
            .unwrap();

        // Different txid spending the same outpoint (higher fee): no replacement.
        let mut double = spend(&[(&f.a0, &f.alice)], &f.alice, 900, 100);
        sign(&mut double, &[&f.alice], &binding(), 0);
        assert_eq!(
            f.pool.admit_wire(&wire(&double), &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Conflict {
                outpoint: f.a0.clone(),
                held_txid: first_txid.clone(),
            })
        );

        // Entry capacity.
        let mut one = DormantHybridMempoolV3::new(
            binding(),
            DormantHybridMempoolLimitsV3 {
                max_entries: 1,
                ..limits()
            },
        );
        one.admit_wire(&wire(&first), &f.view, &mut budget).unwrap();
        let mut other = spend(&[(&f.b0, &f.bob)], &f.alice, 690, 10);
        sign(&mut other, &[&f.bob], &binding(), 0);
        assert_eq!(
            one.admit_wire(&wire(&other), &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Capacity)
        );

        // Byte capacity.
        let mut small = DormantHybridMempoolV3::new(
            binding(),
            DormantHybridMempoolLimitsV3 {
                max_total_bytes: wire(&first).len() as u64 - 1,
                ..limits()
            },
        );
        assert_eq!(
            small.admit_wire(&wire(&first), &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Capacity)
        );

        // Only the two successful admissions were charged.
        assert_eq!(budget.remaining(), 8);
        assert_eq!(f.pool.len(), 1);
    }

    #[test]
    fn hybrid_mempool_requires_budget_before_verification() {
        let mut f = fixture();
        let mut tx = spend(&[(&f.a0, &f.alice), (&f.b0, &f.bob)], &f.bob, 1_690, 10);
        sign(&mut tx, &[&f.alice, &f.bob], &binding(), 0);
        let mut budget = AttemptedAuthorizationBudgetV3::new(1);
        assert_eq!(
            f.pool.admit_wire(&wire(&tx), &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::AuthorizationBudget { required: 2 })
        );
        assert_eq!(budget.remaining(), 1, "a refused charge spends nothing");
        assert!(f.pool.is_empty());
    }

    #[test]
    fn hybrid_mempool_rejects_reward_records_foreign_bindings_and_bad_spends() {
        let mut f = fixture();
        let mut budget = AttemptedAuthorizationBudgetV3::new(100);

        // A reward claim record is not a mempool transaction.
        let reward = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![],
            outputs: vec![TxOutput {
                address: f.alice.address.clone(),
                amount: 0,
            }],
            fee: 0,
            nonce: 5,
        };
        let reward_wire = encode_reward_claim_v3_bin(&reward).unwrap();
        assert!(matches!(
            f.pool.admit_wire(&reward_wire, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Decode(_))
        ));
        // Truncated and oversized wire.
        let mut tx = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut tx, &[&f.alice], &binding(), 0);
        let good = wire(&tx);
        assert!(matches!(
            f.pool
                .admit_wire(&good[..good.len() - 1], &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Decode(_))
        ));
        let oversized = vec![0u8; crate::tx_v3_bin::max_transaction_v3_bin_len() + 1];
        assert!(matches!(
            f.pool.admit_wire(&oversized, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Decode(_))
        ));
        assert_eq!(
            budget.remaining(),
            100,
            "decoding failures cost no authorization"
        );

        // Signed for another genesis: charged, then refused.
        let foreign =
            ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; GENESIS_HASH_BYTES_V3]).unwrap();
        let mut elsewhere = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut elsewhere, &[&f.alice], &foreign, 0);
        assert_invalid(
            f.pool.admit_wire(&wire(&elsewhere), &f.view, &mut budget),
            "hybrid signature does not verify",
        );
        // Wrong owner, inflation and an ineligible outpoint.
        let mut wrong_owner = spend(&[(&f.b0, &f.alice)], &f.bob, 690, 10);
        sign(&mut wrong_owner, &[&f.alice], &binding(), 0);
        let mut inflation = spend(&[(&f.a0, &f.alice)], &f.bob, 991, 10);
        sign(&mut inflation, &[&f.alice], &binding(), 0);
        let mut missing = spend(&[(&outpoint(0xee, 0), &f.alice)], &f.bob, 990, 10);
        sign(&mut missing, &[&f.alice], &binding(), 0);
        for (bad, reason) in [
            (&wrong_owner, "does not commit to this hybrid public key"),
            (&inflation, "input/output/fee mismatch"),
            (&missing, "missing or ineligible UTXO"),
        ] {
            assert_invalid(f.pool.admit_wire(&wire(bad), &f.view, &mut budget), reason);
        }
        assert_eq!(budget.remaining(), 96);
        assert!(f.pool.is_empty() && f.pool.total_bytes() == 0);
    }

    #[test]
    fn hybrid_mempool_removes_block_spends_and_conflicts() {
        let mut f = fixture();
        let mut budget = AttemptedAuthorizationBudgetV3::new(10);
        let mut pay_bob = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut pay_bob, &[&f.alice], &binding(), 0);
        let mut pay_alice = spend(&[(&f.b0, &f.bob)], &f.alice, 690, 10);
        sign(&mut pay_alice, &[&f.bob], &binding(), 0);
        let mut from_a1 = spend(&[(&f.a1, &f.alice)], &f.bob, 490, 10);
        sign(&mut from_a1, &[&f.alice], &binding(), 0);
        for tx in [&pay_bob, &pay_alice, &from_a1] {
            f.pool.admit_wire(&wire(tx), &f.view, &mut budget).unwrap();
        }
        let before = f.pool.total_bytes();

        // The block carries pay_bob (any witness) and a different spend of b0.
        let block_spent = BTreeSet::from([f.a0.clone(), f.b0.clone(), outpoint(0x99, 0)]);
        let mut expected = vec![
            compute_txid_v3(&pay_bob, &binding()).unwrap(),
            compute_txid_v3(&pay_alice, &binding()).unwrap(),
        ];
        expected.sort();
        assert_eq!(f.pool.remove_spent_by_block(&block_spent), expected);
        let remaining = compute_txid_v3(&from_a1, &binding()).unwrap();
        assert_eq!(f.pool.txids().collect::<Vec<_>>(), vec![remaining.as_str()]);
        assert_eq!(f.pool.total_bytes(), before / 3);

        // Removal is idempotent and frees the conflict index: a later spend of b0 is
        // judged by the caller's view (b0 is now spent), not reported as a conflict.
        assert!(f.pool.remove_spent_by_block(&block_spent).is_empty());
        f.view.remove(&f.b0);
        let mut again = spend(&[(&f.b0, &f.bob)], &f.bob, 600, 100);
        sign(&mut again, &[&f.bob], &binding(), 0);
        assert_invalid(
            f.pool.admit_wire(&wire(&again), &f.view, &mut budget),
            "missing or ineligible UTXO",
        );
        assert_eq!(f.pool.len(), 1);
    }
}
