
    use super::*;

    #[test]
    fn protocol_v2_snapshot_flags_are_explicit_and_legacy_flags_stay_unchanged() {
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-export".to_string(),
                "legacy.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::Export(PathBuf::from("legacy.bin")))
        );
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-import".to_string(),
                "legacy.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::Import(PathBuf::from("legacy.bin")))
        );
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-export-protocol-v2".to_string(),
                "protocol-v2.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::ExportProtocolV2(PathBuf::from(
                "protocol-v2.bin"
            )))
        );
        assert_eq!(
            parse_snapshot_bundle_command(&[
                "--snapshot-import-protocol-v2".to_string(),
                "protocol-v2.bin".to_string(),
            ])
            .unwrap(),
            Some(SnapshotBundleCommand::ImportProtocolV2(PathBuf::from(
                "protocol-v2.bin"
            )))
        );
    }

    #[test]
    fn snapshot_parser_rejects_mixed_legacy_and_protocol_v2_commands() {
        assert!(parse_snapshot_bundle_command(&[
            "--snapshot-export".to_string(),
            "legacy.bin".to_string(),
            "--snapshot-import-protocol-v2".to_string(),
            "protocol-v2.bin".to_string(),
        ])
        .is_err());
    }
