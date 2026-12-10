//! Allocation evidence for the inbound bounds (#1683 follow-up).
//!
//! A counting global allocator measures, for blocks at the consensus budget
//! in several adversarial shapes and in both block envelopes:
//! - the peak heap that decoding one inbound message allocates on top of the
//!   message bytes themselves, as a multiple of the message size;
//! - the heap that the decoded block keeps while it waits in the inbound
//!   queue, against the queue's accounting weight for it.
//!
//! Everything runs in one test so no other test allocates concurrently.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use pulsedag_core::block_size::{
    block_budget_prefix_len, validate_block_size_budget, MAX_BLOCK_WIRE_JSON_BYTES,
};
use pulsedag_core::types::{Block, BlockHeader, OutPoint, Transaction, TxInput, TxOutput};
use pulsedag_p2p::messages::NetworkMessage;
use pulsedag_p2p::{
    inbound_event_weight, inbound_message_size_allowed, InboundEvent, MAX_GOSSIP_MESSAGE_BYTES,
    MAX_INBOUND_QUEUED_WEIGHT,
};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::SeqCst) + layout.size();
            PEAK.fetch_max(now, Ordering::SeqCst);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            if new_size >= layout.size() {
                let grow = new_size - layout.size();
                let now = CURRENT.fetch_add(grow, Ordering::SeqCst) + grow;
                PEAK.fetch_max(now, Ordering::SeqCst);
            } else {
                CURRENT.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn header() -> BlockHeader {
    BlockHeader {
        version: 1,
        parents: vec!["ab".repeat(32)],
        timestamp: 1_700_000_000,
        difficulty: 0x207f_ffff,
        nonce: u64::MAX,
        merkle_root: "cd".repeat(32),
        state_root: "ef".repeat(32),
        blue_score: u64::MAX,
        height: u64::MAX,
    }
}

fn budget_block(make: impl Fn(u64) -> Transaction) -> Block {
    let mut block = Block {
        hash: "00".repeat(32),
        header: header(),
        transactions: Vec::new(),
    };
    loop {
        let next = make(block.transactions.len() as u64);
        if block_budget_prefix_len(&block, std::slice::from_ref(&next)) == 0 {
            break;
        }
        block.transactions.push(next);
    }
    validate_block_size_budget(&block).expect("within budget");
    block
}

/// Many empty strings and maximal numbers: the most JSON and the most
/// small allocations per consensus byte.
fn many_empty_inputs(i: u64) -> Transaction {
    Transaction {
        txid: String::new(),
        version: u32::MAX,
        inputs: (0..64)
            .map(|_| TxInput {
                previous_output: OutPoint {
                    txid: String::new(),
                    index: u32::MAX,
                },
                public_key: String::new(),
                signature: String::new(),
            })
            .collect(),
        outputs: Vec::new(),
        fee: u64::MAX,
        nonce: i,
    }
}

/// Minimal transactions: the most transactions per block.
fn empty_transaction(i: u64) -> Transaction {
    Transaction {
        txid: String::new(),
        version: 1,
        inputs: Vec::new(),
        outputs: Vec::new(),
        fee: 0,
        nonce: i,
    }
}

/// Many one-byte strings: one allocation per string.
fn many_short_strings(i: u64) -> Transaction {
    Transaction {
        txid: "t".into(),
        version: 1,
        inputs: (0..32)
            .map(|_| TxInput {
                previous_output: OutPoint {
                    txid: "p".into(),
                    index: 0,
                },
                public_key: "k".into(),
                signature: "s".into(),
            })
            .collect(),
        outputs: (0..32)
            .map(|_| TxOutput {
                address: "a".into(),
                amount: 1,
            })
            .collect(),
        fee: 1,
        nonce: i,
    }
}

fn typical(i: u64) -> Transaction {
    Transaction {
        txid: format!("{i:064x}"),
        version: 1,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: format!("{:064x}", i + 1),
                index: 0,
            },
            public_key: "ab".repeat(32),
            signature: "12".repeat(64),
        }],
        outputs: vec![
            TxOutput {
                address: "pulse1".to_string() + &"cd".repeat(20),
                amount: 1_000_000 + i,
            },
            TxOutput {
                address: "pulse1".to_string() + &"ef".repeat(20),
                amount: 5_000,
            },
        ],
        fee: 100,
        nonce: i,
    }
}

