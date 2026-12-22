//! Hybrid backup verification receipt v2 (PQ-05 W5, #1601, #1609).
//!
//! The v1 receipt (Ed25519, `PulseDAG:wallet-backup-verification:v1`) is unchanged
//! and still verified. Receipt v2 is a separate record, file and domain:
//!
//! - signed by the **hybrid anchor** (account 0, receive, index 0 of the 2' tree)
//!   through `pulsedag_crypto::hybrid_message_signing` with the closed domain
//!   `WalletBackupVerificationV2`, so the key cannot be made to sign transaction
//!   bytes through this path;
//! - carries the anchor's `pqc1` public-key envelope and `pulseq1` address, and
//!   binds the v1 identity (profile, chain, anchor), the checksum and account of a
//!   **hybrid (v2) watch-only manifest** and the recovery-proof version;
//! - verifies without secrets: the address must re-derive from the envelope and
//!   equal the expected hybrid anchor, and both signature components must verify.
//!   Nothing falls back to v1.
//!
//! Keystore v1 (raw key) wallets have no hybrid tree and cannot produce v2 receipts.

use std::path::{Path, PathBuf};

use pulsedag_core::address_from_hybrid_public_key_v1;
use pulsedag_crypto::hybrid_message_signing::{
    sign_domain_message_hybrid_v1, verify_domain_message_hybrid_v1, HybridMessageDomainV1,
};
use serde::{Deserialize, Serialize};

use crate::{
    backup_verification::{
        encode_len_prefixed, invalid, publish_receipt_file, read_receipt_file, validate_hex_len,
        validate_text, wallet_backup_verification_receipt_path,
    },
    verify_watch_only_manifest, WalletBackupVerificationError, WalletDerivationBranch,
    WalletRecoveryMaterialProof, WalletSession, WalletSessionError, WalletSessionIdentity,
    WalletWatchOnlyManifest, WALLET_BACKUP_VERIFICATION_FORMAT, WALLET_DERIVATION_MAX_INDEX,
    WALLET_RECOVERY_MATERIAL_PROOF_VERSION, WALLET_WATCH_ONLY_VERSION_HYBRID,
};

pub const WALLET_HYBRID_BACKUP_VERIFICATION_VERSION: u32 = 2;
const DOMAIN: HybridMessageDomainV1 = HybridMessageDomainV1::WalletBackupVerificationV2;

/// `pqc1:` + 32-byte Ed25519 hex + `:` + 1952-byte ML-DSA-65 hex.
const HYBRID_PUBLIC_KEY_ENVELOPE_LEN: usize = 5 + 64 + 1 + 3904;
/// `pqc1:` + 64-byte Ed25519 hex + `:` + 3309-byte ML-DSA-65 hex.
const HYBRID_SIGNATURE_ENVELOPE_LEN: usize = 5 + 128 + 1 + 6618;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WalletHybridBackupVerificationReceipt {
    pub format: String,
    pub version: u32,
    pub network_profile: String,
    pub chain_id: String,
    /// v1 wallet identity anchor (Ed25519 tree), as in the unlocked session.
    pub wallet_anchor_address: String,
    /// `pqc1` public-key envelope of the hybrid anchor.
    pub hybrid_anchor_public_key: String,
    /// `pulseq1` address of the hybrid anchor.
    pub hybrid_anchor_address: String,
    pub manifest_checksum_hex: String,
    pub manifest_account: u32,
    pub recovery_proof_version: u32,
    /// `pqc1` hybrid signature envelope over the v2 domain message.
    pub signature: String,
}

