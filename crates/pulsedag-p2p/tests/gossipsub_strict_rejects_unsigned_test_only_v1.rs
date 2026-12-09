//! Evidence-only real TCP/Noise Gossipsub check of message validation.
//!
//! Topology: `signer -- relay -- receiver`. The relay publishes messages with
//! no author, sequence number or signature (`MessageAuthenticity::Anonymous`),
//! and it also forwards validly signed messages published by the signer.
//! Both kinds therefore reach the receiver over the same relay -> receiver
//! connection. The signed messages are only published after at least one
//! unsigned publish succeeded, so a delivered signed message proves that the
//! connection carried the earlier unsigned traffic to the receiver.
//!
//! With the production receiver configuration (`Strict`, mirroring
//! `pulsedag_gossipsub_config`) the unsigned messages must be dropped while
//! the signed ones are delivered; with the previous `Permissive`
//! configuration the unsigned ones were delivered too. No deployed network or
//! production switch.

use libp2p::futures::StreamExt;
use libp2p::gossipsub::{self, MessageAuthenticity, ValidationMode};
use libp2p::multiaddr::Protocol;
use libp2p::swarm::SwarmEvent;
use libp2p::{identity, Multiaddr, PeerId, Swarm, SwarmBuilder};
use std::time::Duration;

const TOPIC_NAME: &str = "offline-unsigned-gossip-validation";
const UNSIGNED_PREFIX: &str = "unsigned:";
const SIGNED_PREFIX: &str = "signed:";
/// Time to keep observing the receiver after the first signed delivery, so
/// any unsigned message still queued behind it would also be seen.
const GRACE: Duration = Duration::from_secs(1);
/// Upper bound for one run; a run that has not delivered a signed message by
/// then reports `signed_delivered = false` and the assertions fail.
const RUN_LIMIT: Duration = Duration::from_secs(25);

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

#[derive(Debug, Default)]
struct Outcome {
    /// Unsigned publishes the relay accepted locally (`publish` returned Ok).
    unsigned_publish_ok: usize,
    /// The receiver delivered at least one unsigned message.
    unsigned_delivered: bool,
    /// The receiver delivered a signed message published after the first
    /// successful unsigned publish.
    signed_delivered: bool,
}

#[derive(Default)]
struct Subscriptions {
    receiver_sees_relay: bool,
    relay_sees_receiver: bool,
    relay_sees_signer: bool,
    signer_sees_relay: bool,
}

impl Subscriptions {
    fn ready(&self) -> bool {
        self.receiver_sees_relay
            && self.relay_sees_receiver
            && self.relay_sees_signer
            && self.signer_sees_relay
    }
}

fn subscribed_to_topic(event: &SwarmEvent<gossipsub::Event>) -> bool {
    matches!(
        event,
        SwarmEvent::Behaviour(gossipsub::Event::Subscribed { topic, .. })
            if topic.as_str() == TOPIC_NAME
    )
}

fn local_addr(event: &SwarmEvent<gossipsub::Event>) -> Option<Multiaddr> {
    match event {
        SwarmEvent::NewListenAddr { address, .. } => Some(address.clone()),
        _ => None,
    }
}

