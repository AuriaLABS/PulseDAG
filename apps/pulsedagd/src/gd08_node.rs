//! Study node over the durable GD-08 history (#1466, #1628).
//!
//! One explicit command serves mining work and wallet requests on a loopback address. It
//! is bound to the reserved K=32 settlement study by a locally pinned, hybrid-signed
//! identity, and it returns before the daemon reads its configuration, storage or P2P
//! settings. It can exchange blocks and spends with other study nodes on the same
//! machine, each named by its peer ID. It has no public identity.

use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    pow_v3::{pulsehash_cpu_study::CpuProfile, K32_SETTLEMENT_CHAIN},
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    types::Transaction,
    ChainBindingV3,
};
use pulsedag_p2p::gd08_sync::{Gd08Relay, Gd08Sync, PeerId};
use pulsedag_rpc::pulsehash_d8_study::{gd08_node_router, Gd08WorkHost, Gd08WorkRpc};
use pulsedag_storage::Gd08JournalV3;
use tokio::sync::watch;

use crate::pulsehash_startup_check::StartupDocuments;

mod peers;
use peers::{Peers, SpendWindow};

pub const USAGE: &str = concat!(
    "GD-08 study node: pulsedagd --gd08-study LOCAL_PIN_JSON SIGNED_PROFILE_JSON ",
    "HISTORY_DIR LOOPBACK_IP:PORT REWARD_ADDRESS ",
    "[P2P_KEY_FILE P2P_LOOPBACK_IP:PORT PEER_ID@LOOPBACK_IP:PORT...]\n",
    "Create the P2P key and print its peer ID: pulsedagd --gd08-peer-id P2P_KEY_FILE"
);
const FLAG: &str = "--gd08-study";
const PEER_ID_FLAG: &str = "--gd08-peer-id";
// Independent pins from docs/fixtures/pulsehash_v1_1_k32_settlement.json.
const GENESIS: &str = "0e5b7a5ea2ea17dc5175b70c3880384a8f79745b1b975fff9f6a0d2185400018";
const CONFIG: &str = "fde8594bda329d93304540fcc6ccd9af0276bbb0956ca1e0ee8d1e1d2bce4183";
const GENESIS_TIME: u64 = 1_800_000_000_000_000_001;
/// Wall time at which the study clock shows the genesis time: 2026-12-29T00:00:00Z.
const STUDY_EPOCH: u64 = 1_798_502_400_000_000_000;
/// Bounds the wait for requests whose connection is already gone.
const DRAIN: Duration = Duration::from_secs(30);

/// The study genesis lies in the future, and difficulty only makes sense if time advances
/// between blocks. All study nodes therefore run ahead of the wall clock by the same
/// constant, and agree on the time. A history that is even later sets its node's clock.
struct StudyClock {
    origin_ns: u64,
    started: Instant,
}

impl StudyClock {
    fn new(earliest_ns: u64) -> Result<Self> {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let study = u64::try_from(wall)?
            .checked_add(GENESIS_TIME - STUDY_EPOCH)
            .context("study time")?;
        Ok(Self {
            origin_ns: study.max(earliest_ns),
            started: Instant::now(),
        })
    }

    fn now_ns(&self) -> u64 {
        let elapsed = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.origin_ns.saturating_add(elapsed)
    }
}

struct Host {
    binding: &'static ChainBindingV3,
    reward_address: String,
    clock: StudyClock,
    rpc: Arc<Gd08WorkRpc<'static>>,
    /// Present if this node has peers.
    relay: Option<Gd08Relay>,
    peer_spends: Mutex<SpendWindow>,
    connected: Mutex<BTreeSet<PeerId>>,
}

impl Gd08WorkHost for Host {
    fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }

    fn claim(&self, height: u64) -> Result<Transaction, String> {
        build_dormant_hybrid_reward_claim_v3(&self.reward_address, height, self.binding)
            .map_err(|error| error.to_string())
    }

    /// Alone, a node would only mine a history that the others refuse after an hour.
    fn ready(&self) -> Result<(), String> {
        let alone = self
            .connected
            .lock()
            .map_err(|error| error.to_string())?
            .is_empty();
        if self.relay.is_some() && alone {
            return Err("no peer is connected".into());
        }
        Ok(())
    }

    fn published(&self, block: &BlockEnvelopeV3) {
        println!(
            "GD08_STUDY_BLOCK {} height={} transactions={}",
            block.hash,
            block.header.height,
            block.transactions.len()
        );
        if let Some(relay) = &self.relay {
            relay.changed();
        }
    }

    fn admitted(&self) {
        if let Some(relay) = &self.relay {
            relay.changed();
        }
    }
}

