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
