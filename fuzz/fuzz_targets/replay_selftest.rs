#![no_main]

use libfuzzer_sys::fuzz_target;

// Test-only target that produces evidence for fuzz/replay_regressions.sh. It is
// not part of the smoke matrix or scheduled campaigns.
//
// Input layout: 8-byte little-endian total input length, then any payload.
// - A replayed input whose length differs from the declared length panics, so
//   any truncation (or extension) of a regression file fails the replay.
// - An input of at least 1 MiB whose final byte is 0xA5 panics, so a crash
//   reachable only through the complete large input must fail the replay.
fuzz_target!(|data: &[u8]| {
    if data.len() < 8 {
        return;
    }
    let declared = u64::from_le_bytes(data[..8].try_into().expect("8-byte header"));
    assert_eq!(
        declared,
        data.len() as u64,
        "replayed input was truncated or extended"
    );
    if data.len() >= 1 << 20 && data[data.len() - 1] == 0xA5 {
        panic!("replay self-test crash marker reached");
    }
});
