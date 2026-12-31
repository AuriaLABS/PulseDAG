"""Negative-only safety regressions for pre-GO public-testnet identity drafts.

All apparent hashes and peer IDs here are SYNTHETIC test values, not real
network identities, frozen artifacts, genesis or permission to launch.
"""
from __future__ import annotations

import base64
import copy
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
# Fake binary Ed25519 public-key fields / SHA256 digests, NOT real bootnode keys.
# Both alphabets below encode the SAME first synthetic multihash.
FAKE_PEER_A = "12D3KooW9tJMax94Lrqw7Y5Qw36viGQAS2gTEPQ5Wg1vTk7xPfQs"
FAKE_PEER_B = "12D3KooWC3hpAb3PGQMBaS5etbYL2H6aF7QtnRNKPjLvKuZ8JKjV"
FAKE_PEER_A_CID = "bafzaajaiaejcaaicamcakbqhbaequcymbuha6earcijrifiwc4mbsgq3dqor4hza"
FAKE_SHA58 = "QmfZxBuQen1NwBcAt7QEs7Cnyx4S5JsE11ZgywXhucyFx3"
FAKE_SHA_CID = "bafzbeih77367z6727h4pp5xv6tz7f4pq57xo33hl5lu6rz7g4xsohyxb4a"


def cidv1_bytes(raw: bytes) -> str:
    """Make malformed CIDv1 fixtures without relying on the production parser."""
    return "b" + base64.b32encode(raw).decode("ascii").lower().rstrip("=")


from native_v3_header_hash_oracle import canonical_material  # noqa: E402
from pulsehash_identity_study import genesis, lp  # noqa: E402
from pulsehash_v1_1_oracle import study_id  # noqa: E402
from v3_public_testnet_identity_shape_gate import (  # noqa: E402
    CADENCE_SHA256,
    POLICY_SHA256,
    MAX_LOCAL_BINARY_BYTES,
    _hash_local_regular_file,
    _clean_local_checkout_head,
    CandidateError,
    check_candidate,
    check_local_artifact_bytes,
    parse_manifest,
)


def candidate() -> dict:
    return {
        "schema": "pulsedag.v3.public-testnet-identity-draft.v1",
        "status": "UNAPPROVED_DRAFT",
        "network_profile": "public-testnet-v3",
        "chain_id": "pulsedag-public-testnet-v3-draft",
        "genesis_hash": "ab" * 32,
        "genesis_timestamp_ns": 1_800_000_000_000_000_000,
        "signing_domain": "pulsedag:v3:public-testnet:draft-not-frozen",
        "consensus_candidate": "native-v3-unapproved",
        "source_git_sha": "cd" * 20,
        "node_artifact_sha256": "12" * 32,
        "miner_artifact_sha256": "34" * 32,
        "config_sha256": "56" * 32,
        "monetary_policy_sha256": POLICY_SHA256,
        "cadence_sha256": CADENCE_SHA256,
        "bootnode_peer_ids": [FAKE_PEER_A, FAKE_PEER_B],
        "monetary_runtime_enabled": False,
        "contracts_enabled": False,
        "admin_enabled": False,
        "public_testnet_ready": False,
        "thirty_day_clock_started": False,
        "allow_legacy_fallback": False,
        "future_mainnet_identity": None,
    }


