use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FLAG: &str = "--check-native-v3-identity";
#[cfg(feature = "pulsehash-study")]
const PIN: [&str; 6] = [
    FLAG,
    "study-testnet",
    "1800000000000000001",
    "5abdfbc39d42151af90313a93a933e45c4114e385b4b81264baf8475576789fa",
    "7ea33d8d142845095452a14160dbd86478b415d311dc708398101e0a6cb69be8",
    "4b035a48f80c55396dc41851c339585004df4988b5582fd20747c6ef60b4baf3",
];

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "pulsedagd-native-v3-preflight-{}-{}",
            std::process::id(),
            now.as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pulsedagd"));
        command
            .env_clear()
            .current_dir(&self.0)
            .env("PULSEDAG_ROCKSDB_PATH", self.0.join("must-not-exist"))
            .env("PULSEDAG_P2P_ENABLED", "false")
            .env("PULSEDAG_RPC_BIND", "127.0.0.1:0")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn assert_untouched(&self) {
        assert_eq!(fs::read_dir(&self.0).unwrap().count(), 0);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bounded_output(command: &mut Command) -> Output {
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("preflight must exit, not start a daemon: {output:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(feature = "pulsehash-study")]
#[test]
fn native_v3_preflight_matches_independent_k32_vector_without_runtime() {
    let scratch = Scratch::new();
    let output = bounded_output(
        scratch
            .command()
            .env("PULSEDAG_CONFIG_PROFILE", "invalid-mode-for-offline-test")
            .args(PIN),
    );
    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        result,
        serde_json::json!({
            "identity_prevalidated": true,
            "scope": "k32-d8-header-only-study",
            "config_digest": PIN[3],
            "chain_id": PIN[4],
            "genesis": PIN[5],
            "runtime_activation": false,
        })
    );
    scratch.assert_untouched();
}

#[cfg(feature = "pulsehash-study")]
#[test]
fn native_v3_preflight_rejects_foreign_recipe_pins_and_runtime_arguments() {
    let scratch = Scratch::new();
    let foreign = "11".repeat(32);
    let uppercase = PIN[4].to_uppercase();
    for (index, replacement) in [
        (1, "pulsedag-mainnet"),
        (1, "study-mainnet"),
        (2, "1800000000000000002"),
        (2, "1800000000"),
        (2, "0"),
        (3, foreign.as_str()),
        (4, foreign.as_str()),
        (4, uppercase.as_str()),
        (5, foreign.as_str()),
    ] {
        let mut args = PIN;
        args[index] = replacement;
        let output = bounded_output(&mut scratch.command().args(args));
        assert!(!output.status.success(), "{replacement}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        scratch.assert_untouched();
    }
    for extra in [
        "--help",
        "--version",
        "--network",
        "--check-pulsehash-startup",
    ] {
        let output = bounded_output(&mut scratch.command().args(PIN).arg(extra));
        assert!(!output.status.success(), "{extra}: {output:?}");
        scratch.assert_untouched();
    }
    let missing = bounded_output(&mut scratch.command().arg(FLAG));
    assert!(!missing.status.success(), "{missing:?}");
    scratch.assert_untouched();
}

#[cfg(not(feature = "pulsehash-study"))]
#[test]
fn native_v3_preflight_feature_disabled_never_falls_through_to_legacy() {
    for flag in [
        FLAG,
        "--check-pulsehash-startup",
        "--check-pulsehash-rocksdb",
    ] {
        let scratch = Scratch::new();
        let output = bounded_output(&mut scratch.command().arg(flag));
        assert!(!output.status.success(), "{flag}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("requires the pulsehash-study feature"),
            "{flag}: {output:?}"
        );
        assert!(output.stdout.is_empty(), "{flag}: {output:?}");
        scratch.assert_untouched();
    }
}

#[test]
fn native_v3_runtime_modes_remain_inactive_before_storage_open() {
    let scratch = Scratch::new();
    for mode in ["native_v3", "monetary_v3"] {
        let output = bounded_output(
            scratch
                .command()
                .env("PULSEDAG_PROTOCOL_CONSENSUS_MODE", mode),
        );
        assert!(!output.status.success(), "{mode}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("native-v3 runtime startup is INACTIVE"));
        scratch.assert_untouched();
    }
}