async fn run(receiver_mode: ValidationMode) -> Outcome {
    let topic = gossipsub::IdentTopic::new(TOPIC_NAME);
    let receiver_key = identity::Keypair::generate_ed25519();
    let relay_key = identity::Keypair::generate_ed25519();
    let signer_key = identity::Keypair::generate_ed25519();
    let receiver_id = PeerId::from(receiver_key.public());
    let relay_id = PeerId::from(relay_key.public());
    let signer_id = PeerId::from(signer_key.public());

    let mut receiver = gossip_swarm(
        receiver_key.clone(),
        MessageAuthenticity::Signed(receiver_key),
        receiver_mode,
        &topic,
    );
    // An anonymous publisher cannot run Strict itself; Permissive lets it
    // publish unsigned messages and still validate and forward signed ones.
    let mut relay = gossip_swarm(
        relay_key,
        MessageAuthenticity::Anonymous,
        ValidationMode::Permissive,
        &topic,
    );
    let mut signer = gossip_swarm(
        signer_key.clone(),
        MessageAuthenticity::Signed(signer_key),
        ValidationMode::Strict,
        &topic,
    );

    receiver
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .expect("ephemeral localhost only");
    relay
        .listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .expect("ephemeral localhost only");

    let mut subs = Subscriptions::default();
    let mut outcome = Outcome::default();
    let mut signed_published = 0usize;
    let mut done_at: Option<tokio::time::Instant> = None;
    let deadline = tokio::time::Instant::now() + RUN_LIMIT;
    let mut tick = tokio::time::interval(Duration::from_millis(250));

    loop {
        tokio::select! {
            event = receiver.select_next_some() => {
                if let Some(address) = local_addr(&event) {
                    relay
                        .dial(address.with(Protocol::P2p(receiver_id)))
                        .expect("relay dials receiver via local Noise");
                } else if subscribed_to_topic(&event) {
                    subs.receiver_sees_relay = true;
                } else if let SwarmEvent::Behaviour(gossipsub::Event::Message { message, .. }) = event {
                    if message.data.starts_with(UNSIGNED_PREFIX.as_bytes()) {
                        assert!(message.source.is_none(), "relay publishes anonymously");
                        outcome.unsigned_delivered = true;
                    } else if message.data.starts_with(SIGNED_PREFIX.as_bytes()) {
                        assert_eq!(message.source, Some(signer_id), "signed by the signer");
                        if !outcome.signed_delivered {
                            outcome.signed_delivered = true;
                            done_at = Some(tokio::time::Instant::now() + GRACE);
                        }
                    }
                }
            },
            event = relay.select_next_some() => {
                if let Some(address) = local_addr(&event) {
                    signer
                        .dial(address.with(Protocol::P2p(relay_id)))
                        .expect("signer dials relay via local Noise");
                } else if let SwarmEvent::Behaviour(gossipsub::Event::Subscribed { peer_id, topic }) = &event {
                    if topic.as_str() == TOPIC_NAME {
                        if *peer_id == receiver_id {
                            subs.relay_sees_receiver = true;
                        } else if *peer_id == signer_id {
                            subs.relay_sees_signer = true;
                        }
                    }
                }
            },
            event = signer.select_next_some() => {
                if subscribed_to_topic(&event) {
                    subs.signer_sees_relay = true;
                }
            },
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                if done_at.is_some_and(|at| now >= at) || now >= deadline {
                    return outcome;
                }
                if !subs.ready() {
                    continue;
                }
                // Anonymous messages carry no sequence number, so they share
                // one message id and repeats are refused locally as
                // duplicates; only the first successful publish is sent. Keep
                // trying until one succeeds (e.g. once the mesh has formed).
                if outcome.unsigned_publish_ok == 0 {
                    let unsigned = format!("{UNSIGNED_PREFIX}{}", signed_published);
                    if relay
                        .behaviour_mut()
                        .publish(topic.clone(), unsigned.into_bytes())
                        .is_ok()
                    {
                        outcome.unsigned_publish_ok += 1;
                    }
                    continue;
                }
                // Only after an unsigned message was handed to the
                // relay -> receiver connection: publish signed messages that
                // reach the receiver over that same connection.
                signed_published += 1;
                let _ = signer.behaviour_mut().publish(
                    topic.clone(),
                    format!("{SIGNED_PREFIX}{signed_published}").into_bytes(),
                );
            },
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn strict_receiver_rejects_unsigned_gossip_that_permissive_delivered() {
    tokio::time::timeout(Duration::from_secs(90), async {
        let permissive = run(ValidationMode::Permissive).await;
        assert!(
            permissive.unsigned_publish_ok > 0,
            "control: no unsigned publish succeeded: {permissive:?}"
        );
        assert!(
            permissive.signed_delivered,
            "control: relay connection did not deliver signed gossip: {permissive:?}"
        );
        assert!(
            permissive.unsigned_delivered,
            "control: the previous Permissive mode delivers unsigned gossip: {permissive:?}"
        );

        let strict = run(ValidationMode::Strict).await;
        assert!(
            strict.unsigned_publish_ok > 0,
            "no unsigned publish succeeded, so the Strict run proves nothing: {strict:?}"
        );
        assert!(
            strict.signed_delivered,
            "liveness: the same relay connection must deliver signed gossip under Strict: {strict:?}"
        );
        assert!(
            !strict.unsigned_delivered,
            "the production Strict mode must reject unsigned gossip: {strict:?}"
        );
    })
    .await
    .expect("unsigned gossip validation check timed out");
}
