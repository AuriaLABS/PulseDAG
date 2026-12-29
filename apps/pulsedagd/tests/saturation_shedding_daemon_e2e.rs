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
use pulsedag_core::types::{Block, BlockHeader, OutPoint, TxOutput};
use pulsedag_p2p::{InboundEvent, Libp2pConfig, Libp2pHandle, Libp2pRuntimeMode, P2pHandle};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

fn p2p_status(node: &Node) -> Value {
    ok_data(http(node.rpc, "GET", "/p2p/status", None), "p2p status")
}

fn counter(status: &Value, key: &str) -> u64 {
    status[key]
        .as_u64()
        .or_else(|| status["generic_getblock"][key].as_u64())
        .unwrap_or(0)
}

const COUNTERS: [&str; 7] = [
    "inbound_unique_block_budget_shed_total",
    "generic_getblock_registrations_committed_total",
    "generic_getblock_registrations_consumed_total",
    "generic_getblock_exempt_saturated_deliveries_total",
    "generic_getblock_released_total",
    "inbound_oversized_rejected_total",
    "gossip_relay_withheld_total",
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

/// Like [`mine_when_ready`], paying the coinbase to `address`.
fn mine_when_ready_to(node: &Node, address: &str) -> Block {
    let started = Instant::now();
    loop {
        if let Some(block) = try_mine(node, address) {
            return block;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "{} template still unavailable after 120s",
            node.name
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Mine on `node` once its template RPC is available again: it refuses
/// templates while it is catching up or recovering missing parents.
fn mine_when_ready(node: &Node) -> Block {
    // The template can be refused at any moment while the node recovers a
    // missing parent (that is the readiness rule under test), so retry the
    // whole attempt, and report the last refusal if it never clears.
    let started = Instant::now();
    loop {
        if let Some(block) = try_mine(node, &key().address) {
            return block;
        }
        if started.elapsed() > Duration::from_secs(120) {
            let last = http(
                node.rpc,
                "POST",
                "/mining/template",
                Some(&serde_json::json!({ "miner_address": key().address })),
            );
            panic!(
                "{} template still unavailable after 120s: {last}",
                node.name
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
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

/// Mine one activated-v2 block on `state` with pulsedag-core and return it
/// with the state that includes it.
fn mine_offline(
    state: &pulsedag_core::state::ChainState,
    identity: &pulsedag_core::ProtocolActivationIdentity,
) -> (Block, pulsedag_core::state::ChainState) {
    let template = pulsedag_core::mining_template_v2::build_activated_v2_mining_template(
        state,
        identity,
        pulsedag_core::mining_template_v2::ActivatedV2MiningTemplateSpec {
            miner_address: key().address,
            timestamp: pulsedag_core::current_ts(),
            coinbase_nonce: 0,
            transactions: Vec::new(),
        },
    )
    .expect("offline template");
    let mut block = template.block;
    let adapter = pulsedag_core::pow_v2::canonical_pow_v2_adapter();
    while adapter
        .evaluate_header(&block.header, CHAIN_ID)
        .map(|attempt| attempt.comparison != pulsedag_core::PowTargetComparison::MeetsTarget)
        .unwrap_or(true)
    {
        block.header.nonce += 1;
    }
    block.hash = pulsedag_core::compute_block_hash_v2(&block.header, CHAIN_ID).unwrap();
    let next = pulsedag_core::mined_block_v2::prepare_activated_v2_mined_block_state(
        &block, state, identity,
    )
    .expect("offline block accepted by pulsedag-core");
    (block, next)
}

fn offline_parent_child_and_stray() -> (Block, Block, Block) {
    let genesis = pulsedag_core::genesis_v2::init_chain_state_v2(CHAIN_ID.to_string()).unwrap();
    let identity = pulsedag_core::ProtocolActivationIdentity::activated_v2(
        genesis.chain_id.clone(),
        genesis.dag.genesis_hash.clone(),
        pulsedag_core::GHOSTDAG_V1_ORDERING_VERSION,
    );
    let (parent, with_parent) = mine_offline(&genesis, &identity);
    let (child, _) = mine_offline(&with_parent, &identity);
    assert_eq!(child.header.parents, vec![parent.hash.clone()]);
    // A valid block nobody requests: the negative control for the exemption.
    let (stray, _) = mine_offline(&genesis, &identity);
    assert_ne!(stray.hash, parent.hash);
    (parent, child, stray)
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

    // Ordinary signed transfers ride through the flood: a funded key pays
    // an owner before the flood (mined during it), and the owner spends one
    // of those outputs after it.
    let funder = key();
    let owner = key();
    let first_transfer = tokio::task::block_in_place(|| {
        let funding = mine_when_ready_to(&n1, &funder.address);
        let reward = &funding.transactions[0];
        let amount = reward.outputs[0].amount;
        assert!(amount > 40, "reward {amount}");
        signed(
            &funder,
            vec![OutPoint {
                txid: reward.txid.clone(),
                index: 0,
            }],
            (0..4)
                .map(|_| TxOutput {
                    address: owner.address.clone(),
                    amount: 10,
                })
                .collect(),
            amount - 40,
            1,
        )
    });

    // Honest chain before the flood.
    tokio::task::block_in_place(|| {
        for _ in 0..2 {
            mine_when_ready(&n1);
        }
        wait_until(
            "n2 follows before the flood",
            Duration::from_secs(60),
            || n2.tip() == n1.tip(),
        );
    });
    // A legitimate dependency to recover under saturation: a parent P and
    // its child C, built and mined on genesis with pulsedag-core alone. Only
    // the holder peer below ever has P, so the victim must fetch it while it
    // is flooded.
    let (parent_block, child_block, stray_block) = offline_parent_child_and_stray();
    println!(
        "held parent {} child {}",
        parent_block.hash, child_block.hash
    );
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
    let (holder, mut holder_inbound) = Libp2pHandle::new(Libp2pConfig {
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
    .expect("holder swarm");
    let connected = Instant::now();
    while holder
        .status()
        .map(|s| s.connected_peers.len())
        .unwrap_or(0)
        == 0
    {
        assert!(
            connected.elapsed() < Duration::from_secs(60),
            "holder never connected"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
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

    // The holder announces C and gets the request for P before the flood. If the
    // victim shed the first announcement, the later identical ones would not
    // reach it, and P would only be recovered after the flood.
    let asked = Instant::now();
    let first_request = loop {
        assert!(
            asked.elapsed() < Duration::from_secs(60),
            "victim never requested the held parent"
        );
        let _ = holder.broadcast_block(&child_block);
        if let Ok(Some(InboundEvent::GetBlock { hash, request_id })) =
            tokio::time::timeout(Duration::from_millis(250), holder_inbound.recv()).await
        {
            if hash == parent_block.hash {
                break request_id;
            }
        }
    };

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
    // The holder keeps announcing only C, and answers GetBlock for P.
    let recovery_started = Instant::now();
    let holder_stop = Arc::new(AtomicBool::new(false));
    let holder_served = Arc::new(AtomicU64::new(0));
    let stray_sent = Arc::new(AtomicBool::new(false));
    let holder_task = {
        let parent = parent_block.clone();
        let child = child_block.clone();
        let stray = stray_block.clone();
        let stray_sent = Arc::clone(&stray_sent);
        let stop = Arc::clone(&holder_stop);
        let served = Arc::clone(&holder_served);
        tokio::spawn(async move {
            // The answer for P is held until the flood has saturated the
            // victim's budget, so the response must use the exemption for
            // registered dependency requests.
            let answer_after = Instant::now() + Duration::from_secs(2);
            // The negative control only means something while the flood
            // still fills the victim's window; leave at least a full second
            // of flood after it.
            let stray_before = recovery_started + Duration::from_secs(flood_secs - 1);
            let mut held_request: Option<Option<String>> = Some(first_request);
            let mut last_publish = Instant::now() - Duration::from_secs(1);
            let deadline = Instant::now() + Duration::from_secs(90);
            while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                if last_publish.elapsed() >= Duration::from_millis(250) {
                    let _ = holder.broadcast_block(&child);
                    last_publish = Instant::now();
                }
                match tokio::time::timeout(Duration::from_millis(50), holder_inbound.recv()).await {
                    Ok(Some(InboundEvent::GetBlock { hash, request_id }))
                        if hash == parent.hash =>
                    {
                        held_request = Some(request_id);
                    }
                    Ok(None) => break,
                    _ => {}
                }
                // The victim's unique-block budget counts whole Unix seconds
                // and the flood fills each one within milliseconds, so answer
                // mid-second, when the current window is already exhausted.
                let subsec = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .subsec_millis();
                let mid_second = (400..800).contains(&subsec);
                // Negative control: a valid block nobody asked for, published
                // unsolicited mid-second while the flood is still running.
                // Sent on its own clock, so a late GetBlock for P cannot push
                // it past the end of the flood.
                if mid_second
                    && Instant::now() >= answer_after
                    && Instant::now() < stray_before
                    && !stray_sent.load(Ordering::Relaxed)
                    && holder.broadcast_block(&stray).is_ok()
                {
                    stray_sent.store(true, Ordering::Relaxed);
                }
                if Instant::now() >= answer_after && mid_second {
                    if let Some(request_id) = held_request.take() {
                        let _ = holder.send_block_data_with_request_id(
                            request_id.as_deref(),
                            Some(&parent.hash),
                            Some(&parent),
                        );
                        served.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            holder
        })
    };
    let during = tokio::task::block_in_place(|| {
        submit_tx(&n1, &first_transfer);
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

    // The legitimate dependency must be recovered while the victim is
    // saturated: it asks the holder for P and consumes the registered
    // response, within a bounded time.
    let consumed_before = before
        .iter()
        .find(|(name, _)| name == "generic_getblock_registrations_consumed_total")
        .unwrap()
        .1;
    let recovery_secs = tokio::task::block_in_place(|| {
        wait_until(
            "victim fetches the held parent through a registered request",
            Duration::from_secs(30),
            || {
                holder_served.load(Ordering::Relaxed) > 0
                    && counter(
                        &p2p_status(&n2),
                        "generic_getblock_registrations_consumed_total",
                    ) > consumed_before
            },
        );
        recovery_started.elapsed().as_secs_f64()
    });
    println!(
        "victim fetched held parent {} for child {} {recovery_secs:.1}s after the flood started; holder served GetBlock {}x",
        &parent_block.hash[..16],
        &child_block.hash[..16],
        holder_served.load(Ordering::Relaxed)
    );

    // Honest blocks after the flood; the victim must converge.
    let second_transfer = signed(
        &owner,
        vec![OutPoint {
            txid: first_transfer.txid.clone(),
            index: 0,
        }],
        vec![TxOutput {
            address: owner.address.clone(),
            amount: 9,
        }],
        1,
        2,
    );
    let after = tokio::task::block_in_place(|| {
        submit_tx(&n1, &second_transfer);
        for _ in 0..2 {
            mine_when_ready(&n1);
        }
        let converging = Instant::now();
        // The miner's own selected tip can still move (the recovered branch
        // reaching its DAG reselects), so converge on the live tips.
        while n2.tip() != n1.tip() {
            if converging.elapsed() > Duration::from_secs(180) {
                let status = n2.status();
                panic!(
                    "victim did not converge in 180s: selected_tip={} best_height={} degraded={} stale={} reason={} | miner tip={} height={}",
                    status["selected_tip"],
                    status["best_height"],
                    status["rpc_response_degraded"],
                    status["rpc_response_stale"],
                    status["rpc_response_degraded_reason"],
                    n1.tip(),
                    n1.status()["best_height"],
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        println!(
            "victim converged {:.1}s after the last honest block",
            converging.elapsed().as_secs_f64()
        );
        snapshot(&n2)
    });
    holder_stop.store(true, Ordering::Relaxed);
    drop(holder_task.await.unwrap());

    // Once recovered, the victim offers mining templates again, and the
    // recovered side branch reaches its DAG.
    tokio::task::block_in_place(|| {
        let ready = Instant::now();
        loop {
            let response = http(
                n2.rpc,
                "POST",
                "/mining/template",
                Some(&serde_json::json!({ "miner_address": key().address })),
            );
            if response["ok"] == true {
                break;
            }
            assert!(
                ready.elapsed() < Duration::from_secs(60),
                "victim template still unavailable after 60s: {response}"
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        println!(
            "victim template available {:.1}s after the honest tip converged",
            ready.elapsed().as_secs_f64()
        );
        let committing = Instant::now();
        wait_until(
            "both nodes commit the recovered parent and child",
            Duration::from_secs(180),
            || {
                [&n1, &n2].iter().all(|node| {
                    block_on(node, &parent_block.hash).is_some()
                        && block_on(node, &child_block.hash).is_some()
                })
            },
        );
        println!(
            "victim committed the recovered branch {:.1}s later",
            committing.elapsed().as_secs_f64()
        );
        // The unsolicited block, sent mid-second while the flood still
        // saturated the window, was shed: never received, never committed.
        assert!(
            stray_sent.load(Ordering::Relaxed),
            "negative control not sent"
        );
        let victim_log = std::fs::read_to_string(&n2.log).unwrap_or_default();
        let stray_received = victim_log
            .lines()
            .any(|line| line.contains("peer_block_received") && line.contains(&stray_block.hash));
        assert!(
            !stray_received && block_on(&n2, &stray_block.hash).is_none(),
            "the unsolicited block got through the saturated budget"
        );
        println!(
            "negative control: unsolicited block {} shed in the same window",
            &stray_block.hash[..16]
        );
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
        wait_until(
            "victim and miner agree on the tip",
            Duration::from_secs(60),
            || n2.tip() == n1.tip(),
        );
        wait_until(
            "victim reports the honest height",
            Duration::from_secs(60),
            || n2.status()["best_height"] == n1.status()["best_height"],
        );

        println!("victim pid {victim_pid} unchanged; counters (before -> after, delta):");
        for ((key, pre), (_, post)) in before.iter().zip(after.iter()) {
            println!("  {key}: {pre} -> {post} (+{})", post.saturating_sub(*pre));
        }
        let delta = |key: &str| {
            let index = before.iter().position(|(name, _)| name == key).unwrap();
            after[index].1.saturating_sub(before[index].1)
        };
        assert!(
            delta("generic_getblock_registrations_committed_total") > 0,
            "no dependency GetBlock registration on the victim"
        );
        assert!(
            delta("generic_getblock_registrations_consumed_total") > 0,
            "no registered dependency response consumed on the victim"
        );
        assert!(
            delta("generic_getblock_exempt_saturated_deliveries_total") > 0,
            "the recovered dependency was not delivered through the saturation exemption"
        );
        let shed = after[0].1.saturating_sub(before[0].1);
        assert!(
            shed > 0,
            "no shedding observed: the flood did not saturate the budget"
        );
        // #1757: what the victim shed it no longer forwards to n1.
        assert!(
            delta("gossip_relay_withheld_total") > 0,
            "the victim withheld nothing: shed flood was still relayed"
        );

        // State equivalence against an independent replay: read the
        // victim's materialized state over RPC, then stop the miner and
        // replay its persisted honest blocks with pulsedag-core alone.
        // A busy node answers `/status` without the root for a moment.
        let mut victim_root = Value::Null;
        wait_until(
            "victim reports its state root",
            Duration::from_secs(60),
            || {
                victim_root = n2.status()["ordered_dag_state_root"].clone();
                !victim_root.is_null()
            },
        );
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
        let spent_by = |txid: &str| {
            victim_utxos
                .as_array()
                .unwrap()
                .iter()
                .filter(|utxo| utxo["outpoint"]["txid"] == txid)
                .count()
        };
        assert_eq!(spent_by(&first_transfer.txid), 3, "first transfer outputs");
        assert_eq!(spent_by(&second_transfer.txid), 1, "second transfer output");
        println!(
            "signed transfers {} and {} in the victim's state",
            &first_transfer.txid[..16],
            &second_transfer.txid[..16]
        );
        n2.stop();
    });
    if std::env::var_os("PULSEDAG_E2E_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&dir);
    }
}
