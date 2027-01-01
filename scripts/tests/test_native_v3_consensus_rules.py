"""Check the record of native v3 consensus rules without the Rust code that writes it."""
from __future__ import annotations

import hashlib
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import native_v3_header_hash_oracle as header  # noqa: E402
import native_v3_state_tree as tree  # noqa: E402

FIXTURES = ROOT / "docs/fixtures"
TITLE = "PulseDAG:consensus-rules:v3-candidate-1"
# The same digest is in crates/pulsedag-core/src/consensus_rules_v3.rs.
DIGEST = "fde375bb2c6f4342fadaf4df94b80f58246bca96e361d250fc555faf7ab45df6"


def text(path: Path) -> str:
    return path.read_bytes().decode("ascii").replace("\r\n", "\n")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse(record: str) -> dict[str, str]:
    """Strict: one encoding for one set of rules."""
    title, *lines = record.split("\n")
    if title != TITLE or lines.pop() != "":
        raise ValueError("framing")
    rules: dict[str, str] = {}
    for line in lines:
        if not re.fullmatch(r"[a-z][a-z0-9_]*=[!-~]+", line):
            raise ValueError(f"malformed line {line!r}")
        name, value = line.split("=", 1)
        if name in rules:
            raise ValueError(f"repeated {name}")
        rules[name] = value
    return rules


class ConsensusRulesRecord(unittest.TestCase):
    def setUp(self) -> None:
        self.record = text(FIXTURES / "native_v3_consensus_rules.txt")
        self.rules = parse(self.record)

    def number(self, name: str) -> int:
        value = int(self.rules[name])
        self.assertEqual(str(value), self.rules[name])
        return value

    def test_digest(self) -> None:
        self.assertEqual(sha256(self.record.encode()), DIGEST)

    def test_strict_encoding(self) -> None:
        for bad in (
            self.record[:-1], self.record + "\n", self.record + "contracts=off\n",
            self.record.replace("ghostdag_k=32", "ghostdag_k= 32"),
            self.record.replace("ghostdag_k=32", "ghostdag_k"),
            self.record.replace("candidate-1", "candidate-2"),
        ):
            self.assertNotEqual(bad, self.record)
            with self.assertRaises(ValueError):
                parse(bad)

    def test_referenced_documents(self) -> None:
        spec = text(FIXTURES / "pulsehash_v1_1_study_spec.txt")
        work = text(FIXTURES / "pulsehash_v1_1_work_profile_d8_blue.txt")
        self.assertEqual(self.rules["proof_spec_sha256"], sha256(spec.encode()))
        self.assertEqual(self.rules["work_rules_sha256"], sha256(work.encode()))
        # Two values stand in that document too.
        self.assertIn(f"at most {self.rules['retarget_window']} selected ancestors", work)
        self.assertIn(f"One sample uses {self.rules['target_interval_ns']} ns.", work)
        # So do the numbers of the retarget.
        band = self.number("retarget_deadband_bps")
        self.assertIn(f"Use 10000 in [{10_000 - band},{10_000 + band}], else", work)
        clamp = [self.rules[f"retarget_{name}"] for name in
                 ("divisor", "min_multiplier_bps", "max_multiplier_bps")]
        self.assertIn("clamp(10000+trunc((ratio-10000)/{}),{},{}).".format(*clamp), work)

    def test_monetary_commitments(self) -> None:
        source = (ROOT / "crates/pulsedag-core/src/monetary_v3.rs").read_text(encoding="utf-8")
        found = re.search(r'MONETARY_POLICY_CANONICAL_V3: &\[u8\] = br#"(.*?)"#;', source, re.S)
        policy = found[1].replace("\r\n", "\n")
        self.assertEqual(self.rules["monetary_policy_sha256"], sha256(policy.encode()))
        interval = self.number("target_interval_ns")
        # One segment, from score zero.
        cadence = b"PulseDAG:monetary-cadence:v3.0.0" + (1).to_bytes(4, "little")
        cadence += (0).to_bytes(8, "little") + interval.to_bytes(8, "little")
        self.assertEqual(self.rules["monetary_cadence_sha256"], sha256(cadence))
        seconds = int(re.search(r"^coinbase_maturity_seconds=(\d+)$", policy, re.M)[1])
        self.assertEqual(self.number("maturity_eligible_blocks") * interval, seconds * 10**9)

    def test_formats_of_the_independent_oracles(self) -> None:
        self.assertEqual(self.rules["header_domain"].encode(), header.DOMAIN)
        for name in ("key", "leaf", "node", "root"):
            expected = tree.TAG + f"{name}:v1".encode()
            self.assertEqual(self.rules[f"state_{name}_domain"].encode(), expected)
        golden = (ROOT / "scripts/pq04_d9_signature_message_golden.py").read_text(encoding="utf-8")
        self.assertIn(f'"{self.rules["signature_domain"]}"', golden)
        root = (ROOT / "scripts/pq04_witness_root_golden.py").read_text(encoding="utf-8")
        for name in ("body_root", "merkle_empty", "merkle_leaf", "merkle_node"):
            self.assertIn(f'b"{self.rules[f"{name}_domain"]}"', root)
        address = (ROOT / "scripts/wallet_hybrid_derivation_oracle.py").read_text(encoding="utf-8")
        self.assertIn(f'PQ_ADDRESS_DOMAIN = b"{self.rules["address_domain"]}"', address)
        self.assertIn(f'PQ_ADDRESS_HRP = "{self.rules["address_prefix"]}"', address)

    def test_limits_fit_together(self) -> None:
        # Each signed spend has an input, and the claim comes on top.
        checks = self.number("max_body_authorizations")
        self.assertEqual(self.number("max_body_transactions"), checks + 1)
        outputs = self.number("max_body_outputs")
        self.assertEqual(self.number("max_body_inputs_outputs"), checks + outputs)
        self.assertLessEqual(self.number("max_inputs"), checks)
        self.assertLess(self.number("max_outputs"), outputs)
        self.assertLess(self.number("max_direct_parents"), self.number("max_merge_set"))
        self.assertLess(self.number("max_merge_set"), self.number("merge_depth"))
        # Otherwise a valid block could merge one that finality refuses.
        reach = self.number("merge_depth") + self.number("max_merge_set")
        self.assertLess(reach, self.number("finality_depth"))
        # A larger number is an easier target.
        self.assertLess(self.number("min_target_bits"), self.number("proof_limit_bits"))

    def test_what_is_off_stays_off(self) -> None:
        self.assertEqual(self.rules["contracts"], "off")

    def test_local_rules_stay_out(self) -> None:
        for name in self.rules:
            self.assertNotRegex(name, "future|drift|clock|recovery")


if __name__ == "__main__":
    unittest.main()
