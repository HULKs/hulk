"""Allocate the whole population before placing the first player."""

from collections import defaultdict
from collections.abc import Iterator
from dataclasses import replace
from itertools import cycle

import numpy as np

from ..fields import FIELDS
from ..recipe import FIELD_STRIDE, Allocation, Captured
from ..records import SPLITS, Condition, Frame

TEAM_SIZES = {
    "small": {2: 30, 3: 28, 5: 42},
    "medium": {2: 30, 3: 10.5, 5: 42, 7: 17.5},
    "large": {2: 30, 3: 7, 5: 31.5, 7: 17.5, 11: 14},
}
PLAYS = {
    "open_play": 40,
    "pass": 15,
    "shot": 15,
    "contest": 10,
    "restart": 5,
    "quiet": 15,
}
TARGETS = {"goal_mouth": 6, "sideline": 6, "small_ball_near_feet": 8}
LIGHTS = {"ordinary": 70, "challenging": 20, "harsh": 10}
PAINT = {"spray": 50, "tape": 20, "carpet_fibers": 15, "carpet_print": 15}
TURF = {
    "k1_dark": (0.40, 0.40, 0.12),
    "k1_deep": (0.52, 0.50, 0.10),
    "k1_olive": (0.42, 0.44, 0.08),
    "k1_lush": (0.45, 0.52, 0.03),
}
SKIES = (
    "orlando_stadium",
    "stadium_01",
    "suburban_football_field",
    "suburban_soccer_park",
)
MODES = {"positive": 74, "no_ball": 8, "no_robots": 15, "background": 3}
BATCH_SIZE = 4
# Native scene loading dominates when a batch includes a Gaussian field.
CAPTURE_BATCH_SIZE = 12
RARE_POSES = ("falling", "lying", "getting_up", "random")
CROWD_DENSITY = 0.8


def pose_weights(role: str) -> dict[str, int]:
    """Only kickers have a ball contact. Substitutes stay by the sideline."""
    match role:
        case "kicker":
            return {"kicking": 100}
        case "substitute":
            return {"standing": 15, "lying": 3}
        case "goalkeeper":
            return {
                "standing": 50,
                "walking": 40,
                "falling": 2,
                "lying": 1,
                "getting_up": 2,
            }
        case _:
            return {
                "standing": 30,
                "walking": 52,
                "falling": 2,
                "lying": 1,
                "getting_up": 2,
                "random": 1,
            }


def rare_minimum(eligible: int) -> int:
    """Reserve one percent per family before opponent substitutions."""
    return (eligible + 50) // 100


def shoe_pairs(count: int) -> int:
    """Two percent of slots per split get a matched no-ball partner."""
    return (2 * count + 50) // 100


def shoe_matches(batch: list[Frame]) -> dict[str, Frame]:
    """Prefer a partner from the same condition within each layout."""
    needed = shoe_pairs(len(batch))
    if not needed:
        return {}
    slots = sorted(batch, key=lambda f: f.index)
    np.random.default_rng([slots[0].seed, 715]).shuffle(slots)
    negatives = defaultdict(list)
    sources = []
    for f in slots:
        if f.mode == "no_ball":
            negatives[f.condition.layout].append(f)
        elif (
            f.mode == "positive"
            and not f.target
            and not f.close_play
            and f.template in ("open_play", "quiet", "contest")
        ):
            sources.append(f)
    pairs = {}
    if slots[0].condition.venue == "capture":
        sources.sort(key=lambda f: f.template != "quiet")
    for f in sources:
        options = negatives[f.condition.layout]
        if options:
            partner = min(options, key=lambda g: g.condition != f.condition)
            pairs[f.name] = partner
            options.remove(partner)
            if len(pairs) == needed:
                return pairs
    return pairs


