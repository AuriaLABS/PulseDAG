//! Consensus block-size budget for the legacy and activated-v2 block paths
//! (#1683).
//!
//! Blocks travel over the network as `serde_json` inside a gossipsub
//! message, and gossipsub drops any message above its `max_transmit_size`.
//! A valid block that does not fit can be accepted by the node that mined it
//! and never reach anyone else. This module bounds blocks in consensus so
//! that every valid block has a wire encoding of at most
//! [`MAX_BLOCK_WIRE_JSON_BYTES`], which the p2p layer uses as its message
//! limit.
//!
//! A block must satisfy all of:
//! - at most [`MAX_BLOCK_TRANSACTIONS`] transactions, coinbase included;
//! - [`block_consensus_size`] at most [`MAX_BLOCK_CONSENSUS_BYTES`]. The size
//!   is measured with the existing frozen canonical encodings
//!   (`canonical_block_header_bytes`, `canonical_transaction_bytes`, the
//!   latter for every transaction version), plus each length-prefixed txid
//!   and the length-prefixed block hash, which JSON also carries;
//! - every string field is printable ASCII other than `"` and `\`
//!   ([`is_wire_safe_string`]), so `serde_json` copies it byte for byte and
//!   JSON size is bounded by the canonical size (see
//!   [`MAX_BLOCK_WIRE_JSON_BYTES`]).
//!
//! The checks are syntactic and cheap, so they run before any other block
//! validation. They are not gated by height: a block above these limits
//! could never propagate on any existing network.

use crate::errors::PulseError;
use crate::tx::canonical_transaction_bytes;
use crate::types::{canonical_block_header_bytes, Block, Transaction};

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

fn transaction_consensus_size(transaction: &Transaction) -> usize {
    canonical_transaction_bytes(transaction)
        .len()
        .saturating_add(4)
        .saturating_add(transaction.txid.len())
}

/// Consensus size of `block`: canonical header, length-prefixed block hash,
/// and for each transaction its canonical bytes plus length-prefixed txid.
pub fn block_consensus_size(block: &Block) -> usize {
    canonical_block_header_bytes(&block.header)
        .len()
        .saturating_add(4)
        .saturating_add(block.hash.len())
        .saturating_add(
            block
                .transactions
                .iter()
                .map(transaction_consensus_size)
                .fold(0usize, usize::saturating_add),
        )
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
    if let Some(field) = block_strings(block).find(|value| !is_wire_safe_string(value)) {
        let shown: String = field.chars().take(16).collect();
        return Err(block_size_error(format!(
            "block contains a string field that is not printable ASCII without quote or backslash: {shown:?}"
        )));
    }
    let size = block_consensus_size(block);
    if size > MAX_BLOCK_CONSENSUS_BYTES {
        return Err(block_size_error(format!(
            "block consensus size {size} exceeds maximum {MAX_BLOCK_CONSENSUS_BYTES}"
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
        let wire_safe = is_wire_safe_string(&transaction.txid)
            && transaction.inputs.iter().all(|input| {
                is_wire_safe_string(&input.previous_output.txid)
                    && is_wire_safe_string(&input.public_key)
                    && is_wire_safe_string(&input.signature)
            })
            && transaction
                .outputs
                .iter()
                .all(|output| is_wire_safe_string(&output.address));
        let count = base.transactions.len().saturating_add(index);
        let next_size = size.saturating_add(transaction_consensus_size(transaction));
        if !wire_safe || count >= MAX_BLOCK_TRANSACTIONS || next_size > MAX_BLOCK_CONSENSUS_BYTES {
            return index;
        }
        size = next_size;
    }
    candidates.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BlockHeader, OutPoint, TxInput, TxOutput};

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
                    canonical_min: transaction_consensus_size(&tx),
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

    /// The budget is enforced by every live block validation path, before
    /// any check that needs chain context.
    #[test]
    fn every_live_validation_path_enforces_the_budget() {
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
        let mut unsafe_string = block(vec![tx(0, 1, 1, 8)]);
        unsafe_string.transactions[0].outputs[0].address.push('"');
        for candidate in [&too_many, &unsafe_string] {
            assert_budget_rejection(
                crate::validation::validate_block(candidate, &legacy_state),
                "legacy validate_block",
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
