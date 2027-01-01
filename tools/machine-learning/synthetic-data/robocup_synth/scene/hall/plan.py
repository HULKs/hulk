"""Sample a serializable convention hall around an existing field layout."""

import numpy as np
from numpy.random import Generator

from ...assets import Lookup
from ...fields import FIELDS
from ...records import SPLITS
from .furniture import furnish
from .structure import CELL, OUT, RING, Structure

ORDER = ("trade", "columns", "tent") * 2 + ("trade", "columns")


def _outline(kind: str, field: str, rng: Generator) -> tuple[list, list, int]:
    """Pack adjacent fields on separate sides, then snap to the roof grid."""
    extent = np.array(FIELDS[field].extent)
    counts = {
        "trade": (1, 2, 3),
        "columns": (1, 1, 2),
        "tent": (0, 0, int(field == "small")),
    }
    n = counts[kind][rng.integers(3)]
    sides = (
        ["x+"] if kind == "tent" else list(OUT)[: 2 if field == "large" else 4]
    )
    low, high = -extent - RING, extent + RING
    neighbours = []
    for side in rng.permutation(sides)[:n]:
        normal = np.array(OUT[side])
        distance = 2 * extent + RING + rng.uniform(1.9, 3.4) + 0.85
        slide = rng.uniform(-1.5, 1.5)
        center = [
            round(float(v), 3)
            for v in normal * distance + abs(normal[::-1]) * slide
        ]
        neighbours.append(center)
        low = np.minimum(low, center - extent - 2)
        high = np.maximum(high, center + extent + 2)
    detail_seed = int(rng.integers(2**31))
    room = (1.2, 3.0) if kind == "tent" else (3.4, 8.0)
    low -= rng.uniform(*room, 2)
    high += rng.uniform(*room, 2)
    if kind == "tent":
        # The ridge should meet a whole number of sheets on each side.
        high[1] = low[1] + np.ceil((high[1] - low[1]) / (2 * CELL)) * 2 * CELL
    size = np.ceil((high - low) / CELL) * CELL
    corner = (low + high) / 2 - size / 2
    return (
        neighbours,
        [round(float(v), 3) for v in (*corner, *(corner + size))],
        detail_seed,
    )


def _style(kind: str, rng: Generator) -> dict:
    def pick(**weights: float) -> str:
        p = np.array(list(weights.values()), float)
        return str(rng.choice(list(weights), p=p / p.sum()))

    def height(a: float, b: float) -> float:
        return round(float(rng.uniform(a, b)), 2)

    if kind == "trade":
        return {
            "levels": 2,
            "level_height": height(3.9, 4.9),
            "wall": pick(concrete=3, panel=2, block=2),
            "wall_upper": pick(panel=3, concrete=1),
            "floor": pick(dark=5, grey=3, carpet=1),
            "roof": "dark",
            "truss": pick(dark=2, grey=3),
            "truss_every": int(rng.choice([1, 2])),
            "lamp": pick(linear=5, highbay=2),
            "lamp_step": float(rng.choice([2.0, 2.67, 4.0])),
            "services": pick(duct=2, tray=1, both=2),
            "rig": rng.random() < 0.6,
            "pillars": "steel" if rng.random() < 0.5 else None,
            "day_side": str(rng.choice(list(OUT))),
            "day_kind": pick(band=3, gate=3, none=4),
        }
    if kind == "columns":
        return {
            "levels": 2,
            "level_height": height(3.2, 4.4),
            "wall": pick(white=5, block=1),
            "wall_upper": "white",
            "floor": pick(concrete=5, grey=2, wood=1),
            "roof": pick(white=3, grid=1),
            "truss": pick(white=2, steel=2, concrete=2),
            "truss_every": 2,
            "lamp": pick(panel=3, highbay=2, linear=1),
            "lamp_step": 4.0,
            "services": pick(duct=2, none=2),
            "rig": rng.random() < 0.15,
            "pillars": pick(dark=3, round=2),
            "day_side": str(rng.choice(list(OUT))),
            "day_kind": pick(glass=4, band=2, none=3),
        }
    return {
        "levels": 1,
        "level_height": height(4.4, 5.6),
        "wall": "tent",
        "wall_upper": "tent",
        "floor": pick(wood=2, grey=2, carpet=2),
        "roof": "tent",
        "truss": "tent",
        "truss_every": 1,
        "lamp": "flood",
        "lamp_step": 8.0,
        "services": "none",
        "rig": False,
        "pillars": None,
        "day_side": str(rng.choice(["y-", "y+"])),
        "day_kind": "open",
    }


