"""Authored goal frames with a separate simulated drape at either end."""

from dataclasses import dataclass

import numpy as np
import trimesh
from scipy.interpolate import LinearNDInterpolator
from scipy.spatial import ConvexHull

from .. import gltf

# Probability, cell width range in metres and hexagonal share of angled nets.
FRAMES = {
    "timber": (0.15, (0.030, 0.042), 0.0),
    "arena": (0.15, (0.030, 0.040), 0.2),
    "slope": (0.20, (0.045, 0.065), 0.8),
    "tube": (0.20, (0.055, 0.075), 0.2),
    "cabinet": (0.20, (0.035, 0.050), 0.2),
    "pipe": (0.10, (0.045, 0.100), 0.4),
}
PAINTS = (
    (1.0, 1.0, 1.0),
    (1.0, 0.97, 0.90),
    (0.93, 0.97, 1.0),
    (0.82, 0.82, 0.80),
)


@dataclass(frozen=True)
class Goal:
    design: str
    paint: tuple[float, float, float]
    dark: bool
    drapes: tuple[str, str]


def choose(seed: int) -> Goal:
    rng = np.random.default_rng([seed, 310])
    design = str(rng.choice(list(FRAMES), p=[v[0] for v in FRAMES.values()]))
    paint = PAINTS[rng.integers(len(PAINTS))]
    dark = bool(rng.random() < 0.4) and design == "tube"
    a, b = rng.choice(["calm", "loose"], 2, p=[0.6, 0.4])
    return Goal(design, paint, dark, (str(a), str(b)))


@dataclass(frozen=True)
class Net:
    weave: str
    cell: float
    cord: float
    color: tuple[float, float, float]


def style(design: str, seed: int, *, square: bool, white: bool) -> Net:
    """The two ends share the same weave, cord gauge and dye lot."""
    rng = np.random.default_rng([seed, 311, square, white])
    _, span, hexagons = FRAMES[design]
    pattern = "square" if square else "diamond"
    if not square and rng.random() < hexagons:
        pattern, span = "hexagon", (0.080, 0.105)
    cell = float(rng.uniform(*span))
    cord = float(rng.uniform(0.0022, 0.0034))
    if design == "arena":
        cord = float(rng.uniform(0.0038, 0.005))
    if white:
        value = float(rng.uniform(0.62, 0.85))
        color = (
            value,
            value * rng.uniform(0.95, 1),
            value * rng.uniform(0.86, 1),
        )
    else:
        span = (0.015, 0.045) if rng.random() < 0.85 else (0.12, 0.30)
        value = float(rng.uniform(*span))
        color = (value, value, value)
    return Net(pattern, cell, cord, color)


def _hexagons(size: np.ndarray, width: float) -> tuple[np.ndarray, list]:
    """Four nodes per cell. Index adjacent cells to avoid doubling any edge."""
    side = width / np.sqrt(3)
    pitch = np.array([width, 3 * side])
    shape = np.ceil(size / pitch).astype(int) + 2
    columns, rows = np.indices(shape)
    origins = np.column_stack(
        (columns.ravel() * width, rows.ravel() * 3 * side)
    )
    offsets = [
        [0, 0],
        [0, side],
        [width / 2, 1.5 * side],
        [width / 2, 2.5 * side],
    ]
    nodes = (origins[:, None] + offsets).reshape(-1, 2)
    a, b, c, d = np.moveaxis(np.arange(len(nodes)).reshape(*shape, 4), 2, 0)
    return nodes, [
        (a, b),
        (b, c),
        (c, d),
        (c[:-1], b[1:]),
        (d[:, :-1], a[:, 1:]),
        (d[:-1, :-1], a[1:, 1:]),
    ]


