//! Byte and queue bounds on the inbound network path (#1683 follow-up).
//!
//! Two bounds that apply before inbound work reaches the node:
//!
//! - **Pre-decode size by message kind.** Only the block-carrying message
//!   variants (`NewBlock`, `Block`, `BlockData`) may be as large as
//!   [`crate::MAX_GOSSIP_MESSAGE_BYTES`]. Every other message must fit in
//!   [`MAX_NON_BLOCK_MESSAGE_BYTES`], the 64 KiB libp2p gossipsub default
//!   that bounded every message before the transport ceiling was raised, so
//!   no message an existing peer could send is newly rejected. The variant is
//!   read from the leading `"type"` tag without decoding or allocating
//!   ([`peek_network_message_variant`]); a message whose tag is not the first
//!   member or is escaped gets the small limit. Block-carrying messages are
//!   always encoded directly by `serde_json`, which writes the tag first.
//! - **Bounded inbound event queue.** The channel from the network task to
//!   the node is accounted in events and in a byte weight
//!   ([`inbound_event_weight`]). Data events (blocks, transactions, header
//!   and inventory lists, sync wires) are refused once admitting them would
//!   exceed [`MAX_INBOUND_QUEUED_EVENTS`] or [`MAX_INBOUND_QUEUED_WEIGHT`];
//!   refused events are counted. Control events (peer connect/disconnect,
//!   direct GetBlock tickets, send failures, missing-data notices) have a
//!   separate budget of [`MAX_INBOUND_QUEUED_CONTROL_EVENTS`] and
//!   [`MAX_INBOUND_QUEUED_CONTROL_WEIGHT`], so data cannot starve them and
//!   unsolicited notices cannot grow the queue without bound. Both counters
//!   of a budget are checked and updated together under one lock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;

use pulsedag_core::types::{Block, Transaction, TxInput, TxOutput};

use crate::InboundEvent;

/// Largest inbound message of any kind other than a block-carrying one.
pub const MAX_NON_BLOCK_MESSAGE_BYTES: usize = 64 * 1024;

/// Most inbound events that may wait for the node at once.
pub const MAX_INBOUND_QUEUED_EVENTS: usize = 4096;

/// Most [`inbound_event_weight`] that may wait for the node at once.
pub const MAX_INBOUND_QUEUED_WEIGHT: usize = 64 * 1024 * 1024;

/// Most control events (see [`inbound_event_is_sheddable`]) that may wait at
/// once. Control events have their own budget so data cannot starve them,
/// and they are refused beyond it like data events.
pub const MAX_INBOUND_QUEUED_CONTROL_EVENTS: usize = 1024;

/// Most control-event weight that may wait at once.
pub const MAX_INBOUND_QUEUED_CONTROL_WEIGHT: usize = 8 * 1024 * 1024;

/// Fixed weight added to every event for its own allocation and bookkeeping.
pub const INBOUND_EVENT_OVERHEAD: usize = 256;

const LARGE_MESSAGE_VARIANTS: [&[u8]; 3] = [b"NewBlock", b"Block", b"BlockData"];

fn skip_json_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while matches!(bytes.get(index), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        index += 1;
    }
    index
}

fn read_plain_json_string(bytes: &[u8], index: usize) -> Option<(&[u8], usize)> {
    if bytes.get(index) != Some(&b'"') {
        return None;
    }
    let start = index + 1;
    let length = bytes.get(start..)?.iter().position(|byte| *byte == b'"')?;
    let value = &bytes[start..start + length];
    (!value.contains(&b'\\')).then_some((value, start + length + 1))
}

