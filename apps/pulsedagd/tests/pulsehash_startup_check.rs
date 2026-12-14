#![cfg(feature = "pulsehash-study")]

use std::{
    fs,
    path::Path,
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

use pulsedag_core::{
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pqc::{encode_hybrid_public_key_v1, encode_hybrid_signature_v1},
    pulsehash_startup_study::StartupPin,
    ChainBindingV3,
};
use serde_json::{json, Value};

const ALGORITHM: &str = "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783";
const ED_PUBLIC: &str = "772c8a442b7db06e166cfbc1ccbcbcde6f3eba76a4e98ef3ffc519502237d6ef";

fn check(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pulsedagd"))
        .current_dir(path)
        .env(
            "PULSEDAG_PROTOCOL_CONSENSUS_MODE",
            "invalid-mode-for-offline-test",
        )
        .args(["--check-pulsehash-startup", "pin.json", "signed.json"])
        .output()
        .unwrap()
}

fn write_signed(path: &Path, pin: &StartupPin, pq_secret: &[u8]) {
    let signature = sign_hybrid(&[73; 32], pq_secret, pin.payload()).unwrap();
    let wire = json!({
        "payload": hex::encode(pin.payload()),
        "signature": encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap(),
    });
    fs::write(path.join("signed.json"), serde_json::to_vec(&wire).unwrap()).unwrap();
}

#[test]
fn pulsehash_startup_check_exits_before_daemon_config() {
    let rows: Value = serde_json::from_str(include_str!(
        "../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
    ))
    .unwrap();
    let row = &rows[0];
    let chain = row["chain"].as_str().unwrap();
    let genesis = row["genesis"].as_str().unwrap();
    let config_hex = row["config"].as_str().unwrap();
    let raw = |value: &str| hex::decode(value).unwrap().try_into().unwrap();
    let algorithm = raw(ALGORITHM);
    let config = raw(config_hex);
    let binding = ChainBindingV3::new(chain, raw(genesis)).unwrap();
    let trusted = StartupPin::new(binding, algorithm, config).unwrap();
    let (pq_public, pq_secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let authority =
        encode_hybrid_public_key_v1(&hex::decode(ED_PUBLIC).unwrap(), &pq_public).unwrap();
    let local_json = json!({
        "chain_id": chain,
        "genesis": genesis,
        "algorithm_digest": ALGORITHM,
        "config_digest": config_hex,
        "authority": authority,
    });

    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "pulsedagd-pulsehash-startup-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("pin.json"),
        serde_json::to_vec(&local_json).unwrap(),
    )
    .unwrap();
    write_signed(&dir, &trusted, &pq_secret);
    let accepted = check(&dir);

    let wrong = ChainBindingV3::new(chain, [0x55; 32]).unwrap();
    let foreign_genesis = StartupPin::new(wrong, algorithm, config).unwrap();
    write_signed(&dir, &foreign_genesis, &pq_secret);
    let rejected = check(&dir);

    fs::write(dir.join("signed.json"), vec![b' '; 16 * 1024 + 1]).unwrap();
    let oversized = check(&dir);
    let files_written = fs::read_dir(&dir).unwrap().count();
    fs::remove_dir_all(&dir).unwrap();

    assert!(accepted.status.success(), "{:?}", accepted);
    let result: Value = serde_json::from_slice(&accepted.stdout).unwrap();
    assert_eq!(
        result,
        json!({"profile_authenticated": true, "chain_id": chain, "genesis": genesis})
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("failed local pin authentication"));
    assert!(!oversized.status.success());
    assert!(String::from_utf8_lossy(&oversized.stderr).contains("exceeds 16384 bytes"));
    assert_eq!(files_written, 2);
}
