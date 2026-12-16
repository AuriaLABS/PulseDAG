//! Signed local identity for the opt-in PulseHash startup study.

use crate::{
    hybrid_authorization::{verify_hybrid, HybridAuthSignature},
    ChainBindingV3,
};

const DOMAIN: &[u8] = b"PulseDAG/PulseHash/startup-pin-study/v1";

/// Expected identity from trusted local inputs, before reading any peer data.
pub struct StartupPin {
    binding: ChainBindingV3,
    payload: Vec<u8>,
}

impl StartupPin {
    /// The chain ID must be the canonical 64-character effective ID.
    pub fn new(
        binding: ChainBindingV3,
        algorithm_digest: [u8; 32],
        config_digest: [u8; 32],
    ) -> Option<Self> {
        let chain = binding.chain_id();
        if chain.len() != 64
            || !chain
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        let chain_bytes = hex::decode(chain).ok()?;
        let mut payload = DOMAIN.to_vec();
        payload.extend(algorithm_digest);
        payload.extend(config_digest);
        payload.extend(chain_bytes);
        payload.extend(binding.genesis_hash());
        Some(Self { binding, payload })
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Require exact local identity and both signatures from locally pinned keys.
    pub fn authenticate(
        &self,
        supplied: &[u8],
        ed25519: &[u8; 32],
        ml_dsa_65: &[u8],
        signature: &HybridAuthSignature,
    ) -> Option<AuthenticatedStartup<'_>> {
        (supplied == self.payload() && verify_hybrid(ed25519, ml_dsa_65, supplied, signature))
            .then_some(AuthenticatedStartup {
                binding: &self.binding,
            })
    }
}

/// A verified local binding. Its fields can only be obtained by authentication.
pub struct AuthenticatedStartup<'a> {
    binding: &'a ChainBindingV3,
}

impl AuthenticatedStartup<'_> {
    pub fn binding(&self) -> &ChainBindingV3 {
        self.binding
    }
}
