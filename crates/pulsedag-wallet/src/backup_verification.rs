use std::{
    error::Error,
    ffi::OsString,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use pulsedag_core::address_from_public_key;
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};

use crate::{
    derive_wallet_key_from_seed, verify_watch_only_manifest, wallet_seed_from_mnemonic,
    SecretString, WalletDerivationBranch, WalletDeterministicError, WalletNetworkContext,
    WalletSession, WalletSessionError, WalletSessionIdentity, WalletWatchOnlyManifest,
    WalletWatchOnlyOperationError, WALLET_DERIVATION_MAX_INDEX,
};

pub const WALLET_BACKUP_VERIFICATION_FORMAT: &str = "pulsedag-wallet-backup-verification";
pub const WALLET_BACKUP_VERIFICATION_VERSION: u32 = 1;
pub const WALLET_BACKUP_VERIFICATION_DOMAIN_V1: &[u8] = b"PulseDAG:wallet-backup-verification:v1";
pub const WALLET_BACKUP_VERIFICATION_MAX_BYTES: u64 = 16 * 1024;
pub const WALLET_RECOVERY_MATERIAL_PROOF_VERSION: u32 = 1;
const TEMP_ATTEMPTS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletRecoveryMaterialProof {
    identity: WalletSessionIdentity,
}

impl WalletRecoveryMaterialProof {
    /// Identity whose anchor the recovery material re-derived.
    pub(crate) fn identity(&self) -> &WalletSessionIdentity {
        &self.identity
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WalletBackupVerificationReceipt {
    pub format: String,
    pub version: u32,
    pub network_profile: String,
    pub chain_id: String,
    pub wallet_anchor_address: String,
    pub manifest_checksum_hex: String,
    pub manifest_account: u32,
    pub recovery_proof_version: u32,
    pub signer_public_key_hex: String,
    pub signature_hex: String,
}

#[derive(Debug)]
pub enum WalletBackupVerificationError {
    InvalidReceipt {
        field: &'static str,
        reason: &'static str,
    },
    IdentityMismatch,
    RecoveryMaterialMismatch,
    AnchorSignerMismatch,
    InvalidSignature,
    AlreadyExists,
    InvalidPath(&'static str),
    UnsafePath(&'static str),
    TooLarge {
        limit: u64,
        actual: u64,
    },
    RandomnessUnavailable,
    /// Hybrid (receipt v2) signing failed; nothing was produced.
    HybridSigning(pulsedag_crypto::tx_signing_v3::TxSigningV3Error),
    WatchOnly(WalletWatchOnlyOperationError),
    Session(WalletSessionError),
    Deterministic(WalletDeterministicError),
    Json(serde_json::Error),
    Io(&'static str, io::Error),
}

impl fmt::Display for WalletBackupVerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidReceipt { field, reason } => {
                write!(
                    f,
                    "invalid wallet backup verification receipt field {field}: {reason}"
                )
            }
            Self::IdentityMismatch => f.write_str(
                "wallet backup verification receipt does not match unlocked wallet identity",
            ),
            Self::RecoveryMaterialMismatch => {
                f.write_str("recovery mnemonic/passphrase does not restore this wallet anchor")
            }
            Self::AnchorSignerMismatch => {
                f.write_str("wallet backup verification signer does not control the wallet anchor")
            }
            Self::InvalidSignature => {
                f.write_str("wallet backup verification receipt signature is invalid")
            }
            Self::AlreadyExists => f.write_str("wallet backup verification receipt already exists"),
            Self::InvalidPath(reason) => {
                write!(
                    f,
                    "invalid wallet backup verification receipt path: {reason}"
                )
            }
            Self::UnsafePath(reason) => {
                write!(
                    f,
                    "unsafe wallet backup verification receipt path: {reason}"
                )
            }
            Self::TooLarge { limit, actual } => {
                write!(
                    f,
                    "wallet backup verification receipt too large ({actual} bytes > {limit} bytes)"
                )
            }
            Self::RandomnessUnavailable => {
                f.write_str("operating-system randomness is unavailable")
            }
            Self::HybridSigning(error) => {
                write!(
                    f,
                    "wallet backup verification hybrid signing failed: {error}"
                )
            }
            Self::WatchOnly(error) => write!(f, "wallet backup verification failed: {error}"),
            Self::Session(error) => write!(f, "wallet backup verification session failed: {error}"),
            Self::Deterministic(error) => {
                write!(f, "wallet recovery material validation failed: {error}")
            }
            Self::Json(_) => f.write_str("wallet backup verification receipt JSON is invalid"),
            Self::Io(operation, _) => {
                write!(
                    f,
                    "wallet backup verification receipt I/O failed during {operation}"
                )
            }
        }
    }
}

impl Error for WalletBackupVerificationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::WatchOnly(error) => Some(error),
            Self::Session(error) => Some(error),
            Self::Deterministic(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Io(_, error) => Some(error),
            _ => None,
        }
    }
}

