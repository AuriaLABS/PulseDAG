//! The GD-08 study node as seen by its peers.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::SocketAddr,
    path::Path,
    time::Instant,
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    errors::PulseError,
    hybrid_mempool_v3::{
        AttemptedAuthorizationBudgetV3, DormantHybridMempoolAdmissionV3,
        DormantHybridMempoolRejectV3 as Refusal,
    },
    tx_v3::{compute_txid_v3, compute_wtxid_v3},
    tx_v3_bin::{decode_transaction_v3_bin, encode_transaction_v3_bin, wtxid_from_wire_v3_bin},
    types::{BlockId, Transaction},
};
use pulsedag_p2p::{
    gd08_sync::{
        Gd08Offer, Gd08Spends, Gd08SyncEvent, Gd08SyncHost, Gd08Verdict, Keypair, Multiaddr,
        PeerId, Protocol,
    },
    load_or_create_identity,
};
use pulsedag_rpc::pulsehash_d8_study::Gd08AdmissionError;
use pulsedag_storage::Gd08JournalError;

use super::{Duration, Gd08WorkHost, Host, USAGE};

/// How far a peer's block may be ahead of the local clock. Local policy, not consensus.
const MAX_AHEAD_NS: u64 = 2_000_000_000;
/// Signature checks spent on the spends of all peers per window. A full block needs 128.
const CHECKS_PER_WINDOW: u64 = 512;
/// Spends in one answer.
const SPENDS: usize = 512;
const WINDOW: Duration = Duration::from_secs(1);
/// The newest blocks whose spends are found again: half a minute. Blocks beside each other
/// hold many of the same spends, and the pool drops them with the first one.
const SETTLED_BLOCKS: usize = 64;
/// The newest spends that came from peers, whether they were checked or not. This and the
/// size of a spend bound the memory: 128 MiB at most, and 22 MiB if each has one input.
const NOTED_SPENDS: usize = 4_096;
const NOTED_BYTES: usize = 128 << 20;

pub struct Peers {
    pub key: Keypair,
    pub address: Multiaddr,
    pub peers: BTreeMap<PeerId, Multiaddr>,
}

impl Peers {
    /// `P2P_KEY_FILE LOOPBACK_IP:PORT PEER_ID@LOOPBACK_IP:PORT...`, or nothing at all.
    pub fn parse(args: &[String]) -> Result<Option<Self>> {
        let [file, address, peers @ ..] = args else {
            ensure!(args.is_empty(), "usage: {USAGE}");
            return Ok(None);
        };
        let address = loopback(address)?;
        let mut known = BTreeMap::new();
        for peer in peers {
            let Some((id, address)) = peer.split_once('@') else {
                bail!("usage: {USAGE}");
            };
            let id: PeerId = id.parse().context("invalid peer ID")?;
            ensure!(
                known.insert(id, loopback(address)?).is_none(),
                "repeated peer {id}"
            );
        }
        ensure!(!known.is_empty(), "usage: {USAGE}");
        let key = key(Path::new(file))?;
        ensure!(
            !known.contains_key(&key.public().to_peer_id()),
            "a node cannot be its own peer"
        );
        Ok(Some(Self {
            key,
            address,
            peers: known,
        }))
    }
}

/// Read the key, or create it on first use.
pub fn key(file: &Path) -> Result<Keypair> {
    load_or_create_identity(Some(file))
        .map(|identity| identity.keypair)
        .map_err(|error| anyhow!("{error}"))
}

fn loopback(address: &str) -> Result<Multiaddr> {
    let address: SocketAddr = address.parse().context("invalid P2P address")?;
    ensure!(
        address.ip().is_loopback(),
        "GD-08 study nodes only connect on loopback addresses"
    );
    Ok(Multiaddr::from(address.ip()).with(Protocol::Tcp(address.port())))
}

pub struct SpendWindow(Instant, AttemptedAuthorizationBudgetV3);

impl Default for SpendWindow {
    fn default() -> Self {
        Self(
            Instant::now(),
            AttemptedAuthorizationBudgetV3::new(CHECKS_PER_WINDOW),
        )
    }
}

