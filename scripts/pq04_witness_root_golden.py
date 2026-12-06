# PQ-04 §2.1 item 4: independent witness-root re-computation (stdlib only), from the framing in
# block_envelope_v3 / types.rs and the D8 + §2.1 record layouts. Does not call Rust.
# Pinned by block_envelope_v3::tests::hybrid_witness_root_matches_independent_golden.
import hashlib, struct
u16 = lambda v: struct.pack("<H", v); u32 = lambda v: struct.pack("<I", v); u64 = lambda v: struct.pack("<Q", v)
lp = lambda b: u32(len(b)) + b
H = lambda b: hashlib.sha256(b).digest()
CHAIN, GEN = b"pulsedag-testnet-v3", bytes([0xab] * 32)
binding = lambda dom, gen=GEN: lp(dom) + lp(CHAIN) + gen

def spend(nonce, gen=GEN):
    k = 0x20
    txid_prev, index = bytes([0x11] * 32), 2
    edpk, mlpk, edsig, mlsig = bytes([k]*32), bytes([k+1]*1952), bytes([k+2]*64), bytes([k+3]*3309)
    outs = u16(2) + b"\x01" + bytes([0x44]*32) + u64(42) + b"\x01" + bytes([0x55]*32) + u64(7)
    tail = outs + u64(3) + u64(nonce)
    head = u32(3) + u16(1) + txid_prev + u32(index) + b"\x01" + edpk + mlpk
    wire = head + edsig + mlsig + tail
    txid = H(binding(b"PulseDAG:unsigned-tx:v3:bin1", gen) + head + tail).hex()
    wtxid = H(binding(b"PulseDAG:tx:v3:bin1", gen) + wire).hex()
    return txid, wtxid

def reward(nonce, gen=GEN):
    record = u32(3) + u16(0) + u16(1) + b"\x01" + bytes([0x44]*32) + u64(0) + u64(0) + u64(nonce)
    assert len(record) == 65
    rid = H(binding(b"PulseDAG:reward-claim:v3:bin1", gen) + record).hex()
    return rid, rid

def merkle(ids):
    if not ids:
        return H(b"PulseDAG:merkle-empty:v1").hex()
    level = [H(b"PulseDAG:merkle-leaf:v1" + bytes.fromhex(i)) for i in ids]
    while len(level) > 1:
        level = [H(b"PulseDAG:merkle-node:v1" + level[j] + (level[j+1] if j+1 < len(level) else level[j]))
                 for j in range(0, len(level), 2)]
    return level[0].hex()

def root(witness_ids):
    inner = merkle(witness_ids)
    if not witness_ids:
        return inner
    return H(b"PulseDAG:UNAPPROVED:native-hybrid-witness-root:v1" + u64(len(witness_ids)) + inner.encode()).hex()

EXPECTED = {
    "SPEND_TXID": "b6d3e2cebb7218a6568eeed4d5130497e77b987daf38556d2350e84345c93bdd",
    "SPEND_WTXID": "c2ae95db157ca90071b799015440d7b72c7acb8373d70fb37556b4c303692513",
    "SPEND2_WTXID": "13cac2407477b6a0a0aa59a97c0cb31c5ee4380cd7251f56c84d5c0642e1d6e2",
    "REWARD_ID": "f2d255b44d14c93e10aa0cb56a610b95c43601c6656acb16bbb7beb37627e07a",
    "ROOT_EMPTY": "45ccf13a3c2275dfd95531e5b4d72eb064cb75c0d25d7cdb98330281ebdaeb14",
    "ROOT_SPEND": "19b8a5bdbcc0e7f43acab9324a6172fc19dbaee8766a447dbfd102fd3cde858a",
    "ROOT_REWARD_SPEND": "89bb2dabad5fe2994eef477a6a7443bd2e277b68c699db339574304ff8d5b805",
    "ROOT_REWARD_SPEND_SPEND2": "0304f5386daf1578877e7cddef2346ca13e664ea8266131761345d10ff921860",
    "ROOT_REWARD_SPEND_OTHER_GENESIS": "d3b2c0d2b7204365042b40af2835e4e0321c5ea8f85c642a75825c5530aaf768",
    "ROOT_REWARD_SPEND2_SPEND": "2197b6aa450d60b53e8c196ec1c5ffa66275bde171b592251853e39040816098",
    "ROOT_DUPLICATED_LAST_COUNT4": "fdeb3fc06b92e3e9faa286dbc042c57d2af5c9d8da69451fddfb8264b7e81b03",
}
got = {}
r = reward(9); s = spend(9); s2 = spend(10)
got["SPEND_TXID"] = s[0]
got["SPEND_WTXID"] = s[1]
got["SPEND2_WTXID"] = s2[1]
got["REWARD_ID"] = r[0]
got["ROOT_EMPTY"] = root([])
got["ROOT_SPEND"] = root([s[1]])
got["ROOT_REWARD_SPEND"] = root([r[1], s[1]])
got["ROOT_REWARD_SPEND_SPEND2"] = root([r[1], s[1], s2[1]])
rr, ss = reward(9, bytes([0xcd]*32)), spend(9, bytes([0xcd]*32))
got["ROOT_REWARD_SPEND_OTHER_GENESIS"] = root([rr[1], ss[1]])
got["ROOT_REWARD_SPEND2_SPEND"] = root([r[1], s2[1], s[1]])
# Same inner Merkle root as [r, s, s2]; only the outer count separates them.
assert merkle([r[1], s[1], s2[1]]) == merkle([r[1], s[1], s2[1], s2[1]])
got["ROOT_DUPLICATED_LAST_COUNT4"] = root([r[1], s[1], s2[1], s2[1]])

for name, value in got.items():
    print(name, value)
assert got == EXPECTED, "witness-root golden drifted from the pinned Rust vector"
print("pq04 witness-root golden: OK")