def _reserve(batch: list[Frame], asset: str) -> list[Frame]:
    """Fill shortfalls using ordinary slots, preserving all targeted cases."""
    pairs = shoe_matches(batch)
    missing = shoe_pairs(len(batch)) - len(pairs)
    if not missing:
        return batch
    used = set(pairs) | {f.name for f in pairs.values()}
    spare = defaultdict(list)
    for i, f in enumerate(batch):
        if not f.target and f.name not in used:
            spare[f.condition.layout].append(i)
    for options in spare.values():
        while len(options) >= 2:
            i, j = options.pop(), options.pop()
            f = batch[i]
            batch[i] = replace(
                f,
                mode="positive",
                template="quiet",
                team_size=max(3, f.team_size),
                ball_asset=f.ball_asset or asset,
            )
            batch[j] = replace(
                batch[j], mode="no_ball", template="quiet", ball_asset=None
            )
            missing -= 1
            if not missing:
                return batch
    raise ValueError(batch[0].group)


def quotas(
    weights: dict[str, int], count: int, *, cover: bool = True
) -> list[str]:
    """Reserve each rare case when possible, then use largest remainders."""
    reserved = list(weights) if cover and count >= len(weights) else []
    remaining = count - len(reserved)
    total = sum(weights.values())
    shares = {
        key: divmod(weight * remaining, total)
        for key, weight in weights.items()
    }
    ranked = sorted(shares, key=lambda key: -shares[key][1])
    extra = ranked[: remaining - sum(whole for whole, _ in shares.values())]
    return reserved + [
        name
        for name in weights
        for _ in range(shares[name][0] + (name in extra))
    ]


def _conditions(
    allocation: Allocation, division: int, split: int, size: int
) -> list[Condition]:
    limit = (
        CAPTURE_BATCH_SIZE
        if isinstance(allocation.venue, Captured)
        else BATCH_SIZE
    )
    count = (size + limit - 1) // limit
    seed = allocation.seed
    if isinstance(allocation.venue, Captured):
        conditions = []
        for slot in range(count):
            appearance = seed + division * 10**12 + slot
            scuff = np.random.default_rng([appearance, 7200])
            conditions.append(
                Condition(
                    "capture",
                    appearance,
                    "ordinary",
                    "captured",
                    "",
                    "captured",
                    0.0,
                    float(scuff.uniform(0, 0.2)) if slot % 3 else 0.0,
                )
            )
        return conditions
    # Keep lighting, paint, colour and sky on independent random streams.
    lights = quotas(LIGHTS, count)
    paint = quotas(PAINT, count)
    np.random.default_rng([seed, 7102, division, split]).shuffle(lights)
    np.random.default_rng([seed, 7119]).shuffle(paint)
    conditions = []
    for slot in range(count):
        block, phase = divmod(slot, 4)
        if not phase:
            palettes = np.random.default_rng([seed, block, 7106]).permutation(
                list(TURF)
            )
            skies = np.random.default_rng([seed, block, 7121]).permutation(
                SKIES
            )
        appearance = seed + division * 10**12 + split * 10**9 + slot
        # Cover the full wear range even in short validation splits.
        fade = (0, 0.25, 0.6, 0.9, 1)
        wear = np.random.default_rng([appearance, 7118])
        scuff = np.random.default_rng([appearance, 7200])
        sky = str(skies[phase])
        # Direct beams need a sun in the stadium panorama.
        if (
            allocation.venue == "stadium"
            and lights[slot] != "ordinary"
            and sky not in SKIES[:2]
        ):
            sky = "stadium_01" if lights[slot] == "harsh" else "orlando_stadium"
        conditions.append(
            Condition(
                allocation.venue,
                appearance,
                lights[slot],
                str(palettes[phase]),
                sky,
                paint[slot],
                float(wear.uniform(fade[phase], fade[phase + 1])),
                float(scuff.uniform(0, 0.2)) if slot % 3 else 0.0,
            )
        )
    return conditions


