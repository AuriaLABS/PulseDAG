//! Dormant hybrid v3 mempool index keyed by stable txid (PQ-04 §2.1 item 3, #1601).
//!
//! Monetary identity is the **stable txid**, recomputed from the authenticated chain
//! binding and never taken from a peer. The witness id (wtxid) commits to every
//! signature byte and only names a *witness variant* of that identity: a re-signed
//! transaction keeps its txid and gets a new wtxid. Conflicts are detected by spent
//! outpoint.
//!
//! - Admission decodes canonical D8 wire bytes with the exact-length decoder, then
//!   obtains its proof from `authorize_spend_v3` (ownership, value, stable txid and
//!   the full Ed25519 AND ML-DSA-65 authorization). A structural preflight is never
//!   authority.
//! - Stale state epochs, duplicate witnesses, the per-txid variant cap, conflicts and
//!   capacity are rejected **before** any signature verification. Each verification
//!   attempt is charged its authorizations (one per input) against the caller's
//!   budget first, whether it then succeeds or fails (PQ-10 rule 4).
//! - D8 records have fixed sizes, so every witness variant of a txid has the same
//!   length and fee rate. The first admitted entry is kept; a verified variant is
//!   only recorded, so it is never verified again. There is no replacement.
//! - Only spends of the caller's eligible UTXO view are admitted: no unconfirmed
//!   parents, no orphans. Reward records are not transactions here and fail decoding.
//!
//! **State epochs.** Held entries and the witness cache are valid only for the
//! authenticated eligible view (epoch) they were checked against. Whenever
//! eligibility changes for any reason (a new accepted block, maturity, finality,
//! reorg), the caller assigns a new epoch and calls [`DormantHybridMempoolV3::revalidate`]
//! before admitting or reading entries again; until then admission and reads fail
//! with [`DormantHybridMempoolRejectV3::StaleEpoch`]. Revalidation needs no
//! signature work: an entry is kept only if every input record it was admitted
//! against is still present and identical, and signatures do not depend on state.
//! [`DormantHybridMempoolRejectV3::DuplicateWitness`] is a cache answer for the
//! current epoch, never proof of admission.
//!
//! **Memory.** `max_total_bytes` bounds canonical wire bytes, not heap usage. The
//! metadata the pool keeps (witness ids, spent-index rows, input records) is bounded
//! separately by [`DormantHybridMempoolLimitsV3::metadata_bounds`], checked when the
//! pool is built. Ingress before decoding (reading wire bytes from a peer) is the
//! caller's to bound; the decoder rejects anything above the D8 maximum length.
//!
//! In memory and dormant: no runtime, P2P or `ChainState` consumer. Only the
//! feature-gated GD-08 mining study uses it, through `gd08_mempool_v3`.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::{
    checked_signatures_v3::CheckedSignaturesV3,
    spend_authorization_v3::{authorize_spend_v3, same_record},
    tx_v3::{compute_txid_v3, ChainBindingV3},
    tx_v3_bin::{decode_transaction_v3_bin, wtxid_from_wire_v3_bin, MAX_INPUTS_V3_BIN},
    types::{OutPoint, Transaction, Utxo},
};

/// Local resource limits of the dormant pool. Policy, not consensus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DormantHybridMempoolLimitsV3 {
    /// Distinct stable txids held. Must be at least 1.
    pub max_entries: usize,
    /// Sum of the canonical wire lengths of the held entries (not heap usage).
    pub max_total_bytes: u64,
    /// Verified witness variants remembered per txid, including the admitted one.
    /// Must be at least 1.
    pub max_witness_variants_per_txid: usize,
}

/// Worst-case metadata item counts implied by a set of limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DormantHybridMempoolMetadataBoundsV3 {
    /// Witness ids remembered across all entries.
    pub max_witness_ids: usize,
    /// Spent-outpoint index rows, equal to the stored input records.
    pub max_input_records: usize,
}

