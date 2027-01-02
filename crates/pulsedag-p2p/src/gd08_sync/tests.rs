//! Real TCP and Noise between exchanges over a toy history: any block whose parents are
//! accepted is valid, unless its nonce says otherwise.

use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

use pulsedag_core::{
    encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    header_v3::BlockHeaderV3,
    pq_address_from_commitment_v1,
    tx_v3::{compute_txid_v3, compute_wtxid_v3, ChainBindingV3},
    types::{OutPoint, TxInput, TxOutput},
};
use tokio::sync::oneshot;

use super::*;

const VALID: u64 = 0;
const INVALID: u64 = 1;
/// Ahead of the clock until `Toy::late` is set.
const EARLY: u64 = 2;
/// Below the finality point of every node but its miner.
const DEEP: u64 = 3;

#[derive(Default)]
struct Toy {
    blocks: Mutex<Vec<BlockEnvelopeV3>>,
    /// Each names the block that it needs.
    spends: Mutex<Vec<Vec<u8>>>,
    events: Mutex<Vec<Gd08SyncEvent>>,
    late: AtomicBool,
    /// Has no signature checks left for the next spend.
    busy: AtomicBool,
    refused: AtomicBool,
    /// Spends that it can put into outlines.
    known: Mutex<Vec<Transaction>>,
    /// Everything that peers have sent as pending.
    received: Mutex<Vec<Vec<u8>>>,
    relay: Mutex<Option<Gd08Relay>>,
}

impl Toy {
    fn mine(&self, name: &str, parents: &[&str], nonce: u64) {
        self.blocks
            .lock()
            .unwrap()
            .push(block(name, parents, nonce));
        if let Some(relay) = &*self.relay.lock().unwrap() {
            relay.changed();
        }
    }

    fn extend(&self, prefix: &str, count: usize) {
        for n in 0..count {
            let parent = self.blocks.lock().unwrap().last().map(|b| b.hash.clone());
            let parents: Vec<_> = parent.iter().map(String::as_str).collect();
            self.mine(&format!("{prefix}{n}"), &parents, VALID);
        }
    }

    fn spend(&self, block: &str) {
        self.spends.lock().unwrap().push(block.into());
        if let Some(relay) = &*self.relay.lock().unwrap() {
            relay.changed();
        }
    }

    fn names(&self) -> BTreeSet<String> {
        let blocks = self.blocks.lock().unwrap();
        let names: BTreeSet<_> = blocks.iter().map(|block| block.hash.clone()).collect();
        assert_eq!(names.len(), blocks.len(), "accepted twice");
        names
    }

    fn refusals(&self) -> usize {
        let events = self.events.lock().unwrap();
        let refused = |event: &&Gd08SyncEvent| matches!(event, Gd08SyncEvent::Refused(..));
        events.iter().filter(refused).count()
    }
}

impl Gd08SyncHost for Toy {
    fn accepted_since(&self, since: u64, limit: usize) -> Result<(u64, Vec<BlockId>), String> {
        let blocks = self.blocks.lock().unwrap();
        let after = blocks.iter().skip(since.try_into().unwrap());
        let ids = after.take(limit).map(|block| block.hash.clone()).collect();
        Ok((blocks.len() as u64, ids))
    }

    fn missing(&self, mut ids: Vec<BlockId>) -> Result<Vec<BlockId>, String> {
        let names = self.names();
        ids.retain(|id| !names.contains(id));
        Ok(ids)
    }

    fn body(&self, id: &str) -> Result<Option<BlockEnvelopeV3>, String> {
        let blocks = self.blocks.lock().unwrap();
        Ok(blocks.iter().find(|block| block.hash == id).cloned())
    }

