//! Study node over the durable GD-08 history (#1466, #1628).
//!
//! One explicit command serves mining work and wallet requests on a loopback address. It
//! is bound to the reserved K=32 settlement study by a locally pinned, hybrid-signed
//! identity, and it returns before the daemon reads its configuration, storage or P2P
//! settings. It has no peers and no public identity.

use std::{
    net::SocketAddr,
    path::Path,
    sync::Arc,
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
use pulsedag_rpc::pulsehash_d8_study::{gd08_node_router, Gd08WorkHost, Gd08WorkRpc};
use pulsedag_storage::Gd08JournalV3;

use crate::pulsehash_startup_check::StartupDocuments;

pub const USAGE: &str = concat!(
    "GD-08 study node: pulsedagd --gd08-study LOCAL_PIN_JSON SIGNED_PROFILE_JSON ",
    "HISTORY_DIR LOOPBACK_IP:PORT REWARD_ADDRESS"
);
const FLAG: &str = "--gd08-study";
// Independent pins from docs/fixtures/pulsehash_v1_1_k32_settlement.json.
const GENESIS: &str = "a23871576a3e922830805726c4acaa68b19c90aeddefe4f45cda3d21f92b4a2f";
const CONFIG: &str = "fde8594bda329d93304540fcc6ccd9af0276bbb0956ca1e0ee8d1e1d2bce4183";
const GENESIS_TIME: u64 = 1_800_000_000_000_000_001;
/// Bounds the wait for requests whose connection is already gone.
const DRAIN: Duration = Duration::from_secs(30);

/// Runs at the real rate from the wall clock or from the history's next valid time,
/// whichever is later. The study genesis may lie in the future, and difficulty only
/// makes sense if time advances between blocks.
struct StudyClock {
    origin_ns: u64,
    started: Instant,
}

impl StudyClock {
    fn new(earliest_ns: u64) -> Result<Self> {
        let wall = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        Ok(Self {
            origin_ns: u64::try_from(wall)?.max(earliest_ns),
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
}

impl Gd08WorkHost for Host {
    fn now_ns(&self) -> u64 {
        self.clock.now_ns()
    }

    fn claim(&self, height: u64) -> Result<Transaction, String> {
        build_dormant_hybrid_reward_claim_v3(&self.reward_address, height, self.binding)
            .map_err(|error| error.to_string())
    }

    fn published(&self, block: &BlockEnvelopeV3) {
        println!(
            "GD08_STUDY_BLOCK {} height={} transactions={}",
            block.hash,
            block.header.height,
            block.transactions.len()
        );
    }
}

pub async fn run(args: &[String]) -> Result<()> {
    let [flag, local, signed, history, address, reward_address] = args else {
        bail!("usage: {USAGE}");
    };
    ensure!(flag == FLAG, "usage: {USAGE}");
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
    let host = Arc::new(Host {
        binding,
        reward_address: reward_address.clone(),
        clock: StudyClock::new(next.timestamp_ns)?,
    });
    let rpc = Gd08WorkRpc::new(journal, profile).map_err(|error| anyhow!("{error:?}"))?;
    let rpc = Arc::new(rpc);

    println!(
        "GD08_STUDY_READY {} generation={} tip={}",
        listener.local_addr()?,
        base.generation,
        base.tip
    );
    axum::serve(listener, gd08_node_router(rpc.clone(), host))
        .with_graceful_shutdown(stop_requested())
        .await?;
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