impl DormantHybridMempoolLimitsV3 {
    /// Checked worst-case metadata counts, or `None` if a limit is zero or a product
    /// overflows.
    pub fn metadata_bounds(&self) -> Option<DormantHybridMempoolMetadataBoundsV3> {
        if self.max_entries == 0 || self.max_witness_variants_per_txid == 0 {
            return None;
        }
        Some(DormantHybridMempoolMetadataBoundsV3 {
            max_witness_ids: self
                .max_entries
                .checked_mul(self.max_witness_variants_per_txid)?,
            max_input_records: self
                .max_entries
                .checked_mul(usize::from(MAX_INPUTS_V3_BIN))?,
        })
    }
}

/// Attempted-authorization budget (PQ-10 rule 4). The integration must keep one
/// authoritative local accounting window and refill it on its own schedule; the
/// budget is deliberately neither `Clone` nor `Copy`, so it cannot be duplicated or
/// reset per call by accident. This module only charges it.
#[derive(Debug, PartialEq, Eq)]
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
    /// A limit is zero or its metadata bound overflows.
    InvalidLimits,
    /// The caller's view is not the epoch the pool was last revalidated for.
    StaleEpoch { pool_epoch: u64, view_epoch: u64 },
    /// Not canonical D8 spend wire bytes (includes reward records and oversize input).
    Decode(String),
    /// This exact witness was already verified for this txid in the current epoch.
    /// No verification; not proof of admission.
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
    /// The eligible records this entry was validated against, in input order.
    inputs: Vec<Utxo>,
}

impl EntryV3 {
    fn still_eligible(&self, eligible_utxos: &BTreeMap<OutPoint, Utxo>) -> bool {
        self.inputs.iter().all(|record| {
            eligible_utxos
                .get(&record.outpoint)
                .is_some_and(|current| same_record(current, record))
        })
    }
}

/// In-memory dormant pool of hybrid v3 spends, keyed by stable txid.
#[derive(Debug, Clone)]
pub struct DormantHybridMempoolV3 {
    binding: ChainBindingV3,
    limits: DormantHybridMempoolLimitsV3,
    epoch: u64,
    entries: BTreeMap<String, EntryV3>,
    spent_by: BTreeMap<OutPoint, String>,
    total_bytes: u64,
    checked: Arc<CheckedSignaturesV3>,
}

impl DormantHybridMempoolV3 {
    /// Builds an empty pool for the authenticated eligible view `epoch`.
    pub fn new(
        binding: ChainBindingV3,
        limits: DormantHybridMempoolLimitsV3,
        epoch: u64,
    ) -> Result<Self, DormantHybridMempoolRejectV3> {
        limits
            .metadata_bounds()
            .ok_or(DormantHybridMempoolRejectV3::InvalidLimits)?;
        Ok(Self {
            binding,
            limits,
            epoch,
            entries: BTreeMap::new(),
            spent_by: BTreeMap::new(),
            total_bytes: 0,
            checked: Arc::default(),
        })
    }