    fn accept(&self, block: &BlockEnvelopeV3) -> Result<Gd08Verdict, String> {
        let mut blocks = self.blocks.lock().unwrap();
        let known = |id: &String| blocks.iter().any(|block| block.hash == *id);
        if known(&block.hash) {
            return Ok(Gd08Verdict::Known);
        }
        if block.header.nonce == EARLY && !self.late.load(Ordering::Relaxed) {
            return Ok(Gd08Verdict::Early);
        }
        if !block.header.parents.iter().all(known) {
            return Ok(Gd08Verdict::MissingParent);
        }
        if block.header.nonce == DEEP {
            return Ok(Gd08Verdict::BelowFinality);
        }
        if block.header.nonce == INVALID {
            return Ok(Gd08Verdict::Invalid("toy".into()));
        }
        blocks.push(block.clone());
        Ok(Gd08Verdict::New)
    }

    /// The real identity, if the spend has the real format.
    fn witness_id(&self, spend: &Transaction) -> Result<String, String> {
        Ok(compute_wtxid_v3(spend, &binding()).unwrap_or_else(|_| spend.txid.clone()))
    }

    fn known_spends(&self, ids: &[String]) -> Result<Vec<Option<Transaction>>, String> {
        let known = self.known.lock().unwrap();
        let is = |spend: &Transaction, id: &String| self.witness_id(spend).as_ref() == Ok(id);
        let find = |id| known.iter().find(|spend| is(spend, id)).cloned();
        Ok(ids.iter().map(find).collect())
    }

    fn encode(&self, spend: &Transaction) -> Result<Vec<u8>, String> {
        serde_json::to_vec(spend).map_err(message)
    }

    fn decode(&self, wire: &[u8]) -> Result<Option<Transaction>, String> {
        Ok(serde_json::from_slice(wire).ok())
    }

    fn note_spends(&self, wires: &[Vec<u8>]) -> Vec<String> {
        let mut received = self.received.lock().unwrap();
        received.extend(wires.iter().cloned());
        wires.iter().map(|wire| toy_id(wire)).collect()
    }

    fn admitted(&self) -> Result<u64, String> {
        Ok(self.spends.lock().unwrap().len() as u64)
    }

    /// Three at a time.
    fn pending_since(&self, since: u64, _: usize) -> Result<Gd08Spends, String> {
        let spends = self.spends.lock().unwrap();
        let after = spends.iter().skip(since.try_into().unwrap());
        let wires = after.take(3).map(|wire| (toy_id(wire), wire.clone()));
        let wires: Vec<_> = wires.collect();
        Ok(Gd08Spends {
            until: since + wires.len() as u64,
            wires,
        })
    }

    /// A spend is valid once the block that it names is accepted.
    fn admit(&self, wire: &[u8]) -> Result<Gd08Offer, String> {
        let name = String::from_utf8(wire.to_vec()).unwrap();
        if !self.names().contains(&name) {
            self.refused.store(true, Ordering::Relaxed);
            return Ok(Gd08Offer::Refused);
        }
        if self.busy.swap(false, Ordering::Relaxed) {
            return Ok(Gd08Offer::Busy);
        }
        let mut spends = self.spends.lock().unwrap();
        if spends.iter().any(|known| known == wire) {
            return Ok(Gd08Offer::Known);
        }
        spends.push(wire.to_vec());
        Ok(Gd08Offer::New)
    }

    fn event(&self, event: Gd08SyncEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn toy_id(wire: &[u8]) -> String {
    String::from_utf8_lossy(wire).into_owned()
}

fn block(name: &str, parents: &[&str], nonce: u64) -> BlockEnvelopeV3 {
    BlockEnvelopeV3 {
        hash: name.into(),
        chain_id: "toy".into(),
        header: BlockHeaderV3 {
            version: 3,
            parents: parents.iter().map(|parent| parent.to_string()).collect(),
            timestamp_ns: 0,
            difficulty: 0,
            nonce,
            merkle_root: String::new(),
            state_root: String::new(),
            blue_score: 0,
            height: 0,
        },
        transactions: Vec::new(),
    }
}

fn binding() -> ChainBindingV3 {
    ChainBindingV3::new("gd08-sync-test", [7; 32]).unwrap()
}

/// A spend in the real format. `witness` changes its signature but not its stable ID.
fn signed(nonce: u64, witness: u8) -> Transaction {
    let mut spend = Transaction {
        txid: String::new(),
        version: 3,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: "11".repeat(32),
                index: 0,
            },
            public_key: encode_hybrid_public_key_v1(&[3; 32], &[4; 1952]).unwrap(),
            signature: encode_hybrid_signature_v1(&[witness; 64], &[witness; 3309]).unwrap(),
        }],
        outputs: vec![TxOutput {
            address: pq_address_from_commitment_v1(&[5; 32]),
            amount: 1,
        }],
        fee: 1,
        nonce,
    };
    spend.txid = compute_txid_v3(&spend, &binding()).unwrap();
    spend
}