pub async fn run(args: &[String]) -> Result<()> {
    if let [flag, key] = args {
        ensure!(flag == PEER_ID_FLAG, "usage: {USAGE}");
        println!("{}", peers::key(Path::new(key))?.public().to_peer_id());
        return Ok(());
    }
    let [flag, local, signed, history, address, reward_address, network @ ..] = args else {
        bail!("usage: {USAGE}");
    };
    ensure!(flag == FLAG, "usage: {USAGE}");
    let network = Peers::parse(network)?;
    let address: SocketAddr = address.parse().context("invalid listen address")?;
    ensure!(
        address.ip().is_loopback(),
        "the GD-08 study node only listens on a loopback address"
    );

    // One identity per process: the router needs state that lives as long as it does.
    let documents: &'static StartupDocuments = Box::leak(Box::new(StartupDocuments::read(
        Path::new(local),
        Path::new(signed),
    )?));
    let pin = &documents.local;
    ensure!(
        pin.chain_id == K32_SETTLEMENT_CHAIN
            && pin.genesis == GENESIS
            && pin.config_digest == CONFIG
            && pin.genesis_timestamp_ns == GENESIS_TIME,
        "GD-08 is restricted to the K=32 settlement study"
    );
    let startup: &'static _ = Box::leak(Box::new(documents.authenticate()?));
    let binding = startup.binding();
    build_dormant_hybrid_reward_claim_v3(reward_address, 1, binding)
        .context("invalid reward address")?;
    let profile: &'static _ = Box::leak(Box::new(CpuProfile::new(binding.chain_id())?));
    let genesis = dormant_native_genesis_envelope_v3_ns(binding.chain_id(), GENESIS_TIME)?;

    // Take the address before touching the disk.
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .with_context(|| format!("listen on {address}"))?;
    let history = Path::new(history);
    let journal = if history.exists() {
        Gd08JournalV3::open(history, startup, profile, &genesis)
    } else {
        Gd08JournalV3::create(history, startup, profile, &genesis)
    }
    .map_err(|error| anyhow!("GD-08 history {}: {error:?}", history.display()))?;
    let (base, next) = journal
        .mining_parents(0)
        .map_err(|error| anyhow!("GD-08 history: {error:?}"))?;
    let rpc = Gd08WorkRpc::new(journal, profile).map_err(|error| anyhow!("{error:?}"))?;
    let rpc = Arc::new(rpc);
    let relay = Gd08Relay::default();
    let host = Arc::new(Host {
        binding,
        reward_address: reward_address.clone(),
        clock: StudyClock::new(next.timestamp_ns)?,
        rpc: rpc.clone(),
        relay: network.is_some().then(|| relay.clone()),
        peer_spends: Mutex::default(),
        connected: Mutex::default(),
    });
    let sync = match network {
        None => None,
        Some(Peers {
            key,
            address,
            peers,
        }) => {
            let (sync, bound) = Gd08Sync::listen(host.clone(), relay, key, GENESIS, address, peers)
                .await
                .map_err(|error| anyhow!("P2P: {error}"))?;
            Some((sync, bound))
        }
    };

    println!(
        "GD08_STUDY_READY {} generation={} tip={}",
        listener.local_addr()?,
        base.generation,
        base.tip
    );
    // Ends both services: on a signal, or when the exchange loses the history.
    let (stop, stopped) = watch::channel(false);
    let wait = |mut stopped: watch::Receiver<bool>| async move {
        let _ = stopped.wait_for(|stop| *stop).await;
    };
    let exchange = sync.map(|(sync, bound)| {
        println!("GD08_STUDY_PEERS {bound}");
        let (stop, stopped) = (stop.clone(), wait(stopped.clone()));
        tokio::spawn(async move {
            let ended = sync.run(stopped).await;
            stop.send_replace(true);
            ended
        })
    });
    tokio::spawn(async move {
        stop_requested().await;
        stop.send_replace(true);
    });
    axum::serve(listener, gd08_node_router(rpc.clone(), host))
        .with_graceful_shutdown(wait(stopped))
        .await?;
    if let Some(exchange) = exchange {
        exchange.await?.map_err(|error| anyhow!("P2P: {error}"))?;
    }
    drain(rpc).await
}

/// A request can outlive its connection. Exit only once the history has no user left.
async fn drain(rpc: Arc<Gd08WorkRpc<'static>>) -> Result<()> {
    let deadline = Instant::now() + DRAIN;
    while Arc::strong_count(&rpc) > 1 {
        ensure!(Instant::now() < deadline, "a GD-08 request never finished");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    println!("GD08_STUDY_STOPPED");
    Ok(())
}

async fn stop_requested() {
    let interrupt = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = interrupt => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = interrupt.await;
}
