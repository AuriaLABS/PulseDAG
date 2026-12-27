//! Block-size budget for activated-v2 (and monetary-v3) blocks (#1683).
//!
//! Blocks travel over the network as `serde_json` inside a gossipsub
//! message, and gossipsub drops any message above its `max_transmit_size`.
//! A valid block that does not fit can be accepted by the node that mined it
//! and never reach anyone else. This module bounds blocks so that every
//! block within budget has a wire encoding of at most
//! [`MAX_BLOCK_WIRE_JSON_BYTES`], which the p2p layer uses as its message
//! limit.
//!
//! A block within budget satisfies all of:
//! - at most [`MAX_BLOCK_TRANSACTIONS`] transactions, coinbase included;
//! - [`block_consensus_size`] at most [`MAX_BLOCK_CONSENSUS_BYTES`]. The size
//!   is that of the existing frozen canonical encodings
//!   (`canonical_block_header_bytes`, `canonical_transaction_bytes`, the
//!   latter for every transaction version), plus each length-prefixed txid
//!   and the length-prefixed block hash, which JSON also carries. It is
//!   computed arithmetically, with checked addition, and stops as soon as
//!   the limit is exceeded, so rejected inputs allocate nothing;
//! - every string field is printable ASCII other than `"` and `\`
//!   ([`is_wire_safe_string`]), so `serde_json` copies it byte for byte and
//!   JSON size is bounded by the canonical size (see
//!   [`MAX_BLOCK_WIRE_JSON_BYTES`]).
//!
//! # Version gate
//!
//! The rule is a consensus rule only under protocol identities for which
//! [`block_size_budget_applies`] is true: block-header protocol version 2 or
//! later, i.e. the activated-v2 identity and the monetary-v3 paths built on
//! it. Those protocols have not been activated on any released network.
//! Legacy v1 (historical) block validation does not apply it, so the
//! accepted history of existing chains is unchanged. On legacy chains the
//! RPC template applies the same budget only as local mining policy, so
//! locally built templates stay within the transport limit.
//!
//! The limits are provisional and pending owner approval.

use crate::errors::PulseError;
use crate::protocol::{ProtocolActivationIdentity, BLOCK_HEADER_VERSION_V2};
use crate::types::{Block, BlockHeader, Transaction};

/// Maximum transactions per block, coinbase included. Provisional.
pub const MAX_BLOCK_TRANSACTIONS: usize = 1024;

/// Maximum [`block_consensus_size`]. About 600 typical one-input,
/// two-output transactions. Provisional.
pub const MAX_BLOCK_CONSENSUS_BYTES: usize = 256 * 1024;

/// Upper bound on `serde_json::to_vec(block).len()` for any block that
/// passes [`validate_block_size_budget`].
///
/// Derivation (checked by `wire_json_bound_covers_every_budget_block`):
/// split a block's JSON into elements (block wrapper, header, transactions,
/// inputs, outputs). A wire-safe string costs `len + 2` bytes in JSON (`+1`
/// for a list separator) and `len + 4` canonically, so strings never add
/// excess. Each element adds a fixed structural excess of JSON keys and
/// punctuation, plus the digits by which its numbers can exceed `0`, over
/// its minimum canonical size (all strings empty). Since the elements'
/// minimum canonical sizes sum to at most the block's consensus size,
/// `json <= size * (1 + max_excess_ratio) + wrapper`. The test measures the
/// structural parts from `serde_json` itself and asserts this constant is
/// at least the resulting bound at [`MAX_BLOCK_CONSENSUS_BYTES`].
pub const MAX_BLOCK_WIRE_JSON_BYTES: usize = 6 * MAX_BLOCK_CONSENSUS_BYTES + 4096;

/// Printable ASCII other than `"` and `\`: `serde_json` emits these bytes
/// unescaped, so the string's JSON form is exactly `len + 2` bytes.
pub fn is_wire_safe_string(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
}

/// Whether every string field of `transaction` is wire-safe. Mempool
/// admission rejects transactions that are not, because no valid block can
/// contain them.
pub fn transaction_is_wire_safe(transaction: &Transaction) -> bool {
    is_wire_safe_string(&transaction.txid)
        && transaction.inputs.iter().all(|input| {
            is_wire_safe_string(&input.previous_output.txid)
                && is_wire_safe_string(&input.public_key)
                && is_wire_safe_string(&input.signature)
        })
        && transaction
            .outputs
            .iter()
            .all(|output| is_wire_safe_string(&output.address))
}

/// Canonical domain tag lengths, kept in step with `tx.rs` and `types.rs`
/// by `arithmetic_sizes_match_the_canonical_encoders`.
const TX_DOMAIN_LEN: usize = b"PulseDAG:tx:v1".len();
const HEADER_DOMAIN_LEN: usize = b"PulseDAG:block-header:v1".len();
/// u32 length prefix of a canonical string or byte field.
const PREFIX: usize = 4;

/// Running size with checked addition that gives up once `limit` is
/// exceeded.
struct Budget {
    size: usize,
    limit: usize,
}

impl Budget {
    fn add(&mut self, bytes: usize) -> Option<()> {
        self.size = self
            .size
            .checked_add(bytes)
            .filter(|size| *size <= self.limit)?;
        Some(())
    }

    fn add_str(&mut self, value: &str) -> Option<()> {
        self.add(PREFIX)?;
        self.add(value.len())
    }
}