/// `nonce` tells copies of the same spend apart.
fn spend(name: &str, nonce: u64) -> Transaction {
    Transaction {
        txid: name.into(),
        version: 3,
        inputs: Vec::new(),
        outputs: Vec::new(),
        fee: 0,
        nonce,
    }
}

struct Node {
    id: PeerId,
    address: Multiaddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

fn key(seed: u8) -> Keypair {
    Keypair::ed25519_from_bytes([seed; 32]).unwrap()
}

fn id(seed: u8) -> PeerId {
    key(seed).public().to_peer_id()
}

/// Nobody listens there, so only the other side can dial.
fn nowhere() -> Multiaddr {
    "/ip4/127.0.0.1/tcp/1".parse().unwrap()
}

async fn start(toy: &Arc<Toy>, seed: u8, genesis: &str, peers: &[(PeerId, Multiaddr)]) -> Node {
    let relay = Gd08Relay::default();
    *toy.relay.lock().unwrap() = Some(relay.clone());
    let any = "/ip4/127.0.0.1/tcp/0".parse().unwrap();
    let peers = peers.iter().cloned().collect();
    let (sync, address) = Gd08Sync::listen(toy.clone(), relay, key(seed), genesis, any, peers)
        .await
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    Node {
        id: id(seed),
        address,
        stop: Some(stop),
        task: tokio::spawn(sync.run(async {
            let _ = stopped.await;
        })),
    }
}

impl Node {
    fn peer(&self) -> (PeerId, Multiaddr) {
        (self.id, self.address.clone())
    }

