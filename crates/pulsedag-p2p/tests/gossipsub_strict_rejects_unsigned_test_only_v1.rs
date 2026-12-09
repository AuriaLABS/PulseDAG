//! Evidence-only real TCP/Noise Gossipsub check of message validation.
//! A publisher sends messages with no author, sequence number or signature.
//! With the production receiver configuration (`Strict`, mirroring
//! `pulsedag_gossipsub_config`) they must not be delivered; with the previous
//! `Permissive` configuration they were. No deployed network or production
//! switch.

use libp2p::futures::StreamExt;
use libp2p::gossipsub::{self, MessageAuthenticity, ValidationMode};
use libp2p::multiaddr::Protocol;
use libp2p::swarm::SwarmEvent;
use libp2p::{identity, PeerId, Swarm, SwarmBuilder};
use std::time::Duration;

const TOPIC_NAME: &str = "offline-unsigned-gossip-validation";

type GossipSwarm = Swarm<gossipsub::Behaviour>;

fn gossip_swarm(
    key: identity::Keypair,
    authenticity: MessageAuthenticity,
    validation_mode: ValidationMode,
    topic: &gossipsub::IdentTopic,
) -> GossipSwarm {
    let mut config = gossipsub::ConfigBuilder::default();
    config.validation_mode(validation_mode);
    let gossip = gossipsub::Behaviour::new(
        authenticity,
        config.build().expect("valid real Gossipsub config"),
    )
    .expect("Gossipsub behaviour");
    let mut swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(
            libp2p::tcp::Config::default(),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        )
        .expect("real TCP/Noise/Yamux loopback")
        .with_behaviour(|_| gossip)
        .expect("actual Gossipsub Swarm")
        .build();
    swarm.behaviour_mut().subscribe(topic).expect("local topic");
    swarm
}

/// Connect an anonymous publisher to a signed receiver using
/// `receiver_mode`, publish unsigned messages for `observe` once both sides
/// are subscribed, and report whether the receiver delivered any.
async fn unsigned_message_delivered(receiver_mode: ValidationMode, observe: Duration) -> bool {
    let topic = gossipsub::IdentTopic::new(TOPIC_NAME);
    let publisher_key = identity::Keypair::generate_ed25519();
    let receiver_key = identity::Keypair::generate_ed25519();
    let receiver_id = PeerId::from(receiver_key.public());
    // An anonymous publisher cannot run Strict itself; Permissive lets it
    // publish messages with no author, sequence number or signature.
    let mut publisher = gossip_swarm(
        publisher_key,
        MessageAuthenticity::Anonymous,
        ValidationMode::Permissive,
        &topic,
    );
    let mut receiver = gossip_swarm(
        receiver_key.clone(),
        MessageAuthenticity::Signed(receiver_key),
        receiver_mode,
        &topic,
    );

    receiver
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .expect("ephemeral localhost only");
    let mut publisher_saw_sub = false;
    let mut receiver_saw_sub = false;
    let mut publishing_since: Option<tokio::time::Instant> = None;
    let mut publish_attempts = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(250));

    loop {
        tokio::select! {
            event = receiver.select_next_some() => match event {
                SwarmEvent::NewListenAddr { address, .. } => {
                    publisher
                        .dial(address.with(Protocol::P2p(receiver_id)))
                        .expect("dial receiver via local Noise");
                }
                SwarmEvent::Behaviour(gossipsub::Event::Subscribed { topic, .. })
                    if topic.as_str() == TOPIC_NAME =>
                {
                    receiver_saw_sub = true;
                }
                SwarmEvent::Behaviour(gossipsub::Event::Message { message, .. }) => {
                    assert!(message.source.is_none(), "publisher is anonymous");
                    return true;
                }
                _ => {}
            },
            event = publisher.select_next_some() => {
                if let SwarmEvent::Behaviour(gossipsub::Event::Subscribed { topic, .. }) = event {
                    if topic.as_str() == TOPIC_NAME {
                        publisher_saw_sub = true;
                    }
                }
            },
            _ = tick.tick() => {
                if publisher_saw_sub && receiver_saw_sub {
                    let started = *publishing_since.get_or_insert_with(tokio::time::Instant::now);
                    if started.elapsed() >= observe {
                        assert!(publish_attempts > 0, "the publisher must have published");
                        return false;
                    }
                    publish_attempts += 1;
                    // Anonymous messages share one message id, so repeats are
                    // reported as duplicates; any accepted publish suffices.
                    let _ = publisher
                        .behaviour_mut()
                        .publish(topic.clone(), format!("unsigned:{publish_attempts}").into_bytes());
                }
            },
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn strict_receiver_rejects_unsigned_gossip_that_permissive_delivered() {
    tokio::time::timeout(Duration::from_secs(60), async {
        assert!(
            unsigned_message_delivered(ValidationMode::Permissive, Duration::from_secs(10)).await,
            "control: the previous Permissive mode delivers unsigned gossip"
        );
        assert!(
            !unsigned_message_delivered(ValidationMode::Strict, Duration::from_secs(4)).await,
            "the production Strict mode must reject unsigned gossip"
        );
    })
    .await
    .expect("unsigned gossip validation check timed out");
}