class DraftIdentityShapeGateTests(unittest.TestCase):
    def reject(self, name: str, value: object) -> None:
        m = candidate()
        m[name] = value
        with self.subTest(name=name, value=value), self.assertRaises(CandidateError):
            check_candidate(m)

    def test_synthetic_shape_success_never_grants_go(self) -> None:
        result = check_candidate(candidate())
        self.assertEqual(result["schema_shape"], "PASS_ONLY")
        for flag in (
            "public_testnet_launch_authorized", "mainnet_launch_authorized",
            "monetary_runtime_enabled", "contracts_enabled",
            "source_and_artifacts_authenticated", "genesis_and_consensus_verified",
            "mainnet_cross_identity_frozen",
        ):
            self.assertIs(result[flag], False)

    def test_frozen_or_go_status_denied(self) -> None:
        for status in ("APPROVED", "GO_PUBLIC_TESTNET", "FROZEN", "READY"):
            self.reject("status", status)

    def test_reject_legacy_and_claimed_live_consensus_modes(self) -> None:
        for mode in ("legacy", "ghostdag_v1", "monetary_v3", "native-v3-active"):
            self.reject("consensus_candidate", mode)

    def test_reject_mainnet_and_private_namespaces(self) -> None:
        for chain in ("pulsedag-mainnet-v3", "pulsedag-private-v3", "pulsedag-testnet"):
            self.reject("chain_id", chain)
        self.reject("signing_domain", "pulsedag:v3:mainnet:draft")

    def test_reject_study_ids_as_draft_network_labels(self) -> None:
        fixtures = Path(__file__).resolve().parents[2] / "docs" / "fixtures"
        offline = fixtures / "offline_genesis_1049.json"
        tree = fixtures / "offline_genesis_1049_tree.json"
        settlement = fixtures / "pulsehash_v1_1_k32_settlement.json"
        rehearsal_id = json.loads(offline.read_text(encoding="utf-8"))["effective_id"]
        settlement_id = json.loads(settlement.read_text(encoding="utf-8"))["chain"]
        tree_id = json.loads(tree.read_text(encoding="utf-8"))["effective_id"]
        rules = fixtures / "offline_genesis_1049_rules.json"
        rules_id = json.loads(rules.read_text(encoding="utf-8"))["effective_id"]
        depth = fixtures / "offline_genesis_1049_depth.json"
        depth_id = json.loads(depth.read_text(encoding="utf-8"))["effective_id"]
        blue = fixtures / "offline_genesis_1049_blue.json"
        blue_id = json.loads(blue.read_text(encoding="utf-8"))["effective_id"]
        ids = (rehearsal_id, tree_id, rules_id, depth_id, blue_id, settlement_id)
        self.assertEqual(len(set(ids)), len(ids))
        for chain in ids:
            self.reject("chain_id", chain)

    def test_reject_malformed_hashes_and_placeholders(self) -> None:
        for value in ("0" * 64, "AB" * 32, "REPLACE_ME", "ab" * 31, "ff" * 32 + "0"):
            self.reject("genesis_hash", value)
        self.reject("source_git_sha", "0" * 40)
        self.reject("node_artifact_sha256", "TBD")
        self.reject("config_sha256", "00" * 32)

    def test_reject_monetary_fingerprint_drift(self) -> None:
        self.reject("monetary_policy_sha256", "aa" * 32)
        self.reject("cadence_sha256", "bb" * 32)

    def test_reject_runtime_activation_contracts_and_public_flags(self) -> None:
        for field in (
            "monetary_runtime_enabled", "contracts_enabled", "admin_enabled",
            "public_testnet_ready", "thirty_day_clock_started", "allow_legacy_fallback",
        ):
            self.reject(field, True)
            self.reject(field, "false")
            self.reject(field, 0)

    def test_reject_numeric_boolean_genesis_and_overflow(self) -> None:
        for value in (True, 0, -1, (1 << 64), "1800000000000000000"):
            self.reject("genesis_timestamp_ns", value)

    def test_require_unique_proposed_bootnode_identities(self) -> None:
        self.reject("bootnode_peer_ids", [])
        self.reject("bootnode_peer_ids", [FAKE_PEER_A] * 2)
        self.reject("bootnode_peer_ids", FAKE_PEER_A)
        self.reject("bootnode_peer_ids", ["short", "also-short"])

    def test_reject_non_peer_id_bootnode_ascii_and_accept_lexical_cidv1(self) -> None:
        # Each negative Base58 fixture differs from a valid lexical peer ID
        # by exactly one forbidden character. Multiple forbidden letters in
        # a fixture would mask regressions in the alphabet checker.
        good = candidate()["bootnode_peer_ids"][0]
        self.assertIn("S", good)
        for forbidden in ("0", "O", "I", "l", "!"):
            invalid = good.replace("S", forbidden, 1)
            with self.subTest(forbidden=forbidden):
                self.reject("bootnode_peer_ids", [good, invalid])

        for invalid in (
            "baf" + "a" * 20 + "0",  # invalid CIDv1 base32 character
            "baf" + "a" * 20 + "8",  # valid base58 digit but illegal CIDv1 base32
        ):
            with self.subTest(invalid=invalid):
                self.reject("bootnode_peer_ids", [good, invalid])

        m = candidate()
        m["bootnode_peer_ids"] = [FAKE_PEER_A_CID, FAKE_PEER_B]
        verdict = check_candidate(m)
        self.assertEqual(verdict["schema_shape"], "PASS_ONLY")
        self.assertFalse(verdict["public_testnet_launch_authorized"])
        self.assertFalse(verdict["genesis_and_consensus_verified"])

    def test_reject_duplicate_identity_across_base58_and_cidv1(self) -> None:
        self.reject("bootnode_peer_ids", [FAKE_PEER_A, FAKE_PEER_A_CID])

    def test_accept_synthetic_sha2_multihash_not_as_network_authority(self) -> None:
        m = candidate()
        m["bootnode_peer_ids"] = [FAKE_SHA58, FAKE_PEER_B]
        self.assertFalse(check_candidate(m)["public_testnet_launch_authorized"])
        m["bootnode_peer_ids"] = [FAKE_SHA_CID, FAKE_PEER_B]
        self.assertFalse(check_candidate(m)["source_and_artifacts_authenticated"])
        self.reject("bootnode_peer_ids", [FAKE_SHA58, FAKE_SHA_CID])

    def test_reject_wrong_cid_codec_and_multihash_payload(self) -> None:
        ed25519 = bytes((0, 36, 8, 1, 18, 32)) + bytes(range(1, 33))
        for malformed in (
            cidv1_bytes(bytes((2, 0x72)) + ed25519),  # wrong CID version
            cidv1_bytes(bytes((1, 0x71)) + ed25519),  # wrong codec
            cidv1_bytes(bytes((1, 0x72)) + ed25519[:-1]),  # truncated identity
            cidv1_bytes(bytes((1, 0x72)) + ed25519 + b"X"),  # excess trailing byte
            cidv1_bytes(bytes((1, 0x72)) + bytes((0, 36, 8, 2, 18, 32))
                        + bytes(range(1, 33))),  # unsupported identity type
            cidv1_bytes(bytes((1, 0x72, 0x13, 32)) + bytes(range(32))),
            cidv1_bytes(bytes((1, 0x72, 0x12, 31)) + bytes(range(31))),  # SHA2 exact 32 bytes, not 31
            cidv1_bytes(bytes((1, 0x72, 0x12, 33)) + bytes(range(33))),  # SHA2 exact 32 bytes, not 33
            cidv1_bytes(bytes((1, 0x72, 0x80, 0x00, 36, 8, 1, 18, 32))
                        + bytes(range(1, 33))),  # nonminimal multihash varint
        ):
            with self.subTest(malformed=malformed):
                self.reject("bootnode_peer_ids", [FAKE_PEER_B, malformed])

    def test_legacy_lexically_valid_gibberish_is_not_a_peer_id(self) -> None:
        for malformed in ("123456789ABCDEFGHJKLMNPQRSTUVWXYZ", "baf" + "a" * 32,
                          FAKE_PEER_A[:-1], FAKE_PEER_A + "2"):
            with self.subTest(malformed=malformed):
                self.reject("bootnode_peer_ids", [FAKE_PEER_B, malformed])

    def test_reject_same_daemon_and_miner_digest(self) -> None:
        self.reject("miner_artifact_sha256", candidate()["node_artifact_sha256"])

    def test_reject_missing_unexpected_and_secret_named_fields(self) -> None:
        m = candidate()
        del m["contracts_enabled"]
        with self.assertRaises(CandidateError):
            check_candidate(m)
        m = candidate()
        m["wallet_seed"] = "secret"
        with self.assertRaises(CandidateError):
            check_candidate(m)

    def test_mainnet_identity_not_required_before_testnet_freeze(self) -> None:
        m = candidate()
        m["future_mainnet_identity"] = {
            "chain_id": "pulsedag-mainnet-v3",
            "genesis_hash": "cd" * 32,
            "signing_domain": "pulsedag:v3:mainnet:later",
        }
        result = check_candidate(m)
        self.assertTrue(result["future_mainnet_identity_shape_checked"])
        self.assertFalse(result["mainnet_cross_identity_frozen"])
        self.assertFalse(result["mainnet_launch_authorized"])

    def test_reject_future_mainnet_disguised_as_other_network(self) -> None:
        baseline = {
            "chain_id": "pulsedag-mainnet-v3",
            "genesis_hash": "cd" * 32,
            "signing_domain": "pulsedag:v3:mainnet:later",
        }
        for incorrect in (
            {"chain_id": "pulsedag-public-testnet-v3-other"},
            {"chain_id": "pulsedag-mainnet-v2"},
            {"chain_id": "pulsedag-mainnet-v3-DRAFT"},
            {"chain_id": "pulsedag-mainnet-v3-shadow_2"},
            {"signing_domain": "pulsedag:v3:public-testnet:other"},
            {"signing_domain": "pulsedag:v3:mainnet:x"},
            {"signing_domain": "pulsedag:v3:mainnet:BAD"},
            {"signing_domain": "pulsedag:legacy:mainnet:other"},
        ):
            draft = candidate()
            draft["future_mainnet_identity"] = {**baseline, **incorrect}
            with self.subTest(incorrect=incorrect), self.assertRaises(CandidateError):
                check_candidate(draft)

    def test_absent_future_mainnet_is_not_mistaken_for_authority(self) -> None:
        verdict = check_candidate(candidate())
        self.assertFalse(verdict["future_mainnet_identity_shape_checked"])
        self.assertFalse(verdict["mainnet_cross_identity_frozen"])
        self.assertFalse(verdict["mainnet_launch_authorized"])

    def test_any_testnet_mainnet_overlap_rejected(self) -> None:
        m = candidate()
        distinct = {
            "chain_id": "pulsedag-mainnet-v3",
            "genesis_hash": "cd" * 32,
            "signing_domain": "pulsedag:v3:mainnet:later",
        }
        for field in distinct:
            v = copy.deepcopy(m)
            v["future_mainnet_identity"] = {**distinct, field: m[field]}
            with self.subTest(field=field), self.assertRaises(CandidateError):
                check_candidate(v)

    def test_reject_duplicate_json_fields_and_oversized_manifest(self) -> None:
        with self.assertRaises(CandidateError):
            parse_manifest(b'{"schema": "one", "schema": "two"}')
        with self.assertRaises(CandidateError):
            parse_manifest(b" " * (64 * 1024 + 1))
        with self.assertRaises(CandidateError):
            parse_manifest(b"\xff")
        self.assertEqual(check_candidate(parse_manifest(json.dumps(candidate()).encode()))["schema_shape"], "PASS_ONLY")

    def test_local_artifacts_match_draft_bytes_without_any_go(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            node, miner, config = (root / name for name in ("node.bin", "miner.bin", "node.conf"))
            node.write_bytes(b"node:nonexecuted:snapshot-a")
            miner.write_bytes(b"miner:nonexecuted:snapshot-b")
            config.write_bytes(b"public_testnet_ready=false\ncontracts_enabled=false\n")
            manifest = candidate()
            manifest["node_artifact_sha256"] = hashlib.sha256(node.read_bytes()).hexdigest()
            manifest["miner_artifact_sha256"] = hashlib.sha256(miner.read_bytes()).hexdigest()
            manifest["config_sha256"] = hashlib.sha256(config.read_bytes()).hexdigest()
            result = check_local_artifact_bytes(
                manifest, node, miner, config, manifest["source_git_sha"]
            )
            self.assertEqual(result["local_artifact_byte_consistency"], "PASS_ONLY")
            self.assertTrue(result["local_checkout_head_matches_draft"])
            for name in (
                "public_testnet_launch_authorized",
                "mainnet_launch_authorized",
                "source_provenance_attested",
                "builder_and_artifacts_authenticated",
                "source_and_artifacts_authenticated",
                "genesis_and_consensus_verified",
                "monetary_runtime_enabled",
                "contracts_enabled",
            ):
                self.assertIs(result[name], False)

            for label, mutate in (
                ("miner", miner),
                ("node", node),
                ("config", config),
            ):
                with self.subTest(label=label):
                    before = mutate.read_bytes()
                    mutate.write_bytes(before + b"tampered")
                    with self.assertRaises(CandidateError):
                        check_local_artifact_bytes(
                            manifest, node, miner, config, manifest["source_git_sha"]
                        )
                    mutate.write_bytes(before)
            with self.assertRaises(CandidateError):
                check_local_artifact_bytes(manifest, node, miner, config, "ab" * 20)
            manifest["contracts_enabled"] = True
            with self.assertRaises(CandidateError):
                check_local_artifact_bytes(
                    manifest, node, miner, config, manifest["source_git_sha"]
                )

    def test_local_artifact_checker_rejects_links_and_nonregular_files(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            node, miner, config = (root / name for name in ("node", "miner", "config"))
            node.write_bytes(b"node")
            miner.write_bytes(b"miner")
            config.write_bytes(b"config")
            manifest = candidate()
            for path, key in (
                (node, "node_artifact_sha256"),
                (miner, "miner_artifact_sha256"),
                (config, "config_sha256"),
            ):
                manifest[key] = hashlib.sha256(path.read_bytes()).hexdigest()
            alias = root / "alias"
            alias.symlink_to(node)
            with self.assertRaises(CandidateError):
                check_local_artifact_bytes(
                    manifest, alias, miner, config, manifest["source_git_sha"]
                )
            with self.assertRaises(CandidateError):
                check_local_artifact_bytes(
                    manifest, root, miner, config, manifest["source_git_sha"]
                )
            fifo = root / "fifo"
            os.mkfifo(fifo)
            # Must fail promptly, not block trying to read a special file.
            with self.assertRaises(CandidateError):
                check_local_artifact_bytes(
                    manifest, fifo, miner, config, manifest["source_git_sha"]
                )
            with self.assertRaises(CandidateError):
                check_local_artifact_bytes(
                    manifest, node, node, config, manifest["source_git_sha"]
                )

    def test_reject_atomic_path_replacement_during_hashing(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            artifact = root / "node.bin"
            replacement = root / "replacement.bin"
            artifact.write_bytes(b"original artifact" * 16)
            replacement.write_bytes(b"substituted artifact" * 16)
            actual_sha256 = hashlib.sha256

            class SwapHash:
                def __init__(self) -> None:
                    self.digest = actual_sha256()
                    self.swapped = False

                def update(self, data: bytes) -> None:
                    if not self.swapped:
                        os.replace(replacement, artifact)
                        self.swapped = True
                    self.digest.update(data)

                def hexdigest(self) -> str:
                    return self.digest.hexdigest()

            with mock.patch(
                "v3_public_testnet_identity_shape_gate.hashlib.sha256", side_effect=SwapHash
            ), self.assertRaises(CandidateError):
                _hash_local_regular_file(artifact, "node", MAX_LOCAL_BINARY_BYTES)

    def test_cli_local_consistency_requires_all_inputs_and_clean_checkout(self) -> None:
        script = Path(__file__).resolve().parents[1] / "v3_public_testnet_identity_shape_gate.py"
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            repository = root / "repo"
            repository.mkdir()
            subprocess.run(["git", "-C", str(repository), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repository), "config", "user.name", "Fixture"], check=True)
            subprocess.run(["git", "-C", str(repository), "config", "user.email", "fixture@example.invalid"], check=True)
            source = repository / "readme"
            source.write_text("synthetic source", encoding="utf-8")
            subprocess.run(["git", "-C", str(repository), "add", "readme"], check=True)
            subprocess.run(["git", "-C", str(repository), "commit", "-qm", "synthetic"], check=True)
            sha = subprocess.run(
                ["git", "-C", str(repository), "rev-parse", "HEAD"],
                check=True, capture_output=True, text=True,
            ).stdout.strip()
            node, miner, config = (root / name for name in ("node", "miner", "config"))
            node.write_bytes(b"node")
            miner.write_bytes(b"miner")
            config.write_bytes(b"config")
            manifest = candidate()
            manifest["source_git_sha"] = sha
            for path, name in (
                (node, "node_artifact_sha256"),
                (miner, "miner_artifact_sha256"),
                (config, "config_sha256"),
            ):
                manifest[name] = hashlib.sha256(path.read_bytes()).hexdigest()
            draft = root / "draft.json"
            draft.write_text(json.dumps(manifest), encoding="utf-8")
            args = [
                sys.executable, str(script), str(draft),
                "--node-file", str(node), "--miner-file", str(miner),
                "--config-file", str(config), "--source-repo", str(repository),
            ]
            correct = subprocess.run(args, text=True, capture_output=True, check=False)
            self.assertEqual(correct.returncode, 0, correct.stderr)
            self.assertFalse(json.loads(correct.stdout)["public_testnet_launch_authorized"])
            for name in ("extra.rs", "ignored-generated.rs"):
                if name.startswith("ignored"):
                    subprocess.run(
                        ["git", "-C", str(repository), "config", "core.excludesFile",
                         str(root / "excludes")], check=True,
                    )
                    (root / "excludes").write_text(name + "\n", encoding="utf-8")
                extra = repository / name
                extra.write_text("synthetic additional source", encoding="utf-8")
                contaminated = subprocess.run(
                    args, text=True, capture_output=True, check=False
                )
                self.assertNotEqual(contaminated.returncode, 0)
                self.assertIn("untracked or ignored", contaminated.stderr)
                extra.unlink()
            nested = repository / "clean-subdirectory"
            nested.mkdir()
            nested_args = [*args[:-1], str(nested)]
            nested_result = subprocess.run(
                nested_args, text=True, capture_output=True, check=False
            )
            self.assertNotEqual(nested_result.returncode, 0)
            self.assertIn("NO-GO", nested_result.stderr)
            incomplete = subprocess.run(args[:-2], text=True, capture_output=True, check=False)
            self.assertNotEqual(incomplete.returncode, 0)
            self.assertIn("NO-GO", incomplete.stderr)
            source.write_text("dirty source", encoding="utf-8")
            dirty = subprocess.run(args, text=True, capture_output=True, check=False)
            self.assertNotEqual(dirty.returncode, 0)
            self.assertIn("NO-GO", dirty.stderr)
            source.write_text("synthetic source", encoding="utf-8")
            subprocess.run(
                ["git", "-C", str(repository), "update-index", "--assume-unchanged", "readme"],
                check=True,
            )
            source.write_text("changed but hidden from git status", encoding="utf-8")
            hidden = subprocess.run(args, text=True, capture_output=True, check=False)
            self.assertNotEqual(hidden.returncode, 0)
            self.assertIn("NO-GO", hidden.stderr)
            hidden_subdir = subprocess.run(
                nested_args, text=True, capture_output=True, check=False
            )
            self.assertNotEqual(hidden_subdir.returncode, 0)
            self.assertIn("NO-GO", hidden_subdir.stderr)
            subprocess.run(
                ["git", "-C", str(repository), "update-index", "--no-assume-unchanged", "readme"],
                check=True,
            )
            source.write_text("synthetic source", encoding="utf-8")
            subprocess.run(
                ["git", "-C", str(repository), "update-index", "--skip-worktree", "readme"],
                check=True,
            )
            skipped = subprocess.run(args, text=True, capture_output=True, check=False)
            self.assertNotEqual(skipped.returncode, 0)
            self.assertIn("NO-GO", skipped.stderr)

    def test_cli_rejects_gitlinks_even_if_submodule_changes_are_ignored(self) -> None:
        script = Path(__file__).resolve().parents[1] / "v3_public_testnet_identity_shape_gate.py"
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            dependency = root / "upstream"
            repository = root / "source"
            for git_root in (dependency, repository):
                git_root.mkdir()
                subprocess.run(["git", "-C", str(git_root), "init", "-q"], check=True)
                subprocess.run(
                    ["git", "-C", str(git_root), "config", "user.name", "Fixture"],
                    check=True,
                )
                subprocess.run(
                    ["git", "-C", str(git_root), "config", "user.email", "fixture@example.invalid"],
                    check=True,
                )
                (git_root / "tracked").write_text("original", encoding="utf-8")
                subprocess.run(["git", "-C", str(git_root), "add", "tracked"], check=True)
                subprocess.run(
                    ["git", "-C", str(git_root), "commit", "-qm", "synthetic"],
                    check=True,
                )
            subprocess.run(
                [
                    "git", "-C", str(repository), "-c", "protocol.file.allow=always",
                    "submodule", "add", "-q", str(dependency), "nested",
                ],
                check=True,
            )
            subprocess.run(
                ["git", "-C", str(repository), "commit", "-qm", "add synthetic submodule"],
                check=True,
            )
            sha = subprocess.run(
                ["git", "-C", str(repository), "rev-parse", "HEAD"],
                check=True, capture_output=True, text=True,
            ).stdout.strip()
            node, miner, config = (root / name for name in ("node", "miner", "config"))
            node.write_bytes(b"node")
            miner.write_bytes(b"miner")
            config.write_bytes(b"config")
            draft = candidate()
            draft["source_git_sha"] = sha
            for name, path in (
                ("node_artifact_sha256", node),
                ("miner_artifact_sha256", miner),
                ("config_sha256", config),
            ):
                draft[name] = hashlib.sha256(path.read_bytes()).hexdigest()
            draft_path = root / "unapproved.json"
            draft_path.write_text(json.dumps(draft), encoding="utf-8")
            args = [
                sys.executable, str(script), str(draft_path),
                "--node-file", str(node), "--miner-file", str(miner),
                "--config-file", str(config), "--source-repo", str(repository),
            ]
            clean = subprocess.run(args, check=False, text=True, capture_output=True)
            self.assertNotEqual(clean.returncode, 0)
            self.assertIn("submodules", clean.stderr)
            subprocess.run(
                ["git", "-C", str(repository), "config", "submodule.nested.ignore", "all"],
                check=True,
            )
            (repository / "nested" / "tracked").write_text(
                "dirty but ignored by parent", encoding="utf-8"
            )
            hidden = subprocess.run(args, check=False, text=True, capture_output=True)
            self.assertNotEqual(hidden.returncode, 0)
            self.assertIn("NO-GO", hidden.stderr)

    def test_stale_fsmonitor_cannot_hide_modified_source(self) -> None:
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp) / "repo"
            repo.mkdir()
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(
                ["git", "-C", str(repo), "config", "user.name", "Fixture"],
                check=True,
            )
            subprocess.run(
                ["git", "-C", str(repo), "config", "user.email", "fixture@example.invalid"],
                check=True,
            )
            source = repo / "tracked"
            source.write_text("original", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "add", "tracked"], check=True)
            subprocess.run(
                ["git", "-C", str(repo), "commit", "-qm", "fixture"],
                check=True,
            )
            self.assertEqual(len(_clean_local_checkout_head(repo)), 40)
            monitor = repo / ".git" / "stale-fsmonitor.sh"
            monitor.write_text(
                '#!/bin/sh\nprintf "unchanged-token\\000"\n',
                encoding="utf-8",
            )
            monitor.chmod(0o755)
            subprocess.run(
                ["git", "-C", str(repo), "config", "core.fsmonitor", str(monitor)],
                check=True,
            )
            # Warm the hook to register a cached fsmonitor state.
            subprocess.run(
                ["git", "-C", str(repo), "status", "--porcelain"],
                check=True, capture_output=True,
            )
            source.write_text("tampered tracked source", encoding="utf-8")
            with self.assertRaises(CandidateError):
                _clean_local_checkout_head(repo)

    def test_cli_success_still_prints_explicit_no_go(self) -> None:
        script = Path(__file__).resolve().parents[1] / "v3_public_testnet_identity_shape_gate.py"
        with tempfile.TemporaryDirectory() as work:
            path = Path(work) / "synthetic-not-launch-authority.json"
            path.write_text(json.dumps(candidate()), encoding="utf-8")
            result = subprocess.run([sys.executable, str(script), str(path)], check=False,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            outcome = json.loads(result.stdout)
            self.assertFalse(outcome["public_testnet_launch_authorized"])
            self.assertFalse(outcome["monetary_runtime_enabled"])
            broken = candidate()
            broken["contracts_enabled"] = True
            path.write_text(json.dumps(broken), encoding="utf-8")
            failure = subprocess.run([sys.executable, str(script), str(path)], check=False,
                                     capture_output=True, text=True)
            self.assertNotEqual(failure.returncode, 0)
            self.assertIn("NO-GO", failure.stderr)


class CandidatePulseHashIdentityFramingTests(unittest.TestCase):
    """Check proposed framing only; the inputs below are NOT a network genesis."""

    def setUp(self) -> None:
        fixtures = Path(__file__).resolve().parents[2] / "docs" / "fixtures"
        self.spec = self.digest_fixture(fixtures / "pulsehash_v1_1_study_spec.txt")
        self.work = self.digest_fixture(fixtures / "pulsehash_v1_1_work_profile_d8.txt")
        self.domain = b"PulseDAG/PulseHash/pre-genesis-public-testnet/v1"
        self.label = b"pulsedag-public-testnet-v3-framing-only"
        self.config = bytes(range(32))  # synthetic, not a consensus config digest
        self.recipe = b"SYNTHETIC recipe; not a genesis header"

    @staticmethod
    def digest_fixture(path: Path) -> bytes:
        # Exact ASCII bytes, CRLF normalized to LF, terminal LF retained.
        raw = path.read_bytes().replace(b"\r\n", b"\n")
        raw.decode("ascii")
        if not raw.endswith(b"\n") or b"\r" in raw:
            raise ValueError(f"{path.name}: noncanonical line endings")
        return hashlib.sha256(raw).digest()

    @staticmethod
    def frame(domain, label, spec, work, config, recipe) -> bytes:
        if any(type(d) is not bytes or len(d) != 32 for d in (spec, work, config)):
            raise ValueError("expected three raw 32-byte commitments")
        if type(recipe) is not bytes or not 1 <= len(recipe) <= 8192:
            raise ValueError("invalid genesis recipe length")
        return lp(domain) + lp(label) + spec + work + config + lp(recipe)

    def inputs(self) -> tuple[bytes, ...]:
        return self.domain, self.label, self.spec, self.work, self.config, self.recipe

    def test_exact_approved_proof_and_work_rule_bytes(self) -> None:
        self.assertEqual(
            self.spec.hex(),
            "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783",
        )
        self.assertEqual(
            self.work.hex(),
            "aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6",
        )

    def test_synthetic_framing_golden(self) -> None:
        encoded = self.frame(*self.inputs())
        # Pin the complete preimage and its independently computed SHA-256.
        self.assertEqual(encoded.hex(), (
            "3000000050756c73654441472f50756c7365486173682f7072652d67656e657369"
            "732d7075626c69632d746573746e65742f76312700000070756c73656461672d7075"
            "626c69632d746573746e65742d76332d6672616d696e672d6f6e6c7970347c83b6"
            "7766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783aefa0aba21c"
            "331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab600010203040506"
            "0708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f2600000053594e"
            "544845544943207265636970653b206e6f7420612067656e6573697320686561646572"
        ))
        self.assertEqual(len(encoded), 233)
        self.assertEqual(
            hashlib.sha256(encoded).hexdigest(),
            "84659dcac1bbec2f369e90ff894ed85a6c3847b974ca4e70d89ac3327ae1b4cb",
        )

    def test_each_field_is_bound_and_digests_are_raw(self) -> None:
        inputs = self.inputs()
        baseline = hashlib.sha256(self.frame(*inputs)).digest()
        for index, value in enumerate(inputs):
            altered = list(inputs)
            altered[index] = bytes([value[0] ^ 1]) + value[1:]
            with self.subTest(field=index):
                self.assertNotEqual(
                    hashlib.sha256(self.frame(*altered)).digest(), baseline
                )
        for index in (2, 3, 4):
            altered = list(inputs)
            altered[index] = inputs[index].hex().encode("ascii")
            with self.subTest(raw_digest=index), self.assertRaises(ValueError):
                self.frame(*altered)
        swapped = list(inputs)
        swapped[2], swapped[3] = swapped[3], swapped[2]
        self.assertNotEqual(hashlib.sha256(self.frame(*swapped)).digest(), baseline)

    # Fixed, deliberately outside the public profile and signing namespaces.
    def rehearsal(self, label=b"offline-genesis-1049", signing=b"offline:1049:d9",
                  time_ns=1_800_000_000_123_456_789, merge_limit=256, settlement=None, work=None):
        work = self.work if work is None else work
        for value in (label, signing):
            if type(value) is not bytes:
                raise ValueError("expected an ASCII study label")
            study_id(value.decode("ascii"))
        if type(merge_limit) is not int or not 1 <= merge_limit <= 256:
            raise ValueError("outside the provisional merge budget")
        header = genesis(time_ns)
        recipe = canonical_material(header, label.decode("ascii"), True)
        schema = b"PulseDAG/PulseHash/config-rehearsal/v1"
        if settlement is not None:
            if type(settlement) is not bytes or len(settlement) != 32:
                raise ValueError("expected a raw 32-byte settlement digest")
            schema = b"PulseDAG/PulseHash/config-rehearsal/v2"
        config = (
            lp(schema) + lp(label) + lp(signing)
            + lp(b"PulseDAG:tx-sig:v3:bin1:sha3-512")
            + self.spec + work + bytes.fromhex(POLICY_SHA256 + CADENCE_SHA256)
            + struct.pack("<IIIQIQIIIHHQ", 3, 0x01010000, 0x207FFFFF, 500_000_000,
                          20, 1_000_000_000, 32, 8, merge_limit, 64, 256, time_ns)
            + lp(b"GD08-eligible-only/D9-Ed25519+ML-DSA-65/bin1/contracts-off")
        )
        if settlement is not None:
            config += settlement
        digest = hashlib.sha256(config).digest()
        frame = self.frame(self.domain, label, self.spec, work, digest, recipe)
        chain = hashlib.sha256(frame).hexdigest()
        final = canonical_material(header, chain, True)
        block = hashlib.sha256(final).digest()
        payload = (
            b"PulseDAG/PulseHash/startup-pin-d8-study/v1" + self.spec + work
            + digest + bytes.fromhex(chain) + block + struct.pack("<Q", time_ns)
        )
        return {
            "status": "OFFLINE TEST ONLY / NO-GO",
            "config_hex": config.hex(), "config_sha256": digest.hex(),
            "recipe_hex": recipe.hex(), "chain_preimage_hex": frame.hex(),
            "effective_id": chain, "header_hex": final.hex(),
            "genesis_sha256": block.hex(), "unsigned_pin_hex": payload.hex(),
        }

    def test_native_genesis_matches_rehearsal_bytes(self):
        path = (Path(__file__).resolve().parents[2] / "docs" / "fixtures"
                / "offline_genesis_1049_tree.json")
        vector = self.rehearsal()
        self.assertEqual(path.read_text(encoding="ascii"),
                         json.dumps(vector, indent=2, sort_keys=True) + "\n")
        self.assertNotEqual(vector["recipe_hex"], vector["header_hex"])
        self.assertNotIn(vector["genesis_sha256"], vector["chain_preimage_hex"])
        self.assertEqual(len(bytes.fromhex(vector["unsigned_pin_hex"])), 210)

    def test_flat_root_vector_is_history_only(self):
        path = (Path(__file__).resolve().parents[2] / "docs" / "fixtures"
                / "offline_genesis_1049.json")
        old = json.loads(path.read_text(encoding="ascii"))
        current = self.rehearsal()
        self.assertEqual(old["config_hex"], current["config_hex"])
        self.assertEqual(old["config_sha256"], current["config_sha256"])
        tag = b"PulseDAG:state-tree:root:v1"
        empty = hashlib.sha256(bytes([len(tag)]) + tag + bytes(8)).hexdigest()
        self.assertEqual(genesis(1_800_000_000_123_456_789)["state_root"], empty)
        for key in ("recipe_hex", "chain_preimage_hex", "effective_id", "header_hex",
                    "genesis_sha256", "unsigned_pin_hex"):
            with self.subTest(field=key):
                self.assertNotEqual(old[key], current[key])

    @staticmethod
    def settlement_rules(revisions=(1, 2, 1, 1, 1, 1), maturity=7200, merge_depth=None):
        # Offline encoding only. No dependency on document layout or language.
        if (type(revisions) is not tuple or len(revisions) != 6
                or any(type(v) is not int or not 1 <= v <= 255 for v in revisions)):
            raise ValueError("expected six ordered rule revisions")
        if type(maturity) is not int or not 1 <= maturity < 2**32:
            raise ValueError("invalid maturity")
        pairs = b"".join(struct.pack("<BB", n, v) for n, v in enumerate(revisions, 1))
        if merge_depth is None:
            return lp(b"PulseDAG/GD08/offline-rules/v1") + pairs + struct.pack("<I", maturity)
        if type(merge_depth) is not int or not 1 <= merge_depth < 2**64:
            raise ValueError("invalid merge depth")
        return (lp(b"PulseDAG/GD08/offline-rules/v2") + pairs
                + struct.pack("<IQ", maturity, merge_depth))

    def test_offline_tree_binds_current_gd08_rules(self):
        raw = self.settlement_rules()
        digest = hashlib.sha256(raw).digest()
        self.assertEqual(digest.hex(),
                         "e022efa816d3dd6887782439c6960c252c1c8a4791aece02f3bffbd070329531")
        rules = self.rehearsal(settlement=digest)
        path = (Path(__file__).resolve().parents[2] / "docs" / "fixtures"
                / "offline_genesis_1049_rules.json")
        self.assertEqual(path.read_text(encoding="ascii"),
                         json.dumps(rules, indent=2, sort_keys=True) + "\n")
        self.assertEqual(len(bytes.fromhex(rules["config_hex"])), 399)
        self.assertEqual(bytes.fromhex(rules["config_hex"])[-32:], digest)
        # Mutate each revision separately, including the pre-#1863 repetition rule.
        changed = [None, hashlib.sha256(self.settlement_rules(maturity=7199)).digest()]
        for i in range(6):
            revisions = [1, 2, 1, 1, 1, 1]
            revisions[i] = 3 - revisions[i]
            changed.append(hashlib.sha256(self.settlement_rules(tuple(revisions))).digest())
        self.assertEqual(len(set(changed)), len(changed))
        for value in changed:
            other = self.rehearsal(settlement=value)
            self.assertEqual(other["recipe_hex"], rules["recipe_hex"])
            for name in ("config_sha256", "chain_preimage_hex", "effective_id", "header_hex",
                         "genesis_sha256", "unsigned_pin_hex"):
                with self.subTest(field=name):
                    self.assertNotEqual(other[name], rules[name])

    def test_offline_identity_binds_the_merge_depth(self):
        raw = self.settlement_rules(merge_depth=4800)
        digest = hashlib.sha256(raw).digest()
        depth = self.rehearsal(settlement=digest)
        fixtures = Path(__file__).resolve().parents[2] / "docs" / "fixtures"
        path = fixtures / "offline_genesis_1049_depth.json"
        self.assertEqual(path.read_text(encoding="ascii"),
                         json.dumps(depth, indent=2, sort_keys=True) + "\n")
        # Only the rules record differs from the vector before the limit existed.
        rules = json.loads((fixtures / "offline_genesis_1049_rules.json").read_text("ascii"))
        self.assertEqual(depth["config_hex"][:-64], rules["config_hex"][:-64])
        self.assertEqual(depth["recipe_hex"], rules["recipe_hex"])
        others = [None, 4799, 4801, 28800, 2**64 - 1]
        for other in [rules] + [
            self.rehearsal(settlement=hashlib.sha256(
                self.settlement_rules(merge_depth=value)).digest())
            for value in others
        ]:
            for name in ("config_sha256", "chain_preimage_hex", "effective_id", "header_hex",
                         "genesis_sha256", "unsigned_pin_hex"):
                with self.subTest(field=name):
                    self.assertNotEqual(other[name], depth[name])
        for bad in (0, -1, True, 2**64, 4800.0, "4800"):
            with self.subTest(merge_depth=bad), self.assertRaises(ValueError):
                self.settlement_rules(merge_depth=bad)

    def test_offline_identity_binds_the_rule_that_counts_blue_blocks(self):
        fixtures = Path(__file__).resolve().parents[2] / "docs" / "fixtures"
        work = self.digest_fixture(fixtures / "pulsehash_v1_1_work_profile_d8_blue.txt")
        self.assertEqual(work.hex(),
                         "bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c")
        digest = hashlib.sha256(self.settlement_rules(merge_depth=4800)).digest()
        blue = self.rehearsal(settlement=digest, work=work)
        path = fixtures / "offline_genesis_1049_blue.json"
        self.assertEqual(path.read_text(encoding="ascii"),
                         json.dumps(blue, indent=2, sort_keys=True) + "\n")
        # Only the work-rule digest differs from the vector before it.
        depth = json.loads((fixtures / "offline_genesis_1049_depth.json").read_text("ascii"))
        self.assertEqual(blue["config_hex"], depth["config_hex"].replace(self.work.hex(), work.hex()))
        self.assertEqual(blue["recipe_hex"], depth["recipe_hex"])
        for name in ("config_sha256", "chain_preimage_hex", "effective_id", "header_hex",
                     "genesis_sha256", "unsigned_pin_hex"):
            with self.subTest(field=name):
                self.assertNotEqual(blue[name], depth[name])

    def test_offline_rules_reject_ambiguous_values(self):
        for bad in ((), (1,) * 5, (1,) * 7, (True,) * 6, (0,) * 6, (256,) * 6, b"123456"):
            with self.subTest(revisions=bad), self.assertRaises(ValueError):
                self.settlement_rules(bad)
        for bad in (0, -1, True, 2**32, 7200.0):
            with self.subTest(maturity=bad), self.assertRaises(ValueError):
                self.settlement_rules(maturity=bad)

    def test_offline_tree_rejects_noncanonical_rule_digests(self):
        for bad in (b"", bytes(31), bytes(33), b"ff" * 32, "x" * 32, True):
            with self.subTest(value=bad), self.assertRaises(ValueError):
                self.rehearsal(settlement=bad)

    def test_native_genesis_binds_profile_and_subsecond_time(self):
        local = self.rehearsal()
        for change in (dict(label=b"offline-other-1049"), dict(signing=b"offline:other"),
                       dict(time_ns=1_800_000_000_123_456_790), dict(merge_limit=255)):
            other = self.rehearsal(**change)
            for key in ("config_sha256", "effective_id", "genesis_sha256", "unsigned_pin_hex"):
                with self.subTest(field=key, change=change):
                    self.assertNotEqual(other[key], local[key])
        for bad in (0, -1, True, 1 << 64):
            with self.subTest(time_ns=bad), self.assertRaises(ValueError):
                self.rehearsal(time_ns=bad)

    def test_reject_malformed_rehearsal_inputs(self):
        for bad in (b"", b"x" * 65, b"a/b", b"\xff"):
            for name in ("label", "signing"):
                with self.subTest(field=name, value=bad), self.assertRaises(ValueError):
                    self.rehearsal(**{name: bad})
        for bad in (0, 257, True):
            with self.assertRaises(ValueError):
                self.rehearsal(merge_limit=bad)
        for bad in (b"", bytes(8193), "not bytes"):
            with self.assertRaises(ValueError):
                self.frame(*self.inputs()[:-1], bad)
        for bad in (bytes(31), bytes(33), "x" * 32):
            with self.assertRaises(ValueError):
                self.frame(self.domain, self.label, self.spec, self.work, bad, self.recipe)


if __name__ == "__main__":
    unittest.main()
