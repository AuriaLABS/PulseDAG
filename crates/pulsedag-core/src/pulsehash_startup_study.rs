//! Signed local identity for the opt-in PulseHash startup study.

use crate::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    hybrid_authorization::{verify_hybrid, HybridAuthSignature},
    pow_v3::K32_SETTLEMENT_CHAIN,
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

// A separate signed-message domain, not a second network protocol. The
// generic v1 pin above remains for historical comparison fixtures.
const D8_DOMAIN: &[u8] = b"PulseDAG/PulseHash/startup-pin-d8-study/v1";
const D8_SPEC: &str = "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783";
const D8_WORK: &str = "aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6";

/// The D=8 rules that count blue blocks, docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt.
const D8_BLUE_WORK: &str = "bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c";

/// Locally configured matrix/Q64/D=8 study pin. The effective chain ID and
/// config digest still come from a trusted local candidate, not a peer.
pub struct D8StartupPin {
    binding: ChainBindingV3,
    payload: Vec<u8>,
    counts_blue: bool,
}

impl D8StartupPin {
    pub fn new(
        binding: ChainBindingV3,
        algorithm_digest: [u8; 32],
        work_rule_digest: [u8; 32],
        config_digest: [u8; 32],
        genesis_timestamp_ns: u64,
    ) -> Option<Self> {
        let chain = binding.chain_id();
        let counts_blue = hex::encode(work_rule_digest) == D8_BLUE_WORK;
        if chain.len() != 64
            || !chain
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            || hex::encode(algorithm_digest) != D8_SPEC
            // The settlement chain has always one rule; see `counts_blue_blocks`.
            || !(counts_blue || hex::encode(work_rule_digest) == D8_WORK)
            || chain == K32_SETTLEMENT_CHAIN && !counts_blue
            || config_digest == [0; 32]
        {
            return None;
        }
        let genesis = dormant_native_genesis_envelope_v3_ns(chain, genesis_timestamp_ns).ok()?;
        if genesis.hash != hex::encode(binding.genesis_hash()) {
            return None;
        }
        let mut payload = D8_DOMAIN.to_vec();
        payload.extend(algorithm_digest);
        payload.extend(work_rule_digest);
        payload.extend(config_digest);
        payload.extend(hex::decode(chain).ok()?);
        payload.extend(binding.genesis_hash());
        payload.extend(genesis_timestamp_ns.to_le_bytes());
        Some(Self {
            binding,
            payload,
            counts_blue,
        })
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// The caller must obtain BOTH authority keys from the trusted local pin.
    /// No legacy signed-message domain or work-rule substitution is accepted.
    pub fn authenticate(
        &self,
        supplied: &[u8],
        ed25519: &[u8; 32],
        ml_dsa_65: &[u8],
        signature: &HybridAuthSignature,
    ) -> Option<AuthenticatedD8Startup<'_>> {
        (supplied == self.payload() && verify_hybrid(ed25519, ml_dsa_65, supplied, signature))
            .then_some(AuthenticatedD8Startup {
                binding: &self.binding,
                payload: self.payload(),
                counts_blue: self.counts_blue,
            })
    }
}

/// Capability specific to the approved proof study. It establishes local
/// identity only; it is not economic admission, a release manifest, or GO.
pub struct AuthenticatedD8Startup<'a> {
    binding: &'a ChainBindingV3,
    payload: &'a [u8],
    counts_blue: bool,
}

