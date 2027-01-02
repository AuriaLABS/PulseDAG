//! Block and spend exchange between GD-08 study nodes (#1410, #1466).
//!
//! Nodes connect over TCP and Noise, and only with peers whose ID was configured. The
//! protocol name carries the genesis hash, so two networks cannot talk to each other.
//!
//! A node tells its peers how many blocks it has accepted. A peer that is behind asks for
//! the IDs after its cursor, in the order of acceptance, and then for the bodies it lacks.
//! That order always puts parents first, so one path serves both a new node and a live
//! relay, and there are no orphans to hold. Cursors live as long as a connection.
//!
//! A node sends the outline of each new block to its peers at once: the block with its first
//! transaction, and the identities of the others. The peer takes those from the spends that
//! it knows, and asks for the rest. The identities cover the signatures, so the result is
//! the body that the sender has, and it is validated like any other. An outline says which
//! of the sender's blocks it follows. A peer that is behind keeps it until it has those.
//!
//! Pending spends are sent at once too, so that they arrive before the blocks that hold
//! them. They say how many blocks their sender had, and wait until that many are accepted
//! here, because they may use coins of those blocks. A peer with no room for them gets them
//! again later. They travel in their canonical bytes, also within blocks.
//!
//! Nothing a peer says is trusted. [`Gd08SyncHost::accept`] validates every block, and a
//! peer that sends an invalid one is refused until the node restarts.
//!
//! Noise identities are classical Ed25519. IDs are listed from the first block on every
//! new connection. Two peers may send the same body or spend. A peer does not get back what
//! it has sent.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::Future,
    io,
    sync::Arc,
    time::Duration,
};

use libp2p::{
    allow_block_list::{self, AllowedPeers},
    connection_limits::{self, ConnectionLimits},
    core::upgrade::{NegotiationError, Version},
    futures::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        StreamExt,
    },
    noise, ping,
    request_response::{
        self, OutboundFailure, OutboundRequestId, ProtocolSupport, ResponseChannel,
    },
    swarm::{
        dial_opts::{DialOpts, PeerCondition},
        NetworkBehaviour, SwarmEvent,
    },
    tcp, yamux, StreamProtocol, Swarm, SwarmBuilder,
};
pub use libp2p::{identity::Keypair, multiaddr::Protocol, Multiaddr, PeerId};
use pulsedag_core::{
    block_envelope_v3::{BlockEnvelopeV3, DormantNativeHybridBodyBudgetV3},
    types::{BlockId, Transaction},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::{
    sync::{mpsc, Notify},
    time::{Instant, MissedTickBehavior},
};

/// IDs in one page.
const PAGE: usize = 512;
/// Bodies asked for at once. The answer may hold fewer.
const BATCH: usize = 64;
/// More new blocks than this at once are not sent but asked for.
const PUSH: usize = 16;
/// Outlines of one peer that wait for earlier blocks. Each is about 10 KB.
const MAX_PUSHED: usize = 64;
/// So many of them are completed at the same time. They are still accepted in order.
const COMPLETING: usize = 8;
/// Blocks that a peer is known to have, so that they are not sent back.
const SEEN: usize = 64;
/// In one outline. A valid block has fewer: each needs a signature check.
const MAX_SPENDS: usize =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS.max_hybrid_authorizations;
/// Canonical spends in one message. It always holds at least one.
const SPENDS_TARGET_BYTES: usize = 256 << 10;
/// Messages with spends on their way to one peer.
const MAX_ON_WAY: usize = 32;
/// Messages with spends of one peer that wait here. More are sent again later.
const MAX_HELD: usize = 64;
/// The newest spends that a peer is known to have, so that they are not sent back.
const SEEN_SPENDS: usize = 4_096;
/// An answer stops growing here. It always holds at least one block of up to 2 MiB.
const ANSWER_TARGET_BYTES: usize = 4 << 20;
const MAX_ANSWER_BYTES: u64 = 8 << 20;
const MAX_REQUEST_BYTES: u64 = 2 << 20;
/// Requests of one connection in both directions at the same time. More are lost, so there is
/// room for all the spends and outlines that may be on their way.
const MAX_STREAMS: usize = 2 * (MAX_ON_WAY + PUSH) + 32;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Before a peer is asked again after a failure, and between the first dials.
const RETRY: Duration = Duration::from_secs(1);
/// The wait between dials doubles up to this until the peer answers something.
const MAX_REDIAL: Duration = Duration::from_secs(32);

/// What [`Gd08SyncHost::accept`] did with a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gd08Verdict {
    /// Accepted now. It is on disk.
    New,
    Known,
    /// Its timestamp is ahead of the local clock. It is asked for again later.
    Early,
    /// It leaves the local history below the finality point. The peer saw another
    /// history first, and did nothing wrong.
    BelowFinality,
    /// A parent is not accepted.
    MissingParent,
    Invalid(String),
}

/// What [`Gd08SyncHost::admit`] did with a spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gd08Offer {
    /// Held now, and worth relaying.
    New,
    Known,
    /// Not valid on the local state.
    Refused,
    /// No room or no signature checks are left for now. It is offered again later.
    Busy,
}

/// Pending spends of a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gd08Spends {
    /// The admission up to which these are all.
    pub until: u64,
    /// Witness identity and canonical bytes of each.
    pub wires: Vec<(String, Vec<u8>)>,
}

/// The accepted history. Calls block and run outside the async workers. An error means
/// that the history cannot be used any more, and ends the exchange.
pub trait Gd08SyncHost: Send + Sync + 'static {
    /// Blocks accepted so far and up to `limit` IDs after `since`, in that order.
    fn accepted_since(&self, since: u64, limit: usize) -> Result<(u64, Vec<BlockId>), String>;
    /// Those of `ids` that are not accepted, in the given order.
    fn missing(&self, ids: Vec<BlockId>) -> Result<Vec<BlockId>, String>;
    fn body(&self, id: &str) -> Result<Option<BlockEnvelopeV3>, String>;
    fn accept(&self, block: &BlockEnvelopeV3) -> Result<Gd08Verdict, String>;
    /// The canonical bytes of an accepted spend.
    fn encode(&self, spend: &Transaction) -> Result<Vec<u8>, String>;
    /// `None` if these are not the canonical bytes of a spend.
    fn decode(&self, wire: &[u8]) -> Result<Option<Transaction>, String>;
    /// Commits to every byte of a spend, with its signatures.
    fn witness_id(&self, spend: &Transaction) -> Result<String, String>;
    /// Spends of a peer that were not offered yet. Nothing was checked, but
    /// [`Self::known_spends`] may find them: the identity commits to all of it.
    /// Returns their identities.
    fn note_spends(&self, wires: &[Vec<u8>]) -> Vec<String>;
    /// The spends with these identities that are at hand, by position. Any may be left out,
    /// and a repeated one is given once at most.
    fn known_spends(&self, ids: &[String]) -> Result<Vec<Option<Transaction>>, String>;
    /// Spends admitted so far, pending or not.
    fn admitted(&self) -> Result<u64, String>;
    /// Pending spends after admission `since`, oldest first and up to `max_bytes`, unless
    /// the first one alone is longer.
    fn pending_since(&self, since: u64, max_bytes: usize) -> Result<Gd08Spends, String>;
    /// Offer a peer's spend.
    fn admit(&self, wire: &[u8]) -> Result<Gd08Offer, String>;
    fn event(&self, event: Gd08SyncEvent);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gd08SyncEvent {
    Connected(PeerId),
    Disconnected(PeerId),
    /// The peer has blocks below the finality point of this node. If they keep coming,
    /// both follow different histories, and only an operator can choose one.
    Diverged(PeerId),
    /// The peer broke the protocol. It is refused until the node restarts.
    Refused(PeerId, String),
}

