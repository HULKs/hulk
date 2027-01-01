"""Place Blender modules on a four metre grid with +Y facing the field."""

from collections.abc import Iterator
from itertools import product
from math import ceil, cos, pi, tan

import numpy as np

from ...assets import Lookup
from ...fields import FIELDS
from .floor import GROUND, STEP, rectangle

CELL = 4.0
RING = 5.15  # Outer edge of the barrier feet beyond the protected pitch.
SLOPE = np.deg2rad(18)
YAW = {"y-": 0.0, "y+": pi, "x-": -pi / 2, "x+": pi / 2}
OUT = {"y-": (0, -1), "y+": (0, 1), "x-": (-1, 0), "x+": (1, 0)}
Parts = Iterator[tuple[str, np.ndarray]]


def pose(
    x: float,
    y: float,
    z: float = GROUND,
    yaw: float = 0,
    *,
    height: float = CELL,
    width: float = 1,
    pitch: float = 0,
    depth: float = 1,
) -> np.ndarray:
    """Scale a module locally, then pitch, turn and translate it."""
    c, s = np.cos(yaw), np.sin(yaw)
    a, b = np.cos(pitch), np.sin(pitch)
    return np.array(
        [
            [c, -s * a, s * b, x],
            [s, c * a, -c * b, y],
            [0, b, a, z],
            [0, 0, 0, 1],
        ]
    ) * [width, depth, height / CELL, 1]


def beams(name: str, start: tuple, end: tuple) -> Parts:
    """Tile a span end to end. Keep the top face up on inclined spans."""
    a, b = np.array(start, float), np.array(end, float)
    n = max(1, round(float(np.linalg.norm(b - a)) / CELL))
    for i in range(n):
        p, q = a + (b - a) * i / n, a + (b - a) * (i + 1) / n
        axis = q - p
        length = np.linalg.norm(axis)
        axis /= length
        side = (
            np.array([-axis[1], axis[0], 0])
            if np.linalg.norm(axis[:2]) > 1e-6
            else np.array([0.0, 1.0, 0.0])
        )
        side /= np.linalg.norm(side)
        m = np.eye(4)
        m[:3, :3] = np.column_stack(
            (axis * length / CELL, side, np.cross(axis, side))
        )
        m[:3, 3] = (p + q) / 2
        yield name, m


