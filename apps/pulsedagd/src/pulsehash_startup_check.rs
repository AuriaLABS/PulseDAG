//! Offline command for checking PulseHash startup identity before daemon startup.

use std::{fs::File, io::Read, path::Path};

use anyhow::{anyhow, bail, Context, Result};
use pulsedag_core::{
    hybrid_authorization::HybridAuthSignature,
    pqc::{decode_hybrid_public_key_v1, decode_hybrid_signature_v1},
    pulsehash_startup_study::StartupPin,
    ChainBindingV3,
};
use serde::Deserialize;

pub const FLAG: &str = "--check-pulsehash-startup";
const MAX_DOCUMENT_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPin {
    chain_id: String,
    genesis: String,
    algorithm_digest: String,
    config_digest: String,
    authority: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedProfile {
    payload: String,
    signature: String,
}

fn read_document<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(MAX_DOCUMENT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_DOCUMENT_BYTES {
        bail!("startup document exceeds {MAX_DOCUMENT_BYTES} bytes");
    }
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

fn digest(field: &str, value: &str) -> Result<[u8; 32]> {
    hex::decode(value)
        .with_context(|| format!("invalid {field} hex"))?
        .try_into()
        .map_err(|_| anyhow!("{field} must encode 32 bytes"))
}

pub fn run(args: &[String]) -> Result<()> {
    let [flag, local_path, signed_path] = args else {
        bail!("usage: pulsedagd {FLAG} LOCAL_PIN_JSON SIGNED_PROFILE_JSON");
    };
    if flag != FLAG {
        bail!("usage: pulsedagd {FLAG} LOCAL_PIN_JSON SIGNED_PROFILE_JSON");
    }
    let local: LocalPin = read_document(Path::new(local_path))?;
    let signed: SignedProfile = read_document(Path::new(signed_path))?;
    let binding = ChainBindingV3::new(local.chain_id, digest("genesis", &local.genesis)?)?;
    let expected = StartupPin::new(
        binding,
        digest("algorithm digest", &local.algorithm_digest)?,
        digest("config digest", &local.config_digest)?,
    )
    .ok_or_else(|| anyhow!("invalid effective chain ID in local pin"))?;
    let authority = decode_hybrid_public_key_v1(&local.authority)?;
    let ed25519: [u8; 32] = authority
        .ed25519
        .try_into()
        .map_err(|_| anyhow!("invalid Ed25519 public key length"))?;
    let signature = decode_hybrid_signature_v1(&signed.signature)?;
    let signature = HybridAuthSignature {
        ed25519: signature
            .ed25519
            .try_into()
            .map_err(|_| anyhow!("invalid Ed25519 signature length"))?,
        ml_dsa_65: signature.ml_dsa_65,
    };
    let payload = hex::decode(signed.payload).context("invalid signed startup payload hex")?;
    let authenticated = expected
        .authenticate(&payload, &ed25519, &authority.ml_dsa_65, &signature)
        .ok_or_else(|| anyhow!("PulseHash startup profile failed local pin authentication"))?;
    let binding = authenticated.binding();
    println!(
        "{}",
        serde_json::json!({
            "profile_authenticated": true,
            "chain_id": binding.chain_id(),
            "genesis": hex::encode(binding.genesis_hash()),
        })
    );
    Ok(())
}