/// Variant of an internally tagged `NetworkMessage` (`#[serde(tag = "type")]`)
/// when the tag is the first member of the root object, as `serde_json`
/// writes it: `{"type":"NewBlock",...}`. Reads only the bytes up to the end
/// of the tag value. A tag written later in the object, or with escapes,
/// gives `None`, so the message gets the small limit.
pub fn peek_network_message_variant(bytes: &[u8]) -> Option<&[u8]> {
    let mut index = skip_json_whitespace(bytes, 0);
    if bytes.get(index) != Some(&b'{') {
        return None;
    }
    index = skip_json_whitespace(bytes, index + 1);
    let (key, after_key) = read_plain_json_string(bytes, index)?;
    if key != b"type" {
        return None;
    }
    index = skip_json_whitespace(bytes, after_key);
    if bytes.get(index) != Some(&b':') {
        return None;
    }
    index = skip_json_whitespace(bytes, index + 1);
    read_plain_json_string(bytes, index).map(|(variant, _)| variant)
}

/// Size limit for an inbound message, by its variant.
pub fn inbound_message_byte_limit(bytes: &[u8]) -> usize {
    match peek_network_message_variant(bytes) {
        Some(variant) if LARGE_MESSAGE_VARIANTS.contains(&variant) => {
            crate::MAX_GOSSIP_MESSAGE_BYTES
        }
        _ => MAX_NON_BLOCK_MESSAGE_BYTES,
    }
}

/// Whether `bytes` is within the limit for its message kind. Checked before
/// any decoding.
pub fn inbound_message_size_allowed(bytes: &[u8]) -> bool {
    bytes.len() <= inbound_message_byte_limit(bytes)
}

/// Accounting weight of a queued event: an upper estimate of the heap the
/// event holds. For blocks and transactions it counts every vector at its
/// largest deserialized capacity ([`vector_weight`]) and every string's
/// bytes; `tests/inbound_bounds_allocation.rs` checks it against measured
/// allocations of decoded budget blocks. Sync wires use
/// [`MAX_NON_BLOCK_MESSAGE_BYTES`], the most their message could carry.
pub fn inbound_event_weight(event: &InboundEvent) -> usize {
    let opt = |value: &Option<String>| value.as_ref().map_or(0, String::len);
    let payload = match event {
        InboundEvent::Block { block, peer_id } => block_payload_weight(block) + opt(peer_id),
        InboundEvent::Transaction(transaction) => transaction_heap_weight(transaction),
        InboundEvent::BlockAnnouncement { hash } => hash.len(),
        InboundEvent::BlockInventory { hashes }
        | InboundEvent::Tips { tips: hashes }
        | InboundEvent::GetBlockHeaders { hashes } => strings_vector_weight(hashes),
        InboundEvent::GetHeaders {
            peer_id,
            request_id,
            locator,
            stop_hash,
            ..
        } => strings_vector_weight(locator) + opt(peer_id) + opt(request_id) + opt(stop_hash),
        InboundEvent::Headers {
            peer_id,
            request_id,
            headers,
        } => {
            vector_weight(
                headers.len(),
                std::mem::size_of::<crate::messages::HeaderInventory>(),
            ) + headers
                .iter()
                .map(|entry| entry.hash.len() + header_strings_weight(&entry.header))
                .fold(0usize, usize::saturating_add)
                + opt(peer_id)
                + opt(request_id)
        }
        InboundEvent::BlockHeaders { headers } => {
            vector_weight(
                headers.len(),
                std::mem::size_of::<crate::messages::BlockHeaderAnnouncement>(),
            ) + headers
                .iter()
                .map(|entry| entry.hash.len() + header_strings_weight(&entry.header))
                .fold(0usize, usize::saturating_add)
        }
        InboundEvent::GetBlock {
            hash, request_id, ..
        } => hash.len() + opt(request_id),
        InboundEvent::BlockDataMissing {
            hash,
            peer_id,
            request_id,
        } => opt(hash) + opt(peer_id) + opt(request_id),
        InboundEvent::PeerConnected(peer) | InboundEvent::PeerDisconnected(peer) => peer.len(),
        InboundEvent::CompactRelaySendFailed { error, .. } => {
            MAX_NON_BLOCK_MESSAGE_BYTES.saturating_add(error.len())
        }
        InboundEvent::ProtocolSync { .. }
        | InboundEvent::FastSync { .. }
        | InboundEvent::CompactRelay { .. } => MAX_NON_BLOCK_MESSAGE_BYTES,
        InboundEvent::GetTips | InboundEvent::AuthenticatedDirectGetBlockRequest { .. } => 0,
    };
    payload.saturating_add(INBOUND_EVENT_OVERHEAD)
}

