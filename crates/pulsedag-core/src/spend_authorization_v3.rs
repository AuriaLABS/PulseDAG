//! Single hybrid spend-authorization authority for native v3 (PQ-04 D6/D8/D9, #1601).
//!
//! Every native v3 path that moves value must obtain an [`AuthorizedSpendV3`] here
//! before it does any accounting: mempool admission, block bodies and GD-08 replay.
//! The proof types have private fields and no public constructor, so holding one means
//! that ownership, exact conservation, the stable txid and **both** the Ed25519 and
//! the ML-DSA-65 signatures over the chain- and genesis-bound D9 message were checked
//! against the exact input records it carries. There is no classical entry point, no
//! algorithm selector and no fallback.
//!
//! What a proof does **not** establish, and the caller still owes:
//!
//! - that the supplied view is authenticated, mature and final;
//! - header hash ancestry, proof of work, GD-08 order and blue/red eligibility;
//! - historical txid uniqueness beyond the provenance it was given;
//! - reward settlement, state roots, persistence and serialization of the writer.
//!
//! The seconds-based `types::Block` adapter (`state_replay_v3`) is not a consumer. Its
//! Merkle root commits to txids, and a v3 txid deliberately excludes signatures, so
//! that body format cannot commit to hybrid witnesses. Only `BlockEnvelopeV3` can.
//!
//! No runtime, RPC, P2P or startup path calls this module yet.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    block_envelope_v3::{
        validate_dormant_native_hybrid_witness_envelope_v3, BlockEnvelopeV3,
        DormantNativeHybridBodyBudgetV3,
    },
    errors::PulseError,
    reward_settlement_v3::validate_dormant_hybrid_non_genesis_reward_v3,
    tx_v3::{validate_dormant_hybrid_utxo_spend_v3, ChainBindingV3},
    types::{OutPoint, Transaction, Utxo},
};

fn reject(reason: impl Into<String>) -> PulseError {
    PulseError::InvalidTransaction(format!("native v3 spend authorization: {}", reason.into()))
}

/// `Utxo` has no equality: compare every field of two records.
pub(crate) fn same_record(a: &Utxo, b: &Utxo) -> bool {
    a.outpoint == b.outpoint
        && a.address == b.address
        && a.amount == b.amount
        && a.coinbase == b.coinbase
        && a.height == b.height
}

/// Proof that one spend is authorized against the exact input records it carries.
/// It borrows the transaction, so the verified bytes cannot change under the proof.
#[derive(Debug)]
#[must_use]
pub struct AuthorizedSpendV3<'a> {
    tx: &'a Transaction,
    binding: &'a ChainBindingV3,
    inputs: Vec<Utxo>,
}

/// Outcome of applying an authorized spend to a live set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SpendApplicationV3 {
    Applied {
        fee: u64,
    },
    /// An input was consumed earlier in this order or never became live. The live set
    /// is unchanged. This is a conflict loser, not an invalid spend.
    UnavailableInput,
}

/// Verify one spend against `view`. This is the only constructor of a spend proof.
///
/// `view` may hold more rows than the spend needs; only its inputs are read. Resource
/// budgets must be charged before calling: a failure can cost full verification.
pub fn authorize_spend_v3<'a>(
    tx: &'a Transaction,
    binding: &'a ChainBindingV3,
    view: &BTreeMap<OutPoint, Utxo>,
) -> Result<AuthorizedSpendV3<'a>, PulseError> {
    validate_dormant_hybrid_utxo_spend_v3(tx, binding, view)?;
    let inputs = tx
        .inputs
        .iter()
        .map(|input| {
            view.get(&input.previous_output)
                .cloned()
                .ok_or_else(|| reject("authorized input vanished"))
        })
        .collect::<Result<_, _>>()?;
    Ok(AuthorizedSpendV3 {
        tx,
        binding,
        inputs,
    })
}

impl<'a> AuthorizedSpendV3<'a> {
    pub fn transaction(&self) -> &'a Transaction {
        self.tx
    }

    /// Chain and genesis the signatures were verified for.
    pub fn binding(&self) -> &'a ChainBindingV3 {
        self.binding
    }

    /// Input records the spend was authorized against, in input order.
    pub fn inputs(&self) -> &[Utxo] {
        &self.inputs
    }

    pub fn into_inputs(self) -> Vec<Utxo> {
        self.inputs
    }

    /// Records this spend creates when accepted at `height`.
    fn created(&self, height: u64) -> Result<Vec<Utxo>, PulseError> {
        self.tx
            .outputs
            .iter()
            .enumerate()
            .map(|(index, output)| {
                Ok(Utxo {
                    outpoint: OutPoint {
                        txid: self.tx.txid.clone(),
                        index: u32::try_from(index).map_err(|_| reject("output index overflow"))?,
                    },
                    address: output.address.clone(),
                    amount: output.amount,
                    coinbase: false,
                    height,
                })
            })
            .collect()
    }

    /// Consume the inputs and create the outputs in `live`, or change nothing.
    ///
    /// An unavailable input is an ordinary conflict. A live record that differs from
    /// the authorized one, or an output identity that already exists, is an error: the
    /// proof does not belong to this state.
    pub fn apply(
        &self,
        live: &mut BTreeMap<OutPoint, Utxo>,
        height: u64,
    ) -> Result<SpendApplicationV3, PulseError> {
        let mut unavailable = false;
        for record in &self.inputs {
            match live.get(&record.outpoint) {
                Some(current) if same_record(current, record) => {}
                Some(_) => return Err(reject("live input differs from the authorized record")),
                None => unavailable = true,
            }
        }
        if unavailable {
            return Ok(SpendApplicationV3::UnavailableInput);
        }
        let created = self.created(height)?;
        if created.iter().any(|coin| live.contains_key(&coin.outpoint)) {
            return Err(reject("output identity reused"));
        }
        // Nothing below can fail.
        for record in &self.inputs {
            live.remove(&record.outpoint);
        }
        for coin in created {
            live.insert(coin.outpoint.clone(), coin);
        }
        Ok(SpendApplicationV3::Applied { fee: self.tx.fee })
    }
}

