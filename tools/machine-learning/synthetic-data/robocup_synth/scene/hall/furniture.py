"""Furnish outward from the pitch, reserving standing room before stalls."""

from collections.abc import Callable
from dataclasses import dataclass
from math import cos, pi, sin

import numpy as np
from numpy.random import Generator

from ...assets import Lookup
from ...clothing.cast import SEAT
from ...fields import FIELDS
from .floor import GROUND, STEP, floor_for, footprint
from .structure import OUT, RING, YAW, Structure

INNER = {
    "cables_0": 3,
    "cables_1": 3,
    "cables_2": 3,
    "water": 2,
    "crates": 1.5,
    "flight_case_2": 1.5,
    "flight_case_0": 1,
    "boxes_0": 1,
    "speaker": 1.5,
    "rollup_0": 1,
    "rollup_1": 1,
    "rollup_2": 1,
    "case_2": 2,
    "bag_2": 2,
    "extinguisher": 1.5,
    "tripod_0": 1,
}
WALL = {
    "flight_case_0": 3,
    "flight_case_1": 3,
    "chair_stack": 2,
    "boxes_1": 2,
    "crates": 2,
    "bin": 2,
    "table_1": 1.5,
    "rollup_1": 1,
    "rollup_2": 1,
    "sponsor_wall_2": 0.8,
    "plant": 0.8,
    "bench": 1.5,
    "extinguisher": 1,
    "water": 1,
}
STORAGE = [
    "flight_case_0",
    "flight_case_1",
    "flight_case_2",
    "boxes_0",
    "boxes_1",
    "chair_stack",
    "crates",
    "bin",
]
NEAR = RING + 1.75


@dataclass(frozen=True)
class Side:
    name: str
    half: float
    depth: float
    center: tuple = (0, 0)

    @property
    def yaw(self) -> float:
        return YAW[self.name]

    def at(self, along: float, outward: float) -> tuple[float, float]:
        """Along the touchline and out from the edge of the protected area."""
        c, s = cos(self.yaw), sin(self.yaw)
        d = self.depth + outward
        x, y = self.center
        return x + c * along + s * d, y + s * along - c * d

    def band(self, a: float, b: float, start: float, end: float) -> np.ndarray:
        return np.array(
            [
                self.at(a, end),
                self.at(b, end),
                self.at(b, start),
                self.at(a, start),
            ]
        )


