
    use super::AcceleratorDeviceKey;
    use super::{
        acquire_template_and_runtime_job, apply_mined_header, default_worker_id,
        evaluate_template_freshness, loop_refresh_decision_after_outcome, mining_backend,
        parse_args_from, should_skip_stale_submit, submit_rejection_action, usage, BackendKind,
        Block, BlockHeader, Config, LoopControlState, LoopRefreshDecision, MineOnceOutcome,
        MinerTelemetry, SubmitRequest, TemplateSkipReason, VerifiedMiningDisposition,
        SUBMIT_FINALITY_UNKNOWN_CODE,
    };
    use pulsedag_core::{ProtocolActivationIdentity, GHOSTDAG_V1_ORDERING_VERSION};
    use std::path::{Path, PathBuf};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn telemetry_test_config() -> Config {
        Config {
            node: "http://127.0.0.1:8080".to_string(),
            miner_address: "addr".to_string(),
            backend: BackendKind::Cpu,
            max_tries: 1,
            threads: 2,
            loop_mode: false,
            sleep_ms: 1,
            refresh_before_expiry_ms: 1000,
            heartbeat: true,
            worker_id: "worker-1".to_string(),
            gpu_device: None,
            cuda_module: None,
        }
    }

    #[test]
    fn task39_cooperative_stop_requires_explicit_existing_marker() {
        assert!(!super::task39_cooperative_stop_requested(None));
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let marker = std::env::temp_dir().join(format!(
            "pulsedag-task39-cooperative-stop-{}-{nonce}",
            std::process::id()
        ));
        assert!(!super::task39_cooperative_stop_requested(Some(&marker)));
        std::fs::write(&marker, b"stop\n").unwrap();
        assert!(super::task39_cooperative_stop_requested(Some(&marker)));
        std::fs::remove_file(&marker).unwrap();
        assert!(!super::task39_cooperative_stop_requested(Some(&marker)));
    }

    #[test]
    fn parser_defaults_backend_to_cpu() {
        let cfg = parse_args_from(["--miner-address", "addr"]).expect("valid args should parse");

        assert_eq!(cfg.backend, BackendKind::Cpu);
        assert!(cfg.cuda_module.is_none());
    }

    #[test]
    fn parser_accepts_explicit_cpu_backend() {
        let cfg = parse_args_from(["--miner-address", "addr", "--backend", "cpu"])
            .expect("explicit cpu backend should parse");

        assert_eq!(cfg.backend, BackendKind::Cpu);
    }

    #[test]
    fn parser_accepts_explicit_gpu_backend() {
        let cfg = parse_args_from(["--miner-address", "addr", "--backend", "gpu"])
            .expect("explicit gpu backend should parse");

        assert_eq!(cfg.backend, BackendKind::Gpu);
    }

    #[test]
    fn parser_accepts_explicit_cuda_backend_module_and_device() {
        let cfg = parse_args_from([
            "--miner-address",
            "addr",
            "--backend",
            "cuda",
            "--cuda-module",
            "kernel.ptx",
            "--gpu-device",
            "2",
        ])
        .expect("explicit CUDA backend should parse");

        assert_eq!(cfg.backend, BackendKind::Cuda);
        assert_eq!(cfg.cuda_module.as_deref(), Some(Path::new("kernel.ptx")));
        assert_eq!(cfg.gpu_device, Some(2));
    }

    #[cfg(feature = "cuda")]
    #[test]
    fn cuda_device_list_parser_is_canonical_and_fail_closed() {
        assert_eq!(
            super::parse_cuda_device_indices("3, 1,2").unwrap(),
            vec![1, 2, 3]
        );
        assert!(super::parse_cuda_device_indices("1,1").is_err());
        assert!(super::parse_cuda_device_indices("1,,2").is_err());
        assert!(super::parse_cuda_device_indices("cuda0").is_err());
    }

    #[test]
    fn parser_accepts_mixed_backend() {
        let cfg = parse_args_from([
            "--miner-address",
            "addr",
            "--backend",
            "mixed",
            "--cuda-module",
            "kernel.ptx",
        ])
        .unwrap();
        assert_eq!(cfg.backend, BackendKind::Mixed);
        assert_eq!(cfg.cuda_module, Some(PathBuf::from("kernel.ptx")));
    }

    #[test]
    fn parser_accepts_auto_backend() {
        let cfg = parse_args_from(["--miner-address", "addr", "--backend", "auto"])
            .expect("auto backend should parse");

        assert_eq!(cfg.backend, BackendKind::Auto);
    }

    #[test]
    fn parser_accepts_gpu_device_index() {
        let cfg = parse_args_from([
            "--miner-address",
            "addr",
            "--backend",
            "gpu",
            "--gpu-device",
            "2",
        ])
        .expect("explicit gpu device should parse");

        assert_eq!(cfg.backend, BackendKind::Gpu);
        assert_eq!(cfg.gpu_device, Some(2));
    }

    #[test]
    fn usage_describes_canonical_opencl_and_explicit_cuda_backends() {
        let text = usage();

        assert!(text.contains("--backend cpu|gpu|cuda|mixed|auto"));
        assert!(text.contains("--cuda-module PATH"));
        assert!(text.contains("PULSEDAG_MINER_CUDA_DEVICES"));
        assert!(text.contains("canonical OpenCL kHeavyHash backend"));
        assert!(text.contains("explicit gpu selection fails closed"));
        assert!(text.contains("cuda feature"));
        assert!(text.contains("never falls back"));
        assert!(text.contains("Physical NVIDIA/AMD validation is not claimed"));
        assert!(!text.contains("OpenCL scaffold"));
        assert!(!text.contains("not implemented yet"));
    }

    #[test]
    fn explicit_cuda_requires_module_without_fallback() {
        let err = match mining_backend(&Config {
            backend: BackendKind::Cuda,
            ..telemetry_test_config()
        }) {
            Ok(_) => panic!("explicit CUDA without a module must fail"),
            Err(err) => err,
        };
        assert!(err
            .to_string()
            .contains("--backend cuda requires --cuda-module PATH"));
    }

    #[cfg(not(feature = "cuda"))]
    #[test]
    fn explicit_cuda_without_feature_fails_clearly() {
        let err = match mining_backend(&Config {
            backend: BackendKind::Cuda,
            cuda_module: Some("kernel.ptx".into()),
            ..telemetry_test_config()
        }) {
            Ok(_) => panic!("CUDA without feature must fail"),
            Err(err) => err,
        };
        assert_eq!(
            err.to_string(),
            "CUDA backend requested but pulsedag-miner was built without the cuda feature."
        );
    }

    #[cfg(all(not(feature = "cuda"), not(feature = "gpu")))]
    #[test]
    fn auto_with_explicit_cuda_module_falls_back_to_cpu_without_accelerator_features() {
        let backend = mining_backend(&Config {
            backend: BackendKind::Auto,
            cuda_module: Some("kernel.ptx".into()),
            ..telemetry_test_config()
        })
        .expect("auto must preserve OpenCL-to-CPU fallback when CUDA is unavailable");

        assert_eq!(backend.name(), "cpu");
    }

    #[cfg(all(feature = "cuda", not(feature = "gpu")))]
    #[test]
    fn auto_with_unreadable_cuda_module_falls_back_to_cpu() {
        let backend = mining_backend(&Config {
            backend: BackendKind::Auto,
            cuda_module: Some("/definitely/not-present/pulsedag-kernel.ptx".into()),
            ..telemetry_test_config()
        })
        .expect("auto must fall through after CUDA initialization failure");

        assert_eq!(backend.name(), "cpu");
    }

    #[cfg(feature = "cuda")]
    #[test]
    fn explicit_cuda_unreadable_module_fails_before_runtime_selection() {
        let err = match mining_backend(&Config {
            backend: BackendKind::Cuda,
            cuda_module: Some("/definitely/not-present/pulsedag-kernel.ptx".into()),
            ..telemetry_test_config()
        }) {
            Ok(_) => panic!("unreadable CUDA module must fail"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("failed to read CUDA module"));
    }

    #[cfg(not(feature = "gpu"))]
    #[test]
    fn auto_backend_without_gpu_feature_falls_back_to_cpu() {
        let backend = mining_backend(&Config {
            backend: BackendKind::Auto,
            ..telemetry_test_config()
        })
        .expect("auto backend should always resolve");

        assert_eq!(backend.name(), "cpu");
    }

    #[cfg(not(feature = "gpu"))]
    #[test]
    fn gpu_backend_without_feature_fails_clearly() {
        let err = match mining_backend(&Config {
            backend: BackendKind::Gpu,
            ..telemetry_test_config()
        }) {
            Ok(_) => panic!("gpu without feature must fail"),
            Err(err) => err,
        };

        assert_eq!(
            err.to_string(),
            "GPU backend requested but pulsedag-miner was built without the gpu feature."
        );
    }

    #[cfg(feature = "gpu")]
    #[test]
    #[ignore = "requires an OpenCL runtime and GPU device; the canonical kernel is intentionally not implemented yet"]
    fn gpu_backend_with_feature_is_not_implemented() {
        let backend = mining_backend(&Config {
            backend: BackendKind::Gpu,
            ..telemetry_test_config()
        })
        .expect("gpu backend should be selectable");
        let header = BlockHeader {
            version: 1,
            parents: vec!["p".into()],
            timestamp: 1,
            nonce: 0,
            difficulty: 1,
            merkle_root: "m".into(),
            state_root: "s".into(),
            blue_score: 1,
            height: 1,
        };

        let err = backend
            .mine_header(header, 1, 1, 1)
            .expect_err("gpu backend scaffold must not mine yet");

        assert!(err
            .to_string()
            .contains("canonical kHeavyHash OpenCL mining is not implemented"));
    }

    #[test]
    fn telemetry_counters_increment_correctly() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_template_received(11);
        telemetry.record_mining_result(42, 2100.0);

        assert_eq!(telemetry.templates_received, 1);
        assert_eq!(telemetry.last_template_height, Some(11));
        assert_eq!(telemetry.attempts, 42);
        assert_eq!(telemetry.hashes_per_sec, 2100.0);
    }

    #[test]
    fn accepted_submit_updates_accepted_counters() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_submit_accepted(Some(12));

        assert_eq!(telemetry.submits_total, 1);
        assert_eq!(telemetry.submits_accepted, 1);
        assert_eq!(telemetry.submits_rejected, 0);
        assert_eq!(telemetry.last_reject_code, None);
        assert_eq!(telemetry.last_accepted_height, Some(12));
    }

    #[test]
    fn rejected_submit_updates_rejection_counters() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_submit_rejected("invalid_pow", false);

        assert_eq!(telemetry.submits_total, 1);
        assert_eq!(telemetry.submits_accepted, 0);
        assert_eq!(telemetry.submits_rejected, 1);
        assert_eq!(telemetry.last_reject_code.as_deref(), Some("invalid_pow"));
        assert_eq!(telemetry.invalid_pow_rejections, 1);
    }

    #[test]
    fn task29_finality_unknown_is_not_counted_as_rejected() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_submit_finality_unknown();

        assert_eq!(telemetry.submits_total, 1);
        assert_eq!(telemetry.submits_finality_unknown, 1);
        assert_eq!(telemetry.submits_rejected, 0);
        assert_eq!(
            telemetry.last_reject_code.as_deref(),
            Some(SUBMIT_FINALITY_UNKNOWN_CODE)
        );
    }

    #[test]
    fn task29_reconciled_acceptance_does_not_double_count_submit() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_submit_finality_unknown();
        telemetry.record_reconciled_accepted(Some(9));

        assert_eq!(telemetry.submits_total, 1);
        assert_eq!(telemetry.submits_accepted, 1);
        assert_eq!(telemetry.submits_rejected, 0);
        assert_eq!(telemetry.submits_reconciled_accepted, 1);
        assert_eq!(telemetry.last_accepted_height, Some(9));
    }

    #[test]
    fn task29_reconciled_rejection_does_not_double_count_submit() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_submit_finality_unknown();
        telemetry.record_reconciled_rejected("block_rejected");

        assert_eq!(telemetry.submits_total, 1);
        assert_eq!(telemetry.submits_accepted, 0);
        assert_eq!(telemetry.submits_rejected, 1);
        assert_eq!(telemetry.submits_reconciled_rejected, 1);
    }

    #[test]
    fn task29_unresolved_unknown_remains_outside_rejection_totals() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_submit_finality_unknown();
        telemetry.record_still_unknown();

        assert_eq!(telemetry.submits_total, 1);
        assert_eq!(telemetry.submits_rejected, 0);
        assert_eq!(telemetry.submits_still_unknown, 1);
    }

    #[test]
    fn bounded_nonce_exhaustion_is_not_a_backend_failure_or_invalid_pow() {
        let mut telemetry = MinerTelemetry::new("cpu", 4);
        telemetry.record_mining_result(1_000_000, 33_000.0);
        telemetry.record_nonce_search_exhausted();
        assert_eq!(telemetry.nonce_search_exhaustions, 1);
        assert_eq!(telemetry.backend_verification_failures, 0);
        assert_eq!(telemetry.invalid_pow_rejections, 0);
        assert_eq!(telemetry.submits_total, 0);
        assert!(telemetry.reject_breakdown.is_empty());
        assert!(telemetry.last_reject_code.is_none());
        let heartbeat = telemetry.heartbeat_payload(&telemetry_test_config());
        assert_eq!(heartbeat.invalid_pow_rejections, 0);
        assert_eq!(heartbeat.blocks_submitted, 0);
    }

    #[test]
    fn bounded_nonce_evidence_preserves_template_target_and_attested_cpu_domain() {
        use super::{bounded_nonce_domain, BoundedNonceExhaustionEvidence};
        let (nonce_domain, nonce_start_inclusive, nonce_end_exclusive) =
            bounded_nonce_domain("cpu", true, 64, 64);
        let evidence = BoundedNonceExhaustionEvidence {
            schema_version: 1,
            event: "nonce_search_exhausted",
            reason: "no_valid_pow_within_budget",
            backend: "cpu",
            template_id: "template-unique-42",
            template_hash: "template-preimage-hash",
            block_height: 119,
            compact_target_bits: 0x207f_ffff,
            canonical_target_hex: "012345",
            protocol_identity_fingerprint: Some("testnet-fingerprint"),
            attempted_hashes: 64,
            configured_hash_budget: 64,
            checked_nonce_not_a_solution: 63,
            nonce_domain,
            nonce_start_inclusive,
            nonce_end_exclusive,
            backend_claimed_accepted: false,
            canonical_accepted: false,
        };
        let record = serde_json::to_value(evidence).expect("stable JSON");
        assert_eq!(record["event"], "nonce_search_exhausted");
        assert_eq!(record["reason"], "no_valid_pow_within_budget");
        assert_eq!(record["template_id"], "template-unique-42");
        assert_eq!(record["template_hash"], "template-preimage-hash");
        assert_eq!(record["block_height"], 119);
        assert_eq!(record["compact_target_bits"], 0x207f_ffff);
        assert_eq!(record["canonical_target_hex"], "012345");
        assert_eq!(
            record["protocol_identity_fingerprint"],
            "testnet-fingerprint"
        );
        assert_eq!(record["attempted_hashes"], 64);
        assert_eq!(record["configured_hash_budget"], 64);
        assert_eq!(record["nonce_domain"], "cpu_protocol_strided_full_budget");
        assert_eq!(record["nonce_start_inclusive"], 0);
        assert_eq!(record["nonce_end_exclusive"], 64);
        assert_eq!(record["checked_nonce_not_a_solution"], 63);
        assert_eq!(record["backend_claimed_accepted"], false);
        assert_eq!(record["canonical_accepted"], false);
    }

    #[test]
    fn bounded_nonce_domain_never_invents_accelerator_or_partial_coverage() {
        use super::bounded_nonce_domain;
        for (backend, bound, attempts, budget) in [
            ("cuda", true, 64, 64),
            ("gpu", true, 64, 64),
            ("mixed", true, 64, 64),
            ("cpu", false, 64, 64),
            ("cpu", true, 63, 64),
            ("cpu", true, 0, 0),
        ] {
            let (domain, start, end) = bounded_nonce_domain(backend, bound, attempts, budget);
            assert_eq!(domain, "backend_specific_or_partial_unattested");
            assert_eq!(start, None);
            assert_eq!(end, None);
        }
    }

    #[test]
    fn backend_claim_mismatch_remains_fail_closed_and_distinct_from_exhaustion() {
        use super::classify_verified_mining_result;
        assert_eq!(
            classify_verified_mining_result(false, false),
            VerifiedMiningDisposition::BoundedSearchExhausted
        );
        assert_eq!(
            classify_verified_mining_result(true, true),
            VerifiedMiningDisposition::ValidSolution
        );
        for (backend_claim, canonical_accept) in [(true, false), (false, true)] {
            assert_eq!(
                classify_verified_mining_result(backend_claim, canonical_accept),
                VerifiedMiningDisposition::BackendClaimMismatch
            );
        }
        assert_eq!(
            loop_refresh_decision_after_outcome(MineOnceOutcome::NonceSpaceExhausted),
            LoopRefreshDecision::RefreshWork
        );
    }

    #[test]
    fn backend_verification_failure_increments_local_telemetry_counter() {
        let mut telemetry = MinerTelemetry::new("gpu", 2);

        telemetry.record_backend_verification_failed();

        assert_eq!(telemetry.backend_verification_failures, 1);
        assert_eq!(telemetry.invalid_pow_rejections, 1);
        assert_eq!(telemetry.submits_total, 0);
        assert_eq!(
            telemetry.last_reject_code.as_deref(),
            Some("backend_verification_failed")
        );
    }

    #[test]
    fn backend_verification_failure_does_not_count_as_submit() {
        let mut telemetry = MinerTelemetry::new("gpu", 2);

        telemetry.record_backend_verification_failed();

        let payload = telemetry.heartbeat_payload(&telemetry_test_config());
        assert_eq!(payload.blocks_submitted, 0);
        assert_eq!(payload.accepted_blocks, 0);
        assert_eq!(payload.invalid_pow_rejections, 1);
    }

    #[test]
    fn stale_skip_increments_stale_counter() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);

        telemetry.record_stale_skip();

        assert_eq!(telemetry.templates_skipped_stale, 1);
        let payload = telemetry.heartbeat_payload(&telemetry_test_config());
        assert_eq!(payload.stale_rejections, 1);
    }

    #[test]
    fn cpu_backend_reports_backend_cpu() {
        let telemetry = MinerTelemetry::new("cpu", 4);

        assert_eq!(telemetry.backend, "cpu");
        assert_eq!(telemetry.workers, 4);
    }

    #[test]
    fn heartbeat_payload_keeps_miner_standalone_without_shares() {
        let mut telemetry = MinerTelemetry::new("cpu", 2);
        telemetry.record_template_received(10);
        telemetry.record_submit_accepted(Some(10));

        let payload = telemetry.heartbeat_payload(&telemetry_test_config());

        assert_eq!(payload.worker_id, "worker-1");
        assert_eq!(payload.miner_address, "addr");
        assert_eq!(payload.templates_requested, 1);
        assert_eq!(payload.blocks_submitted, 1);
        assert_eq!(payload.accepted_blocks, 1);
        assert_eq!(payload.accepted_shares, 0);
    }

    #[test]
    fn default_worker_id_is_endpoint_safe() {
        let worker_id = default_worker_id("addr/with spaces");

        assert!(worker_id.starts_with("miner-addr_with_spaces-"));
    }

    #[test]
    fn stale_expired_template_skip_includes_reason_and_timing() {
        let freshness = evaluate_template_freshness(100, 99, 1000);

        assert!(freshness.skip_reason.is_some());
        assert_eq!(freshness.skip_reason, Some(TemplateSkipReason::Expired));
        assert_eq!(freshness.remaining_ms, 0);

        let reason = should_skip_stale_submit(100, 99, 1000).expect("must skip expired template");
        assert!(reason.contains("template already expired"));
        assert!(reason.contains("skip_reason=expired"));
        assert!(reason.contains("remaining_ms=0"));
        assert!(reason.contains("expires_at_unix=99"));
    }

    #[test]
    fn stale_near_expiry_template_skip_includes_reason_and_remaining_ms() {
        let freshness = evaluate_template_freshness(100, 101, 1500);

        assert!(freshness.skip_reason.is_some());
        assert_eq!(freshness.skip_reason, Some(TemplateSkipReason::NearExpiry));
        assert_eq!(freshness.remaining_ms, 1000);

        let reason = should_skip_stale_submit(100, 101, 1500)
            .expect("must skip template too close to expiry");
        assert!(reason.contains("template too close to expiry"));
        assert!(reason.contains("skip_reason=near_expiry"));
        assert!(reason.contains("remaining_ms=1000"));
        assert!(reason.contains("threshold_ms=1500"));
    }

    #[test]
    fn stale_fresh_template_allowed_when_outside_refresh_window() {
        let freshness = evaluate_template_freshness(100, 105, 1000);

        assert!(freshness.skip_reason.is_none());
        assert_eq!(freshness.skip_reason, None);
        assert_eq!(freshness.remaining_ms, 5000);
        assert!(should_skip_stale_submit(100, 105, 1000).is_none());
    }

    #[test]
    fn stale_node_side_rejection_is_retryable() {
        let action = submit_rejection_action("stale_template");

        assert!(action.contains("refresh template"));
        assert!(action.contains("retry mining"));
    }

    #[test]
    fn task29_finality_unknown_action_forbids_blind_resubmit() {
        let action = submit_rejection_action(SUBMIT_FINALITY_UNKNOWN_CODE);

        assert!(action.contains("reconcile"));
        assert!(action.contains("do not classify"));
        assert!(action.contains("resubmit"));
    }

    #[test]
    fn invalid_pow_rejection_is_hard_backend_canonical_warning() {
        let action = submit_rejection_action("invalid_pow");

        assert!(action.contains("hard warning"));
        assert!(action.contains("backend/canonical mismatch"));
        assert!(action.contains("discard nonce/header"));
    }

    #[derive(Debug, Clone)]
    enum TemplateLoopbackStep {
        Healthy(&'static str),
        Disconnect,
        HttpStatus(u16),
        ApiError(&'static str, &'static str),
    }

    fn loopback_template_body(template_id: &str) -> String {
        serde_json::json!({
            "ok": true,
            "data": {
                "protocol_version": 1,
                "algorithm": "kHeavyHash",
                "template_id": template_id,
                "created_at_unix": 1,
                "expires_at_unix": 4_000_000_000u64,
                "freshness_ttl_secs": 60,
                "freshness_grace_secs": 5,
                "protocol_identity": null,
                "protocol_identity_fingerprint": null,
                "block": {
                    "header": {
                        "version": 1,
                        "parents": ["p"],
                        "timestamp": 1,
                        "nonce": 0,
                        "difficulty": 1,
                        "merkle_root": "m",
                        "state_root": "s",
                        "blue_score": 1,
                        "height": 1
                    },
                    "transactions": [],
                    "hash": "h"
                },
                "target_hex": "01",
                "compact_target": 1
            },
            "error": null,
            "meta": {}
        })
        .to_string()
    }

    async fn spawn_template_loopback(steps: Vec<TemplateLoopbackStep>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener must bind");
        let addr = listener
            .local_addr()
            .expect("loopback address must resolve");

        tokio::spawn(async move {
            for step in steps {
                let (mut socket, _) = listener
                    .accept()
                    .await
                    .expect("scripted loopback connection must arrive");
                let mut request = Vec::new();
                loop {
                    let mut chunk = [0u8; 1024];
                    let read = socket
                        .read(&mut chunk)
                        .await
                        .expect("loopback request must be readable");
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                    assert!(
                        request.len() < 16 * 1024,
                        "loopback request headers exceeded test bound"
                    );
                }
                let request = String::from_utf8_lossy(&request);
                assert!(
                    request.starts_with("POST /mining/template "),
                    "unexpected loopback request line: {request}"
                );

                match step {
                    TemplateLoopbackStep::ApiError(code, message) => {
                        let body = serde_json::json!({
                            "ok": false,
                            "data": null,
                            "error": {"code": code, "message": message},
                            "meta": {}
                        })
                        .to_string();
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        socket
                            .write_all(response.as_bytes())
                            .await
                            .expect("rejected template loopback response must write");
                        socket
                            .shutdown()
                            .await
                            .expect("rejected template loopback response must close");
                    }
                    TemplateLoopbackStep::Healthy(template_id) => {
                        let body = loopback_template_body(template_id);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        socket
                            .write_all(response.as_bytes())
                            .await
                            .expect("healthy loopback response must write");
                        socket
                            .shutdown()
                            .await
                            .expect("healthy loopback response must close");
                    }
                    TemplateLoopbackStep::Disconnect => {
                        drop(socket);
                    }
                    TemplateLoopbackStep::HttpStatus(status) => {
                        let body = "{}";
                        let response = format!(
                            "HTTP/1.1 {status} Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        socket
                            .write_all(response.as_bytes())
                            .await
                            .expect("HTTP error loopback response must write");
                        socket
                            .shutdown()
                            .await
                            .expect("HTTP error loopback response must close");
                    }
                }
            }
        });

        format!("http://{addr}")
    }

    #[tokio::test]
    async fn monetary_v3_mining_inactive_stops_template_acquisition_instead_of_retrying() {
        for code in [
            super::MONETARY_V3_MINING_INACTIVE,
            super::MONETARY_V3_LEGACY_MINING_DISABLED,
        ] {
            let node = spawn_template_loopback(vec![TemplateLoopbackStep::ApiError(
                code,
                "native v3 500ms mining is not available",
            )])
            .await;
            let cfg = Config {
                node,
                heartbeat: false,
                ..telemetry_test_config()
            };
            let client = reqwest::Client::new();
            let error = acquire_template_and_runtime_job(&client, &cfg, None)
                .await
                .expect_err("terminal v3 denial must refuse template acquisition");
            assert!(
                error.is::<super::TerminalMiningTemplateError>(),
                "node denial must propagate as a terminal typed error: {error}"
            );
            assert!(error.to_string().contains(code));
            assert!(error.to_string().contains("native v3 500ms"));
        }
    }

    #[test]
    fn ordinary_template_rpc_failure_remains_retryable() {
        let generic: super::ApiResponse<u8> =
            super::ApiResponse::err("MINING_TEMPLATE_ERROR", "temporary issue");
        assert!(super::terminal_mining_template_error(&generic).is_none());
    }

    #[tokio::test]
    async fn phase17_loopback_template_disconnect_recovery_has_exact_reconnect_semantics() {
        let node = spawn_template_loopback(vec![
            TemplateLoopbackStep::Healthy("tpl-initial"),
            TemplateLoopbackStep::Disconnect,
            TemplateLoopbackStep::Disconnect,
            TemplateLoopbackStep::Healthy("tpl-recovered"),
            TemplateLoopbackStep::Healthy("tpl-refresh"),
            TemplateLoopbackStep::HttpStatus(503),
            TemplateLoopbackStep::Healthy("tpl-after-http-error"),
        ])
        .await;
        let cfg = Config {
            node,
            heartbeat: false,
            max_tries: 8,
            ..telemetry_test_config()
        };
        let client = reqwest::Client::builder()
            .build()
            .expect("loopback client must build");
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::cuda(0)], cfg.max_tries)
            .expect("loop control must build");

        let (initial, initial_identity, initial_job) =
            acquire_template_and_runtime_job(&client, &cfg, Some(&mut state))
                .await
                .expect("initial template acquisition must succeed");
        assert!(initial_identity.is_none());
        let initial_job = initial_job.expect("accelerator runtime job must exist");
        assert_eq!(initial.template_id, "tpl-initial");
        assert_eq!(initial_job.transition, None);
        assert_eq!(initial_job.generation, 0);
        assert_eq!(initial_job.reconnect_epoch, 0);
        assert!(!state.reconnect_pending);

        for _ in 0..2 {
            let err = acquire_template_and_runtime_job(&client, &cfg, Some(&mut state))
                .await
                .expect_err("scripted TCP disconnect must fail acquisition");
            assert!(
                err.to_string()
                    .contains("template request failed before HTTP response"),
                "unexpected disconnect error: {err:#}"
            );
            assert!(state.reconnect_pending);
        }

        let (recovered, recovered_identity, recovered_job) =
            acquire_template_and_runtime_job(&client, &cfg, Some(&mut state))
                .await
                .expect("recovery template acquisition must succeed");
        assert!(recovered_identity.is_none());
        let recovered_job = recovered_job.expect("accelerator runtime job must exist");
        assert_eq!(recovered.template_id, "tpl-recovered");
        assert_eq!(
            recovered_job.transition,
            Some(super::AcceleratorControlTransition::Reconnect { max_tries: 8 })
        );
        assert_eq!(recovered_job.generation, 1);
        assert_eq!(recovered_job.reconnect_epoch, 1);
        assert!(!state.reconnect_pending);

        let (refreshed, refreshed_identity, refreshed_job) =
            acquire_template_and_runtime_job(&client, &cfg, Some(&mut state))
                .await
                .expect("healthy refresh acquisition must succeed");
        assert!(refreshed_identity.is_none());
        let refreshed_job = refreshed_job.expect("accelerator runtime job must exist");
        assert_eq!(refreshed.template_id, "tpl-refresh");
        assert_eq!(
            refreshed_job.transition,
            Some(super::AcceleratorControlTransition::JobRefresh { max_tries: 8 })
        );
        assert_eq!(refreshed_job.generation, 2);
        assert_eq!(refreshed_job.reconnect_epoch, 1);
        assert!(!state.reconnect_pending);

        let http_err = acquire_template_and_runtime_job(&client, &cfg, Some(&mut state))
            .await
            .expect_err("HTTP application failure must fail acquisition");
        assert!(
            http_err.to_string().contains("503"),
            "unexpected HTTP status error: {http_err:#}"
        );
        assert!(
            !state.reconnect_pending,
            "HTTP application status must not synthesize reconnect"
        );

        let (after_http_error, after_http_error_identity, after_http_error_job) =
            acquire_template_and_runtime_job(&client, &cfg, Some(&mut state))
                .await
                .expect("healthy acquisition after HTTP application error must succeed");
        assert!(after_http_error_identity.is_none());
        let after_http_error_job =
            after_http_error_job.expect("accelerator runtime job must exist");
        assert_eq!(after_http_error.template_id, "tpl-after-http-error");
        assert_eq!(
            after_http_error_job.transition,
            Some(super::AcceleratorControlTransition::JobRefresh { max_tries: 8 })
        );
        assert_eq!(after_http_error_job.generation, 3);
        assert_eq!(after_http_error_job.reconnect_epoch, 1);
        assert!(!state.reconnect_pending);
    }

    #[test]
    fn accelerator_loop_initial_work_does_not_fake_reconnect_or_refresh() {
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::opencl(0)], 8).unwrap();
        let job = state.on_work_acquired(8).unwrap().unwrap();
        assert_eq!(job.transition, None);
        assert_eq!(job.generation, 0);
        assert_eq!(job.reconnect_epoch, 0);
        assert!(!state.reconnect_pending);
    }

    #[test]
    fn accelerator_loop_consecutive_work_is_deterministic_job_refresh() {
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::opencl(0)], 8).unwrap();
        let first = state.on_work_acquired(8).unwrap().unwrap();
        let second = state.on_work_acquired(8).unwrap().unwrap();
        let third = state.on_work_acquired(8).unwrap().unwrap();
        assert_eq!(first.transition, None);
        assert_eq!(
            second.transition,
            Some(super::AcceleratorControlTransition::JobRefresh { max_tries: 8 })
        );
        assert_eq!(
            third.transition,
            Some(super::AcceleratorControlTransition::JobRefresh { max_tries: 8 })
        );
        assert_eq!(second.generation, first.generation + 1);
        assert_eq!(third.generation, second.generation + 1);
        assert_eq!(first.reconnect_epoch, 0);
        assert_eq!(second.reconnect_epoch, 0);
        assert_eq!(third.reconnect_epoch, 0);
    }

    #[test]
    fn accelerator_loop_transport_failure_before_first_work_is_not_reconnect() {
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::cuda(0)], 8).unwrap();
        state.note_template_transport_failure();
        let first = state.on_work_acquired(8).unwrap().unwrap();
        assert_eq!(first.transition, None);
        assert_eq!(first.generation, 0);
        assert_eq!(first.reconnect_epoch, 0);
    }

    #[test]
    fn accelerator_loop_repeated_template_transport_failures_reconnect_once() {
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::cuda(0)], 8).unwrap();
        state.on_work_acquired(8).unwrap();
        state.note_template_transport_failure();
        state.note_template_transport_failure();
        state.note_template_transport_failure();
        let reconnected = state.on_work_acquired(8).unwrap().unwrap();
        assert_eq!(
            reconnected.transition,
            Some(super::AcceleratorControlTransition::Reconnect { max_tries: 8 })
        );
        assert_eq!(reconnected.generation, 1);
        assert_eq!(reconnected.reconnect_epoch, 1);

        let refreshed = state.on_work_acquired(8).unwrap().unwrap();
        assert_eq!(
            refreshed.transition,
            Some(super::AcceleratorControlTransition::JobRefresh { max_tries: 8 })
        );
        assert_eq!(refreshed.generation, 2);
        assert_eq!(refreshed.reconnect_epoch, 1);
    }

    #[test]
    fn accelerator_loop_reconnect_rejects_pre_reconnect_ticket_and_job_identity() {
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::opencl(0)], 8).unwrap();
        let old_job = state.on_work_acquired(8).unwrap().unwrap();
        let stale = state
            .accelerator_mut()
            .unwrap()
            .dispatch_lane(0)
            .unwrap()
            .unwrap();
        state.note_template_transport_failure();
        let current_job = state.on_work_acquired(8).unwrap().unwrap();
        assert!(state
            .accelerator_mut()
            .unwrap()
            .complete_lane(stale)
            .is_err());
        assert!(state.validate_job_identity(Some(old_job)).is_err());
        state.validate_job_identity(Some(current_job)).unwrap();
    }

    #[test]
    fn accelerator_loop_refresh_rejects_prior_generation_ticket_and_job_identity() {
        let mut state = LoopControlState::new(&[AcceleratorDeviceKey::cuda(0)], 8).unwrap();
        let old_job = state.on_work_acquired(8).unwrap().unwrap();
        let stale = state
            .accelerator_mut()
            .unwrap()
            .dispatch_lane(0)
            .unwrap()
            .unwrap();
        let current_job = state.on_work_acquired(8).unwrap().unwrap();
        assert_eq!(current_job.reconnect_epoch, old_job.reconnect_epoch);
        assert!(state
            .accelerator_mut()
            .unwrap()
            .complete_lane(stale)
            .is_err());
        assert!(state.validate_job_identity(Some(old_job)).is_err());
        state.validate_job_identity(Some(current_job)).unwrap();
    }

    #[test]
    fn accelerator_loop_stale_and_finality_outcomes_do_not_fake_reconnect() {
        for outcome in [
            MineOnceOutcome::NodeRejectedStaleTemplate,
            MineOnceOutcome::SkippedStaleTemplate,
            MineOnceOutcome::SubmitFinalityStillUnknown,
        ] {
            assert_eq!(
                loop_refresh_decision_after_outcome(outcome),
                LoopRefreshDecision::RefreshWork
            );
        }
    }

    #[test]
    fn stale_loop_mode_refreshes_work_after_stale() {
        assert_eq!(
            loop_refresh_decision_after_outcome(MineOnceOutcome::NodeRejectedStaleTemplate),
            LoopRefreshDecision::RefreshWork
        );
        assert_eq!(
            loop_refresh_decision_after_outcome(MineOnceOutcome::SkippedStaleTemplate),
            LoopRefreshDecision::RefreshWork
        );
        assert_eq!(
            loop_refresh_decision_after_outcome(MineOnceOutcome::BackendVerificationRejected),
            LoopRefreshDecision::RefreshWork
        );
    }

    #[test]
    fn task29_unresolved_finality_refreshes_work_without_resubmit() {
        assert_eq!(
            loop_refresh_decision_after_outcome(MineOnceOutcome::SubmitFinalityStillUnknown),
            LoopRefreshDecision::RefreshWork
        );
    }

    #[test]
    fn parser_keeps_threads_validation() {
        let err = parse_args_from(["--miner-address", "addr", "--threads", "0"])
            .expect_err("zero threads must be rejected");

        assert!(err.to_string().contains("--threads must be >= 1"));
    }

    #[test]
    fn parser_keeps_loop_and_max_tries_options() {
        let cfg = parse_args_from([
            "--miner-address",
            "addr",
            "--max-tries",
            "7",
            "--threads",
            "2",
            "--loop",
        ])
        .expect("valid manual args should parse");

        assert_eq!(cfg.max_tries, 7);
        assert_eq!(cfg.threads, 2);
        assert!(cfg.loop_mode);
    }

    #[test]
    fn known_submit_rejection_classes_have_actionable_text() {
        for code in [
            "stale_template",
            "invalid_pow",
            "malformed_serialization",
            "missing_parent",
            "invalid_timestamp",
            "duplicate_block",
            "invalid_coinbase",
            "invalid_merkle_or_payload",
            "unknown_validation_error",
            "chain_id_mismatch",
            "internal_error",
            SUBMIT_FINALITY_UNKNOWN_CODE,
            "submit_timeout_before_acceptance",
        ] {
            let action = submit_rejection_action(code);
            assert!(!action.is_empty());
            assert_ne!(action, "no action needed");
        }
    }

    #[test]
    fn submit_payload_serializes_with_template_id_and_block() {
        let block = Block {
            header: BlockHeader {
                version: 1,
                parents: vec!["p".into()],
                timestamp: 1,
                nonce: 1,
                difficulty: 1,
                merkle_root: "m".into(),
                state_root: "s".into(),
                blue_score: 1,
                height: 1,
            },
            transactions: vec![],
            hash: "h".into(),
        };
        let req = SubmitRequest {
            template_id: "tpl-1".into(),
            block,
        };
        let v = serde_json::to_value(&req).expect("serialize");
        assert_eq!(v["template_id"], "tpl-1");
        assert!(v["block"].is_object());
    }

    #[test]
    fn nonzero_mined_nonce_recomputes_canonical_block_hash() {
        let header = BlockHeader {
            version: 1,
            parents: vec!["p".into()],
            timestamp: 1,
            nonce: 0,
            difficulty: 1,
            merkle_root: "m".into(),
            state_root: "s".into(),
            blue_score: 1,
            height: 1,
        };
        let template_hash = pulsedag_core::types::compute_block_hash(&header);
        let mut block = Block {
            hash: template_hash.clone(),
            header: header.clone(),
            transactions: vec![],
        };
        let mut mined_header = header;
        mined_header.nonce = 1;
        apply_mined_header(&mut block, mined_header, None).unwrap();
        assert_eq!(
            block.hash,
            pulsedag_core::types::compute_block_hash(&block.header)
        );
        assert_ne!(block.hash, template_hash);
    }

    #[test]
    fn activated_v2_mined_nonce_recomputes_chain_bound_block_hash() {
        let identity = ProtocolActivationIdentity::activated_v2(
            "pulsedag-testnet-v2",
            "44".repeat(32),
            GHOSTDAG_V1_ORDERING_VERSION,
        );
        let header = BlockHeader {
            version: 2,
            parents: vec!["11".repeat(32)],
            timestamp: 1_700_000_000,
            nonce: 0,
            difficulty: 0x207f_ffff,
            merkle_root: "22".repeat(32),
            state_root: "33".repeat(32),
            blue_score: 1,
            height: 2,
        };
        let template_hash =
            pulsedag_core::compute_block_hash_v2(&header, &identity.chain_id).unwrap();
        let mut block = Block {
            hash: template_hash.clone(),
            header: header.clone(),
            transactions: vec![],
        };
        let mut mined_header = header;
        mined_header.nonce = 1;
        apply_mined_header(&mut block, mined_header, Some(&identity)).unwrap();

        assert_eq!(
            block.hash,
            pulsedag_core::compute_block_hash_v2(&block.header, &identity.chain_id).unwrap()
        );
        assert_ne!(block.hash, template_hash);
    }