/// Creates and self-verifies a v2 receipt. Requires a seed (keystore v2) session,
/// a hybrid watch-only manifest that this session re-derives, and recovery material
/// proven for the same identity.
pub fn create_wallet_hybrid_backup_verification_receipt(
    session: &WalletSession,
    manifest: &WalletWatchOnlyManifest,
    recovery_proof: &WalletRecoveryMaterialProof,
) -> Result<WalletHybridBackupVerificationReceipt, WalletBackupVerificationError> {
    if manifest.version() != WALLET_WATCH_ONLY_VERSION_HYBRID {
        return Err(invalid(
            "manifest_version",
            "hybrid receipts require a hybrid (v2) watch-only manifest",
        ));
    }
    verify_watch_only_manifest(session, manifest)?;
    let identity = session
        .status()
        .identity
        .ok_or(WalletBackupVerificationError::Session(
            WalletSessionError::Locked,
        ))?;
    if recovery_proof.identity() != &identity {
        return Err(WalletBackupVerificationError::RecoveryMaterialMismatch);
    }

    let receipt = session.with_derived_hybrid_key(
        0,
        WalletDerivationBranch::Receive,
        0,
        |anchor| -> Result<_, WalletBackupVerificationError> {
            let mut receipt = WalletHybridBackupVerificationReceipt {
                format: WALLET_BACKUP_VERIFICATION_FORMAT.to_string(),
                version: WALLET_HYBRID_BACKUP_VERIFICATION_VERSION,
                network_profile: identity.network_profile.clone(),
                chain_id: identity.chain_id.clone(),
                wallet_anchor_address: identity.address.clone(),
                hybrid_anchor_public_key: anchor.public_key_envelope().to_string(),
                hybrid_anchor_address: anchor.address().to_string(),
                manifest_checksum_hex: manifest.checksum_hex().to_string(),
                manifest_account: manifest.account(),
                recovery_proof_version: WALLET_RECOVERY_MATERIAL_PROOF_VERSION,
                signature: String::new(),
            };
            receipt.signature = sign_domain_message_hybrid_v1(
                DOMAIN,
                &canonical_hybrid_receipt_payload(&receipt)?,
                anchor.public_key_envelope(),
                anchor.ed25519_secret().expose_secret(),
                &anchor.ml_dsa_65_secret()[..],
            )
            .map_err(WalletBackupVerificationError::HybridSigning)?;
            Ok(receipt)
        },
    )??;
    verify_wallet_hybrid_backup_verification_receipt(
        &receipt,
        &identity,
        &receipt.hybrid_anchor_address,
    )?;
    Ok(receipt)
}

/// Verifies a v2 receipt against the expected wallet identity and hybrid anchor
/// address (for example from the session or a hybrid watch-only manifest).
pub fn verify_wallet_hybrid_backup_verification_receipt(
    receipt: &WalletHybridBackupVerificationReceipt,
    expected_identity: &WalletSessionIdentity,
    expected_hybrid_anchor_address: &str,
) -> Result<(), WalletBackupVerificationError> {
    validate_hybrid_receipt_structure(receipt)?;
    if receipt.network_profile != expected_identity.network_profile
        || receipt.chain_id != expected_identity.chain_id
        || receipt.wallet_anchor_address != expected_identity.address
        || receipt.hybrid_anchor_address != expected_hybrid_anchor_address
    {
        return Err(WalletBackupVerificationError::IdentityMismatch);
    }
    let derived =
        address_from_hybrid_public_key_v1(&receipt.hybrid_anchor_public_key).map_err(|_| {
            invalid(
                "hybrid_anchor_public_key",
                "is not a valid hybrid public-key envelope",
            )
        })?;
    if derived != receipt.hybrid_anchor_address {
        return Err(WalletBackupVerificationError::AnchorSignerMismatch);
    }
    if !verify_domain_message_hybrid_v1(
        DOMAIN,
        &canonical_hybrid_receipt_payload(receipt)?,
        &receipt.hybrid_anchor_public_key,
        &receipt.signature,
    ) {
        return Err(WalletBackupVerificationError::InvalidSignature);
    }
    Ok(())
}

pub fn wallet_hybrid_backup_verification_receipt_path(
    keystore_path: &Path,
) -> Result<PathBuf, WalletBackupVerificationError> {
    let v1 = wallet_backup_verification_receipt_path(keystore_path)?;
    let mut name = keystore_path
        .file_name()
        .ok_or(WalletBackupVerificationError::InvalidPath(
            "keystore file name is required",
        ))?
        .to_os_string();
    name.push(".backup-verified-hybrid-v2.json");
    Ok(v1.with_file_name(name))
}