/// The newest spends of the peers by witness identity, oldest first.
#[derive(Default)]
pub struct Noted {
    spends: BTreeMap<String, Vec<u8>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl Noted {
    fn add(&mut self, id: String, wire: &[u8]) {
        if self.spends.contains_key(&id) {
            return;
        }
        self.bytes += wire.len();
        self.spends.insert(id.clone(), wire.to_vec());
        self.order.push_back(id);
        while self.order.len() > NOTED_SPENDS || self.bytes > NOTED_BYTES {
            let oldest = self.order.pop_front();
            if let Some(wire) = oldest.and_then(|id| self.spends.remove(&id)) {
                self.bytes -= wire.len();
            }
        }
    }
}

/// Where the spends of the newest accepted blocks are.
#[derive(Default)]
pub struct Settled {
    /// Blocks accepted so far that were looked at or left out.
    cursor: u64,
    blocks: VecDeque<(BlockId, Vec<String>)>,
    /// Block and position by witness identity.
    spends: BTreeMap<String, (BlockId, usize)>,
}

impl Settled {
    fn add(&mut self, block: BlockId, spends: Vec<String>) {
        for (at, spend) in spends.iter().enumerate() {
            self.spends.insert(spend.clone(), (block.clone(), at));
        }
        self.blocks.push_back((block, spends));
        if self.blocks.len() <= SETTLED_BLOCKS {
            return;
        }
        if let Some((oldest, spends)) = self.blocks.pop_front() {
            for spend in spends {
                // A newer block may hold it too.
                if self
                    .spends
                    .get(&spend)
                    .is_some_and(|(block, _)| *block == oldest)
                {
                    self.spends.remove(&spend);
                }
            }
        }
    }
}

impl Host {
    /// Spends with these identities that came from peers.
    fn noted(&self, ids: &BTreeSet<&str>) -> Result<BTreeMap<String, Transaction>, String> {
        let wires: Vec<_> = {
            let noted = self.noted.lock().map_err(text)?;
            let find = |id: &&str| Some(((*id).to_owned(), noted.spends.get(*id)?.clone()));
            ids.iter().filter_map(find).collect()
        };
        let mut found = BTreeMap::new();
        for (id, wire) in wires {
            // Nothing says that it is a spend at all.
            if let Some(spend) = self.decode(&wire)? {
                found.insert(id, spend);
            }
        }
        Ok(found)
    }

