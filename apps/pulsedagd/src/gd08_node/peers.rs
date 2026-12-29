//! The GD-08 study node as seen by its peers.

use std::{collections::BTreeMap, net::SocketAddr, path::Path, time::Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    hybrid_mempool_v3::{
        AttemptedAuthorizationBudgetV3, DormantHybridMempoolAdmissionV3,
        DormantHybridMempoolRejectV3 as Refusal,
    },
    tx_v3_bin::encode_transaction_v3_bin,
    types::BlockId,
};
use pulsedag_p2p::{
    gd08_sync::{
        Gd08Offer, Gd08SyncEvent, Gd08SyncHost, Gd08Verdict, Keypair, Multiaddr, PeerId, Protocol,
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
const WINDOW: Duration = Duration::from_secs(1);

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
            // Two peers may send the same block at the same time.
            Err(Gd08JournalError::Rejected(_)) if known()? => Ok(Gd08Verdict::Known),
            Err(Gd08JournalError::Rejected(reason)) => Ok(Gd08Verdict::Invalid(reason)),
            Err(error) => Err(text(error)),
        }
    }

    fn pending(&self) -> Result<Vec<Vec<u8>>, String> {
        let spends = self.rpc.pending_spends().map_err(text)?;
        spends
            .iter()
            .map(|spend| encode_transaction_v3_bin(spend).map_err(text))
            .collect()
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
            Err(Gd08AdmissionError::Refused(refusal)) => Ok(match refusal {
                Refusal::AuthorizationBudget { .. } => Gd08Offer::Busy,
                Refusal::Invalid(_) => Gd08Offer::Refused,
                // Held already, or not wanted beside what is held.
                _ => Gd08Offer::Known,
            }),
        }
    }

    fn event(&self, event: Gd08SyncEvent) {
        match event {
            Gd08SyncEvent::Connected(peer) => println!("GD08_STUDY_PEER {peer} connected"),
            Gd08SyncEvent::Disconnected(peer) => println!("GD08_STUDY_PEER {peer} disconnected"),
            Gd08SyncEvent::Refused(peer, reason) => {
                println!("GD08_STUDY_PEER {peer} refused: {reason}");
            }
        }
    }
}
