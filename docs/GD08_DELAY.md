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

Announcing a new block with its body would leave one trip. That changes the protocol and is
not done.

With 99% of the blocks within these times, the usual GHOSTDAG estimate gives K = 7 at two
blocks per second for 100 ms one way, and gave 12 before. K = 32 has room, but blocks full
of spends and paths over several nodes have not been measured, and both take longer.

## Repeat it here

```
python3 -I scripts/gd08_delay.py self-test
python3 scripts/gd08_delay.py lab --home NEW_DIR --pin PIN --signed SIGNED \
  --reward ADDRESS --pulsedagd BIN --miner BIN --nodes 3 --seconds 75 --warmup 15 \
  --delay-ms 50 [--mbit 20] [--shift-ms 700]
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
