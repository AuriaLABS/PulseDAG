"""Offline cross-check of the pinned ML-DSA-65 public vectors with OpenSSL 3.5+."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

VECTORS = Path(__file__).resolve().parents[1] / "crates/pulsedag-crypto/tests/vectors"
# DER SubjectPublicKeyInfo, id-ml-dsa-65, absent parameters, 1,952 public bytes.
SPKI = bytes.fromhex("308207b2300b0609608648016503040312038207a100")
ACVP = "c719d09ba78c58c8a2083f0967c23fafb2e088bc"
WYCHEPROOF = "c0cfeee0654850a5f407628a00381e6e685227cd"


def load(name, revision, digest):
    data = (VECTORS / name).read_bytes().replace(b"\r\n", b"\n")
    doc = json.loads(data)
    if doc["source"]["commit"] != revision or hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"{name} provenance or bytes differ")
    return doc


def keygen():
    vectors = load("ml_dsa_65_keygen.json", ACVP,
                   "d893d6ca7b6ec4cbdb84706659cb161710f3051ed82b9cab81b57e1f50778195")
    if len(vectors["cases"]) != 25:
        raise ValueError("unexpected key generation count")
    for case in vectors["cases"]:
        # Published test seeds only. Keep the generated test key off disk.
        private = subprocess.check_output([
            "openssl", "genpkey", "-algorithm", "ML-DSA-65", "-outform", "DER",
            "-pkeyopt", "hexseed:" + case["seed"],
        ])
        public = subprocess.check_output([
            "openssl", "pkey", "-inform", "DER", "-pubout", "-outform", "DER",
        ], input=private)
        if public != SPKI + bytes.fromhex(case["pk"]):
            raise ValueError(f"ACVP public key mismatch at {case['tcId']}")
    print("PASS ACVP 25 public keys")


def cases():
    acvp = load("ml_dsa_65_sigver_external_pure.json", ACVP,
                "a0997ebc4e662eec6eea1d16ea3c3ea696785ddf4efbc1c5c4e4eec5b062be51")
    for t in acvp["cases"]:
        yield "ACVP", t["tcId"], t["testPassed"], t["pk"], t["message"], t["context"], t["signature"]
    wy = load("wycheproof_ml_dsa_65_verify.json", WYCHEPROOF,
              "8cb8ec16c9478ec0046bb3b57b94323dc408836c9b7af261c836ea4100a747f8")
    for group in wy["groups"]:
        for t in group["tests"]:
            expected = {"valid": True, "invalid": False}[t["result"]]
            yield "Wycheproof", t["tcId"], expected, group["pk"], t["msg"], t["ctx"], t["sig"]


def verify(folder, pk, msg, ctx, sig):
    key, message, signature = [folder / name for name in ("public.der", "message", "signature")]
    key.write_bytes(SPKI + pk)
    # pkeyutl can fail allocating a zero-byte oneshot buffer. For the
    # empty-message vectors supply the pure FIPS 204 encoding exactly once.
    message.write_bytes(msg if msg else bytes([0, len(ctx)]) + ctx)
    signature.write_bytes(sig)
    cmd = ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
           "-inkey", str(key), "-in", str(message), "-sigfile", str(signature)]
    if not msg:
        cmd.extend(["-pkeyopt", "message-encoding:0"])
    elif ctx:
        cmd.extend(["-pkeyopt", "hexcontext-string:" + ctx.hex()])
    result = subprocess.run(cmd, capture_output=True, check=False)
    if result.returncode == 0:
        return True
    # A missing provider or unsupported parameter must never pass a negative test.
    if result.returncode == 1 and result.stdout.strip() == b"Signature Verification Failure":
        return False
    raise RuntimeError(result.stderr.decode(errors="replace"))


def main():
    print(subprocess.check_output(["openssl", "version"], text=True).strip())
    keygen()
    counts = {"ACVP": [0, 0, 0], "Wycheproof": [0, 0, 0]}
    with tempfile.TemporaryDirectory() as tmp:
        for suite, tcid, expected, *fields in cases():
            pk, msg, ctx, sig = map(bytes.fromhex, fields)
            if len(pk) != 1952 or len(sig) != 3309 or len(ctx) > 255:
                accepted, category = False, 2
            else:
                accepted = verify(Path(tmp), pk, msg, ctx, sig)
                category = 0 if accepted else 1
            if accepted is not expected:
                raise ValueError(f"{suite} tcId {tcid} differs")
            counts[suite][category] += 1
    if counts != {"ACVP": [3, 12, 0], "Wycheproof": [79, 119, 12]}:
        raise ValueError(f"unexpected vector totals {counts}")
    for suite, (ok, rejected, size) in counts.items():
        print(f"PASS {suite} valid={ok} crypto_reject={rejected} length_reject={size}")


if __name__ == "__main__":
    main()
