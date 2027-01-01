# Block delay between GD-08 study nodes

K, the number of parents and the merge set of the public testnet need the delay of real
links ([PUBLIC_TESTNET_PARAMETERS.md](PUBLIC_TESTNET_PARAMETERS.md)). `scripts/gd08_delay.py`
measures it. **No real link has been measured yet.** This document has the first results on
one machine, with artificial links, and how to repeat them between machines.

The delay runs from the moment a miner's own node has its block on disk until another node
has checked it and has it on disk too. TESTNET and MAINNET stay NO-GO and nothing here
changes a rule.

## On one machine

Three nodes, all linked with each other, one miner each. Every link holds data back for a
fixed time each way. 60 s after 15 s of warm-up, blocks with only a reward claim, two CPU cores.
Median and 99th percentile, in ms, until every node has the block:

| One way | Before | 99% | Now | 99% |
| ---: | ---: | ---: | ---: | ---: |
| 25 | 307 | 386 | 136 | 165 |
| 50 | 554 | 786 | 262 | 347 |
| 100 | 1,092 | 1,514 | 511 | 718 |

Without a delay it is about 5 ms between two nodes. So the links decide, and a block used to
take 11 one-way trips. It is announced, its ID is asked for and then its body, and each of
these requests first waited a round trip for the peer to agree on the protocol. A request
now goes out together with the protocol's name, which leaves 5 trips. The bytes on the wire
are the same, so old and new nodes understand each other.

These numbers are from that version. A node now sends each new block at once (see below), and
an empty one takes a single trip.

With 99% of the blocks within these times, the usual GHOSTDAG estimate gives K = 7 at two
blocks per second for 100 ms one way, and gave 12 before. These blocks are empty.

### Nodes in a row

Four nodes, each linked only with the next one, 50 ms one way. A node passes a block on once
it has checked it, so every hop costs the same: 260, 516 and 782 ms for one, two and three.

### Full blocks

A block holds at most 128 signatures. With spends of one input that is 0.7 MB, and 1.4 MB as
the JSON that travels. 256 signed spends per second fill two blocks per second. All links
have 50 ms one way, and every node has a miner that yields the CPU to it. Until every node
has the block, in ms, with K for the 99%:

| | Before | 99% | K | Signatures once | 99% | K | Outlines too | 99% | K |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Two nodes | 785 | 1,273 | 11 | 595 | 1,046 | 10 | 232 | 598 | 7 |
| Two nodes, 50 Mbit/s | 1,775 | 3,047 | 21 | 1,184 | 2,500 | 18 | 779 | 1,473 | 12 |
| Three in a row | 1,724 | 3,464 | 23 | 1,292 | 2,708 | 19 | 637 and 978 | 1,308 and 2,754 | 11 and 19 |
| Three in a row, empty | 496 | 582 | 6 | | | | 102 | 112 | 3 |

These are runs of a minute with 70 to 130 blocks, one each except where there are two values.
They vary a lot, above all in the 99%.

Two changes made the difference:

1. **Signatures are checked once.** A node checked a spend when it arrived, in every mining
   template that held it, in the accepted block, and each time a block changed its place in
   the order. Now it remembers, by a digest of all that the check reads, which spends passed.
   Ownership, conservation, identity and provenance are still checked each time. Over 72 s a
   node needed 25 s of CPU time instead of 36.
2. **New blocks travel as outlines.** A node sends a block that it has just accepted to its
   peers without being asked, as the header, the reward claim and the witness identities of
   the spends. The peer builds the body from spends that it knows and asks only for the
   others. The identities cover the signatures, so it gets the same body, and checks it like
   any other. Whole bodies are only used to catch up. This is version 2 of the study
   protocol: nodes with version 1 and 2 refuse each other.

**K = 32 has room on this machine, but this does not settle it.** Real links, more hops and
more than three nodes with full blocks are not measured. What is left goes to the check of
blocks, which one thread does while the history is locked, and to spends that arrive after
the block that holds them.

## Repeat it here

```
python3 -I scripts/gd08_delay.py self-test
python3 scripts/gd08_delay.py lab --home NEW_DIR --pin PIN --signed SIGNED \
  --reward ADDRESS --pulsedagd BIN --miner BIN --nodes 3 --seconds 75 --warmup 15 \
  --delay-ms 50 [--mbit 20] [--shift-ms 700]
```

`--chain` links each node only with the next one. For full blocks, a test first makes a
history with many small coins and one signed spend of each. It takes about five minutes:

```
GD08_TEST_HOME=/absolute/NEW_DIR GD08_TEST_SPENDS=24576 cargo test -p pulsedag-rpc \
  --features pulsehash-study --test gd08_loopback executable::prepare_delay_load \
  -- --ignored --exact
python3 scripts/gd08_delay.py lab ... --pin NEW_DIR/pin.json --signed NEW_DIR/signed.json \
  --history NEW_DIR/history --spends NEW_DIR/spends.bin --spend-rate 256
```

`--shift-ms` gives the nodes wrong clocks on purpose. Both programs need the feature
`pulsehash-study`, and should be release builds.

## Between machines

Study nodes only connect on loopback addresses, and this stays so. An SSH tunnel for each
direction joins two machines:

```
# On A. B's node listens on 127.0.0.1:21100 there, and A's on the same port here.
ssh -N -L 21201:127.0.0.1:21100 -R 21201:127.0.0.1:21100 B
```

Each machine then starts its node through the script, with the other one as its peer at
`127.0.0.1:21201`, and its own miner in a loop, since the study miner ends after a block:

```
python3 scripts/gd08_delay.py record A.log -- pulsedagd --gd08-study PIN SIGNED HISTORY_DIR \
  127.0.0.1:21000 ADDRESS KEY_FILE 127.0.0.1:21100 PEER_ID@127.0.0.1:21201
while pulsedag-miner --gd08-study PIN SIGNED 127.0.0.1:21000 0 1; do :; done
```

`pulsedagd --gd08-peer-id KEY_FILE` prints the ID that the other side needs. After an hour,
stop the miners, then the nodes a few seconds later, so that the last blocks still arrive.
Collect the logs in one place:

```
python3 scripts/gd08_delay.py report A=A.log B=B.log --warmup 60
```

The clocks do not have to agree. The script estimates their difference from blocks that
travel both ways, so all machines have to mine. It assumes that both ways are equally
fast, and prints the largest error that this can cause. A clock that is corrected or drifts
during the run spoils the result; keep NTP on. A node refuses blocks from more than 2 s ahead.

Blocks that never reach some node count as slower than all others. If they are more than 1%,
the report gives no K.

The report also derives a delay from the history itself, from how much slower the longest
chain grows than all blocks. It contains the time until the miners switch to new work, and
it is rough for short runs.
