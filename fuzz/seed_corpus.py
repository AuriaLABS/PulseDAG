"""Generate deterministic structural seeds; no real keys or signed transactions."""
import json
import struct
from pathlib import Path

ROOT = Path(__file__).resolve().parent / "corpus"


def put(target, name, data):
    path = ROOT / target / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def wire(value):
    return json.dumps(value, separators=(",", ":")).encode()


record = b"\x11" * 32 + struct.pack("<I", 0) + b"\x01" + bytes(32 + 1952 + 64 + 3309)
output = b"\x01" + b"\x22" * 32 + struct.pack("<Q", 1)
valid = struct.pack("<IH", 3, 1) + record + struct.pack("<H", 1) + output + struct.pack("<QQ", 1, 0)
assert len(record) == 5394 and len(valid) == 5459
for name, data in [("structural", valid), ("truncated", valid[:-1]), ("trailing", valid + b"\x00")]:
    put("tx_v3_bin", name, data)
put("tx_v3_bin", "unknown-suite", valid[:42] + b"\xff" + valid[43:])

chain = "pulsedag-testnet-v3"
block_hash = "a" * 64
request_id = f"getblock:peerA:{block_hash}:42:1"
request = dict(version=1, chain_id=chain, request_id=request_id,
               requesting_peer_id="peerA", requested_peer_id="peerB", block_hash=block_hash)
reply = dict(version=1, chain_id=chain, request_id=request_id,
             responding_peer_id="peerB", block_hash=block_hash, block=None)
put("direct_getblock", "request", wire(request))
put("direct_getblock", "missing", wire(reply))
put("direct_getblock", "foreign", wire(dict(request, chain_id="foreign")))
put("p2p_message", "getblock", wire(dict(type="GetBlock", chain_id=chain, hash=block_hash)))
put("p2p_message", "unknown", wire(dict(type="Unknown", chain_id=chain)))
put("p2p_message", "truncated", b'{"type":')

# Native v3 header JSON (header_v3): genesis, one and two parents, invalid genesis-with-parent.
def header(parents, height):
    return wire(dict(version=3, parents=parents, timestamp_ns=1800000000000000000,
                     difficulty=0x207FFFFF, nonce=14, merkle_root="2" * 64, state_root="3" * 64,
                     blue_score=12, height=height))
put("header_v3", "one-parent", header(["1" * 64], 5))
put("header_v3", "two-parents", header(["1" * 64, "4" * 64], 5))
put("header_v3", "genesis", header([], 0))
put("header_v3", "genesis-with-parent", header(["1" * 64], 0))

# Carrier decoders (p2p_carriers): compact relay announce/probe on a legacy Tips message.
# The announce header uses easy legacy difficulty so PoW validation is reached.
announce = {'chain_id': 'pulsedag-testnet-v3', 'inventory': None, 'pulsedag_compact_relay_v1': {'chain_id': 'pulsedag-testnet-v3', 'target_peer_id': 'peerB', 'wire': {'compact_relay_type': 'announce', 'payload': {'block_hash': 'd2eb66d8b0f7136f368d712852c2de454fd896e3300c091a86b537e85311f612', 'header': {'blue_score': 2, 'difficulty': 1, 'height': 2, 'merkle_root': 'ec6d54d645daed39e2e6c7160f6172c59c11100f89ae1880a575fa9ed13be813', 'nonce': 1, 'parents': ['parent-a'], 'state_root': 'state', 'timestamp': 1, 'version': 1}, 'txids': ['coinbase', 'tx-a', 'tx-b'], 'version': 1}}}, 'tips': ['tip'], 'type': 'Tips'}
tips = dict(type="Tips", chain_id=chain, tips=["tip"], inventory=None)
probe = dict(tips, pulsedag_compact_relay_v1=dict(chain_id=chain, target_peer_id="peerB",
                                                  wire=dict(compact_relay_type="capability_probe")))