class Furniture:
    def __init__(self, layout: dict, record: Lookup, rng: Generator) -> None:
        self.plan = layout["hall"]
        extent = FIELDS[layout["field"]].extent
        self.rng = rng
        self.record = record
        self.floor = floor_for(layout, record, building=True)
        self.sides = [
            Side(name, *(extent if v else extent[::-1]))
            for name, (_, v) in OUT.items()
        ]
        self.placed: list[list] = []
        self.spaces: list[dict] = []
        self.screens: list[list] = []
        self.triangles = 0

    def pick(self, **weights: float) -> str:
        p = np.array(list(weights.values()), float)
        return str(self.rng.choice(list(weights), p=p / p.sum()))

    def put(self, name: str, xy: tuple, yaw: float, gap: float = 0.06) -> bool:
        item = self.record(name)
        if self.triangles + item.triangles > 160_000:
            return False
        box = footprint(item.bounds, xy, yaw)
        if not self.floor.free(box, gap, edge=gap + 0.06):
            return False
        if not name.startswith(("cables", "floor_tape")):
            self.floor.take(box)
        self.triangles += item.triangles
        self.placed.append(
            [
                name,
                round(float(xy[0]), 3),
                round(float(xy[1]), 3),
                round(float(yaw), 4),
            ]
        )
        if name == "screen_stand":
            self.screens.append([int(self.rng.integers(4)), *xy, yaw])
        return True

    def route_cables(self) -> None:
        """Fit power strips around fixed furniture without moving the stalls.

        A flat cable run can pass under a desk. Assemblies with sockets need
        their own floor space. Try the original spot first, then nearby rings.
        """
        angles = np.arange(16) * pi / 8
        directions = np.column_stack((np.cos(angles), np.sin(angles)))
        for item in self.placed.copy():
            name, x, y, yaw = item
            if not name.startswith("cables"):
                continue
            asset = self.record(name)
            if asset.bounds[1][2] <= STEP:
                continue
            box = footprint(asset.bounds, (x, y), yaw)
            if self.floor.free(box, 0.001):
                self.floor.take(box)
                continue
            offsets = np.arange(0.1, 3.1, 0.1)[:, None, None] * directions
            for delta in offsets.reshape(-1, 2).round(3):
                if self.floor.free(box + delta, 0.02, edge=0.08):
                    item[1:3] = np.round(np.add((x, y), delta), 3).tolist()
                    self.floor.take(box + delta)
                    break
            else:
                self.placed.remove(item)
                self.triangles -= asset.triangles

    def goal_backs(self) -> None:
        rng = self.rng
        chance = {"tent": 0.6, "trade": 0.2, "columns": 0.25}[self.plan["type"]]
        for side in self.sides[2:]:
            if rng.random() > chance:
                continue
            distance = rng.uniform(1.75, 2.2)
            count = int(min(5, (2 * side.half - 0.5) // 3.05))
            design = rng.integers(4)
            for i in range(count):
                art = (design + i * (1 + design % 2)) % 4
                spot = side.at((i - (count - 1) / 2) * 3.05, distance)
                self.put(f"sponsor_wall_{art}", spot, side.yaw, 0)

    def inner(self) -> None:
        rng = self.rng
        officials, team = self.sides[:2]
        half = officials.half
        if rng.random() < 0.6:
            x = rng.choice([-1, 1]) * rng.uniform(2.6, half - 1)
            self.put(
                "screen_stand", officials.at(x, rng.uniform(2.6, 3.8)), 0.0
            )
        for side in self.sides:
            reach = side.half + 2.5
            for _ in range(rng.integers(5, 9)):
                name = self.pick(
                    **INNER,
                    gantry=1.2 if side.name in ("y+", "x-") else 0.2,
                    bench=1.5 if side == team else 0,
                    bin=1,
                )
                along = rng.uniform(-reach, reach)
                turn = rng.normal(0, 0.25)
                if name.startswith(("cables", "bag")):
                    turn = rng.uniform(-pi, pi)
                low = 0.95 if name.startswith("cables") else 1.5
                self.put(
                    name, side.at(along, rng.uniform(low, 4)), side.yaw + turn
                )
        x = rng.uniform(-1, 1)
        if rng.random() < 0.7:
            for i in range(3):
                self.put("cable_cover", officials.at(x, 2.65 + i), pi / 2, 0)
        self.put("cables_1", officials.at(x + 0.4, 2.3), 1.2)
        for along in (-half * 0.5, half * 0.45):
            self.put("bench", team.at(along, rng.uniform(3.6, 4)), team.yaw)

    def perimeter(self) -> None:
        rng = self.rng
        for side, kind in zip(self.sides, self.plan["perimeter"], strict=True):
            if kind not in ("belt", "road"):
                continue
            road = kind == "road"
            name, step = (
                ("road_barrier_0", 1.24) if road else ("barrier_0", 1.36)
            )
            half = side.half + 3.6
            for i in range(int(2 * half / step)):
                if rng.random() < 0.06:
                    continue
                if road and i % 2:
                    name = f"road_barrier_{rng.integers(2)}"
                spot = side.at(-half + (i + 0.5) * step, 4.75)
                self.put(
                    name, spot, side.yaw + (rng.normal(0, 0.03) if road else 0)
                )

    def neighbour(self, center: list) -> None:
        rng = self.rng
        sides = [
            Side(s.name, s.half, s.depth, tuple(center)) for s in self.sides
        ]
        for side in sides:
            along = -side.half + 1.2
            while along < side.half - 0.8:
                if rng.random() < 0.72:
                    self.put(
                        f"board_{rng.integers(8)}",
                        side.at(along, 0.30),
                        side.yaw,
                        0,
                    )
                along += 1.95
        side = sides[rng.integers(2)]
        for along in (-0.8, 0.8):
            spot = side.at(along, 1.05)
            box = footprint(self.record("table_2").bounds, spot, side.yaw)
            if self.floor.free(box, 0.06, edge=0.12):
                self.put(f"table_{rng.integers(3)}", spot, side.yaw)
                self.put("chair", side.at(along, 1.75), side.yaw)

    def standing(self) -> None:
        """Combine clear metre strips into spectator areas."""
        near = RING + 0.07
        for side in self.sides:
            half = side.half + 4.4
            runs: list[list] = []
            for a in np.arange(-half, half - 0.5):
                if not self.floor.free(
                    side.band(a, a + 1, near, near + 1.5), 0.055, edge=0.3
                ):
                    continue
                if runs and abs(runs[-1][1] - a) < 1e-6:
                    runs[-1][1] = float(a + 1)
                else:
                    runs.append([float(a), float(a + 1)])
            for start, end in runs:
                box = side.band(start, end, near, near + 1.5)
                self.floor.take(box)
                self.spaces.append(
                    {
                        "kind": "standing",
                        "side": side.name,
                        "along": [start, end],
                        "polygon": box.round(3).tolist(),
                        "facing": round(side.yaw, 4),
                    }
                )

    def outer(self) -> None:
        for side in self.sides:
            half = side.half + 4
            along = -half + self.rng.uniform(0, 1.5)
            while along < half:
                kind = self.pick(
                    bleacher={"tent": 2, "stadium": 7}.get(
                        self.plan["type"], 5
                    ),
                    team=4,
                    wall=1.5,
                    store=2,
                    info=1,
                    gap=1.2,
                )
                along += self.stall(kind, side, along)

    def stand(self, side: Side, along: float) -> float:
        x, y = side.at(along + 2.1, NEAR + 1)
        if not self.put("bleacher", (x, y), side.yaw):
            return 1
        c, s = cos(side.yaw), sin(side.yaw)
        seats = []
        for row in range(3):
            for i in range(7):
                a, b = (i - 3) * 0.55, 0.55 - 0.75 * row
                seats.append(
                    [
                        round(x + c * a - s * b, 3),
                        round(y + s * a + c * b, 3),
                        round(GROUND + max(SEAT, 0.4375 + 0.36 * row), 4),
                    ]
                )
        box = side.band(along, along + 4.2, NEAR - 0.2, NEAR + 2.6)
        self.spaces.append(
            {
                "kind": "stand",
                "side": side.name,
                "facing": round(side.yaw, 4),
                "polygon": box.round(3).tolist(),
                "seats": seats,
            }
        )
        return 4.5

    def team(self, put: Callable[..., bool]) -> float:
        rng = self.rng
        width = 0.0
        for _ in range(rng.integers(1, 4)):
            desk = (
                "workbench"
                if rng.random() < 0.6
                else f"table_{rng.integers(3)}"
            )
            turn = pi if rng.random() < 0.5 else 0
            if put(desk, width + 1, 0.6, turn):
                for dx in (0.6, 1.4):
                    put(
                        "chair",
                        width + dx,
                        0.6 + (-0.62 if turn else 0.62),
                        turn + rng.normal(0, 0.3),
                    )
            width += 2.05
        put("gantry", width + 0.9, 0.7, rng.normal(0, 0.1))
        for dx, options in (
            (0, ["crates", "flight_case_1", "boxes_1"]),
            (1.3, ["flight_case_0", "bag_0", "bag_1", "case_1"]),
        ):
            put(
                str(rng.choice(options)),
                width * 0.5 + dx,
                2,
                rng.normal(0, 0.1),
            )
        return width + 2

    def stall(self, kind: str, side: Side, along: float) -> float:
        """Place one group and return the width occupied along the aisle."""
        rng = self.rng

        def put(name: str, x: float, y: float, turn: float = 0) -> bool:
            return self.put(name, side.at(along + x, NEAR + y), side.yaw + turn)

        if kind == "bleacher":
            return self.stand(side, along)
        if kind == "team":
            return self.team(put)
        if kind == "wall":
            art, count = rng.integers(4), rng.integers(1, 3)
            for i in range(count):
                put(f"sponsor_wall_{(art + i) % 4}", 1.6 + i * 3.05, 0.7)
            if rng.random() < 0.6:
                put("screen_stand", 0.9, 0, 0.1)
            return count * 3.05 + 0.6
        if kind == "store":
            width = 0.4
            for _ in range(rng.integers(2, 6)):
                put(
                    str(rng.choice(STORAGE)),
                    width,
                    rng.uniform(0.1, 1.2),
                    rng.normal(0, 0.12),
                )
                width += 1.05
            return width + 0.5
        if kind == "info":
            put("counter", 1, 0.4)
            put(f"rollup_{rng.integers(3)}", 2.4, 0.3, rng.normal(0, 0.15))
            put("plant", -0.2, 0.4)
            return 3.2
        return self.rng.uniform(1, 3)

    def edges(self, room: Structure) -> None:
        rng = self.rng
        for side, (u, v) in OUT.items():
            for i, key in enumerate(self.plan["walls"][side][0]):
                if key in {"door", "gate_closed", "gate_open", "open"}:
                    continue
                x, y = room.bay(side, i)
                for _ in range(rng.integers(3)):
                    name = self.pick(**WALL)
                    d = 0.25 - self.record(name).bounds[0][1]
                    shift = rng.uniform(-1.6, 1.6)
                    xy = x - u * d + abs(v) * shift, y - v * d + abs(u) * shift
                    self.put(name, xy, YAW[side] + rng.normal(0, 0.05))
        x0, y0, x1, y1 = self.plan["rect"]
        for _ in range(int((x1 - x0) * (y1 - y0) / 45)):
            name = str(rng.choice(["floor_tape_0", "floor_tape_1", "cables_1"]))
            xy = rng.uniform(x0, x1), rng.uniform(y0, y1)
            self.put(name, xy, rng.integers(4) * pi / 2 + rng.normal(0, 0.02))


def furnish(
    layout: dict, room: Structure | None, record: Lookup, rng: Generator
) -> None:
    props = Furniture(layout, record, rng)
    if room:
        props.goal_backs()
    props.inner()
    if room:
        props.perimeter()
    for center in props.plan["neighbours"]:
        props.neighbour(center)
    props.standing()
    props.outer()
    if room:
        props.edges(room)
    props.route_cables()
    props.plan.update(
        dressing=props.placed,
        dressing_triangles=props.triangles,
        screens=props.screens,
        free_space=props.spaces,
    )