def _grid(
    net: Net, flat: np.ndarray, rng: np.random.Generator
) -> tuple[np.ndarray, np.ndarray]:
    """Jitter a planar lattice, then pull it in smooth waves before clipping."""
    size = np.ptp(flat, axis=0)
    if net.weave == "hexagon":
        nodes, edges = _hexagons(size, net.cell)
    else:
        reach = size.max() if net.weave == "square" else size.sum()
        n = int(np.ceil(reach / net.cell)) + 3
        nodes = np.indices((n, n)).reshape(2, -1).T.copy() * net.cell
        index = np.arange(n * n).reshape(n, n)
        edges = [(index[:-1], index[1:]), (index[:, :-1], index[:, 1:])]
        if net.weave == "diamond":
            nodes = nodes @ (np.array([[1, 1], [-1, 1]]) * np.sqrt(0.5))
    nodes = (
        nodes
        - (nodes.min(0) + nodes.max(0)) / 2
        + (flat.min(0) + flat.max(0)) / 2
    )
    nodes += rng.normal(0, 0.035 * net.cell, nodes.shape)
    pull = np.zeros_like(nodes)
    for wavelength in (0.45, 0.8, 1.4):
        k = 2 * np.pi / wavelength
        for axis in (0, 1):
            angle, phase = rng.uniform(0, 2 * np.pi, 2)
            along = nodes @ [np.cos(angle), np.sin(angle)]
            pull[:, axis] += 0.06 / k * np.sin(k * along + phase)
    cords = np.concatenate(
        [np.column_stack((a.ravel(), b.ravel())) for a, b in edges]
    )
    return nodes + pull, cords


def _clip(
    knots: np.ndarray, edges: np.ndarray, planes: np.ndarray
) -> tuple[np.ndarray, np.ndarray]:
    """Intersect the parametric interval of each cord with every half-plane."""
    distance = knots @ planes[:, :2].T + planes[:, 2]
    start, end = edges.T
    delta = knots[end] - knots[start]
    rate = delta @ planes[:, :2].T
    with np.errstate(divide="ignore", invalid="ignore"):
        t = -distance[start] / rate
    lo = np.where(rate < 0, t, 0).max(1).clip(0)
    hi = np.where(rate > 0, t, 1).min(1).clip(max=1)
    outside = ((abs(rate) < 1e-12) & (distance[start] > 0)).any(1)
    keep = (hi - lo > 1e-3) & ~outside
    xy = knots[start[keep]]
    return xy + delta[keep] * lo[keep, None], xy + delta[keep] * hi[keep, None]