impl From<WalletWatchOnlyOperationError> for WalletBackupVerificationError {
    fn from(value: WalletWatchOnlyOperationError) -> Self {
        Self::WatchOnly(value)
    }
}

impl From<WalletSessionError> for WalletBackupVerificationError {
    fn from(value: WalletSessionError) -> Self {
        Self::Session(value)
    }
}

impl From<WalletDeterministicError> for WalletBackupVerificationError {
    fn from(value: WalletDeterministicError) -> Self {
        Self::Deterministic(value)
    }
}

pub fn prove_wallet_recovery_material(
    expected_identity: &WalletSessionIdentity,
    mnemonic: &SecretString,
    bip39_passphrase: Option<&SecretString>,
) -> Result<WalletRecoveryMaterialProof, WalletBackupVerificationError> {
    let seed = wallet_seed_from_mnemonic(mnemonic, bip39_passphrase)?;
    let network = WalletNetworkContext::new(
        &expected_identity.network_profile,
        &expected_identity.chain_id,
    )?;
    let anchor =
        derive_wallet_key_from_seed(&seed, &network, 0, WalletDerivationBranch::Receive, 0)?;
    if anchor.address() != expected_identity.address {
        return Err(WalletBackupVerificationError::RecoveryMaterialMismatch);
    }
    Ok(WalletRecoveryMaterialProof {
        identity: expected_identity.clone(),
    })
}

pub fn create_wallet_backup_verification_receipt(
    session: &WalletSession,
    manifest: &WalletWatchOnlyManifest,
    recovery_proof: &WalletRecoveryMaterialProof,
) -> Result<WalletBackupVerificationReceipt, WalletBackupVerificationError> {
    verify_watch_only_manifest(session, manifest)?;
    let identity = session
        .status()
        .identity
        .ok_or(WalletBackupVerificationError::Session(
            WalletSessionError::Locked,
        ))?;
    if recovery_proof.identity != identity {
        return Err(WalletBackupVerificationError::RecoveryMaterialMismatch);
    }
    let expected_identity = identity.clone();
    let message = canonical_receipt_message(
        &identity.network_profile,
        &identity.chain_id,
        &identity.address,
        manifest.checksum_hex(),
        manifest.account(),
        WALLET_RECOVERY_MATERIAL_PROOF_VERSION,
    )?;

    let (signer_address, signer_public_key_hex, signature_hex) =
        session.with_derived_key(0, WalletDerivationBranch::Receive, 0, |derived| {
            let signing_key = SigningKey::from_bytes(derived.secret_key().expose_secret());
            (
                derived.address().to_string(),
                derived.public_key_hex().to_string(),
                hex::encode(signing_key.sign(&message).to_bytes()),
            )
        })?;
    if signer_address != identity.address {
        return Err(WalletBackupVerificationError::AnchorSignerMismatch);
    }

    let receipt = WalletBackupVerificationReceipt {
        format: WALLET_BACKUP_VERIFICATION_FORMAT.to_string(),
        version: WALLET_BACKUP_VERIFICATION_VERSION,
        network_profile: identity.network_profile,
        chain_id: identity.chain_id,
        wallet_anchor_address: identity.address,
        manifest_checksum_hex: manifest.checksum_hex().to_string(),
        manifest_account: manifest.account(),
        recovery_proof_version: WALLET_RECOVERY_MATERIAL_PROOF_VERSION,
        signer_public_key_hex,
        signature_hex,
    };
    verify_wallet_backup_verification_receipt(&receipt, &expected_identity)?;
    Ok(receipt)
}