pub fn load_wallet_hybrid_backup_verification_receipt(
    keystore_path: &Path,
) -> Result<WalletHybridBackupVerificationReceipt, WalletBackupVerificationError> {
    let bytes = read_receipt_file(&wallet_hybrid_backup_verification_receipt_path(
        keystore_path,
    )?)?;
    let receipt = serde_json::from_slice::<WalletHybridBackupVerificationReceipt>(&bytes)
        .map_err(WalletBackupVerificationError::Json)?;
    validate_hybrid_receipt_structure(&receipt)?;
    Ok(receipt)
}

/// Publishes the receipt once; an existing v2 receipt is never replaced.
pub fn persist_wallet_hybrid_backup_verification_receipt(
    keystore_path: &Path,
    receipt: &WalletHybridBackupVerificationReceipt,
) -> Result<PathBuf, WalletBackupVerificationError> {
    validate_hybrid_receipt_structure(receipt)?;
    let mut payload =
        serde_json::to_vec_pretty(receipt).map_err(WalletBackupVerificationError::Json)?;
    payload.push(b'\n');
    publish_receipt_file(
        &wallet_hybrid_backup_verification_receipt_path(keystore_path)?,
        &payload,
    )
}

fn validate_hybrid_receipt_structure(
    receipt: &WalletHybridBackupVerificationReceipt,
) -> Result<(), WalletBackupVerificationError> {
    if receipt.format != WALLET_BACKUP_VERIFICATION_FORMAT {
        return Err(invalid("format", "unsupported receipt format"));
    }
    if receipt.version != WALLET_HYBRID_BACKUP_VERIFICATION_VERSION {
        return Err(invalid("version", "unsupported receipt version"));
    }
    validate_text("network_profile", &receipt.network_profile)?;
    validate_text("chain_id", &receipt.chain_id)?;
    validate_text("wallet_anchor_address", &receipt.wallet_anchor_address)?;
    validate_text("hybrid_anchor_address", &receipt.hybrid_anchor_address)?;
    if receipt.manifest_account > WALLET_DERIVATION_MAX_INDEX {
        return Err(invalid(
            "manifest_account",
            "exceeds the hardened derivation range",
        ));
    }
    if receipt.recovery_proof_version != WALLET_RECOVERY_MATERIAL_PROOF_VERSION {
        return Err(invalid(
            "recovery_proof_version",
            "unsupported recovery-material proof version",
        ));
    }
    validate_hex_len("manifest_checksum_hex", &receipt.manifest_checksum_hex, 32)?;
    if receipt.hybrid_anchor_public_key.len() != HYBRID_PUBLIC_KEY_ENVELOPE_LEN {
        return Err(invalid(
            "hybrid_anchor_public_key",
            "has an unexpected encoded length",
        ));
    }
    if receipt.signature.len() != HYBRID_SIGNATURE_ENVELOPE_LEN {
        return Err(invalid("signature", "has an unexpected encoded length"));
    }
    Ok(())
}