def _tubes(a: np.ndarray, b: np.ndarray, radius: np.ndarray) -> tuple:
    """Triangular sections with round normals and a round cord's mean width."""
    axis = b - a
    axis /= np.linalg.norm(axis, axis=1, keepdims=True)
    ref = np.where(abs(axis[:, 2:]) < 0.9, [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
    u = np.cross(ref, axis)
    u /= np.linalg.norm(u, axis=1, keepdims=True)
    v = np.cross(axis, u)
    turns = 2 * np.pi * np.arange(3)[:, None] / 3
    normal = u[:, None] * np.cos(turns) + v[:, None] * np.sin(turns)
    # A convex section's mean projected width is its perimeter divided by pi.
    scale = 2 * np.pi / (3 * np.sqrt(3))
    offset = normal * (radius * scale)[:, None, None]
    vertices = np.concatenate(
        (a[:, None] + offset, b[:, None] + offset), axis=1
    )
    faces = [[0, 1, 4], [0, 4, 3], [1, 2, 5], [1, 5, 4], [2, 0, 3], [2, 3, 5]]
    return vertices, np.tile(normal, (1, 2, 1)), np.array(faces)


def _knots(centers: np.ndarray, radius: float) -> tuple:
    directions = np.vstack((np.eye(3), -np.eye(3)))
    vertices = centers[:, None] + radius * directions
    faces = [
        [0, 1, 2],
        [1, 3, 2],
        [3, 4, 2],
        [4, 0, 2],
        [1, 0, 5],
        [3, 1, 5],
        [4, 3, 5],
        [0, 4, 5],
    ]
    return (
        vertices,
        np.broadcast_to(directions, vertices.shape),
        np.array(faces),
    )


def _panel(
    flat: np.ndarray, xyz: np.ndarray, net: Net, rng: np.random.Generator
) -> list[tuple]:
    surface = LinearNDInterpolator(flat, xyz)
    hull = ConvexHull(flat)
    # Keep interpolated endpoints a tenth of a millimetre inside the drape.
    planes = np.add(hull.equations, [0, 0, 1e-4])
    nodes, edges = _grid(net, flat, rng)
    start, end = _clip(nodes, edges, planes)
    a, b = surface(start), surface(end)
    keep = np.linalg.norm(b - a, axis=1) > 1e-4
    a, b = a[keep], b[keep]
    tied = net.weave != "hexagon"
    if tied and net.cell > 0.045:
        # Long cords sag between knots.
        mid = (a + b) / 2 + rng.normal(0, 0.03 * net.cell, a.shape)
        a, b = np.vstack((a, mid)), np.vstack((mid, b))
    width = rng.normal(1, 0.12, len(a)).clip(0.7, 1.3)
    pieces = [_tubes(a, b, width * net.cord / 2)]
    if tied:
        inside = (nodes @ planes[:, :2].T + planes[:, 2] <= 0).all(1)
        knots = surface(nodes[inside])
        pieces.append(_knots(knots[np.isfinite(knots).all(1)], net.cord * 0.95))
    # Thicker rope hems follow the curved seam in five centimetre steps.
    rim = flat[hull.vertices]
    steps = []
    for p, q in zip(rim, np.roll(rim, -1, axis=0), strict=True):
        n = max(1, round(np.linalg.norm(q - p) / 0.05))
        steps.append(p + (q - p) * np.arange(n)[:, None] / n)
    center = flat.mean(0)
    rope = surface(center + (np.vstack(steps) - center) * (1 - 1e-4))
    rope = rope[np.isfinite(rope).all(1)]
    following = np.roll(rope, -1, axis=0)
    keep = np.linalg.norm(following - rope, axis=1) > 1e-4
    pieces.append(
        _tubes(rope[keep], following[keep], np.full(keep.sum(), net.cord * 0.8))
    )
    return pieces


def weave(drape: gltf.Primitive, net: Net, seed: int) -> gltf.Primitive:
    """The Blender UV islands hold the unrolled panels ten metres apart."""
    uv = drape.coordinates()
    panel = np.floor((uv[:, 0] + 1) / 10)
    rng = np.random.default_rng([seed, 303])
    vertices, normals, faces = [], [], []
    offset = 0
    for i in np.unique(panel):
        flat, indices = np.unique(
            uv[panel == i].round(6), axis=0, return_index=True
        )
        xyz = np.asarray(drape.mesh.vertices)[panel == i][indices]
        for points, normal, pattern in _panel(flat, xyz, net, rng):
            vertices.append(points.reshape(-1, 3))
            normals.append(normal.reshape(-1, 3))
            starts = offset + 6 * np.arange(len(points))
            faces.append((starts[:, None, None] + pattern).reshape(-1, 3))
            offset += points.size // 3
    mesh = trimesh.Trimesh(
        np.concatenate(vertices),
        np.concatenate(faces),
        vertex_normals=np.concatenate(normals),
        process=False,
    )
    return gltf.Primitive(
        mesh,
        {
            "name": "net",
            "doubleSided": True,
            "pbrMetallicRoughness": {
                "baseColorFactor": [*net.color, 1.0],
                "metallicFactor": 0,
                "roughnessFactor": 1,
            },
        },
    )


def frame_parts(
    source: dict[str, gltf.Primitive], goal: Goal
) -> dict[str, list[gltf.Primitive]]:
    """Two support finishes share one segment. Keep rubber feet unpainted."""
    result = {}
    for name in (
        "post_neg",
        "post_pos",
        "crossbar",
        "supports",
        "supports_dark",
    ):
        if name not in source:
            continue
        item = source[name]
        if name != "supports_dark":
            dark = goal.dark and name == "supports"
            color = (0.03, 0.03, 0.033) if dark else goal.paint
            item.pbr["baseColorFactor"] = [*color, 1.0]
        result.setdefault(name.removesuffix("_dark"), []).append(item)
    return result
