#!/usr/bin/env python3
"""Independent check of docs/fixtures/pq_d9_network_genesis_vectors.json (#1601).

Uses no PulseDAG code. Ed25519 comes from `cryptography` (OpenSSL) and ML-DSA-65
from `dilithium-py` (pure Python FIPS 204). Checks:

* both public keys derive from the published test seeds;
* each binding's preimage = lp(domain) || lp(chain_id) || genesis || shared body,
  with the body identical across bindings;
* D9 = u32le(32) || domain || SHA3-512(preimage) (100 bytes);
* for every (verify binding, Ed25519 source, ML-DSA source) row, each component
  verifies exactly when its source equals the verify binding, and the AND rule
  gives the recorded authorization.

Requires: pip install cryptography dilithium-py==1.5.1
"""
import hashlib
import json
import sys
from pathlib import Path

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat
from dilithium_py.ml_dsa import ML_DSA_65

DOMAIN = b"PulseDAG:tx-sig:v3:bin1:sha3-512"
DEFAULT = Path(__file__).resolve().parents[1] / "docs/fixtures/pq_d9_network_genesis_vectors.json"


def lp(b):
    return len(b).to_bytes(4, "little") + b


def main(path):
    doc = json.loads(Path(path).read_text())
    keys = doc["keys"]
    failures = 0

    def check(ok, label):
        nonlocal failures
        failures += not ok
        print(f"{'PASS' if ok else 'FAIL'} {label}")

    ed_priv = Ed25519PrivateKey.from_private_bytes(bytes.fromhex(keys["ed25519_secret"]))
    ed_pub_bytes = ed_priv.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw)
    check(ed_pub_bytes.hex() == keys["ed25519_public"], "ed25519 public key from seed")
    ml_pub, _ = ML_DSA_65.key_derive(bytes.fromhex(keys["ml_dsa_65_seed"]))
    check(ml_pub.hex() == keys["ml_dsa_65_public"], "ml-dsa-65 public key from seed (KeyGen_internal)")
    ed_pub = Ed25519PublicKey.from_public_bytes(ed_pub_bytes)

    by_name, bodies = {}, set()
    for b in doc["bindings"]:
        pre = bytes.fromhex(b["preimage"])
        dom_len = int.from_bytes(pre[:4], "little")
        prefix = pre[:4 + dom_len] + lp(b["chain_id"].encode()) + bytes.fromhex(b["genesis_hash"])
        check(pre.startswith(prefix) and len(prefix) == b["preimage_prefix_len"],
              f"{b['name']}: preimage prefix binds chain and genesis")
        check(any(x != 0 for x in bytes.fromhex(b["genesis_hash"])), f"{b['name']}: nonzero genesis")
        bodies.add(pre[len(prefix):])
        d9 = (32).to_bytes(4, "little") + DOMAIN + hashlib.sha3_512(pre).digest()
        check(len(d9) == 100 and d9.hex() == b["d9_message"], f"{b['name']}: D9 message recomputed")
        check(hashlib.sha256(pre).hexdigest() == b["txid"], f"{b['name']}: txid = SHA-256(preimage)")
        by_name[b["name"]] = (d9, bytes.fromhex(b["ed25519_signature"]), bytes.fromhex(b["ml_dsa_65_signature"]))
    check(len(bodies) == 1, "transaction body identical across bindings")
    check(len({v[0] for v in by_name.values()}) == 3, "three distinct D9 messages")

    def ed_ok(msg, sig):
        try:
            ed_pub.verify(sig, msg)
            return True
        except InvalidSignature:
            return False

    rows = doc["matrix"]
    check(len(rows) == 27, "27 matrix rows")
    for r in rows:
        msg = by_name[r["verify_under"]][0]
        ed = ed_ok(msg, by_name[r["ed25519_from"]][1])
        ml = ML_DSA_65.verify(ml_pub, msg, by_name[r["ml_dsa_65_from"]][2], ctx=b"")
        expect_ed = r["ed25519_from"] == r["verify_under"]
        expect_ml = r["ml_dsa_65_from"] == r["verify_under"]
        ok = (ed, ml, ed and ml) == (expect_ed, expect_ml, expect_ed and expect_ml) \
            == (r["ed25519_valid"], r["ml_dsa_65_valid"], r["authorized"])
        check(ok, f"under {r['verify_under']}: ed25519 from {r['ed25519_from']}, "
                  f"ml-dsa-65 from {r['ml_dsa_65_from']} -> ed={ed} ml={ml} auth={ed and ml}")
    print(f"{'PASS' if not failures else 'FAIL'} total failures={failures}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else DEFAULT))