fn add_header(budget: &mut Budget, header: &BlockHeader) -> Option<()> {
    budget.add(PREFIX + HEADER_DOMAIN_LEN)?;
    budget.add(4 + 4)?; // version, parent count
    for parent in &header.parents {
        budget.add_str(parent)?;
    }
    budget.add(8 + 4 + 8)?; // timestamp, difficulty, nonce
    budget.add_str(&header.merkle_root)?;
    budget.add_str(&header.state_root)?;
    budget.add(8 + 8) // blue score, height
}

fn add_transaction(budget: &mut Budget, transaction: &Transaction) -> Option<()> {
    budget.add(PREFIX + TX_DOMAIN_LEN)?;
    budget.add(4 + 4)?; // version, input count
    for input in &transaction.inputs {
        budget.add_str(&input.previous_output.txid)?;
        budget.add(4)?; // output index
        budget.add_str(&input.public_key)?;
        budget.add_str(&input.signature)?;
    }
    budget.add(4)?; // output count
    for output in &transaction.outputs {
        budget.add_str(&output.address)?;
        budget.add(8)?; // amount
    }
    budget.add(8 + 8)?; // fee, nonce
    budget.add_str(&transaction.txid)
}

fn add_block(budget: &mut Budget, block: &Block) -> Option<()> {
    add_header(budget, &block.header)?;
    budget.add_str(&block.hash)?;
    for transaction in &block.transactions {
        add_transaction(budget, transaction)?;
    }
    Some(())
}

/// [`block_consensus_size`] if it is at most `limit`, computed without
/// allocating and stopping at the first field that exceeds it.
pub fn block_consensus_size_within(block: &Block, limit: usize) -> Option<usize> {
    let mut budget = Budget { size: 0, limit };
    add_block(&mut budget, block)?;
    Some(budget.size)
}

fn transaction_consensus_size_within(transaction: &Transaction, limit: usize) -> Option<usize> {
    let mut budget = Budget { size: 0, limit };
    add_transaction(&mut budget, transaction)?;
    Some(budget.size)
}

/// Consensus size of one transaction within a block: its canonical bytes
/// plus its length-prefixed txid, computed without allocating. Saturates at
/// `usize::MAX`.
pub fn transaction_consensus_size(transaction: &Transaction) -> usize {
    transaction_consensus_size_within(transaction, usize::MAX).unwrap_or(usize::MAX)
}

/// Consensus size of `block`: canonical header, length-prefixed block hash,
/// and for each transaction its canonical bytes plus length-prefixed txid.
/// Saturates at `usize::MAX`.
pub fn block_consensus_size(block: &Block) -> usize {
    block_consensus_size_within(block, usize::MAX).unwrap_or(usize::MAX)
}

/// Whether the block-size budget is a consensus rule under `identity`. See
/// the module's version-gate section.
pub fn block_size_budget_applies(identity: &ProtocolActivationIdentity) -> bool {
    identity.block_header_protocol_version >= BLOCK_HEADER_VERSION_V2
}

/// Apply [`validate_block_size_budget`] when [`block_size_budget_applies`]
/// to `identity`; otherwise accept.
pub fn validate_block_size_budget_for_protocol(
    block: &Block,
    identity: &ProtocolActivationIdentity,
) -> Result<(), PulseError> {
    if block_size_budget_applies(identity) {
        validate_block_size_budget(block)
    } else {
        Ok(())
    }
}

fn block_strings(block: &Block) -> impl Iterator<Item = &str> {
    let header = &block.header;
    std::iter::once(block.hash.as_str())
        .chain(header.parents.iter().map(String::as_str))
        .chain([header.merkle_root.as_str(), header.state_root.as_str()])
        .chain(block.transactions.iter().flat_map(|tx| {
            std::iter::once(tx.txid.as_str())
                .chain(tx.inputs.iter().flat_map(|input| {
                    [
                        input.previous_output.txid.as_str(),
                        input.public_key.as_str(),
                        input.signature.as_str(),
                    ]
                }))
                .chain(tx.outputs.iter().map(|output| output.address.as_str()))
        }))
}

fn block_size_error(message: String) -> PulseError {
    PulseError::InvalidBlock(message)
}

/// Reject blocks over the consensus size budget. See the module docs.
pub fn validate_block_size_budget(block: &Block) -> Result<(), PulseError> {
    if block.transactions.len() > MAX_BLOCK_TRANSACTIONS {
        return Err(block_size_error(format!(
            "block has {} transactions, maximum {MAX_BLOCK_TRANSACTIONS}",
            block.transactions.len()
        )));
    }
    if block_consensus_size_within(block, MAX_BLOCK_CONSENSUS_BYTES).is_none() {
        return Err(block_size_error(format!(
            "block consensus size exceeds maximum {MAX_BLOCK_CONSENSUS_BYTES}"
        )));
    }
    if let Some(field) = block_strings(block).find(|value| !is_wire_safe_string(value)) {
        let shown: String = field.chars().take(16).collect();
        return Err(block_size_error(format!(
            "block contains a string field that is not printable ASCII without quote or backslash: {shown:?}"
        )));
    }
    Ok(())
}

/// Longest prefix of `candidates` (in their given, dependency-respecting
/// order) that fits the budget together with `base`, a block template that
/// already holds its header, hash and coinbase. Numbers are fixed-width in
/// the consensus size, so later changes to amounts, nonce or merkle root
/// (same length) do not change the result. A candidate that is not
/// wire-safe ends the prefix, so the template never includes a transaction
/// whose block would be invalid.
pub fn block_budget_prefix_len(base: &Block, candidates: &[Transaction]) -> usize {
    let mut size = block_consensus_size(base);
    for (index, transaction) in candidates.iter().enumerate() {
        let wire_safe = transaction_is_wire_safe(transaction);
        let count = base.transactions.len().saturating_add(index);
        let next_size = MAX_BLOCK_CONSENSUS_BYTES
            .checked_sub(size)
            .and_then(|room| transaction_consensus_size_within(transaction, room))
            .map(|added| size + added);
        let Some(next_size) = next_size.filter(|_| wire_safe && count < MAX_BLOCK_TRANSACTIONS)
        else {
            return index;
        };
        size = next_size;
    }
    candidates.len()
}