    async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

async fn until(what: &str, ready: impl Fn() -> bool) {
    for _ in 0..3_000 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never happened: {what}");
}

#[tokio::test]
async fn a_new_node_catches_up_and_a_middle_node_relays_both_ways() {
    let [a, b, c] = std::array::from_fn(|_| Arc::new(Toy::default()));
    // More than one page, with a fork.
    a.extend("a", PAGE + 2 * BATCH + 3);
    a.mine("side", &["a7"], VALID);
    // Only valid on the newest block, so it is useless to a node that is behind.
    a.spend("side");
    b.busy.store(true, Ordering::Relaxed);

    // A - B - C. A and C do not know each other.
    let node_a = start(&a, 1, "g", &[(id(2), nowhere())]).await;
    let node_b = start(&b, 2, "g", &[node_a.peer(), (id(3), nowhere())]).await;
    let node_c = start(&c, 3, "g", &[node_b.peer()]).await;
    until("C has the history of A", || c.names() == a.names()).await;
    until("C has the pending spend", || {
        c.spends.lock().unwrap().len() == 1
    })
    .await;

    // Both ends mine at the same time.
    a.extend("x", 20);
    c.extend("y", 20);
    // A burst, far beyond one answer and the streams of a connection.
    for n in 0..20 {
        c.spend(&format!("y{n}"));
        a.spend(&format!("x{n}"));
    }
    until("all agree", || {
        a.names().len() == PAGE + 2 * BATCH + 44 && a.names() == b.names() && b.names() == c.names()
    })
    .await;
    let held = |count| [&a, &b, &c].map(|toy| toy.spends.lock().unwrap().len()) == [count; 3];
    until("all have every spend", || held(41)).await;

    // Spends of new blocks race against these blocks.
    for n in 0..20 {
        a.mine(&format!("w{n}"), &["a3"], VALID);
        a.spend(&format!("w{n}"));
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    until("all have the late spends", || held(61)).await;

    // B restarts with an empty history while the others go on.
    node_b.stop().await;
    a.extend("z", 5);
    let b = Arc::new(Toy::default());
    let node_b = start(&b, 2, "g", &[node_a.peer(), node_c.peer()]).await;
    until("all agree again", || {
        a.names() == b.names() && b.names() == c.names()
    })
    .await;
    until("B has every pending spend", || {
        b.spends.lock().unwrap().len() == 61
    })
    .await;
    for toy in [&a, &b, &c] {
        assert_eq!(toy.refusals(), 0);
        assert!(!toy.refused.load(Ordering::Relaxed), "offered too early");
    }
    for node in [node_a, node_b, node_c] {
        node.stop().await;
    }
}

#[tokio::test]
async fn invalid_blocks_other_networks_and_strangers_are_refused() {
    let [a, b, other, stranger] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 3);
    a.mine("early", &["a2"], EARLY);
    let node_b = start(&b, 2, "g", &[(id(1), nowhere()), (id(3), nowhere())]).await;
    let node_a = start(&a, 1, "g", &[node_b.peer()]).await;
    let node_other = start(&other, 3, "another", &[node_b.peer()]).await;
    let node_stranger = start(&stranger, 4, "g", &[node_b.peer()]).await;

    until("B has the first blocks", || b.names().len() == 3).await;
    until("the other network is refused", || {
        b.refusals() + other.refusals() > 0
    })
    .await;
    // An early block is not held against the peer.
    tokio::time::sleep(RETRY * 2).await;
    assert_eq!(b.names().len(), 3);

    b.late.store(true, Ordering::Relaxed);
    until("the early block is due", || b.names().len() == 4).await;

    a.mine("bad", &["early"], INVALID);
    let refused = Gd08SyncEvent::Refused(id(1), "toy".into());
    until("A is refused", || {
        b.events.lock().unwrap().contains(&refused)
    })
    .await;
    a.extend("after", 2);
    tokio::time::sleep(RETRY * 2).await;
    assert_eq!(b.names().len(), 4);
    assert!(stranger.names().is_empty() && other.names().is_empty());
    for node in [node_a, node_b, node_other, node_stranger] {
        node.stop().await;
    }
}

#[tokio::test]
async fn blocks_below_finality_are_left_out_without_blaming_the_peer() {
    let [a, b, c] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 3);
    a.mine("deep", &["a0"], DEEP);
    a.mine("above", &["deep"], VALID);
    a.mine("next", &["a2"], VALID);
    // Not left out for its depth: C lists a block whose parent it never had.
    c.mine("orphan", &["ghost"], VALID);
    let node_b = start(&b, 2, "g", &[(id(1), nowhere()), (id(3), nowhere())]).await;
    let node_a = start(&a, 1, "g", &[node_b.peer()]).await;
    until("B has the rest", || b.names().contains("next")).await;
    a.mine("late", &["above"], VALID);
    a.mine("last", &["next"], VALID);
    until("B goes on", || b.names().contains("last")).await;
    let expected = ["a0", "a1", "a2", "last", "next"].map(String::from);
    assert_eq!(b.names(), expected.into());
    assert_eq!(b.refusals(), 0);
    let node_c = start(&c, 3, "g", &[node_b.peer()]).await;
    until("C is refused", || b.refusals() == 1).await;
    let events = b.events.lock().unwrap().clone();
    let diverged = |event: &&Gd08SyncEvent| matches!(event, Gd08SyncEvent::Diverged(_));
    assert_eq!(events.iter().filter(diverged).count(), 1);
    assert!(events.contains(&Gd08SyncEvent::Diverged(id(1))));
    assert!(events.contains(&Gd08SyncEvent::Refused(id(3), "missing parent".into())));
    for node in [node_a, node_b, node_c] {
        node.stop().await;
    }
}

/// The same if the first such block is sent and not listed.
#[tokio::test]
async fn a_sent_block_below_finality_is_reported_too() {
    let [a, b] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 2);
    let node_b = start(&b, 2, "g", &[(id(1), nowhere())]).await;
    let node_a = start(&a, 1, "g", &[node_b.peer()]).await;
    until("B has the first blocks", || b.names() == a.names()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    for (name, parent, nonce) in [("deep", "a0", DEEP), ("deeper", "a0", DEEP)] {
        a.mine(name, &[parent], nonce);
    }
    a.mine("next", &["a1"], VALID);
    until("B goes on", || b.names().contains("next")).await;
    let events = b.events.lock().unwrap().clone();
    let diverged = |event: &&Gd08SyncEvent| matches!(event, Gd08SyncEvent::Diverged(_));
    assert_eq!(events.iter().filter(diverged).count(), 1);
    assert_eq!(b.refusals(), 0);
    for node in [node_a, node_b] {
        node.stop().await;
    }
}

/// The receiver of an outline takes the spends that it knows from its own, asks for the
/// others, and still validates the whole.
#[tokio::test]
async fn a_new_block_comes_as_an_outline() {
    let [a, b] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 3);
    let node_a = start(&a, 1, "g", &[(id(2), nowhere())]).await;
    let node_b = start(&b, 2, "g", &[node_a.peer()]).await;
    until("B has the history", || a.names() == b.names()).await;

