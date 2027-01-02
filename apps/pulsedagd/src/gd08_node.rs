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
    pulsehash_startup_study::AuthenticatedD8Startup,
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
    "Replay a stopped node's whole history: pulsedagd --gd08-verify LOCAL_PIN_JSON ",
    "SIGNED_PROFILE_JSON HISTORY_DIR\n",
    "Create the P2P key and print its peer ID: pulsedagd --gd08-peer-id P2P_KEY_FILE"
);
const FLAG: &str = "--gd08-study";
const VERIFY_FLAG: &str = "--gd08-verify";
const PEER_ID_FLAG: &str = "--gd08-peer-id";
// Independent pins from docs/fixtures/pulsehash_v1_1_k32_settlement.json.
const GENESIS: &str = "2f37698e62394c0a894b9613825aa2a2961c2d8a54c9f1a02461c274711fb73f";
const CONFIG: &str = "0e7b787b3e4917df18b3fa3c983dabb3352c103d8de66b562621744ab54eabac";
const GENESIS_TIME: u64 = 1_800_000_000_000_000_001;
/// Wall time at which the study clock shows the genesis time: 2026-12-29T00:00:00Z.
const STUDY_EPOCH: u64 = 1_798_502_400_000_000_000;
/// Bounds the wait for requests whose connection is already gone.
const DRAIN: Duration = Duration::from_secs(30);
/// How often the node looks whether its history needs a new checkpoint.
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(60);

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
    settled: Mutex<peers::Settled>,
    noted: Mutex<peers::Noted>,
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

/// One identity per process: the router needs state that lives as long as it does.
fn authenticate(local: &str, signed: &str) -> Result<&'static AuthenticatedD8Startup<'static>> {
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
    Ok(Box::leak(Box::new(documents.authenticate()?)))
}

/// Trust nothing that the node stored: every block from genesis, and the checkpoint.
fn verify(local: &str, signed: &str, history: &str) -> Result<()> {
    let startup = authenticate(local, signed)?;
    let chain = startup.binding().chain_id();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, GENESIS_TIME)?;
    let profile = CpuProfile::new(chain)?;
    let base = Gd08JournalV3::open_replayed(Path::new(history), startup, &profile, &genesis)
        .map_err(|error| anyhow!("GD-08 history {history}: {error}"))?
        .base()
        .map_err(|error| anyhow!("GD-08 history: {error:?}"))?;
    println!(
        "GD08_STUDY_VERIFIED generation={} tip={} state={}",
        base.generation, base.tip, base.state_root
    );
    Ok(())
}

/// Once per finality depth, so that a restart checks two of them at most.
async fn keep_checkpoints(rpc: Arc<Gd08WorkRpc<'static>>, mut stopped: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = stopped.wait_for(|stop| *stop) => return,
            () = tokio::time::sleep(CHECKPOINT_INTERVAL) => {}
        }
        let rpc = rpc.clone();
        let made = tokio::task::spawn_blocking(move || {
            rpc.journal().checkpoint(Gd08JournalV3::CHECKPOINT_EVERY)
        })
        .await;
        match made {
            Ok(Ok(None)) => {}
            Ok(Ok(Some(generation))) => println!("GD08_STUDY_CHECKPOINT generation={generation}"),
            // The writer is closed now, and every request says so.
            error => eprintln!("GD-08 checkpoint: {error:?}"),
        }
    }
}

pub async fn run(args: &[String]) -> Result<()> {
    if let [flag, local, signed, history] = args {
        ensure!(flag == VERIFY_FLAG, "usage: {USAGE}");
        return verify(local, signed, history);
    }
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

    let startup = authenticate(local, signed)?;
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
        settled: Mutex::default(),
        noted: Mutex::default(),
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
    let checkpoints = tokio::spawn(keep_checkpoints(rpc.clone(), stopped.clone()));
    axum::serve(listener, gd08_node_router(rpc.clone(), host))
        .with_graceful_shutdown(wait(stopped))
        .await?;
    checkpoints.await?;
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
