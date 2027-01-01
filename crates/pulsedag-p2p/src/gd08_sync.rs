//! Block and spend exchange between GD-08 study nodes (#1410, #1466).
//!
//! Nodes connect over TCP and Noise, and only with peers whose ID was configured. The
//! protocol name carries the genesis hash, so two networks cannot talk to each other.
//!
//! A node tells its peers how many blocks and spends it has accepted. A peer that is
//! behind asks for the IDs after its cursor, in the order of acceptance, and then for the
//! bodies it lacks. That order always puts parents first, so one path serves both a new
//! node and a live relay, and there are no orphans to hold. Cursors live as long as a
//! connection.
//!
//! A node sends the outline of each new block to its peers at once: the block with its first
//! transaction, and the identities of the others. The peer takes those from the spends that
//! it knows, and asks for the rest. The identities cover the signatures, so the result is
//! the body that the sender has, and it is validated like any other. An outline that comes
//! too early or gets lost does no harm, because the order of acceptance still has the block.
//!
//! Pending spends are asked for in the same way, but their bodies come at once. An answer
//! says how many blocks its sender had. The spends wait here until that many are
//! accepted, because they may use coins of those blocks.
//!
//! Nothing a peer says is trusted. [`Gd08SyncHost::accept`] validates every block, and a
//! peer that sends an invalid one is refused until the node restarts.
//!
//! Noise identities are classical Ed25519. IDs are listed from the first block on every
//! new connection. Two peers may send the same body, and a spend also comes back once
//! from every peer that got it from here.

