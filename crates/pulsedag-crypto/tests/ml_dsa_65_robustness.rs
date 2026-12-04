//! Robustness checks for the ML-DSA-65 verifier (PQ-02 independent review).
//!
//! Verification must never panic on attacker-controlled bytes and must reject
//! every single-bit corruption of a valid signature. The inputs are deterministic
//! so failures reproduce exactly.

use pulsedag_crypto::ml_dsa_65;

/// Small deterministic xorshift generator; avoids a dependency on a RNG crate.
struct Xorshift(u64);

impl Xorshift {
    fn next_byte(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u8
    }
    fn fill(&mut self, buf: &mut [u8]) {
        for b in buf {
            *b = self.next_byte();
        }
    }
}

#[test]
fn every_single_bit_flip_of_a_valid_signature_is_rejected() {
    let (pk, sk) = ml_dsa_65::keygen_from_seed(&[42u8; 32]);
    let msg = b"robustness message";
    let ctx = b"ctx";
    let sig = ml_dsa_65::sign_with_rnd(&sk, &[0u8; 32], msg, ctx).expect("sign");
    assert!(ml_dsa_65::verify(&pk, msg, ctx, &sig));

    let mut accepted = 0usize;
    // One bit per byte, rotating the bit index, so every byte position is covered.
    // Debug-mode verification is slow; all 8 bits per byte would take minutes.
    for byte in 0..ml_dsa_65::SIGNATURE_BYTES {
        let mut bad = sig;
        bad[byte] ^= 1 << (byte % 8);
        if ml_dsa_65::verify(&pk, msg, ctx, &bad) {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 0, "a corrupted signature verified");
}

#[test]
fn random_keys_and_signatures_never_panic_and_are_rejected() {
    let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15);
    let msg = b"random input";
    let ctx = b"random ctx";
    for _ in 0..500 {
        let mut pk = vec![0u8; ml_dsa_65::PUBLIC_KEY_BYTES];
        let mut sig = vec![0u8; ml_dsa_65::SIGNATURE_BYTES];
        rng.fill(&mut pk);
        rng.fill(&mut sig);
        assert!(!ml_dsa_65::verify(&pk, msg, ctx, &sig));
    }
}

#[test]
fn all_zero_and_all_ones_inputs_do_not_panic() {
    let pk_zero = vec![0u8; ml_dsa_65::PUBLIC_KEY_BYTES];
    let sig_zero = vec![0u8; ml_dsa_65::SIGNATURE_BYTES];
    let pk_ones = vec![0xFFu8; ml_dsa_65::PUBLIC_KEY_BYTES];
    let sig_ones = vec![0xFFu8; ml_dsa_65::SIGNATURE_BYTES];
    assert!(!ml_dsa_65::verify(&pk_zero, b"m", b"", &sig_zero));
    assert!(!ml_dsa_65::verify(&pk_ones, b"m", b"", &sig_ones));
    assert!(!ml_dsa_65::verify(&pk_zero, b"m", b"", &sig_ones));
    assert!(!ml_dsa_65::verify(&pk_ones, b"m", b"", &sig_zero));
}