pub fn verify_wallet_backup_verification_receipt(
    receipt: &WalletBackupVerificationReceipt,
    expected_identity: &WalletSessionIdentity,
) -> Result<(), WalletBackupVerificationError> {
    validate_receipt_structure(receipt)?;
    if receipt.network_profile != expected_identity.network_profile
        || receipt.chain_id != expected_identity.chain_id
        || receipt.wallet_anchor_address != expected_identity.address
    {
        return Err(WalletBackupVerificationError::IdentityMismatch);
    }
    if address_from_public_key(&receipt.signer_public_key_hex) != receipt.wallet_anchor_address {
        return Err(WalletBackupVerificationError::AnchorSignerMismatch);
    }

    let public_key: [u8; 32] = hex::decode(&receipt.signer_public_key_hex)
        .map_err(|_| invalid("signer_public_key_hex", "must be canonical hexadecimal"))?
        .try_into()
        .map_err(|_| invalid("signer_public_key_hex", "must encode exactly 32 bytes"))?;
    let signature: [u8; 64] = hex::decode(&receipt.signature_hex)
        .map_err(|_| invalid("signature_hex", "must be canonical hexadecimal"))?
        .try_into()
        .map_err(|_| invalid("signature_hex", "must encode exactly 64 bytes"))?;
    let verifying_key = VerifyingKey::from_bytes(&public_key)
        .map_err(|_| invalid("signer_public_key_hex", "is not a valid Ed25519 public key"))?;
    let message = canonical_receipt_message(
        &receipt.network_profile,
        &receipt.chain_id,
        &receipt.wallet_anchor_address,
        &receipt.manifest_checksum_hex,
        receipt.manifest_account,
        receipt.recovery_proof_version,
    )?;
    verifying_key
        .verify_strict(&message, &Signature::from_bytes(&signature))
        .map_err(|_| WalletBackupVerificationError::InvalidSignature)
}

pub fn wallet_backup_verification_receipt_path(
    keystore_path: &Path,
) -> Result<PathBuf, WalletBackupVerificationError> {
    let name = keystore_path
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or(WalletBackupVerificationError::InvalidPath(
            "keystore file name is required",
        ))?;
    let parent = keystore_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut receipt_name = OsString::from(name);
    receipt_name.push(".backup-verified.json");
    Ok(parent.join(receipt_name))
}

pub fn load_wallet_backup_verification_receipt(
    keystore_path: &Path,
) -> Result<WalletBackupVerificationReceipt, WalletBackupVerificationError> {
    let bytes = read_receipt_file(&wallet_backup_verification_receipt_path(keystore_path)?)?;
    let receipt = serde_json::from_slice::<WalletBackupVerificationReceipt>(&bytes)
        .map_err(WalletBackupVerificationError::Json)?;
    validate_receipt_structure(&receipt)?;
    Ok(receipt)
}

/// Reads a receipt file without following symlinks, capped at
/// [`WALLET_BACKUP_VERIFICATION_MAX_BYTES`]. Shared by receipt v1 and v2.
pub(crate) fn read_receipt_file(path: &Path) -> Result<Vec<u8>, WalletBackupVerificationError> {
    let mut file = open_receipt_readonly(path)?;
    let metadata = file
        .metadata()
        .map_err(|error| ioerr("inspect receipt", error))?;
    if !metadata.is_file() {
        return Err(WalletBackupVerificationError::UnsafePath(
            "receipt target must be a regular file",
        ));
    }
    ensure_size(metadata.len())?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    Read::by_ref(&mut file)
        .take(WALLET_BACKUP_VERIFICATION_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| ioerr("read receipt", error))?;
    ensure_size(bytes.len() as u64)?;
    Ok(bytes)
}

