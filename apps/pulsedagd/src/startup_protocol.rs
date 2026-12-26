use anyhow::{bail, Result};
use pulsedag_core::{
    contracts_compile_identity, contracts_compile_time_executable,
    finality_v2::GHOSTDAG_V1_FINALITY_POLICY_VERSION, genesis::init_chain_state,
    genesis_v2::init_chain_state_v2, ConsensusMode, ProtocolActivationIdentity,
    CONSENSUS_METADATA_SCHEMA_VERSION, GHOSTDAG_V1_ORDERING_VERSION,
};
use pulsedag_p2p::messages::{ProtocolCapabilitiesV1, P2P_PROTOCOL_CAPABILITIES_VERSION};
use pulsedag_storage::Storage;

pub const STARTUP_PROTOCOL_MODE_ENV: &str = "PULSEDAG_PROTOCOL_CONSENSUS_MODE";
pub const CONTRACTS_ENABLED_ENV: &str = "PULSEDAG_CONTRACTS_ENABLED";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupProtocolMode {
    Legacy,
    GhostdagV1,
}

impl StartupProtocolMode {
    fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "legacy" => Ok(Self::Legacy),
            "ghostdag_v1" => Ok(Self::GhostdagV1),
            "native_v3" | "monetary_v3" => bail!(
                "invalid {STARTUP_PROTOCOL_MODE_ENV}: native-v3 runtime startup is INACTIVE; offline identity preflight is not activation"
            ),
            other => bail!(
                "invalid {STARTUP_PROTOCOL_MODE_ENV} value '{other}'. Supported values: legacy, ghostdag_v1"
            ),
        }
    }

    fn parse_env_value(raw: Result<String, std::env::VarError>) -> Result<Self> {
        match raw {
            Ok(raw) => Self::parse(&raw),
            Err(std::env::VarError::NotPresent) => Ok(Self::Legacy),
            Err(std::env::VarError::NotUnicode(_)) => {
                bail!("invalid non-UTF8 {STARTUP_PROTOCOL_MODE_ENV} value")
            }
        }
    }

    pub fn from_env() -> Result<Self> {
        Self::parse_env_value(std::env::var(STARTUP_PROTOCOL_MODE_ENV))
    }
}

/// A compiled offline VM is not permission to run contracts on PulseDAG 1.0.0 (protocol v3) nodes.
/// Reject malformed environment values rather than silently interpreting them as false.
fn validate_inactive_contract_env(raw: Option<&str>) -> Result<()> {
    let Some(raw) = raw else {
        return Ok(());
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" => Ok(()),
        "1" | "true" | "yes" | "on" => bail!(
            "{CONTRACTS_ENABLED_ENV}=true is forbidden for PulseDAG 1.0.0 (protocol v3) daemon startup, even with an executable-contracts build (identity: {}, compiled: {})",
            contracts_compile_identity(),
            contracts_compile_time_executable()
        ),
        _ => bail!(
            "invalid {CONTRACTS_ENABLED_ENV}: expected false/0/no/off (PulseDAG 1.0.0 (protocol v3) contracts are INACTIVE)"
        ),
    }
}

/// Fail closed for every PulseDAG 1.0.0 (protocol v3) daemon profile; offline contract tests remain available.
pub fn enforce_inactive_contracts_for_task31() -> Result<()> {
    match std::env::var(CONTRACTS_ENABLED_ENV) {
        Ok(raw) => validate_inactive_contract_env(Some(&raw)),
        Err(std::env::VarError::NotPresent) => validate_inactive_contract_env(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("invalid non-UTF8 {CONTRACTS_ENABLED_ENV} value")
        }
    }
}

#[derive(Debug, Clone)]
pub struct StartupProtocolSelection {
    pub mode: StartupProtocolMode,
    pub restore_identity: Option<ProtocolActivationIdentity>,
    pub local_capabilities: Option<ProtocolCapabilitiesV1>,
}

impl StartupProtocolSelection {
    pub fn activated_v2(&self) -> bool {
        self.mode == StartupProtocolMode::GhostdagV1
    }
}

pub fn select_startup_protocol(
    chain_id: &str,
    runtime_consensus_mode: ConsensusMode,
) -> Result<StartupProtocolSelection> {
    enforce_inactive_contracts_for_task31()?;
    select_startup_protocol_for_mode(
        chain_id,
        runtime_consensus_mode,
        StartupProtocolMode::from_env()?,
    )
}

