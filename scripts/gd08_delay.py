#!/usr/bin/env python3
"""Measure how long GD-08 study blocks take to reach the other nodes.

  record OUT -- NODE_COMMAND...   run a node and note the local time of each line it prints
  report NAME=OUT NAME=OUT...     compare the records of nodes that ran at the same time
  lab ...                         do both here, with nodes behind links of a known delay

A delay runs from the moment a miner's own node has its block on disk until another node
has checked it and has it on disk too. Clocks of different machines need not agree: their
difference is estimated from blocks that travel in both directions, as NTP does. That
assumes equal ways, so each estimate is printed with the largest error it can have.
Standard library only. See docs/GD08_DELAY.md.
"""
import argparse
import asyncio
import http.client
import json
import math
import re
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

MINED = re.compile(r"^(\d+) GD08_STUDY_BLOCK ([0-9a-f]{64}) height=(\d+) transactions=(\d+)$")
HEARD = re.compile(r"^(\d+) GD08_STUDY_PEER_BLOCK ([0-9a-f]{64}) height=(\d+) transactions=(\d+)$")
LINK = re.compile(r"^(\d+) GD08_STUDY_PEER \S+ connected$")
MS = 1_000_000


def record(out, command, shift_ns=0):
    """`shift_ns` makes this clock wrong on purpose, to test the report."""
    with open(out, "w", encoding="utf-8") as log, subprocess.Popen(
            command, stdout=subprocess.PIPE, text=True, bufsize=1) as node:
        # The node gets the terminal's Ctrl-C itself; its last lines still count.
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        signal.signal(signal.SIGTERM, lambda *_: node.terminate())
        for line in node.stdout:
            now = time.time_ns() + shift_ns
            log.write(f"{now} {line}")
            log.flush()
            sys.stdout.write(line)
            sys.stdout.flush()
    return node.returncode


class Record:
    def __init__(self, lines):
        self.mined, self.heard, self.height, self.spends, self.since = {}, {}, {}, {}, 0
        for line in lines:
            line = line.rstrip("\n")
            for pattern, into in ((MINED, self.mined), (HEARD, self.heard)):
                if found := pattern.match(line):
                    into.setdefault(found[2], int(found[1]))
                    self.height[found[2]] = int(found[3])
                    # Without the reward claim.
                    self.spends[found[2]] = int(found[4]) - 1
            if found := LINK.match(line):
                # What came before belongs to catching up, not to relay.
                self.since = int(found[1])


def percentile(values, share):
    ordered = sorted(values)
    return ordered[max(0, math.ceil(share * len(ordered)) - 1)]


def clocks(records, raw):
    """How far each clock is ahead of the first one, and the largest error of that."""
    names = list(records)
    known = {names[0]: (0, 0)}
    links = []
    for a in names:
        for b in names:
            if a < b and raw.get((a, b)) and raw.get((b, a)):
                there, back = min(raw[a, b]), min(raw[b, a])
                links.append(((there + back) / 2, a, b, (there - back) / 2))
    # The tightest links first.
    links.sort()
    while len(known) < len(names):
        for error, a, b, ahead in links:
            if (a in known) != (b in known):
                if a in known:
                    known[b] = (known[a][0] + ahead, known[a][1] + error)
                else:
                    known[a] = (known[b][0] - ahead, known[b][1] + error)
                break
        else:
            missing = ", ".join(name for name in names if name not in known)
            raise SystemExit(f"no blocks in both directions, so the clock is unknown: {missing}")
    return known


def needed_k(rate, delay_s, share=0.01):
    """The smallest K with which at most `share` of honest blocks see more blocks beside
    them, if all take `delay_s`. The usual GHOSTDAG estimate: Poisson over 2 * delay."""
    mean = 2 * rate * delay_s
    if mean == 0:
        return 0
    k, total = 0, math.exp(-mean)
    while 1 - total > share:
        k += 1
        # Each term on its own: the first ones of a long delay are too small for a float.
        total += math.exp(k * math.log(mean) - mean - math.lgamma(k + 1))
    return k


