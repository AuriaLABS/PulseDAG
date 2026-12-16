//! Evidence-only real TCP/Noise Gossipsub check (#1683): with the production
//! configuration, the largest blocks the consensus size budget allows are
//! published and delivered inside both block envelopes (`NewBlock` and the
//! generic GetBlock answer `BlockData`), and so is a block above the old
//! 64 KiB libp2p default. No deployed network or production switch.

use libp2p::futures::StreamExt;
use libp2p::gossipsub::{self, MessageAuthenticity};
use libp2p::multiaddr::Protocol;
use libp2p::swarm::SwarmEvent;
use libp2p::{identity, PeerId, Swarm, SwarmBuilder};
use pulsedag_core::block_size::{
    block_budget_prefix_len, validate_block_size_budget, MAX_BLOCK_WIRE_JSON_BYTES,
};
use pulsedag_core::types::{Block, BlockHeader, OutPoint, Transaction, TxInput, TxOutput};
use pulsedag_p2p::messages::NetworkMessage;
use pulsedag_p2p::pulsedag_gossipsub_config;
use std::time::Duration;

const TOPIC: &str = "testnet-blocks";

fn swarm(key: identity::Keypair) -> Swarm<gossipsub::Behaviour> {
    let behaviour = gossipsub::Behaviour::new(
        MessageAuthenticity::Signed(key.clone()),
        pulsedag_gossipsub_config(),
    )
    .expect("Gossipsub behaviour");
    SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(
            libp2p::tcp::Config::default(),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        )
        .expect("real TCP/Noise/Yamux loopback")
        .with_behaviour(|_| behaviour)
        .expect("actual Gossipsub Swarm")
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(30)))
        .build()
}

fn header() -> BlockHeader {
    BlockHeader {
        version: 1,
        parents: vec!["ab".repeat(32)],
        timestamp: 1_700_000_000,
        difficulty: 0x207f_ffff,
        nonce: u64::MAX,
        merkle_root: "cd".repeat(32),
        state_root: "ef".repeat(32),
        blue_score: u64::MAX,
        height: u64::MAX,
    }
}

/// Fill a block up to the consensus budget with `make`.
fn budget_block(make: impl Fn(u64) -> Transaction) -> Block {
    let mut block = Block {
        hash: "00".repeat(32),
        header: header(),
        transactions: Vec::new(),
    };
    loop {
        let next = make(block.transactions.len() as u64);
        if block_budget_prefix_len(&block, std::slice::from_ref(&next)) == 0 {
            break;
        }
        block.transactions.push(next);
    }
    validate_block_size_budget(&block).expect("within budget");
    block
}

/// Inputs with empty strings and maximal numbers: the most JSON per
/// consensus byte.
fn json_heavy(i: u64) -> Transaction {
    Transaction {
        txid: String::new(),
        version: u32::MAX,
        inputs: (0..64)
            .map(|_| TxInput {
                previous_output: OutPoint {
                    txid: String::new(),
                    index: u32::MAX,
                },
                public_key: String::new(),
                signature: String::new(),
            })
            .collect(),
        outputs: Vec::new(),
        fee: u64::MAX,
        nonce: i,
    }
}

fn typical(i: u64) -> Transaction {
    Transaction {
        txid: format!("{i:064x}"),
        version: 1,
        inputs: vec![TxInput {
            previous_output: OutPoint {
                txid: format!("{:064x}", i + 1),
                index: 0,
            },
            public_key: "ab".repeat(32),
            signature: "12".repeat(64),
        }],
        outputs: vec![
            TxOutput {
                address: "pulse1".to_string() + &"cd".repeat(20),
                amount: 1_000_000 + i,
            },
            TxOutput {
                address: "pulse1".to_string() + &"ef".repeat(20),
                amount: 5_000,
            },
        ],
        fee: 100,
        nonce: i,
    }
}

fn envelopes(block: &Block) -> Vec<Vec<u8>> {
    vec![
        serde_json::to_vec(&NetworkMessage::NewBlock {
            chain_id: "testnet".into(),
            block: block.clone(),
        })
        .unwrap(),
        serde_json::to_vec(&NetworkMessage::BlockData {
            chain_id: "testnet".into(),
            block: Some(block.clone()),
            request_id: Some("r".repeat(64)),
            request_hash: Some(block.hash.clone()),
        })
        .unwrap(),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn consensus_max_blocks_are_published_and_delivered() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let topic = gossipsub::IdentTopic::new(TOPIC);
        let (key_a, key_b) = (
            identity::Keypair::generate_ed25519(),
            identity::Keypair::generate_ed25519(),
        );
        let b_id = PeerId::from(key_b.public());
        let (mut a, mut b) = (swarm(key_a), swarm(key_b));
        a.behaviour_mut().subscribe(&topic).unwrap();
        b.behaviour_mut().subscribe(&topic).unwrap();
        b.listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap()).unwrap();
        loop {
            tokio::select! {
                event = b.select_next_some() => if let SwarmEvent::NewListenAddr { address, .. } = event {
                    a.dial(address.with(Protocol::P2p(b_id))).unwrap();
                },
                event = a.select_next_some() => if let SwarmEvent::Behaviour(gossipsub::Event::Subscribed { .. }) = event {
                    break;
                },
            }
        }

        let typical_block = budget_block(typical);
        let heavy_block = budget_block(json_heavy);
        let mut payloads = Vec::new();
        for block in [&typical_block, &heavy_block] {
            payloads.extend(envelopes(block));
        }
        // Above the old 64 KiB default, and the heaviest near the bound.
        assert!(payloads.iter().all(|p| p.len() > 64 * 1024));
        let largest = payloads.iter().map(Vec::len).max().unwrap();
        assert!(largest > MAX_BLOCK_WIRE_JSON_BYTES / 2, "fixture reaches the bound region");
        assert!(largest <= MAX_BLOCK_WIRE_JSON_BYTES + 64 * 1024);

        for payload in &payloads {
            a.behaviour_mut()
                .publish(topic.clone(), payload.clone())
                .expect("publish within the gossip limit");
        }
        let mut delivered = Vec::new();
        while delivered.len() < payloads.len() {
            tokio::select! {
                event = b.select_next_some() => if let SwarmEvent::Behaviour(gossipsub::Event::Message { message, .. }) = event {
                    delivered.push(message.data);
                },
                _ = a.select_next_some() => {},
            }
        }
        for payload in &payloads {
            assert!(delivered.contains(payload));
        }
    })
    .await
    .expect("max block delivery check timed out");
}