use std::{
    collections::{BTreeMap, VecDeque},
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
const PUSH: usize = 4;
/// Outlines of one peer that wait for an earlier one.
const MAX_PUSHED: usize = 8;
/// Blocks that a peer is known to have, so that they are not sent back.
const SEEN: usize = 64;
/// In one outline. A valid block has fewer: each needs a signature check.
const MAX_SPENDS: usize =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS.max_hybrid_authorizations;
/// An answer stops growing here. It always holds at least one block of up to 2 MiB.
const ANSWER_TARGET_BYTES: usize = 4 << 20;
const MAX_ANSWER_BYTES: u64 = 8 << 20;
const MAX_REQUEST_BYTES: u64 = 2 << 20;
/// Requests of one connection served at the same time.
const MAX_STREAMS: usize = 8;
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
    /// Canonical bytes.
    pub wires: Vec<Vec<u8>>,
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
    /// Commits to every byte of a spend, with its signatures.
    fn witness_id(&self, spend: &Transaction) -> Result<String, String>;
    /// Spends of a peer that were not offered yet. Nothing was checked, but
    /// [`Self::known_spends`] may find them: the identity commits to all of it.
    fn note_spends(&self, wires: &[Vec<u8>]);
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
    /// What the sender has accepted.
    News(Counts),
    /// The sender has just accepted this block.
    New(Outline),
    Since(u64),
    Blocks(Vec<BlockId>),
    /// Spends of a block by their position in its outline, in rising order.
    Parts(BlockId, Vec<usize>),
    Spends(u64),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    blocks: u64,
    spends: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Answer {
    Done,
    Page {
        accepted: u64,
        ids: Vec<BlockId>,
    },
    Blocks(Vec<BlockEnvelopeV3>),
    Parts(Vec<Transaction>),
    Spends {
        /// Blocks accepted by the sender when these were valid.
        blocks: u64,
        until: u64,
        /// Lowercase hex of canonical spends.
        wires: Vec<String>,
    },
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

async fn read<T: DeserializeOwned>(
    io: &mut (impl AsyncRead + Unpin + Send),
    max: u64,
) -> io::Result<T> {
    let mut bytes = Vec::new();
    io.take(max + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "too long"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn write(
    io: &mut (impl AsyncWrite + Unpin + Send),
    message: &(impl Serialize + Sync),
) -> io::Result<()> {
    let bytes = serde_json::to_vec(message)?;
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
        write(io, &request).await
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
        write(io, &answer).await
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

struct Peer {
    address: Multiaddr,
    dial_at: Instant,
    redial: Duration,
}

struct Link {
    /// Distinguishes this connection from an earlier one to the same peer.
    session: u64,
    /// Blocks the peer says it has accepted.
    theirs: u64,
    /// How many of those, in its order, are accepted here.
    cursor: u64,
    /// Missing here, of the page that ends at `page_end`.
    page: VecDeque<BlockId>,
    page_end: u64,
    /// The peer has blocks that it did not send. Until they are here, what it sends may lack
    /// parents, so it is left out.
    behind: bool,
    pushed: VecDeque<Outline>,
    /// A sent block that lacks spends.
    pushed_partial: Option<Partial>,
    /// What happens to the first sent block.
    push: Step,
    /// The newest blocks that the peer is known to have.
    seen: VecDeque<BlockId>,
    step: Step,
    not_before: Instant,
    /// A block was left out for its depth. Its descendants then lack a parent here.
    diverged: bool,
    spends: SpendLink,
    /// What the peer was last told, and whether it has answered.
    told: Option<Counts>,
    telling: Option<OutboundRequestId>,
}

/// The same for its spends.
struct SpendLink {
    theirs: u64,
    cursor: u64,
    /// Received and not offered yet, up to admission `until`. They need `blocks` of the
    /// peer's blocks.
    held: VecDeque<Vec<u8>>,
    until: u64,
    blocks: u64,
    step: Step,
    not_before: Instant,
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
    /// How many blocks are accepted here, and the outlines of the newest ones.
    Push(u64, Vec<Outline>),
    /// Nothing to do.
    Noted,
    /// The spends of a peer that are left because the host was busy.
    Offered(PeerId, u64, VecDeque<Vec<u8>>),
    /// What is accepted here.
    Count(Counts),
    Failed(String),
}

struct Batch {
    done: usize,
    diverged: bool,
    stopped: Option<Gd08Verdict>,
    /// The next block lacks spends.
    partial: Option<Partial>,
}

pub struct Gd08Sync<H> {
    host: Arc<H>,
    swarm: Swarm<Behaviour>,
    peers: BTreeMap<PeerId, Peer>,
    links: BTreeMap<PeerId, Link>,
    sessions: u64,
    /// What is accepted here, without blocks whose outlines are not sent yet.
    ours: Counts,
    /// Blocks accepted here, as last read.
    accepted: Option<u64>,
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
        let protocol = StreamProtocol::try_from_owned(format!("/pulsedag/gd08-study/{genesis}/2"))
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
            accepted: None,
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
                let known = self.links.insert(peer_id, Link::new(self.sessions));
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
                    if link.push == Step::Asked(request_id) {
                        link.push = Step::Idle;
                        link.pushed_partial = None;
                        link.behind = true;
                    }
                    if link.spends.step == Step::Asked(request_id) {
                        link.spends.step = Step::Idle;
                        link.spends.not_before = Instant::now() + RETRY;
                    }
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
        if let Request::News(accepted) = request {
            let _ = self
                .swarm
                .behaviour_mut()
                .exchange
                .send_response(channel, Answer::Done);
            if let Some(link) = self.links.get_mut(&peer) {
                link.theirs = link.theirs.max(accepted.blocks);
                link.spends.theirs = link.spends.theirs.max(accepted.spends);
            }
            return self.advance();
        }
        if let Request::New(outline) = request {
            let _ = self
                .swarm
                .behaviour_mut()
                .exchange
                .send_response(channel, Answer::Done);
            if outline.spends.len() > MAX_SPENDS {
                return self.refuse(peer, "malformed outline".into());
            }
            if let Some(link) = self.links.get_mut(&peer) {
                link.saw(&outline.block.hash);
                if link.pushed.len() == MAX_PUSHED {
                    link.behind = true;
                }
                if link.behind {
                    link.pushed.clear();
                } else {
                    link.pushed.push_back(outline);
                }
            }
            return self.advance();
        }
        self.work(move |host| {
            let answer = match request {
                Request::News(_) | Request::New(_) => None,
                Request::Since(since) => {
                    let (accepted, ids) = host.accepted_since(since, PAGE)?;
                    Some(Answer::Page { accepted, ids })
                }
                Request::Blocks(ids) => bodies(host, &ids)?.map(Answer::Blocks),
                Request::Parts(id, positions) => parts(host, &id, &positions)?.map(Answer::Parts),
                Request::Spends(since) => {
                    // Hex takes two characters a byte. The block count is read last, so
                    // that it covers the state on which the spends are valid.
                    let spends = host.pending_since(since, ANSWER_TARGET_BYTES / 2)?;
                    Some(Answer::Spends {
                        blocks: host.accepted_since(u64::MAX, 0)?.0,
                        until: spends.until,
                        wires: spends.wires.iter().map(hex::encode).collect(),
                    })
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
        if link.spends.step == Step::Asked(id) {
            let Answer::Spends {
                blocks,
                until,
                wires,
            } = answer
            else {
                return self.refuse(peer, "answer does not match the request".into());
            };
            let wires: Result<Vec<_>, _> = wires.iter().map(hex::decode).collect();
            let Ok(held) = wires else {
                return self.refuse(peer, "malformed spend".into());
            };
            let noted = held.clone();
            let spends = &mut link.spends;
            spends.step = Step::Idle;
            if until <= spends.cursor {
                // It has less than it said.
                spends.theirs = spends.cursor;
            } else {
                spends.held = held.into();
                spends.until = until;
                spends.blocks = blocks;
                link.theirs = link.theirs.max(blocks);
            }
            self.work(move |host| {
                host.note_spends(&noted);
                Ok(Done::Noted)
            });
            return self.advance();
        }
        if link.push == Step::Asked(id) {
            let (partial, diverged) = (link.pushed_partial.take(), link.diverged);
            link.push = Step::Working;
            match (answer, partial) {
                (Answer::Parts(parts), Some(partial)) if partial.lacks().len() == parts.len() => {
                    self.work(move |host| {
                        let batch = accept(host, [partial.fill(parts)], diverged)?;
                        Ok(Done::Pushed(peer, session, batch))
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
            Answer::Page { accepted, ids } if link.page.is_empty() && ids.len() <= PAGE => {
                let end = link.cursor + ids.len() as u64;
                if end > accepted {
                    return self.refuse(peer, "impossible page".into());
                }
                link.page_end = end;
                link.step = Step::Working;
                if ids.is_empty() {
                    // It has less than it said.
                    link.theirs = link.cursor;
                }
                self.work(move |host| Ok(Done::Page(peer, session, host.missing(ids)?)));
            }
            Answer::Blocks(blocks)
                if !blocks.is_empty()
                    && blocks.len() <= link.page.len()
                    && blocks.iter().zip(&link.page).all(|(b, id)| b.hash == *id) =>
            {
                link.step = Step::Working;
                let diverged = link.diverged;
                self.work(move |host| {
                    let batch = accept(host, blocks.into_iter().map(Partial::from), diverged)?;
                    Ok(Done::Batch(peer, session, batch))
                });
            }
            _ => self.refuse(peer, "answer does not match the request".into()),
        }
    }

    fn finished(&mut self, done: Done) -> Result<(), String> {
        match done {
            Done::Failed(reason) => return Err(reason),
            Done::Noted => {}
            Done::Count(accepted) => {
                // Counts may arrive out of order.
                self.ours.spends = self.ours.spends.max(accepted.spends);
                let (before, now) = (self.accepted, accepted.blocks);
                self.accepted = self.accepted.max(Some(now));
                match found(before, now) {
                    Found::Nothing => {}
                    Found::Many => self.ours.blocks = self.ours.blocks.max(now),
                    Found::Few { since, count } => self.work(move |host| {
                        let (_, ids) = host.accepted_since(since, count)?;
                        Ok(Done::Push(now, outlines(host, &ids)?))
                    }),
                }
            }
            Done::Push(accepted, outlines) => {
                self.ours.blocks = self.ours.blocks.max(accepted);
                let exchange = &mut self.swarm.behaviour_mut().exchange;
                for (peer, link) in &mut self.links {
                    for outline in &outlines {
                        if link.saw(&outline.block.hash) {
                            exchange.send_request(peer, Request::New(outline.clone()));
                        }
                    }
                }
            }
            Done::Pushed(peer, session, batch) => {
                if batch.done > 0 {
                    self.count();
                }
                let Some(link) = self.link(peer, session) else {
                    return Ok(());
                };
                link.push = Step::Idle;
                link.pushed_partial = batch.partial;
                match batch.stopped {
                    Some(Gd08Verdict::Invalid(reason)) => self.refuse(peer, reason),
                    // The order of acceptance brings it again, after its parents.
                    Some(_) => link.behind = true,
                    None => {}
                }
            }
            Done::Offered(peer, session, left) => {
                self.count();
                if let Some(link) = self.link(peer, session) {
                    link.spends.step = Step::Idle;
                    if !left.is_empty() {
                        link.spends.not_before = Instant::now() + RETRY;
                    }
                    link.spends.held = left;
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

    /// Send whatever each peer needs next.
    fn advance(&mut self) {
        let now = Instant::now();
        let (mut offers, mut pushed) = (Vec::new(), Vec::new());
        let exchange = &mut self.swarm.behaviour_mut().exchange;
        for (peer, link) in &mut self.links {
            if link.telling.is_none() && link.told != Some(self.ours) && link.not_before <= now {
                link.told = Some(self.ours);
                link.telling = Some(exchange.send_request(peer, Request::News(self.ours)));
            }
            if link.push == Step::Idle {
                if let Some((id, lacks)) = link
                    .pushed_partial
                    .as_ref()
                    .map(|partial| (partial.block.hash.clone(), partial.lacks()))
                {
                    let request = Request::Parts(id, lacks);
                    link.push = Step::Asked(exchange.send_request(peer, request));
                } else if let Some(outline) = link.pushed.pop_front() {
                    link.push = Step::Working;
                    pushed.push((*peer, link.session, link.diverged, outline));
                }
            }
            // What it sends comes faster than what it lists.
            let waits = link.push != Step::Idle && !link.behind;
            if link.step == Step::Idle && link.not_before <= now && !waits {
                if link.page.is_empty() {
                    link.cursor = link.page_end;
                    if link.cursor >= link.theirs {
                        link.behind = false;
                    }
                }
                let request = if !link.page.is_empty() {
                    let ids = link.page.iter().take(BATCH).cloned().collect();
                    Some(Request::Blocks(ids))
                } else if link.theirs > link.cursor {
                    Some(Request::Since(link.cursor))
                } else {
                    None
                };
                if let Some(request) = request {
                    link.step = Step::Asked(exchange.send_request(peer, request));
                }
            }
            let spends = &mut link.spends;
            if spends.step != Step::Idle || spends.not_before > now {
                continue;
            }
            if spends.held.is_empty() {
                spends.cursor = spends.until;
                if spends.theirs > spends.cursor {
                    let request = Request::Spends(spends.cursor);
                    spends.step = Step::Asked(exchange.send_request(peer, request));
                }
            } else if link.cursor >= spends.blocks {
                spends.step = Step::Working;
                offers.push((*peer, link.session, std::mem::take(&mut spends.held)));
            }
        }
        for (peer, session, diverged, outline) in pushed {
            self.work(move |host| {
                let batch = accept(host, [outline.look_up(host)?], diverged)?;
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
    fn new(session: u64) -> Self {
        Self {
            session,
            theirs: 0,
            cursor: 0,
            page: VecDeque::new(),
            page_end: 0,
            behind: true,
            pushed: VecDeque::new(),
            pushed_partial: None,
            push: Step::Idle,
            seen: VecDeque::new(),
            step: Step::Idle,
            not_before: Instant::now(),
            diverged: false,
            spends: SpendLink {
                theirs: 0,
                cursor: 0,
                held: VecDeque::new(),
                until: 0,
                blocks: 0,
                step: Step::Idle,
                not_before: Instant::now(),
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
}

impl Outline {
    fn look_up(self, host: &impl Gd08SyncHost) -> Result<Partial, String> {
        Ok(Partial {
            spends: host.known_spends(&self.spends)?,
            block: self.block,
        })
    }
}

impl From<BlockEnvelopeV3> for Partial {
    /// Nothing is missing.
    fn from(block: BlockEnvelopeV3) -> Self {
        Self {
            block,
            spends: Vec::new(),
        }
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

/// Accept blocks in order, until one cannot be accepted or lacks spends.
fn accept(
    host: &impl Gd08SyncHost,
    blocks: impl IntoIterator<Item = Partial>,
    mut diverged: bool,
) -> Result<Batch, String> {
    let (mut done, mut stopped) = (0, None);
    for mut partial in blocks {
        if !partial.lacks().is_empty() {
            return Ok(Batch {
                done,
                diverged,
                stopped,
                partial: Some(partial),
            });
        }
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
        partial: None,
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

/// The first of `ids`, as many as fit in one answer. `None` if the request is malformed or
/// starts with an unknown block.
fn bodies(
    host: &impl Gd08SyncHost,
    ids: &[BlockId],
) -> Result<Option<Vec<BlockEnvelopeV3>>, String> {
    if ids.len() > BATCH {
        return Ok(None);
    }
    let mut blocks = Vec::new();
    let mut bytes = 0;
    for id in ids {
        let Some(block) = host.body(id)? else { break };
        bytes += serde_json::to_vec(&block).map_err(message)?.len();
        blocks.push(block);
        if bytes >= ANSWER_TARGET_BYTES {
            break;
        }
    }
    Ok((!blocks.is_empty()).then_some(blocks))
}

fn outlines(host: &impl Gd08SyncHost, ids: &[BlockId]) -> Result<Vec<Outline>, String> {
    let mut outlines = Vec::new();
    for id in ids {
        let mut block = host.body(id)?.ok_or("missing accepted body")?;
        let rest = block
            .transactions
            .split_off(block.transactions.len().min(1));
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
) -> Result<Option<Vec<Transaction>>, String> {
    let Some(block) = host.body(id)? else {
        return Ok(None);
    };
    // Rising positions cannot repeat a spend and make the answer longer than the block.
    if positions.is_empty() || !positions.windows(2).all(|pair| pair[0] < pair[1]) {
        return Ok(None);
    }
    let spends = block.transactions.get(1..).unwrap_or_default();
    Ok(positions
        .iter()
        .map(|at| spends.get(*at).cloned())
        .collect())
}

#[cfg(test)]
#[path = "gd08_sync/tests.rs"]
mod tests;