fn strings_vector_weight(values: &[String]) -> usize {
    vector_weight(values.len(), std::mem::size_of::<String>())
        .saturating_add(strings_weight(values.iter()))
}

fn header_strings_weight(header: &pulsedag_core::types::BlockHeader) -> usize {
    strings_vector_weight(&header.parents)
        .saturating_add(header.merkle_root.len())
        .saturating_add(header.state_root.len())
}

/// Heap of a deserialized vector of `len` elements of `size` bytes: a
/// growing `Vec` reaches at most twice its length, and never less than
/// four elements once non-empty.
fn vector_weight(len: usize, size: usize) -> usize {
    if len == 0 {
        0
    } else {
        len.saturating_mul(2).max(4).saturating_mul(size)
    }
}

fn strings_weight<'a>(strings: impl IntoIterator<Item = &'a String>) -> usize {
    strings
        .into_iter()
        .fold(0usize, |total, value| total.saturating_add(value.len()))
}

/// Heap held by a decoded transaction: its input and output vectors (see
/// [`vector_weight`]) plus every string's bytes. The transaction's own struct is counted by
/// the vector that holds it.
fn transaction_heap_weight(transaction: &Transaction) -> usize {
    let vectors =
        vector_weight(transaction.inputs.len(), std::mem::size_of::<TxInput>()).saturating_add(
            vector_weight(transaction.outputs.len(), std::mem::size_of::<TxOutput>()),
        );
    let strings = transaction.txid.len().saturating_add(
        transaction
            .inputs
            .iter()
            .map(|input| {
                strings_weight([
                    &input.previous_output.txid,
                    &input.public_key,
                    &input.signature,
                ])
            })
            .chain(
                transaction
                    .outputs
                    .iter()
                    .map(|output| output.address.len()),
            )
            .fold(0usize, usize::saturating_add),
    );
    vectors.saturating_add(strings)
}

fn block_payload_weight(block: &Block) -> usize {
    let vectors =
        vector_weight(block.transactions.len(), std::mem::size_of::<Transaction>()).saturating_add(
            vector_weight(block.header.parents.len(), std::mem::size_of::<String>()),
        );
    let header_strings = block.hash.len().saturating_add(strings_weight(
        block
            .header
            .parents
            .iter()
            .chain([&block.header.merkle_root, &block.header.state_root]),
    ));
    block.transactions.iter().map(transaction_heap_weight).fold(
        vectors.saturating_add(header_strings),
        usize::saturating_add,
    )
}

/// [`inbound_event_weight`] of the `Block` event that would carry `block`.
pub fn inbound_block_event_weight(block: &Block) -> usize {
    block_payload_weight(block).saturating_add(INBOUND_EVENT_OVERHEAD)
}

/// Whether `event` is a data event, charged to the data budget; the rest are
/// control events, charged to the control budget. Both budgets refuse
/// events beyond their limits.
pub fn inbound_event_is_sheddable(event: &InboundEvent) -> bool {
    !matches!(
        event,
        InboundEvent::AuthenticatedDirectGetBlockRequest { .. }
            | InboundEvent::BlockDataMissing { .. }
            | InboundEvent::PeerConnected(_)
            | InboundEvent::PeerDisconnected(_)
            | InboundEvent::CompactRelaySendFailed { .. }
    )
}

#[derive(Debug, Default)]
struct Counts {
    events: usize,
    weight: usize,
    control_events: usize,
    control_weight: usize,
    peak_weight: usize,
}