def analyze(records, warmup_s=0, target=2.0):
    raw = {}
    for a, sender in records.items():
        for b, receiver in records.items():
            if a == b:
                continue
            begin = receiver.since + warmup_s * 1_000 * MS
            raw[a, b] = [at - sender.mined[block] for block, at in receiver.heard.items()
                         if block in sender.mined and at >= begin]
    ahead = clocks(records, raw)
    pairs = {}
    for (a, b), values in raw.items():
        if values:
            pairs[a, b] = [value - ahead[b][0] + ahead[a][0] for value in values]
    everything = [value for values in pairs.values() for value in values]

    # The same blocks for all that follows: mined after the last connection of any node.
    begin = max(r.since - ahead[name][0] for name, r in records.items())
    begin += warmup_s * 1_000 * MS
    mined = {block: (name, at - ahead[name][0]) for name, r in records.items()
             for block, at in r.mined.items() if at - ahead[name][0] >= begin}
    last = {}
    for block, (miner, at) in mined.items():
        last[block] = [r.heard[block] - ahead[name][0] - at
                       for name, r in records.items() if name != miner and block in r.heard]
    everywhere = {block: max(values) for block, values in last.items()
                  if len(values) == len(records) - 1}
    lost = len(mined) - len(everywhere)

    # The history itself also tells the delay: it slows down the longest chain.
    found = sorted((at, records[miner].height[block], records[miner].spends[block])
                   for block, (miner, at) in mined.items())
    shape = None
    if len(found) > 1:
        seconds = (found[-1][0] - found[0][0]) / 1e9
        blocks = (len(found) - 1) / seconds
        heights = [height for _, height, _ in found]
        chain = (max(heights) - heights[0]) / seconds
        effective = max(0.0, 1 / chain - 1 / blocks) if chain > 0 else None
        shape = dict(seconds=seconds, blocks=blocks, chain=chain, effective_ms=effective and effective * 1000,
                     spends=statistics.mean(spends for _, _, spends in found))

    def summary(values):
        return dict(count=len(values), median=statistics.median(values) / MS,
                    p90=percentile(values, 0.9) / MS, p99=percentile(values, 0.99) / MS,
                    max=max(values) / MS)

    result = dict(
        clocks={name: dict(ahead_ms=at / MS, error_ms=error / MS)
                for name, (at, error) in ahead.items()},
        pairs={f"{a}>{b}": summary(values) for (a, b), values in sorted(pairs.items())},
        all=summary(everything),
        everywhere=summary(everywhere.values()) if everywhere else None,
        lost=lost,
        history=shape,
    )
    # A block that some node never got took longer than all others.
    delays = [*everywhere.values(), *[math.inf] * lost]
    if delays and (worst := percentile(delays, 0.99) / MS / 1000) < math.inf:
        result["needed_k"] = dict(blocks_per_second=target, delay_ms=worst * 1000,
                                  k=needed_k(target, worst))
    return result


def show(result):
    print("clock      ahead ms   +- ms")
    for name, clock in result["clocks"].items():
        print(f"{name:10} {clock['ahead_ms']:8.1f} {clock['error_ms']:7.1f}")
    print("\ndelay in ms        blocks   median      p90      p99      max")
    rows = [*result["pairs"].items(), ("all pairs", result["all"]),
            ("at every node", result["everywhere"])]
    for name, row in rows:
        if row:
            print(f"{name:18} {row['count']:6} {row['median']:8.1f} {row['p90']:8.1f}"
                  f" {row['p99']:8.1f} {row['max']:8.1f}")
    if result["lost"]:
        print(f"{result['lost']} blocks did not reach every node before the end")
    if shape := result["history"]:
        print(f"\n{shape['blocks']:.2f} blocks per second over {shape['seconds']:.0f} s,"
              f" longest chain {shape['chain']:.2f}, {shape['spends']:.0f} spends in a block")
        if shape["effective_ms"] is not None:
            print(f"delay that the history shows, with the time until miners switch:"
                  f" {shape['effective_ms']:.0f} ms")
    if need := result.get("needed_k"):
        print(f"K for {need['blocks_per_second']:g} blocks per second and"
              f" {need['delay_ms']:.0f} ms: {need['k']}")
    else:
        print("no K: too many blocks did not reach every node")