impl AuthenticatedD8Startup<'_> {
    pub fn binding(&self) -> &ChainBindingV3 {
        self.binding
    }

    /// Whether the signed work rules count blue blocks, as GD-08 histories require, or only
    /// the selected chain, as the older bounded studies do.
    pub fn counts_blue_blocks(&self) -> bool {
        self.counts_blue
    }

    /// The exact locally authenticated domain, algorithm, work, configuration,
    /// chain and genesis payload. This is not a public-release authorization.
    pub fn payload(&self) -> &[u8] {
        self.payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hybrid_authorization::sign_hybrid, ml_dsa_65};
    use ed25519_dalek::SigningKey;
    use sha2::{Digest, Sha256};

    const TIME: u64 = 1_800_000_000_000_000_001;
    const CONFIG: [u8; 32] = [3; 32];

    fn digest(value: &str) -> [u8; 32] {
        hex::decode(value).unwrap().try_into().unwrap()
    }

    fn binding(time: u64) -> ChainBindingV3 {
        let chain = "ac".repeat(32);
        let genesis = dormant_native_genesis_envelope_v3_ns(&chain, time).unwrap();
        ChainBindingV3::new(chain, digest(&genesis.hash)).unwrap()
    }

    #[test]
    fn d8_pin_requires_selected_digests_and_canonical_genesis() {
        let spec = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
        let work = include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt");
        assert_eq!(
            hex::encode(Sha256::digest(spec.replace("\r\n", "\n").as_bytes())),
            D8_SPEC
        );
        assert_eq!(
            hex::encode(Sha256::digest(work.replace("\r\n", "\n").as_bytes())),
            D8_WORK
        );
        let spec = digest(D8_SPEC);
        let work = digest(D8_WORK);
        let local = binding(TIME);
        assert!(D8StartupPin::new(local.clone(), spec, work, CONFIG, TIME).is_some());
        let blue = D8StartupPin::new(local.clone(), spec, digest(D8_BLUE_WORK), CONFIG, TIME);
        assert!(blue.is_some_and(|pin| pin.counts_blue && pin.payload().len() == 210));
        // The settlement chain cannot be opened under the older rule.
        let genesis = dormant_native_genesis_envelope_v3_ns(K32_SETTLEMENT_CHAIN, TIME).unwrap();
        let settlement = ChainBindingV3::new(K32_SETTLEMENT_CHAIN, digest(&genesis.hash)).unwrap();
        assert!(D8StartupPin::new(settlement.clone(), spec, work, CONFIG, TIME).is_none());
        assert!(D8StartupPin::new(settlement, spec, digest(D8_BLUE_WORK), CONFIG, TIME).is_some());
        assert!(D8StartupPin::new(local.clone(), [4; 32], work, CONFIG, TIME).is_none());
        assert!(D8StartupPin::new(local.clone(), spec, [4; 32], CONFIG, TIME).is_none());
        assert!(D8StartupPin::new(local.clone(), spec, work, [0; 32], TIME).is_none());
        assert!(D8StartupPin::new(local.clone(), spec, work, CONFIG, 0).is_none());
        assert!(D8StartupPin::new(local, spec, work, CONFIG, TIME + 1).is_none());
        assert!(D8StartupPin::new(binding(TIME + 1), spec, work, CONFIG, TIME).is_none());
    }

    #[test]
    fn d8_pin_requires_both_signatures_for_every_bound_field() {
        let local = binding(TIME);
        let spec = digest(D8_SPEC);
        let work = digest(D8_WORK);
        let pin = D8StartupPin::new(local.clone(), spec, work, CONFIG, TIME).unwrap();
        // Independent Python header encoder and SHA-256 framing pin.
        assert_eq!(pin.payload().len(), 210);
        assert_eq!(
            hex::encode(Sha256::digest(pin.payload())),
            "50fece3271b2dc6742cbaf5ff727451f85b3376065c874ba691a7107ebf8fdeb"
        );
        let ed_seed = [73; 32];
        let ed = SigningKey::from_bytes(&ed_seed).verifying_key().to_bytes();
        let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
        let sign = |payload: &[u8]| sign_hybrid(&ed_seed, &secret, payload).unwrap();
        let signature = sign(pin.payload());
        let authenticated = pin
            .authenticate(pin.payload(), &ed, &pq, &signature)
            .unwrap();
        assert_eq!(authenticated.binding().chain_id(), local.chain_id());
        assert_eq!(authenticated.binding().genesis_hash(), local.genesis_hash());
        assert_eq!(authenticated.payload(), pin.payload());

        // Re-sign all substituted fields with the VALID authority. Equality
        // with the independent local pin must still fail before verification.
        for offset in [
            0,
            D8_DOMAIN.len(),
            D8_DOMAIN.len() + 32,
            D8_DOMAIN.len() + 64,
            D8_DOMAIN.len() + 96,
            D8_DOMAIN.len() + 128,
            D8_DOMAIN.len() + 160,
        ] {
            let mut changed = pin.payload().to_vec();
            changed[offset] ^= 1;
            assert!(pin
                .authenticate(&changed, &ed, &pq, &sign(&changed))
                .is_none());
        }
        let old = StartupPin::new(local, spec, CONFIG).unwrap();
        assert!(pin
            .authenticate(old.payload(), &ed, &pq, &sign(old.payload()))
            .is_none());
        let mut broken = signature.clone();
        broken.ed25519[0] ^= 1;
        assert!(pin.authenticate(pin.payload(), &ed, &pq, &broken).is_none());
        let mut broken = signature;
        broken.ml_dsa_65[0] ^= 1;
        assert!(pin.authenticate(pin.payload(), &ed, &pq, &broken).is_none());
    }
}