def _fit(row: list, kit: np.ndarray, rng: Generator) -> None:
    """Dress blank ground-floor bays, leaving both corners clear."""
    i = 1
    while i < len(row) - 1:
        if row[i] != "plain" or rng.random() < 0.3:
            i += 1
            continue
        key = str(rng.choice(kit))
        if key == "stall" and row[i - 1] == "stall":
            i += 1
            continue
        run = 1 if key == "stall" else rng.integers(1, 5)
        stop = min(i + run, len(row) - 1)
        while i < stop and row[i] == "plain":
            row[i] = key
            i += 1


def _walls(room: Structure, rng: Generator) -> dict:
    """One fitting per bay, starting at ground level. See Structure.walls."""
    h = room.h
    fittings = np.random.default_rng([h["seed"], 18])
    trim = ["drape", "stall"] if room.tent else ["drape", "workshop", "stall"]
    kit = fittings.choice(trim, 2, replace=False)
    weights = (
        {"plain": 9, "door": 0.6}
        if room.tent
        else {
            "plain": 5,
            "base_rail": 2,
            "base_service": 2,
            "door": 1.6,
            "gate_closed": 0.8,
        }
    )
    p = np.array(list(weights.values()), float)
    walls = {}
    for side, (_, v) in OUT.items():
        n = room.nx if v else room.ny
        rows = [rng.choice(list(weights), size=n, p=p / p.sum()).tolist()]
        if not room.tent:
            rows.append(["plain"] * n)
        if side == h["day_side"]:
            match h["day_kind"]:
                case "open":
                    rows[0] = ["open"] * n
                case "glass":
                    for row in rows:
                        start = int(rng.integers(max(1, n // 3)))
                        stop = min(n, max(start + 3, n - start))
                        row[start:stop] = ["window_glass"] * (stop - start)
                case "band":
                    rows[-1] = ["window_band"] * n
                case "gate":
                    for i in rng.permutation(n)[: 1 + n // 6]:
                        rows[0][i] = "gate_open"
        _fit(rows[0], kit, fittings)
        walls[side] = rows
    return walls


def _perimeter(layout: dict, room: Structure, rng: Generator) -> None:
    """Retain stock fences on selected sides and open gaps in board rows."""
    weights = (
        {"fence": 9, "belt": 2, "road": 1}
        if room.tent
        else {"fence": 6, "open": 2, "belt": 2, "road": 1}
    )
    p = np.array(list(weights.values()), float)
    kinds = rng.choice(list(weights), size=4, p=p / p.sum()).tolist()
    room.h["perimeter"] = kinds
    gaps = np.random.default_rng([room.h["seed"], 15])
    none, bare, gap = (0.05, 0.15, 0.1) if room.tent else (0.2, 0.35, 0.15)
    empty = gaps.random() < none
    omitted = (gaps.random(4) < bare) | empty
    kept = []
    for prop in layout["instances"]:
        side = prop["side"]
        if prop["kind"] == "fence" and kinds[side] != "fence":
            continue
        if prop["kind"] == "board" and (omitted[side] or gaps.random() < gap):
            continue
        kept.append(prop)
    layout["instances"] = kept


def plan_hall(
    layout: dict, seed: int, skies: list[str], record: Lookup
) -> None:
    """Update instances in place, then attach the complete hall plan.

    The input layout holds field, split, variant and placed surround instances.
    Supply a verified Blender asset record lookup shared with the mesh builder.
    """
    field, variant = layout["field"], layout["variant"]
    size = list(FIELDS).index(field)
    split = SPLITS.index(layout["split"])
    rng = np.random.default_rng([seed, 1187, size, split, variant])
    kind = ORDER[(variant + 3 * size + 5 * split) % len(ORDER)]
    neighbours, rect, detail_seed = _outline(kind, field, rng)
    hall = dict(
        version=1,
        type=kind,
        field=field,
        seed=detail_seed,
        rect=rect,
        neighbours=neighbours,
        **_style(kind, rng),
    )
    if hall["roof"] == "grid":
        hall.update(services="none", lamp="panel")
    if hall["day_kind"] == "none":
        hall["day_side"] = None
    room = Structure(hall)
    hall["walls"] = _walls(room, rng)
    choices = [s for s in skies if "stadium" not in s]
    sky = np.random.default_rng([hall["seed"], 14])
    hall["sky"] = str(sky.choice(choices)) if choices else None
    _perimeter(layout, room, rng)
    hall["structure"] = room.obstacles(record)
    layout["hall"] = hall
    furnish(layout, room, record, rng)