class Links:
    """Loopback links between nodes that hold everything back for a while."""

    def __init__(self, delay_s, mbit):
        self.delay, self.rate = delay_s, mbit * 1e6 / 8 if mbit else None

    async def open(self, target):
        async def connect(reader, writer):
            try:
                there, back = await asyncio.open_connection("127.0.0.1", target)
            except OSError:
                writer.close()
                return
            await asyncio.gather(self.carry(reader, back), self.carry(there, writer))

        server = await asyncio.start_server(connect, "127.0.0.1", 0)
        return server, server.sockets[0].getsockname()[1]

    async def carry(self, reader, writer):
        loop, queue, free = asyncio.get_running_loop(), asyncio.Queue(), 0.0

        async def deliver():
            while (item := await queue.get()) is not None:
                due, data = item
                await asyncio.sleep(max(0.0, due - loop.time()))
                writer.write(data)
                await writer.drain()

        delivery = asyncio.create_task(deliver())
        try:
            while data := await reader.read(65536):
                # One packet after the other leaves, and each then travels.
                free = max(free, loop.time()) + (len(data) / self.rate if self.rate else 0)
                queue.put_nowait((free + self.delay, data))
        except OSError:
            pass
        queue.put_nowait(None)
        try:
            await delivery
        except OSError:
            pass
        writer.close()


def offer(port, wires, rate, stop, counts):
    """Send spends to one node at an even pace, like a wallet would."""
    node, start = http.client.HTTPConnection("127.0.0.1", port, timeout=60), time.monotonic()
    for number, wire in enumerate(wires):
        if stop.wait(max(0, start + number / rate - time.monotonic())):
            return
        for _ in range(10):
            node.request("POST", "/spends", wire, {"Content-Type": "application/octet-stream"})
            answer = node.getresponse()
            answer.read()
            # Full, or no signature checks left in this second.
            if answer.status not in (429, 503) or stop.wait(0.2):
                break
        counts[answer.status] = counts.get(answer.status, 0) + 1


def signed_spends(path):
    """Each one comes after its length. See `prepare_delay_load` in the tests."""
    data, at, wires = Path(path).read_bytes(), 0, []
    while at < len(data):
        end = at + 4 + int.from_bytes(data[at:at + 4], "little")
        wires.append(data[at + 4:end])
        at = end
    return wires


