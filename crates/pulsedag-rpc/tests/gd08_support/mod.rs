//! One local identity and reward body for the GD-08 mining tests.
#![allow(dead_code)]

use pulsedag_core::{
    block_envelope_v3::BlockEnvelopeV3,
    encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pow_v3::pulsehash_cpu_study::CpuProfile,
    pqc::{address_from_hybrid_public_key_v1, pq_address_from_commitment_v1},
    pulsehash_startup_study::{AuthenticatedD8Startup, D8StartupPin},
    reward_settlement_v3::{build_dormant_hybrid_reward_claim_v3, settlement_outpoint_v3},
    tx_v3::{compute_txid_v3, signing_message_v3, TRANSACTION_VERSION_V3},
    tx_v3_bin::encode_transaction_v3_bin,
    types::{Transaction, TxInput, TxOutput, Utxo},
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
            digest("bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c"),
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

pub fn claim_to(binding: &ChainBindingV3, to: &str, height: u64) -> Result<Transaction, String> {
    let claim = build_dormant_hybrid_reward_claim_v3(to, height, binding);
    claim.map_err(|error| error.to_string())
}

pub fn claim(
    binding: &ChainBindingV3,
    miner: u8,
) -> impl FnMut(u64) -> Result<Transaction, String> + '_ {
    move |height| {
        build_dormant_hybrid_reward_claim_v3(
            &pq_address_from_commitment_v1(&[miner; 32]),
            height,
            binding,
        )
        .map_err(|error| error.to_string())
    }
}

/// A key pair that can claim rewards and spend them.
pub struct Owner {
    ed: [u8; 32],
    ml: Vec<u8>,
    public_key: String,
    address: String,
}

impl Owner {
    pub fn new(seed: u8) -> Self {
        let ed = [seed; 32];
        let ed_public = ed25519_dalek::SigningKey::from_bytes(&ed)
            .verifying_key()
            .to_bytes();
        let (ml_public, ml) = ml_dsa_65::keygen_from_seed(&[seed ^ 0x5a; 32]);
        let public_key = encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap();
        Self {
            ed,
            ml: ml.to_vec(),
            address: address_from_hybrid_public_key_v1(&public_key).unwrap(),
            public_key,
        }
    }

    pub fn claim(&self, height: u64, binding: &ChainBindingV3) -> Result<Transaction, String> {
        claim_to(binding, &self.address, height)
    }

    /// The settlement of the claim in `block`.
    pub fn reward(&self, block: &BlockEnvelopeV3, amount: u64) -> Utxo {
        Utxo {
            outpoint: settlement_outpoint_v3(
                &block.chain_id,
                &block.hash,
                &block.transactions[0].txid,
            ),
            address: self.address.clone(),
            amount,
            coinbase: true,
            height: block.header.height,
        }
    }

    /// Spend all of `coin` back to the owner. Returns the identity and the wire bytes.
    pub fn pay(
        &self,
        coin: &Utxo,
        fee: u64,
        nonce: u64,
        binding: &ChainBindingV3,
    ) -> (String, Vec<u8>) {
        self.split(coin, 1, fee, nonce, binding)
    }

    /// The same, into `parts` equal coins. The fee is a little higher if they do not
    /// divide the amount.
    pub fn split(
        &self,
        coin: &Utxo,
        parts: u64,
        fee: u64,
        nonce: u64,
        binding: &ChainBindingV3,
    ) -> (String, Vec<u8>) {
        let amount = (coin.amount - fee) / parts;
        let output = TxOutput {
            address: self.address.clone(),
            amount,
        };
        let mut tx = Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![TxInput {
                previous_output: coin.outpoint.clone(),
                public_key: self.public_key.clone(),
                signature: String::new(),
            }],
            outputs: vec![output; parts as usize],
            fee: coin.amount - amount * parts,
            nonce,
        };
        let message = signing_message_v3(&tx, binding).unwrap();
        let signature = sign_hybrid(&self.ed, &self.ml, &message).unwrap();
        tx.inputs[0].signature =
            encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap();
        let wire = encode_transaction_v3_bin(&tx).unwrap();
        (compute_txid_v3(&tx, binding).unwrap(), wire)
    }
}