/// Payload after the domain tag: the v1 field framing (u32 BE length prefixes,
/// BE integers) extended with the hybrid anchor envelope and address.
fn canonical_hybrid_receipt_payload(
    receipt: &WalletHybridBackupVerificationReceipt,
) -> Result<Vec<u8>, WalletBackupVerificationError> {
    validate_hex_len("manifest_checksum_hex", &receipt.manifest_checksum_hex, 32)?;
    let checksum = hex::decode(&receipt.manifest_checksum_hex)
        .map_err(|_| invalid("manifest_checksum_hex", "must be canonical hexadecimal"))?;
    let mut out = Vec::with_capacity(4_400);
    out.extend_from_slice(&receipt.version.to_be_bytes());
    encode_len_prefixed(&mut out, receipt.network_profile.as_bytes())?;
    encode_len_prefixed(&mut out, receipt.chain_id.as_bytes())?;
    encode_len_prefixed(&mut out, receipt.wallet_anchor_address.as_bytes())?;
    encode_len_prefixed(&mut out, receipt.hybrid_anchor_public_key.as_bytes())?;
    encode_len_prefixed(&mut out, receipt.hybrid_anchor_address.as_bytes())?;
    out.extend_from_slice(&checksum);
    out.extend_from_slice(&receipt.manifest_account.to_be_bytes());
    out.extend_from_slice(&receipt.recovery_proof_version.to_be_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use rand::{rngs::OsRng, RngCore};

    use super::*;
    use crate::{
        deterministic::{derive_wallet_key_from_seed, WalletNetworkContext},
        export_watch_only_manifest, export_watch_only_manifest_hybrid,
        keystore_crypto::{encrypt_private_key_with_kdf_costs, KeystoreKdfCosts},
        keystore_seed::{encrypt_wallet_seed_with_kdf_costs, SeedKeystoreKdfCosts},
        prove_wallet_recovery_material, wallet_seed_from_mnemonic, SecretString,
        WalletKeystoreFile, WalletSecretKey, WalletUnlockPolicy, WalletWatchOnlyScope,
        ED25519_SECRET_KEY_BYTES, KEYSTORE_KDF_MIN_ITERATIONS, KEYSTORE_KDF_MIN_LANES,
        KEYSTORE_KDF_MIN_MEMORY_KIB,
    };

    const MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
    const PASSWORD: &str = "hybrid-receipt-test-password";
    const NETWORK_PROFILE: &str = "public-testnet-v2.4.0-candidate";
    const CHAIN_ID: &str = "pulsedag-public-testnet-v2.4.0-candidate";

    struct Fixture {
        mnemonic: &'static str,
        dir: PathBuf,
        file: WalletKeystoreFile,
        session: WalletSession,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn test_dir(label: &str) -> PathBuf {
        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let dir = std::env::temp_dir().join(format!(
            "pulsedag-hybrid-receipt-{label}-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        fs::create_dir(&dir).expect("create test directory");
        dir
    }

    fn unlock(file: &WalletKeystoreFile) -> WalletSession {
        // These receipt tests exercise cryptography, not session expiry. Slow
        // or contended CI runners must not turn a wrong-key test into a locked session.
        let policy = WalletUnlockPolicy::new(Duration::from_secs(120), 3, Duration::from_secs(1))
            .expect("policy");
        let mut session = WalletSession::new(policy).expect("session");
        session
            .unlock(file, &SecretString::new(PASSWORD))
            .expect("unlock");
        session
    }

    fn seed_fixture(label: &str, mnemonic: &'static str) -> Fixture {
        let dir = test_dir(label);
        let seed = wallet_seed_from_mnemonic(&SecretString::new(mnemonic), None).expect("seed");
        let network = WalletNetworkContext::new(NETWORK_PROFILE, CHAIN_ID).expect("network");
        let anchor =
            derive_wallet_key_from_seed(&seed, &network, 0, WalletDerivationBranch::Receive, 0)
                .expect("anchor")
                .address()
                .to_string();
        let envelope = encrypt_wallet_seed_with_kdf_costs(
            NETWORK_PROFILE,
            CHAIN_ID,
            &anchor,
            &seed,
            &SecretString::new(PASSWORD),
            SeedKeystoreKdfCosts::new(
                KEYSTORE_KDF_MIN_MEMORY_KIB,
                KEYSTORE_KDF_MIN_ITERATIONS,
                KEYSTORE_KDF_MIN_LANES,
            ),
        )
        .expect("encrypt seed");
        let file = WalletKeystoreFile::try_acquire(dir.join("wallet.json")).expect("acquire");
        file.create_new(&envelope).expect("persist");
        let session = unlock(&file);
        Fixture {
            mnemonic,
            dir,
            file,
            session,
        }
    }

    fn identity(session: &WalletSession) -> WalletSessionIdentity {
        session.status().identity.expect("unlocked")
    }

    fn hybrid_anchor(session: &WalletSession) -> String {
        session
            .with_derived_hybrid_key(0, WalletDerivationBranch::Receive, 0, |k| {
                k.address().to_string()
            })
            .expect("derive")
    }

    fn receipt(fixture: &Fixture) -> WalletHybridBackupVerificationReceipt {
        let manifest = export_watch_only_manifest_hybrid(
            &fixture.session,
            WalletWatchOnlyScope::new(0, 2, 1).expect("scope"),
        )
        .expect("hybrid manifest");
        let proof = prove_wallet_recovery_material(
            &identity(&fixture.session),
            &SecretString::new(fixture.mnemonic),
            None,
        )
        .expect("proof");
        create_wallet_hybrid_backup_verification_receipt(&fixture.session, &manifest, &proof)
            .expect("receipt")
    }

    #[test]
    fn receipt_binds_identity_hybrid_anchor_and_manifest() {
        let f = seed_fixture("bind", MNEMONIC);
        let r = receipt(&f);
        let id = identity(&f.session);
        let anchor = hybrid_anchor(&f.session);
        assert!(r.hybrid_anchor_address.starts_with("pulseq1"));
        assert_eq!(r.hybrid_anchor_address, anchor);
        verify_wallet_hybrid_backup_verification_receipt(&r, &id, &anchor).unwrap();

        let invalid_signature = |bad: &WalletHybridBackupVerificationReceipt| {
            assert!(matches!(
                verify_wallet_hybrid_backup_verification_receipt(bad, &id, &anchor),
                Err(WalletBackupVerificationError::InvalidSignature)
            ));
        };
        let mut bad = r.clone();
        bad.manifest_account = 1;
        invalid_signature(&bad);
        let mut bad = r.clone();
        bad.manifest_checksum_hex = "00".repeat(32);
        invalid_signature(&bad);
        // One hex digit of each signature component, flipped.
        for at in [10, 200] {
            let mut bad = r.clone();
            let flipped = if &bad.signature[at..=at] == "0" {
                "1"
            } else {
                "0"
            };
            bad.signature.replace_range(at..=at, flipped);
            invalid_signature(&bad);
        }
        let mut bad = r.clone();
        bad.recovery_proof_version += 1;
        assert!(matches!(
            verify_wallet_hybrid_backup_verification_receipt(&bad, &id, &anchor),
            Err(WalletBackupVerificationError::InvalidReceipt { .. })
        ));
    }

    #[test]
    fn foreign_identity_anchor_or_key_substitution_is_rejected() {
        let f = seed_fixture("foreign", MNEMONIC);
        let r = receipt(&f);
        let id = identity(&f.session);
        let anchor = hybrid_anchor(&f.session);

        let mut other_chain = id.clone();
        other_chain.chain_id = "pulsedag-other".into();
        assert!(matches!(
            verify_wallet_hybrid_backup_verification_receipt(&r, &other_chain, &anchor),
            Err(WalletBackupVerificationError::IdentityMismatch)
        ));

        // A receipt from another wallet does not verify for this one.
        let g = seed_fixture(
            "foreign-b",
            "legal winner thank year wave sausage worth useful legal winner thank yellow",
        );
        let other = receipt(&g);
        assert!(verify_wallet_hybrid_backup_verification_receipt(&other, &id, &anchor).is_err());

        // Substituting the other wallet's key and address (self-consistent) still
        // fails against the expected anchor.
        let mut substituted = r.clone();
        substituted.hybrid_anchor_public_key = other.hybrid_anchor_public_key.clone();
        substituted.hybrid_anchor_address = other.hybrid_anchor_address.clone();
        assert!(matches!(
            verify_wallet_hybrid_backup_verification_receipt(&substituted, &id, &anchor),
            Err(WalletBackupVerificationError::IdentityMismatch)
        ));
        // Key swapped but address kept: the address no longer re-derives.
        let mut swapped = r.clone();
        swapped.hybrid_anchor_public_key = other.hybrid_anchor_public_key.clone();
        assert!(matches!(
            verify_wallet_hybrid_backup_verification_receipt(&swapped, &id, &anchor),
            Err(WalletBackupVerificationError::AnchorSignerMismatch)
        ));
    }

    #[test]
    fn v1_manifest_and_raw_key_wallet_cannot_produce_v2_receipts() {
        let f = seed_fixture("v1-manifest", MNEMONIC);
        let v1_manifest = export_watch_only_manifest(
            &f.session,
            WalletWatchOnlyScope::new(0, 1, 0).expect("scope"),
        )
        .expect("v1 manifest");
        let proof = prove_wallet_recovery_material(
            &identity(&f.session),
            &SecretString::new(MNEMONIC),
            None,
        )
        .expect("proof");
        assert!(matches!(
            create_wallet_hybrid_backup_verification_receipt(&f.session, &v1_manifest, &proof),
            Err(WalletBackupVerificationError::InvalidReceipt {
                field: "manifest_version",
                ..
            })
        ));

        // Export the valid seed manifest before constructing the unrelated wallet.
        let scope = WalletWatchOnlyScope::new(0, 1, 0).expect("scope");
        let seed_manifest = export_watch_only_manifest_hybrid(&f.session, scope).expect("seed");

        // Keystore v1 (raw key): no hybrid tree.
        let dir = test_dir("raw");
        let secret = WalletSecretKey::from_bytes([7_u8; ED25519_SECRET_KEY_BYTES]);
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
        let raw = unlock(&file);
        // No hybrid manifest can be exported, and a hybrid manifest from a seed
        // wallet is refused for this session.
        assert!(matches!(
            export_watch_only_manifest_hybrid(&raw, scope),
            Err(crate::WalletWatchOnlyOperationError::Session(
                WalletSessionError::WrongSecretKind
            ))
        ));
        assert!(matches!(
            create_wallet_hybrid_backup_verification_receipt(&raw, &seed_manifest, &proof),
            Err(WalletBackupVerificationError::WatchOnly(
                crate::WalletWatchOnlyOperationError::Manifest(
                    crate::WalletWatchOnlyError::AnchorMismatch
                )
            ))
        ));
        drop(raw);
        drop(file);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn structure_rejects_unknown_fields_and_bad_lengths() {
        let f = seed_fixture("structure", MNEMONIC);
        let r = receipt(&f);
        let mut json = serde_json::to_value(&r).unwrap();
        json["extra"] = serde_json::json!(1);
        assert!(serde_json::from_value::<WalletHybridBackupVerificationReceipt>(json).is_err());

        for tamper in [
            |r: &mut WalletHybridBackupVerificationReceipt| r.version = 1,
            |r: &mut WalletHybridBackupVerificationReceipt| r.signature.pop().map(drop).unwrap(),
            |r: &mut WalletHybridBackupVerificationReceipt| r.hybrid_anchor_public_key.push('0'),
            |r: &mut WalletHybridBackupVerificationReceipt| r.format = "other".into(),
        ] {
            let mut bad = r.clone();
            tamper(&mut bad);
            assert!(matches!(
                validate_hybrid_receipt_structure(&bad),
                Err(WalletBackupVerificationError::InvalidReceipt { .. })
            ));
        }
    }

    #[test]
    fn persistence_is_create_once_separate_from_v1_and_round_trips() {
        let f = seed_fixture("persist", MNEMONIC);
        let r = receipt(&f);
        let keystore = f.dir.join("wallet.json");
        let path = persist_wallet_hybrid_backup_verification_receipt(&keystore, &r).unwrap();
        assert_ne!(
            path,
            wallet_backup_verification_receipt_path(&keystore).unwrap()
        );
        assert!(matches!(
            persist_wallet_hybrid_backup_verification_receipt(&keystore, &r),
            Err(WalletBackupVerificationError::AlreadyExists)
        ));
        let loaded = load_wallet_hybrid_backup_verification_receipt(&keystore).unwrap();
        assert_eq!(loaded, r);
        assert!(fs::metadata(&path).unwrap().len() < 16 * 1024);
        verify_wallet_hybrid_backup_verification_receipt(
            &loaded,
            &identity(&f.session),
            &hybrid_anchor(&f.session),
        )
        .unwrap();
        let _ = &f.file;
    }
}