put("p2p_carriers", "announce", wire(announce))
put("p2p_carriers", "probe", wire(probe))
put("p2p_carriers", "legacy-tips", wire(tips))
put("p2p_carriers", "foreign-carrier", wire(dict(probe, pulsedag_compact_relay_v1=dict(probe["pulsedag_compact_relay_v1"], chain_id="foreign"))))

# Stateful sessions (p2p_sessions): 4-byte steps [op, peer|flags, menu pick, patch count].
# Compact capabilities then probe from peerA, fast-sync capabilities, a gated route, disconnect.
put("p2p_sessions", "handshake-then-disconnect",
    bytes([0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 8, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]))
put("p2p_sessions", "foreign-chain-and-unauthenticated",
    bytes([0, 1, 2, 0, 0, 4, 0, 0, 1, 1, 3, 0, 1, 1, 2, 0]))
# GetBlock candidate: the harness builds a valid candidate; empty input checks it unmodified,
# a short patch list starts mutation from it.
put("getblock_candidate", "unmodified-valid", b"")
put("getblock_candidate", "one-byte-patch", bytes([16, 0, 2, 0x30]))

# p2p_sessions ops: 0 compact inbound, 1 fast inbound, 2 disconnect, 3 register in-flight, 4 abandon.
# Handshake peerA, register 70 genuine reconstruction states (quota is 64), abandon two,
# register again, then disconnect: exercises quota, abandon accounting and disconnect cleanup.
quota = [0, 0, 0, 0] + [b for i in range(70) for b in (3, 0, i, 0)] + [4, 0, 1, 0, 4, 0, 2, 0, 3, 0, 65, 0, 2, 0, 0, 0]
put("p2p_sessions", "in-flight-quota-abandon-disconnect", bytes(quota))
# Two peers with in-flight state; peerC is never authorized, so its registrations must fail.
put("p2p_sessions", "two-peers-one-unauthorized",
    bytes([0, 0, 0, 0, 3, 0, 5, 0, 3, 1, 6, 0, 0, 1, 0, 0, 3, 1, 7, 0, 2, 1, 0, 0, 3, 0, 72, 0]))

# p2p_dispatch steps: [mode, peers, len_lo, len_hi, payload]; mode 0 raw bytes, 1 seed message
# (payload[0] picks it, then (offset, byte) patches), 2 seed message bound to another chain.
# peers: bits 0-1 source, bits 2-3 transport (0 peerA, 1 peerB, 2 peerC, 3 none).
def dispatch_step(mode, peers, payload):
    return bytes([mode, peers, len(payload) & 0xFF, len(payload) >> 8]) + payload


SEED_KINDS = 14  # fuzz_dispatch::seed_messages
put("p2p_dispatch", "every-seed-same-peer",
    b"".join(dispatch_step(1, 0, bytes([i])) for i in range(SEED_KINDS)))
put("p2p_dispatch", "every-seed-forwarded",
    b"".join(dispatch_step(1, 1 | (2 << 2), bytes([i])) for i in range(SEED_KINDS)))
put("p2p_dispatch", "every-seed-foreign-chain",
    b"".join(dispatch_step(2, 0, bytes([i])) for i in range(SEED_KINDS)))
put("p2p_dispatch", "patched-seeds",
    b"".join(dispatch_step(1, i & 15, bytes([i, 3 * i, 0x22, 200, 0x7B])) for i in range(SEED_KINDS)))
put("p2p_dispatch", "raw-json-and-junk",
    dispatch_step(0, 0, wire({"type": "InvBlock", "chain_id": "pulsedag-fuzz-dispatch",
                              "hashes": ["ab" * 32]}))
    + dispatch_step(0, 3 << 2, wire({"type": "GetTips", "chain_id": "pulsedag-fuzz-dispatch",
                                     "inventory": None}))
    + dispatch_step(0, 1, b"{\"type\":\"InvBlock\"")
    + dispatch_step(0, 2, bytes(range(256))))