pub fn persist_wallet_backup_verification_receipt(
    keystore_path: &Path,
    receipt: &WalletBackupVerificationReceipt,
) -> Result<PathBuf, WalletBackupVerificationError> {
    validate_receipt_structure(receipt)?;
    let mut payload =
        serde_json::to_vec_pretty(receipt).map_err(WalletBackupVerificationError::Json)?;
    payload.push(b'\n');
    publish_receipt_file(
        &wallet_backup_verification_receipt_path(keystore_path)?,
        &payload,
    )
}

/// Atomically publishes `payload` at `path` without replacing an existing file
/// (temporary file, fsync, hard link, directory fsync). Shared by receipt v1 and v2.
pub(crate) fn publish_receipt_file(
    path: &Path,
    payload: &[u8],
) -> Result<PathBuf, WalletBackupVerificationError> {
    let path = path.to_path_buf();
    reject_symlink(&path)?;
    match fs::metadata(&path) {
        Ok(_) => return Err(WalletBackupVerificationError::AlreadyExists),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(ioerr("inspect receipt target", error)),
    }

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !fs::metadata(parent)
        .map_err(|error| ioerr("inspect receipt parent", error))?
        .is_dir()
    {
        return Err(WalletBackupVerificationError::InvalidPath(
            "receipt parent must be an existing directory",
        ));
    }

    ensure_size(payload.len() as u64)?;

    for _ in 0..TEMP_ATTEMPTS {
        let mut random = [0_u8; 8];
        OsRng
            .try_fill_bytes(&mut random)
            .map_err(|_| WalletBackupVerificationError::RandomnessUnavailable)?;
        let mut temp_name = path
            .file_name()
            .ok_or(WalletBackupVerificationError::InvalidPath(
                "receipt file name is required",
            ))?
            .to_os_string();
        temp_name.push(format!(".tmp-{}", hex::encode(random)));
        let temp_path = parent.join(temp_name);
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&temp_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ioerr("create temporary receipt", error)),
        };
        if let Err(error) = file.write_all(payload) {
            let _ = fs::remove_file(&temp_path);
            return Err(ioerr("write temporary receipt", error));
        }
        if let Err(error) = file.sync_all() {
            let _ = fs::remove_file(&temp_path);
            return Err(ioerr("sync temporary receipt", error));
        }
        drop(file);

        match fs::hard_link(&temp_path, &path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&temp_path);
                return Err(WalletBackupVerificationError::AlreadyExists);
            }
            Err(error) => {
                let _ = fs::remove_file(&temp_path);
                return Err(ioerr("publish receipt without replacement", error));
            }
        }
        let _ = fs::remove_file(&temp_path);

        #[cfg(unix)]
        {
            File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| ioerr("sync receipt directory", error))?;
        }

        return Ok(path);
    }

    Err(ioerr(
        "allocate temporary receipt name",
        io::Error::new(io::ErrorKind::AlreadyExists, "temporary name collisions"),
    ))
}

fn validate_receipt_structure(
    receipt: &WalletBackupVerificationReceipt,
) -> Result<(), WalletBackupVerificationError> {
    if receipt.format != WALLET_BACKUP_VERIFICATION_FORMAT {
        return Err(invalid("format", "unsupported receipt format"));
    }
    if receipt.version != WALLET_BACKUP_VERIFICATION_VERSION {
        return Err(invalid("version", "unsupported receipt version"));
    }
    validate_text("network_profile", &receipt.network_profile)?;
    validate_text("chain_id", &receipt.chain_id)?;
    validate_text("wallet_anchor_address", &receipt.wallet_anchor_address)?;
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
    validate_hex_len("signer_public_key_hex", &receipt.signer_public_key_hex, 32)?;
    validate_hex_len("signature_hex", &receipt.signature_hex, 64)
}

