//! Persistent libp2p identity loading and first-start creation.

use libp2p::identity;
use pulsedag_core::errors::PulseError;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::now_unix;

pub const DEFAULT_P2P_IDENTITY_FILE: &str = "p2p/identity.key";

#[derive(Debug, Clone)]
pub struct P2pIdentityLoadResult {
    pub keypair: identity::Keypair,
    pub path: Option<PathBuf>,
    pub loaded_existing: bool,
    pub created_new: bool,
    pub peer_id_changed_since_previous_start: bool,
}

pub fn default_p2p_identity_path(data_dir: impl AsRef<Path>) -> PathBuf {
    data_dir.as_ref().join(DEFAULT_P2P_IDENTITY_FILE)
}

pub fn load_or_create_identity(path: Option<&Path>) -> Result<P2pIdentityLoadResult, PulseError> {
    let Some(path) = path else {
        return Ok(P2pIdentityLoadResult {
            keypair: identity::Keypair::generate_ed25519(),
            path: None,
            loaded_existing: false,
            created_new: true,
            peer_id_changed_since_previous_start: false,
        });
    };

    if path.exists() {
        let bytes = fs::read(path).map_err(|e| {
            PulseError::StorageError(format!(
                "failed reading p2p identity {}: {e}",
                path.display()
            ))
        })?;
        let keypair = identity::Keypair::from_protobuf_encoding(&bytes).map_err(|e| {
            PulseError::StorageError(format!(
                "failed decoding p2p identity {}; refusing to generate replacement: {e}",
                path.display()
            ))
        })?;
        return Ok(P2pIdentityLoadResult {
            keypair,
            path: Some(path.to_path_buf()),
            loaded_existing: true,
            created_new: false,
            peer_id_changed_since_previous_start: false,
        });
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            PulseError::StorageError(format!(
                "failed creating p2p identity directory {}: {e}",
                parent.display()
            ))
        })?;
    }
    let keypair = identity::Keypair::generate_ed25519();
    let bytes = keypair
        .to_protobuf_encoding()
        .map_err(|e| PulseError::StorageError(format!("failed encoding new p2p identity: {e}")))?;
    let tmp_path = path.with_extension(format!("key.tmp.{}.{}", std::process::id(), now_unix()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    {
        use std::io::Write;
        let mut file = options.open(&tmp_path).map_err(|e| {
            PulseError::StorageError(format!(
                "failed creating temporary p2p identity {}: {e}",
                tmp_path.display()
            ))
        })?;
        file.write_all(&bytes).map_err(|e| {
            PulseError::StorageError(format!(
                "failed writing temporary p2p identity {}: {e}",
                tmp_path.display()
            ))
        })?;
        file.sync_all().map_err(|e| {
            PulseError::StorageError(format!(
                "failed syncing temporary p2p identity {}: {e}",
                tmp_path.display()
            ))
        })?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        PulseError::StorageError(format!(
            "failed installing p2p identity {}: {e}",
            path.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(P2pIdentityLoadResult {
        keypair,
        path: Some(path.to_path_buf()),
        loaded_existing: false,
        created_new: true,
        peer_id_changed_since_previous_start: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_restart_same_data_dir_keeps_peer_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_p2p_identity_path(dir.path());
        let first = load_or_create_identity(Some(&path)).unwrap();
        let first_peer = first.keypair.public().to_peer_id();
        assert!(first.created_new);
        let second = load_or_create_identity(Some(&path)).unwrap();
        assert!(second.loaded_existing);
        assert_eq!(first_peer, second.keypair.public().to_peer_id());
    }

    #[test]
    fn identity_explicit_file_restart_keeps_peer_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("explicit.key");
        let first = load_or_create_identity(Some(&path)).unwrap();
        let second = load_or_create_identity(Some(&path)).unwrap();
        assert_eq!(
            first.keypair.public().to_peer_id(),
            second.keypair.public().to_peer_id()
        );
    }

    #[test]
    fn identity_different_data_dirs_produce_different_peer_ids() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ka = load_or_create_identity(Some(&default_p2p_identity_path(a.path()))).unwrap();
        let kb = load_or_create_identity(Some(&default_p2p_identity_path(b.path()))).unwrap();
        assert_ne!(
            ka.keypair.public().to_peer_id(),
            kb.keypair.public().to_peer_id()
        );
    }

    #[test]
    fn identity_corrupted_file_fails_without_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = default_p2p_identity_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not-a-libp2p-key").unwrap();
        let err = load_or_create_identity(Some(&path))
            .unwrap_err()
            .to_string();
        assert!(err.contains("refusing to generate replacement"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"not-a-libp2p-key");
    }
}