    /// Use the memory of verified spends of the ledger whose view this pool follows.
    #[cfg(any(test, feature = "pulsehash-study"))]
    pub(crate) fn share_checked(&mut self, checked: &Arc<CheckedSignaturesV3>) {
        self.checked = Arc::clone(checked);
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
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

    fn check_epoch(&self, view_epoch: u64) -> Result<(), DormantHybridMempoolRejectV3> {
        if view_epoch != self.epoch {
            return Err(DormantHybridMempoolRejectV3::StaleEpoch {
                pool_epoch: self.epoch,
                view_epoch,
            });
        }
        Ok(())
    }

    /// Held transaction for a stable txid (the first admitted witness), only for the
    /// epoch the pool was last revalidated for.
    pub fn get(
        &self,
        epoch: u64,
        txid: &str,
    ) -> Result<Option<&Transaction>, DormantHybridMempoolRejectV3> {
        self.check_epoch(epoch)?;
        Ok(self.entries.get(txid).map(|entry| &entry.tx))
    }

    /// Held stable txids in ascending order (deterministic, not a fee order), only for
    /// the epoch the pool was last revalidated for.
    pub fn txids(
        &self,
        epoch: u64,
    ) -> Result<impl Iterator<Item = &str>, DormantHybridMempoolRejectV3> {
        self.check_epoch(epoch)?;
        Ok(self.entries.keys().map(String::as_str))
    }

    /// Held transactions, highest fee per canonical byte first and then by txid, only
    /// for the epoch the pool was last revalidated for.
    #[cfg(any(test, feature = "pulsehash-study"))]
    pub(crate) fn by_fee_rate(
        &self,
        epoch: u64,
    ) -> Result<Vec<&Transaction>, DormantHybridMempoolRejectV3> {
        self.check_epoch(epoch)?;
        let mut held: Vec<_> = self.entries.values().collect();
        let scaled = |a: &EntryV3, b: &EntryV3| u128::from(a.tx.fee) * u128::from(b.wire_len);
        // Stable, and the entries come in txid order.
        held.sort_by(|a, b| scaled(b, a).cmp(&scaled(a, b)));
        Ok(held.into_iter().map(|entry| &entry.tx).collect())
    }

    /// wtxid of the held witness for a stable txid (diagnostic).
    pub fn held_wtxid(&self, txid: &str) -> Option<&str> {
        self.entries.get(txid).map(|entry| entry.wtxid.as_str())
    }

    /// The held spend with a stable txid.
    #[cfg(any(test, feature = "pulsehash-study"))]
    pub(crate) fn spend(&self, txid: &str) -> Option<&Transaction> {
        self.entries.get(txid).map(|entry| &entry.tx)
    }

    /// Held spends with their witness ids, in txid order.
    pub fn held(&self) -> impl Iterator<Item = (&str, &Transaction)> {
        let entries = self.entries.values();
        entries.map(|entry| (entry.wtxid.as_str(), &entry.tx))
    }

    /// Number of verified witness variants remembered for a txid (diagnostic).
    pub fn witness_variants(&self, txid: &str) -> usize {
        self.entries
            .get(txid)
            .map_or(0, |entry| entry.variants.len())
    }

    /// Admits canonical D8 wire bytes against the authenticated eligible UTXO view of
    /// `epoch`, which must be the pool's current epoch.
    pub fn admit_wire(
        &mut self,
        wire: &[u8],
        epoch: u64,
        eligible_utxos: &BTreeMap<OutPoint, Utxo>,
        budget: &mut AttemptedAuthorizationBudgetV3,
    ) -> Result<DormantHybridMempoolAdmissionV3, DormantHybridMempoolRejectV3> {
        self.check_epoch(epoch)?;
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
        let inputs = authorize_spend_v3(&tx, &self.binding, eligible_utxos, &self.checked)
            .map_err(|e| DormantHybridMempoolRejectV3::Invalid(e.to_string()))?
            .into_inputs();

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
                inputs,
            },
        );
        Ok(DormantHybridMempoolAdmissionV3::Admitted { txid, wtxid })
    }

    fn remove_entry(&mut self, txid: &str) {
        if let Some(entry) = self.entries.remove(txid) {
            for input in &entry.tx.inputs {
                self.spent_by.remove(&input.previous_output);
            }
            self.total_bytes -= entry.wire_len;
        }
    }

    /// Count the txids that would survive revalidation without changing the pool.
    #[cfg(any(test, feature = "pulsehash-study"))]
    pub(crate) fn eligible_count(&self, eligible_utxos: &BTreeMap<OutPoint, Utxo>) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.still_eligible(eligible_utxos))
            .count()
    }

    /// Moves the pool to the authenticated eligible view of `epoch`. Keeps an entry
    /// (and its witness cache) only if every input record it was admitted against is
    /// still present and identical in `eligible_utxos`; no signature is re-verified,
    /// because signatures depend only on the chain binding. Returns the removed txids
    /// in ascending order.
    pub fn revalidate(
        &mut self,
        epoch: u64,
        eligible_utxos: &BTreeMap<OutPoint, Utxo>,
    ) -> Vec<String> {
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.still_eligible(eligible_utxos))
            .map(|(txid, _)| txid.clone())
            .collect();
        for txid in &stale {
            self.remove_entry(txid);
        }
        self.epoch = epoch;
        stale
    }

    /// Removes every entry that spends an outpoint spent by an accepted block: the
    /// block's own transactions (whatever witness the block carried) and conflicting
    /// spends. Returns the removed txids in ascending order. The caller then moves
    /// the pool to the post-block epoch with [`Self::revalidate`].
    pub fn remove_spent_by_block(&mut self, block_spent: &BTreeSet<OutPoint>) -> Vec<String> {
        let removed: BTreeSet<String> = block_spent
            .iter()
            .filter_map(|outpoint| self.spent_by.get(outpoint).cloned())
            .collect();
        for txid in &removed {
            self.remove_entry(txid);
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

    const EPOCH: u64 = 7;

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
            pool: DormantHybridMempoolV3::new(binding(), limits(), EPOCH).unwrap(),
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

        let outcome = f
            .pool
            .admit_wire(&wire(&tx), EPOCH, &f.view, &mut budget)
            .unwrap();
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
        assert_eq!(
            f.pool.get(EPOCH, &expected_txid).unwrap().unwrap().txid,
            expected_txid
        );
        assert_eq!(
            f.pool.held_wtxid(&expected_txid),
            Some(expected_wtxid.as_str())
        );
        assert_eq!(f.pool.total_bytes(), wire(&tx).len() as u64);
        assert_eq!(
            f.pool.txids(EPOCH).unwrap().collect::<Vec<_>>(),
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
            .admit_wire(&wire(&first), EPOCH, &f.view, &mut budget)
            .unwrap();
        let held = f.pool.held_wtxid(&txid).unwrap().to_string();

        // A new valid witness is verified (charged) once and only recorded.
        let outcome = f
            .pool
            .admit_wire(&wire(&resigned), EPOCH, &f.view, &mut budget)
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
                f.pool.admit_wire(&wire(known), EPOCH, &f.view, &mut budget),
                Err(DormantHybridMempoolRejectV3::DuplicateWitness)
            );
        }
        // The per-txid variant cap is enforced before verification too.
        assert_eq!(
            f.pool
                .admit_wire(&wire(&third), EPOCH, &f.view, &mut budget),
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
        f.pool
            .admit_wire(&wire(&tx), EPOCH, &f.view, &mut budget)
            .unwrap();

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
                f.pool
                    .admit_wire(&wire(&forged), EPOCH, &f.view, &mut budget),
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
            .admit_wire(&wire(&first), EPOCH, &f.view, &mut budget)
            .unwrap();

        // Different txid spending the same outpoint (higher fee): no replacement.
        let mut double = spend(&[(&f.a0, &f.alice)], &f.alice, 900, 100);
        sign(&mut double, &[&f.alice], &binding(), 0);
        assert_eq!(
            f.pool
                .admit_wire(&wire(&double), EPOCH, &f.view, &mut budget),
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
            EPOCH,
        )
        .unwrap();
        one.admit_wire(&wire(&first), EPOCH, &f.view, &mut budget)
            .unwrap();
        let mut other = spend(&[(&f.b0, &f.bob)], &f.alice, 690, 10);
        sign(&mut other, &[&f.bob], &binding(), 0);
        assert_eq!(
            one.admit_wire(&wire(&other), EPOCH, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Capacity)
        );

        // Byte capacity.
        let mut small = DormantHybridMempoolV3::new(
            binding(),
            DormantHybridMempoolLimitsV3 {
                max_total_bytes: wire(&first).len() as u64 - 1,
                ..limits()
            },
            EPOCH,
        )
        .unwrap();
        assert_eq!(
            small.admit_wire(&wire(&first), EPOCH, &f.view, &mut budget),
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
            f.pool.admit_wire(&wire(&tx), EPOCH, &f.view, &mut budget),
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
            f.pool.admit_wire(&reward_wire, EPOCH, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Decode(_))
        ));
        // Truncated and oversized wire.
        let mut tx = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut tx, &[&f.alice], &binding(), 0);
        let good = wire(&tx);
        assert!(matches!(
            f.pool
                .admit_wire(&good[..good.len() - 1], EPOCH, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Decode(_))
        ));
        let oversized = vec![0u8; crate::tx_v3_bin::max_transaction_v3_bin_len() + 1];
        assert!(matches!(
            f.pool.admit_wire(&oversized, EPOCH, &f.view, &mut budget),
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
            f.pool
                .admit_wire(&wire(&elsewhere), EPOCH, &f.view, &mut budget),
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
            assert_invalid(
                f.pool.admit_wire(&wire(bad), EPOCH, &f.view, &mut budget),
                reason,
            );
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
            f.pool
                .admit_wire(&wire(tx), EPOCH, &f.view, &mut budget)
                .unwrap();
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
        assert_eq!(
            f.pool.txids(EPOCH).unwrap().collect::<Vec<_>>(),
            vec![remaining.as_str()]
        );
        assert_eq!(f.pool.total_bytes(), before / 3);

        // Removal is idempotent and frees the conflict index. The caller then moves
        // the pool to the post-block epoch; a later spend of b0 is judged by that view
        // (b0 is now spent), not reported as a conflict.
        assert!(f.pool.remove_spent_by_block(&block_spent).is_empty());
        f.view.remove(&f.a0);
        f.view.remove(&f.b0);
        assert!(f.pool.revalidate(EPOCH + 1, &f.view).is_empty());
        let mut again = spend(&[(&f.b0, &f.bob)], &f.bob, 600, 100);
        sign(&mut again, &[&f.bob], &binding(), 0);
        assert_invalid(
            f.pool
                .admit_wire(&wire(&again), EPOCH + 1, &f.view, &mut budget),
            "missing or ineligible UTXO",
        );
        assert_eq!(f.pool.len(), 1);
    }

    #[test]
    fn hybrid_mempool_revalidation_drops_stale_entries_and_gates_stale_epochs() {
        let mut f = fixture();
        let mut budget = AttemptedAuthorizationBudgetV3::new(10);
        let mut keep = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut keep, &[&f.alice], &binding(), 0);
        let mut matured_away = spend(&[(&f.a1, &f.alice)], &f.bob, 490, 10);
        sign(&mut matured_away, &[&f.alice], &binding(), 0);
        let mut value_changed = spend(&[(&f.b0, &f.bob)], &f.alice, 690, 10);
        sign(&mut value_changed, &[&f.bob], &binding(), 0);
        for tx in [&keep, &matured_away, &value_changed] {
            f.pool
                .admit_wire(&wire(tx), EPOCH, &f.view, &mut budget)
                .unwrap();
        }
        assert_eq!(budget.remaining(), 7);

        // Eligibility changes without any reorg: a1 leaves the eligible set (maturity
        // or finality) and the b0 record differs.
        let mut next = f.view.clone();
        next.remove(&f.a1);
        next.get_mut(&f.b0).unwrap().amount = 701;
        assert_eq!(f.pool.eligible_count(&next), 1);
        assert_eq!(f.pool.eligible_count(&f.view), 3);
        let stale = DormantHybridMempoolRejectV3::StaleEpoch {
            pool_epoch: EPOCH,
            view_epoch: EPOCH + 1,
        };

        // Until revalidated, the new epoch can neither read nor admit; the epoch is
        // checked before decoding, so even garbage costs nothing.
        assert_eq!(f.pool.txids(EPOCH + 1).err(), Some(stale.clone()));
        assert_eq!(f.pool.get(EPOCH + 1, "00").err(), Some(stale.clone()));
        assert_eq!(
            f.pool.admit_wire(&[0u8; 3], EPOCH + 1, &next, &mut budget),
            Err(stale)
        );
        assert_eq!(budget.remaining(), 7);

        let mut dropped = vec![
            compute_txid_v3(&matured_away, &binding()).unwrap(),
            compute_txid_v3(&value_changed, &binding()).unwrap(),
        ];
        dropped.sort();
        assert_eq!(f.pool.revalidate(EPOCH + 1, &next), dropped);
        let kept = compute_txid_v3(&keep, &binding()).unwrap();
        assert_eq!(f.pool.epoch(), EPOCH + 1);
        assert_eq!(
            f.pool.txids(EPOCH + 1).unwrap().collect::<Vec<_>>(),
            vec![kept.as_str()]
        );
        assert_eq!(f.pool.total_bytes(), wire(&keep).len() as u64);
        assert!(matches!(
            f.pool.txids(EPOCH),
            Err(DormantHybridMempoolRejectV3::StaleEpoch { .. })
        ));

        // The kept entry keeps its witness cache; dropped outpoints are free again and
        // judged by the new view only.
        assert_eq!(
            f.pool
                .admit_wire(&wire(&keep), EPOCH + 1, &next, &mut budget),
            Err(DormantHybridMempoolRejectV3::DuplicateWitness)
        );
        assert_invalid(
            f.pool
                .admit_wire(&wire(&matured_away), EPOCH + 1, &next, &mut budget),
            "missing or ineligible UTXO",
        );
        assert_invalid(
            f.pool
                .admit_wire(&wire(&value_changed), EPOCH + 1, &next, &mut budget),
            "input/output/fee mismatch",
        );
        assert_eq!(f.pool.len(), 1);
    }

    #[test]
    fn hybrid_mempool_limits_reject_zero_and_overflow_and_hold_exact_caps() {
        let f = fixture();
        assert_eq!(
            limits().metadata_bounds(),
            Some(DormantHybridMempoolMetadataBoundsV3 {
                max_witness_ids: 16,
                max_input_records: 512,
            })
        );
        for bad in [
            DormantHybridMempoolLimitsV3 {
                max_entries: 0,
                ..limits()
            },
            DormantHybridMempoolLimitsV3 {
                max_witness_variants_per_txid: 0,
                ..limits()
            },
            DormantHybridMempoolLimitsV3 {
                max_entries: usize::MAX,
                ..limits()
            },
            DormantHybridMempoolLimitsV3 {
                max_entries: 2,
                max_witness_variants_per_txid: usize::MAX,
                ..limits()
            },
        ] {
            assert_eq!(bad.metadata_bounds(), None);
            assert_eq!(
                DormantHybridMempoolV3::new(binding(), bad, EPOCH).err(),
                Some(DormantHybridMempoolRejectV3::InvalidLimits)
            );
        }

        let mut first = spend(&[(&f.a0, &f.alice)], &f.bob, 990, 10);
        sign(&mut first, &[&f.alice], &binding(), 0);
        let mut second = spend(&[(&f.b0, &f.bob)], &f.alice, 690, 10);
        sign(&mut second, &[&f.bob], &binding(), 0);
        let mut first_variant = first.clone();
        sign(&mut first_variant, &[&f.alice], &binding(), 3);
        let exact = wire(&first).len() as u64;
        assert_eq!(exact, wire(&second).len() as u64);

        // Byte cap reached exactly, one variant per txid.
        let mut pool = DormantHybridMempoolV3::new(
            binding(),
            DormantHybridMempoolLimitsV3 {
                max_entries: 2,
                max_total_bytes: exact,
                max_witness_variants_per_txid: 1,
            },
            EPOCH,
        )
        .unwrap();
        let mut budget = AttemptedAuthorizationBudgetV3::new(10);
        pool.admit_wire(&wire(&first), EPOCH, &f.view, &mut budget)
            .unwrap();
        assert_eq!(pool.total_bytes(), exact);
        assert_eq!(
            pool.admit_wire(&wire(&second), EPOCH, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::Capacity)
        );
        assert_eq!(
            pool.admit_wire(&wire(&first_variant), EPOCH, &f.view, &mut budget),
            Err(DormantHybridMempoolRejectV3::WitnessVariantLimit)
        );
        assert_eq!(budget.remaining(), 9);

        // Removal frees exactly the entry's bytes; the cap admits again.
        assert_eq!(
            pool.remove_spent_by_block(&BTreeSet::from([f.a0.clone()]))
                .len(),
            1
        );
        assert_eq!((pool.len(), pool.total_bytes()), (0, 0));
        pool.admit_wire(&wire(&second), EPOCH, &f.view, &mut budget)
            .unwrap();
        assert_eq!(pool.total_bytes(), exact);
        assert_eq!(budget.remaining(), 8);
    }
}
