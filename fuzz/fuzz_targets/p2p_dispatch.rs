#![no_main]
//! Real inbound P2P dispatch (ENG-02, #1622): sequences of untrusted wire
//! messages from several peers through
//! `dispatch_network_message_with_transport_peer` on one shared state.
//!
//! Input: steps of `[mode, peers, a, b, payload...]`, where the payload
//! length is `a | b << 8` (capped by the remaining input).
//! - mode % 3 == 0: the payload is raw wire bytes;
//! - mode % 3 == 1: a seed message (picked by the first payload byte) with
//!   the rest of the payload applied as `(offset, byte)` patches;
//! - mode % 3 == 2: the picked seed re-bound to another chain.
//!
//! Every step must emit at most one inbound event; undecodable bytes must not
//! emit events or change known blocks or seen message ids; known blocks never
//! shrink; messages for another chain are ignored entirely.
use libfuzzer_sys::fuzz_target;
use pulsedag_p2p::fuzz_dispatch::{
    check_foreign_chain, check_invariants, seed_messages, DispatchHarness,
};
use std::sync::OnceLock;

const CHAIN: &str = "pulsedag-fuzz-dispatch";
const FOREIGN: &str = "pulsedag-fuzz-foreign";
const PEERS: [Option<&str>; 4] = [Some("peerA"), Some("peerB"), Some("peerC"), None];
const MAX_STEPS: usize = 64;

fn seeds() -> &'static Vec<Vec<u8>> {
    static SEEDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    SEEDS.get_or_init(|| seed_messages(CHAIN))
}

fn foreign_seeds() -> &'static Vec<Vec<u8>> {
    static SEEDS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    SEEDS.get_or_init(|| seed_messages(FOREIGN))
}

fuzz_target!(|data: &[u8]| {
    let mut harness = DispatchHarness::default();
    let mut rest = data;
    for _ in 0..MAX_STEPS {
        let [mode, peers, a, b, tail @ ..] = rest else {
            break;
        };
        let len = (usize::from(*a) | usize::from(*b) << 8).min(tail.len());
        let (payload, next) = tail.split_at(len);
        rest = next;
        let source = PEERS[usize::from(*peers & 3)];
        let transport = PEERS[usize::from((*peers >> 2) & 3)];
        match mode % 3 {
            0 => {
                let observation = harness.dispatch(CHAIN, payload, source, transport);
                check_invariants(&observation);
            }
            1 => {
                let Some((&pick, patches)) = payload.split_first() else {
                    continue;
                };
                let mut bytes = seeds()[usize::from(pick) % seeds().len()].clone();
                for patch in patches.chunks_exact(2) {
                    let at = usize::from(patch[0]) * bytes.len() / 256;
                    if at < bytes.len() {
                        bytes[at] = patch[1];
                    }
                }
                let observation = harness.dispatch(CHAIN, &bytes, source, transport);
                check_invariants(&observation);
            }
            _ => {
                let pick = payload.first().copied().unwrap_or(0);
                let bytes = &foreign_seeds()[usize::from(pick) % foreign_seeds().len()];
                let observation = harness.dispatch(CHAIN, bytes, source, transport);
                check_foreign_chain(&observation);
            }
        }
    }
});