    let full = |name: &str, nonce, spends: &[&str]| {
        let mut block = block(name, &["a2"], nonce);
        block.transactions = spends.iter().map(|name| spend(name, 0)).collect();
        a.blocks.lock().unwrap().push(block);
        a.relay.lock().unwrap().as_ref().unwrap().changed();
    };
    let nonces = |name: &str| -> Vec<(String, u64)> {
        let block = b.body(name).unwrap().unwrap();
        let spends = block.transactions.into_iter();
        spends.map(|spend| (spend.txid, spend.nonce)).collect()
    };
    // Its own copies have another nonce.
    *b.known.lock().unwrap() = ["claim", "s1", "s3"].map(|name| spend(name, 9)).into();
    full("some", VALID, &["claim", "s0", "s1", "s2", "s3"]);
    full("all", VALID, &["claim", "s3", "s1"]);
    full("none", VALID, &["claim", "s5"]);
    full("empty", VALID, &["claim"]);
    until("B has the blocks", || a.names() == b.names()).await;
    let expected = |spends: &[(&str, u64)]| -> Vec<(String, u64)> {
        let spends = spends.iter();
        spends
            .map(|(name, nonce)| (name.to_string(), *nonce))
            .collect()
    };
    let some = [("claim", 0), ("s0", 0), ("s1", 9), ("s2", 0), ("s3", 9)];
    assert_eq!(nonces("some"), expected(&some));
    assert_eq!(
        nonces("all"),
        expected(&[("claim", 0), ("s3", 9), ("s1", 9)])
    );
    assert_eq!(nonces("none"), expected(&[("claim", 0), ("s5", 0)]));
    assert_eq!(nonces("empty"), expected(&[("claim", 0)]));
    assert_eq!(b.refusals(), 0);

    full("bad", INVALID, &["claim", "s1", "s6"]);
    until("B refuses A", || b.refusals() == 1).await;
    assert!(!b.names().contains("bad"));
    for node in [node_a, node_b] {
        node.stop().await;
    }
}