fn canonical_receipt_message(
    network_profile: &str,
    chain_id: &str,
    wallet_anchor_address: &str,
    manifest_checksum_hex: &str,
    manifest_account: u32,
    recovery_proof_version: u32,
) -> Result<Vec<u8>, WalletBackupVerificationError> {
    validate_text("network_profile", network_profile)?;
    validate_text("chain_id", chain_id)?;
    validate_text("wallet_anchor_address", wallet_anchor_address)?;
    validate_hex_len("manifest_checksum_hex", manifest_checksum_hex, 32)?;

    let checksum = hex::decode(manifest_checksum_hex)
        .map_err(|_| invalid("manifest_checksum_hex", "must be canonical hexadecimal"))?;
    let mut out = Vec::with_capacity(192);
    encode_len_prefixed(&mut out, WALLET_BACKUP_VERIFICATION_DOMAIN_V1)?;
    out.extend_from_slice(&WALLET_BACKUP_VERIFICATION_VERSION.to_be_bytes());
    encode_len_prefixed(&mut out, network_profile.as_bytes())?;
    encode_len_prefixed(&mut out, chain_id.as_bytes())?;
    encode_len_prefixed(&mut out, wallet_anchor_address.as_bytes())?;
    out.extend_from_slice(&checksum);
    out.extend_from_slice(&manifest_account.to_be_bytes());
    out.extend_from_slice(&recovery_proof_version.to_be_bytes());
    Ok(out)
}

#[cfg(test)]
fn receipt_identity(receipt: &WalletBackupVerificationReceipt) -> WalletSessionIdentity {
    WalletSessionIdentity {
        network_profile: receipt.network_profile.clone(),
        chain_id: receipt.chain_id.clone(),
        address: receipt.wallet_anchor_address.clone(),
    }
}

pub(crate) fn encode_len_prefixed(
    out: &mut Vec<u8>,
    value: &[u8],
) -> Result<(), WalletBackupVerificationError> {
    let len = u32::try_from(value.len())
        .map_err(|_| invalid("canonical_message", "field length exceeds u32"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

pub(crate) fn validate_text(
    field: &'static str,
    value: &str,
) -> Result<(), WalletBackupVerificationError> {
    if value.is_empty() || value.trim() != value {
        return Err(invalid(field, "must be non-empty canonical text"));
    }
    Ok(())
}

pub(crate) fn validate_hex_len(
    field: &'static str,
    value: &str,
    expected_bytes: usize,
) -> Result<(), WalletBackupVerificationError> {
    if value.len() != expected_bytes.saturating_mul(2) {
        return Err(invalid(field, "has an unexpected encoded length"));
    }
    let decoded =
        hex::decode(value).map_err(|_| invalid(field, "must be canonical hexadecimal"))?;
    if hex::encode(decoded) != value {
        return Err(invalid(field, "must use canonical lowercase hexadecimal"));
    }
    Ok(())
}

fn open_receipt_readonly(path: &Path) -> Result<File, WalletBackupVerificationError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        options.open(path).map_err(|error| {
            if error.raw_os_error() == Some(libc::ELOOP) {
                WalletBackupVerificationError::UnsafePath(
                    "receipt target must not be a symbolic link",
                )
            } else {
                ioerr("open receipt", error)
            }
        })
    }

    #[cfg(not(unix))]
    {
        reject_symlink(path)?;
        File::open(path).map_err(|error| ioerr("open receipt", error))
    }
}

fn reject_symlink(path: &Path) -> Result<(), WalletBackupVerificationError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(
            WalletBackupVerificationError::UnsafePath("receipt target must not be a symbolic link"),
        ),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ioerr("inspect receipt path", error)),
    }
}

fn ensure_size(actual: u64) -> Result<(), WalletBackupVerificationError> {
    if actual > WALLET_BACKUP_VERIFICATION_MAX_BYTES {
        return Err(WalletBackupVerificationError::TooLarge {
            limit: WALLET_BACKUP_VERIFICATION_MAX_BYTES,
            actual,
        });
    }
    Ok(())
}

pub(crate) fn invalid(field: &'static str, reason: &'static str) -> WalletBackupVerificationError {
    WalletBackupVerificationError::InvalidReceipt { field, reason }
}