/// One huge string field.
fn one_large_string(i: u64) -> Transaction {
    Transaction {
        txid: format!("{i:064x}"),
        version: 1,
        inputs: Vec::new(),
        outputs: vec![TxOutput {
            address: "a".repeat(200 * 1024),
            amount: 1,
        }],
        fee: 0,
        nonce: i,
    }
}

type Shape = fn(u64) -> Transaction;

/// Peak extra heap while decoding, and heap kept by the decoded block.
fn measure_decode(wire: &[u8]) -> (usize, usize, Block) {
    let before = CURRENT.load(Ordering::SeqCst);
    PEAK.store(before, Ordering::SeqCst);
    let message: NetworkMessage = serde_json::from_slice(wire).expect("decodes");
    let peak = PEAK.load(Ordering::SeqCst) - before;
    let block = match message {
        NetworkMessage::NewBlock { block, .. } => block,
        NetworkMessage::BlockData {
            block: Some(block), ..
        } => block,
        other => panic!("unexpected message {}", other.kind()),
    };
    let retained = CURRENT.load(Ordering::SeqCst).saturating_sub(before);
    (peak, retained, block)
}

#[test]
fn decode_peak_and_queued_heap_are_bounded_for_budget_blocks() {
    let shapes: [(&str, Shape); 5] = [
        ("many_empty_inputs", many_empty_inputs),
        ("empty_transaction", empty_transaction),
        ("many_short_strings", many_short_strings),
        ("typical", typical),
        ("one_large_string", one_large_string),
    ];
    let mut worst_decode_ratio = 0.0f64;
    let mut worst_decode_peak = 0usize;
    for (name, make) in shapes {
        let block = budget_block(make);
        let wires = [
            serde_json::to_vec(&NetworkMessage::NewBlock {
                chain_id: "testnet".into(),
                block: block.clone(),
            })
            .unwrap(),
            serde_json::to_vec(&NetworkMessage::BlockData {
                chain_id: "testnet".into(),
                block: Some(block.clone()),
                request_id: Some("r".repeat(64)),
                request_hash: Some(block.hash.clone()),
            })
            .unwrap(),
        ];
        drop(block);
        for wire in wires {
            assert!(wire.len() <= MAX_BLOCK_WIRE_JSON_BYTES + 512);
            assert!(inbound_message_size_allowed(&wire), "{name}");
            let (peak, retained, block) = measure_decode(&wire);
            let event = InboundEvent::Block {
                peer_id: None,
                block,
            };
            let weight = inbound_event_weight(&event);
            println!(
                "{name}: wire {} bytes, decode peak {peak} ({:.2}x wire), queued heap {retained}, weight {weight}",
                wire.len(),
                peak as f64 / wire.len() as f64
            );
            assert!(
                peak <= 2 * wire.len(),
                "{name}: decode peak {peak} exceeds twice the message size"
            );
            assert!(
                retained <= weight,
                "{name}: queued heap {retained} exceeds its accounting weight {weight}"
            );
            worst_decode_ratio = worst_decode_ratio.max(peak as f64 / wire.len() as f64);
            worst_decode_peak = worst_decode_peak.max(peak);
        }
    }
    // Decoding is a transient, one message at a time on the network task;
    // measured at under twice the message, so under twice the ceiling.
    let decode_bound = 2 * MAX_GOSSIP_MESSAGE_BYTES;
    println!(
        "worst decode peak {worst_decode_peak} ({worst_decode_ratio:.2}x wire); \
         bound {decode_bound}; queued-weight bound {MAX_INBOUND_QUEUED_WEIGHT}"
    );
    assert!(worst_decode_peak <= decode_bound);
}
