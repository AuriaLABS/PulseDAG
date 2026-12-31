//! One CPU receipt against a trusted local K=32 settlement study node.
//! Authentication covers the local identity, not the HTTP transport.

use std::{fs::File, io::Read, net::SocketAddr, ops::ControlFlow, time::Duration};

use anyhow::{anyhow, bail, ensure, Context, Result};
use pulsedag_core::{
    hybrid_authorization::HybridAuthSignature,
    pow_v3::{pulsehash_cpu_study::CpuProfile, K32_SETTLEMENT_CHAIN},
    pqc::{decode_hybrid_public_key_v1, decode_hybrid_signature_v1},
    pulsehash_startup_study::D8StartupPin,
    ChainBindingV3,
};
use pulsedag_miner::gd08_worker::{Gd08Worker, Gd08WorkerEvent};
use serde::Deserialize;

const USAGE: &str = concat!(
    "usage: pulsedag-miner --gd08-study LOCAL_PIN_JSON SIGNED_PROFILE_JSON ",
    "LOOPBACK_IP:PORT LANE STRIDE"
);
const LIMIT: u64 = 16 * 1024;
// Independent pins from docs/fixtures/pulsehash_v1_1_k32_settlement.json.
const GENESIS: &str = "2f37698e62394c0a894b9613825aa2a2961c2d8a54c9f1a02461c274711fb73f";
const CONFIG: &str = "0e7b787b3e4917df18b3fa3c983dabb3352c103d8de66b562621744ab54eabac";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalPin {
    chain_id: String,
    genesis: String,
    algorithm_digest: String,
    work_rule_digest: String,
    config_digest: String,
    genesis_timestamp_ns: u64,
    authority: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedProfile {
    payload: String,
    signature: String,
}

fn document<T: serde::de::DeserializeOwned>(path: &str) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "oversized GD-08 document");
    Ok(serde_json::from_slice(&bytes)?)
}

fn digest(value: &str) -> Result<[u8; 32]> {
    hex::decode(value)?
        .try_into()
        .map_err(|_| anyhow!("expected a 32-byte digest"))
}

fn profile(local: &str, signed: &str) -> Result<CpuProfile> {
    let pin: LocalPin = document(local)?;
    ensure!(
        pin.chain_id == K32_SETTLEMENT_CHAIN
            && pin.genesis == GENESIS
            && pin.config_digest == CONFIG
            && pin.genesis_timestamp_ns == 1_800_000_000_000_000_001,
        "GD-08 is restricted to the K=32 settlement study"
    );
    let expected = D8StartupPin::new(
        ChainBindingV3::new(pin.chain_id, digest(&pin.genesis)?)?,
        digest(&pin.algorithm_digest)?,
        digest(&pin.work_rule_digest)?,
        digest(&pin.config_digest)?,
        pin.genesis_timestamp_ns,
    )
    .ok_or_else(|| anyhow!("invalid D=8 local identity"))?;
    let authority = decode_hybrid_public_key_v1(&pin.authority)?;
    let ed: [u8; 32] = authority
        .ed25519
        .try_into()
        .map_err(|_| anyhow!("invalid Ed25519 public key"))?;
    let signed: SignedProfile = document(signed)?;
    let signature = decode_hybrid_signature_v1(&signed.signature)?;
    let signature = HybridAuthSignature {
        ed25519: signature
            .ed25519
            .try_into()
            .map_err(|_| anyhow!("invalid Ed25519 signature"))?,
        ml_dsa_65: signature.ml_dsa_65,
    };
    let payload = hex::decode(signed.payload)?;
    let verified = expected
        .authenticate(&payload, &ed, &authority.ml_dsa_65, &signature)
        .ok_or_else(|| anyhow!("failed D=8 startup authentication"))?;
    Ok(CpuProfile::new(verified.binding().chain_id())?)
}

pub async fn run(args: &[String]) -> Result<()> {
    let [flag, local, signed, address, lane, stride] = args else {
        bail!("{USAGE}");
    };
    ensure!(flag == "--gd08-study", "{USAGE}");
    let node: SocketAddr = address.parse()?;
    ensure!(
        node.ip().is_loopback() && node.port() != 0,
        "GD-08 requires a loopback address and a nonzero port"
    );
    let worker = Gd08Worker::new(
        node,
        "/",
        profile(local, signed)?,
        lane.parse()?,
        stride.parse()?,
    )?;
    let mut outcome = None;
    let run = worker.run(|event| {
        if matches!(event, Gd08WorkerEvent::Retrying(_)) {
            return ControlFlow::Continue(());
        }
        outcome = Some(event);
        ControlFlow::Break(())
    });
    tokio::time::timeout(Duration::from_secs(90), run)
        .await
        .context("GD-08 study timed out, outcome unknown")??;
    match outcome {
        Some(Gd08WorkerEvent::Mined(hash)) => println!("GD08_STUDY_RECEIPT {hash}"),
        Some(Gd08WorkerEvent::Stale(hash)) => bail!("stale GD-08 job for {hash}"),
        Some(Gd08WorkerEvent::Unconfirmed(hash)) => bail!("unconfirmed GD-08 block {hash}"),
        _ => bail!("no GD-08 receipt"),
    }
    Ok(())
}
