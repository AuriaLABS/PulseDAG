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
    cid = chain_id.encode()
    seed = turboshake256(0x10, b"PulseDAG/PulseHash/v1.1/matrix" + len(cid).to_bytes(4, "little") + cid, 32)
    rng = xoshiro256pp(seed)
    while True:
        m = []
        for _ in range(64):
            row = []
            for _ in range(4):
                word = next(rng)
                row += [(word >> (4 * k)) & 0xF for k in range(16)]
            m.append(row)
        if rank_mod_p(m) == 64:
            return m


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


def _header_encoder():
    """Reuse the repository's independent v3 header encoder (no Rust code)."""
    import importlib.util
    path = Path(__file__).resolve().parent / "native_v3_kheavyhash_oracle.py"
    spec = importlib.util.spec_from_file_location("native_v3_kheavyhash_oracle", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def evaluate_header(enc, matrix, header, chain_id, target_hex):
    """Consensus-style check: shape/encoding gate, then digest <= target."""
    try:
        pre = enc.canonical_header(header, chain_id, include_nonce=False)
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
    kh = enc.kheavy_stages
    old = next(n for n in range(1 << 20)
               if int(kh(enc.canonical_header(dict(base, nonce=n), chain, False), n)["kheavyhash"], 16)
               <= int(easy, 16) and not ok(dict(base, nonce=n)))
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
        assert r["accepted"] == expect, (name, r)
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


def consensus_self_test(path):
    enc, cache, failures = _header_encoder(), {}, 0
    for case in json.loads(Path(path).read_text())["vectors"]:
        m = cache.setdefault(case["chain_id"], chain_matrix(case["chain_id"]))
        r = evaluate_header(enc, m, case["header"], case["chain_id"], case["target"])
        good = (("accept" if r["accepted"] else "reject") == case["expect"]
                and r.get("digest") == case.get("digest"))
        failures += not good
        print(f"{'PASS' if good else 'FAIL'} {case['name']}: {case['expect']} ({r['reason']})")
    return failures


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--self-test", metavar="VECTORS_JSON")
    ap.add_argument("--consensus-self-test", metavar="CONSENSUS_JSON")
    ap.add_argument("--generate-consensus", metavar="OUT_JSON")
    ap.add_argument("--chain-id")
    ap.add_argument("--pre-pow-hex")
    ap.add_argument("--nonce", type=int)
    args = ap.parse_args()
    if args.generate_consensus:
        generate_consensus(args.generate_consensus)
        return
    if args.self_test or args.consensus_self_test:
        failures = self_test(args.self_test) if args.self_test else 0
        if args.consensus_self_test:
            failures += consensus_self_test(args.consensus_self_test)
        sys.exit(1 if failures else 0)
    if args.chain_id is None or args.pre_pow_hex is None or args.nonce is None:
        ap.error("give --self-test, or --chain-id, --pre-pow-hex and --nonce")
    print(digest(chain_matrix(args.chain_id), bytes.fromhex(args.pre_pow_hex), args.nonce).hex())


if __name__ == "__main__":
    main()