/// Shared accounting of the inbound queue. Both counters of a budget are
/// checked and updated under one lock, so concurrent producers cannot pass
/// either limit.
#[derive(Debug, Default)]
pub struct InboundQueueAccount {
    counts: std::sync::Mutex<Counts>,
    shed_events: AtomicU64,
    shed_weight: AtomicU64,
}

/// Snapshot of [`InboundQueueAccount`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InboundQueueStatus {
    pub queued_events: usize,
    pub queued_weight: usize,
    pub peak_queued_weight: usize,
    pub shed_events_total: u64,
    pub shed_weight_total: u64,
}

impl InboundQueueAccount {
    fn counts(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn status(&self) -> InboundQueueStatus {
        let counts = self.counts();
        InboundQueueStatus {
            queued_events: counts.events + counts.control_events,
            queued_weight: counts.weight + counts.control_weight,
            peak_queued_weight: counts.peak_weight,
            shed_events_total: self.shed_events.load(Ordering::Acquire),
            shed_weight_total: self.shed_weight.load(Ordering::Acquire),
        }
    }

    /// Reserve room for one event of `weight` in its budget, or fail without
    /// changing anything.
    fn reserve(&self, weight: usize, data: bool) -> bool {
        let mut counts = self.counts();
        let (events, total, max_events, max_weight) = if data {
            (
                counts.events,
                counts.weight,
                MAX_INBOUND_QUEUED_EVENTS,
                MAX_INBOUND_QUEUED_WEIGHT,
            )
        } else {
            (
                counts.control_events,
                counts.control_weight,
                MAX_INBOUND_QUEUED_CONTROL_EVENTS,
                MAX_INBOUND_QUEUED_CONTROL_WEIGHT,
            )
        };
        let next = total.saturating_add(weight);
        if events >= max_events || next > max_weight {
            return false;
        }
        if data {
            counts.events += 1;
            counts.weight = next;
        } else {
            counts.control_events += 1;
            counts.control_weight = next;
        }
        counts.peak_weight = counts
            .peak_weight
            .max(counts.weight + counts.control_weight);
        true
    }

    fn release(&self, weight: usize, data: bool) {
        let mut counts = self.counts();
        if data {
            counts.events = counts.events.saturating_sub(1);
            counts.weight = counts.weight.saturating_sub(weight);
        } else {
            counts.control_events = counts.control_events.saturating_sub(1);
            counts.control_weight = counts.control_weight.saturating_sub(weight);
        }
    }

    pub(crate) fn note_shed(&self, weight: usize) {
        self.shed_events.fetch_add(1, Ordering::AcqRel);
        self.shed_weight.fetch_add(weight as u64, Ordering::AcqRel);
    }

    /// Whether a data event of `weight` would be admitted now. A producer
    /// checks this before recording a message as seen, so that a refused
    /// block is not also suppressed as a duplicate later; the reservation at
    /// send time remains the enforcing check.
    pub fn has_room_for(&self, weight: usize) -> bool {
        let counts = self.counts();
        counts.events < MAX_INBOUND_QUEUED_EVENTS
            && counts.weight.saturating_add(weight) <= MAX_INBOUND_QUEUED_WEIGHT
    }
}

/// Why [`InboundSender::send`] did not queue an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundSendError {
    /// The event's budget was at its event or weight limit; the event was
    /// counted as shed.
    QueueFull,
    /// The receiver is gone.
    Closed,
}

/// Sending half of the bounded inbound queue.
#[derive(Debug, Clone)]
pub struct InboundSender {
    tx: mpsc::UnboundedSender<InboundEvent>,
    account: Arc<InboundQueueAccount>,
}

/// Receiving half of the bounded inbound queue.
#[derive(Debug)]
pub struct InboundReceiver {
    rx: mpsc::UnboundedReceiver<InboundEvent>,
    account: Arc<InboundQueueAccount>,
}