fn select_startup_protocol_for_mode(
    chain_id: &str,
    runtime_consensus_mode: ConsensusMode,
    mode: StartupProtocolMode,
) -> Result<StartupProtocolSelection> {
    match mode {
        StartupProtocolMode::Legacy => {
            let restore_identity = if runtime_consensus_mode == ConsensusMode::Legacy {
                let state = init_chain_state(chain_id.to_string());
                Some(ProtocolActivationIdentity::legacy_from_state(&state))
            } else {
                None
            };
            Ok(StartupProtocolSelection {
                mode,
                restore_identity,
                local_capabilities: None,
            })
        }
        StartupProtocolMode::GhostdagV1 => {
            if runtime_consensus_mode != ConsensusMode::Legacy {
                bail!(
                    "{STARTUP_PROTOCOL_MODE_ENV}=ghostdag_v1 requires PULSEDAG_CONSENSUS_MODE=legacy; ghostdag_dev is a separate historical/dev runtime"
                );
            }
            let state = init_chain_state_v2(chain_id.to_string())?;
            let identity = ProtocolActivationIdentity::activated_v2(
                state.chain_id.clone(),
                state.dag.genesis_hash.clone(),
                GHOSTDAG_V1_ORDERING_VERSION,
            );
            let capabilities = ProtocolCapabilitiesV1 {
                capabilities_version: P2P_PROTOCOL_CAPABILITIES_VERSION,
                protocol_identity: identity.clone(),
                consensus_metadata_schema_version: CONSENSUS_METADATA_SCHEMA_VERSION,
                finality_policy_version: GHOSTDAG_V1_FINALITY_POLICY_VERSION.to_string(),
                supports_dag_frontier: true,
                supports_consensus_metadata: true,
                high_cadence_allowed: false,
            };
            capabilities.validate_shape().map_err(|error| {
                anyhow::anyhow!("invalid activated-v2 startup capabilities: {error:?}")
            })?;
            Ok(StartupProtocolSelection {
                mode,
                restore_identity: Some(identity),
                local_capabilities: Some(capabilities),
            })
        }
    }
}

