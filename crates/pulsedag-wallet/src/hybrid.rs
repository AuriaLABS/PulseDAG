//! Hybrid Ed25519 + ML-DSA-65 key derivation (PQ-05 decisions W1, W2 and W4, #1601).
//!
//! Path: `m/PULS'/2'/net0'/net1'/net2'/net3'/account'/branch'/index'`.
//!
//! - Ed25519: standard SLIP-0010 with master label `"ed25519 seed"`.
//! - ML-DSA-65: seed `xi` from an **independent** hardened HMAC-SHA512 chain with
//!   master label `"PulseDAG ml-dsa-65 seed v1"`, then `ML-DSA.KeyGen_internal(xi)`.
//!
//! The ML-DSA tree never takes input from Ed25519 material. A quantum adversary can
//! recover an Ed25519 scalar from its public key; if the ML-DSA key depended on it,
//! both components would fall together.
//!
//! Path version `2'` (legacy Ed25519 wallets use `1'`) keeps the Ed25519 half of a
//! hybrid key distinct from any legacy `pulse1` key.
//!
//! Hybrid keys come only from a BIP-39 seed (keystore v2). No ML-DSA secret is
//! stored: it is re-derived on unlock and wiped on drop.

use std::fmt;

use ed25519_dalek::SigningKey;
use pulsedag_core::{address_from_hybrid_public_key_v1, encode_hybrid_public_key_v1};
use pulsedag_crypto::ml_dsa_65;
use zeroize::Zeroizing;

use crate::deterministic::{derive_hardened_hmac_chain, validate_index};
use crate::{
    wallet_seed_from_mnemonic, SecretString, WalletDerivationBranch, WalletDeterministicError,
    WalletNetworkContext, WalletSecretKey, WalletSeed, WALLET_DERIVATION_DOMAIN,
};

/// Derivation path version for hybrid keys (legacy Ed25519 uses 1).
pub const WALLET_HYBRID_DERIVATION_VERSION: u32 = 2;
const ED25519_SLIP10_SEED: &[u8] = b"ed25519 seed";
const ML_DSA_65_TREE_LABEL: &[u8] = b"PulseDAG ml-dsa-65 seed v1";

/// One derived hybrid key. Secret fields are zeroized on drop and never printed.
pub struct WalletHybridDerivedKey {
    ed25519_secret: WalletSecretKey,
    ml_dsa_65_secret: Box<Zeroizing<[u8; ml_dsa_65::SECRET_KEY_BYTES]>>,
    public_key_envelope: String,
    address: String,
    derivation_path: String,
}

impl WalletHybridDerivedKey {
    pub fn ed25519_secret(&self) -> &WalletSecretKey {
        &self.ed25519_secret
    }

    pub fn ml_dsa_65_secret(&self) -> &[u8; ml_dsa_65::SECRET_KEY_BYTES] {
        &self.ml_dsa_65_secret
    }

    /// `pqc1:<ed25519 hex>:<ml-dsa-65 hex>` public-key envelope.
    pub fn public_key_envelope(&self) -> &str {
        &self.public_key_envelope
    }

    /// `pulseq1` address committing to the public-key envelope.
    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn derivation_path(&self) -> &str {
        &self.derivation_path
    }
}

impl fmt::Debug for WalletHybridDerivedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WalletHybridDerivedKey")
            .field("ed25519_secret", &self.ed25519_secret)
            .field("ml_dsa_65_secret", &"<redacted>")
            .field("address", &self.address)
            .field("derivation_path", &self.derivation_path)
            .finish_non_exhaustive()
    }
}

fn hybrid_components(
    network: &WalletNetworkContext,
    account: u32,
    branch: WalletDerivationBranch,
    index: u32,
) -> Result<[u32; 9], WalletDeterministicError> {
    validate_index("account", account)?;
    validate_index("index", index)?;
    let net = network.network_components();
    Ok([
        WALLET_DERIVATION_DOMAIN,
        WALLET_HYBRID_DERIVATION_VERSION,
        net[0],
        net[1],
        net[2],
        net[3],
        account,
        branch_component(branch),
        index,
    ])
}

fn branch_component(branch: WalletDerivationBranch) -> u32 {
    match branch {
        WalletDerivationBranch::Receive => 0,
        WalletDerivationBranch::Change => 1,
    }
}

