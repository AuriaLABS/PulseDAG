#!/usr/bin/env python3
"""Independent PulseHash v1.1 oracle written from docs/POW_PULSEHASH_V1_1_CANDIDATE.md.

Pure Python: its own Keccak-p[1600, 12] and TurboSHAKE256, no third-party
packages, no shared code with the Rust candidate. Used to cross-check the
pinned vectors and to generate golden vectors for review (POW-01, #1628).
Research only; not a consensus component.
"""
import argparse
import json
import sys
from pathlib import Path

MASK = (1 << 64) - 1
RC = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808A, 0x8000000080008000,
    0x000000000000808B, 0x0000000080000001, 0x8000000080008081, 0x8000000000008009,
    0x000000000000008A, 0x0000000000000088, 0x0000000080008009, 0x000000008000000A,
    0x000000008000808B, 0x800000000000008B, 0x8000000000008089, 0x8000000000008003,
    0x8000000000008002, 0x8000000000000080, 0x000000000000800A, 0x800000008000000A,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
]
# Rotation offsets r[x][y] for lane index x + 5*y.
ROT = [[0, 36, 3, 41, 18], [1, 44, 10, 45, 2], [62, 6, 43, 15, 61],
       [28, 55, 25, 21, 56], [27, 20, 39, 8, 14]]
RATE = 136
MAX_MATRIX_ATTEMPTS = 16


def study_id(label):
    """Intersection of the candidate, v3 signing and checkpoint alphabets."""
    if (not isinstance(label, str) or not 1 <= len(label) <= 64
            or not label.isascii() or not all(c.isalnum() or c in "-_.:" for c in label)):
        raise ValueError("invalid study identifier")
    return label.encode("ascii")


def rol(v, n):
    n %= 64
    return ((v << n) | (v >> (64 - n))) & MASK if n else v