/// Proof for one complete native body: witness commitment, leading reward claim and
/// every spend, in body order. It is not block admission.
#[derive(Debug)]
#[must_use]
pub struct AuthorizedBodyV3<'a> {
    envelope: &'a BlockEnvelopeV3,
    claim: Option<&'a Transaction>,
    spends: Vec<AuthorizedSpendV3<'a>>,
}

impl<'a> AuthorizedBodyV3<'a> {
    pub fn envelope(&self) -> &'a BlockEnvelopeV3 {
        self.envelope
    }

    /// The validated amountless reward claim; `None` only for genesis.
    pub fn claim(&self) -> Option<&'a Transaction> {
        self.claim
    }

    pub fn spends(&self) -> &[AuthorizedSpendV3<'a>] {
        &self.spends
    }
}

/// Input records known at a point of one canonical order: the opening view plus the
/// outputs of every spend authorized so far, **including later conflict losers**.
///
/// It exists so that a losing spend and its descendants are still authorized instead
/// of being waved through as conflicts. It is never a spendable set: accounting uses
/// [`AuthorizedSpendV3::apply`] on a separate live set.
#[derive(Debug)]
pub struct SpendProvenanceV3<'a> {
    binding: &'a ChainBindingV3,
    records: BTreeMap<OutPoint, Utxo>,
    seen_txids: BTreeSet<String>,
}

impl<'a> SpendProvenanceV3<'a> {
    /// `opening` must already be authenticated by the caller.
    pub fn new(
        binding: &'a ChainBindingV3,
        opening: BTreeMap<OutPoint, Utxo>,
    ) -> Result<Self, PulseError> {
        let mut seen_txids = BTreeSet::new();
        for (outpoint, record) in &opening {
            if outpoint != &record.outpoint || record.amount == 0 {
                return Err(reject("malformed opening record"));
            }
            seen_txids.insert(outpoint.txid.clone());
        }
        Ok(Self {
            binding,
            records: opening,
            seen_txids,
        })
    }

    /// Authorize the next spend of the order and record its outputs. On error the
    /// provenance is unchanged.
    pub fn authorize_spend(
        &mut self,
        tx: &'a Transaction,
        height: u64,
    ) -> Result<AuthorizedSpendV3<'a>, PulseError> {
        if self.seen_txids.contains(&tx.txid) {
            return Err(reject("duplicate transaction identity"));
        }
        if tx
            .inputs
            .iter()
            .any(|input| !self.records.contains_key(&input.previous_output))
        {
            return Err(reject("unknown input provenance"));
        }
        let authorized = authorize_spend_v3(tx, self.binding, &self.records)?;
        let created = authorized.created(height)?;
        if created
            .iter()
            .any(|coin| self.records.contains_key(&coin.outpoint))
        {
            return Err(reject("output identity reused"));
        }
        self.seen_txids.insert(tx.txid.clone());
        for coin in created {
            self.records.insert(coin.outpoint.clone(), coin);
        }
        Ok(authorized)
    }

    /// Authorize a complete body. Structure, budgets and the witness commitment are
    /// checked before any signature. On error the provenance is unchanged.
    pub fn authorize_body(
        &mut self,
        envelope: &'a BlockEnvelopeV3,
        budget: DormantNativeHybridBodyBudgetV3,
    ) -> Result<AuthorizedBodyV3<'a>, PulseError> {
        validate_dormant_native_hybrid_witness_envelope_v3(envelope, self.binding, budget)?;
        if envelope.header.height == 0 {
            // The envelope check pins the genesis hash and its empty body.
            return Ok(AuthorizedBodyV3 {
                envelope,
                claim: None,
                spends: Vec::new(),
            });
        }
        let claim =
            validate_dormant_hybrid_non_genesis_reward_v3(&envelope.transactions, self.binding)
                .map_err(|error| reject(error.to_string()))?;
        let mut spends: Vec<AuthorizedSpendV3<'a>> = Vec::new();
        for tx in &envelope.transactions[1..] {
            match self.authorize_spend(tx, envelope.header.height) {
                Ok(spend) => spends.push(spend),
                Err(error) => {
                    for spend in &spends {
                        self.forget(spend.tx);
                    }
                    return Err(error);
                }
            }
        }
        Ok(AuthorizedBodyV3 {
            envelope,
            claim: Some(claim),
            spends,
        })
    }

    fn forget(&mut self, tx: &Transaction) {
        self.seen_txids.remove(&tx.txid);
        self.records.retain(|outpoint, _| outpoint.txid != tx.txid);
    }
}

#[cfg(test)]
#[path = "spend_authorization_v3/tests.rs"]
mod tests;
