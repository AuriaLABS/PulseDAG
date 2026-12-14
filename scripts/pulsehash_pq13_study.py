#!/usr/bin/env python3
"""PQ-13 research only. No live chain state, hardware claims or mining code."""
import json
import math
from fractions import Fraction
from pathlib import Path

from pulsehash_v1_1_oracle import (
    MIN_TARGET_BITS, POW_LIMIT_BITS, bits_from_target, bits_valid, chain_matrix, target_from_bits, turboshake256,
)

SPACE = 1 << 256
NONCES = 1 << 64
BASE = 0x1D00FFFF
TICK_NS = 500_000_000
FIXTURE = Path(__file__).resolve().parents[1] / "docs/fixtures/pulsehash_v1_1_retarget.json"


def target(bits):
    if type(bits) is not int or not 0 <= bits < 1 << 32 or not bits_valid(bits):
        raise ValueError("noncanonical or out-of-range target")
    return int.from_bytes(target_from_bits(bits), "big")


def work(bits):
    return SPACE // (target(bits) + 1)


def retarget(bits, interval_ns, divisor=2):
    """Fixed-spacing, 20-sample study window. Rust signed division truncates toward zero."""
    old = target(bits)
    if type(interval_ns) is not int or not 0 < interval_ns <= ((1 << 64) - 2) // 19:
        raise ValueError("invalid study interval")
    raw = TICK_NS * 10_000 // interval_ns
    delta = raw - 10_000
    if type(divisor) is not int or divisor not in (2, 4, 8):
        raise ValueError("unknown study divisor")
    damped = (1 if delta >= 0 else -1) * (abs(delta) // divisor)
    multiplier = 10_000 if abs(delta) <= 800 else max(8000, min(12500, 10_000 + damped))
    reciprocal = (100_000_000 + multiplier // 2) // multiplier
    scaled, remainder = divmod(old * reciprocal, 10_000)
    if reciprocal > 10_000 and remainder:
        scaled += 1
    bounded = max(target(MIN_TARGET_BITS), min(target(POW_LIMIT_BITS), scaled))
    new_bits = bits_from_target(bounded.to_bytes(32, "big"))
    return dict(bits=bits, interval_ns=interval_ns, multiplier_bps=multiplier,
                next_bits=new_bits, work_before=str(work(bits)), work_after=str(work(new_bits)))


def windows():
    rows = [retarget(BASE, ns) for ns in (
        250_000_000, 400_000_000, 462_910_000, 463_000_000, TICK_NS,
        543_470_000, 543_480_000, 600_000_000, 1_000_000_000)]
    rows += [retarget(b, ns) for b in (MIN_TARGET_BITS, POW_LIMIT_BITS)
             for ns in (250_000_000, 1_000_000_000)]
    return rows


def search(bits):
    # Independent random-function heuristic, not an assertion about a concrete header.
    p = (target(bits) + 1) / SPACE
    any_solution = -math.expm1(NONCES * math.log1p(-p))
    expected = NONCES * p
    # Fixed-density proxy only where many marked nonces are expected.
    peak = None
    if expected >= 10000 and p < 0.1:
        peak = round(math.pi / (4 * math.asin(math.sqrt(p))) - 0.5)
    return p, expected, any_solution, peak


def grover(marked, n, iterations):
    if not 0 <= marked <= n or n <= 0 or iterations < 0:
        raise ValueError("invalid search parameters")
    angle = math.asin(math.sqrt(marked / n))
    return math.sin((2 * iterations + 1) * angle) ** 2


def repeated(q, runs):
    if type(runs) is not int or runs < 1 or not 0 <= q <= 1:
        raise ValueError("invalid repeat parameters")
    return 1.0 if q == 1 else -math.expm1(runs * math.log1p(-q))


def sparse_trials(n, p, steps, runs):
    """Average over a binomial marked count, keeping M fixed on shared templates."""
    if type(n) is not int or n < 1 or not 0 < p < 1 or n * p > 1.01:
        raise ValueError("outside sparse model")
    if type(steps) is not int or steps < 0:
        raise ValueError("invalid steps")
    mass = math.exp(n * math.log1p(-p))
    single, shared = [], []
    for m in range(min(n, 24) + 1):
        q = grover(m, n, steps)
        single.append(mass * q)
        shared.append(mass * repeated(q, runs))
        ratio = (n - m) * p / ((m + 1) * (1 - p))
        mass *= ratio
    # Ratios decrease with m. Bound omitted probability, excluding rounding.
    if ratio >= 1 or mass / (1 - ratio) > 1e-23:
        raise ValueError("binomial tail too large")
    one = math.fsum(single)
    return one, math.fsum(shared), repeated(one, runs)


def check_restarts():
    # Exhaust every marked subset, independently of the mass recurrence.
    n, p = 8, 0.125
    for steps in (0, 1, 3, 8):
        one, shared, fresh = sparse_trials(n, p, steps, 4)
        ref, same = [], []
        for mask in range(1 << n):
            m = bin(mask).count("1")
            weight = p ** m * (1 - p) ** (n - m)
            q = grover(m, n, steps)
            ref.append(weight * q)
            same.append(weight * (1 - (1 - q) ** 4))
        expected = math.fsum(ref), math.fsum(same), 1 - (1 - math.fsum(ref)) ** 4
        for a, b in zip((one, shared, fresh), expected):
            if not math.isclose(a, b, rel_tol=1e-13):
                raise ValueError("exhaustive restart check failed")
    p, _, available, _ = search(0x19010000)
    budget = 3_373_259_424  # near pi/4 * sqrt(N), divisible by eight
    # Independently checked via the Poisson(1) limit at 75 decimal digits.
    pins = {1: (0.495251960436, 0.495251960436), 2: (0.532868114680, 0.650784154226),
            4: (0.377634897935, 0.450818133756), 8: (0.235068144169, 0.263902036157)}
    for runs in (1, 2, 4, 8):
        one, shared, fresh = sparse_trials(NONCES, p, budget // runs, runs)
        if not (one <= shared + 1e-15 and shared <= available and shared <= fresh + 1e-15):
            raise ValueError("invalid shared-template result")
        if any(abs(a - b) > 1e-11 for a, b in zip((shared, fresh), pins[runs])):
            raise ValueError("sparse restart pin mismatch")
        print(f"sparse runs={runs} one={one:.9g} shared={shared:.9g} fresh={fresh:.9g}")
    _, mean, _, _ = search(BASE)
    dense = {1: 0.0231071591, 2: 0.0115896482, 4: 0.00580980665, 8: 0.00291092909}
    for runs in (1, 2, 4, 8):
        q = grover(round(mean), NONCES, 5000 // runs)
        if not math.isclose(repeated(q, runs), dense[runs], rel_tol=1e-8):
            raise ValueError("dense restart pin mismatch")
        print(f"dense runs={runs} measured={repeated(q, runs):.9g} discarded_prefixes={q:.9g}")


def concentration(rates):
    """Normalized expected work shares under a common target and credit rule."""
    if not rates or any(type(r) not in (int, Fraction) or r <= 0 for r in rates):
        raise ValueError("positive exact rates required")
    total = sum(rates)
    shares = sorted((Fraction(r, total) for r in rates), reverse=True)
    return shares[0], sum(shares[:3]), sum(s * s for s in shares)


def capacity_trace(rate):
    """Synthetic single spine, starting at equilibrium with ten capacity units."""
    bits = BASE
    history = [TICK_NS] * 19
    trace = []
    for capacity in [rate] * 38 + [10] * 38:
        # Floor the mean waiting time to integer ns. No random arrivals.
        interval = 10 * TICK_NS * (target(BASE) + 1) // (capacity * (target(bits) + 1))
        history = history[1:] + [interval]
        bits = retarget(bits, sum(history) // 19)["next_bits"]
        trace.append((interval, bits))
    return trace


def check_concentration():
    equal = [1] * 10
    for invalid in ([], [0], [1, -1], [True], [1.5]):
        try:
            concentration(invalid)
        except ValueError:
            continue
        raise ValueError("invalid capacity accepted")
    baseline = concentration(equal)
    if baseline != (Fraction(1, 10), Fraction(3, 10), Fraction(1, 10)):
        raise ValueError("baseline concentration mismatch")
    pins = json.loads(FIXTURE.with_name("pulsehash_v1_1_capacity.json").read_text(encoding="utf-8"))
    if len(pins) != 5:
        raise ValueError("capacity trace count mismatch")
    for index, factor in enumerate((1, 2, 4, 8, 16)):
        exclusive = [factor] + equal[1:]
        distributed = [Fraction(sum(exclusive), 10)] * 10
        expected = concentration(exclusive)
        trace = capacity_trace(sum(exclusive))
        if [list(row) for row in trace] != pins[index]:
            raise ValueError("capacity trace mismatch")
        if trace != capacity_trace(sum(distributed)) or concentration(distributed) != baseline:
            raise ValueError("equal capacity control mismatch")
        if expected[2] != Fraction(factor * factor + 9, (factor + 9) ** 2):
            raise ValueError("squared share mismatch")
        for _, bits in trace:
            for precision in (0, 64):
                credit = (SPACE << precision) // (target(bits) + 1)
                weight = Fraction((target(bits) + 1) * credit, SPACE << precision)
                if concentration([rate * weight for rate in exclusive]) != expected:
                    raise ValueError("common credit changed normalized shares")
        print(f"PASS capacity x{factor} top1/top3/HHI={tuple(map(str, expected))} "
              f"bits38={trace[37][1]:#010x} bits76={trace[-1][1]:#010x}")
    # Separate ownership, job assignment and conditional credit sensitivity.
    if concentration([4, 1, 1, 1, 1, 1, 1]) != (Fraction(2, 5), Fraction(3, 5), Fraction(11, 50)):
        raise ValueError("job coordinator aggregation mismatch")
    if concentration([4 * Fraction(3, 4)] + equal[1:])[0] != Fraction(1, 4):
        raise ValueError("relative credit mismatch")


def propagation(seed, delay, exclusive, shock=True, divisor=2, phases=(0, 38, 38), jitter=False,
                per_peer=False, horizon_ns=None):
    """Simulate discovery and delivery with paired hazard and producer draws."""
    import heapq
    import random
    rng = random.Random(seed)
    latency = random.Random(10000 + seed)
    pending_delivery = []
    last_delivery = 0
    ready = [[0] * 10]
    if horizon_ns is not None and horizon_ns <= 0:
        raise ValueError("the observation horizon must be positive")
    times, bits, height, work_sum = [0], [BASE], [0], [0]
    parents, paths, past, blue = [set()], [[0]], [{0}], [{0}]
    miners, rows = [-1], []

    def priority(j):
        return -work_sum[j], -len(blue[j]), -height[j], j

    from functools import lru_cache

    @lru_cache(maxsize=None)
    def next_bits(selected):
        window = paths[selected][-20:]
        # Preload equilibrium samples before genesis for the rolling model.
        elapsed = times[selected] - times[window[0]] + (20 - len(window)) * TICK_NS
        return retarget(bits[selected], elapsed // 19, divisor)["next_bits"]

    def job(tips):
        selected = min(tips, key=priority)
        return selected, next_bits(selected)

    counts = [{0: 0}]

    def append(now, miner, tips):
        selected, compact = job(tips)
        i = len(times)
        ancestors = set.union(*(past[j] for j in tips))
        pending = ancestors - past[selected]
        accepted = blue[selected].copy()
        sizes = counts[selected].copy()
        while pending:
            j = min((k for k in pending if not parents[k] & pending), key=priority)
            peers = [a for a in accepted - past[j] if j not in past[a]]
            if len(peers) <= 3 and all(sizes[a] < 3 for a in peers):
                for a in peers:
                    sizes[a] += 1
                sizes[j] = len(peers)
                accepted.add(j)
            pending.remove(j)
        sizes[i] = 0
        counts.append(sizes)
        times.append(now)
        miners.append(miner)
        parents.append(tips)
        paths.append(paths[selected] + [i])
        bits.append(compact)
        height.append(1 + max(height[j] for j in tips))
        past.append(ancestors | {i})
        blue.append(accepted | {i})
        added = blue[i] - blue[selected]
        work_sum.append(work_sum[selected] + sum((SPACE << 64) // (target(bits[j]) + 1) for j in added))
        rows.append((now, miner, sorted(tips), selected, compact, len(accepted), str(work_sum[i])))

    views = [{0} for _ in range(10)]
    known = [{0} for _ in views]
    now = 0

    def receive(recipient, i):
        if not parents[i] <= known[recipient] or i in known[recipient]:
            raise ValueError("invalid delivery order")
        known[recipient].add(i)
        view = views[recipient]
        view.difference_update(parents[i])
        view.add(i)

    warmup, pulse, recovery = phases
    step = 0
    deadline = None
    while step < warmup + pulse + recovery or horizon_ns is not None:
        if horizon_ns is not None and step == warmup + pulse:
            deadline = now + horizon_ns
        capacity = [10] * 10
        if shock and warmup <= step < warmup + pulse:
            capacity = [40] + [10] * 9 if exclusive else [13] * 10
        hazard = -math.log1p(-rng.random())
        draw = rng.random()
        while True:
            while pending_delivery and pending_delivery[0][0] <= now:
                _, i, recipient = heapq.heappop(pending_delivery)
                receive(recipient, i)
            rates = [c * (target(job(view)[1]) + 1) for c, view in zip(capacity, views)]
            total = sum(rates)
            rate = total / (100 * TICK_NS * (target(BASE) + 1))
            arrival = now + max(1, math.ceil(hazard / rate))
            if not pending_delivery or arrival < pending_delivery[0][0]:
                break
            boundary = pending_delivery[0][0]
            hazard -= rate * (boundary - now)
            now = boundary
        if deadline is not None and arrival > deadline:
            break
        now = arrival
        miner = next(m for m in range(10) if draw < sum(rates[:m + 1]) / total)
        append(now, miner, views[miner].copy())
        i = len(times) - 1
        receive(miner, i)
        arrivals = [now] * 10
        if not per_peer:
            lag = latency.randint(delay // 2, delay * 3 // 2) if jitter else delay
            last_delivery = max(now + lag, last_delivery)
        for recipient in range(10):
            if per_peer:
                # Draw for every recipient to preserve pairing across producer changes.
                lag = latency.randint(delay // 2, delay * 3 // 2)
            if recipient == miner:
                continue
            if per_peer:
                parent_ready = max(ready[j][recipient] for j in parents[i])
                arrivals[recipient] = max(now + lag, parent_ready)
                last_delivery = max(last_delivery, arrivals[recipient])
            else:
                arrivals[recipient] = last_delivery
            heapq.heappush(pending_delivery, (arrivals[recipient], i, recipient))
        ready.append(arrivals)
        step += 1
    # Force one observation point after delivery, excluded from arrival statistics.
    tips = set(range(len(times))) - set.union(*parents)
    append(max(last_delivery, deadline or 0) + 1, -1, tips)
    return rows, blue[-1] - {0, len(rows)}


def check_propagation():
    pins = json.loads(FIXTURE.with_name("pulsehash_v1_1_arrivals.json").read_text())
    for ms in (0, 100, 500):
        for exclusive in (False, True):
            merged = reds = owned = total = 0
            elapsed, spans, controls = [], [], []
            for seed in range(4):
                rows, accepted = propagation(seed, ms * 1_000_000, exclusive)
                if seed == 0 and [list(row) for row in rows] != pins.pop(0):
                    raise ValueError("arrival vector mismatch")
                steady, _ = propagation(seed, ms * 1_000_000, False, shock=False)
                for sample, output in ((rows, spans), (steady, controls)):
                    weights = [work(r[4]) for r in sample[:-1]]
                    output.append(round(max(weights) / min(weights), 2))
                merged += sum(len(r[2]) > 1 for r in rows[:-1])
                reds += 76 - len(accepted)
                owned += sum(rows[j-1][1] == 0 for j in accepted if j <= 38)
                total += sum(j <= 38 for j in accepted)
                elapsed.extend(rows[j][0] - rows[j-1][0] for j in range(1, 76))
            if ms == 0 and (merged or reds):
                raise ValueError("instant delivery diverged")
            print(f"work spans={spans} steady={controls}")
            print(f"PASS delay={ms} exclusive={exclusive} merges={merged} reds={reds} "
                  f"early_blue_0={owned}/{total} gaps_ns={min(elapsed)}..{max(elapsed)}")
    if pins:
        raise ValueError("extra arrival vectors")


def stability():
    """Paired capacity pulse and steady control. All counts exclude the drain merge."""
    from statistics import median
    expected = {
        (0, 2): (101.19, 91.902, 16, 24.5, 0, 558.8),
        (0, 4): (14.732, 11.821, 32, 12.5, 0, 584.72),
        (0, 8): (3.31, 3.113, 32, 21.0, 0, 560.27),
        (100, 2): (74.751, 58.987, 8, 17.5, 453, 379.26),
        (100, 4): (8.52, 7.171, 25, 20, 26, 454.3),
        (100, 8): (2.853, 2.664, 32, 25.0, 8, 451.78),
        (500, 2): (37.036, 20.296, 3, 40, 3487, 115.85),
        (500, 4): (6.274, 2.678, 21, 33, 2399, 200.83),
        (500, 8): (1.753, 1.509, 12, 59.5, 1918, 234.76),
    }
    phase = 76
    for ms in (0, 100, 500):
        for divisor in (2, 4, 8):
            spans, steady_spans, recoveries, red, cadence = [], [], [], 0, []
            for seed in range(32):
                args = dict(delay=ms * 1_000_000, exclusive=True, divisor=divisor,
                            phases=(phase, phase, phase))
                rows, accepted = propagation(seed, **args)
                steady, _ = propagation(seed, shock=False, **args)
                if rows[:phase] != steady[:phase] or len(rows) != 3 * phase + 1:
                    raise ValueError("unpaired warmup")
                red += 3 * phase - len(accepted)
                for data, spans_out in ((rows, spans), (steady, steady_spans)):
                    weights = [work(r[4]) for r in data[phase:-1]]
                    spans_out.append(max(weights) / min(weights))
                # First five consecutive arrivals within 10% of matched steady work.
                consecutive = 0
                for offset in range(phase):
                    i = 2 * phase + offset
                    ref = work(steady[i][4])
                    close = abs(work(rows[i][4]) - ref) * 10 <= ref
                    consecutive = consecutive + 1 if close else 0
                    if consecutive == 5:
                        recoveries.append(offset + 1)
                        break
                cadence.append((rows[-2][0] - rows[2 * phase - 1][0]) / (phase * 1e6))
            if ms == 0 and red:
                raise ValueError("unexpected zero-delay red")
            result = (round(median(spans), 3), round(median(steady_spans), 3),
                      len(recoveries), median(recoveries) if recoveries else None,
                      red, round(median(cadence), 2))
            if result != expected[ms, divisor]:
                raise ValueError(f"stability mismatch at {ms} ms, divisor {divisor}: {result}")
            print(f"PASS stability delay={ms} divisor={divisor} summary={result}", flush=True)


def timed_return(rows, steady, cut, horizon_ns=None):
    """Compare most recent discovered work on a shared post-pulse time axis."""
    def changes(data):
        start = data[cut - 1][0]
        return {r[0] - start: work(r[4]) for r in data[cut - 1:-1]}

    left, right = changes(rows), changes(steady)
    end = min(max(left), max(right)) if horizon_ns is None else horizon_ns
    since = None
    a, b = left[0], right[0]
    for t in sorted(left.keys() | right.keys() | {end}):
        if t > end:
            break
        if since is not None and t - since >= 5 * TICK_NS:
            return since + 5 * TICK_NS
        a, b = left.get(t, a), right.get(t, b)
        if abs(a - b) * 10 > b:
            since = None
        elif since is None:
            since = t
    return None


def jitter_runs():
    from statistics import median
    pins = json.loads(FIXTURE.with_name("pulsehash_v1_1_jitter.json").read_text())
    expected = {
        (100, 2): (544.54, 471, 7, 11.25, 23.86),
        (100, 4): (558.69, 34, 14, 17.61, 32.91),
        (100, 8): (544.42, 10, 30, 20.01, 32.67),
        (500, 2): (589.58, 3682, 1, 8.78, 9.15),
        (500, 4): (616.58, 2604, 3, 10.67, 12.04),
        (500, 8): (615.79, 2101, 3, 15.29, 11.14),
    }
    for ms in (100, 500):
        for divisor in (2, 4, 8):
            gaps, returns, red, horizons = [], [], 0, []
            for seed in range(32, 64):
                args = dict(seed=seed, delay=ms * 1_000_000, exclusive=True, divisor=divisor,
                            phases=(76, 76, 76), jitter=True)
                rows, accepted = propagation(**args)
                steady, _ = propagation(**args, shock=False)
                if seed == 32:
                    short, _ = propagation(**dict(args, phases=(38, 38, 38)))
                    if [divisor, list(map(list, short))] != pins.pop(0):
                        raise ValueError("jitter pin mismatch")
                if rows[:76] != steady[:76]:
                    raise ValueError("unpaired jitter warmup")
                red += 228 - len(accepted)
                index = rows[-1][3]
                spine = []
                while index > 152:
                    spine.append(rows[index - 1][0])
                    index = rows[index - 1][3]
                if len(spine) < 2:
                    raise ValueError("insufficient spine")
                gaps.append((spine[0] - spine[-1]) / (len(spine) - 1) / 1e6)
                horizons.append(min(d[-2][0] - d[151][0] for d in (rows, steady)) / 1e9)
                completion = timed_return(rows, steady, 152)
                if completion is not None:
                    returns.append(completion / 1e9)
            summary = (round(median(gaps), 2), red, len(returns),
                       round(median(returns), 2) if returns else None, round(median(horizons), 2))
            if summary != expected[ms, divisor]:
                raise ValueError(f"jitter mismatch at {ms} ms, divisor {divisor}: {summary}")
            print(f"PASS jitter ms={ms} divisor={divisor} summary={summary}", flush=True)
    if pins:
        raise ValueError("extra jitter traces")


def fixed_horizon_runs():
    from statistics import median
    pins = json.loads(FIXTURE.with_name("pulsehash_v1_1_peer_views.json").read_text())
    # Last observed work holds through the common endpoint, including quiet gaps.
    quiet = [(0, None, None, None, BASE), (4_000_000_000,)]
    for endpoint, expected in ((2_499_999_999, None), (2_500_000_000, 2_500_000_000)):
        if timed_return(quiet, quiet, 1, endpoint) != expected:
            raise ValueError("fixed endpoint dwell mismatch")
    expected_counts = {
        (100, False, 2): (0, 4, 565.73, 16, 76.5),
        (100, False, 4): (2, 3, 554.47, 16, 65.5),
        (100, False, 8): (9, 13, 543.16, 16, 64.5),
        (100, True, 2): (1, 3, 536.83, 16, 84.0),
        (100, True, 4): (2, 5, 557.29, 16, 66.5),
        (100, True, 8): (9, 13, 541.23, 16, 64.0),
        (500, False, 2): (1, 1, 518.23, 16, 230.0),
        (500, False, 4): (1, 2, 537.04, 16, 178.0),
        (500, False, 8): (0, 10, 569.47, 16, 152.5),
        (500, True, 2): (0, 0, 493.18, 16, 223.5),
        (500, True, 4): (4, 6, 526.46, 16, 169.5),
        (500, True, 8): (0, 12, 549.93, 16, 139.0),
    }
    h = 30_000_000_000
    for ms in (100, 500):
        for peer in (False, True):
            for divisor in (2, 4, 8):
                count10 = count30 = 0
                gaps, samples = [], []
                for seed in range(64, 80):
                    args = dict(seed=seed, delay=ms * 1_000_000, exclusive=True, divisor=divisor,
                                phases=(76, 76, 0), jitter=True, per_peer=peer, horizon_ns=h)
                    rows, _ = propagation(**args)
                    steady, _ = propagation(**args, shock=False)
                    if seed == 64 and peer:
                        short, _ = propagation(**dict(args, phases=(20, 20, 0), horizon_ns=3_000_000_000))
                        if [divisor, list(map(list, short))] != pins.pop(0):
                            raise ValueError("peer trace mismatch")
                    if rows[:76] != steady[:76]:
                        raise ValueError("fixed-horizon warmup differs")
                    for trace in (rows, steady):
                        end = trace[151][0] + h
                        if not trace[-2][0] <= end < trace[-1][0]:
                            raise ValueError("incorrect time cutoff")
                    finish = timed_return(rows, steady, 152, h)
                    if finish is not None:
                        count10 += int(finish <= h // 3)
                        count30 += 1
                    index = rows[-1][3]
                    spine = []
                    while index > 152:
                        spine.append(rows[index - 1][0])
                        index = rows[index - 1][3]
                    if len(spine) >= 2:
                        gaps.append((spine[0] - spine[-1]) / (len(spine) - 1) / 1e6)
                    samples.append(len(rows) - 153)
                result = count10, count30, round(median(gaps), 2), len(gaps), median(samples)
                if result != expected_counts[ms, peer, divisor]:
                    raise ValueError(f"fixed horizon mismatch: {result}")
                print(f"PASS horizon ms={ms} peer={peer} divisor={divisor} summary={result}", flush=True)
    if pins:
        raise ValueError("unused peer traces")


def check_matrix_pair():
    # Fixed intermediate S inputs from #1631. No header or nonce preimages are known.
    matrix = chain_matrix("pulsedag-v3-pulsehash-test")
    expected = "b17b16e47f1caa653d24a023ac0d05c620486966d93c904d80f6314632156b7d"
    for stage in ("925835d64d2e99460f0793108f3f36f5126b4b55fb1fa26ea3d403650037484e",
                  "925834d64d2e99460f0793108f3f36f5126b4b55fb1fa26ea3d403650037484e"):
        nibbles = [int(c, 16) for c in stage]
        quantized = [sum(a*b for a, b in zip(row, nibbles)) // 1024 for row in matrix]
        mask = int("".join(format(v, "x") for v in quantized), 16)
        if int(stage, 16) ^ mask != int(expected, 16):
            raise ValueError("matrix intermediate pin mismatch")
    final = turboshake256(0x13, bytes.fromhex(expected), 32).hex()
    if final != "2dfc611cf8166a2af86336d7f06b22ca45e8ce08ab22858a2ef4522399a2ced8":
        raise ValueError("final stage mismatch")
    print("PASS #1631 fixed inner pair on arbitrary S inputs only")


def check():
    check_matrix_pair()
    check_restarts()
    check_concentration()
    check_propagation()
    stability()
    jitter_runs()
    fixed_horizon_runs()
    if windows() != json.loads(FIXTURE.read_text(encoding="utf-8")):
        raise ValueError("retarget vector mismatch")
    pins = {POW_LIMIT_BITS: 2, 0x1F7FFFFF: 512, 0x1E7FFFFF: 131072,
            BASE: 4295032833, MIN_TARGET_BITS: 1 << 255}
    if {b: work(b) for b in pins} != pins:
        raise ValueError("exact work mismatch")
    if grover(0, 4, 1) != 0 or not math.isclose(grover(1, 4, 1), 1):
        raise ValueError("small-domain search check failed")
    if not math.isclose(search(0x19010000)[2], 1 - math.exp(-1)):
        raise ValueError("finite nonce-space check failed")
    if not math.isclose(search(MIN_TARGET_BITS)[2], 2 ** -191, rel_tol=1e-13, abs_tol=0):
        raise ValueError("sparse target check failed")
    for value in (0, 1, 0x2100FFFF, 0x20800000, -1, 1 << 32, True):
        try:
            target(value)
        except ValueError:
            continue
        raise ValueError("invalid bits accepted")
    print("PASS 13 windows, 5 exact work pins, malformed bits, small and sparse search checks")


def main():
    check()
    print("bits         p          mean_hits     Pr(any)     density_peak_iterations")
    for bits in (POW_LIMIT_BITS, 0x1F7FFFFF, BASE, 0x1B00FFFF, 0x19010000, MIN_TARGET_BITS):
        p, mean, any_hit, peak = search(bits)
        print(f"{bits:#010x} {p:.7g} {mean:.7g} {any_hit:.7g} {peak}")
    p, mean, _, peak = search(BASE)
    for ms in (5, 50, 500):
        print(f"{ms} ms: {peak * 1000 / ms:.0f} complete iterations/s to reach density peak")
    # Explicitly hypothetical, one measurement on each independent template.
    for j in (50, 500, 5000):
        q = grover(round(mean), NONCES, j)
        classical = -math.expm1(j * math.log1p(-p))
        print(f"j={j} q={q:.7g} classical={classical:.7g} q4={1-(1-q)**4:.7g} "
              f"break_even_cost_ratio={q / (j * p):.7g}")
    for row in windows():
        print(f"{row['bits']:#010x} {row['interval_ns']} ns -> {row['next_bits']:#010x}, "
              f"{row['multiplier_bps']} bps, work {row['work_after']}")


if __name__ == "__main__":
    main()