/// Persisted monetary-v3 sidecars are not native-v3 consensus authorization.
/// Fail closed before restoring runtime state, starting P2P or mining.
///
/// The record cannot be inspected until RocksDB has opened. Thus this is an
/// early *post-open* guard, not a claim that all persisted monetary records can
/// be denied before Storage::open. Explicit monetary_v3 startup mode is already
/// rejected by the parser before the database is opened.
pub fn enforce_inactive_persisted_monetary_v3_startup(storage: &Storage) -> Result<()> {
    // A malformed or unknown record is also terminal: propagate decode/schema
    // failures rather than treating them as absence of activation.
    if storage.protocol_monetary_activation_record()?.is_some() {
        bail!(
            "persisted monetary-v3 activation is INACTIVE: refusing daemon runtime restore until native-v3 500ms consensus, security review and launch gates are complete"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsedag_core::{ProtocolConsensusMode, BLOCK_HEADER_VERSION_V2, TRANSACTION_VERSION_V2};

    #[test]
    fn legacy_selection_preserves_current_restore_behavior() {
        let selected = select_startup_protocol_for_mode(
            "pulsedag-testnet",
            ConsensusMode::Legacy,
            StartupProtocolMode::Legacy,
        )
        .unwrap();
        let identity = selected.restore_identity.unwrap();
        assert_eq!(identity.chain_id, "pulsedag-testnet");
        assert_eq!(identity.consensus_mode, ProtocolConsensusMode::Legacy);
        assert!(selected.local_capabilities.is_none());

        let ghostdag_dev = select_startup_protocol_for_mode(
            "pulsedag-testnet",
            ConsensusMode::GhostdagDev,
            StartupProtocolMode::Legacy,
        )
        .unwrap();
        assert!(ghostdag_dev.restore_identity.is_none());
        assert!(ghostdag_dev.local_capabilities.is_none());
    }

    #[test]
    fn ghostdag_v1_selection_is_chain_bound_and_high_cadence_off() {
        let selected = select_startup_protocol_for_mode(
            "pulsedag-private-v2.4.0",
            ConsensusMode::Legacy,
            StartupProtocolMode::GhostdagV1,
        )
        .unwrap();
        assert!(selected.activated_v2());
        let identity = selected.restore_identity.as_ref().unwrap();
        let capabilities = selected.local_capabilities.as_ref().unwrap();

        assert_eq!(identity.consensus_mode, ProtocolConsensusMode::GhostdagV1);
        assert_eq!(
            identity.transaction_protocol_version,
            TRANSACTION_VERSION_V2
        );
        assert_eq!(
            identity.block_header_protocol_version,
            BLOCK_HEADER_VERSION_V2
        );
        assert_eq!(capabilities.protocol_identity, *identity);
        assert!(capabilities.supports_dag_frontier);
        assert!(capabilities.supports_consensus_metadata);
        assert!(!capabilities.high_cadence_allowed);
    }

    #[test]
    fn ghostdag_v1_rejects_ghostdag_dev_runtime() {
        assert!(select_startup_protocol_for_mode(
            "pulsedag-private-v2.4.0",
            ConsensusMode::GhostdagDev,
            StartupProtocolMode::GhostdagV1,
        )
        .is_err());
    }

    #[test]
    fn persisted_monetary_sidecar_never_activates_in_dormant_v3() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir()
            .join(format!("pulsedagd-v3-sidecar-deny-{unique}"))
            .to_string_lossy()
            .into_owned();
        let storage = Storage::open(&path).unwrap();
        enforce_inactive_persisted_monetary_v3_startup(&storage)
            .expect("ordinary legacy and ghostdag-v1 startup without monetary sidecar");

        let state = pulsedag_core::genesis_v3::init_chain_state_v3(
            "pulsedagd-monetary-sidecar-denial-test".to_string(),
            1_800_000_123,
        )
        .unwrap();
        let identity = ProtocolActivationIdentity::activated_v2(
            state.chain_id.clone(),
            state.dag.genesis_hash.clone(),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        storage
            .persist_chain_state_with_production_v3_protocol_record(&state, &identity)
            .unwrap();

        let error = enforce_inactive_persisted_monetary_v3_startup(&storage)
            .expect_err("valid persisted monetary sidecar must not bootstrap v3");
        assert!(error
            .to_string()
            .contains("persisted monetary-v3 activation is INACTIVE"));
        assert!(storage
            .protocol_monetary_activation_record()
            .unwrap()
            .is_some());

        drop(storage);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn startup_mode_parser_is_fail_closed() {
        assert_eq!(
            StartupProtocolMode::parse("legacy").unwrap(),
            StartupProtocolMode::Legacy
        );
        assert_eq!(
            StartupProtocolMode::parse("ghostdag_v1").unwrap(),
            StartupProtocolMode::GhostdagV1
        );
        assert!(StartupProtocolMode::parse("ghostdag-v1").is_err());
        assert!(StartupProtocolMode::parse("monetary_v3").is_err());
        for mode in ["native_v3", "monetary_v3", "NATIVE_V3", " monetary_v3 "] {
            let error = StartupProtocolMode::parse(mode).unwrap_err();
            assert!(error
                .to_string()
                .contains("native-v3 runtime startup is INACTIVE"));
        }
        assert!(StartupProtocolMode::parse("").is_err());
    }

    #[test]
    fn startup_mode_env_non_utf8_fails_closed_and_only_absence_defaults_to_legacy() {
        assert_eq!(
            StartupProtocolMode::parse_env_value(Err(std::env::VarError::NotPresent)).unwrap(),
            StartupProtocolMode::Legacy
        );
        assert_eq!(
            StartupProtocolMode::parse_env_value(Ok("legacy".into())).unwrap(),
            StartupProtocolMode::Legacy
        );
        assert_eq!(
            StartupProtocolMode::parse_env_value(Ok("ghostdag_v1".into())).unwrap(),
            StartupProtocolMode::GhostdagV1
        );
        assert!(StartupProtocolMode::parse_env_value(Ok("monetary_v3".into())).is_err());

        // Use an actually invalid UTF-8 value on Unix, while keeping this
        // parser test independent of process-wide mutable environment state.
        #[cfg(unix)]
        let invalid = {
            use std::os::unix::ffi::OsStringExt;
            std::env::VarError::NotUnicode(std::ffi::OsString::from_vec(vec![0xff, b'v', b'3']))
        };
        #[cfg(not(unix))]
        let invalid = std::env::VarError::NotUnicode(std::ffi::OsString::from("invalid-mode"));
        let error = StartupProtocolMode::parse_env_value(Err(invalid)).unwrap_err();
        assert!(error
            .to_string()
            .contains("invalid non-UTF8 PULSEDAG_PROTOCOL_CONSENSUS_MODE"));
    }

    #[test]
    fn contracts_env_is_inactive_even_with_executable_feature() {
        for enabled in ["true", "TRUE", "1", "yes", "on"] {
            let err = validate_inactive_contract_env(Some(enabled))
                .expect_err("v3 daemon must refuse contract enablement in all build profiles");
            assert!(err
                .to_string()
                .contains("forbidden for PulseDAG 1.0.0 (protocol v3)"));
        }
        for disabled in ["", "false", "FALSE", "0", "no", "off"] {
            validate_inactive_contract_env(Some(disabled)).unwrap();
        }
        validate_inactive_contract_env(None).unwrap();
        for invalid in ["enabled", "truee", "2", "automatic"] {
            assert!(validate_inactive_contract_env(Some(invalid)).is_err());
        }

        // Exercise the actual daemon entry gate, not just its pure parser.
        std::env::set_var(CONTRACTS_ENABLED_ENV, "true");
        let err = enforce_inactive_contracts_for_task31()
            .expect_err("daemon must reject contract execution even in feature-on builds");
        assert!(err
            .to_string()
            .contains("forbidden for PulseDAG 1.0.0 (protocol v3)"));
        std::env::remove_var(CONTRACTS_ENABLED_ENV);
        enforce_inactive_contracts_for_task31().unwrap();
    }
}
