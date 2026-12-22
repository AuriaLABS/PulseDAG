//! Offline consistency check: no configuration, storage or runtime capability.

use anyhow::{anyhow, bail, Result};
use pulsedag_core::pow_pulsehash_v1::derive_d8_k32_study_identity;

pub const USAGE: &str = concat!(
    "offline identity check: pulsedagd --check-native-v3-identity ",
    "STUDY_LABEL GENESIS_TIMESTAMP_NS CONFIG_SHA256 CHAIN_ID GENESIS_HASH"
);

pub fn run(args: &[String]) -> Result<()> {
    let [flag, label, timestamp, config, chain, genesis] = args else {
        bail!("{USAGE}");
    };
    if flag != "--check-native-v3-identity" {
        bail!("{USAGE}");
    }
    let timestamp_ns = timestamp.parse::<u64>()?;
    let (derived_config, derived_chain, derived_genesis) =
        derive_d8_k32_study_identity(label, timestamp_ns)
            .ok_or_else(|| anyhow!("invalid offline K=32 D=8 study recipe or selected proof"))?;

    // Inputs must come from an independently trusted local study pin. Exact
    // comparison also rejects noncanonical hex and any foreign identity.
    if config != &hex::encode(derived_config)
        || chain != &derived_chain
        || genesis != &derived_genesis
    {
        bail!("native-v3 study identity does not match local pin");
    }
    println!(
        "{}",
        serde_json::json!({
            "identity_prevalidated": true,
            "scope": "k32-d8-header-only-study",
            "chain_id": derived_chain,
            "genesis": derived_genesis,
            "config_digest": hex::encode(derived_config),
            "runtime_activation": false,
        })
    );
    Ok(())
}
