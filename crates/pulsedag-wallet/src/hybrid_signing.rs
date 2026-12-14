//! Wallet-side hybrid v3 transaction signing (PQ-05 W3, #1601).
//!
//! Signs one input of a v3 transaction with the hybrid key derived from the unlocked
//! seed session (PQ-05 W2) through the hedged signer in `pulsedag-crypto`. The wallet
//! only signs v3 transaction messages here: there is no API to sign arbitrary bytes
//! with a hybrid key (PQ-04 D1 key-usage rule). The only other hybrid signature is
//! the backup receipt v2, under a closed, non-transaction domain
//! (`hybrid_backup_verification`).
//!
//! Checks before any signing:
//! - the binding's `chain_id` equals the unlocked wallet's `chain_id`;
//! - the derived public-key envelope equals the input's public key exactly.
//!
//! The genesis hash in the binding comes from the caller (node configuration); the
//! wallet keystore does not record it. Derived keys are not retained after the call.

use pulsedag_core::{types::Transaction, ChainBindingV3};
use pulsedag_crypto::tx_signing_v3::{sign_transaction_input_v3, TxSigningV3Error};

use crate::{session_clock::WalletSession, session_v1::WalletSessionError, WalletDerivationBranch};

#[derive(Debug)]
pub enum WalletHybridSigningError {
    /// Locked session, raw-key (keystore v1) session, or derivation failure.
    Session(WalletSessionError),
    ChainMismatch {
        session_chain_id: String,
        transaction_chain_id: String,
    },
    InputIndexOutOfRange {
        index: usize,
        inputs: usize,
    },
    /// The key at the requested derivation path does not own this input.
    PublicKeyMismatch {
        index: usize,
    },
    Signing(TxSigningV3Error),
}