def _draw(seed: int, division: str, *, measured: bool) -> tuple[str, int, int]:
    rng = np.random.default_rng([seed, 101])
    mode = str(rng.choice(list(MODES), p=np.array(list(MODES.values())) / 100))
    sizes = TEAM_SIZES[division]
    if measured:
        # Two-a-side drills require the procedural surround.
        sizes = {n: weight for n, weight in sizes.items() if n != 2}
    size = int(
        rng.choice(
            list(sizes), p=np.array(list(sizes.values())) / sum(sizes.values())
        )
    )
    return mode, size, int(rng.choice([-1, 1]))


def _template(play: str, mode: str, size: int, target: str | None) -> str:
    if mode != "positive":
        return "quiet"
    if target:
        return "pass" if target == "small_ball_near_feet" else "open_play"
    if size == 2 and play in ("quiet", "open_play"):
        return "contest"
    return play


def _measured_targets(
    positive: list[int], cases: list[str], plays: list[str]
) -> dict[int, str]:
    """Request ankle views on passes and edge views on open play first."""
    available = defaultdict(list)
    for i in positive:
        available[plays[i]].append(i)
    requested = {}
    remaining = []
    for case in cases:
        template = "pass" if case == "small_ball_near_feet" else "open_play"
        if available[template]:
            requested[available[template].pop()] = case
        else:
            remaining.append(case)
    spare = (i for i in positive if i not in requested)
    requested.update(zip(spare, remaining, strict=False))
    return requested


def _division(
    allocation: Allocation, division: str, offset: int
) -> list[Frame]:
    seed, count = allocation.seed, allocation.per_field
    first = seed + offset * FIELD_STRIDE
    measured = isinstance(allocation.venue, Captured)
    draws = [
        _draw(first + index, division, measured=measured)
        for index in range(count)
    ]
    players = [
        i
        for i, (mode, _, _) in enumerate(draws)
        if mode in ("positive", "no_ball")
    ]
    opponents = quotas({"K1": 90, "T1": 3, "T2": 7}, len(players), cover=False)
    np.random.default_rng([first, 711]).shuffle(opponents)
    teams = dict(zip(players, opponents, strict=True))
    plays = sorted(quotas(PLAYS, count), key=list(PLAYS).index)
    np.random.default_rng([seed + offset, 105]).shuffle(plays)
    ranks = np.random.default_rng(seed + offset).permutation(count)
    cuts = [] if measured else [int(count * 0.8), int(count * 0.9)]
    splits = np.split(np.argsort(ranks), cuts)
    frames = []
    for s, indices in enumerate(splits):
        conditions = _conditions(allocation, offset, s, len(indices))
        positive = [int(i) for i in indices if draws[i][0] == "positive"]
        np.random.default_rng([seed, 112, offset, s]).shuffle(positive)
        targets = quotas({"ordinary": 80, **TARGETS}, len(indices))
        cases = [case for case in targets if case != "ordinary"]
        if len(cases) > len(positive):
            cases = quotas(TARGETS, len(positive))
        requested = (
            _measured_targets(positive, cases, plays)
            if isinstance(allocation.venue, Captured)
            else dict(zip(positive, cases, strict=False))
        )
        order = np.random.default_rng([seed, offset, s, 105]).permutation(
            allocation.balls
        )
        balls = cycle(order)
        batch = []
        for position, raw in enumerate(indices):
            index = int(raw)
            mode, size, direction = draws[index]
            target = requested.get(index)
            batch.append(
                Frame(
                    allocation.name,
                    division,
                    index,
                    first + index,
                    SPLITS[s],
                    conditions[position % len(conditions)],
                    mode,
                    _template(plays[index], mode, size, target),
                    size,
                    direction,
                    teams.get(index, "K1"),
                    None
                    if mode in ("no_ball", "background")
                    else str(next(balls)),
                    target,
                )
            )
        frames.extend(_reserve(batch, allocation.balls[0]))
    return sorted(frames, key=lambda frame: frame.index)


def frames(allocation: Allocation) -> Iterator[Frame]:
    """Yield stable slots in field order, independent of workers and devices."""
    venue = allocation.venue
    for offset, division in enumerate(FIELDS):
        if not isinstance(venue, Captured) or division == venue.division:
            yield from _division(allocation, division, offset)
