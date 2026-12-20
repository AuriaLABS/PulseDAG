"""Functional controls for the independent D9 fixture checker."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts/pq_d9_network_genesis_check.py"
FIXTURE = ROOT / "docs/fixtures/pq_d9_network_genesis_vectors.json"


class Coverage(unittest.TestCase):
    def setUp(self):
        self.doc = json.loads(FIXTURE.read_bytes())

    def check_result(self, status, marker):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "vector.json"
            path.write_text(json.dumps(self.doc), encoding="utf-8")
            run = subprocess.run([sys.executable, "-I", str(CHECKER), str(path)],
                                 capture_output=True, text=True, timeout=60)
        self.assertEqual(run.returncode, status, run.stdout + run.stderr)
        self.assertIn(marker, run.stdout)
        return run.stdout

    def test_permutation_preserves_coverage(self):
        self.doc["bindings"].reverse()
        self.doc["matrix"].reverse()
        out = self.check_result(0, "PASS total failures=0")
        self.assertEqual(out.count("auth=True"), 3)
        self.assertEqual(out.count("auth=False"), 24)

    def test_repeated_negative_cannot_mask_an_omission(self):
        rows = self.doc["matrix"]
        rows[1] = rows[2]
        self.assertEqual(len(rows), 27)
        self.assertEqual(sum(r["authorized"] for r in rows), 3)
        self.check_result(1, "expected all 27 distinct D9 combinations")

    def test_duplicate_binding_does_not_override_another(self):
        self.doc["bindings"].append(self.doc["bindings"][0])
        self.check_result(1, "expected exactly one binding")

    def test_both_dimensions_may_not_change_together(self):
        by_name = {b["name"]: b for b in self.doc["bindings"]}
        by_name["foreign-chain"]["genesis_hash"] = by_name["foreign-genesis"]["genesis_hash"]
        self.check_result(1, "change only the network or only the genesis")

    def test_integer_does_not_stand_in_for_bool(self):
        row = self.doc["matrix"][0]
        row["authorized"] = int(row["authorized"])
        self.check_result(1, "expected boolean D9 outcomes")

    def test_unsigned_domain_is_checked_against_bin1(self):
        binding = next(b for b in self.doc["bindings"] if b["name"] == "base")
        preimage = bytearray.fromhex(binding["preimage"])
        preimage[4] ^= 1
        binding["preimage"] = preimage.hex()
        self.check_result(1, "FAIL base: preimage prefix binds chain and genesis")


if __name__ == "__main__":
    unittest.main()
