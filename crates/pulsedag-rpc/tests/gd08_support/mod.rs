//! One local identity and reward body for the GD-08 mining tests.

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    pqc::pq_address_from_commitment_v1,
    pulsehash_startup_study::{AuthenticatedD8Startup, D8StartupPin},
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    types::Transaction,
    ChainBindingV3,
};

pub const START: u64 = 1_800_000_000_000_000_001;
pub const STEP: u64 = 500_000_000;

pub struct Fixture {
    pub genesis: BlockEnvelopeV3,
    pub pin: D8StartupPin,
    pub profile: CpuProfile,
}

pub fn fixture() -> Fixture {
    let digest = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
    let chain = "ac".repeat(32);
    let genesis = dormant_native_genesis_envelope_v3_ns(&chain, START).unwrap();
    let binding = ChainBindingV3::new(&chain, digest(&genesis.hash)).unwrap();
    Fixture {
        pin: D8StartupPin::new(
            binding,
            digest("70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"),
            digest("aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6"),
            [3; 32],
            START,
        )
        .unwrap(),
        profile: CpuProfile::new(&chain).unwrap(),
        genesis,
    }
}

pub fn authenticate(pin: &D8StartupPin) -> AuthenticatedD8Startup<'_> {
    let seed = [73; 32];
    let ed = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let signature = sign_hybrid(&seed, &secret, pin.payload()).unwrap();
    pin.authenticate(pin.payload(), &ed, &pq, &signature)
        .unwrap()
}

pub fn claim(
    binding: &ChainBindingV3,
    miner: u8,
) -> impl FnMut(u64) -> Result<Vec<Transaction>, String> + '_ {
    move |height| {
        build_dormant_hybrid_reward_claim_v3(
            &pq_address_from_commitment_v1(&[miner; 32]),
            height,
            binding,
        )
        .map(|claim| vec![claim])
        .map_err(|error| error.to_string())
    }
}
