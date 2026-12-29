//! Hybrid spends for a GD-08 study node (PQ-05, #1601, #1466).
//!
//! Builds and signs one payment from the coins of one derived hybrid key. The chain
//! identity comes from the caller, never from the node. A node can lie about coins, but
//! a wrong amount only gives a spend that the network refuses: conservation is exact and
//! the signatures cover the inputs, the outputs and the fee.

use std::{collections::BTreeSet, fmt};

use pulsedag_core::{
    compute_txid_v3,
    tx_v3_bin::{encode_transaction_v3_bin, MAX_INPUTS_V3_BIN},
    types::{Transaction, TxInput, TxOutput, Utxo},
    verify_transaction_authorization_v3, ChainBindingV3, TRANSACTION_VERSION_V3,
};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};

use crate::{
    sign_transaction_input_v3_with_session, WalletDerivationBranch, WalletHybridSigningError,
    WalletSession, WalletSessionError,
};

/// One derived hybrid key of an unlocked seed session.
#[derive(Debug, Clone, Copy)]
pub struct Gd08Key {
    pub account: u32,
    pub branch: WalletDerivationBranch,
    pub index: u32,
}

/// What the user asked for, in atoms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gd08Payment {
    pub to: String,
    pub amount: u64,
    pub fee: u64,
}

/// A signed payment. `wire` is what a node takes, and sending it again is safe: it can
/// settle only once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gd08SignedSpend {
    pub chain_id: String,
    pub txid: String,
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub fee: u64,
    /// Returned to `from`.
    pub change: u64,
    /// Lowercase hex of the canonical transaction.
    pub wire: String,
}

#[derive(Debug)]
pub enum Gd08SpendError {
    /// The amount is zero or the total does not fit.
    InvalidAmount,
    Insufficient {
        available: u64,
        needed: u64,
    },
    /// The total exists, but not within the inputs that one transaction may have.
    TooManyCoins,
    Session(WalletSessionError),
    Signing(WalletHybridSigningError),
    /// The result is not a valid transaction, for example because of the recipient.
    Invalid(String),
}

impl fmt::Display for Gd08SpendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAmount => write!(f, "invalid payment amount"),
            Self::Insufficient { available, needed } => {
                write!(f, "{available} atoms are spendable, {needed} are needed")
            }
            Self::TooManyCoins => write!(
                f,
                "the payment needs more than {MAX_INPUTS_V3_BIN} coins; send less at a time"
            ),
            Self::Session(error) => write!(f, "wallet session: {error}"),
            Self::Signing(error) => write!(f, "{error}"),
            Self::Invalid(reason) => write!(f, "invalid spend: {reason}"),
        }
    }
}

impl std::error::Error for Gd08SpendError {}

impl From<WalletSessionError> for Gd08SpendError {
    fn from(error: WalletSessionError) -> Self {
        Self::Session(error)
    }
}

fn invalid(error: impl fmt::Display) -> Gd08SpendError {
    Gd08SpendError::Invalid(error.to_string())
}

/// The address that receives and spends for `key`.
pub fn gd08_address(session: &WalletSession, key: Gd08Key) -> Result<String, WalletSessionError> {
    session.with_derived_hybrid_key(key.account, key.branch, key.index, |derived| {
        derived.address().to_owned()
    })
}

/// Pay from the largest coins of `key` first. Coins of other owners are ignored, and
/// change goes back to the same address.
pub fn sign_gd08_payment(
    session: &WalletSession,
    binding: &ChainBindingV3,
    key: Gd08Key,
    coins: &[Utxo],
    payment: &Gd08Payment,
) -> Result<Gd08SignedSpend, Gd08SpendError> {
    let needed = payment
        .amount
        .checked_add(payment.fee)
        .filter(|_| payment.amount > 0)
        .ok_or(Gd08SpendError::InvalidAmount)?;
    let (from, public_key) =
        session.with_derived_hybrid_key(key.account, key.branch, key.index, |derived| {
            (
                derived.address().to_owned(),
                derived.public_key_envelope().to_owned(),
            )
        })?;

    let mut seen = BTreeSet::new();
    let mut owned: Vec<&Utxo> = coins
        .iter()
        .filter(|coin| coin.address == from && coin.amount > 0 && seen.insert(&coin.outpoint))
        .collect();
    owned.sort_by(|a, b| (b.amount, &a.outpoint).cmp(&(a.amount, &b.outpoint)));
    let mut total = 0_u64;
    let mut inputs = Vec::new();
    for coin in &owned {
        if total >= needed {
            break;
        }
        total = total
            .checked_add(coin.amount)
            .ok_or(Gd08SpendError::InvalidAmount)?;
        inputs.push(TxInput {
            previous_output: coin.outpoint.clone(),
            public_key: public_key.clone(),
            signature: String::new(),
        });
    }
    let change = total
        .checked_sub(needed)
        .ok_or(Gd08SpendError::Insufficient {
            available: total,
            needed,
        })?;
    if inputs.len() > usize::from(MAX_INPUTS_V3_BIN) {
        return Err(Gd08SpendError::TooManyCoins);
    }

    let mut outputs = vec![TxOutput {
        address: payment.to.clone(),
        amount: payment.amount,
    }];
    if change > 0 {
        outputs.push(TxOutput {
            address: from.clone(),
            amount: change,
        });
    }
    let mut tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs,
        outputs,
        fee: payment.fee,
        nonce: OsRng.next_u64(),
    };
    for index in 0..tx.inputs.len() {
        tx.inputs[index].signature = sign_transaction_input_v3_with_session(
            session,
            &tx,
            binding,
            index,
            key.account,
            key.branch,
            key.index,
        )
        .map_err(Gd08SpendError::Signing)?;
    }
    tx.txid = compute_txid_v3(&tx, binding).map_err(invalid)?;
    // Check the finished transaction exactly as a node will.
    verify_transaction_authorization_v3(&tx, binding).map_err(invalid)?;
    let wire = encode_transaction_v3_bin(&tx).map_err(invalid)?;
    Ok(Gd08SignedSpend {
        chain_id: binding.chain_id().to_owned(),
        txid: tx.txid,
        from,
        to: payment.to.clone(),
        amount: payment.amount,
        fee: payment.fee,
        change,
        wire: hex::encode(wire),
    })
}