fn ioerr(operation: &'static str, error: io::Error) -> WalletBackupVerificationError {
    WalletBackupVerificationError::Io(operation, error)
}

#[cfg(test)]
mod tests {
    use sha2::Digest;

    use super::*;

    fn signed_receipt(seed: u8, genesis_label: &str) -> WalletBackupVerificationReceipt {
        let signing_key = SigningKey::from_bytes(&[seed; 32]);
        let public_key = hex::encode(signing_key.verifying_key().to_bytes());
        let anchor = address_from_public_key(&public_key);
        let checksum = hex::encode(sha2::Sha256::digest(genesis_label.as_bytes()));
        let message = canonical_receipt_message(
            "testnet",
            "pulsedag-testnet",
            &anchor,
            &checksum,
            0,
            WALLET_RECOVERY_MATERIAL_PROOF_VERSION,
        )
        .unwrap();
        WalletBackupVerificationReceipt {
            format: WALLET_BACKUP_VERIFICATION_FORMAT.to_string(),
            version: WALLET_BACKUP_VERIFICATION_VERSION,
            network_profile: "testnet".to_string(),
            chain_id: "pulsedag-testnet".to_string(),
            wallet_anchor_address: anchor,
            manifest_checksum_hex: checksum,
            manifest_account: 0,
            recovery_proof_version: WALLET_RECOVERY_MATERIAL_PROOF_VERSION,
            signer_public_key_hex: public_key,
            signature_hex: hex::encode(signing_key.sign(&message).to_bytes()),
        }
    }

    #[test]
    fn signed_receipt_binds_wallet_network_anchor_and_manifest() {
        let receipt = signed_receipt(7, "backup-a");
        let identity = receipt_identity(&receipt);
        verify_wallet_backup_verification_receipt(&receipt, &identity).unwrap();

        let mut tampered = receipt.clone();
        tampered.manifest_checksum_hex = hex::encode(sha2::Sha256::digest(b"backup-b"));
        assert!(matches!(
            verify_wallet_backup_verification_receipt(&tampered, &identity),
            Err(WalletBackupVerificationError::InvalidSignature)
        ));

        let foreign = WalletSessionIdentity {
            network_profile: identity.network_profile,
            chain_id: "pulsedag-mainnet".to_string(),
            address: identity.address,
        };
        assert!(matches!(
            verify_wallet_backup_verification_receipt(&receipt, &foreign),
            Err(WalletBackupVerificationError::IdentityMismatch)
        ));

        let substitute_key = SigningKey::from_bytes(&[8_u8; 32]);
        let mut substituted_signer = receipt.clone();
        substituted_signer.signer_public_key_hex =
            hex::encode(substitute_key.verifying_key().to_bytes());
        let substitute_message = canonical_receipt_message(
            &substituted_signer.network_profile,
            &substituted_signer.chain_id,
            &substituted_signer.wallet_anchor_address,
            &substituted_signer.manifest_checksum_hex,
            substituted_signer.manifest_account,
            substituted_signer.recovery_proof_version,
        )
        .unwrap();
        substituted_signer.signature_hex =
            hex::encode(substitute_key.sign(&substitute_message).to_bytes());
        assert!(matches!(
            verify_wallet_backup_verification_receipt(
                &substituted_signer,
                &receipt_identity(&receipt)
            ),
            Err(WalletBackupVerificationError::AnchorSignerMismatch)
        ));
    }

