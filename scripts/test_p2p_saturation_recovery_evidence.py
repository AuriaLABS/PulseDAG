"""Regression cases for the #1684 CI collector. Runs without a daemon."""

import json
from pathlib import Path
import tempfile
import unittest

from p2p_saturation_recovery_evidence import TEST, TIMEOUT, collect


PARENT = "a" * 64
CHILD = "b" * 64


def receipt(digest):
    return f'INFO event=\x1b[32m"peer_block_received"\x1b[0m block_hash={digest} parent_count=1\n'


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.scratch = Path(tmp.name) / "scratch"
        self.evidence = Path(tmp.name) / "evidence"
        self.evidence.mkdir()
        self.test_dir = self.scratch / "pulsedag-saturation-e2e-42"
        self.test_dir.mkdir(parents=True)
        self.output = self.evidence / "run-1.log"
        self.output.write_text(
            f"test {TEST} ... logs and databases: {self.test_dir}\n"
            f"held parent {PARENT} child {CHILD}\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored;\n"
        )
        self.victim = self.test_dir / "n2.log"
        for name in ("n1.log", "n2.log"):
            (self.test_dir / name).write_text(receipt(CHILD) + receipt(PARENT))

    def stage(self):
        result = collect(self.scratch, self.evidence, 1)
        self.assertEqual(json.loads((self.evidence / "run-1-evidence.json").read_text()), result)
        return result["stage"]

    def test_only_direct_daemon_logs(self):
        db = self.test_dir / "db"
        db.mkdir()
        (db / "000001.log").write_bytes(b"wal")
        (self.test_dir / "extra.log").touch()
        self.assertEqual(self.stage(), "passed")
        self.assertEqual(sorted(p.name for p in (self.evidence / "run-1-nodes").rglob("*")),
                         ["n1.log", "n2.log"])

    def test_missing_victim_log(self):
        self.victim.unlink()
        self.assertEqual(self.stage(), "incomplete_evidence")

    def test_symlink_is_not_copied(self):
        self.victim.unlink()
        self.victim.symlink_to(self.test_dir / "n1.log")
        self.assertEqual(self.stage(), "incomplete_evidence")
        self.assertFalse((self.evidence / "run-1-nodes/n2.log").exists())

    def test_ambiguous_directory(self):
        (self.scratch / "pulsedag-saturation-e2e-43").mkdir()
        self.assertEqual(self.stage(), "incomplete_evidence")

    def test_no_victim_child(self):
        self.victim.write_text(receipt(CHILD + "1") + receipt(PARENT))
        self.assertEqual(self.stage(), "victim_child_not_observed")

    def test_missing_parent_field_is_not_a_receipt(self):
        self.victim.write_text(receipt(CHILD) + f'event="peer_block_v2_processed" missing_parents=["{PARENT}"]\n')
        self.assertEqual(self.stage(), "victim_parent_not_observed")

    def test_receipts_do_not_prove_consumption(self):
        self.output.write_text(self.output.read_text().split("test result:")[0] + TIMEOUT)
        self.assertEqual(self.stage(), "registered_request_timeout")

    def test_zero_tests(self):
        self.output.write_text(self.output.read_text().replace("1 passed", "0 passed"))
        self.assertEqual(self.stage(), "test_incomplete_or_failed")

    def test_duplicate_branch(self):
        self.output.write_text(self.output.read_text() + f"held parent {PARENT} child {CHILD}\n")
        self.assertEqual(self.stage(), "incomplete_evidence")


if __name__ == "__main__":
    unittest.main()