/// Template selection: walk `candidates` in their given dependency order and
/// keep transactions while the block stays within the budget together with
/// `base` (header, hash and coinbase already in place). A transaction that
/// is not wire-safe is skipped together with every later candidate that
/// spends one of its outputs, so one such transaction cannot stall the
/// selection of unrelated ones. Selection stops at the first transaction
/// that no longer fits the count or size budget; everything after it waits
/// for a later block.
pub fn select_within_block_budget(base: &Block, candidates: &[Transaction]) -> Vec<Transaction> {
    select_within_block_budget_if(base, candidates, |_| true)
}

/// Apply an additional candidate-local eligibility check after the wire and
/// remaining-budget checks. A rejected candidate uses no budget. Its children
/// are evaluated against the caller's working state rather than implicitly
/// accepted or rejected based on the mempool alone.
pub(crate) fn select_within_block_budget_if(
    base: &Block,
    candidates: &[Transaction],
    mut eligible: impl FnMut(&Transaction) -> bool,
) -> Vec<Transaction> {
    let mut size = block_consensus_size(base);
    let mut count = base.transactions.len();
    let mut skipped = std::collections::HashSet::<&str>::new();
    let mut selected = Vec::new();
    for transaction in candidates {
        let spends_skipped = transaction
            .inputs
            .iter()
            .any(|input| skipped.contains(input.previous_output.txid.as_str()));
        if spends_skipped || !transaction_is_wire_safe(transaction) {
            skipped.insert(transaction.txid.as_str());
            continue;
        }
        if count >= MAX_BLOCK_TRANSACTIONS {
            break;
        }
        let Some(added) = MAX_BLOCK_CONSENSUS_BYTES
            .checked_sub(size)
            .and_then(|room| transaction_consensus_size_within(transaction, room))
        else {
            break;
        };
        if !eligible(transaction) {
            continue;
        }
        let next_size = size + added;
        count += 1;
        size = next_size;
        selected.push(transaction.clone());
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::canonical_transaction_bytes;
    use crate::types::{canonical_block_header_bytes, OutPoint, TxInput, TxOutput};

    /// Reference size from the allocating canonical encoders.
    fn reference_transaction_size(transaction: &Transaction) -> usize {
        canonical_transaction_bytes(transaction).len() + 4 + transaction.txid.len()
    }

    fn reference_block_size(block: &Block) -> usize {
        canonical_block_header_bytes(&block.header).len()
            + 4
            + block.hash.len()
            + block
                .transactions
                .iter()
                .map(reference_transaction_size)
                .sum::<usize>()
    }

    #[test]
    fn arithmetic_sizes_match_the_canonical_encoders() {
        let mut header = header();
        for parents in [0usize, 1, 7] {
            header.parents = (0..parents).map(|i| format!("{i:064x}")).collect();
            for shape in [(0, 0, 0), (1, 1, 0), (1, 2, 40), (5, 3, 300), (0, 9, 1)] {
                let mut candidate =
                    block((0..4).map(|i| tx(i, shape.0, shape.1, shape.2)).collect());
                candidate.header = header.clone();
                let expected = reference_block_size(&candidate);
                assert_eq!(
                    block_consensus_size(&candidate),
                    expected,
                    "{parents} {shape:?}"
                );
                assert_eq!(
                    block_consensus_size_within(&candidate, expected),
                    Some(expected)
                );
                assert_eq!(block_consensus_size_within(&candidate, expected - 1), None);
                for transaction in &candidate.transactions {
                    assert_eq!(
                        transaction_consensus_size_within(transaction, usize::MAX),
                        Some(reference_transaction_size(transaction))
                    );
                }
            }
        }
    }

    #[test]
    fn budget_applies_only_from_block_header_protocol_v2() {
        let state = crate::genesis::init_chain_state("pulsedag-testnet".into());
        let legacy = crate::ProtocolActivationIdentity::legacy_from_state(&state);
        let activated = crate::ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            crate::GHOSTDAG_V1_ORDERING_VERSION,
        );
        assert!(!block_size_budget_applies(&legacy));
        assert!(block_size_budget_applies(&activated));
        let mut over = block(vec![tx(0, 1, 1, 8)]);
        over.transactions[0].outputs[0].address.push('"');
        assert!(validate_block_size_budget_for_protocol(&over, &legacy).is_ok());
        assert!(validate_block_size_budget_for_protocol(&over, &activated).is_err());
    }

    fn header() -> BlockHeader {
        BlockHeader {
            version: 1,
            parents: vec!["ab".repeat(32)],
            timestamp: 1_700_000_000,
            difficulty: 0x207f_ffff,
            nonce: 9,
            merkle_root: "cd".repeat(32),
            state_root: "ef".repeat(32),
            blue_score: 3,
            height: 3,
        }
    }

    fn tx(i: u64, inputs: usize, outputs: usize, text: usize) -> Transaction {
        Transaction {
            txid: format!("{i:064x}"),
            version: 1,
            inputs: (0..inputs)
                .map(|n| TxInput {
                    previous_output: OutPoint {
                        txid: format!("{n:064x}"),
                        index: n as u32,
                    },
                    public_key: "a".repeat(text),
                    signature: "b".repeat(text * 2),
                })
                .collect(),
            outputs: (0..outputs)
                .map(|n| TxOutput {
                    address: "c".repeat(text),
                    amount: 1_000 + n as u64,
                })
                .collect(),
            fee: 10,
            nonce: i,
        }
    }

    fn block(transactions: Vec<Transaction>) -> Block {
        Block {
            hash: "00".repeat(32),
            header: header(),
            transactions,
        }
    }

    #[test]
    fn typical_blocks_pass_and_limits_are_enforced() {
        let typical = block((0..300).map(|i| tx(i, 1, 2, 64)).collect());
        assert!(validate_block_size_budget(&typical).is_ok());

        let too_many = block(
            (0..=MAX_BLOCK_TRANSACTIONS as u64)
                .map(|i| tx(i, 0, 0, 0))
                .collect(),
        );
        assert!(block_consensus_size(&too_many) <= MAX_BLOCK_CONSENSUS_BYTES);
        assert!(validate_block_size_budget(&too_many).is_err());

        let too_big = block(vec![tx(0, 1, 1, MAX_BLOCK_CONSENSUS_BYTES)]);
        assert!(validate_block_size_budget(&too_big).is_err());
    }

    #[test]
    fn every_string_field_must_be_wire_safe() {
        assert!(is_wire_safe_string("pulse1abc-_./ ~"));
        for bad in ["\"", "\\", "\n", "\u{7f}", "é", "\u{0}"] {
            assert!(!is_wire_safe_string(bad), "{bad:?}");
        }
        type Mutate = fn(&mut Block);
        let cases: [Mutate; 9] = [
            |b| b.hash.push('"'),
            |b| b.header.parents[0].push('\\'),
            |b| b.header.merkle_root.push('\n'),
            |b| b.header.state_root.push('é'),
            |b| b.transactions[0].txid.push('\u{1}'),
            |b| b.transactions[0].inputs[0].previous_output.txid.push('"'),
            |b| b.transactions[0].inputs[0].public_key.push('\t'),
            |b| b.transactions[0].inputs[0].signature.push('\u{7f}'),
            |b| b.transactions[0].outputs[0].address.push('\\'),
        ];
        for mutate in cases {
            let mut candidate = block(vec![tx(0, 1, 1, 8)]);
            assert!(validate_block_size_budget(&candidate).is_ok());
            mutate(&mut candidate);
            assert!(validate_block_size_budget(&candidate).is_err());
        }
    }

    fn json_len<T: serde::Serialize>(value: &T) -> usize {
        serde_json::to_vec(value).expect("serialize").len()
    }

    /// Measured from serde_json itself: structural JSON bytes of an element
    /// with every string empty, every number zero and no children, its
    /// canonical bytes in that state, and the most its numbers can add.
    struct ElementCost {
        json_structure: usize,
        canonical_min: usize,
        number_excess: usize,
        list_separator: usize,
    }

    impl ElementCost {
        fn excess(&self) -> usize {
            (self.json_structure + self.number_excess + self.list_separator)
                .saturating_sub(self.canonical_min)
        }
    }

    // Digits beyond the single "0" of a zero value.
    const U64_EXCESS: usize = 19;
    const U32_EXCESS: usize = 9;

    fn empty_tx() -> Transaction {
        Transaction {
            txid: String::new(),
            version: 0,
            inputs: Vec::new(),
            outputs: Vec::new(),
            fee: 0,
            nonce: 0,
        }
    }

    fn empty_input() -> TxInput {
        TxInput {
            previous_output: OutPoint {
                txid: String::new(),
                index: 0,
            },
            public_key: String::new(),
            signature: String::new(),
        }
    }

    fn empty_output() -> TxOutput {
        TxOutput {
            address: String::new(),
            amount: 0,
        }
    }

    fn empty_header() -> BlockHeader {
        BlockHeader {
            version: 0,
            parents: Vec::new(),
            timestamp: 0,
            difficulty: 0,
            nonce: 0,
            merkle_root: String::new(),
            state_root: String::new(),
            blue_score: 0,
            height: 0,
        }
    }

    fn element_costs() -> Vec<(&'static str, ElementCost)> {
        let tx = empty_tx();
        vec![
            (
                "transaction",
                ElementCost {
                    json_structure: json_len(&tx),
                    canonical_min: reference_transaction_size(&tx),
                    number_excess: U32_EXCESS + 2 * U64_EXCESS,
                    list_separator: 1,
                },
            ),
            (
                "input",
                ElementCost {
                    json_structure: json_len(&empty_input()),
                    canonical_min: crate::tx::canonical_tx_input_bytes(&empty_input()).len(),
                    number_excess: U32_EXCESS,
                    list_separator: 1,
                },
            ),
            (
                "output",
                ElementCost {
                    json_structure: json_len(&empty_output()),
                    canonical_min: crate::tx::canonical_tx_output_bytes(&empty_output()).len(),
                    number_excess: U64_EXCESS,
                    list_separator: 1,
                },
            ),
        ]
    }

    /// Fixed JSON cost of one block wrapper plus header with empty strings,
    /// zero numbers and no parents, beyond its minimum canonical size.
    fn wrapper_excess() -> usize {
        let wrapper = Block {
            hash: String::new(),
            header: empty_header(),
            transactions: Vec::new(),
        };
        (json_len(&wrapper) + 2 * U32_EXCESS + 4 * U64_EXCESS)
            .saturating_sub(block_consensus_size(&wrapper))
            // A parent string costs len + 3 in JSON (quotes and comma) and
            // len + 4 canonically, so parents add no excess.
            + 1
    }

    #[test]
    fn wire_json_bound_covers_every_budget_block() {
        let costs = element_costs();
        let mut worst_ratio = 0f64;
        for (name, cost) in &costs {
            assert!(cost.canonical_min > 0, "{name}");
            let ratio = cost.excess() as f64 / cost.canonical_min as f64;
            worst_ratio = worst_ratio.max(ratio);
        }
        let bound = (MAX_BLOCK_CONSENSUS_BYTES as f64 * (1.0 + worst_ratio)).ceil() as usize
            + wrapper_excess();
        assert!(
            bound <= MAX_BLOCK_WIRE_JSON_BYTES,
            "derived bound {bound} exceeds MAX_BLOCK_WIRE_JSON_BYTES {MAX_BLOCK_WIRE_JSON_BYTES}"
        );
    }

    /// Adversarial shapes at the budget: they pass validation and their
    /// actual JSON stays within the bound.
    #[test]
    fn adversarial_budget_blocks_fit_the_wire_bound() {
        let max_u64 = |mut t: Transaction| {
            t.fee = u64::MAX;
            t.nonce = u64::MAX;
            t.version = u32::MAX;
            for input in &mut t.inputs {
                input.previous_output.index = u32::MAX;
            }
            for output in &mut t.outputs {
                output.amount = u64::MAX;
            }
            t
        };
        let shapes: Vec<Box<dyn Fn(u64) -> Transaction>> = vec![
            Box::new(|i| max_u64(tx(i, 1, 2, 64))),
            Box::new(|i| {
                max_u64(Transaction {
                    txid: String::new(),
                    ..tx(i, 0, 0, 0)
                })
            }),
            Box::new(|i| {
                let mut t = max_u64(tx(i, 64, 0, 0));
                t.txid.clear();
                for input in &mut t.inputs {
                    input.previous_output.txid.clear();
                }
                t
            }),
            Box::new(|i| {
                let mut t = max_u64(tx(i, 0, 128, 0));
                t.txid.clear();
                t
            }),
        ];
        for shape in shapes {
            let mut transactions = Vec::new();
            let base = block(Vec::new());
            loop {
                let next = shape(transactions.len() as u64);
                if block_budget_prefix_len(
                    &Block {
                        transactions: transactions.clone(),
                        ..base.clone()
                    },
                    std::slice::from_ref(&next),
                ) == 0
                {
                    break;
                }
                transactions.push(next);
            }
            let full = Block {
                transactions,
                ..base.clone()
            };
            assert!(validate_block_size_budget(&full).is_ok());
            assert!(json_len(&full) <= MAX_BLOCK_WIRE_JSON_BYTES);
        }
    }

    fn assert_budget_rejection(result: Result<(), PulseError>, path: &str) {
        match result {
            Err(PulseError::InvalidBlock(message)) => assert!(
                message.contains("maximum") || message.contains("printable ASCII"),
                "{path}: unexpected rejection {message}"
            ),
            other => panic!("{path}: expected a size-budget rejection, got {other:?}"),
        }
    }

    fn is_budget_rejection(result: &Result<(), PulseError>) -> bool {
        matches!(result, Err(PulseError::InvalidBlock(message))
            if message.contains("maximum") || message.contains("printable ASCII"))
    }

    /// The budget is enforced by every activated-v2 block validation path
    /// (shared by the monetary-v3 paths), before any check that needs chain
    /// context, and is not applied by legacy v1 validation.
    #[test]
    fn budget_is_enforced_by_activated_v2_paths_and_not_by_legacy_v1() {
        let legacy_state = crate::genesis::init_chain_state("pulsedag-testnet".into());
        let v2_state = crate::genesis::init_chain_state("pulsedag-testnet-v2".into());
        let identity = crate::ProtocolActivationIdentity::activated_v2(
            v2_state.chain_id.clone(),
            v2_state.dag.genesis_hash.clone(),
            crate::GHOSTDAG_V1_ORDERING_VERSION,
        );
        let too_many = block(
            (0..=MAX_BLOCK_TRANSACTIONS as u64)
                .map(|i| tx(i, 0, 0, 0))
                .collect(),
        );
        let too_large = block(vec![tx(0, 1, 1, MAX_BLOCK_CONSENSUS_BYTES)]);
        let mut unsafe_string = block(vec![tx(0, 1, 1, 8)]);
        unsafe_string.transactions[0].outputs[0].address.push('"');
        for candidate in [&too_many, &too_large, &unsafe_string] {
            let legacy = crate::validation::validate_block(candidate, &legacy_state);
            assert!(
                !is_budget_rejection(&legacy),
                "legacy v1 applied the budget: {legacy:?}"
            );
            assert_budget_rejection(
                crate::network_block_v2::validate_network_block_envelope(
                    candidate, &v2_state, &identity,
                ),
                "activated-v2 network block",
            );
            assert_budget_rejection(
                crate::mined_block_v2::validate_mined_block_envelope(
                    candidate, &v2_state, &identity,
                ),
                "activated-v2 mined block",
            );
        }
    }

    mod monetary_v3 {
        use super::*;
        use crate::{
            accept::AcceptSource, build_monetary_mining_template_v3, compute_block_hash_v2,
            compute_txid_v2, current_ts, finalize_monetary_mining_template_v3,
            genesis_v3::init_chain_state_v3, monetary_v3::MonetaryCadenceSegment,
            network_block_v2::ActivatedV2P2pDisposition, ordering_v2::GHOSTDAG_V1_ORDERING_VERSION,
            ChainState, ProtocolActivationIdentity, TRANSACTION_VERSION_V2,
        };

        const ONE_SECOND: [MonetaryCadenceSegment; 1] = [MonetaryCadenceSegment {
            activation_score: 0,
            target_interval_ns: 1_000_000_000,
        }];

        fn setup(name: &str) -> (ChainState, ProtocolActivationIdentity, u64) {
            let frozen_ts = current_ts().saturating_sub(10).max(1);
            let state = init_chain_state_v3(name.into(), frozen_ts).unwrap();
            let identity = ProtocolActivationIdentity::activated_v2(
                state.chain_id.clone(),
                state.dag.genesis_hash.clone(),
                GHOSTDAG_V1_ORDERING_VERSION,
            );
            let timestamp = state.dag.blocks[&state.dag.genesis_hash]
                .header
                .timestamp
                .saturating_add(1);
            (state, identity, timestamp)
        }

        fn ordinary(i: u64, chain_id: &str) -> Transaction {
            let mut transaction = tx(i, 1, 2, 64);
            transaction.version = TRANSACTION_VERSION_V2;
            transaction.fee = 1;
            transaction.txid = compute_txid_v2(&transaction, chain_id).unwrap();
            transaction
        }

        /// A finalized v3 candidate (valid reward claim, real roots and
        /// hash) with `extra` ordinary transactions appended after the fact.
        fn over_budget_candidate(
            state: &ChainState,
            identity: &ProtocolActivationIdentity,
            timestamp: u64,
        ) -> Block {
            let template = build_monetary_mining_template_v3(
                state,
                identity,
                &ONE_SECOND,
                "pulse1monetaryminer",
                1,
                timestamp,
                vec![],
            )
            .unwrap();
            let mut block =
                finalize_monetary_mining_template_v3(state, identity, &ONE_SECOND, &template)
                    .unwrap()
                    .block;
            block.transactions.extend(
                (0..MAX_BLOCK_TRANSACTIONS as u64).map(|i| ordinary(i, &identity.chain_id)),
            );
            block.header.merkle_root = crate::types::compute_merkle_root(&block.transactions);
            block.hash = compute_block_hash_v2(&block.header, &identity.chain_id).unwrap();
            block
        }

        /// Finalized v3 candidate with `extra` ordinary records appended
        /// and, if `pad_to` is set, the last record's address padded so the
        /// block's consensus size is exactly `pad_to`.
        fn candidate_with(
            state: &ChainState,
            identity: &ProtocolActivationIdentity,
            timestamp: u64,
            extra: usize,
            pad_to: Option<usize>,
        ) -> Block {
            let mut block = over_budget_candidate(state, identity, timestamp);
            block.transactions.truncate(1 + extra);
            if pad_to.is_none() {
                // Minimal records, so only the count limit is in play.
                for record in &mut block.transactions[1..] {
                    record.inputs.truncate(1);
                    record.inputs[0].public_key.clear();
                    record.inputs[0].signature.clear();
                    record.outputs.clear();
                    record.txid = compute_txid_v2(record, &identity.chain_id).unwrap();
                }
                assert!(block_consensus_size(&block) <= MAX_BLOCK_CONSENSUS_BYTES);
            }
            if let Some(target) = pad_to {
                let last = block.transactions.len() - 1;
                let current = block_consensus_size(&block);
                assert!(current <= target, "{current} > {target}");
                block.transactions[last].outputs[0]
                    .address
                    .push_str(&"a".repeat(target - current));
                block.transactions[last].txid =
                    compute_txid_v2(&block.transactions[last], &identity.chain_id).unwrap();
                assert_eq!(block_consensus_size(&block), target);
            }
            block.header.merkle_root = crate::types::compute_merkle_root(&block.transactions);
            block.hash = compute_block_hash_v2(&block.header, &identity.chain_id).unwrap();
            block
        }

        fn is_budget_error(message: &str) -> bool {
            message.contains("maximum") || message.contains("printable ASCII")
        }

        /// Exact-limit blocks pass the budget and fail only later (here on
        /// PoW or transaction validity); one more record or byte is a budget
        /// rejection. Neither mutates state, persists or broadcasts.
        #[test]
        fn monetary_v3_mined_and_p2p_paths_hold_the_exact_boundary() {
            let (mut state, identity, timestamp) = setup("monetary-v3-block-budget-boundary");
            let cases = [
                ("count at limit", MAX_BLOCK_TRANSACTIONS - 1, None, false),
                ("count + 1", MAX_BLOCK_TRANSACTIONS, None, true),
                ("bytes at limit", 1, Some(MAX_BLOCK_CONSENSUS_BYTES), false),
                ("bytes + 1", 1, Some(MAX_BLOCK_CONSENSUS_BYTES + 1), true),
            ];
            for (name, extra, pad_to, over) in cases {
                let block = candidate_with(&state, &identity, timestamp, extra, pad_to);
                assert_eq!(validate_block_size_budget(&block).is_err(), over, "{name}");
                let before = bincode::serialize(&state).unwrap();

                let prepared = crate::prepare_monetary_v3_p2p_block_state(
                    &block,
                    &state,
                    &identity,
                    &ONE_SECOND,
                );
                let message = prepared.err().map(|e| e.to_string()).unwrap_or_default();
                assert_eq!(is_budget_error(&message), over, "{name} p2p: {message}");
                assert!(
                    !message.is_empty(),
                    "{name}: unmined candidate must not be accepted"
                );

                let mut persisted = false;
                let mined = crate::accept_monetary_v3_mined_block_atomically(
                    block,
                    &mut state,
                    AcceptSource::Rpc,
                    &identity,
                    &ONE_SECOND,
                    |_, _| {
                        persisted = true;
                        Ok(())
                    },
                    |_| Ok(()),
                );
                let message = mined.err().map(|e| e.to_string()).unwrap_or_default();
                assert_eq!(is_budget_error(&message), over, "{name} mined: {message}");
                assert!(!persisted, "{name}");
                assert_eq!(bincode::serialize(&state).unwrap(), before, "{name}");
            }
        }

        #[test]
        fn monetary_v3_template_selection_stays_within_the_budget() {
            let (state, identity, timestamp) = setup("monetary-v3-block-budget-template");
            let candidates: Vec<_> = (0..3_000)
                .map(|i| ordinary(i, &identity.chain_id))
                .collect();
            let template = build_monetary_mining_template_v3(
                &state,
                &identity,
                &ONE_SECOND,
                "pulse1monetaryminer",
                1,
                timestamp,
                candidates.clone(),
            )
            .unwrap();
            let included = template.transactions.len() - 1;
            assert!(included > 0 && included < candidates.len(), "{included}");
            let txids =
                |txs: &[Transaction]| txs.iter().map(|t| t.txid.clone()).collect::<Vec<_>>();
            assert_eq!(
                txids(&template.transactions[1..]),
                txids(&candidates[..included])
            );
            assert_eq!(template.eligible_fees_atoms, included as u64);
            // The block finalized from this template, with real-length roots
            // and hash, is within budget; one more transaction would not be.
            let mut block = Block {
                hash: String::new(),
                header: BlockHeader {
                    version: crate::protocol::BLOCK_HEADER_VERSION_V2,
                    parents: template.parents.clone(),
                    timestamp,
                    difficulty: template.difficulty,
                    nonce: u64::MAX,
                    merkle_root: template.merkle_root.clone(),
                    state_root: "ab".repeat(32),
                    blue_score: template.blue_score,
                    height: template.height,
                },
                transactions: template.transactions.clone(),
            };
            block.hash = compute_block_hash_v2(&block.header, &identity.chain_id).unwrap();
            validate_block_size_budget(&block).unwrap();
            block.transactions.push(candidates[included].clone());
            assert!(validate_block_size_budget(&block).is_err());
        }

        #[test]
        fn monetary_v3_mined_submission_rejects_over_budget_blocks_before_persisting() {
            let (mut state, identity, timestamp) = setup("monetary-v3-block-budget-mined");
            let block = over_budget_candidate(&state, &identity, timestamp);
            let before = bincode::serialize(&state).unwrap();
            let mut persisted = false;
            let error = crate::accept_monetary_v3_mined_block_atomically(
                block,
                &mut state,
                AcceptSource::Rpc,
                &identity,
                &ONE_SECOND,
                |_, _| {
                    persisted = true;
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap_err();
            assert!(error.to_string().contains("maximum"), "{error}");
            assert!(!persisted);
            assert_eq!(bincode::serialize(&state).unwrap(), before);
        }

        #[test]
        fn monetary_v3_p2p_paths_reject_over_budget_blocks() {
            let (mut state, identity, timestamp) = setup("monetary-v3-block-budget-p2p");
            let block = over_budget_candidate(&state, &identity, timestamp);
            match crate::preflight_monetary_v3_p2p_block(&block, &state, &identity, &ONE_SECOND) {
                ActivatedV2P2pDisposition::Rejected(
                    crate::accept::BlockAcceptanceResult::Malformed,
                ) => {}
                other => panic!("expected a malformed-block rejection, got {other:?}"),
            }
            let error =
                crate::prepare_monetary_v3_p2p_block_state(&block, &state, &identity, &ONE_SECOND)
                    .unwrap_err();
            assert!(error.to_string().contains("maximum"), "{error}");
            let before = bincode::serialize(&state).unwrap();
            let accepted = crate::accept_monetary_v3_p2p_block_atomically(
                block,
                &mut state,
                AcceptSource::P2p,
                &identity,
                &ONE_SECOND,
                |_, _| panic!("over-budget block persisted"),
                |_| panic!("over-budget block broadcast"),
            )
            .unwrap();
            assert_eq!(
                accepted.result,
                crate::accept::BlockAcceptanceResult::Malformed
            );
            assert!(!accepted.persisted && !accepted.broadcast);
            assert_eq!(bincode::serialize(&state).unwrap(), before);
        }
    }

    /// Historical compatibility: a legacy v1 block that breaks every budget
    /// rule (non-wire-safe string, consensus size over the limit) is still
    /// accepted and replayed on a legacy chain.
    #[test]
    fn legacy_chain_accepts_a_block_outside_the_budget() {
        use crate::accept::{accept_block, AcceptSource};
        let mut state = crate::genesis::init_chain_state("legacy-budget-history".into());
        let miner = format!("miner\"{}", "a".repeat(MAX_BLOCK_CONSENSUS_BYTES));
        let parents = vec![state.dag.genesis_hash.clone()];
        let txs = vec![crate::build_coinbase_transaction(&miner, 50, 1)];
        let difficulty = crate::expected_difficulty(&state);
        let mut block = crate::mining::build_candidate_block(parents, 1, difficulty, txs);
        crate::refresh_block_consensus_ids_with_state(&mut block, &state).unwrap();
        let (header, mined, _, _) = crate::dev_mine_header(block.header.clone(), 400_000);
        assert!(mined);
        block.header = header;
        crate::refresh_block_consensus_ids(&mut block);
        assert!(validate_block_size_budget(&block).is_err());

        accept_block(block.clone(), &mut state, AcceptSource::P2p).unwrap();
        assert!(state.dag.blocks.contains_key(&block.hash));
        // Full legacy replay from genesis reproduces the same UTXO set.
        let rebuilt = crate::apply::rebuild_state_from_ordered_dag(&state).unwrap();
        assert_eq!(rebuilt.diagnostics.state_root, block.header.state_root);
        assert_eq!(rebuilt.utxo.utxos.len(), state.utxo.utxos.len());
    }

    #[test]
    fn protocol_mempool_never_admits_transactions_no_block_can_contain() {
        use crate::accept::{
            accept_transaction_with_result, accept_transaction_with_result_for_protocol,
            AcceptSource, TxAcceptanceResult,
        };
        let mut state = crate::genesis::init_chain_state("pulsedag-testnet".into());
        let identity = crate::ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            crate::GHOSTDAG_V1_ORDERING_VERSION,
        );
        let mut unsafe_tx = tx(7, 1, 1, 8);
        unsafe_tx.version = crate::TRANSACTION_VERSION_V2;
        unsafe_tx.outputs[0].address.push('"');
        unsafe_tx.txid = crate::tx::compute_txid_v2(&unsafe_tx, &identity.chain_id).unwrap();
        let result = accept_transaction_with_result_for_protocol(
            unsafe_tx.clone(),
            &mut state,
            AcceptSource::P2p,
            &identity,
        );
        assert!(
            matches!(&result, TxAcceptanceResult::Invalid(reason) | TxAcceptanceResult::Rejected(reason)
                if reason.contains("printable ASCII")),
            "{result:?}"
        );
        assert!(!state.mempool.transactions.contains_key(&unsafe_tx.txid));
        assert!(!state
            .mempool
            .orphan_transactions
            .contains_key(&unsafe_tx.txid));

        // Legacy v1 admission is unchanged by the budget.
        let mut legacy_tx = tx(8, 1, 1, 8);
        legacy_tx.outputs[0].address.push('"');
        legacy_tx.txid = crate::tx::compute_txid(&legacy_tx);
        let result = accept_transaction_with_result(legacy_tx, &mut state, AcceptSource::P2p);
        assert!(
            !matches!(&result, TxAcceptanceResult::Invalid(reason) | TxAcceptanceResult::Rejected(reason)
                if reason.contains("printable ASCII")),
            "{result:?}"
        );
    }

    #[test]
    fn selection_skips_unsafe_transactions_and_their_descendants_only() {
        let base = block(vec![tx(u64::MAX, 0, 1, 40)]);
        let mut unsafe_parent = tx(1, 1, 1, 8);
        unsafe_parent.outputs[0].address.push('"');
        let mut child = tx(2, 1, 1, 8);
        child.inputs[0].previous_output.txid = unsafe_parent.txid.clone();
        let mut grandchild = tx(3, 1, 1, 8);
        grandchild.inputs[0].previous_output.txid = child.txid.clone();
        let unrelated_before = tx(4, 1, 1, 8);
        let unrelated_after = tx(5, 1, 1, 8);
        let candidates = vec![
            unrelated_before.clone(),
            unsafe_parent,
            child,
            grandchild,
            unrelated_after.clone(),
        ];
        let selected: Vec<_> = select_within_block_budget(&base, &candidates)
            .into_iter()
            .map(|t| t.txid)
            .collect();
        assert_eq!(selected, vec![unrelated_before.txid, unrelated_after.txid]);

        // Budget limits still stop the selection.
        let many: Vec<_> = (0..2_000).map(|i| tx(i, 0, 0, 0)).collect();
        assert_eq!(
            select_within_block_budget(&base, &many).len(),
            MAX_BLOCK_TRANSACTIONS - 1
        );
        let big: Vec<_> = (0..2_000).map(|i| tx(i, 1, 2, 64)).collect();
        let mut fitted = base.clone();
        fitted
            .transactions
            .extend(select_within_block_budget(&base, &big));
        assert!(fitted.transactions.len() < big.len());
        assert!(validate_block_size_budget(&fitted).is_ok());
    }

    #[test]
    fn template_prefix_stops_at_count_size_and_unsafe_transactions() {
        let base = block(vec![tx(u64::MAX, 0, 1, 40)]);
        let many: Vec<_> = (0..2_000).map(|i| tx(i, 0, 0, 0)).collect();
        assert_eq!(
            block_budget_prefix_len(&base, &many),
            MAX_BLOCK_TRANSACTIONS - 1
        );

        let big: Vec<_> = (0..2_000).map(|i| tx(i, 1, 2, 64)).collect();
        let n = block_budget_prefix_len(&base, &big);
        assert!(n < big.len());
        let mut fitted = base.clone();
        fitted.transactions.extend(big[..n].iter().cloned());
        assert!(validate_block_size_budget(&fitted).is_ok());
        fitted.transactions.push(big[n].clone());
        assert!(validate_block_size_budget(&fitted).is_err());

        let mut unsafe_tx = tx(5, 1, 1, 8);
        unsafe_tx.outputs[0].address.push('"');
        let candidates = vec![tx(1, 1, 1, 8), unsafe_tx, tx(2, 1, 1, 8)];
        assert_eq!(block_budget_prefix_len(&base, &candidates), 1);
    }
}
