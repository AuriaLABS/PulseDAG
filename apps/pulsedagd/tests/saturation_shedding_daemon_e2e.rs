//! Controlled saturation evidence for #1684: real `pulsedagd` processes on
//! activated v2 with real libp2p, and a flooding peer that publishes far more
//! than 64 unique blocks per second at the victim.
//!
//! 1. Nodes n1 (miner) and n2 (victim) start; a flooder joins n2.
//! 2. While n1 mines honest blocks, the flooder publishes shape-valid junk
//!    blocks (correct v2 hash and merkle root, unknown parents, failing PoW) as
//!    fast as it can, so n2's unique-block budget must shed.
//! 3. After the flood n1 mines more blocks. n2 must converge to n1's tip and
//!    hold every honest block, in the same process (pid unchanged).
//!
//! The test records the victim's counters before and after, and requires
//! nonzero shedding. Ignored by default; run with
//! `cargo test --release -p pulsedagd --test saturation_shedding_daemon_e2e -- --ignored --nocapture`.

mod common;

use std::time::{Duration, Instant};

use common::*;
use pulsedag_core::types::{Block, BlockHeader};
use pulsedag_p2p::{Libp2pConfig, Libp2pHandle, Libp2pRuntimeMode, P2pHandle};
use serde_json::Value;

fn p2p_status(node: &Node) -> Value {
    ok_data(http(node.rpc, "GET", "/p2p/status", None), "p2p status")
}

fn counter(status: &Value, key: &str) -> u64 {
    status[key]
        .as_u64()
        .or_else(|| status["generic_getblock"][key].as_u64())
        .unwrap_or(0)
}

const COUNTERS: [&str; 6] = [
    "inbound_unique_block_budget_shed_total",
    "generic_getblock_registrations_committed_total",
    "generic_getblock_registrations_consumed_total",
    "generic_getblock_exempt_saturated_deliveries_total",
    "generic_getblock_released_total",
    "inbound_oversized_rejected_total",
];

fn snapshot(node: &Node) -> Vec<(String, u64)> {
    // Under load the RPC can answer from a degraded snapshot that omits the
    // counters; read only a live status.
    let mut status = Value::Null;
    wait_until("live p2p status", Duration::from_secs(60), || {
        status = p2p_status(node);
        status["rpc_response_degraded"] != true
            && status["inbound_unique_block_budget_shed_total"].is_u64()
    });
    let mut values: Vec<(String, u64)> = COUNTERS
        .iter()
        .map(|key| (key.to_string(), counter(&status, key)))
        .collect();
    values.push((
        "inbound_queue.shed_events_total".into(),
        status["inbound_queue"]["shed_events_total"]
            .as_u64()
            .unwrap_or(0),
    ));
    values
}