async def lab(args):
    """Every node mines. All are linked with each other, or each one with the next."""
    home = Path(args.home)
    home.mkdir()
    pin, signed = Path(args.pin).resolve(), Path(args.signed).resolve()
    names = [f"n{i}" for i in range(args.nodes)]
    ids = {}
    for name in names:
        out = subprocess.run([args.pulsedagd, "--gd08-peer-id", home / f"{name}.key"],
                             capture_output=True, text=True, check=True)
        ids[name] = out.stdout.strip()
    api = {name: args.port + i for i, name in enumerate(names)}
    p2p = {name: args.port + 100 + i for i, name in enumerate(names)}
    links = Links(args.delay_ms / 1000, args.mbit)
    servers, nodes, miners, stopping = [], [], [], False
    wallets, done, counts = [], threading.Event(), {}

    async def mine(name):
        # The study miner ends after each block.
        while not stopping:
            # The nodes go first when there are fewer cores than programs. Difficulty follows
            # whatever is left.
            miner = await asyncio.create_subprocess_exec(
                "nice", "-n", "19", args.miner, "--gd08-study", pin, signed, f"127.0.0.1:{api[name]}", "0", "1",
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            miners.append(miner)
            code = await miner.wait()
            miners.remove(miner)
            if code:
                await asyncio.sleep(0.2)

    def status(name):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{api[name]}/status", timeout=5) as r:
                return json.load(r)
        except OSError:
            return None

    try:
        for i, name in enumerate(names):
            peers = []
            if args.history:
                shutil.copytree(args.history, home / name)
            for j, other in enumerate(names):
                if other != name and (not args.chain or abs(i - j) == 1):
                    server, port = await links.open(p2p[other])
                    servers.append(server)
                    peers.append(f"{ids[other]}@127.0.0.1:{port}")
            # Clocks that are wrong by a known amount show whether the report notices.
            shift = i * args.shift_ms
            nodes.append(await asyncio.create_subprocess_exec(
                sys.executable, __file__, "record", "--shift-ms", str(shift),
                home / f"{name}.log", "--", args.pulsedagd, "--gd08-study", pin, signed,
                home / name, f"127.0.0.1:{api[name]}", args.reward, home / f"{name}.key",
                f"127.0.0.1:{p2p[name]}", *peers, stdout=subprocess.DEVNULL))
        for name in names:
            for _ in range(300):
                if await asyncio.to_thread(status, name):
                    break
                await asyncio.sleep(0.1)
            else:
                raise SystemExit(f"{name} did not start, see {home}")
        # They compare their histories first. That takes some round trips.
        await asyncio.sleep(args.settle)
        mining = [asyncio.create_task(mine(name)) for name in names]
        if args.spends:
            wires = signed_spends(args.spends)
            needed = int(args.spend_rate * args.seconds)
            if len(wires) < needed:
                print(f"warning: {len(wires)} spends, but {needed} wanted", file=sys.stderr)
            for i, name in enumerate(names):
                wallets.append(threading.Thread(target=offer, daemon=True, args=(
                    api[name], wires[i::len(names)], args.spend_rate / len(names), done, counts)))
                wallets[-1].start()
        await asyncio.sleep(args.seconds)
        done.set()
        stopping = True
        await asyncio.gather(*mining)
        # Let the last blocks arrive.
        hops = len(names) - 1 if args.chain else 1
        await asyncio.sleep(2 + 10 * hops * args.delay_ms / 1000)
        states = [await asyncio.to_thread(status, name) for name in names]
        # Spends that wait for a block may differ.
        for state in states:
            if state:
                state.pop("pending_spends")
        if None in states or any(state != states[0] for state in states):
            print("warning: the nodes do not agree yet", file=sys.stderr)
    finally:
        stopping = True
        done.set()
        for miner in miners:
            miner.kill()
        for node in nodes:
            if node.returncode is None:
                node.terminate()
        for node in nodes:
            await node.wait()
        for server in servers:
            server.close()
    if counts:
        # 202 is accepted, 409 held already, 422 invalid, 429 and 503 refused for now.
        print("spends by answer:", dict(sorted(counts.items())), file=sys.stderr)
    return {name: home / f"{name}.log" for name in names}


def load(files):
    return {name: Record(Path(path).read_text(encoding="utf-8").splitlines())
            for name, path in files.items()}


def self_test():
    """Invented nodes with clocks that are 5 s apart and known delays."""
    names, shift = ["a", "b", "c"], {"a": 0, "b": 5_000 * MS, "c": -3_000 * MS}
    way = {frozenset("ab"): 40, frozenset("ac"): 90, frozenset("bc"): 120}
    start = 10**18
    lines = {name: [f"{start + shift[name]} GD08_STUDY_PEER x connected"] for name in names}
    for number in range(300):
        miner, block = names[number % 3], f"{number:064x}"
        at = start + number * 500 * MS
        tail = f"{block} height={number + 1} transactions=1"
        lines[miner].append(f"{at + shift[miner]} GD08_STUDY_BLOCK {tail}")
        for other in names:
            if other != miner:
                delay = way[frozenset(miner + other)] + number % 7
                lines[other].append(
                    f"{at + delay * MS + shift[other]} GD08_STUDY_PEER_BLOCK {tail}")
    result = analyze({name: Record(lines[name]) for name in names})
    for name in names:
        got = result["clocks"][name]
        assert abs(got["ahead_ms"] - shift[name] / MS) < 1, (name, got)
    for pair, row in result["pairs"].items():
        expected = way[frozenset(pair.replace(">", ""))]
        assert abs(row["median"] - expected - 3) <= 1.5, (pair, row)
    assert result["everywhere"]["count"] == 300
    assert abs(result["history"]["effective_ms"]) < 1
    # Wrong clocks must not cost samples.
    assert abs(result["history"]["seconds"] - 299 * 0.5) < 0.01
    assert result["lost"] == 0 and "needed_k" in result
    # Two lost blocks of 300 stay beyond the 99%, four do not.
    for lost in (2, 4):
        kept = list(lines["c"])
        for _ in range(lost):
            kept.remove(next(line for line in reversed(kept) if "PEER_BLOCK" in line))
        partial = analyze({"a": Record(lines["a"]), "b": Record(lines["b"]), "c": Record(kept)})
        assert partial["lost"] == lost and ("needed_k" in partial) == (lost == 2), partial
    # Blocks from before the last connection do not make up for lost ones.
    late = list(lines["c"])
    first = next(i for i, line in enumerate(late) if "height=290 " in line)
    late.insert(first, late[first].split()[0] + " GD08_STUDY_PEER x connected")
    late.remove(next(line for line in reversed(late) if "PEER_BLOCK" in line))
    partial = analyze({"a": Record(lines["a"]), "b": Record(lines["b"]), "c": Record(late)})
    assert partial["lost"] == 1 and partial["everywhere"]["count"] < 12, partial
    assert "needed_k" not in partial
    # The usual table: 1 block per second, 5 s and 1% need K = 18.
    assert needed_k(1, 5) == 18 and needed_k(2, 0) == 0
    assert 800 < needed_k(2, 200) < 900
    try:
        analyze({"a": Record(lines["a"]), "z": Record([])})
        raise AssertionError("an unknown clock was accepted")
    except SystemExit:
        pass
    print("PASS GD-08 delay report")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("self-test")
    one = commands.add_parser("record")
    one.add_argument("--shift-ms", type=float, default=0, help=argparse.SUPPRESS)
    one.add_argument("out")
    one.add_argument("node", nargs=argparse.REMAINDER)
    two = commands.add_parser("report")
    three = commands.add_parser("lab")
    for sub in (two, three):
        sub.add_argument("--warmup", type=float, default=0,
                         help="seconds after the last connection to leave out")
        sub.add_argument("--json", action="store_true")
    two.add_argument("records", nargs="+", metavar="NAME=OUT")
    for name in ("--home", "--pin", "--signed", "--reward", "--pulsedagd", "--miner"):
        three.add_argument(name, required=True)
    three.add_argument("--nodes", type=int, default=3)
    three.add_argument("--seconds", type=float, default=120)
    three.add_argument("--delay-ms", type=float, default=50, help="one way")
    three.add_argument("--mbit", type=float, help="of each direction of a link")
    three.add_argument("--settle", type=float, default=0,
                       help="seconds between the start of the nodes and of the miners")
    three.add_argument("--shift-ms", type=float, default=0, help="clock error between nodes")
    three.add_argument("--chain", action="store_true",
                       help="link each node only with the next one")
    three.add_argument("--history", help="every node starts with a copy of this one")
    three.add_argument("--spends", help="signed spends to send while mining")
    three.add_argument("--spend-rate", type=float, default=256, help="per second, in all")
    three.add_argument("--port", type=int, default=21000)
    args = parser.parse_args()

    if args.command == "self-test":
        return self_test()
    if args.command == "record":
        command = args.node[1:] if args.node[:1] == ["--"] else args.node
        if not command:
            parser.error("record needs a command after --")
        sys.exit(record(args.out, command, int(args.shift_ms * MS)))
    if args.command == "lab":
        files = asyncio.run(lab(args))
    else:
        files = dict(item.split("=", 1) for item in args.records)
        if len(files) < 2:
            parser.error("report needs the records of at least two nodes")
    result = analyze(load(files), args.warmup)
    print(json.dumps(result, indent=1)) if args.json else show(result)


if __name__ == "__main__":
    main()