def keccak_p1600(a, rounds):
    """Keccak-p[1600, rounds]: the last `rounds` rounds of Keccak-f[1600]."""
    for rc in RC[24 - rounds:]:
        c = [a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20] for x in range(5)]
        d = [c[(x - 1) % 5] ^ rol(c[(x + 1) % 5], 1) for x in range(5)]
        a = [a[i] ^ d[i % 5] for i in range(25)]
        b = [0] * 25
        for x in range(5):
            for y in range(5):
                b[y + 5 * ((2 * x + 3 * y) % 5)] = rol(a[x + 5 * y], ROT[x][y])
        a = [b[i] ^ (~b[(i % 5 + 1) % 5 + 5 * (i // 5)] & b[(i % 5 + 2) % 5 + 5 * (i // 5)])
             for i in range(25)]
        a[0] ^= rc
    return a


def turboshake256(domain, message, out_len):
    """TurboSHAKE256 (RFC 9861): rate 136 bytes, 12 rounds, domain byte D."""
    assert 0x01 <= domain <= 0x7F
    padded = bytearray(message) + bytes([domain])
    padded += bytes((-len(padded)) % RATE)
    padded[-1] ^= 0x80
    state = [0] * 25
    for off in range(0, len(padded), RATE):
        block = padded[off:off + RATE]
        for i in range(RATE // 8):
            state[i] ^= int.from_bytes(block[8 * i:8 * i + 8], "little")
        state = keccak_p1600(state, 12)
    out = bytearray()
    while True:
        out += b"".join(state[i].to_bytes(8, "little") for i in range(RATE // 8))
        if len(out) >= out_len:
            return bytes(out[:out_len])
        state = keccak_p1600(state, 12)


def xoshiro256pp(seed):
    s = [int.from_bytes(seed[8 * i:8 * i + 8], "little") for i in range(4)]
    if s == [0, 0, 0, 0]:
        s[0] = 1
    while True:
        result = (rol((s[0] + s[3]) & MASK, 23) + s[0]) & MASK
        t = (s[1] << 17) & MASK
        s[2] ^= s[0]
        s[3] ^= s[1]
        s[1] ^= s[2]
        s[0] ^= s[3]
        s[2] ^= t
        s[3] = rol(s[3], 45)
        yield result


def rank_mod_p(m, p=65521):
    m = [row[:] for row in m]
    n, rank = len(m), 0
    for col in range(n):
        pivot = next((r for r in range(rank, n) if m[r][col] % p), None)
        if pivot is None:
            continue
        m[rank], m[pivot] = m[pivot], m[rank]
        inv = pow(m[rank][col], p - 2, p)
        m[rank] = [v * inv % p for v in m[rank]]
        for r in range(n):
            if r != rank and m[r][col]:
                f = m[r][col]
                m[r] = [(a - f * b) % p for a, b in zip(m[r], m[rank])]
        rank += 1
    return rank


def chain_matrix(chain_id):
    cid = study_id(chain_id)
    seed = turboshake256(0x10, b"PulseDAG/PulseHash/v1.1/matrix" + len(cid).to_bytes(4, "little") + cid, 32)
    rng = xoshiro256pp(seed)
    for _attempt in range(MAX_MATRIX_ATTEMPTS):
        m = []
        for _ in range(64):
            row = []
            for _ in range(4):
                word = next(rng)
                row += [(word >> (4 * k)) & 0xF for k in range(16)]
            m.append(row)
        if rank_mod_p(m) == 64:
            return m
    raise ValueError("no full-rank matrix within the study bound")


def digest(matrix, pre_pow_bytes, nonce):
    p = turboshake256(0x11, pre_pow_bytes, 32)
    s = turboshake256(0x12, p + nonce.to_bytes(8, "little"), 32)
    v = [n for byte in s for n in (byte >> 4, byte & 0xF)]
    w = [sum(a * b for a, b in zip(row, v)) >> 10 for row in matrix]
    x = bytes(((w[2 * k] << 4) | w[2 * k + 1]) ^ s[k] for k in range(32))
    return turboshake256(0x13, x, 32)


def meets_target(digest_bytes, target_bytes):
    """Digest and target compared as 256-bit big-endian integers."""
    return int.from_bytes(digest_bytes, "big") <= int.from_bytes(target_bytes, "big")


def self_test(path):
    data = json.loads(Path(path).read_text())
    cache, failures = {}, 0
    for case in data["vectors"]:
        m = cache.setdefault(case["chain_id"], chain_matrix(case["chain_id"]))
        got = digest(m, bytes.fromhex(case["pre_pow_hex"]), int(case["nonce"])).hex()
        ok = got == case["digest"]
        failures += not ok
        print(f"{'PASS' if ok else 'FAIL'} {case['name']}: {got}")
    # Known-answer check of the TurboSHAKE256 core against RFC 9861 (M = empty, D = 0x1F).
    rfc = turboshake256(0x1F, b"", 64).hex()
    rfc_ok = rfc == ("367a329dafea871c7802ec67f905ae13c57695dc2c6663c61035f59a18f8e7db"
              "11edc0e12e91ea60eb6b32df06dd7f002fbafabb6e13ec1cc20d995547600db0")
    failures += not rfc_ok
    print(f"{'PASS' if rfc_ok else 'FAIL'} rfc9861 TurboSHAKE256(M=empty, D=0x1F)")
    return failures


POW_LIMIT_BITS = 0x207FFFFF   # CONSENSUS_POW_LIMIT_BITS
MIN_TARGET_BITS = 0x01010000  # CONSENSUS_MIN_TARGET_BITS


def target_from_bits(bits):
    """Compact bits -> 256-bit target, mirroring the node's target_from_bits."""
    if bits >> 24 == 0:  # legacy difficulty path
        legacy = MASK // max(bits, 1)
        return legacy.to_bytes(8, "big") + b"\xff" * 24
    exponent, mantissa = bits >> 24, bits & 0x7FFFFF
    if mantissa == 0:
        return bytes(32)
    if exponent <= 3:
        return (mantissa >> (8 * (3 - exponent))).to_bytes(32, "big")
    start = max(32 - exponent, 0)
    out = bytearray(32)
    out[start:start + 3] = mantissa.to_bytes(3, "big")
    return bytes(out)


def bits_from_target(target):
    """256-bit target -> canonical compact bits."""
    first = next((i for i, b in enumerate(target) if b), None)
    if first is None:
        return 0
    exponent = 32 - first
    rest = target[first:first + 3] + bytes(3)
    if target[first] > 0x7F:
        exponent += 1
        mantissa = (rest[0] << 8) | rest[1]
    else:
        mantissa = (rest[0] << 16) | (rest[1] << 8) | rest[2]
    return (exponent << 24) | (mantissa & 0x7FFFFF)


def bits_valid(bits):
    """Canonical encoding and within [min target, pow limit]."""
    t = target_from_bits(bits)
    return (bits == bits_from_target(t)
            and target_from_bits(MIN_TARGET_BITS) <= t <= target_from_bits(POW_LIMIT_BITS))


def _header_encoder():
    """Reuse the repository's independent v3 header encoder (no Rust code)."""
    import importlib.util
    path = Path(__file__).resolve().parent / "native_v3_header_hash_oracle.py"
    spec = importlib.util.spec_from_file_location("native_v3_header_hash_oracle", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def evaluate_header(enc, matrix, header, chain_id, target_hex):
    """Consensus-style check: shape/encoding gate, then digest <= target."""
    try:
        study_id(chain_id)
        pre = enc.canonical_material(header, chain_id, include_nonce=False)
    except ValueError as exc:
        return {"accepted": False, "reason": f"header rejected: {exc}"}
    d = digest(matrix, pre, header["nonce"])
    ok = meets_target(d, bytes.fromhex(target_hex))
    return {"accepted": ok, "reason": "work meets target" if ok else "work above target",
            "pre_pow_hex": pre.hex(), "digest": d.hex()}


def generate_consensus(out_path):
    """Deterministic consensus-level vectors for POW-01 review."""
    enc = _header_encoder()
    chain, other = "pulsedag-testnet-v3", "pulsedag-other-v3"
    m, m_other = chain_matrix(chain), chain_matrix(other)
    easy = "00" + "ff" * 31  # 1 in 256 nonces qualify
    base = dict(version=3, parents=["1" * 64, "4" * 64], timestamp_ns=1800000000000000000,
                difficulty=0x207FFFFF, nonce=0, merkle_root="2" * 64, state_root="3" * 64,
                blue_score=12, height=5)

    def ok(h, c=chain, mm=m, t=easy):
        return evaluate_header(enc, mm, h, c, t)["accepted"]

    nonce = next(n for n in range(1 << 20) if ok(dict(base, nonce=n))
                 and not ok(dict(base, nonce=n + 1))
                 and not ok(dict(base, nonce=n, merkle_root="5" * 64))
                 and not ok(dict(base, nonce=n, timestamp_ns=base["timestamp_ns"] + 1))
                 and not ok(dict(base, nonce=n), other, m_other))
    valid = dict(base, nonce=nonce)
    d = int(evaluate_header(enc, m, valid, chain, easy)["digest"], 16)
    exact, below = f"{d:064x}", f"{d - 1:064x}"
    # Frozen cross-algorithm rejection vector. Its old-proof provenance is
    # rechecked in the historical oracle job. PulseHash never loads that engine.
    old = 52
    cases = [
        ("valid-work", valid, chain, easy, True),
        ("target-boundary-equal", valid, chain, exact, True),
        ("target-boundary-minus-one", valid, chain, below, False),
        ("mutated-nonce", dict(valid, nonce=nonce + 1), chain, easy, False),
        ("mutated-merkle-root", dict(valid, merkle_root="5" * 64), chain, easy, False),
        ("mutated-timestamp", dict(valid, timestamp_ns=valid["timestamp_ns"] + 1), chain, easy, False),
        ("parent-order-swapped", dict(valid, parents=list(reversed(valid["parents"]))), chain, easy, False),
        ("other-chain", valid, other, easy, False),
        ("old-kheavyhash-work", dict(base, nonce=old), chain, easy, False),
    ]
    out = []
    for name, header, cid, target, expect in cases:
        mm = m if cid == chain else m_other
        r = evaluate_header(enc, mm, header, cid, target)
        if r["accepted"] != expect:
            raise ValueError(f"unexpected validation for {name}: {r}")
        out.append(dict(name=name, chain_id=cid, header=header, target=target,
                        expect="accept" if expect else "reject", **r))
    doc = dict(algorithm="pulsehash-v1.1",
               kind="consensus vectors: header encoding + PulseHash digest + big-endian target comparison",
               generator="scripts/pulsehash_v1_1_oracle.py --generate-consensus",
               note=("pre_pow is the canonical v3 header without nonce (repository Python encoder); "
                     "old-kheavyhash-work meets the target under native KHeavyHash but not PulseHash"),
               vectors=out)
    Path(out_path).write_text(json.dumps(doc, indent=2) + "\n")
    print(f"wrote {len(out)} consensus vectors to {out_path}")


def generate_bits(out_path):
    """Header difficulty bits -> target -> validation vectors, plus chain identity."""
    import hashlib
    enc = _header_encoder()
    chain, other = "pulsedag-testnet-v3", "pulsedag-other-v3"
    m, m_other = chain_matrix(chain), chain_matrix(other)
    base = dict(version=3, parents=["1" * 64, "4" * 64], timestamp_ns=1800000000000000000,
                difficulty=POW_LIMIT_BITS, nonce=0, merkle_root="2" * 64, state_root="3" * 64,
                blue_score=12, height=5)

    def evaluate(header, cid, mm):
        bits = header["difficulty"]
        target = target_from_bits(bits)
        row = {"bits_valid": bits_valid(bits), "target": target.hex()}
        if not row["bits_valid"]:
            return dict(row, accepted=False, reason="noncanonical or out-of-bounds compact bits")
        pre = enc.canonical_material(header, cid, include_nonce=False)
        d = digest(mm, pre, header["nonce"])
        ok = meets_target(d, target)
        return dict(row, accepted=ok, reason="work meets target" if ok else "work above target",
                    pre_pow_hex=pre.hex(), digest=d.hex())

    def first(pred, start=0):
        return next(n for n in range(start, start + (1 << 20)) if pred(n))

    hard = 0x1F7FFFFF  # ~1 in 512 nonces
    ok_limit = lambda n, b=POW_LIMIT_BITS: evaluate(dict(base, difficulty=b, nonce=n), chain, m)["accepted"]
    n_limit = first(lambda n: ok_limit(n) and not ok_limit(n + 1))
    n_hard = first(lambda n: ok_limit(n, hard))
    n_easy_only = first(lambda n: ok_limit(n) and not ok_limit(n, hard))
    n_both = first(lambda n: ok_limit(n) and evaluate(dict(base, nonce=n), other, m_other)["accepted"])

    cases = [
        ("pow-limit-valid-work", dict(base, nonce=n_limit), chain, True),
        ("pow-limit-insufficient-work", dict(base, nonce=n_limit + 1), chain, False),
        ("harder-bits-valid-work", dict(base, difficulty=hard, nonce=n_hard), chain, True),
        ("harder-bits-insufficient-work", dict(base, difficulty=hard, nonce=n_easy_only), chain, False),
        ("noncanonical-mantissa-sign-bit", dict(base, difficulty=0x20800000, nonce=n_limit), chain, False),
        ("noncanonical-exponent-alias", dict(base, difficulty=0x217FFFFF, nonce=n_limit), chain, False),
        ("exponent-33-aliased-target", dict(base, difficulty=0x2100FFFF, nonce=n_limit), chain, False),
        ("legacy-difficulty-path", dict(base, difficulty=0x00000001, nonce=n_limit), chain, False),
        ("zero-target", dict(base, difficulty=0x01000000, nonce=n_limit), chain, False),
    ]
    out = []
    for name, header, cid, expect in cases:
        r = evaluate(header, cid, m)
        if r["accepted"] != expect:
            raise ValueError(f"unexpected validation for {name}: {r}")
        out.append(dict(name=name, chain_id=cid, header=header,
                        expect="accept" if expect else "reject", **r))
    both = dict(base, nonce=n_both)
    identity = {
        "name": "cross-chain-work-is-probabilistic-identity-is-ancestry",
        "header": both,
        "chains": {},
        "note": ("PoW binds the chain only probabilistically: this work meets the pow-limit target on "
                 "both chains. Deterministic cross-network rejection comes from ancestry: the v3 block "
                 "hash is chain-bound, so parents and genesis never resolve on another chain."),
    }
    for cid, mm in ((chain, m), (other, m_other)):
        r = evaluate(both, cid, mm)
        if not r["accepted"]:
            raise ValueError(f"expected shared work on {cid}")
        identity["chains"][cid] = {
            "digest": r["digest"],
            "accepted": True,
            "block_hash_v3": hashlib.sha256(enc.canonical_material(both, cid, include_nonce=True)).hexdigest(),
        }
    a, b = (identity["chains"][c]["block_hash_v3"] for c in (chain, other))
    if a == b:
        raise ValueError("two chains produced the same block identity")
    doc = dict(algorithm="pulsehash-v1.1",
               kind="consensus vectors: header difficulty bits -> target -> PulseHash validation",
               generator="scripts/pulsehash_v1_1_oracle.py --generate-bits",
               rules={"pow_limit_bits": f"{POW_LIMIT_BITS:#010x}", "min_target_bits": f"{MIN_TARGET_BITS:#010x}",
                      "bits_valid": "bits == bits_from_target(target_from_bits(bits)) and min <= target <= limit",
                      "note": ("With 3-byte mantissas no canonical encoding exceeds the pow limit, and the only "
                               "canonical-looking target below the minimum is zero; both bounds are therefore "
                               "reached through canonicality (exponent >= 33 aliases, zero mantissa).")},
               vectors=out, identity=identity)
    Path(out_path).write_text(json.dumps(doc, indent=2) + "\n")
    print(f"wrote {len(out)} bits vectors and 1 identity vector to {out_path}")


def bits_self_test(path):
    import hashlib
    enc, failures = _header_encoder(), 0
    doc = json.loads(Path(path).read_text())
    cache = {}
    for case in doc["vectors"]:
        h, cid = case["header"], case["chain_id"]
        bits = h["difficulty"]
        target = target_from_bits(bits)
        good = target.hex() == case["target"] and bits_valid(bits) == case["bits_valid"]
        if case["bits_valid"]:
            mm = cache.setdefault(cid, chain_matrix(cid))
            d = digest(mm, enc.canonical_material(h, cid, include_nonce=False), h["nonce"])
            good &= d.hex() == case["digest"] and meets_target(d, target) == (case["expect"] == "accept")
        else:
            good &= case["expect"] == "reject"
        failures += not good
        print(f"{'PASS' if good else 'FAIL'} {case['name']}: {case['expect']} ({case['reason']})")
    ident = doc["identity"]
    for cid, row in ident["chains"].items():
        mm = cache.setdefault(cid, chain_matrix(cid))
        d = digest(mm, enc.canonical_material(ident["header"], cid, include_nonce=False), ident["header"]["nonce"])
        bh = hashlib.sha256(enc.canonical_material(ident["header"], cid, include_nonce=True)).hexdigest()
        good = d.hex() == row["digest"] and meets_target(d, target_from_bits(ident["header"]["difficulty"])) \
            and bh == row["block_hash_v3"]
        failures += not good
        print(f"{'PASS' if good else 'FAIL'} identity on {cid}: work accepted, block hash {bh[:16]}...")
    return failures


def consensus_self_test(path):
    enc, cache, failures = _header_encoder(), {}, 0
    for case in json.loads(Path(path).read_text())["vectors"]:
        m = cache.setdefault(case["chain_id"], chain_matrix(case["chain_id"]))
        r = evaluate_header(enc, m, case["header"], case["chain_id"], case["target"])
        good = (("accept" if r["accepted"] else "reject") == case["expect"]
                and r.get("pre_pow_hex") == case.get("pre_pow_hex")
                and r.get("digest") == case.get("digest"))
        failures += not good
        print(f"{'PASS' if good else 'FAIL'} {case['name']}: {case['expect']} ({r['reason']})")
    return failures


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--self-test", metavar="VECTORS_JSON")
    ap.add_argument("--consensus-self-test", metavar="CONSENSUS_JSON")
    ap.add_argument("--generate-consensus", metavar="OUT_JSON")
    ap.add_argument("--bits-self-test", metavar="BITS_JSON")
    ap.add_argument("--generate-bits", metavar="OUT_JSON")
    ap.add_argument("--chain-id")
    ap.add_argument("--pre-pow-hex")
    ap.add_argument("--nonce", type=int)
    args = ap.parse_args()
    if args.generate_bits:
        generate_bits(args.generate_bits)
        return
    if args.generate_consensus:
        generate_consensus(args.generate_consensus)
        return
    if args.self_test or args.consensus_self_test or args.bits_self_test:
        failures = self_test(args.self_test) if args.self_test else 0
        if args.consensus_self_test:
            failures += consensus_self_test(args.consensus_self_test)
        if args.bits_self_test:
            failures += bits_self_test(args.bits_self_test)
        sys.exit(1 if failures else 0)
    if args.chain_id is None or args.pre_pow_hex is None or args.nonce is None:
        ap.error("give --self-test, or --chain-id, --pre-pow-hex and --nonce")
    print(digest(chain_matrix(args.chain_id), bytes.fromhex(args.pre_pow_hex), args.nonce).hex())


if __name__ == "__main__":
    main()