/// Restores one hybrid key from BIP-39 backup material.
pub fn derive_wallet_hybrid_key(
    mnemonic_secret: &SecretString,
    bip39_passphrase: Option<&SecretString>,
    network: &WalletNetworkContext,
    account: u32,
    branch: WalletDerivationBranch,
    index: u32,
) -> Result<WalletHybridDerivedKey, WalletDeterministicError> {
    let seed = wallet_seed_from_mnemonic(mnemonic_secret, bip39_passphrase)?;
    derive_wallet_hybrid_key_from_seed(&seed, network, account, branch, index)
}

/// Derives one hybrid key from a normalized 64-byte BIP-39 seed.
pub fn derive_wallet_hybrid_key_from_seed(
    seed: &WalletSeed,
    network: &WalletNetworkContext,
    account: u32,
    branch: WalletDerivationBranch,
    index: u32,
) -> Result<WalletHybridDerivedKey, WalletDeterministicError> {
    let components = hybrid_components(network, account, branch, index)?;

    let ed_secret =
        derive_hardened_hmac_chain(ED25519_SLIP10_SEED, seed.expose_secret(), &components);
    let ed_public = SigningKey::from_bytes(&ed_secret)
        .verifying_key()
        .to_bytes();

    let xi = derive_hardened_hmac_chain(ML_DSA_65_TREE_LABEL, seed.expose_secret(), &components);
    let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&xi);
    // Heap-allocated and wiped on drop. The by-value return from keygen is a stack
    // copy that Rust cannot guarantee to erase (documented PQ-02 limit).
    let ml_secret = Box::new(Zeroizing::new(ml_secret));

    let public_key_envelope = encode_hybrid_public_key_v1(&ed_public, &ml_public)
        .expect("derived keys have the fixed envelope lengths");
    let address = address_from_hybrid_public_key_v1(&public_key_envelope)
        .expect("canonical envelope always yields an address");
    let derivation_path = format!(
        "m/{}'/{}'/{}'/{}'/{}'/{}'/{}'/{}'/{}'",
        components[0],
        components[1],
        components[2],
        components[3],
        components[4],
        components[5],
        components[6],
        components[7],
        components[8]
    );

    Ok(WalletHybridDerivedKey {
        ed25519_secret: WalletSecretKey::from_bytes(*ed_secret),
        ml_dsa_65_secret: ml_secret,
        public_key_envelope,
        address,
        derivation_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive_wallet_key_from_seed;
    use sha2::{Digest, Sha256};

    const VECTOR_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn vector_network() -> WalletNetworkContext {
        WalletNetworkContext::new(
            "public-testnet-v2.4.0-candidate",
            "pulsedag-public-testnet-v2.4.0-candidate",
        )
        .expect("network context")
    }

    fn vector_seed(passphrase: Option<&str>) -> WalletSeed {
        let phrase = passphrase.map(SecretString::new);
        wallet_seed_from_mnemonic(&SecretString::new(VECTOR_MNEMONIC), phrase.as_ref()).unwrap()
    }

    fn xi_for(seed: &WalletSeed, index: u32) -> Zeroizing<[u8; 32]> {
        let c = hybrid_components(&vector_network(), 0, WalletDerivationBranch::Receive, index)
            .unwrap();
        derive_hardened_hmac_chain(ML_DSA_65_TREE_LABEL, seed.expose_secret(), &c)
    }

    fn envelope_parts(envelope: &str) -> (String, String) {
        let mut parts = envelope.split(':');
        assert_eq!(parts.next(), Some("pqc1"));
        let ed = parts.next().unwrap().to_string();
        let ml = parts.next().unwrap().to_string();
        (ed, ml)
    }

    /// Ed25519 public keys and ML-DSA seeds below come from an independent Python
    /// re-derivation (stdlib HMAC + `cryptography` Ed25519) of the documented path.
    /// The Python model reproduces the existing legacy `pulse1` golden address. ML-DSA
    /// public keys are pinned by SHA-256 and were generated from the same `xi` by
    /// fips204, RustCrypto ml-dsa 0.1.2 and aws-lc-rs 1.19.0 with identical results.
    #[test]
    fn golden_hybrid_derivation_vectors() {
        let seed = vector_seed(None);
        for (index, ed_pub, xi_hex, ml_pub_sha256) in GOLDEN {
            let key = derive_wallet_hybrid_key_from_seed(
                &seed,
                &vector_network(),
                0,
                WalletDerivationBranch::Receive,
                index,
            )
            .unwrap();
            let (ed, ml) = envelope_parts(key.public_key_envelope());
            assert_eq!(ed, ed_pub, "ed25519 public key, index {index}");
            assert_eq!(
                hex::encode(*xi_for(&seed, index)),
                xi_hex,
                "xi, index {index}"
            );
            assert_eq!(
                hex::encode(Sha256::digest(hex::decode(ml).unwrap())),
                ml_pub_sha256,
                "ml-dsa public key, index {index}"
            );
            assert_eq!(
                key.address(),
                address_from_hybrid_public_key_v1(key.public_key_envelope()).unwrap()
            );
        }
    }

    #[test]
    fn passphrase_changes_both_trees() {
        let a = derive_wallet_hybrid_key_from_seed(
            &vector_seed(None),
            &vector_network(),
            0,
            WalletDerivationBranch::Receive,
            0,
        )
        .unwrap();
        let b = derive_wallet_hybrid_key_from_seed(
            &vector_seed(Some("TREZOR")),
            &vector_network(),
            0,
            WalletDerivationBranch::Receive,
            0,
        )
        .unwrap();
        let (a_ed, a_ml) = envelope_parts(a.public_key_envelope());
        let (b_ed, b_ml) = envelope_parts(b.public_key_envelope());
        assert_ne!(a_ed, b_ed);
        assert_ne!(a_ml, b_ml);
    }

    #[test]
    fn ml_dsa_tree_is_independent_of_ed25519_tree() {
        let seed = vector_seed(None);
        let c =
            hybrid_components(&vector_network(), 0, WalletDerivationBranch::Receive, 0).unwrap();
        let ed = derive_hardened_hmac_chain(ED25519_SLIP10_SEED, seed.expose_secret(), &c);
        let xi = derive_hardened_hmac_chain(ML_DSA_65_TREE_LABEL, seed.expose_secret(), &c);
        assert_ne!(*ed, *xi);
        // A different ML-DSA label changes xi but leaves Ed25519 untouched.
        let other =
            derive_hardened_hmac_chain(b"PulseDAG ml-dsa-65 seed v2", seed.expose_secret(), &c);
        assert_ne!(*xi, *other);
        assert_eq!(
            *ed,
            *derive_hardened_hmac_chain(ED25519_SLIP10_SEED, seed.expose_secret(), &c)
        );
    }

    #[test]
    fn hybrid_ed25519_half_differs_from_legacy_key() {
        let seed = vector_seed(None);
        for index in 0..3 {
            let legacy = derive_wallet_key_from_seed(
                &seed,
                &vector_network(),
                0,
                WalletDerivationBranch::Receive,
                index,
            )
            .unwrap();
            let hybrid = derive_wallet_hybrid_key_from_seed(
                &seed,
                &vector_network(),
                0,
                WalletDerivationBranch::Receive,
                index,
            )
            .unwrap();
            let (ed, _) = envelope_parts(hybrid.public_key_envelope());
            assert_ne!(ed, legacy.public_key_hex(), "index {index}");
            assert!(hybrid.derivation_path().starts_with("m/1347767379'/2'/"));
        }
    }

    #[test]
    fn mnemonic_restore_matches_seed_derivation_and_is_deterministic() {
        let from_mnemonic = derive_wallet_hybrid_key(
            &SecretString::new(VECTOR_MNEMONIC),
            None,
            &vector_network(),
            0,
            WalletDerivationBranch::Change,
            7,
        )
        .unwrap();
        let from_seed = derive_wallet_hybrid_key_from_seed(
            &vector_seed(None),
            &vector_network(),
            0,
            WalletDerivationBranch::Change,
            7,
        )
        .unwrap();
        assert_eq!(
            from_mnemonic.public_key_envelope(),
            from_seed.public_key_envelope()
        );
        assert_eq!(from_mnemonic.address(), from_seed.address());
        assert_eq!(
            from_mnemonic.ml_dsa_65_secret(),
            from_seed.ml_dsa_65_secret()
        );
    }

    #[test]
    fn derived_ml_dsa_key_signs_and_verifies() {
        let key = derive_wallet_hybrid_key_from_seed(
            &vector_seed(None),
            &vector_network(),
            0,
            WalletDerivationBranch::Receive,
            0,
        )
        .unwrap();
        let (_, ml) = envelope_parts(key.public_key_envelope());
        let msg = b"PulseDAG pq-05 derivation self-check";
        let sig = ml_dsa_65::sign_with_rnd(key.ml_dsa_65_secret(), &[0u8; 32], msg, b"").unwrap();
        assert!(ml_dsa_65::verify(&hex::decode(ml).unwrap(), msg, b"", &sig));
    }

    #[test]
    fn index_out_of_range_is_rejected() {
        let err = derive_wallet_hybrid_key_from_seed(
            &vector_seed(None),
            &vector_network(),
            0,
            WalletDerivationBranch::Receive,
            0x8000_0000,
        )
        .unwrap_err();
        assert_eq!(err, WalletDeterministicError::IndexOutOfRange("index"));
    }

    #[test]
    fn debug_output_contains_no_secret_bytes() {
        let seed = vector_seed(None);
        let key = derive_wallet_hybrid_key_from_seed(
            &seed,
            &vector_network(),
            0,
            WalletDerivationBranch::Receive,
            0,
        )
        .unwrap();
        let debug = format!("{key:?}");
        assert!(!debug.contains(&hex::encode(key.ed25519_secret().expose_secret())));
        assert!(!debug.contains(&hex::encode(&key.ml_dsa_65_secret()[..32])));
        assert!(!debug.contains(&hex::encode(*xi_for(&seed, 0))));
        assert!(debug.contains("<redacted>"));
    }

    // (index, ed25519 public key hex, xi hex, sha256(ml-dsa-65 public key) hex)
    const GOLDEN: [(u32, &str, &str, &str); 3] = [
        (
            0,
            "eedbd7a49d84ae32d18686a615aef33b097a6d18e2516171759ba47e2a908db7",
            "675b360e831c706f440ef2ae6a2495a2a94808100fc155c77bf66fb209ff6ab0",
            "a28aa625a754583cdb74ccfa32b773403b6b63d57fec7c28e2b920e484c28f68",
        ),
        (
            1,
            "9e660d05dbc7ad39e2235c97bf7e0930d44781ad82c1b3cb296186e8e831c864",
            "b7674591ea55ffa65536c1c8628383faf9fabe227242c0db1d106a01794019a3",
            "c7f9f1657bb905db171bd07048ab42f1e5d60012200d1270b27a4b7df70ce591",
        ),
        (
            2,
            "0e7699a23dcbbd9563ae26e3688b86b289db0fabf5dea34c8e2231cc5d851346",
            "443862add04f04bc6ca987537bf9e351089550d8cd1153f8b577c5899497e938",
            "c8c98c448a17e9385b3da445b0aea5207cfcfd615f01ef707ff699124d43312f",
        ),
    ];

    #[test]
    fn golden_hybrid_addresses_and_paths() {
        let seed = vector_seed(None);
        for (index, path, address) in GOLDEN_ADDRESSES {
            let key = derive_wallet_hybrid_key_from_seed(
                &seed,
                &vector_network(),
                0,
                WalletDerivationBranch::Receive,
                index,
            )
            .unwrap();
            assert_eq!(key.derivation_path(), path, "path, index {index}");
            assert_eq!(key.address(), address, "address, index {index}");
        }
    }

    // (index, derivation path, pulseq1 address); reproduced independently by
    // scripts/wallet_hybrid_derivation_oracle.py.
    const GOLDEN_ADDRESSES: [(u32, &str, &str); 3] = [
        (
            0,
            "m/1347767379'/2'/56585194'/1219474023'/1691419686'/1310995213'/0'/0'/0'",
            "pulseq1q6fh8lywwwdh07ywqp6szdr5lm720a2j0ed60vhdn5hh0zljl7mtqd5r8u5",
        ),
        (
            1,
            "m/1347767379'/2'/56585194'/1219474023'/1691419686'/1310995213'/0'/0'/1'",
            "pulseq1qzn3yad45aqjehz0qu9aucfwd5vwskgve52fhfucw0g0pfjg0dw4szl45su",
        ),
        (
            2,
            "m/1347767379'/2'/56585194'/1219474023'/1691419686'/1310995213'/0'/0'/2'",
            "pulseq1qzcj009w2m2qrlj4v7hmvch0aqkn3sqgpk9ax8ffa3pj7h56h44aqkk2mak",
        ),
    ];
}