/// The same stable ID with another signature is another spend for an outline.
#[tokio::test]
async fn an_outline_gives_exactly_the_body_of_its_sender() {
    let (ours, theirs) = (signed(1, 8), signed(1, 9));
    assert_eq!(ours.txid, theirs.txid);
    let id = |spend| compute_wtxid_v3(spend, &binding()).unwrap();
    assert_ne!(id(&ours), id(&theirs));

    let [a, b] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 1);
    // B knows the first spend with another signature, the second one, and not the third.
    *b.known.lock().unwrap() = vec![ours, signed(2, 9)];
    let mut full = block("full", &["a0"], VALID);
    full.transactions = vec![spend("claim", 0), theirs, signed(2, 9), signed(3, 9)];

    let node_a = start(&a, 1, "g", &[(self::id(2), nowhere())]).await;
    let node_b = start(&b, 2, "g", &[node_a.peer()]).await;
    until("B has the history", || a.names() == b.names()).await;
    a.blocks.lock().unwrap().push(full);
    a.relay.lock().unwrap().as_ref().unwrap().changed();
    until("B has the block", || a.names() == b.names()).await;
    let body = |toy: &Toy| serde_json::to_vec(&toy.body("full").unwrap().unwrap()).unwrap();
    assert_eq!(body(&a), body(&b));
    assert_eq!(b.refusals(), 0);
    for node in [node_a, node_b] {
        node.stop().await;
    }
}

#[test]
fn a_block_is_announced_once_and_not_before_its_outline() {
    let few = |since, count| Found::Few { since, count };
    assert_eq!(found(None, 9), Found::Many);
    assert_eq!(found(Some(9), 10), few(9, 1));
    // Read again while the outline is made, or out of order.
    assert_eq!(found(Some(10), 10), Found::Nothing);
    assert_eq!(found(Some(10), 9), Found::Nothing);
    let last = 10 + PUSH as u64;
    assert_eq!(found(Some(10), last), few(10, PUSH));
    assert_eq!(found(Some(10), last + 1), Found::Many);
}