/// A new bounded inbound queue.
pub fn inbound_channel() -> (InboundSender, InboundReceiver) {
    let (tx, rx) = mpsc::unbounded_channel();
    let account = Arc::new(InboundQueueAccount::default());
    (
        InboundSender {
            tx,
            account: Arc::clone(&account),
        },
        InboundReceiver { rx, account },
    )
}

impl InboundSender {
    /// Queue `event`. A sheddable event that does not fit is refused and
    /// counted.
    pub fn send(&self, event: InboundEvent) -> Result<(), InboundSendError> {
        let weight = inbound_event_weight(&event);
        let data = inbound_event_is_sheddable(&event);
        if !self.account.reserve(weight, data) {
            self.account.note_shed(weight);
            // A gossip message refused here was shed; do not forward it.
            crate::gossip_relay::note_dispatch_drop();
            return Err(InboundSendError::QueueFull);
        }
        self.tx.send(event).map_err(|_| {
            self.account.release(weight, data);
            InboundSendError::Closed
        })
    }

    pub fn account(&self) -> &Arc<InboundQueueAccount> {
        &self.account
    }
}

impl InboundReceiver {
    pub async fn recv(&mut self) -> Option<InboundEvent> {
        let event = self.rx.recv().await?;
        self.account.release(
            inbound_event_weight(&event),
            inbound_event_is_sheddable(&event),
        );
        Some(event)
    }

    pub fn try_recv(&mut self) -> Result<InboundEvent, mpsc::error::TryRecvError> {
        let event = self.rx.try_recv()?;
        self.account.release(
            inbound_event_weight(&event),
            inbound_event_is_sheddable(&event),
        );
        Ok(event)
    }