/// Mine on `node` once its template RPC is available again: it refuses
/// templates while it is catching up or recovering missing parents.
fn mine_when_ready(node: &Node) -> Block {
    let started = Instant::now();
    loop {
        let last = http(
            node.rpc,
            "POST",
            "/mining/template",
            Some(&serde_json::json!({ "miner_address": key().address })),
        );
        if last["ok"] == true {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "{} template still unavailable after 120s: {last}",
            node.name
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    mine(node, &key().address)
}

/// Replay the blocks persisted in a stopped node's database from its
/// genesis with `pulsedag-core`, independently of any daemon: returns the
/// state root, the UTXO set (sorted like `/utxos`) and the block count.
fn independent_replay(db: &std::path::Path) -> (String, Value, usize) {
    let storage = pulsedag_storage::Storage::open(db.to_str().unwrap()).expect("open miner db");
    let blocks = storage.list_blocks().expect("list miner blocks");
    drop(storage);
    let genesis = blocks
        .iter()
        .find(|block| block.header.parents.is_empty())
        .expect("persisted genesis");
    // Rebuild the genesis from the chain id alone, by its protocol version.
    let mut state = if genesis.transactions.is_empty() {
        pulsedag_core::genesis_v3::init_chain_state_v3(
            CHAIN_ID.to_string(),
            genesis.header.timestamp,
        )
        .expect("v3 genesis")
    } else if genesis.header.version == pulsedag_core::protocol::BLOCK_HEADER_VERSION_V2 {
        pulsedag_core::genesis_v2::init_chain_state_v2(CHAIN_ID.to_string()).expect("v2 genesis")
    } else {
        pulsedag_core::genesis::init_chain_state(CHAIN_ID.to_string())
    };
    assert_eq!(
        state.dag.genesis_hash, genesis.hash,
        "independent genesis differs"
    );
    // Classify every block with pulsedag-core's own GHOSTDAG metadata
    // commit, parents before children, then replay the state.
    let identity = pulsedag_core::ProtocolActivationIdentity::activated_v2(
        state.chain_id.clone(),
        state.dag.genesis_hash.clone(),
        pulsedag_core::GHOSTDAG_V1_ORDERING_VERSION,
    );
    let count = blocks.len();
    let mut remaining: Vec<Block> = blocks
        .into_iter()
        .filter(|block| block.hash != state.dag.genesis_hash)
        .collect();
    while !remaining.is_empty() {
        let before = remaining.len();
        let mut deferred = Vec::new();
        for block in remaining {
            if block
                .header
                .parents
                .iter()
                .all(|parent| state.dag.blocks.contains_key(parent))
            {
                pulsedag_core::acceptance_v2::commit_ghostdag_v1_metadata_for_activated_v2(
                    &block, &mut state, &identity,
                )
                .unwrap_or_else(|error| panic!("classify {}: {error:?}", block.hash));
            } else {
                deferred.push(block);
            }
        }
        assert!(
            deferred.len() < before,
            "persisted blocks with missing parents"
        );
        remaining = deferred;
    }
    let replay = pulsedag_core::state_replay_v2::rebuild_authoritative_state_v2(&state)
        .expect("independent replay");
    let mut utxos = replay.utxo.utxos.values().cloned().collect::<Vec<_>>();
    utxos.sort_by(|a, b| {
        a.outpoint
            .txid
            .cmp(&b.outpoint.txid)
            .then_with(|| a.outpoint.index.cmp(&b.outpoint.index))
    });
    (
        replay.diagnostics.state_root,
        serde_json::to_value(utxos).unwrap(),
        count,
    )
}

fn junk_block(index: u64) -> Block {
    let header = BlockHeader {
        version: pulsedag_core::protocol::BLOCK_HEADER_VERSION_V2,
        parents: vec![format!("{:064x}", index.wrapping_mul(0x9e37_79b9) | 1)],
        timestamp: pulsedag_core::current_ts(),
        difficulty: 0x207f_ffff,
        nonce: index,
        merkle_root: pulsedag_core::types::compute_merkle_root(&[]),
        state_root: format!("{index:064x}"),
        blue_score: 1,
        height: 1,
    };
    // Junk carries no proof of work: on this dev chain the target is the
    // PoW limit, which about half of all headers meet, so pick a nonce whose
    // header does not.
    let adapter = pulsedag_core::pow_v2::canonical_pow_v2_adapter();
    let mut header = header;
    while adapter
        .evaluate_header(&header, CHAIN_ID)
        .map(|attempt| attempt.comparison == pulsedag_core::PowTargetComparison::MeetsTarget)
        .unwrap_or(false)
    {
        header.nonce = header.nonce.wrapping_add(1 << 32);
    }
    let hash = pulsedag_core::compute_block_hash_v2(&header, CHAIN_ID).unwrap();
    Block {
        hash,
        header,
        transactions: Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts pulsedagd processes and floods one; run explicitly for evidence"]
async fn victim_sheds_under_flood_and_converges_in_the_same_process() {
    let dir = std::env::temp_dir().join(format!("pulsedag-saturation-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    println!(
        "logs and databases: {} (kept with PULSEDAG_E2E_KEEP=1)",
        dir.display()
    );

    let (mut n1, mut n2, victim_pid) = tokio::task::block_in_place(|| {
        let mut n1 = Node::new(&dir, "n1");
        n1.start(None);
        let boot = n1.bootnode();
        let mut n2 = Node::new(&dir, "n2");
        n2.start(Some(&boot));
        wait_until("n2 connected", Duration::from_secs(60), || {
            n2.status()["peer_summary"]
                .as_str()
                .is_some_and(|summary| !summary.starts_with("peer_count=0"))
        });
        let pid = n2.child.as_ref().unwrap().id();
        (n1, n2, pid)
    });
    // A fresh miner key per block: same-second templates for one address
    // would share a coinbase txid.

    // Honest chain before the flood.
    tokio::task::block_in_place(|| {
        for _ in 0..3 {
            mine_when_ready(&n1);
        }
        let tip = n1.tip();
        wait_until(
            "n2 follows before the flood",
            Duration::from_secs(60),
            || n2.tip() == tip,
        );
    });
    let before = tokio::task::block_in_place(|| snapshot(&n2));

    // Flooder peers connected to the victim only. Several peers, because
    // each one's gossip publish rate is limited on its own.
    let flooder_count = 4u64;
    let victim_boot = tokio::task::block_in_place(|| n2.bootnode());
    let mut flooders = Vec::new();
    for _ in 0..flooder_count {
        let (flooder, inbound) = Libp2pHandle::new(Libp2pConfig {
            chain_id: CHAIN_ID.to_string(),
            listen_addr: "/ip4/127.0.0.1/tcp/0".into(),
            bootstrap: vec![victim_boot.clone()],
            enable_mdns: false,
            enable_kademlia: false,
            connection_slot_budget: 8,
            sync_selection_stickiness_secs: 0,
            runtime: Libp2pRuntimeMode::RealSwarm,
            identity_path: None,
        })
        .expect("flooder swarm");
        flooders.push((flooder, inbound));
    }
    let connected = Instant::now();
    while flooders.iter().any(|(flooder, _)| {
        flooder
            .status()
            .map(|s| s.connected_peers.len())
            .unwrap_or(0)
            == 0
    }) {
        assert!(
            connected.elapsed() < Duration::from_secs(60),
            "a flooder never connected"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Let gossipsub meshes form before publishing.
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Flood for a few seconds while n1 keeps mining honest blocks.
    let flood_secs = 6u64;
    let mut floods = Vec::new();
    for (index, (flooder, inbound)) in flooders.into_iter().enumerate() {
        floods.push(tokio::spawn(async move {
            let _inbound = inbound;
            let started = Instant::now();
            let mut published = 0u64;
            let mut next = (index as u64) << 40;
            while started.elapsed() < Duration::from_secs(flood_secs) {
                for _ in 0..50 {
                    if flooder.broadcast_block(&junk_block(next)).is_ok() {
                        published += 1;
                    }
                    next += 1;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            (published, flooder)
        }));
    }
    let during = tokio::task::block_in_place(|| {
        let mut mined = Vec::new();
        for _ in 0..3 {
            mined.push(mine_when_ready(&n1).hash);
        }
        mined
    });
    let mut published = 0;
    let mut finished = Vec::new();
    for flood in floods {
        let (count, flooder) = flood.await.unwrap();
        published += count;
        finished.push(flooder);
    }
    println!("{flooder_count} flooders published {published} junk blocks in {flood_secs}s");
    drop(finished);

    // Honest blocks after the flood; the victim must converge.
    let (after, final_tip) = tokio::task::block_in_place(|| {
        for _ in 0..2 {
            mine_when_ready(&n1);
        }
        let tip = n1.tip();
        let converging = Instant::now();
        wait_until(
            "victim converges to the honest tip",
            Duration::from_secs(180),
            || n2.tip() == tip,
        );
        println!(
            "victim converged {:.1}s after the last honest block",
            converging.elapsed().as_secs_f64()
        );
        (snapshot(&n2), tip)
    });

    tokio::task::block_in_place(|| {
        assert_eq!(
            n2.child.as_ref().unwrap().id(),
            victim_pid,
            "victim restarted"
        );
        assert!(
            n2.child.as_mut().unwrap().try_wait().unwrap().is_none(),
            "victim process exited"
        );
        for hash in &during {
            assert!(
                block_on(&n2, hash).is_some(),
                "victim lacks honest block {hash}"
            );
        }
        assert_eq!(n2.tip(), final_tip);
        wait_until(
            "victim reports the honest height",
            Duration::from_secs(60),
            || n2.status()["best_height"] == n1.status()["best_height"],
        );

        println!("victim pid {victim_pid} unchanged; counters (before -> after, delta):");
        for ((key, pre), (_, post)) in before.iter().zip(after.iter()) {
            println!("  {key}: {pre} -> {post} (+{})", post.saturating_sub(*pre));
        }
        let shed = after[0].1.saturating_sub(before[0].1);
        assert!(
            shed > 0,
            "no shedding observed: the flood did not saturate the budget"
        );

        // State equivalence against an independent replay: read the
        // victim's materialized state over RPC, then stop the miner and
        // replay its persisted honest blocks with pulsedag-core alone.
        let victim_root = n2.status()["ordered_dag_state_root"].clone();
        let victim_utxos =
            ok_data(http(n2.rpc, "GET", "/utxos", None), "victim utxos")["utxos"].clone();
        n1.stop();
        let (replay_root, replay_utxos, replayed_blocks) = independent_replay(&n1.db);
        println!(
            "independent replay of {replayed_blocks} miner blocks: state root {replay_root}, {} utxos",
            replay_utxos.as_array().map_or(0, Vec::len)
        );
        assert_eq!(
            victim_root,
            Value::String(replay_root.clone()),
            "victim state root differs from the independent replay"
        );
        assert_eq!(
            victim_utxos, replay_utxos,
            "victim UTXO set differs from the independent replay"
        );
        n2.stop();
    });
    if std::env::var_os("PULSEDAG_E2E_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}
