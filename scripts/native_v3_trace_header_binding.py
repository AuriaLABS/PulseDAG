#!/usr/bin/env python3
"""TEST-ONLY native-v3 trace/header cryptographic binding (offline, fail closed).

Cross-check first-seen block IDs against canonical *complete* genesis-rooted
BlockHeaderV3 SHA256 identifiers and independent Python PulseHash v1.1 PoW.
Checks claimed targets only. Dedicated D=8 studies require a derived target.
Does NOT authenticate actual peer observations, clock calibration, physical
hosts, transaction payloads, blue-score/K/GHOSTDAG, UTXO or mainnet readiness.
This deliberately requires complete ancestry: never trust a pruned shortcut.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import re
from pathlib import Path

from native_v3_compact_target_oracle import expand, valid_v3
from native_v3_header_hash_oracle import canonical_material as canonical_header
from native_v3_propagation_evidence import (
    analyze, parse_bounded_events, parse_bounded_manifest, require,
)
from pulsehash_v1_1_oracle import chain_matrix, digest, meets_target, study_id

# Generic headers cannot establish the history-derived targets of the four
# D=8 studies or the five offline genesis identities from #1049. Keep the
# exclusion independent of the trace files and check it against the fixtures.
D8_STUDIES = (
    "b060fc7c2ad4341a6e082c0a1255d4b262b277ab95e47326069b89f77a1e5c83",
    "f7ec60dd0e44806bedbbef2bea2e612894f615c99e26b33572b320a426cb0b97",
    "57189fcfe11bcbc263b69f27fb2841cbccf1dc5a0effb8565f5e3e8b2a4ac708",
    "cf99e35ee6e13da3e053efe9f0e97601d615f126940f7faf7074dc0d2745d6ef",
    "9d0044e72d56f94c58c7eb8ae337264f4587818cd4f344f7caa029b3540c6228",
    "b3c116f0cc51d8887ce5707cafc62be11f914809d8d6ed2b7737a6d73b6f7ce4",
    "c8469658b66bf8c7ee4255fb633c4f6b9bed0177d621d83b49a517216156b760",
    "f6bb3363ba16ab47765cfa840b7c53623fd1bc36cc0b45f81d42a30d6f844597",
    "849885ebcb7bff051d14a8814f0c9d4b0b7b55bb1be48f5453965e9229d96baf",
)

MAX_HEADERS = 256
MAX_HEADER_BYTES = 1024 * 1024
MAX_HEADER_LINE_BYTES = 4096


def verify_full_native_pow_ancestry(
    headers: list[dict], observed_block_ids: set[str], *,
    expected_chain_id: str, expected_genesis_hash: str,
    expected_genesis_ns: int,
) -> dict:
    """Return only verified *header* IDs; no claims about source provenance."""
    study_id(expected_chain_id)
    require(expected_chain_id not in D8_STUDIES,
            "D=8 trace requires independently derived targets")
    require(type(expected_genesis_hash) is str and
            re.fullmatch(r"[0-9a-f]{64}", expected_genesis_hash) is not None,
            "independently frozen genesis hash required")
    require(type(expected_genesis_ns) is int and 0 < expected_genesis_ns < 2**64,
            "independently frozen genesis timestamp required")
    require(type(headers) is list and 2 <= len(headers) <= MAX_HEADERS,
            "full genesis-rooted header corpus must fit 256-header test budget")
    require(type(observed_block_ids) is set and bool(observed_block_ids),
            "no independently observed mined block IDs provided")
    by_id: dict[str, dict] = {}
    for item in headers:
        require(type(item) is dict and set(item) == {"block_hash", "header"},
                "header corpus requires exact block_hash and header fields")
        stated = item["block_hash"]
        require(type(stated) is str and
                re.fullmatch(r"[0-9a-f]{64}", stated) is not None,
                "noncanonical stated native header ID")
        h = item["header"]
        # Independent oracle performs exact field/schema, byte, parent and
        # integer-width checks including canonical sorted unique parents.
        full = canonical_header(h, expected_chain_id, True)
        computed = hashlib.sha256(full).hexdigest()
        require(computed == stated, "header ID not bound to canonical bytes")
        require(stated not in by_id, "duplicate header in signed/unsigned corpus")
        by_id[stated] = h
    require(expected_genesis_hash in by_id,
            "complete corpus lacks independently pinned genesis")
    genesis = by_id[expected_genesis_hash]
    require(genesis["height"] == 0 and genesis["parents"] == [] and
            genesis["blue_score"] == 0 and
            genesis["timestamp_ns"] == expected_genesis_ns,
            "genesis identity, timestamp or zero-score mismatch")
    require(expected_genesis_hash not in observed_block_ids,
            "genesis cannot be externally mined")
    require(observed_block_ids.issubset(by_id.keys()),
            "one or more observed mined IDs have no independently verified header")
    # A 60-second observation window normally starts AFTER genesis: historical
    # parents may be necessary even though they were mined before capture.
    # Every supplied extra header MUST be an actual ancestor of an observed
    # mined block, never an unrelated fork or a self-asserted pruning boundary.
    ancestor_closure: set[str] = set()
    pending = list(observed_block_ids)
    while pending:
        current = pending.pop()
        if current in ancestor_closure:
            continue
        require(current in by_id, "missing complete parent ancestry")
        ancestor_closure.add(current)
        pending.extend(by_id[current]["parents"])
    require(expected_genesis_hash in ancestor_closure,
            "observed blocks are not rooted in pinned complete genesis")
    require(ancestor_closure == set(by_id),
            "unrelated header supplied outside observed-block ancestor closure")
    matrix = chain_matrix(expected_chain_id)
    checked = 0
    for block, h in by_id.items():
        if block == expected_genesis_hash:
            continue
        parents = h["parents"]
        require(bool(parents), "non-genesis block has no parents")
        for parent in parents:
            require(parent in by_id, "missing referenced native ancestor")
            p = by_id[parent]
            require(p["height"] < h["height"] and
                    p["timestamp_ns"] < h["timestamp_ns"],
                    "noncausal native parent height/timestamp")
        require(h["height"] == 1 + max(by_id[p]["height"] for p in parents),
                "invalid canonical native height")
        require(valid_v3(h["difficulty"]), "invalid canonical compact target")
        # SHA256 header hash alone is NOT proof of work.
        preimage = canonical_header(h, expected_chain_id, False)
        target = expand(h["difficulty"]).to_bytes(32, "big")
        require(meets_target(digest(matrix, preimage, h["nonce"]), target),
                "native PulseHash digest fails full 256-bit compact target")
        checked += 1
    return {
        "status": "TEST_ONLY_CRYPTOGRAPHIC_HEADERS_NOT_NETWORK_EVIDENCE",
        "pow_algorithm": "PulseHash v1.1",
        "difficulty_derived_from_history": False,
        "genesis_hash_externally_pinned": expected_genesis_hash,
        "chain_id_externally_pinned": expected_chain_id,
        "total_complete_headers": len(by_id),
        "non_genesis_full_pow_headers_checked": checked,
        "observed_mined_headers_checked": len(observed_block_ids),
        "historical_ancestor_headers_checked": checked - len(observed_block_ids),
        "no_unrelated_unobserved_header_accepted": True,
        "all_first_seen_mined_ids_match_headers": True,
        "genesis_rooted_no_pruning_allowed": True,
        "blue_score_is_untrusted_not_recomputed": True,
        "not_native_ghostdag_or_K_security": True,
        "not_authenticated_peer_events_or_miner_identity": True,
        "not_monetary_consensus_or_mainnet_go": True,
    }


def check_fixtures() -> None:
    fixtures = Path(__file__).resolve().parents[1] / "docs" / "fixtures"

    def read(name):
        return json.loads((fixtures / name).read_text(encoding="utf-8"))

    studies = [read(f"pulsehash_v1_1_{name}.json")["chain"]
               for name in ("atomic_d8", "maturity_d8", "k32_d8", "k32_settlement")]
    offline = [read(path.name)["effective_id"]
               for path in fixtures.glob("offline_genesis_1049*.json")]
    require(len(set(studies + offline)) == len(D8_STUDIES) == 9
            and set(studies + offline) == set(D8_STUDIES),
            "reserved identities differ from the D=8 and offline genesis fixtures")

    # Replay the same multiparent fork as the Rust tests. Both tips share
    # the two historical parents, which must each be checked exactly once.
    fork = read("native_v3_ghostdag_fork_crosslang.json")
    blocks = fork["blocks"]
    for tips in (("X0",), ("X1",), ("X0", "X1")):
        rows = [{"block_hash": blocks[key]["id"], "header": blocks[key]["header"]}
                for key in (*tips, "B", "G", "A")]
        report = verify_full_native_pow_ancestry(
            rows, {blocks[key]["id"] for key in tips},
            expected_chain_id=fork["chain_id"], expected_genesis_hash=blocks["G"]["id"],
            expected_genesis_ns=fork["genesis_ns"])
        require(report["historical_ancestor_headers_checked"] == 2
                and report["observed_mined_headers_checked"] == len(tips),
                "wrong coverage for shared native-v3 ancestry")


def self_test() -> None:
    # Only the test controls use the former proof. The nonces below are
    # fixed so a verifier change cannot silently choose different fixtures.
    from native_v3_ghostdag_kheavyhash_bridge import CHAIN, header
    from native_v3_kheavyhash_oracle import kheavy_stages

    check_fixtures()

    def block_id(h):
        return hashlib.sha256(canonical_header(h, CHAIN, True)).hexdigest()

    def legacy_passes(h):
        pre = canonical_header(h, CHAIN, False)
        proof = kheavy_stages(pre, h["nonce"])["kheavyhash"]
        return int(proof, 16) <= expand(h["difficulty"])

    genesis = header([], 1_800_000_000_000_000_000, 0, 0, "0")
    g_id = block_id(genesis)
    first = header([g_id], genesis["timestamp_ns"] + 500_000_000, 1, 1, "1")
    a_id = block_id(first)
    second = header([a_id], genesis["timestamp_ns"] + 1_000_000_000, 2, 2, "2")
    second["nonce"] = 2
    b_id = block_id(second)
    require(not legacy_passes(first) and not legacy_passes(second),
            "positive trace must require PulseHash at both heights")
    corpus = [{"block_hash": block, "header": h} for block, h in
              [(b_id, second), (g_id, genesis), (a_id, first)]]
    pins = {"expected_chain_id": CHAIN, "expected_genesis_hash": g_id,
            "expected_genesis_ns": genesis["timestamp_ns"]}
    good = verify_full_native_pow_ancestry(corpus, {a_id, b_id}, **pins)
    require(good["non_genesis_full_pow_headers_checked"] == 2,
            "PoW-authenticated ancestry cardinality wrong")
    require(good["historical_ancestor_headers_checked"] == 0,
            "both headers should be observed in complete-window case")
    # Correct case: observation begins AFTER first valid native-v3 mined
    # block, so the first block is historical but must still be authenticated.
    delayed_window = verify_full_native_pow_ancestry(
        corpus, {b_id}, **pins)
    require(delayed_window["observed_mined_headers_checked"] == 1 and
            delayed_window["historical_ancestor_headers_checked"] == 1 and
            delayed_window["non_genesis_full_pow_headers_checked"] == 2,
            "historical native header ancestry was rejected or left unauthenticated")
    # But a valid PoW header unrelated to ALL observed ancestors is NEVER
    # allowed to inflate or dilute the committed header capture.
    detached = header([g_id], genesis["timestamp_ns"] + 500_000_005, 1, 1, "3")
    detached_id = block_id(detached)
    detached_row = {"block_hash": detached_id, "header": detached}
    verify_full_native_pow_ancestry([corpus[1], detached_row], {detached_id}, **pins)
    try:
        verify_full_native_pow_ancestry(
            corpus + [detached_row],
            {b_id}, **pins)
    except ValueError as error:
        require("unrelated header" in str(error),
                "unexpected failure mode for detached valid-PoW header")
    else:
        raise AssertionError("unrelated actual-PoW header accepted")
    # SHA-valid and KHeavyHash-valid, but invalid under PulseHash. Rebuild
    # the child on the bad ancestor so the link and the tip proof both pass.
    bad_tip = dict(second, nonce=8)
    bad_parent = dict(first, nonce=1)
    child = dict(second, parents=[block_id(bad_parent)], nonce=1)
    require(legacy_passes(bad_tip) and legacy_passes(bad_parent),
            "negative controls must qualify under KHeavyHash")
    child_pre = canonical_header(child, CHAIN, False)
    child_proof = digest(chain_matrix(CHAIN), child_pre, child["nonce"])
    require(meets_target(child_proof, expand(child["difficulty"]).to_bytes(32, "big")),
            "relinked child must have valid PulseHash work")
    for tip, ancestor in ((bad_tip, first), (child, bad_parent)):
        records = [{"block_hash": block_id(h), "header": h}
                   for h in (tip, genesis, ancestor)]
        try:
            verify_full_native_pow_ancestry(records, {block_id(tip)}, **pins)
        except ValueError as error:
            require("PulseHash digest fails" in str(error),
                    "old work must fail for its full-target digest, not metadata")
        else:
            raise AssertionError("KHeavyHash-only tip or historical ancestor accepted")
    for chain in D8_STUDIES:
        try:
            verify_full_native_pow_ancestry(
                corpus, {b_id}, **dict(pins, expected_chain_id=chain))
        except ValueError as error:
            require("D=8 trace" in str(error), "dedicated identity reached generic checks")
        else:
            raise AssertionError("dedicated D=8 identity accepted")
    malformed = [
        ([corpus[0], corpus[1]], {a_id, b_id}, pins),
        (corpus + [corpus[0]], {a_id, b_id}, pins),
        (corpus, {a_id}, pins),
        (corpus, {a_id, b_id, "f" * 64}, pins),
        (corpus, {a_id, b_id}, {**pins, "expected_chain_id": "wrong.chain"}),
        (corpus, {a_id, b_id}, {**pins, "expected_genesis_ns": pins["expected_genesis_ns"] + 1}),
        ([{**corpus[0], "block_hash": "f" * 64}, *corpus[1:]],
         {a_id, b_id}, pins),
        ([{"block_hash": b_id, "header": {**second, "difficulty": 0}},
          *corpus[1:]], {a_id, b_id}, pins),
        (corpus, {a_id, b_id}, {**pins, "expected_genesis_hash": "f" * 64}),
    ]
    for records, seen, context in malformed:
        try:
            verify_full_native_pow_ancestry(records, seen, **context)
        except ValueError:
            pass
        else:
            raise AssertionError("invalid native PoW/chain/header claim accepted")
    # Exact same bounded parser and field-duplicate/NaN rejection for headers.
    fixture = b"".join((json.dumps(record, separators=(",", ":")) + "\n").encode()
                       for record in corpus)
    decoded, raw_sha, nbytes = parse_bounded_events(
        io.BytesIO(fixture), max_rows=MAX_HEADERS,
        max_total_bytes=MAX_HEADER_BYTES, max_line_bytes=MAX_HEADER_LINE_BYTES)
    require(decoded == corpus and nbytes == len(fixture) and
            raw_sha == hashlib.sha256(fixture).hexdigest(),
            "header corpus lost canonical identity during bounded parsing")
    require(verify_full_native_pow_ancestry(decoded, {a_id, b_id}, **pins) == good,
            "header JSONL decoding changes authentication result")
    print("PASS: PulseHash v1.1 observed and historical headers, "
          "multiparent fork, nine reserved identities, "
          "KHeavyHash-only tip and ancestor rejected, "
          "pinned genesis, detached-PoW rejection and strict negative fixtures "
          "(TEST ONLY, not network evidence)")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--events-jsonl", type=Path)
    parser.add_argument("--headers-jsonl", type=Path)
    parser.add_argument("--expected-sha")
    parser.add_argument("--expected-network")
    parser.add_argument("--expected-chain-id")
    parser.add_argument("--expected-genesis")
    parser.add_argument("--expected-genesis-ns", type=int)
    parser.add_argument("--output", type=Path)
    a = parser.parse_args()
    if a.self_test:
        self_test()
        return
    require(all((a.manifest, a.events_jsonl, a.headers_jsonl, a.expected_sha,
                 a.expected_network, a.expected_chain_id, a.expected_genesis,
                 a.expected_genesis_ns, a.output)),
            "all trace files and independent exact-SHA/network/chain/genesis "
            "hash/genesis timestamp pins are mandatory")
    with a.manifest.open("rb") as fd:
        manifest, manifest_sha = parse_bounded_manifest(fd)
    with a.events_jsonl.open("rb") as fd:
        events, event_sha, _ = parse_bounded_events(fd)
    with a.headers_jsonl.open("rb") as fd:
        headers, header_sha, _ = parse_bounded_events(
            fd, max_rows=MAX_HEADERS, max_total_bytes=MAX_HEADER_BYTES,
            max_line_bytes=MAX_HEADER_LINE_BYTES)
    trace = analyze(manifest, events, expected_sha=a.expected_sha,
                    expected_network_id=a.expected_network,
                    expected_genesis_hash=a.expected_genesis)
    seen = {r["block_hash"] for r in events if r["event"] == "mined"}
    verified = verify_full_native_pow_ancestry(
        headers, seen, expected_chain_id=a.expected_chain_id,
        expected_genesis_hash=a.expected_genesis,
        expected_genesis_ns=a.expected_genesis_ns)
    result = {
        "trace_statistics_untrusted": trace,
        "header_cryptographic_verification": verified,
        "raw_input_sha256_not_signatures": {
            "manifest": manifest_sha, "events": event_sha, "headers": header_sha
        },
        "external_physical_network_authentication_proven": False,
        "numeric_GHOSTDAG_K_or_mining_authorized": False,
    }
    a.output.write_text(json.dumps(result, sort_keys=True, indent=2) + "\n",
                        encoding="utf-8")
    print("TEST_ONLY full-PoW header/trace IDs bound; "
          "peer observations remain unauthenticated")


if __name__ == "__main__":
    main()