impl std::fmt::Display for WalletHybridSigningError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Session(e) => write!(f, "wallet session: {e:?}"),
            Self::ChainMismatch {
                session_chain_id,
                transaction_chain_id,
            } => write!(
                f,
                "transaction chain {transaction_chain_id} differs from wallet chain {session_chain_id}"
            ),
            Self::InputIndexOutOfRange { index, inputs } => {
                write!(f, "input {index} out of range ({inputs} inputs)")
            }
            Self::PublicKeyMismatch { index } => {
                write!(f, "derived hybrid key does not match input {index}")
            }
            Self::Signing(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for WalletHybridSigningError {}

impl From<WalletSessionError> for WalletHybridSigningError {
    fn from(error: WalletSessionError) -> Self {
        Self::Session(error)
    }
}

/// Signs input `input_index` of `tx` with the hybrid key at
/// `(account, branch, key_index)` and returns the `pqc1` signature envelope.
pub fn sign_transaction_input_v3_with_session(
    session: &WalletSession,
    tx: &Transaction,
    binding: &ChainBindingV3,
    input_index: usize,
    account: u32,
    branch: WalletDerivationBranch,
    key_index: u32,
) -> Result<String, WalletHybridSigningError> {
    let identity = session
        .status()
        .identity
        .ok_or(WalletSessionError::Locked)?;
    if identity.chain_id != binding.chain_id() {
        return Err(WalletHybridSigningError::ChainMismatch {
            session_chain_id: identity.chain_id,
            transaction_chain_id: binding.chain_id().to_string(),
        });
    }
    let input =
        tx.inputs
            .get(input_index)
            .ok_or(WalletHybridSigningError::InputIndexOutOfRange {
                index: input_index,
                inputs: tx.inputs.len(),
            })?;

    session.with_derived_hybrid_key(account, branch, key_index, |key| {
        if key.public_key_envelope() != input.public_key {
            return Err(WalletHybridSigningError::PublicKeyMismatch { index: input_index });
        }
        sign_transaction_input_v3(
            tx,
            binding,
            input_index,
            key.ed25519_secret().expose_secret(),
            key.ml_dsa_65_secret(),
        )
        .map_err(WalletHybridSigningError::Signing)
    })?
}

/// Sign with the authenticated local PulseHash binding from the startup study.
#[cfg(feature = "pulsehash-study")]
pub fn sign_transaction_input_v3_with_pulsehash_startup(
    session: &WalletSession,
    tx: &Transaction,
    startup: &pulsedag_core::pulsehash_startup_study::AuthenticatedStartup<'_>,
    input_index: usize,
    account: u32,
    branch: WalletDerivationBranch,
    key_index: u32,
) -> Result<String, WalletHybridSigningError> {
    sign_transaction_input_v3_with_session(
        session,
        tx,
        startup.binding(),
        input_index,
        account,
        branch,
        key_index,
    )
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf, time::Duration};

    use pulsedag_core::{
        types::{OutPoint, TxInput, TxOutput},
        verify_transaction_authorization_v3, TRANSACTION_VERSION_V3,
    };
    use rand::{rngs::OsRng, RngCore};

    use super::*;
    use crate::{
        deterministic::{derive_wallet_key_from_seed, WalletNetworkContext},
        keystore_crypto::{encrypt_private_key_with_kdf_costs, KeystoreKdfCosts},
        keystore_seed::{encrypt_wallet_seed_with_kdf_costs, SeedKeystoreKdfCosts},
        wallet_seed_from_mnemonic, SecretString, WalletKeystoreFile, WalletSecretKey,
        WalletUnlockPolicy, ED25519_SECRET_KEY_BYTES, KEYSTORE_KDF_MIN_ITERATIONS,
        KEYSTORE_KDF_MIN_LANES, KEYSTORE_KDF_MIN_MEMORY_KIB,
    };

    const MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const PASSWORD: &str = "hybrid-signing-test-password";
    const NETWORK_PROFILE: &str = "public-testnet-v2.4.0-candidate";
    const CHAIN_ID: &str = "pulsedag-public-testnet-v2.4.0-candidate";

    fn test_dir(label: &str) -> PathBuf {
        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let dir = std::env::temp_dir().join(format!(
            "pulsedag-hybrid-signing-{label}-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        fs::create_dir(&dir).expect("create test directory");
        dir
    }

    fn costs() -> SeedKeystoreKdfCosts {
        SeedKeystoreKdfCosts::new(
            KEYSTORE_KDF_MIN_MEMORY_KIB,
            KEYSTORE_KDF_MIN_ITERATIONS,
            KEYSTORE_KDF_MIN_LANES,
        )
    }

    fn unlocked_seed_session(label: &str) -> (PathBuf, WalletKeystoreFile, WalletSession) {
        seed_session_for(label, CHAIN_ID)
    }

    fn seed_session_for(label: &str, chain: &str) -> (PathBuf, WalletKeystoreFile, WalletSession) {
        let dir = test_dir(label);
        let seed = wallet_seed_from_mnemonic(&SecretString::new(MNEMONIC), None).expect("seed");
        let network = WalletNetworkContext::new(NETWORK_PROFILE, chain).expect("network");
        let anchor =
            derive_wallet_key_from_seed(&seed, &network, 0, WalletDerivationBranch::Receive, 0)
                .expect("anchor")
                .address()
                .to_string();
        let envelope = encrypt_wallet_seed_with_kdf_costs(
            NETWORK_PROFILE,
            chain,
            &anchor,
            &seed,
            &SecretString::new(PASSWORD),
            costs(),
        )
        .expect("encrypt seed");
        let file = WalletKeystoreFile::try_acquire(dir.join("wallet.json")).expect("acquire");
        file.create_new(&envelope).expect("persist");
        let session = unlock(&file);
        (dir, file, session)
    }

    fn unlock(file: &WalletKeystoreFile) -> WalletSession {
        let policy = WalletUnlockPolicy::new(Duration::from_secs(5), 3, Duration::from_secs(1))
            .expect("policy");
        let mut session = WalletSession::new(policy).expect("session");
        session
            .unlock(file, &SecretString::new(PASSWORD))
            .expect("unlock");
        session
    }

    fn binding() -> ChainBindingV3 {
        ChainBindingV3::new(CHAIN_ID, [0xab; 32]).expect("binding")
    }

    fn envelope(session: &WalletSession, index: u32) -> String {
        session
            .with_derived_hybrid_key(0, WalletDerivationBranch::Receive, index, |key| {
                key.public_key_envelope().to_string()
            })
            .expect("derive")
    }

    fn two_input_tx(session: &WalletSession) -> Transaction {
        let input = |byte: &str, public_key: String| TxInput {
            previous_output: OutPoint {
                txid: byte.repeat(32),
                index: 0,
            },
            public_key,
            signature: String::new(),
        };
        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![
                input("aa", envelope(session, 0)),
                input("bb", envelope(session, 1)),
            ],
            outputs: vec![TxOutput {
                address: pulsedag_core::pq_address_from_commitment_v1(&[0x5a; 32]),
                amount: 900,
            }],
            fee: 10,
            nonce: 1,
        }
    }

    fn sign(
        session: &WalletSession,
        tx: &Transaction,
        input: usize,
        key: u32,
    ) -> Result<String, WalletHybridSigningError> {
        sign_transaction_input_v3_with_session(
            session,
            tx,
            &binding(),
            input,
            0,
            WalletDerivationBranch::Receive,
            key,
        )
    }

    fn cleanup(dir: PathBuf, file: WalletKeystoreFile, session: WalletSession) {
        drop(session);
        drop(file);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pulsehash_identity_wallet_signatures_reject_network_config_and_time_replay() {
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_identity_vectors.json"
        ))
        .unwrap();
        let rows = doc["identities"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        let local = rows[0]["chain"].as_str().unwrap();
        let hash = hex::decode(rows[0]["genesis"].as_str().unwrap()).unwrap();
        let genesis: [u8; 32] = hash.try_into().unwrap();
        let binding = ChainBindingV3::new(local, genesis).unwrap();
        let (dir, file, session) = seed_session_for("pulsehash", local);
        let mut tx = two_input_tx(&session);
        let branch = WalletDerivationBranch::Receive;
        let signer = sign_transaction_input_v3_with_session;
        for i in 0..2 {
            let sig = signer(&session, &tx, &binding, i, 0, branch, i as u32).unwrap();
            tx.inputs[i].signature = sig;
        }
        verify_transaction_authorization_v3(&tx, &binding).unwrap();
        for row in &rows[1..] {
            let other = row["chain"].as_str().unwrap();
            let raw = hex::decode(row["genesis"].as_str().unwrap()).unwrap();
            let reset = ChainBindingV3::new(local, raw.try_into().unwrap()).unwrap();
            let foreign = ChainBindingV3::new(other, genesis).unwrap();
            assert!(verify_transaction_authorization_v3(&tx, &reset).is_err());
            assert!(verify_transaction_authorization_v3(&tx, &foreign).is_err());
            let err = signer(&session, &tx, &foreign, 0, 0, branch, 0);
            assert!(matches!(
                err,
                Err(WalletHybridSigningError::ChainMismatch { .. })
            ));
        }
        cleanup(dir, file, session);
    }

    #[test]
    fn pulsehash_d8_wallet_signatures_survive_wire_and_reject_d2_identity() {
        use pulsedag_core::{
            compute_txid_v3, compute_wtxid_v3,
            tx_v3_bin::{decode_transaction_v3_bin, encode_transaction_v3_bin},
        };

        // These are local fixture pins, independent of the transaction wire.
        let d8: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
        ))
        .unwrap();
        let d2: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_mixed.json"
        ))
        .unwrap();
        let pin = |rows: &serde_json::Value, index: usize| {
            let row = &rows[index];
            assert_eq!(row["control"], false);
            assert_eq!(row["precision"], 64);
            let chain = row["chain"].as_str().unwrap();
            let genesis = hex::decode(row["genesis"].as_str().unwrap()).unwrap();
            ChainBindingV3::new(chain, genesis.try_into().unwrap()).unwrap()
        };
        let local = pin(&d8, 0);
        let old = pin(&d2, 1);
        assert_ne!(local.chain_id(), old.chain_id());
        assert_ne!(local.genesis_hash(), old.genesis_hash());

        let (dir, file, session) = seed_session_for("pulsehash-d8", local.chain_id());
        let mut tx = two_input_tx(&session);
        let signer = sign_transaction_input_v3_with_session;
        let branch = WalletDerivationBranch::Receive;
        for i in 0..2 {
            let sig = signer(&session, &tx, &local, i, 0, branch, i as u32).unwrap();
            tx.inputs[i].signature = sig;
        }
        let wire = encode_transaction_v3_bin(&tx).unwrap();
        let decoded = decode_transaction_v3_bin(&wire).unwrap();
        verify_transaction_authorization_v3(&decoded, &local).unwrap();
        assert_eq!(
            compute_txid_v3(&decoded, &local).unwrap(),
            compute_txid_v3(&tx, &local).unwrap()
        );
        assert_eq!(
            compute_wtxid_v3(&decoded, &local).unwrap(),
            compute_wtxid_v3(&tx, &local).unwrap()
        );

        let wrong_chain = ChainBindingV3::new(old.chain_id(), *local.genesis_hash()).unwrap();
        let wrong_genesis = ChainBindingV3::new(local.chain_id(), *old.genesis_hash()).unwrap();
        for binding in [&old, &wrong_chain, &wrong_genesis] {
            assert!(verify_transaction_authorization_v3(&decoded, binding).is_err());
        }
        assert!(matches!(
            signer(&session, &decoded, &old, 0, 0, branch, 0),
            Err(WalletHybridSigningError::ChainMismatch { .. })
        ));
        cleanup(dir, file, session);
    }

    #[cfg(feature = "pulsehash-study")]
    #[test]
    fn pulsehash_wallet_requires_authenticated_startup_binding() {
        use pulsedag_core::{
            hybrid_authorization::sign_hybrid, ml_dsa_65, pulsehash_startup_study::StartupPin,
        };
        use sha2::{Digest, Sha256};
        use zeroize::Zeroizing;

        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
        ))
        .unwrap();
        let row = &doc[0];
        let digest = |field: &str| -> [u8; 32] {
            hex::decode(row[field].as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap()
        };
        let chain = row["chain"].as_str().unwrap();
        let local = ChainBindingV3::new(chain, digest("genesis")).unwrap();
        let spec = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
        let algorithm = Sha256::digest(spec.replace("\r\n", "\n").as_bytes()).into();
        let config = digest("config");
        let expected = StartupPin::new(local.clone(), algorithm, config).unwrap();
        let ed_seed = [73; 32];
        let ed = ed25519_dalek::SigningKey::from_bytes(&ed_seed)
            .verifying_key()
            .to_bytes();
        let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
        let secret = Zeroizing::new(secret);

        let other_genesis = ChainBindingV3::new(chain, [0x55; 32]).unwrap();
        let changed = StartupPin::new(other_genesis, algorithm, config).unwrap();
        let other_signature = sign_hybrid(&ed_seed, &secret[..], changed.payload()).unwrap();
        assert!(expected
            .authenticate(changed.payload(), &ed, &pq, &other_signature)
            .is_none());

        let signature = sign_hybrid(&ed_seed, &secret[..], expected.payload()).unwrap();
        let startup = expected
            .authenticate(expected.payload(), &ed, &pq, &signature)
            .unwrap();
        let (dir, file, session) = seed_session_for("pulsehash-startup", chain);
        let mut tx = two_input_tx(&session);
        for i in 0..2 {
            let signature = sign_transaction_input_v3_with_pulsehash_startup(
                &session,
                &tx,
                &startup,
                i,
                0,
                WalletDerivationBranch::Receive,
                i as u32,
            )
            .unwrap();
            tx.inputs[i].signature = signature;
        }
        verify_transaction_authorization_v3(&tx, &local).unwrap();
        cleanup(dir, file, session);
    }

    #[test]
    fn wallet_signed_transaction_passes_consensus_verification() {
        let (dir, file, session) = unlocked_seed_session("sign-ok");
        let mut tx = two_input_tx(&session);
        tx.inputs[0].signature = sign(&session, &tx, 0, 0).expect("sign input 0");
        tx.inputs[1].signature = sign(&session, &tx, 1, 1).expect("sign input 1");
        verify_transaction_authorization_v3(&tx, &binding()).expect("consensus verification");
        cleanup(dir, file, session);
    }

    #[test]
    fn key_that_does_not_own_the_input_is_refused() {
        let (dir, file, session) = unlocked_seed_session("wrong-key");
        let tx = two_input_tx(&session);
        assert!(matches!(
            sign(&session, &tx, 0, 1),
            Err(WalletHybridSigningError::PublicKeyMismatch { index: 0 })
        ));
        cleanup(dir, file, session);
    }

    #[test]
    fn other_chain_and_out_of_range_input_are_refused() {
        let (dir, file, session) = unlocked_seed_session("chain-index");
        let tx = two_input_tx(&session);
        let other = ChainBindingV3::new("pulsedag-mainnet-v3", [0xab; 32]).expect("binding");
        assert!(matches!(
            sign_transaction_input_v3_with_session(
                &session,
                &tx,
                &other,
                0,
                0,
                WalletDerivationBranch::Receive,
                0
            ),
            Err(WalletHybridSigningError::ChainMismatch { .. })
        ));
        assert!(matches!(
            sign(&session, &tx, 5, 0),
            Err(WalletHybridSigningError::InputIndexOutOfRange {
                index: 5,
                inputs: 2
            })
        ));
        cleanup(dir, file, session);
    }

    #[test]
    fn locked_session_cannot_sign() {
        let (dir, file, mut session) = unlocked_seed_session("locked");
        let tx = two_input_tx(&session);
        session.lock();
        assert!(matches!(
            sign(&session, &tx, 0, 0),
            Err(WalletHybridSigningError::Session(
                WalletSessionError::Locked
            ))
        ));
        cleanup(dir, file, session);
    }

    #[test]
    fn raw_key_session_cannot_sign_hybrid() {
        let (seed_dir, seed_file, seed_session) = unlocked_seed_session("raw-key-tx");
        let tx = two_input_tx(&seed_session);
        cleanup(seed_dir, seed_file, seed_session);

        let dir = test_dir("raw-key");
        let secret = WalletSecretKey::from_bytes([0x55; ED25519_SECRET_KEY_BYTES]);
        let address = pulsedag_core::address_from_public_key(&hex::encode(
            ed25519_dalek::SigningKey::from_bytes(secret.expose_secret())
                .verifying_key()
                .to_bytes(),
        ));
        let envelope = encrypt_private_key_with_kdf_costs(
            NETWORK_PROFILE,
            CHAIN_ID,
            &address,
            &secret,
            &SecretString::new(PASSWORD),
            KeystoreKdfCosts::new(
                KEYSTORE_KDF_MIN_MEMORY_KIB,
                KEYSTORE_KDF_MIN_ITERATIONS,
                KEYSTORE_KDF_MIN_LANES,
            ),
        )
        .expect("encrypt v1");
        let file = WalletKeystoreFile::try_acquire(dir.join("wallet.json")).expect("acquire");
        file.create_new(&envelope).expect("persist");
        let session = unlock(&file);
        assert!(matches!(
            sign(&session, &tx, 0, 0),
            Err(WalletHybridSigningError::Session(
                WalletSessionError::WrongSecretKind
            ))
        ));
        cleanup(dir, file, session);
    }

    /// PQ-04 D8: wallet-derived signatures survive the `bin1` wire and verify on
    /// the **decoded** transaction. Ownership, value, atomic application and replay
    /// of a decoded spend are tested in `pulsedag-core` (`tx_v3`), the only crate
    /// allowed to reference the dormant UTXO transition (CI containment guard).
    #[test]
    fn wallet_signatures_survive_the_d8_wire() {
        use pulsedag_core::{
            compute_txid_v3,
            tx_v3_bin::{decode_transaction_v3_bin, encode_transaction_v3_bin},
        };

        let (dir, file, session) = unlocked_seed_session("d8-wire");
        let mut tx = two_input_tx(&session);
        tx.inputs[0].signature = sign(&session, &tx, 0, 0).expect("sign input 0");
        tx.inputs[1].signature = sign(&session, &tx, 1, 1).expect("sign input 1");
        tx.txid = compute_txid_v3(&tx, &binding()).unwrap();

        let wire = encode_transaction_v3_bin(&tx).expect("encode");
        let mut received = decode_transaction_v3_bin(&wire).expect("decode");
        assert!(
            received.txid.is_empty(),
            "identity is recomputed, never trusted"
        );
        received.txid = compute_txid_v3(&received, &binding()).unwrap();
        assert_eq!(received.txid, tx.txid);
        verify_transaction_authorization_v3(&received, &binding()).expect("authorization");

        // One flipped bit in the wire nonce still decodes but no longer authorizes.
        let mut tampered = wire.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        let tampered = decode_transaction_v3_bin(&tampered).expect("still canonical");
        assert!(verify_transaction_authorization_v3(&tampered, &binding()).is_err());

        // The same wire under another genesis does not authorize (no cross-network replay).
        let reset = ChainBindingV3::new(CHAIN_ID, [0xcd; 32]).unwrap();
        assert!(verify_transaction_authorization_v3(&received, &reset).is_err());
        cleanup(dir, file, session);
    }
}