#[test]
fn only_sensible_parts_are_served() {
    let toy = Toy::default();
    let mut full = block("full", &[], VALID);
    full.transactions = ["claim", "s0", "s1"].map(|name| spend(name, 0)).into();
    toy.blocks.lock().unwrap().push(full);
    let served = |id, at: &[usize]| {
        let parts = parts(&toy, id, at).unwrap()?;
        Some(
            parts
                .into_iter()
                .map(|wire| toy.decode(&wire).unwrap().unwrap().txid)
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(served("full", &[1]).unwrap(), ["s1"]);
    assert_eq!(served("full", &[0, 1]).unwrap(), ["s0", "s1"]);
    for bad in [&[][..], &[2], &[0, 0], &[1, 0]] {
        assert_eq!(served("full", bad), None);
    }
    assert_eq!(served("other", &[0]), None);
}

#[tokio::test]
async fn a_message_ends_with_its_spends() {
    let wires = vec![vec![1, 2, 3], vec![4]];
    let sent = Request::Spends {
        blocks: 7,
        wires: wires.clone(),
    };
    let mut bytes = Vec::new();
    write(&mut bytes, sent).await.unwrap();
    let back: Request = read(&mut &bytes[..], 99).await.unwrap();
    assert!(matches!(back, Request::Spends { blocks: 7, wires: back } if back == wires));
    let max = bytes.len() as u64 - 1;
    assert!(read::<Request>(&mut &bytes[..], max).await.is_err());
    // Cut anywhere, but not between two spends.
    for end in [0, 3, 5, bytes.len() - 1, bytes.len() - 2] {
        assert!(read::<Request>(&mut &bytes[..end], 99).await.is_err());
    }

    bytes.clear();
    write(&mut bytes, Request::Since(1)).await.unwrap();
    assert!(read::<Request>(&mut &bytes[..], 99).await.is_ok());
    bytes.extend([1, 0, 0, 0, 9]);
    assert!(read::<Request>(&mut &bytes[..], 99).await.is_err());
}

/// Short spends cost far more memory than bytes.
#[tokio::test]
async fn spends_in_a_message_are_counted() {
    let message = |wires: Vec<Vec<u8>>| async move {
        let mut bytes = Vec::new();
        let sent = Request::Spends { blocks: 0, wires };
        write(&mut bytes, sent).await.unwrap();
        read::<Request>(&mut &bytes[..], MAX_REQUEST_BYTES).await
    };
    assert!(message(vec![vec![1]; MAX_SPENDS]).await.is_ok());
    for wires in [vec![vec![1]; MAX_SPENDS + 1], vec![vec![1], vec![]]] {
        let error = message(wires).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

/// A peer chooses the numbers, up to the largest ones.
#[test]
fn numbers_of_a_peer_do_not_overflow() {
    assert!(fits(3, 2, 5) && fits(5, 0, 5));
    assert!(!fits(3, 3, 5));
    assert!(!fits(u64::MAX - 1, 2, u64::MAX));

    let mut link = Link::new(1, 0);
    let outline = Outline {
        block: block("last", &[], VALID),
        spends: vec![],
    };
    link.queue(u64::MAX - 1, u64::MAX, outline);
    link.theirs = u64::MAX;
    link.follow();
    assert_eq!(link.cursor, u64::MAX);
    assert!(link.pushed.is_empty() && !link.lists(Instant::now()));
}

/// The sender gets its answer before the work is done, so that must not pile up.
#[test]
fn work_for_one_peer_has_a_limit() {
    let mut spends = Link::new(1, 0).spends;
    for _ in 0..MAX_HELD {
        assert_eq!(spends.take_in(), Some(true));
    }
    assert_eq!(spends.take_in(), None);
    spends.noting -= 1;
    spends.held.push_back((0, VecDeque::new()));
    // Noted, but not held.
    assert_eq!(spends.take_in(), Some(false));
    assert_eq!(spends.take_in(), None);

    let outline = || Outline {
        block: block("same", &[], VALID),
        spends: vec![],
    };
    let mut link = Link::new(1, 0);
    link.queue(4, 5, outline());
    assert_eq!(link.incomplete().len(), 1);
    link.queue(4, 5, outline());
    assert!(link.incomplete().is_empty(), "looked up again");
    // New ones push out those in hand.
    for at in 10..10 + 2 * MAX_PUSHED as u64 {
        link.queue(at - 1, at, outline());
        link.incomplete();
    }
    assert_eq!(link.looking, COMPLETING);
}

/// What a peer sends is used in the order of its numbers, and its list only if that fails.
#[test]
fn sent_blocks_wait_for_the_ones_before_them() {
    let outline = |name: &str| Outline {
        block: block(name, &[], VALID),
        spends: vec![],
    };
    let now = Instant::now();
    // Everything that it holds is complete at once.
    let next = |link: &mut Link| {
        for (at, outline) in link.incomplete() {
            let (block, spends) = (outline.block, vec![]);
            link.put(at, Sent::Ready(Some(Partial { block, spends })));
        }
        link.next_pushed().flatten().map(|next| next.block.hash)
    };
    let accepted = |link: &mut Link| link.cursor = link.accepting.take().unwrap();
    let mut link = Link::new(1, 0);
    // A new connection. There is nothing to wait for.
    assert!(!link.lists(now));
    link.theirs = 7;
    link.known_after = 7;
    assert!(link.lists(now));
    link.queue(7, 8, outline("8"));
    assert_eq!(next(&mut link), None);
    assert!(link.lists(now));
    link.page_end = 7;
    link.follow();
    // Number 11 overtakes number 9. This node has number 10 from elsewhere.
    link.queue(9, 11, outline("11"));
    assert_eq!(next(&mut link).unwrap(), "8");
    // One after the other.
    assert_eq!(next(&mut link), None);
    assert!(!link.lists(now));
    accepted(&mut link);
    assert_eq!(next(&mut link), None);
    link.theirs = 11;
    link.known_after = 11;
    assert!(!link.lists(now));
    link.queue(8, 9, outline("9"));
    for expected in ["9", "11"] {
        assert_eq!(next(&mut link).unwrap(), expected);
        accepted(&mut link);
    }
    assert!(!link.lists(now + RETRY));

    // The peer counts one more that this node has.
    link.theirs = 12;
    link.follow();
    assert_eq!(link.cursor, 12);

    // Number 13 never comes.
    link.queue(13, 14, outline("14"));
    link.theirs = 14;
    link.known_after = 14;
    link.follow();
    assert_eq!(next(&mut link), None);
    assert!(!link.lists(now));
    assert!(link.lists(now + RETRY));
    link.page_end = 14;
    link.follow();
    assert!(link.pushed.is_empty());
    assert!(!link.lists(now) && !link.behind);

    for at in 20..=20 + MAX_PUSHED as u64 {
        link.queue(at - 1, at, outline("more"));
    }
    assert_eq!(link.pushed.len(), MAX_PUSHED);
    assert!(link.behind);
}

#[test]
fn missed_spends_are_repeated_from_the_oldest() {
    let mut spends = Link::new(1, 0).spends;
    spends.missed = Some((3, 20));
    spends.repeated(3, 9);
    assert_eq!(spends.missed, Some((9, 20)));
    // An older one failed while the next part was on its way.
    spends.missed = Some((1, 20));
    spends.repeated(9, 15);
    assert_eq!(spends.missed, Some((1, 20)));
    spends.repeated(1, 20);
    assert_eq!(spends.missed, None);
    // Nothing is left to read, even if that is less than what was missed.
    spends.missed = Some((3, 20));
    spends.repeated(3, 3);
    assert_eq!(spends.missed, None);

    // More failures do not put off the next try, but its own does.
    let soon = Instant::now();
    spends.miss(3, 5, false);
    assert!(spends.repeat_after > soon);
    spends.repeat_after = soon;
    spends.miss(7, 9, false);
    assert_eq!((spends.missed, spends.repeat_after), (Some((3, 9)), soon));
    spends.miss(3, 5, true);
    assert!(spends.repeat_after > soon);
}

/// A spend goes to every peer but the one that it came from, and only once.
#[tokio::test]
async fn a_spend_is_sent_once_and_not_back() {
    let [a, b, c] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 1);
    a.spend("a0");
    let node_a = start(&a, 1, "g", &[(id(2), nowhere())]).await;
    let node_b = start(&b, 2, "g", &[node_a.peer(), (id(3), nowhere())]).await;
    let node_c = start(&c, 3, "g", &[node_b.peer()]).await;
    let received = |toy: &Toy| toy.received.lock().unwrap().len();
    until("C has the block", || c.names() == a.names()).await;
    until("C has the spend", || received(&c) == 1).await;
    a.extend("b", 1);
    a.spend("b0");
    until("C has the next one", || received(&c) == 2).await;
    tokio::time::sleep(RETRY * 2).await;
    assert_eq!([&a, &b, &c].map(|toy| received(toy)), [0, 2, 2]);
    for node in [node_a, node_b, node_c] {
        node.stop().await;
    }
}

/// More than a peer has room for while it lacks the blocks. Nothing gets lost.
#[tokio::test]
async fn spends_without_room_come_again() {
    let [a, b] = std::array::from_fn(|_| Arc::new(Toy::default()));
    a.extend("a", 3);
    a.mine("early", &["a2"], EARLY);
    // Three in a message, and all need the early block.
    let many = 3 * (MAX_HELD + MAX_ON_WAY);
    for n in 0..many {
        a.mine(&format!("b{n}"), &["early"], VALID);
        a.spend(&format!("b{n}"));
    }
    let node_a = start(&a, 1, "g", &[(id(2), nowhere())]).await;
    let node_b = start(&b, 2, "g", &[node_a.peer()]).await;
    until("B has the first blocks", || b.names().len() == 3).await;
    tokio::time::sleep(RETRY * 2).await;
    assert!(b.spends.lock().unwrap().is_empty());
    b.late.store(true, Ordering::Relaxed);
    until("B has all spends", || {
        b.spends.lock().unwrap().len() == many
    })
    .await;
    assert!(!b.refused.load(Ordering::Relaxed), "offered too early");
    assert_eq!(a.refusals() + b.refusals(), 0);
    for node in [node_a, node_b] {
        node.stop().await;
    }
}
