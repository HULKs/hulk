"""Perimeter shared by outdoor grounds and indoor tournaments."""

from collections import Counter
from collections.abc import Iterator
from copy import deepcopy
from functools import lru_cache

import numpy as np
import trimesh
from numpy.random import Generator
from PIL import Image

from .. import gltf
from ..assets import Lookup
from ..fields import FIELDS
from ..records import SPLITS, Split
from .hall.floor import GROUND, floor_for, footprint, seat_people
from .hall.furniture import Side, furnish
from .hall.meshes import Kit
from .hall.plan import plan_hall
from .hall.structure import OUT
from .schedule import SKIES

FENCE = 4.8
MARGIN = 11  # Open apron outside the protected pitch, including the stands.
FINISHES = {"matt": 0.67, "gloss": 0.23, "fabric": 0.94, "led": 0.39}


def _row(lo: float, hi: float, widths: list[float]) -> Iterator[float]:
    """Centre a run of panels while limiting gaps to 60 cm."""
    free = hi - lo - sum(widths)
    gap = min(0.6, free / max(1, len(widths) - 1))
    cursor = lo + (free - gap * (len(widths) - 1)) / 2
    for width in widths:
        yield cursor + width / 2
        cursor += width + gap


def _boards(
    length: float, side: int, rng: Generator, lookup: Lookup
) -> Iterator[tuple[str, float]]:
    lo, hi = -length / 2 + 1.2, length / 2 - 0.2  # One metre entrance.
    if side == 0:
        # Compact signs on either side of the officials' double desk.
        for a, b in ((lo, -1.65), (1.65, hi)):
            count = int((b - a + 0.04) / 1.54)
            for x in _row(a, b, [1.5] * count):
                yield f"board_{rng.integers(4) + 4}", x
        return
    count = max(3, round(length * 0.68 / 1.65))
    designs = np.concatenate(
        [rng.permutation(4) for _ in range((count + 3) // 4)]
    )
    names = [f"board_{i + (4 if length < 7 else 0)}" for i in designs[:count]]
    widths = [float(np.ptp(np.array(lookup(n).bounds)[:, 0])) for n in names]
    yield from zip(names, _row(lo, hi, widths), strict=True)


def _desks(side: int, length: float, rng: Generator) -> Iterator[tuple]:
    if side == 0:
        centers = [-0.78, 0.78]
    else:
        spots = [-0.23 * length, 0.23 * length] if length >= 18 else [0]
        centers = [x + rng.uniform(-0.4, 0.4) for x in spots]
    depth = 0.4 if side == 0 else 2.8
    for x in centers:
        yield f"table_{rng.integers(3)}", x, depth, 0
        yield "person", x - 0.32, depth + 1.15, 0
        yield "chair", x + 0.42, depth + 1.15, rng.uniform(-0.25, 0.25)
        if side == 1:
            yield f"case_{rng.integers(2)}", x + 1.2, 2.9, 0.12
            yield (
                f"bag_{rng.integers(2)}",
                x - 1.22,
                3,
                rng.uniform(-0.25, 0.25),
            )
    if side == 0:
        yield f"case_{rng.integers(2)}", 2.1, 1.15, 0
        yield f"bag_{rng.integers(2)}", -2.1, 1.15, 0


def _equipment(
    side: int, half: float, length: float, rng: Generator, lookup: Lookup
) -> Iterator[tuple]:
    for name, x in _boards(length, side, rng, lookup):
        yield name, x, 0.48, 0
    if side >= 2:
        yield "monitor_0", length * 0.24, 1.25, 0
        yield "tripod_0", -length * 0.27, 1.45, 0
    if side == 1:
        yield "barrier_0", length * 0.30, 1.35, 0
    # Shorten each end so the feet clear the perpendicular fence.
    span = 2 * (half + FENCE) - 0.7
    width = float(np.ptp(np.array(lookup("fence_0").bounds)[:, 0]))
    count = int((span - 1.4 + 0.04) / (width + 0.04))
    for x in _row(-span / 2 + 1.2, span / 2 - 0.2, [width] * count):
        yield f"fence_{rng.integers(2)}", x, FENCE, 0
    if side < 2:
        yield from _desks(side, length, rng)
    else:
        yield "person", -length * 0.1, FENCE + 0.9, rng.uniform(-0.18, 0.18)


def _perimeter(division: str, rng: Generator, lookup: Lookup) -> list[dict]:
    field = FIELDS[division]
    counts = Counter()
    instances = []
    for i, name in enumerate(OUT):
        side = Side(name, *(field.extent if i < 2 else field.extent[::-1]))
        length = field.length if i < 2 else field.width
        for key, x, d, turn in _equipment(i, side.half, length, rng, lookup):
            kind = key.split("_")[0]
            position = [*side.at(x, d), GROUND]
            yaw = float(side.yaw + turn)
            if kind == "person":
                # Reserve the seat and leg space until the chairs are placed.
                bounds = (
                    [[-0.3, -0.271], [0.3, 0.65]]
                    if i < 2
                    else [[-0.3, -0.1], [0.3, 0.1]]
                )
            else:
                bounds = lookup(key).bounds
            instances.append(
                {
                    "id": f"surround/{kind}_{counts[kind]:03d}",
                    "asset_id": key,
                    "kind": kind,
                    "side": i,
                    "position": position,
                    "yaw": yaw,
                    "footprint": footprint(bounds, position, yaw).tolist(),
                }
            )
            counts[kind] += 1
    return instances


def _advertising(layout: dict, rng: Generator, count: int) -> None:
    plan = layout["hall"]
    pool = rng.permutation(count)[: rng.integers(6, 15)].tolist()
    plan.update(sponsors=pool, bench_color=int(rng.integers(5)))
    for side in range(4):
        finish = str(rng.choice(list(FINISHES), p=[0.43, 0.2, 0.26, 0.11]))
        height = float(rng.choice([0.36, 0.44, 0.52, 0.62, 0.72]))
        gap = 0
        if plan["type"] == "stadium":
            gap = rng.choice([0, 0.12, 0.32, 1], p=[0.44, 0.28, 0.21, 0.07])
        previous = None
        for item in layout["instances"]:
            if item["kind"] != "board" or item["side"] != side:
                continue
            if rng.random() >= gap:
                previous = int(rng.choice([i for i in pool if i != previous]))
                item["print"] = (previous, height, finish)


@lru_cache(maxsize=64)
def arrange(
    seed: int,
    division: str,
    split: Split,
    variant: int,
    venue: str,
    lookup: Lookup,
) -> dict:
    """Reuse the eight plans in each split across all their conditions."""
    key = [list(FIELDS).index(division), SPLITS.index(split), variant]
    rng = np.random.default_rng([seed, 957, *key])
    layout = {
        "field": division,
        "variant": variant,
        "seed": seed,
        "split": split,
        "instances": _perimeter(division, rng, lookup),
    }
    indoor = venue == "convention-hall"
    if indoor:
        plan_hall(layout, seed, list(SKIES), lookup)
    else:
        x, y = np.add(FIELDS[division].extent, MARGIN)
        layout["hall"] = {
            "type": "stadium",
            "rect": [-x, -y, x, y],
            "neighbours": [],
            "structure": [],
        }
        furnish(layout, None, lookup, np.random.default_rng([seed, 1193, *key]))
    art = np.random.default_rng([seed, 1861, *key, int(indoor)])
    _advertising(layout, art, lookup("event_prints").measurements["count"])
    layout["seats"], layout["instances"] = seat_people(layout, lookup)
    _bags(layout, seed, lookup)
    layout["floor"] = floor_for(layout, lookup, pitch=False)
    return layout


def _bags(layout: dict, seed: int, lookup: Lookup) -> None:
    """Loose cases along both sidelines, clear of the seats and power strips."""
    visible = [
        p for p in layout["instances"] if p["kind"] != "board" or "print" in p
    ]
    floor = floor_for({**layout, "instances": visible}, lookup)
    for slot in layout["seats"]:
        box = footprint(
            [[-0.6, -0.6], [0.6, 0.6]], slot["position"], slot["yaw"]
        )
        floor.take(box)
    rng = np.random.default_rng([seed, 7301])
    field = FIELDS[layout["field"]]
    for i in range(8):
        kind = "bag" if i % 2 else "case"
        name = f"{kind}_{i % 3}"
        x = float(rng.uniform(-field.length / 2, field.length / 2))
        y = (1 if i % 2 else -1) * (field.extent[1] + 0.8)
        yaw = float(rng.uniform(-np.pi, np.pi))
        position = [x, y, 0.0]
        box = footprint(lookup(name).bounds, position, yaw)
        if floor.free(box, 0.15):
            floor.take(box)
            layout["instances"].append(
                {
                    "id": f"surround/clutter_{i}",
                    "asset_id": name,
                    "position": position,
                    "yaw": yaw,
                    "footprint": box.tolist(),
                    "kind": kind,
                }
            )


STAIN = [
    (157, 120, 88),
    (32, 82, 141),
    (122, 32, 28),
    (39, 90, 81),
    (64, 65, 68),
]


class Event(Kit):
    """Use one sheet of artwork for signs around every pitch in the room."""

    def _window(self, name: str, tile: int) -> np.ndarray:
        mesh = self.module(name).mesh
        x, y, z = mesh.vertices.T
        normal = mesh.vertex_normals[:, 1]
        wall = name.startswith("sponsor_wall")
        if wall:
            front = (normal > 0.98) & (y > 0.01)
            u, v = 0.5 - x / 3, (z - 0.05) / 2.15
        else:
            front = abs(normal) > 0.75
            u, v = (
                0.5 - np.sign(normal) * x / mesh.extents[0],
                z / mesh.extents[2],
            )
        uv = np.clip(np.column_stack((u, v)), 0.018, 0.982)
        uv[~front] = 0.02  # Sample the plain margin on feet and hardware.
        sheet = self.record("event_prints").measurements
        columns = sheet["wall_columns" if wall else "columns"]
        uv += [tile % columns, tile // columns]
        uv /= [columns, sheet["count"] // columns]
        uv[:, 0] = (uv[:, 0] + int(wall)) / 2
        return uv

    def sign(
        self, name: str, tile: int, height: float, finish: str
    ) -> gltf.Primitive:
        part = self.module(name)
        mesh = part.mesh.copy(include_cache=True)
        mesh.apply_scale((1, 1, height / mesh.extents[2]))
        result = gltf.Primitive(
            mesh,
            deepcopy(part.material),
            self._window(name, tile),
            part.tangent,
        )
        paper = self.module("event_prints").pbr["baseColorTexture"]
        result.pbr.update(
            roughnessFactor=FINISHES[finish], baseColorTexture=paper
        )
        if finish == "led":
            result.pbr.update(baseColorFactor=[0, 0, 0, 1], metallicFactor=1)
            result.material.update(
                emissiveFactor=[1.0, 1.0, 1.0], emissiveTexture=deepcopy(paper)
            )
        return result

    def stained(self, name: str, color: int) -> dict:
        source = self.module(name)
        mesh = source.mesh
        uv = source.coordinates()
        pixels = np.array(source.color())
        rgb = pixels[:, :, :3]
        if name == "bleacher":
            # Stain warm timber, keeping wear and steel decking intact.
            wood = rgb[:, :, 0].astype(int) - rgb[:, :, 2] > 28
            tone = rgb[wood, 0, None].astype(float) / 157
            rgb[wood] = np.clip(tone * STAIN[color], 0, 255)
        else:
            # The front skirt occupies one rotated island in the table atlas.
            x, y, z = mesh.vertices.T
            skirt = (
                (abs(y - 0.33) < 0.009)
                & (abs(x) < 0.731)
                & (z > 0.089)
                & (z < 0.736)
                & (mesh.vertex_normals[:, 1] > 0.8)
            )
            h, w = rgb.shape[:2]
            coords = uv[skirt] * [w, -h] + [0, h]
            left, top = np.floor(coords.min(0)).astype(int) - 2
            right, bottom = np.ceil(coords.max(0)).astype(int) + 2
            # Match the forty-radian wave on the cloth geometry.
            pleats = 0.94 + 0.08 * np.cos(np.linspace(40, 0, bottom - top))
            rgb[top:bottom, left:right] = pleats[:, None, None] * STAIN[color]
        result = gltf.Primitive(mesh, deepcopy(source.material))
        result.dye(Image.fromarray(pixels))
        return result.material

    def dress(self, scene: dict[str, gltf.Primitive], plan: dict) -> None:
        """UV islands follow the same per-module order as Kit.merge."""
        for name in ("bleacher", "table_2"):
            if name in scene:
                scene[name].material = self.stained(name, plan["bench_color"])
        pool = plan["sponsors"]
        windows: dict[str, list] = {}
        for i, (name, *_) in enumerate(plan["dressing"]):
            if name.startswith(("board_", "sponsor_wall_")):
                tile = pool[i % len(pool)]
                windows.setdefault(name, []).append(self._window(name, tile))
        for name, uv in windows.items():
            part = scene[name]
            part.material = deepcopy(part.material)
            part.uv = np.vstack(uv)
            part.pbr["baseColorTexture"] = self.module("event_prints").pbr[
                "baseColorTexture"
            ]


def apron() -> gltf.Primitive:
    """A low grass plane reaching beyond the camera's far clip."""
    mesh = trimesh.creation.box(extents=[500, 500, 0.1])
    mesh.apply_translation([0, 0, GROUND - 0.05])
    return gltf.Primitive(
        mesh,
        {
            "name": "outdoor",
            "doubleSided": True,
            "pbrMetallicRoughness": {
                "baseColorTexture": gltf.texture(
                    Image.new("RGB", (4, 4), (20, 48, 17))
                ),
                "roughnessFactor": 0.82,
                "metallicFactor": 0,
            },
        },
        np.zeros((len(mesh.vertices), 2)),
    )
