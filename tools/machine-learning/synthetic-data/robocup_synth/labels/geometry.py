"""Build landmark supports once per pitch, before labelling either camera."""

import math
from dataclasses import dataclass, field

import numpy as np

from ..fields import PAINT_HEIGHT, Field


def normals(points: np.ndarray, minimum: float = 1e-8) -> np.ndarray:
    """Right normals along a sampled planar curve."""
    normal = np.gradient(points, axis=0)[:, ::-1] * [1, -1]
    return normal / np.maximum(
        np.linalg.norm(normal, axis=1, keepdims=True), minimum
    )


def clip(triangles: np.ndarray, center: np.ndarray, side: float) -> np.ndarray:
    """Clip the paint mesh to a square and triangulate each convex piece."""
    lo, hi = center[:2] - side / 2, center[:2] + side / 2
    xy = triangles[:, :, :2]
    near = ((xy.min(axis=1) <= hi) & (xy.max(axis=1) >= lo)).all(axis=1)
    pieces = []
    for triangle in triangles[near]:
        polygon = list(triangle)
        for axis in (0, 1):
            for bound, sign in ((lo[axis], 1), (hi[axis], -1)):
                clipped = []
                for a, b in zip(
                    polygon, polygon[1:] + polygon[:1], strict=True
                ):
                    inside = sign * (a[axis] - bound) >= 0
                    if inside:
                        clipped.append(a)
                    if inside != (sign * (b[axis] - bound) >= 0):
                        t = (bound - a[axis]) / (b[axis] - a[axis])
                        clipped.append(a + (b - a) * t)
                polygon = clipped
        pieces.extend(
            [polygon[0], polygon[i], polygon[i + 1]]
            for i in range(1, len(polygon) - 1)
        )
    return np.asarray(pieces).reshape(-1, 3, 3)


def length(line: dict) -> float:
    if line["kind"] == "ribbon":
        step = np.diff(np.mean(line["edges"], axis=1), axis=0)
        return float(np.linalg.norm(step, axis=1).sum())
    if line["kind"] == "segment":
        return float(np.linalg.norm(np.subtract(line["end"], line["start"])))
    return abs(line["end_angle"] - line["start_angle"]) * line["radius"]


def _tape_edges(line: dict, t: np.ndarray) -> np.ndarray:
    """Switch strips halfway through a lap, never interpolate across a tear."""
    ribbons = line["ribbons"]
    pairs = np.concatenate(ribbons)
    centers = pairs[:, :, :2].mean(axis=1)
    if line["kind"] == "segment":
        along = centers @ np.subtract(line["end"], line["start"])
    else:
        x, y = (centers - line["center"]).T
        along = np.unwrap(np.arctan2(y, x))
    s = (along - along[0]) / (along[-1] - along[0])
    sizes = [len(strip) for strip in ribbons]
    cuts = np.cumsum(sizes)[:-1]
    joints = (s[cuts - 1] + s[cuts]) / 2
    station = np.clip(
        s,
        np.repeat(np.r_[0, joints], sizes),
        np.repeat(np.r_[joints, 1], sizes),
    )
    i = np.searchsorted(station, t, side="right").clip(1, len(s) - 1)
    u = ((t - s[i - 1]) / (s[i] - s[i - 1]))[:, None, None]
    return (pairs[i - 1] + u * (pairs[i] - pairs[i - 1])).swapaxes(0, 1)


def edges(line: dict, width: float, t: np.ndarray) -> np.ndarray:
    """Opposite edges at fractional distances along the painted stroke."""
    if line["kind"] == "ribbon":
        pairs = np.asarray(line["edges"])
        station = t * (len(pairs) - 1)
        i = np.minimum(station.astype(int), len(pairs) - 2)
        u = (station - i)[:, None, None]
        return (pairs[i] + u * (pairs[i + 1] - pairs[i])).swapaxes(0, 1)
    if "ribbons" in line:
        return _tape_edges(line, t)
    if line["kind"] == "segment":
        a, b = np.array(line["start"]), np.array(line["end"])
        xy = a + (b - a) * t[:, None]
        normal = ((b - a) / length(line))[::-1] * [-1, 1]
    else:
        span = line["end_angle"] - line["start_angle"]
        angle = line["start_angle"] + span * t
        normal = np.column_stack([np.cos(angle), np.sin(angle)])
        xy = line["center"] + line["radius"] * normal
    offset = normal * width / 2
    height = np.full(len(t), PAINT_HEIGHT)
    return np.stack(
        [np.column_stack([side, height]) for side in (xy - offset, xy + offset)]
    )


def centerline(line: dict, width: float) -> np.ndarray:
    """Sample every centimetre at the midpoint between rendered edges."""
    if line["kind"] == "ribbon":
        centers = np.mean(line["edges"], axis=1)
        arc = np.r_[
            0, np.cumsum(np.linalg.norm(np.diff(centers, axis=0), axis=1))
        ]
        steps = np.linspace(0, arc[-1], math.ceil(arc[-1] / 0.01) + 1)
        return np.column_stack([np.interp(steps, arc, x) for x in centers.T])
    minimum = 2 if line["kind"] == "segment" else 8
    n = max(minimum, math.ceil(length(line) / 0.01) + 1)
    return edges(line, width, np.linspace(0, 1, n)).mean(axis=0)


ARMS = {"LSpot": 2, "TSpot": 3, "XSpot": 4}


def branches(lines: list[np.ndarray], point: np.ndarray) -> list[np.ndarray]:
    arms = []
    for line in lines:
        distance = np.linalg.norm(line - point, axis=1)
        i = distance.argmin()
        if distance[i] > 0.045:
            continue
        for direction in (-1, 1):
            arm = line[i::direction]
            lengths = np.cumsum(np.linalg.norm(np.diff(arm, axis=0), axis=1))
            if len(lengths) and lengths[-1] >= 0.15:
                arms.append(arm[: lengths.searchsorted(1.5) + 1])
    return arms


@dataclass
class Pitch:
    """Supply world triangles for markings, the isolated centre and posts."""

    landmarks: list[dict]
    dimensions: Field
    lines: list[dict]
    meshes: dict[str, np.ndarray]
    halfway: np.ndarray | None = None
    ignore_crossings: dict[str, str] = field(default_factory=dict)

    def __post_init__(self) -> None:
        lines = [
            centerline(line, self.dimensions.line_width) for line in self.lines
        ]
        self.supports = {}
        self.arms = {}
        for point in self.landmarks:
            name, kind = point["id"], point["class_name"]
            xyz = np.asarray(point["position"])
            if kind in {"GoalPost", "CenterSpot"}:
                self.supports[name] = self.meshes[name]
                continue
            side = (
                self.dimensions.mark_diameter if kind == "PenaltySpot" else 0.30
            )
            if self.halfway is not None and kind == "PenaltySpot":
                # Include the full arms of taped crosses.
                side = 0.24
            self.supports[name] = clip(self.meshes["markings"], xyz, side)
            if count := ARMS.get(kind):
                arms = branches(lines, xyz)
                self.arms[name] = arms if len(arms) == count else []