    /// Spends with these identities in the newest accepted blocks.
    fn settled(&self, ids: &BTreeSet<&str>) -> Result<BTreeMap<String, Transaction>, String> {
        let mut settled = self.settled.lock().map_err(text)?;
        let (accepted, _) = self.accepted_since(u64::MAX, 0)?;
        let since = settled
            .cursor
            .max(accepted.saturating_sub(SETTLED_BLOCKS as u64));
        let (_, blocks) = self.accepted_since(since, SETTLED_BLOCKS)?;
        settled.cursor = since + blocks.len() as u64;
        for id in blocks {
            let body = self.body(&id)?.ok_or("missing accepted body")?;
            let spends = body.transactions.iter().skip(1);
            let spends = spends.map(|spend| self.witness_id(spend));
            settled.add(id, spends.collect::<Result<_, _>>()?);
        }
        let mut wanted: BTreeMap<&str, Vec<(&str, usize)>> = BTreeMap::new();
        for id in ids {
            if let Some((block, at)) = settled.spends.get(*id) {
                wanted.entry(block).or_default().push((id, *at));
            }
        }
        let mut found = BTreeMap::new();
        for (block, spends) in wanted {
            let body = self.body(block)?.ok_or("missing accepted body")?;
            for (id, at) in spends {
                if let Some(spend) = body.transactions.get(at + 1) {
                    found.insert(id.to_owned(), spend.clone());
                }
            }
        }
        Ok(found)
    }
}

/// What a refusal by the pool means for a peer's spend.
fn offer(refusal: &Refusal) -> Gd08Offer {
    match refusal {
        // Blocks make room, and time brings new checks.
        Refusal::Capacity | Refusal::AuthorizationBudget { .. } | Refusal::StaleEpoch { .. } => {
            Gd08Offer::Busy
        }
        Refusal::Invalid(_) | Refusal::Decode(_) | Refusal::InvalidLimits => Gd08Offer::Refused,
        // Held already, or not wanted beside what is held.
        Refusal::DuplicateWitness | Refusal::WitnessVariantLimit | Refusal::Conflict { .. } => {
            Gd08Offer::Known
        }
    }
}

/// The first of `spends`, which are all until `until`, as many as fit and at least one.
fn first(until: u64, spends: Vec<(u64, String, Vec<u8>)>, max_bytes: usize) -> Gd08Spends {
    let (mut wires, mut bytes, mut last) = (Vec::new(), 0, 0);
    for (admission, id, wire) in spends {
        bytes += wire.len();
        if bytes > max_bytes && !wires.is_empty() {
            return Gd08Spends { until: last, wires };
        }
        last = admission;
        wires.push((id, wire));
    }
    Gd08Spends { until, wires }
}

fn text(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

impl Gd08SyncHost for Host {
    fn accepted_since(&self, since: u64, limit: usize) -> Result<(u64, Vec<BlockId>), String> {
        self.rpc
            .journal()
            .accepted_since(since, limit)
            .map_err(text)
    }

    fn missing(&self, ids: Vec<BlockId>) -> Result<Vec<BlockId>, String> {
        self.rpc.journal().missing(ids).map_err(text)
    }

    fn body(&self, id: &str) -> Result<Option<BlockEnvelopeV3>, String> {
        self.rpc.journal().body(id).map_err(text)
    }

    fn accept(&self, block: &BlockEnvelopeV3) -> Result<Gd08Verdict, String> {
        let known = || {
            self.missing(vec![block.hash.clone()])
                .map(|missing| missing.is_empty())
        };
        if known()? {
            return Ok(Gd08Verdict::Known);
        }
        if block.header.timestamp_ns > self.now_ns().saturating_add(MAX_AHEAD_NS) {
            return Ok(Gd08Verdict::Early);
        }
        match self.rpc.journal().accept(block) {
            Ok(_) => {
                println!(
                    "GD08_STUDY_PEER_BLOCK {} height={} transactions={}",
                    block.hash,
                    block.header.height,
                    block.transactions.len()
                );
                Ok(Gd08Verdict::New)
            }
            Err(Gd08JournalError::MissingParent) => Ok(Gd08Verdict::MissingParent),
            Err(Gd08JournalError::BelowFinality) => Ok(Gd08Verdict::BelowFinality),
            // Two peers may send the same block at the same time.
            Err(Gd08JournalError::Rejected(_)) if known()? => Ok(Gd08Verdict::Known),
            Err(Gd08JournalError::Rejected(reason)) => Ok(Gd08Verdict::Invalid(reason)),
            Err(error) => Err(text(error)),
        }
    }

    fn encode(&self, spend: &Transaction) -> Result<Vec<u8>, String> {
        encode_transaction_v3_bin(spend).map_err(text)
    }

    fn decode(&self, wire: &[u8]) -> Result<Option<Transaction>, String> {
        let Ok(mut spend) = decode_transaction_v3_bin(wire) else {
            return Ok(None);
        };
        spend.txid = compute_txid_v3(&spend, self.binding).map_err(text)?;
        Ok(Some(spend))
    }

    fn witness_id(&self, spend: &Transaction) -> Result<String, String> {
        compute_wtxid_v3(spend, self.binding).map_err(text)
    }

    fn note_spends(&self, wires: &[Vec<u8>]) -> Vec<String> {
        let ids = wires
            .iter()
            .map(|wire| wtxid_from_wire_v3_bin(wire, self.binding));
        let ids: Vec<_> = ids.collect();
        // Without it, spends are only asked for more often.
        if let Ok(mut noted) = self.noted.lock() {
            for (id, wire) in ids.iter().zip(wires) {
                noted.add(id.clone(), wire);
            }
        }
        ids
    }

    fn known_spends(&self, ids: &[String]) -> Result<Vec<Option<Transaction>>, String> {
        let mut left: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
        let mut known = self.noted(&left)?;
        left.retain(|id| !known.contains_key(*id));
        if !left.is_empty() {
            known.append(&mut self.settled(&left)?);
            left.retain(|id| !known.contains_key(*id));
        }
        // Last, because the pool is busy while it checks spends.
        if !left.is_empty() {
            known.append(&mut self.rpc.held(&left).map_err(text)?);
        }
        // Taken out: a body holds no spend twice.
        Ok(ids.iter().map(|id| known.remove(id)).collect())
    }

    fn admitted(&self) -> Result<u64, String> {
        self.rpc.admitted().map_err(text)
    }

    fn pending_since(&self, since: u64, max_bytes: usize) -> Result<Gd08Spends, String> {
        let (admitted, spends) = self.rpc.pending_since(since, SPENDS).map_err(text)?;
        let until = if spends.len() < SPENDS {
            admitted
        } else {
            spends.last().map_or(since, |(admission, _)| *admission)
        };
        let wires = spends
            .iter()
            .map(|(admission, spend)| {
                let wire = encode_transaction_v3_bin(spend)?;
                Ok((
                    *admission,
                    wtxid_from_wire_v3_bin(&wire, self.binding),
                    wire,
                ))
            })
            .collect::<Result<_, PulseError>>()
            .map_err(text)?;
        Ok(first(until, wires, max_bytes))
    }

    fn admit(&self, wire: &[u8]) -> Result<Gd08Offer, String> {
        let mut window = self.peer_spends.lock().map_err(text)?;
        if window.0.elapsed() >= WINDOW {
            *window = SpendWindow::default();
        }
        match self.rpc.admit(wire, &mut window.1) {
            Ok(DormantHybridMempoolAdmissionV3::Admitted { .. }) => Ok(Gd08Offer::New),
            Ok(DormantHybridMempoolAdmissionV3::WitnessVariantRecorded { .. }) => {
                Ok(Gd08Offer::Known)
            }
            Err(Gd08AdmissionError::Unavailable(error)) => Err(text(error)),
            // Not held against the peer: its state may differ from this one.
            Err(Gd08AdmissionError::Refused(refusal)) => Ok(offer(&refusal)),
        }
    }

    fn event(&self, event: Gd08SyncEvent) {
        let mut connected = match self.connected.lock() {
            Ok(connected) => connected,
            Err(poisoned) => poisoned.into_inner(),
        };
        match event {
            Gd08SyncEvent::Connected(peer) => {
                connected.insert(peer);
                println!("GD08_STUDY_PEER {peer} connected");
            }
            Gd08SyncEvent::Disconnected(peer) => {
                connected.remove(&peer);
                println!("GD08_STUDY_PEER {peer} disconnected");
            }
            Gd08SyncEvent::Diverged(peer) => println!(
                "GD08_STUDY_PEER {peer} diverged: it has blocks below the finality point of \
                 this node. If the tips stay different, choose one history and delete the other"
            ),
            Gd08SyncEvent::Refused(peer, reason) => {
                connected.remove(&peer);
                println!("GD08_STUDY_PEER {peer} refused: {reason}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_pool_only_delays_a_spend() {
        for refusal in [
            Refusal::Capacity,
            Refusal::AuthorizationBudget { required: 1 },
        ] {
            assert_eq!(offer(&refusal), Gd08Offer::Busy);
        }
        assert_eq!(offer(&Refusal::DuplicateWitness), Gd08Offer::Known);
        assert_eq!(offer(&Refusal::Invalid(String::new())), Gd08Offer::Refused);
    }

    #[test]
    fn noted_spends_are_bounded() {
        let mut noted = Noted::default();
        for n in 0..NOTED_SPENDS + 2 {
            noted.add(n.to_string(), &[0; 3]);
            noted.add(n.to_string(), &[0; 3]);
        }
        assert_eq!(noted.spends.len(), NOTED_SPENDS);
        assert_eq!(noted.bytes, 3 * NOTED_SPENDS);
        assert!(!noted.spends.contains_key("1") && noted.spends.contains_key("2"));
        noted.add("long".into(), &vec![0; NOTED_BYTES]);
        assert_eq!(noted.order, ["long"]);
    }

    #[test]
    fn spends_are_found_in_the_newest_blocks_only() {
        let mut settled = Settled::default();
        let spends = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        settled.add("first".into(), spends(&["old", "both"]));
        for n in 1..SETTLED_BLOCKS {
            settled.add(format!("{n}"), vec![]);
        }
        assert_eq!(settled.spends["old"], ("first".into(), 0));
        settled.add("last".into(), spends(&["new", "both"]));
        assert!(!settled.spends.contains_key("old"));
        assert_eq!(settled.spends["both"], ("last".into(), 1));
        assert_eq!(settled.blocks.len(), SETTLED_BLOCKS);
    }

    #[test]
    fn a_long_answer_ends_where_the_next_one_starts() {
        let spends = || {
            vec![
                (3, "a".into(), vec![1; 40]),
                (7, "b".into(), vec![2; 40]),
                (8, "c".into(), vec![3; 90]),
            ]
        };
        let answer = |max| {
            let spends = first(9, spends(), max);
            (spends.until, spends.wires.len())
        };
        assert_eq!(answer(1), (3, 1));
        assert_eq!(answer(80), (7, 2));
        assert_eq!(answer(169), (7, 2));
        assert_eq!(answer(170), (9, 3));
        assert_eq!(first(9, vec![], 1).until, 9);
    }
}
