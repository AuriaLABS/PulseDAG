#![no_main]

use libfuzzer_sys::fuzz_target;
use pulsedag_p2p::messages::decode_network_message_with_capabilities_v1;

// Exercise the actual streaming wire decoder, not a surrogate serde type.
// Acceptance does not imply authorization or a state transition.
fuzz_target!(|data: &[u8]| {
    let _ = decode_network_message_with_capabilities_v1(data);
});