    pub fn account(&self) -> &Arc<InboundQueueAccount> {
        &self.account
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::NetworkMessage;
    use pulsedag_core::types::{Block, BlockHeader, OutPoint, Transaction, TxInput, TxOutput};

    fn header() -> BlockHeader {
        BlockHeader {
            version: 1,
            parents: vec!["ab".repeat(32)],
            timestamp: 1_700_000_000,
            difficulty: 0x207f_ffff,
            nonce: 1,
            merkle_root: "cd".repeat(32),
            state_root: "ef".repeat(32),
            blue_score: 1,
            height: 1,
        }
    }

    fn tx(i: u64, text: usize) -> Transaction {
        Transaction {
            txid: format!("{i:064x}"),
            version: 1,
            inputs: vec![TxInput {
                previous_output: OutPoint {
                    txid: format!("{:064x}", i + 1),
                    index: 0,
                },
                public_key: "p".repeat(text),
                signature: "s".repeat(text),
            }],
            outputs: vec![TxOutput {
                address: "a".repeat(text),
                amount: 1,
            }],
            fee: 1,
            nonce: i,
        }
    }

    fn block(transactions: usize, text: usize) -> Block {
        Block {
            hash: "00".repeat(32),
            header: header(),
            transactions: (0..transactions as u64).map(|i| tx(i, text)).collect(),
        }
    }

    #[test]
    fn variant_is_read_from_a_leading_plain_type_tag_only() {
        assert_eq!(
            peek_network_message_variant(br#"{"type":"NewBlock","chain_id":"x"}"#),
            Some(&b"NewBlock"[..])
        );
        assert_eq!(
            peek_network_message_variant(b" \n\t{ \r\"type\" :  \"BlockData\" ,\"x\":1}"),
            Some(&b"BlockData"[..])
        );
        // Escaped, later, non-object, truncated or empty input has none.
        for bytes in [
            &br#"{"type":"New\u0042lock"}"#[..],
            &br#"{"t\u0079pe":"NewBlock"}"#[..],
            &br#"{"chain_id":"x","type":"NewBlock"}"#[..],
            &br#"{"type":1}"#[..],
            &b"[1]"[..],
            &br#""GetTips""#[..],
            &br#"{"type":"NewBlo"#[..],
            &b""[..],
            &b"{}"[..],
        ] {
            assert_eq!(peek_network_message_variant(bytes), None, "{bytes:?}");
        }
    }

    #[test]
    fn only_block_carrying_variants_may_exceed_the_non_block_limit() {
        let large_block = block(1, 40_000);
        let new_block = serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: large_block.clone(),
        })
        .unwrap();
        let block_data = serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(large_block.clone()),
            request_id: None,
            request_hash: None,
        })
        .unwrap();
        let block_variant = serde_json::to_vec(&NetworkMessage::Block {
            chain_id: "testnet".into(),
            block: large_block,
        })
        .unwrap();
        for wire in [&new_block, &block_data, &block_variant] {
            assert!(wire.len() > MAX_NON_BLOCK_MESSAGE_BYTES);
            assert!(
                inbound_message_size_allowed(wire),
                "{:?}",
                String::from_utf8_lossy(&wire[..40])
            );
        }

        let large_tx = serde_json::to_vec(&NetworkMessage::NewTransaction {
            chain_id: "testnet".into(),
            transaction: tx(0, 40_000),
        })
        .unwrap();
        let large_reject = serde_json::to_vec(&NetworkMessage::Reject {
            chain_id: "testnet".into(),
            reason: "r".repeat(MAX_NON_BLOCK_MESSAGE_BYTES),
        })
        .unwrap();
        // The same block bytes under an escaped key get the small limit.
        let tag = br#"{"type":"NewBlock""#;
        assert!(new_block.starts_with(tag));
        let escaped = [&br#"{"type":"New\u0042lock""#[..], &new_block[tag.len()..]].concat();
        for wire in [&large_tx, &large_reject, &escaped] {
            assert!(wire.len() > MAX_NON_BLOCK_MESSAGE_BYTES);
            assert!(!inbound_message_size_allowed(wire));
        }

        let mut at_limit = br#"{"type":"GetTips""#.to_vec();
        at_limit.resize(MAX_NON_BLOCK_MESSAGE_BYTES, b' ');
        assert!(inbound_message_size_allowed(&at_limit));
        at_limit.push(b' ');
        assert!(!inbound_message_size_allowed(&at_limit));

        let mut over_ceiling = br#"{"type":"NewBlock""#.to_vec();
        over_ceiling.resize(crate::MAX_GOSSIP_MESSAGE_BYTES + 1, b' ');
        assert!(!inbound_message_size_allowed(&over_ceiling));
    }

    fn block_event(block: Block) -> InboundEvent {
        InboundEvent::Block {
            peer_id: None,
            block,
        }
    }

    #[tokio::test]
    async fn queue_refuses_data_events_beyond_its_bounds_and_releases_on_receive() {
        let (tx, mut rx) = inbound_channel();
        let big = block(64, 2_000);
        let weight = inbound_block_event_weight(&big);
        assert_eq!(weight, inbound_event_weight(&block_event(big.clone())));
        let fits = MAX_INBOUND_QUEUED_WEIGHT / weight;
        assert!(fits > 0 && fits < MAX_INBOUND_QUEUED_EVENTS);
        for _ in 0..fits {
            tx.send(block_event(big.clone())).unwrap();
        }
        assert!(!tx.account().has_room_for(weight));
        assert!(tx.send(block_event(big.clone())).is_err());
        // Control events have their own budget, so a full data budget does
        // not refuse them.
        tx.send(InboundEvent::PeerConnected("peer".into())).unwrap();
        let status = tx.account().status();
        assert_eq!(status.queued_events, fits + 1);
        assert!(status.queued_weight <= MAX_INBOUND_QUEUED_WEIGHT + INBOUND_EVENT_OVERHEAD);
        assert_eq!(status.shed_events_total, 1);
        assert_eq!(status.shed_weight_total, weight as u64);
        assert!(status.peak_queued_weight <= MAX_INBOUND_QUEUED_WEIGHT + INBOUND_EVENT_OVERHEAD);

        assert!(matches!(rx.recv().await, Some(InboundEvent::Block { .. })));
        assert!(tx.account().has_room_for(weight));
        tx.send(block_event(big)).unwrap();
        while rx.try_recv().is_ok() {}
        let drained = rx.account().status();
        assert_eq!((drained.queued_events, drained.queued_weight), (0, 0));
    }

    #[test]
    fn unsolicited_control_notices_are_bounded_by_their_own_budget() {
        let (tx, _rx) = inbound_channel();
        let notice = || InboundEvent::BlockDataMissing {
            hash: None,
            peer_id: Some("peer".into()),
            request_id: None,
        };
        for _ in 0..MAX_INBOUND_QUEUED_CONTROL_EVENTS {
            tx.send(notice()).unwrap();
        }
        assert_eq!(tx.send(notice()), Err(InboundSendError::QueueFull));
        let status = tx.account().status();
        assert_eq!(status.queued_events, MAX_INBOUND_QUEUED_CONTROL_EVENTS);
        assert_eq!(status.shed_events_total, 1);
        // Data still has its own room.
        assert!(tx.account().has_room_for(INBOUND_EVENT_OVERHEAD));
    }

    #[test]
    fn variable_length_fields_are_charged_by_their_length() {
        let long = "x".repeat(60 * 1024);
        let event = InboundEvent::GetHeaders {
            peer_id: None,
            request_id: Some(long.clone()),
            locator: vec![long.clone()],
            stop_hash: Some(long.clone()),
            limit: 1,
        };
        assert!(inbound_event_weight(&event) >= 3 * long.len());
        let notice = InboundEvent::BlockDataMissing {
            hash: Some(long.clone()),
            peer_id: None,
            request_id: None,
        };
        assert!(inbound_event_weight(&notice) >= long.len());
    }

    /// Many producers racing at the boundary never admit more than the
    /// limit: the count and weight are reserved together.
    #[test]
    fn concurrent_producers_cannot_exceed_the_event_limit() {
        for _round in 0..20 {
            let (tx, _rx) = inbound_channel();
            for i in 0..MAX_INBOUND_QUEUED_EVENTS - 8 {
                tx.send(InboundEvent::BlockAnnouncement {
                    hash: format!("{i}"),
                })
                .unwrap();
            }
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(32));
            let admitted: usize = std::thread::scope(|scope| {
                (0..32)
                    .map(|i| {
                        let tx = tx.clone();
                        let barrier = barrier.clone();
                        scope.spawn(move || {
                            barrier.wait();
                            tx.send(InboundEvent::BlockAnnouncement {
                                hash: format!("race-{i}"),
                            })
                            .is_ok() as usize
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .sum()
            });
            assert_eq!(admitted, 8);
            let status = tx.account().status();
            assert_eq!(status.queued_events, MAX_INBOUND_QUEUED_EVENTS);
            assert_eq!(status.shed_events_total, 24);
        }
    }

    #[test]
    fn closed_receiver_releases_the_reservation() {
        let (tx, rx) = inbound_channel();
        drop(rx);
        assert_eq!(
            tx.send(InboundEvent::GetTips),
            Err(InboundSendError::Closed)
        );
        let status = tx.account().status();
        assert_eq!((status.queued_events, status.queued_weight), (0, 0));
    }

    #[tokio::test]
    async fn queue_refuses_beyond_the_event_count() {
        let (tx, _rx) = inbound_channel();
        for i in 0..MAX_INBOUND_QUEUED_EVENTS {
            tx.send(InboundEvent::BlockAnnouncement {
                hash: format!("{i}"),
            })
            .unwrap();
        }
        assert!(tx
            .send(InboundEvent::BlockAnnouncement { hash: "x".into() })
            .is_err());
        assert_eq!(
            tx.account().status().queued_events,
            MAX_INBOUND_QUEUED_EVENTS
        );
    }
}