/// Tells a running exchange that a block or a spend was accepted locally.
#[derive(Clone, Default)]
pub struct Gd08Relay(Arc<Notify>);

impl Gd08Relay {
    pub fn changed(&self) {
        self.0.notify_one();
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Request {
    /// The sender has accepted `blocks` blocks. The receiver has them too, except perhaps for
    /// some of the first `after`.
    News {
        after: u64,
        blocks: u64,
    },
    /// The sender has just accepted this block, as number `at`. About earlier ones it says
    /// the same as `News`. Messages may overtake each other, so the numbers give the order.
    New {
        after: u64,
        at: u64,
        outline: Outline,
    },
    /// Pending spends, valid on the first `blocks` blocks of the sender.
    Spends {
        blocks: u64,
        #[serde(skip)]
        wires: Vec<Vec<u8>>,
    },
    Since(u64),
    Blocks(Vec<BlockId>),
    /// Spends of a block by their position in its outline, in rising order.
    Parts(BlockId, Vec<usize>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    blocks: u64,
    spends: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Answer {
    Done,
    /// No room for these spends now.
    Later,
    Page {
        accepted: u64,
        ids: Vec<BlockId>,
    },
    /// Blocks with their first transaction only, and how many follow in each. All of those
    /// are in `wires`.
    Blocks {
        blocks: Vec<(BlockEnvelopeV3, usize)>,
        #[serde(skip)]
        wires: Vec<Vec<u8>>,
    },
    Parts {
        #[serde(skip)]
        wires: Vec<Vec<u8>>,
    },
}

/// The spends in a message travel after the rest of it, as they are.
trait Message: Serialize + DeserializeOwned {
    const MAX_WIRES: usize;

    fn wires(&mut self) -> Option<&mut Vec<Vec<u8>>>;
}

impl Message for Request {
    const MAX_WIRES: usize = MAX_SPENDS;

    fn wires(&mut self) -> Option<&mut Vec<Vec<u8>>> {
        match self {
            Self::Spends { wires, .. } => Some(wires),
            _ => None,
        }
    }
}

impl Message for Answer {
    const MAX_WIRES: usize = BATCH * MAX_SPENDS;

    fn wires(&mut self) -> Option<&mut Vec<Vec<u8>>> {
        match self {
            Self::Blocks { wires, .. } | Self::Parts { wires } => Some(wires),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outline {
    /// With its first transaction only.
    block: BlockEnvelopeV3,
    /// Witness identities of the others.
    spends: Vec<String>,
}

/// An outline and the spends that are found so far.
struct Partial {
    block: BlockEnvelopeV3,
    spends: Vec<Option<Transaction>>,
}

#[derive(Debug, Clone, Default)]
struct Codec;

/// The peer does not speak this protocol. A request goes out before the peer agrees, so this
/// also shows as an error of reading or writing.
fn other_network(error: &OutboundFailure) -> bool {
    match error {
        OutboundFailure::UnsupportedProtocols => true,
        OutboundFailure::Io(error) => error
            .get_ref()
            .and_then(|error| error.downcast_ref())
            .is_some_and(|error| matches!(error, NegotiationError::Failed)),
        _ => false,
    }
}

/// A message is its JSON and then its spends, each after its length. This takes the first
/// piece off. `None` if it is cut short.
fn piece(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, rest) = bytes.split_first_chunk()?;
    rest.split_at_checked(u32::from_le_bytes(*length) as usize)
}

async fn read<T: Message>(io: &mut (impl AsyncRead + Unpin + Send), max: u64) -> io::Result<T> {
    let invalid = |reason| io::Error::new(io::ErrorKind::InvalidData, reason);
    let mut bytes = Vec::new();
    io.take(max + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > max {
        return Err(invalid("too long"));
    }
    // Also if the peer closes the connection in the middle, so this is not held against it.
    let cut = || io::Error::from(io::ErrorKind::UnexpectedEof);
    let (json, mut rest) = piece(&bytes).ok_or_else(cut)?;
    let mut message: T = serde_json::from_slice(json)?;
    let mut spends = Vec::new();
    while !rest.is_empty() {
        let (spend, after) = piece(rest).ok_or_else(cut)?;
        // Each one takes memory of its own, however short it is.
        if spend.is_empty() || spends.len() == T::MAX_WIRES {
            return Err(invalid("empty spend or too many"));
        }
        spends.push(spend.to_vec());
        rest = after;
    }
    match message.wires() {
        Some(wires) => *wires = spends,
        None if spends.is_empty() => {}
        None => return Err(invalid("spends where none belong")),
    }
    Ok(message)
}

async fn write(
    io: &mut (impl AsyncWrite + Unpin + Send),
    mut message: impl Message,
) -> io::Result<()> {
    let wires = message.wires().map(std::mem::take).unwrap_or_default();
    let json = serde_json::to_vec(&message)?;
    let mut bytes = Vec::new();
    for piece in std::iter::once(&json).chain(&wires) {
        let length = u32::try_from(piece.len()).map_err(io::Error::other)?;
        bytes.extend(length.to_le_bytes());
        bytes.extend(piece);
    }
    io.write_all(&bytes).await?;
    io.close().await
}

impl request_response::Codec for Codec {
    type Protocol = StreamProtocol;
    type Request = Request;
    type Response = Answer;

    async fn read_request<T>(&mut self, _: &StreamProtocol, io: &mut T) -> io::Result<Request>
    where
        T: AsyncRead + Unpin + Send,
    {
        read(io, MAX_REQUEST_BYTES).await
    }

    async fn read_response<T>(&mut self, _: &StreamProtocol, io: &mut T) -> io::Result<Answer>
    where
        T: AsyncRead + Unpin + Send,
    {
        read(io, MAX_ANSWER_BYTES).await
    }

    async fn write_request<T>(
        &mut self,
        _: &StreamProtocol,
        io: &mut T,
        request: Request,
    ) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write(io, request).await
    }

    async fn write_response<T>(
        &mut self,
        _: &StreamProtocol,
        io: &mut T,
        answer: Answer,
    ) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        write(io, answer).await
    }
}

#[derive(NetworkBehaviour)]
struct Behaviour {
    allowed: allow_block_list::Behaviour<AllowedPeers>,
    limits: connection_limits::Behaviour,
    ping: ping::Behaviour,
    exchange: request_response::Behaviour<Codec>,
}

/// What the node is doing to catch up with one peer.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    Idle,
    /// Asked and not answered yet.
    Asked(OutboundRequestId),
    /// The answer is being checked.
    Working,
}

/// A block that the peer sent, on its way to being complete.
enum Sent {
    New(Outline),
    /// Its spends are being looked up or added.
    Working,
    /// The peer was asked for the spends that it lacks.
    Asked(OutboundRequestId, Partial),
    /// `None` if it is accepted already.
    Ready(Option<Partial>),
}

struct Peer {
    address: Multiaddr,
    dial_at: Instant,
    redial: Duration,
}

struct Link {
    /// Distinguishes this connection from an earlier one to the same peer.
    session: u64,
    /// Blocks the peer says it has accepted, and that all after `known_after` are here.
    theirs: u64,
    known_after: u64,
    /// How many of those, in its order, are accepted here.
    cursor: u64,
    /// Missing here, of the page that was asked for after `page_start` and ends at `page_end`.
    page: VecDeque<BlockId>,
    page_start: u64,
    page_end: u64,
    /// The peer has blocks that it did not send, so its list is needed. What it sends is used
    /// as soon as the blocks before are here.
    behind: bool,
    /// Since when blocks are missing that should be on their way.
    waiting: Option<Instant>,
    /// By the number of each among the peer's blocks, with the number that it needs.
    pushed: BTreeMap<u64, (u64, Sent)>,
    /// How many of them are being looked up.
    looking: usize,
    /// The number of the sent block that is being accepted.
    accepting: Option<u64>,
    /// The newest blocks that the peer is known to have.
    seen: VecDeque<BlockId>,
    /// The peer has all blocks that were counted here after this one. It is the last one sent.
    last: u64,
    step: Step,
    not_before: Instant,
    /// A block was left out for its depth. Its descendants then lack a parent here.
    diverged: bool,
    spends: SpendLink,
    /// What the peer was last told, and whether it has answered.
    told: Option<u64>,
    telling: Option<OutboundRequestId>,
}

/// One message at a time for what a peer missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeat {
    Reading,
    Asked(OutboundRequestId),
}

/// Spends that need that many of the peer's blocks.
type Held = (u64, VecDeque<Vec<u8>>);

/// Spends that come from a peer and go to it.
struct SpendLink {
    /// Received and not offered yet.
    held: VecDeque<Held>,
    /// Parts that are being noted. Most of them are held afterwards.
    noting: usize,
    offering: bool,
    not_before: Instant,
    /// Identities of the newest ones that it has sent.
    seen: BTreeSet<String>,
    order: VecDeque<String>,
    /// The admission up to which they were sent once.
    sent: u64,
    reading: bool,
    /// Messages without an answer, and the admissions that each covers.
    on_way: BTreeMap<OutboundRequestId, (u64, u64)>,
    /// Admissions that did not arrive or found no room. New spends do not wait for them.
    missed: Option<(u64, u64)>,
    repeating: Option<Repeat>,
    repeat_after: Instant,
}

/// Results of blocking work. Sessions tell whether the connection is still the same.
enum Done {
    /// `None` if the request was not acceptable.
    Serve(PeerId, ResponseChannel<Answer>, Option<Answer>),
    /// The blocks of a page that are missing here.
    Page(PeerId, u64, Vec<BlockId>),
    /// How many blocks of a batch are accepted here or left out, whether any was left out
    /// for its depth, and what stopped the rest.
    Batch(PeerId, u64, Batch),
    /// The same for a block that the peer sent.
    Pushed(PeerId, u64, Batch),
    /// What is known of the sent block with this number. `None` if it is accepted already.
    Looked(PeerId, u64, u64, Option<Partial>),
    /// A sent block with the spends that it lacked, or `None` if they were malformed.
    Filled(PeerId, u64, u64, Option<Partial>),
    /// How many blocks were accepted here before these.
    Push(u64, Vec<Outline>),
    /// The next held part of a peer, if there is room, and the identities of its spends.
    Noted(PeerId, u64, Option<Held>, Vec<String>),
    /// The spends of the first held part that are left because the host was busy.
    Offered(PeerId, u64, VecDeque<Vec<u8>>),
    /// Spends for a peer after admission `since`, and how many blocks are accepted here.
    Send {
        peer: PeerId,
        session: u64,
        since: u64,
        blocks: u64,
        spends: Gd08Spends,
        /// For the second time.
        repeat: bool,
    },
    /// What is accepted here.
    Count(Counts),
    Failed(String),
}

struct Batch {
    done: usize,
    diverged: bool,
    stopped: Option<Gd08Verdict>,
}

pub struct Gd08Sync<H> {
    host: Arc<H>,
    swarm: Swarm<Behaviour>,
    peers: BTreeMap<PeerId, Peer>,
    links: BTreeMap<PeerId, Link>,
    sessions: u64,
    /// What is accepted here, without blocks whose outlines are not sent yet.
    ours: Counts,
    /// Blocks accepted here, as last read, and how many of them were looked at for outlines.
    accepted: u64,
    outlined: Option<u64>,
    /// One after the other, so that they leave in order.
    outlining: bool,
    relay: Gd08Relay,
    sender: mpsc::UnboundedSender<Done>,
    done: mpsc::UnboundedReceiver<Done>,
}

impl<H: Gd08SyncHost> Gd08Sync<H> {
    /// Listen for `peers` and nobody else. `genesis` is the hash of the pinned genesis.
    /// Returns once the address is bound.
    pub async fn listen(
        host: Arc<H>,
        relay: Gd08Relay,
        key: Keypair,
        genesis: &str,
        address: Multiaddr,
        peers: BTreeMap<PeerId, Multiaddr>,
    ) -> Result<(Self, Multiaddr), String> {
        let protocol = StreamProtocol::try_from_owned(format!("/pulsedag/gd08-study/{genesis}/3"))
            .map_err(message)?;
        let mut allowed = allow_block_list::Behaviour::<AllowedPeers>::default();
        for peer in peers.keys() {
            allowed.allow_peer(*peer);
        }
        let behaviour = Behaviour {
            allowed,
            // Two nodes may dial each other at the same time.
            limits: connection_limits::Behaviour::new(
                ConnectionLimits::default()
                    .with_max_established_per_peer(Some(2))
                    .with_max_pending_incoming(Some(32)),
            ),
            ping: ping::Behaviour::default(),
            exchange: request_response::Behaviour::with_codec(
                Codec,
                [(protocol, ProtocolSupport::Full)],
                request_response::Config::default()
                    .with_request_timeout(REQUEST_TIMEOUT)
                    .with_max_concurrent_streams(MAX_STREAMS),
            ),
        };
        let mut swarm = SwarmBuilder::with_existing_identity(key)
            .with_tokio()
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                yamux::Config::default,
            )
            .map_err(message)?
            .with_behaviour(|_| behaviour)
            .map_err(message)?
            .with_swarm_config(|config| {
                config
                    .with_idle_connection_timeout(Duration::from_secs(u64::from(u32::MAX)))
                    // All nodes speak one protocol, so a request goes with its name instead of
                    // waiting a round trip for the agreement on it.
                    .with_substream_upgrade_protocol_override(Version::V1Lazy)
            })
            .build();
        swarm.listen_on(address).map_err(message)?;
        let bound = loop {
            match swarm.select_next_some().await {
                SwarmEvent::NewListenAddr { address, .. } => break address,
                SwarmEvent::ListenerClosed { reason, .. } => {
                    return Err(format!("listener closed: {reason:?}"))
                }
                SwarmEvent::ListenerError { error, .. } => return Err(message(error)),
                _ => {}
            }
        };
        let peers = peers.into_iter().map(|(id, address)| {
            let peer = Peer {
                address,
                dial_at: Instant::now(),
                redial: RETRY,
            };
            (id, peer)
        });
        let peers = peers.collect();
        let (sender, done) = mpsc::unbounded_channel();
        let sync = Self {
            host,
            swarm,
            peers,
            links: BTreeMap::new(),
            sessions: 0,
            ours: Counts::default(),
            accepted: 0,
            outlined: None,
            outlining: false,
            relay,
            sender,
            done,
        };
        Ok((sync, bound))
    }

    /// Exchange until `stop` is ready. Blocking work that has started still finishes
    /// after this returns, and holds the host until then.
    pub async fn run(mut self, stop: impl Future<Output = ()>) -> Result<(), String> {
        tokio::pin!(stop);
        let changed = self.relay.clone();
        let mut tick = tokio::time::interval(RETRY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        self.count();
        loop {
            tokio::select! {
                () = &mut stop => return Ok(()),
                event = self.swarm.select_next_some() => self.network(event),
                Some(done) = self.done.recv() => self.finished(done)?,
                () = changed.0.notified() => self.count(),
                _ = tick.tick() => self.tick(),
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        for (id, peer) in &mut self.peers {
            if self.links.contains_key(id) || peer.dial_at > now {
                continue;
            }
            peer.dial_at = now + peer.redial;
            peer.redial = (peer.redial * 2).min(MAX_REDIAL);
            // An error means that it is already dialing.
            let _ = self.swarm.dial(
                DialOpts::peer_id(*id)
                    .condition(PeerCondition::DisconnectedAndNotDialing)
                    .addresses(vec![peer.address.clone()])
                    .build(),
            );
        }
        self.advance();
    }

    fn network(&mut self, event: SwarmEvent<BehaviourEvent>) {
        match event {
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                if !self.peers.contains_key(&peer_id) {
                    return;
                }
                // Also start over on a second connection: the peer may have restarted
                // before the loss of the first one was noticed.
                self.sessions += 1;
                let known = self
                    .links
                    .insert(peer_id, Link::new(self.sessions, self.ours.blocks));
                if known.is_none() {
                    self.host.event(Gd08SyncEvent::Connected(peer_id));
                }
                self.advance();
            }
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established: 0,
                ..
            } => {
                if self.links.remove(&peer_id).is_some() {
                    self.host.event(Gd08SyncEvent::Disconnected(peer_id));
                }
            }
            SwarmEvent::Behaviour(BehaviourEvent::Exchange(event)) => self.exchange(event),
            _ => {}
        }
    }

    fn exchange(&mut self, event: request_response::Event<Request, Answer>) {
        match event {
            request_response::Event::Message { peer, message, .. } => match message {
                request_response::Message::Request {
                    request, channel, ..
                } => self.serve(peer, request, channel),
                request_response::Message::Response {
                    request_id,
                    response,
                } => self.answered(peer, request_id, response),
            },
            request_response::Event::OutboundFailure {
                peer,
                request_id,
                error,
                ..
            } => match error {
                error if other_network(&error) => {
                    self.refuse(peer, "serves another network".into());
                }
                error => {
                    // Timeouts and lost connections. A bad answer is not worth a new one.
                    if matches!(&error, OutboundFailure::Io(io)
                        if io.kind() == io::ErrorKind::InvalidData)
                    {
                        return self.refuse(peer, message(error));
                    }
                    let Some(link) = self.links.get_mut(&peer) else {
                        return;
                    };
                    if link.step == Step::Asked(request_id) {
                        link.step = Step::Idle;
                        link.not_before = Instant::now() + RETRY;
                    }
                    if let Some((at, _)) = link.asked(request_id) {
                        link.pushed.remove(&at);
                        link.behind = true;
                    }
                    link.spends.answered(request_id, false);
                    if link.telling == Some(request_id) {
                        link.telling = None;
                        link.told = None;
                        link.not_before = Instant::now() + RETRY;
                    }
                    if matches!(error, OutboundFailure::Timeout) {
                        // Nobody may be there any more. The next tick dials again.
                        let _ = self.swarm.disconnect_peer_id(peer);
                    }
                }
            },
            _ => {}
        }
    }

    fn serve(&mut self, peer: PeerId, request: Request, channel: ResponseChannel<Answer>) {
        if let Request::News { after, blocks } = request {
            let _ = self
                .swarm
                .behaviour_mut()
                .exchange
                .send_response(channel, Answer::Done);
            if after > blocks {
                return self.refuse(peer, "impossible count".into());
            }
            if let Some(link) = self.links.get_mut(&peer) {
                if blocks > link.theirs {
                    link.theirs = blocks;
                    link.known_after = after;
                }
            }
            return self.advance();
        }
        if let Request::New { after, at, outline } = request {
            let _ = self
                .swarm
                .behaviour_mut()
                .exchange
                .send_response(channel, Answer::Done);
            if outline.spends.len() > MAX_SPENDS || after >= at {
                return self.refuse(peer, "malformed outline".into());
            }
            if let Some(link) = self.links.get_mut(&peer) {
                link.saw(&outline.block.hash);
                link.queue(after, at, outline);
            }
            return self.advance();
        }
        if let Request::Spends { blocks, wires } = request {
            let Some(link) = self.links.get_mut(&peer) else {
                return;
            };
            let taken = link.spends.take_in();
            let room = taken == Some(true);
            let session = link.session;
            let answer = if room { Answer::Done } else { Answer::Later };
            let _ = self
                .swarm
                .behaviour_mut()
                .exchange
                .send_response(channel, answer);
            if taken.is_none() {
                return;
            }
            // Blocks may hold them, also if there is no room to offer them.
            self.work(move |host| {
                let ids = host.note_spends(&wires);
                let held = room.then_some((blocks, wires.into()));
                Ok(Done::Noted(peer, session, held, ids))
            });
            return;
        }
        self.work(move |host| {
            let answer = match request {
                Request::News { .. } | Request::New { .. } | Request::Spends { .. } => None,
                Request::Since(since) => {
                    let (accepted, ids) = host.accepted_since(since, PAGE)?;
                    Some(Answer::Page { accepted, ids })
                }
                Request::Blocks(ids) => bodies(host, &ids)?,
                Request::Parts(id, positions) => {
                    parts(host, &id, &positions)?.map(|wires| Answer::Parts { wires })
                }
            };
            Ok(Done::Serve(peer, channel, answer))
        });
    }

    fn answered(&mut self, peer: PeerId, id: OutboundRequestId, answer: Answer) {
        if let Some(peer) = self.peers.get_mut(&peer) {
            peer.redial = RETRY;
        }
        let Some(link) = self.links.get_mut(&peer) else {
            return;
        };
        if link.telling == Some(id) {
            link.telling = None;
            return self.advance();
        }
        let session = link.session;
        if link.spends.on_way.contains_key(&id) {
            link.spends.answered(id, !matches!(answer, Answer::Later));
            return self.advance();
        }
        if let Some((at, partial)) = link.asked(id) {
            match answer {
                Answer::Parts { wires } if partial.lacks().len() == wires.len() => {
                    link.put(at, Sent::Working);
                    self.work(move |host| {
                        let parts = decode(host, &wires)?;
                        let partial = parts.map(|parts| partial.fill(parts));
                        Ok(Done::Filled(peer, session, at, partial))
                    });
                }
                _ => self.refuse(peer, "answer does not match the request".into()),
            }
            return;
        }
        if link.step != Step::Asked(id) {
            return;
        }
        match answer {
            Answer::Page { accepted, mut ids } if link.page.is_empty() && ids.len() <= PAGE => {
                if !fits(link.page_start, ids.len(), accepted) {
                    return self.refuse(peer, "impossible page".into());
                }
                // Outlines of blocks that the peer has not counted yet are on their way.
                let counted = link.theirs.saturating_sub(link.page_start);
                ids.truncate(usize::try_from(counted).unwrap_or(usize::MAX));
                link.page_end = link.page_start + ids.len() as u64;
                link.step = Step::Working;
                if ids.is_empty() {
                    // It has less than it said.
                    link.theirs = link.page_start;
                }
                self.work(move |host| Ok(Done::Page(peer, session, host.missing(ids)?)));
            }
            Answer::Blocks { blocks, wires }
                if !blocks.is_empty()
                    && blocks.len() <= link.page.len()
                    && blocks.iter().zip(&link.page).all(|(b, id)| b.0.hash == *id)
                    && blocks.iter().all(|block| block.1 <= MAX_SPENDS)
                    && blocks.iter().map(|block| block.1).sum::<usize>() == wires.len() =>
            {
                link.step = Step::Working;
                let diverged = link.diverged;
                self.work(move |host| {
                    let batch = match decode(host, &wires)? {
                        Some(spends) => {
                            let mut spends = spends.into_iter().map(Some);
                            let whole = |(block, count)| Partial {
                                block,
                                spends: spends.by_ref().take(count).collect(),
                            };
                            accept(host, blocks.into_iter().map(whole), diverged)?
                        }
                        None => Batch::malformed(diverged),
                    };
                    Ok(Done::Batch(peer, session, batch))
                });
            }
            _ => self.refuse(peer, "answer does not match the request".into()),
        }
    }

    fn finished(&mut self, done: Done) -> Result<(), String> {
        match done {
            Done::Failed(reason) => return Err(reason),
            Done::Noted(peer, session, held, ids) => {
                if let Some(link) = self.link(peer, session) {
                    for id in ids {
                        link.spends.saw(id);
                    }
                    link.spends.noting -= 1;
                    link.spends.held.extend(held);
                }
            }
            Done::Send {
                peer,
                session,
                since,
                blocks,
                spends,
                repeat,
            } => {
                let Some(link) = self.links.get_mut(&peer) else {
                    return Ok(());
                };
                if link.session != session {
                    return Ok(());
                }
                let Gd08Spends { until, wires } = spends;
                if repeat {
                    link.spends.repeating = None;
                } else {
                    link.spends.reading = false;
                    link.spends.sent = until;
                }
                let new = wires
                    .into_iter()
                    .filter(|(id, _)| !link.spends.seen.contains(id));
                let wires: Vec<_> = new.map(|(_, wire)| wire).collect();
                if wires.is_empty() {
                    if repeat {
                        link.spends.repeated(since, until);
                    }
                } else {
                    let request = Request::Spends { blocks, wires };
                    let exchange = &mut self.swarm.behaviour_mut().exchange;
                    let id = exchange.send_request(&peer, request);
                    link.spends.on_way.insert(id, (since, until));
                    if repeat {
                        link.spends.repeating = Some(Repeat::Asked(id));
                    }
                }
            }
            Done::Count(accepted) => {
                // Counts may arrive out of order.
                self.ours.spends = self.ours.spends.max(accepted.spends);
                self.accepted = self.accepted.max(accepted.blocks);
                self.outline();
            }
            Done::Push(since, outlines) => {
                let end = since + outlines.len() as u64;
                self.ours.blocks = end;
                self.outlining = false;
                let exchange = &mut self.swarm.behaviour_mut().exchange;
                for (peer, link) in &mut self.links {
                    for (at, outline) in (since + 1..).zip(&outlines) {
                        if link.saw(&outline.block.hash) {
                            let outline = outline.clone();
                            let after = std::mem::replace(&mut link.last, at);
                            exchange.send_request(peer, Request::New { after, at, outline });
                        }
                    }
                }
                self.outline();
            }
            Done::Pushed(peer, session, batch) => {
                if batch.done > 0 {
                    self.count();
                }
                let Some(link) = self.link(peer, session) else {
                    return Ok(());
                };
                let at = link.accepting.take().unwrap_or(0);
                let diverges = batch.diverged && !link.diverged;
                link.diverged |= batch.diverged;
                match batch.stopped {
                    Some(Gd08Verdict::Invalid(reason)) => self.refuse(peer, reason),
                    // The order of acceptance brings it again, after its parents.
                    Some(_) => link.behind = true,
                    None => link.cursor = link.cursor.max(at),
                }
                if diverges {
                    self.host.event(Gd08SyncEvent::Diverged(peer));
                }
            }
            Done::Looked(peer, session, at, partial) => {
                let Some(link) = self.links.get_mut(&peer) else {
                    return Ok(());
                };
                if link.session != session {
                    return Ok(());
                }
                link.looking -= 1;
                if link.pushed.contains_key(&at) {
                    let lacking = partial.as_ref().map(Partial::lacks);
                    let sent = match (partial, lacking.filter(|lacks| !lacks.is_empty())) {
                        (Some(partial), Some(lacks)) => {
                            let request = Request::Parts(partial.block.hash.clone(), lacks);
                            let exchange = &mut self.swarm.behaviour_mut().exchange;
                            Sent::Asked(exchange.send_request(&peer, request), partial)
                        }
                        (partial, _) => Sent::Ready(partial),
                    };
                    link.put(at, sent);
                }
            }
            Done::Filled(peer, session, at, partial) => {
                if let Some(link) = self.link(peer, session) {
                    match partial {
                        Some(partial) => link.put(at, Sent::Ready(Some(partial))),
                        None => self.refuse(peer, "malformed spend".into()),
                    }
                }
            }
            Done::Offered(peer, session, left) => {
                self.count();
                if let Some(link) = self.link(peer, session) {
                    link.spends.offering = false;
                    if left.is_empty() {
                        link.spends.held.pop_front();
                    } else {
                        link.spends.not_before = Instant::now() + RETRY;
                        if let Some(first) = link.spends.held.front_mut() {
                            first.1 = left;
                        }
                    }
                }
            }
            Done::Serve(_, channel, Some(answer)) => {
                let exchange = &mut self.swarm.behaviour_mut().exchange;
                // The peer may be gone.
                let _ = exchange.send_response(channel, answer);
            }
            Done::Serve(peer, _, None) => self.refuse(peer, "malformed request".into()),
            Done::Page(peer, session, missing) => {
                if let Some(link) = self.link(peer, session) {
                    link.page = missing.into();
                    link.step = Step::Idle;
                }
            }
            Done::Batch(peer, session, batch) => {
                let Batch {
                    done,
                    diverged,
                    stopped,
                    ..
                } = batch;
                if done > 0 {
                    self.count();
                }
                let Some(link) = self.link(peer, session) else {
                    return Ok(());
                };
                link.page.drain(..done);
                link.step = Step::Idle;
                let news = diverged && !std::mem::replace(&mut link.diverged, diverged);
                if stopped.is_some() {
                    link.not_before = Instant::now() + RETRY;
                }
                if news {
                    self.host.event(Gd08SyncEvent::Diverged(peer));
                }
                match stopped {
                    Some(Gd08Verdict::Invalid(reason)) => self.refuse(peer, reason),
                    Some(Gd08Verdict::MissingParent) => self.refuse(peer, "missing parent".into()),
                    _ => {}
                }
            }
        }
        self.advance();
        Ok(())
    }

    /// Make the next outlines, or only count blocks that are not new.
    fn outline(&mut self) {
        if self.outlining {
            return;
        }
        let now = self.accepted;
        match found(self.outlined.replace(now), now) {
            Found::Nothing => {}
            Found::Many => {
                self.ours.blocks = now;
                for link in self.links.values_mut() {
                    link.last = now;
                }
            }
            Found::Few { since, count } => {
                self.outlining = true;
                self.work(move |host| {
                    let (_, ids) = host.accepted_since(since, count)?;
                    Ok(Done::Push(since, outlines(host, &ids)?))
                });
            }
        }
    }

    /// Send whatever each peer needs next.
    fn advance(&mut self) {
        let now = Instant::now();
        let (mut offers, mut looks) = (Vec::new(), Vec::new());
        let (mut pushed, mut reads) = (Vec::new(), Vec::new());
        let exchange = &mut self.swarm.behaviour_mut().exchange;
        for (peer, link) in &mut self.links {
            if link.telling.is_none()
                && link.told != Some(self.ours.blocks)
                && link.not_before <= now
            {
                let blocks = self.ours.blocks;
                let after = link.last;
                link.told = Some(blocks);
                link.telling = Some(exchange.send_request(peer, Request::News { after, blocks }));
            }
            link.follow();
            for (at, outline) in link.incomplete() {
                looks.push((*peer, link.session, at, outline));
            }
            if let Some(partial) = link.next_pushed() {
                pushed.push((*peer, link.session, link.diverged, partial));
            }
            if link.step == Step::Idle && link.not_before <= now && link.lists(now) {
                let request = if link.page.is_empty() {
                    link.page_start = link.cursor;
                    Request::Since(link.cursor)
                } else {
                    Request::Blocks(link.page.iter().take(BATCH).cloned().collect())
                };
                link.step = Step::Asked(exchange.send_request(peer, request));
            }
            let spends = &mut link.spends;
            if !spends.offering && spends.not_before <= now {
                if let Some((_, wires)) = spends.held.front_mut().filter(|(n, _)| link.cursor >= *n)
                {
                    spends.offering = true;
                    offers.push((*peer, link.session, std::mem::take(wires)));
                }
            }
            let room = spends.on_way.len() < MAX_ON_WAY;
            if room && !spends.reading && self.ours.spends > spends.sent {
                spends.reading = true;
                reads.push((*peer, link.session, spends.sent, false));
            }
            let missed = spends.missed.filter(|_| room && spends.repeat_after <= now);
            if let Some((since, _)) = missed.filter(|_| spends.repeating.is_none()) {
                spends.repeating = Some(Repeat::Reading);
                reads.push((*peer, link.session, since, true));
            }
        }
        for (peer, session, since, repeat) in reads {
            self.work(move |host| {
                let spends = host.pending_since(since, SPENDS_TARGET_BYTES)?;
                // Read last, so that it covers the state on which the spends are valid.
                let (blocks, _) = host.accepted_since(u64::MAX, 0)?;
                Ok(Done::Send {
                    peer,
                    session,
                    since,
                    blocks,
                    spends,
                    repeat,
                })
            });
        }
        for (peer, session, at, outline) in looks {
            self.work(move |host| {
                let here = host.missing(vec![outline.block.hash.clone()])?.is_empty();
                let partial = (!here).then(|| outline.look_up(host)).transpose()?;
                Ok(Done::Looked(peer, session, at, partial))
            });
        }
        for (peer, session, diverged, partial) in pushed {
            self.work(move |host| {
                let batch = accept(host, partial, diverged)?;
                Ok(Done::Pushed(peer, session, batch))
            });
        }
        for (peer, session, mut wires) in offers {
            self.work(move |host| {
                while let Some(wire) = wires.front() {
                    // A refused one is left out: the blocks that it may need are here.
                    if host.admit(wire)? == Gd08Offer::Busy {
                        break;
                    }
                    wires.pop_front();
                }
                Ok(Done::Offered(peer, session, wires))
            });
        }
    }

    fn refuse(&mut self, peer: PeerId, reason: String) {
        if self.peers.remove(&peer).is_none() {
            return;
        }
        // Also closes its connections.
        self.swarm.behaviour_mut().allowed.disallow_peer(peer);
        self.links.remove(&peer);
        self.host.event(Gd08SyncEvent::Refused(peer, reason));
    }

    fn link(&mut self, peer: PeerId, session: u64) -> Option<&mut Link> {
        self.links
            .get_mut(&peer)
            .filter(|link| link.session == session)
    }

    fn count(&self) {
        self.work(count);
    }

    /// Run outside the async workers. A failure or panic there ends the exchange.
    fn work(&self, run: impl FnOnce(&H) -> Result<Done, String> + Send + 'static) {
        let (host, sender) = (self.host.clone(), self.sender.clone());
        let task = tokio::task::spawn_blocking(move || run(&host).unwrap_or_else(Done::Failed));
        tokio::spawn(async move {
            let done = task
                .await
                .unwrap_or_else(|error| Done::Failed(message(error)));
            let _ = sender.send(done);
        });
    }
}

impl Link {
    /// `counted` blocks are counted here so far.
    fn new(session: u64, counted: u64) -> Self {
        Self {
            session,
            theirs: 0,
            known_after: 0,
            cursor: 0,
            page: VecDeque::new(),
            page_start: 0,
            page_end: 0,
            behind: true,
            waiting: None,
            pushed: BTreeMap::new(),
            looking: 0,
            accepting: None,
            seen: VecDeque::new(),
            last: counted,
            step: Step::Idle,
            not_before: Instant::now(),
            diverged: false,
            spends: SpendLink {
                held: VecDeque::new(),
                noting: 0,
                offering: false,
                not_before: Instant::now(),
                seen: BTreeSet::new(),
                order: VecDeque::new(),
                sent: 0,
                reading: false,
                on_way: BTreeMap::new(),
                missed: None,
                repeating: None,
                repeat_after: Instant::now(),
            },
            told: None,
            telling: None,
        }
    }

    /// Remember that the peer has a block. Returns whether that is new.
    fn saw(&mut self, id: &str) -> bool {
        if self.seen.iter().any(|seen| seen == id) {
            return false;
        }
        if self.seen.len() == SEEN {
            self.seen.pop_front();
        }
        self.seen.push_back(id.to_owned());
        true
    }

    fn queue(&mut self, after: u64, at: u64, outline: Outline) {
        let sent = (after, Sent::New(outline));
        self.pushed.entry(at).or_insert(sent);
        if self.pushed.len() > MAX_PUSHED {
            self.pushed.pop_first();
            self.behind = true;
        }
    }

    /// Count the blocks of the peer that are known to be here.
    fn follow(&mut self) {
        if self.step == Step::Idle && self.page.is_empty() {
            self.cursor = self.cursor.max(self.page_end);
        }
        if self.cursor >= self.known_after {
            self.cursor = self.cursor.max(self.theirs);
        }
        if self.step == Step::Idle && self.cursor >= self.page_end {
            self.page.clear();
        }
        while let Some(first) = self.pushed.first_entry() {
            if *first.key() > self.cursor {
                break;
            }
            first.remove();
        }
    }

    /// Change the state of a sent block that is still wanted.
    fn put(&mut self, at: u64, sent: Sent) {
        if let Some(entry) = self.pushed.get_mut(&at) {
            entry.1 = sent;
        }
    }

    /// The sent block whose spends were asked for with this request. It is taken out.
    fn asked(&mut self, id: OutboundRequestId) -> Option<(u64, Partial)> {
        let is = |sent: &Sent| matches!(sent, Sent::Asked(asked, _) if *asked == id);
        let (at, entry) = self.pushed.iter_mut().find(|(_, entry)| is(&entry.1))?;
        match std::mem::replace(&mut entry.1, Sent::Working) {
            Sent::Asked(_, partial) => Some((*at, partial)),
            _ => None,
        }
    }

    /// Sent blocks whose spends were not looked up yet.
    fn incomplete(&mut self) -> Vec<(u64, Outline)> {
        let mut found = Vec::new();
        for (at, (_, sent)) in self.pushed.iter_mut().take(COMPLETING) {
            // Also those that are dropped in the meantime count.
            if self.looking < COMPLETING && matches!(sent, Sent::New(_)) {
                self.looking += 1;
                if let Sent::New(outline) = std::mem::replace(sent, Sent::Working) {
                    found.push((*at, outline));
                }
            }
        }
        found
    }

    /// Whether all blocks before the first sent one are here.
    fn flows(&self) -> bool {
        let first = self.pushed.first_key_value();
        first.is_some_and(|(_, (after, _))| *after <= self.cursor)
    }

    /// The next block that the peer has sent, if it is complete and all before it are here.
    fn next_pushed(&mut self) -> Option<Option<Partial>> {
        if !self.flows() {
            return None;
        }
        self.behind = false;
        self.waiting = None;
        if self.accepting.is_some() {
            return None;
        }
        let first = self.pushed.first_entry()?;
        if !matches!(first.get().1, Sent::Ready(_)) {
            return None;
        }
        let (at, (_, sent)) = first.remove_entry();
        self.accepting = Some(at);
        match sent {
            Sent::Ready(partial) => Some(partial),
            _ => None,
        }
    }

    /// Whether to ask for what the peer lists. What it sends comes faster, so that gets some
    /// time first.
    fn lists(&mut self, now: Instant) -> bool {
        if self.accepting.is_some() || self.flows() {
            return false;
        }
        if self.cursor >= self.theirs {
            self.behind &= self.theirs == 0;
            self.waiting = None;
            return false;
        }
        self.behind |= now - *self.waiting.get_or_insert(now) >= RETRY;
        self.behind
    }
}

impl SpendLink {
    /// What to do with a part that has arrived: note and hold it, only note it, or nothing.
    /// The peer does not wait for this, so the work for it needs a limit as well.
    fn take_in(&mut self) -> Option<bool> {
        if self.noting == MAX_HELD {
            return None;
        }
        let room = self.held.len() + self.noting < MAX_HELD;
        self.noting += 1;
        Some(room)
    }

    /// Remember that the peer has a spend.
    fn saw(&mut self, id: String) {
        if self.seen.insert(id.clone()) {
            self.order.push_back(id);
        }
        if self.order.len() > SEEN_SPENDS {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
    }

    /// A message arrived, or not, or found no room.
    fn answered(&mut self, id: OutboundRequestId, arrived: bool) {
        let Some((since, until)) = self.on_way.remove(&id) else {
            return;
        };
        let repeat = self.repeating == Some(Repeat::Asked(id));
        if repeat {
            self.repeating = None;
        }
        if !arrived {
            self.miss(since, until, repeat);
        } else if repeat {
            self.repeated(since, until);
        }
    }

    /// More that is missed does not put off what is due already.
    fn miss(&mut self, since: u64, until: u64, repeat: bool) {
        if repeat || self.missed.is_none() {
            self.repeat_after = Instant::now() + RETRY;
        }
        let (first, last) = self.missed.unwrap_or((since, until));
        self.missed = Some((first.min(since), last.max(until)));
    }

    /// The peer has got again what it missed from `since` to `until`. It may have missed
    /// something older in the meantime, and then that comes first.
    fn repeated(&mut self, since: u64, until: u64) {
        if let Some((first, last)) = self.missed.filter(|missed| missed.0 == since) {
            self.missed = (until > first && until < last).then_some((until, last));
        }
    }
}

impl Batch {
    fn malformed(diverged: bool) -> Self {
        Self {
            done: 0,
            diverged,
            stopped: Some(Gd08Verdict::Invalid("malformed spend".into())),
        }
    }
}

impl Outline {
    fn look_up(self, host: &impl Gd08SyncHost) -> Result<Partial, String> {
        Ok(Partial {
            spends: host.known_spends(&self.spends)?,
            block: self.block,
        })
    }
}

impl Partial {
    /// Positions of the spends that are not found.
    fn lacks(&self) -> Vec<usize> {
        let missing = |(at, spend): (usize, &Option<Transaction>)| spend.is_none().then_some(at);
        self.spends.iter().enumerate().filter_map(missing).collect()
    }

    /// `parts` are what it lacks, in the same order.
    fn fill(mut self, parts: Vec<Transaction>) -> Self {
        let empty = self.spends.iter_mut().filter(|spend| spend.is_none());
        for (spend, part) in empty.zip(parts) {
            *spend = Some(part);
        }
        self
    }
}

/// Accept complete blocks in order, until one cannot be accepted.
fn accept(
    host: &impl Gd08SyncHost,
    blocks: impl IntoIterator<Item = Partial>,
    mut diverged: bool,
) -> Result<Batch, String> {
    let (mut done, mut stopped) = (0, None);
    for mut partial in blocks {
        let spends = std::mem::take(&mut partial.spends).into_iter().flatten();
        partial.block.transactions.extend(spends);
        match host.accept(&partial.block)? {
            Gd08Verdict::New | Gd08Verdict::Known => {}
            Gd08Verdict::BelowFinality => diverged = true,
            Gd08Verdict::MissingParent if diverged => {}
            other => {
                stopped = Some(other);
                break;
            }
        }
        done += 1;
    }
    Ok(Batch {
        done,
        diverged,
        stopped,
    })
}

/// What a new count of accepted blocks means.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    /// The blocks were counted before, and their outlines may still be on the way. The
    /// peers must not hear of them first, or they ask for whole bodies.
    Nothing,
    /// Send outlines, and tell the count after them.
    Few { since: u64, count: usize },
    /// Old history, or too much at once. Only tell the count.
    Many,
}

fn found(before: Option<u64>, now: u64) -> Found {
    match before {
        Some(since) if now <= since => Found::Nothing,
        Some(since) if now - since <= PUSH as u64 => Found::Few {
            since,
            count: (now - since) as usize,
        },
        _ => Found::Many,
    }
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn count(host: &impl Gd08SyncHost) -> Result<Done, String> {
    Ok(Done::Count(Counts {
        blocks: host.accepted_since(u64::MAX, 0)?.0,
        spends: host.admitted()?,
    }))
}

/// Whether `count` blocks after the first `start` are among the first `accepted`. A peer
/// chooses all three.
fn fits(start: u64, count: usize, accepted: u64) -> bool {
    let end = start.checked_add(count as u64);
    end.is_some_and(|end| end <= accepted)
}

/// The block with its first transaction only, and the others.
fn halves(mut block: BlockEnvelopeV3) -> (BlockEnvelopeV3, Vec<Transaction>) {
    let rest = block.transactions.len().min(1);
    let rest = block.transactions.split_off(rest);
    (block, rest)
}

/// `None` if one of them is malformed.
fn decode(host: &impl Gd08SyncHost, wires: &[Vec<u8>]) -> Result<Option<Vec<Transaction>>, String> {
    wires.iter().map(|wire| host.decode(wire)).collect()
}

/// The first of `ids`, as many as fit in one answer. `None` if the request is malformed or
/// starts with an unknown block.
fn bodies(host: &impl Gd08SyncHost, ids: &[BlockId]) -> Result<Option<Answer>, String> {
    if ids.len() > BATCH {
        return Ok(None);
    }
    let (mut blocks, mut wires) = (Vec::new(), Vec::new());
    let mut bytes = 0;
    for id in ids {
        let Some(block) = host.body(id)? else { break };
        let (block, rest) = halves(block);
        bytes += serde_json::to_vec(&block).map_err(message)?.len();
        blocks.push((block, rest.len()));
        for spend in rest {
            let wire = host.encode(&spend)?;
            bytes += wire.len();
            wires.push(wire);
        }
        if bytes >= ANSWER_TARGET_BYTES {
            break;
        }
    }
    Ok((!blocks.is_empty()).then_some(Answer::Blocks { blocks, wires }))
}

fn outlines(host: &impl Gd08SyncHost, ids: &[BlockId]) -> Result<Vec<Outline>, String> {
    let mut outlines = Vec::new();
    for id in ids {
        let (block, rest) = halves(host.body(id)?.ok_or("missing accepted body")?);
        let spends = rest.iter().map(|spend| host.witness_id(spend));
        let spends = spends.collect::<Result<_, _>>()?;
        outlines.push(Outline { block, spends });
    }
    Ok(outlines)
}

/// Some spends of a block. `None` if the block is unknown or has no such spends.
fn parts(
    host: &impl Gd08SyncHost,
    id: &str,
    positions: &[usize],
) -> Result<Option<Vec<Vec<u8>>>, String> {
    let Some(block) = host.body(id)? else {
        return Ok(None);
    };
    // Rising positions cannot repeat a spend and make the answer longer than the block.
    if positions.is_empty() || !positions.windows(2).all(|pair| pair[0] < pair[1]) {
        return Ok(None);
    }
    let spends = block.transactions.get(1..).unwrap_or_default();
    let wire = |at: &usize| spends.get(*at).map(|spend| host.encode(spend));
    positions
        .iter()
        .map(wire)
        .collect::<Option<_>>()
        .transpose()
}

#[cfg(test)]
#[path = "gd08_sync/tests.rs"]
mod tests;
