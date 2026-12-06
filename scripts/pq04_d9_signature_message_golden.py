# PQ-04 D9: independent re-computation of the fixed-length v3 signature message
# (Python stdlib only; does not call Rust). Layout from
# docs/PQ04_CANONICAL_V3_AUTHORIZATION.md section 2.2:
#   u32 LE len(domain) || "PulseDAG:tx-sig:v3:bin1:sha3-512" || SHA3-512(bin1 identity preimage)
# Pinned by tx_v3_bin::tests::golden_d9_signature_message.
import hashlib
import struct

u16 = lambda v: struct.pack("<H", v)
u32 = lambda v: struct.pack("<I", v)
u64 = lambda v: struct.pack("<Q", v)
lp = lambda b: u32(len(b)) + b

CHAIN = b"pulsedag-testnet-v3"
DOMAIN = b"PulseDAG:tx-sig:v3:bin1:sha3-512"


def identity_preimage(genesis, chain=CHAIN):
    # D8 golden sample: 1 input (keys 0x20/0x21), outputs 0x44:42 and 0x55:7, fee 3, nonce 9.
    k = 0x20
    head = u32(3) + u16(1) + bytes([0x11] * 32) + u32(2) + b"\x01" + bytes([k] * 32) + bytes([k + 1] * 1952)
    outs = u16(2) + b"\x01" + bytes([0x44] * 32) + u64(42) + b"\x01" + bytes([0x55] * 32) + u64(7)
    return lp(b"PulseDAG:unsigned-tx:v3:bin1") + lp(chain) + genesis + head + outs + u64(3) + u64(9)


def signature_message(preimage):
    return lp(DOMAIN) + hashlib.sha3_512(preimage).digest()


EXPECTED = {
    "TXID": "b6d3e2cebb7218a6568eeed4d5130497e77b987daf38556d2350e84345c93bdd",
    "D9_MESSAGE": (
        "2000000050756c73654441473a74782d7369673a76333a62696e313a736861332d353132"
        "fcc3693e081609171906c316e260618d44d622ae0fcc89fb6a398e362877354c"
        "56db1c08356670d8f70539e7ca55fc0fa0c79d95e39636a74bd03de878882553"
    ),
    "OTHER_GENESIS_MESSAGE_SHA256": "aab77b4cfd686969b824040aba2c9c1c419732e151317fab17229cc04540ded2",
}

preimage = identity_preimage(bytes([0xAB] * 32))
message = signature_message(preimage)
got = {
    "TXID": hashlib.sha256(preimage).hexdigest(),
    "D9_MESSAGE": message.hex(),
    "OTHER_GENESIS_MESSAGE_SHA256": hashlib.sha256(
        signature_message(identity_preimage(bytes([0xCD] * 32)))
    ).hexdigest(),
}
for name, value in got.items():
    print(name, value)
assert len(DOMAIN) == 32 and len(message) == 100
assert preimage[:4] == u32(28) and message[:4] == u32(32), "old and new prefixes must differ"
assert got == EXPECTED, "D9 golden drifted from the pinned Rust vector"
print("pq04 d9 signature-message golden: OK")
