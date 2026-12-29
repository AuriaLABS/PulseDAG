//! Offline command for checking PulseHash startup identity before daemon startup.

use std::{fs::File, io::Read, path::Path};

use anyhow::{anyhow, bail, Context, Result};
use pulsedag_core::{
    header_v3::BlockHeaderV3,
    hybrid_authorization::HybridAuthSignature,
    pqc::{decode_hybrid_public_key_v1, decode_hybrid_signature_v1},
    pulsehash_startup_study::{AuthenticatedD8Startup, D8StartupPin},
    ChainBindingV3,
};
use pulsedag_rpc::pulsehash_d8_study::PulseHashD8RpcHistory;
use serde::Deserialize;

pub const FLAG: &str = "--check-pulsehash-startup";
pub const ROCKSDB_FLAG: &str = "--check-pulsehash-rocksdb";
const USAGE: &str = concat!(
    "usage: pulsedagd --check-pulsehash-startup LOCAL_PIN_JSON SIGNED_PROFILE_JSON ",
    "[HISTORY_JSON EXPECTED_TIP] or ",
    "pulsedagd --check-pulsehash-rocksdb LOCAL_PIN_JSON SIGNED_PROFILE_JSON DB EXPECTED_TIP ",
    "GENERATION [TEMPLATE_JSON HISTORY_COMMITMENT]"
);
const MAX_DOCUMENT_BYTES: usize = 16 * 1024;
const MAX_HISTORY_BYTES: usize = 128 * 1024;
const D8_CHAIN: &str = "980c653a043b4f8ec541186165977652fe583bdf786877adaa7b0c03c99f465e";
const D8_GENESIS: &str = "50b854e057fdbc062e0a062fcc8ecdb24c9ee9b2a3a223053ba4e400b6a0bbd1";
const D8_ALGORITHM: &str = "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783";
const D8_CONFIG: &str = "2642c0358484762aff0b82d5f45e80cfa819490d8cd0e8b7ed49be1ecf254b90";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderHistory {
    genesis: BlockHeaderV3,
    headers: Vec<BlockHeaderV3>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalPin {
    pub chain_id: String,
    pub genesis: String,
    algorithm_digest: String,
    work_rule_digest: String,
    pub config_digest: String,
    pub genesis_timestamp_ns: u64,
    authority: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedProfile {
    payload: String,
    signature: String,
}

fn read_document<T: serde::de::DeserializeOwned>(path: &Path, limit: usize) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        bail!("document exceeds {limit} bytes");
    }
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

fn digest(field: &str, value: &str) -> Result<[u8; 32]> {
    hex::decode(value)
        .with_context(|| format!("invalid {field} hex"))?
        .try_into()
        .map_err(|_| anyhow!("{field} must encode 32 bytes"))
}

/// A local pin with the profile that its authority signed. Nothing in it is trusted
/// before [`StartupDocuments::authenticate`].
pub struct StartupDocuments {
    pub local: LocalPin,
    expected: D8StartupPin,
    ed25519: [u8; 32],
    ml_dsa_65: Vec<u8>,
    signature: HybridAuthSignature,
    payload: Vec<u8>,
}

impl StartupDocuments {
    pub fn read(local_path: &Path, signed_path: &Path) -> Result<Self> {
        let local: LocalPin = read_document(local_path, MAX_DOCUMENT_BYTES)?;
        let signed: SignedProfile = read_document(signed_path, MAX_DOCUMENT_BYTES)?;
        let binding =
            ChainBindingV3::new(local.chain_id.as_str(), digest("genesis", &local.genesis)?)?;
        let expected = D8StartupPin::new(
            binding,
            digest("algorithm digest", &local.algorithm_digest)?,
            digest("work rule digest", &local.work_rule_digest)?,
            digest("config digest", &local.config_digest)?,
            local.genesis_timestamp_ns,
        )
        .ok_or_else(|| anyhow!("invalid matrix/Q64/D=8 local identity or genesis pin"))?;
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
        Ok(Self {
            local,
            expected,
            ed25519,
            ml_dsa_65: authority.ml_dsa_65,
            signature,
            payload,
        })
    }

    pub fn authenticate(&self) -> Result<AuthenticatedD8Startup<'_>> {
        self.expected
            .authenticate(
                &self.payload,
                &self.ed25519,
                &self.ml_dsa_65,
                &self.signature,
            )
            .ok_or_else(|| anyhow!("PulseHash startup profile failed local pin authentication"))
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let (local_path, signed_path, history) = match args {
        [flag, local, signed] if flag == FLAG => (local, signed, None),
        [flag, local, signed, history, tip] if flag == FLAG => {
            (local, signed, Some((history, tip, None, None)))
        }
        [flag, local, signed, db, tip, generation, template @ ..] if flag == ROCKSDB_FLAG => {
            let generation = generation
                .parse::<u64>()
                .context("invalid expected generation")?;
            let template = match template {
                [] => None,
                [path, commitment] => Some((path, digest("history commitment", commitment)?)),
                _ => bail!("{USAGE}"),
            };
            (local, signed, Some((db, tip, Some(generation), template)))
        }
        _ => bail!("{USAGE}"),
    };
    let documents = StartupDocuments::read(Path::new(local_path), Path::new(signed_path))?;
    let local = &documents.local;
    let authenticated = documents.authenticate()?;
    let binding = authenticated.binding();
    let chain = binding.chain_id();
    let genesis = hex::encode(binding.genesis_hash());
    if let Some((path, tip, generation, template)) = history {
        if chain != D8_CHAIN
            || genesis != D8_GENESIS
            || local.algorithm_digest != D8_ALGORITHM
            || local.config_digest != D8_CONFIG
        {
            bail!("history check requires the pinned matrix Q64 D=8 study profile");
        }
        let path = Path::new(path);
        let history = match (generation, &template) {
            (Some(expected_generation), Some((_, commitment))) => {
                PulseHashD8RpcHistory::from_rocksdb_pinned(
                    path,
                    expected_generation,
                    chain,
                    &genesis,
                    tip,
                    commitment,
                )
            }
            (Some(expected_generation), None) => {
                PulseHashD8RpcHistory::from_rocksdb(path, expected_generation, chain, &genesis, tip)
            }
            (None, _) => {
                let history: HeaderHistory = read_document(path, MAX_HISTORY_BYTES)?;
                PulseHashD8RpcHistory::from_headers(
                    chain,
                    &genesis,
                    tip,
                    history.genesis,
                    history.headers,
                )
            }
        }
        .map_err(|error| anyhow!("{error}"))?;
        let mut result = serde_json::json!({
            "profile_authenticated": true,
            "chain_id": chain,
            "genesis": genesis,
            "expected_tip": tip,
            "next_difficulty_bits": history.expected_bits(),
        });
        if let Some(generation) = generation {
            result["generation"] = serde_json::json!(generation);
        }
        if let Some((template_path, commitment)) = template {
            let proposed: BlockHeaderV3 =
                read_document(Path::new(template_path), MAX_DOCUMENT_BYTES)?;
            // This CLI replays a fixed offline fixture, not wall-clock network
            // admission. An active node must provide its own trusted clock.
            let reference_ns = proposed.timestamp_ns;
            let header = history
                .build_authenticated_snapshot_template(&authenticated, proposed, reference_ns)
                .map_err(|error| anyhow!("{error}"))?;
            result["history_commitment"] = serde_json::json!(hex::encode(commitment));
            result["template"] = serde_json::to_value(header)?;
        }
        println!("{result}");
        return Ok(());
    }

    println!(
        "{}",
        serde_json::json!({
            "profile_authenticated": true,
            "chain_id": chain,
            "genesis": genesis,
        })
    );
    Ok(())
}