    #[test]
    fn concurrent_receipt_publication_never_replaces_the_winner() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let dir = std::env::temp_dir().join(format!(
            "pulsedag-backup-verification-race-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        fs::create_dir(&dir).unwrap();
        let keystore = dir.join("wallet.json");
        fs::write(&keystore, b"fixture").unwrap();

        let first = signed_receipt(11, "backup-first");
        let second = signed_receipt(12, "backup-second");
        let barrier = Arc::new(Barrier::new(3));

        let spawn = |receipt: WalletBackupVerificationReceipt| {
            let barrier = Arc::clone(&barrier);
            let keystore = keystore.clone();
            thread::spawn(move || {
                barrier.wait();
                persist_wallet_backup_verification_receipt(&keystore, &receipt).map(|_| receipt)
            })
        };
        let a = spawn(first);
        let b = spawn(second);
        barrier.wait();

        let a = a.join().unwrap();
        let b = b.join().unwrap();
        assert_eq!((a.is_ok() as usize) + (b.is_ok() as usize), 1);
        assert!(
            matches!(&a, Err(WalletBackupVerificationError::AlreadyExists))
                || matches!(&b, Err(WalletBackupVerificationError::AlreadyExists))
        );

        let winner = if let Ok(receipt) = a {
            receipt
        } else {
            b.unwrap()
        };
        assert_eq!(
            load_wallet_backup_verification_receipt(&keystore).unwrap(),
            winner
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn receipt_loader_rejects_symlink_without_following() {
        use std::os::unix::fs::symlink;

        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let dir = std::env::temp_dir().join(format!(
            "pulsedag-backup-verification-symlink-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        fs::create_dir(&dir).unwrap();
        let keystore = dir.join("wallet.json");
        fs::write(&keystore, b"fixture").unwrap();

        let target = dir.join("target.json");
        fs::write(&target, b"{}").unwrap();
        let receipt_path = wallet_backup_verification_receipt_path(&keystore).unwrap();
        symlink(&target, &receipt_path).unwrap();

        assert!(matches!(
            load_wallet_backup_verification_receipt(&keystore),
            Err(WalletBackupVerificationError::UnsafePath(_))
        ));

        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn receipt_loader_rejects_fifo_without_blocking() {
        use std::process::Command;

        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let dir = std::env::temp_dir().join(format!(
            "pulsedag-backup-verification-fifo-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        fs::create_dir(&dir).unwrap();
        let keystore = dir.join("wallet.json");
        fs::write(&keystore, b"fixture").unwrap();
        let receipt_path = wallet_backup_verification_receipt_path(&keystore).unwrap();

        let status = Command::new("mkfifo")
            .arg(&receipt_path)
            .status()
            .expect("mkfifo must be available on Unix CI");
        assert!(status.success());

        assert!(matches!(
            load_wallet_backup_verification_receipt(&keystore),
            Err(WalletBackupVerificationError::UnsafePath(
                "receipt target must be a regular file"
            ))
        ));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn receipt_persistence_is_create_once_and_tamper_visible() {
        let mut random = [0_u8; 8];
        OsRng.fill_bytes(&mut random);
        let dir = std::env::temp_dir().join(format!(
            "pulsedag-backup-verification-{}-{}",
            std::process::id(),
            hex::encode(random)
        ));
        fs::create_dir(&dir).unwrap();
        let keystore = dir.join("wallet.json");
        fs::write(&keystore, b"fixture").unwrap();

        let receipt = signed_receipt(9, "backup");
        let path = persist_wallet_backup_verification_receipt(&keystore, &receipt).unwrap();
        assert_eq!(
            load_wallet_backup_verification_receipt(&keystore).unwrap(),
            receipt
        );
        assert!(matches!(
            persist_wallet_backup_verification_receipt(&keystore, &receipt),
            Err(WalletBackupVerificationError::AlreadyExists)
        ));

        fs::write(&path, b"{\"tampered\":true}").unwrap();
        assert!(load_wallet_backup_verification_receipt(&keystore).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn small_order_key_forgery_is_rejected() {
        // Compressed identity key with R = identity and S = 0: plain `verify`
        // accepts it for every message; `verify_strict` does not.
        let mut receipt = signed_receipt(7, "backup-a");
        receipt.signer_public_key_hex = format!("01{}", "00".repeat(31));
        receipt.wallet_anchor_address = address_from_public_key(&receipt.signer_public_key_hex);
        receipt.signature_hex = format!("01{}", "00".repeat(63));
        let identity = receipt_identity(&receipt);
        assert!(matches!(
            verify_wallet_backup_verification_receipt(&receipt, &identity),
            Err(WalletBackupVerificationError::InvalidSignature)
        ));
    }
}