class Structure:
    """Use one set of transforms for geometry, floor and lights."""

    def __init__(self, hall: dict) -> None:
        self.h = hall
        self.x0, self.y0, self.x1, self.y1 = hall["rect"]
        self.nx = round((self.x1 - self.x0) / CELL)
        self.ny = round((self.y1 - self.y0) / CELL)
        self.middle = (self.y0 + self.y1) / 2
        self.tent = hall["type"] == "tent"
        self.eave = hall["level_height"] * hall["levels"]
        self.extent = FIELDS[hall["field"]].extent

    def height(self, y: float) -> float:
        rise = (self.y1 - self.y0) / 2 - abs(y - self.middle)
        return self.eave + tan(SLOPE) * rise if self.tent else self.eave

    def bay(self, side: str, i: int) -> tuple[float, float]:
        run = (i + 0.5) * CELL
        if side.startswith("y"):
            return self.x0 + run, self.y0 if side == "y-" else self.y1
        return self.x0 if side == "x-" else self.x1, self.y0 + run

    def walls(self) -> Parts:
        # A bay is either open, a replacement panel or a decorated wall.
        panels = {"window_band", "window_glass", "gate_open", "gate_closed"}
        trim = {"drape", "workshop", "stall"}
        base = {"door", "base_service", "base_rail"}
        h = self.h["level_height"]
        for side, yaw in YAW.items():
            for level, row in enumerate(self.h["walls"][side]):
                wall = self.h["wall_upper" if level else "wall"]
                for i, key in enumerate(row):
                    if key == "open":
                        continue
                    x, y = self.bay(side, i)
                    name = key if key in panels else f"wall_{wall}"
                    yield (
                        f"hall_{name}",
                        pose(x, y, GROUND + level * h, yaw, height=h),
                    )
                    if key in trim:
                        # Keep 32 cm at each end for supports.
                        height = h * 0.88 if self.tent else h
                        yield (
                            "hall_" + key,
                            pose(x, y, yaw=yaw, width=0.84, height=height),
                        )
                    elif key in base:
                        yield "hall_" + key, pose(x, y, yaw=yaw)
        if self.tent:
            for side, i in product(("x-", "x+"), range(self.ny)):
                x, y = self.bay(side, i)
                rise = self.height(y) - h + CELL / 2 * tan(SLOPE)
                yield (
                    "hall_wall_tent",
                    pose(x, y, GROUND + h, YAW[side], height=rise),
                )

    def flat_roof(self) -> Parts:
        h, z = self.h, self.eave
        grid = h["roof"] == "grid"
        for i, j in product(range(self.nx), range(self.ny)):
            x, y = self.x0 + (i + 0.5) * CELL, self.y0 + (j + 0.5) * CELL
            yield "hall_roof_" + h["roof"], pose(x, y, z if grid else z - 0.1)
        if grid:
            return
        truss = h["truss"]
        kind = "beam" if truss in ("steel", "concrete") else "truss"
        for i in range(0, self.nx + 1, h["truss_every"]):
            x = self.x0 + i * CELL
            yield from beams(
                f"hall_{kind}_{truss}",
                (x, self.y0, z - 0.02),
                (x, self.y1, z - 0.02),
            )
            for y, yaw in ((self.y0 + 0.16, 0), (self.y1 - 0.16, pi)):
                yield "hall_column_steel", pose(x, y, yaw=yaw, height=z)
        if h["services"] in ("duct", "both"):
            drop = z - (1.15 if h["type"] == "trade" else 0.55)
            for fraction in (0.27, 0.71):
                y = self.y0 + fraction * (self.y1 - self.y0)
                yield from beams(
                    "hall_duct", (self.x0 + 1, y, drop), (self.x1 - 1, y, drop)
                )
        if h["services"] in ("tray", "both"):
            y = self.y0 + 0.45 * (self.y1 - self.y0)
            yield from beams(
                "hall_tray", (self.x0, y, z - 1.3), (self.x1, y, z - 1.3)
            )

    def tent_roof(self) -> Parts:
        mid = self.middle
        for j, i in product(range(self.ny), range(self.nx)):
            x, y = self.x0 + (i + 0.5) * CELL, self.y0 + (j + 0.5) * CELL
            yield (
                "hall_roof_tent",
                pose(
                    x,
                    y,
                    self.height(y) + 0.02,
                    pitch=SLOPE if y < mid else -SLOPE,
                    depth=1 / cos(SLOPE),
                ),
            )
        ends = self.y0 + 0.14, self.y1 - 0.14
        for i, y in product(range(self.nx + 1), ends):
            x = self.x0 + i * CELL
            yield from beams(
                "hall_beam_tent", (x, y, self.eave), (x, mid, self.height(mid))
            )
            yield "hall_column_tent", pose(x, y, height=self.eave)
        for y in (
            ends[0],
            (self.y0 + mid) / 2,
            mid,
            (self.y1 + mid) / 2,
            ends[1],
        ):
            z = self.height(y)
            yield from beams("hall_beam_tent", (self.x0, y, z), (self.x1, y, z))
        for x, i in product(
            (self.x0 + 0.14, self.x1 - 0.14), range(2, self.ny, 2)
        ):
            y = self.y0 + i * CELL
            yield (
                "hall_column_tent",
                pose(x, y, yaw=pi / 2, height=self.height(y)),
            )

    def structure(self) -> Parts:
        yield from self.walls()
        yield from self.tent_roof() if self.tent else self.flat_roof()
        ex, ey = self.extent
        if self.h["rig"]:
            x, y, z = ex + 3.95, ey + 3.95, min(4.6, self.eave - 1.6)
            corners = [(-x, -y), (x, -y), (x, y), (-x, y)]
            for i, a in enumerate(corners):
                yield from beams(
                    "hall_truss_event", (*a, z), (*corners[(i + 1) % 4], z)
                )
                yield from beams("hall_truss_event", (*a, GROUND), (*a, z))
            for sx, sy in product((-0.5, 0.5), (-1, 1)):
                yield (
                    "hall_lamp_flood",
                    pose(sx * x, sy * y, z - 0.42, pitch=-sy * 0.5),
                )
        if pillars := self.h["pillars"]:
            for y in (-ey - RING - 0.55, ey + RING + 0.55):
                if self.y0 + 2.5 < y < self.y1 - 2.5:
                    for i in range(1, self.nx, 2):
                        yield (
                            "hall_column_" + pillars,
                            pose(self.x0 + i * CELL, y, height=self.eave),
                        )

    def obstacles(self, record: Lookup) -> list:
        """Project every module in walking height onto the floor."""
        names, matrices = zip(*self.structure(), strict=True)
        m = np.array(matrices)
        corners = np.array(
            [
                list(product(*zip(*record(name).bounds, strict=True)))
                for name in names
            ]
        )
        points = corners @ m[:, :3, :3].transpose(0, 2, 1) + m[:, None, :3, 3]
        lo, hi = points.min(1), points.max(1)
        # Give sheet walls a finite width for the separating axis test.
        pad = np.maximum(0.02 - (hi - lo)[:, :2], 0) / 2
        lo[:, :2] -= pad
        hi[:, :2] += pad
        return [
            [names[i], rectangle(*lo[i, :2], *hi[i, :2]).round(3).tolist()]
            for i in np.flatnonzero((lo[:, 2] < 2.2) & (hi[:, 2] > STEP))
        ]

    def lamps(self) -> Parts:
        name = "hall_lamp_" + self.h["lamp"]
        if self.tent:
            for i, sign in product(range(1, self.nx, 2), (-1, 1)):
                y = self.middle + sign * (self.y1 - self.y0) * 0.25
                yield (
                    name,
                    pose(
                        self.x0 + i * CELL,
                        y,
                        self.height(y) - 0.55,
                        pitch=sign * 0.45,
                    ),
                )
            return
        rng = np.random.default_rng([self.h["seed"], 11])
        grid = self.h["roof"] == "grid"
        drop = {
            "linear": 1.28,
            "highbay": 1.35,
            "panel": 0.03 if grid else 0.75,
        }
        z = self.eave - drop[self.h["lamp"]]
        count = round((self.x1 - self.x0) / self.h["lamp_step"])
        pitch = (self.x1 - self.x0) / count
        for j in range(self.ny):
            shift = 0 if grid else rng.uniform(-0.24, 0.24)
            outage = 0.35 if rng.random() < 0.14 else 0.035
            for i in range(count):
                if rng.random() >= outage or (i == 0 and j == 0):
                    yield (
                        name,
                        pose(
                            self.x0 + (i + 0.5 + shift) * pitch,
                            self.y0 + (j + 0.5) * CELL,
                            z,
                        ),
                    )

    def light_grid(self) -> list[tuple]:
        """Coarser ceiling samples for direct illumination."""
        spacing = 5
        if self.tent:
            return [(m[0, 3], m[1, 3], m[2, 3] - 0.2) for _, m in self.lamps()]
        z = next(self.lamps())[1][2, 3] - 0.35
        dx, dy = self.x1 - self.x0, self.y1 - self.y0
        nx, ny = ceil(dx / spacing), ceil(dy / spacing)
        return [
            (self.x0 + (i + 0.5) * dx / nx, self.y0 + (j + 0.5) * dy / ny, z)
            for i, j in product(range(nx), range(ny))
        ]

    def sunbeam(self, rng: np.random.Generator) -> np.ndarray:
        """Aim sunlight from a sampled opening toward the pitch."""
        side = self.h["day_side"]
        heights = {
            "open": 0.7,
            "window_glass": 0.6,
            "window_band": 0.58,
            "gate_open": 0.55,
        }
        windows = [
            (i, level + heights[key])
            for level, row in enumerate(self.h["walls"][side])
            for i, key in enumerate(row)
            if key in heights
        ]
        i, level = windows[rng.integers(len(windows))]
        pos = np.array(self.bay(side, i))
        normal = np.array(OUT[side])
        extent = np.array(self.extent)
        target = normal * extent * (1 - 2 * rng.uniform(0.05, 0.6))
        offset = np.clip(pos + rng.uniform(-4, 4), -0.8 * extent, 0.8 * extent)
        xy = np.where(normal, target, offset) - pos
        z = max(level * self.h["level_height"], 0.2 * np.linalg.norm(xy))
        ray = np.array([*xy, -z])
        return ray / np.linalg.norm(ray)

    def tiles(self) -> Parts:
        rng = np.random.default_rng([self.h["seed"], 12])

        def tile(kind: str, i: int, j: int) -> tuple[str, np.ndarray]:
            yaw = 0 if kind == "wood" else rng.integers(4) * pi / 2
            x, y = self.x0 + (i + 0.5) * CELL, self.y0 + (j + 0.5) * CELL
            return "hall_floor_" + kind, pose(x, y, yaw=yaw)

        for i, j in product(range(self.nx), range(self.ny)):
            yield tile(self.h["floor"], i, j)
        # Three rows of pavement outside full-height openings.
        if self.h["day_side"] and self.h["day_kind"] != "band":

            def apron(count: int, sign: int) -> range:
                if sign == 0:
                    return range(-2, count + 2)
                return (
                    range(count, count + 3) if sign > 0 else range(-1, -4, -1)
                )

            u, v = OUT[self.h["day_side"]]
            for i, j in product(apron(self.nx, u), apron(self.ny, v)):
                yield tile("concrete", i, j)
