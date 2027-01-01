"""A metric frame from six named ground points and an independent up cue."""

from dataclasses import replace
from pathlib import Path
from typing import Annotated

import numpy as np
from pydantic import Field as Factory
from pydantic import PositiveFloat
from scipy.spatial.transform import Rotation

from ...fields import Field
from ...recipe import Name
from ...records import Point
from ...scene.field import markings
from ...storage import digest
from ..ply import read_splat
from ..venue import Appearance, Ignore, Record, Response, Similarity

type Trace[T] = Annotated[list[T], Factory(min_length=2)]
type XY = tuple[float, float]
type Polygon = list[XY]
ENDS = (-1, 1)
CORNERS = [f"corner_{x}_{y}" for x in ENDS for y in ENDS]
CONTROL = [*CORNERS, "halfway_-1", "halfway_1"]
POSTS = [s.replace("corner", "post") for s in CORNERS]
CHECKS = [
    *[s.replace("corner", "penalty_area_front") for s in CORNERS],
    "circle_-1",
    "circle_1",
    *[s + "_top" for s in POSTS],
]


class Draft(Record):
    field_id: Name
    field: Field
    baseline: PositiveFloat
    width_check: PositiveFloat | None = None
    picks: dict[str, Point]
    elevations: dict[str, float] = Factory(default_factory=dict)
    checks: dict[str, Point]
    confirm: dict[str, set[str]] = Factory(default_factory=dict)
    floor_boxes: dict[str, list[tuple[Point, Point]]] = Factory(
        default_factory=dict
    )
    omit: set[str] = Factory(default_factory=set)
    gaps: dict[str, list[XY]] = Factory(default_factory=dict)
    hand: dict[str, tuple[PositiveFloat, Trace[Point]]] = Factory(
        default_factory=dict
    )
    ribbons: dict[str, Trace[tuple[Point, Point]]] = Factory(
        default_factory=dict
    )
    coverage: Polygon
    heights: XY
    planes: list[tuple[float, float, float, float]] = Factory(
        default_factory=list
    )
    blockers: dict[Name, tuple[Polygon, PositiveFloat]] = Factory(
        default_factory=dict
    )
    rails: dict[Name, list[tuple[PositiveFloat, Trace[Point]]]] = Factory(
        default_factory=dict
    )
    meshes: dict[Name, tuple[list[Point], list[tuple[int, int, int]]]] = (
        Factory(default_factory=dict)
    )
    lamps: list[list[float]] = Factory(default_factory=list)
    panels: list[list[float]] = Factory(default_factory=list)
    fixtures: list[XY] = Factory(default_factory=list)
    doubts: dict[Name, Trace[Point]] = Factory(default_factory=dict)
    ignore: list[Ignore] = Factory(default_factory=list)
    ignore_crossings: dict[Name, str] = Factory(default_factory=dict)
    response: Response
    appearances: dict[Name, Appearance]


def transform(matrix: np.ndarray, xyz: np.ndarray) -> np.ndarray:
    return xyz @ matrix[:3, :3].T + matrix[:3, 3]


def cloud(path: Path, limit: int, checksum: str = "") -> np.ndarray:
    """Opaque Gaussian centres and DC colour. Avoid copying higher SH bands."""
    ply = read_splat(path, checksum or digest(path))
    names = ["x", "y", "z", "f_dc_0", "f_dc_1", "f_dc_2", "opacity"]
    idx = [ply.columns.index(k) for k in names]
    rows = ply.rows()[:: int(np.ceil(ply.count / limit))]
    data = np.empty((len(rows), len(idx)), np.float32)
    for i in range(0, len(rows), 32768):
        data[i : i + 32768] = rows[i : i + 32768, idx]
    data = data[data[:, 6] > -2, :6]
    data[:, 3:] = 0.5 + data[:, 3:] / np.sqrt(4 * np.pi)
    return data


def register(d: Draft, report: list[str]) -> tuple[Similarity, Field]:
    missing = {*CONTROL, "above"} - d.picks.keys()
    if missing:
        message = f"Missing registration picks {sorted(missing)}"
        raise ValueError(message)
    src = np.array([d.picks[k] for k in CONTROL])
    span = src[:2] - src[2:4]
    x = src - src.mean(0)
    if (
        np.linalg.svd(x, compute_uv=False)[1] < 0.05 * np.linalg.norm(x)
        or not x.any()
    ):
        message = "Collinear registration picks. Check both touchlines."
        raise ValueError(message)
    # Opposite corners constrain scale independently of the unknown width.
    distance = np.linalg.norm(span.mean(0))
    if distance < 0.1 * np.linalg.norm(x):
        message = "Swapped corners. Check signs of the two ends."
        raise ValueError(message)
    scale = d.baseline / distance
    width = np.median(np.linalg.norm(src[1::2] - src[::2], axis=1)) * scale
    field = replace(
        d.field,
        length=d.baseline + d.field.line_width,
        width=float(width + d.field.line_width),
    )
    nominal = {m["id"]: m["position"] for m in markings(field)[0]}
    targets = np.array([nominal[k] for k in CONTROL], float)
    targets[:, 2] = [d.elevations.get(k, 0) for k in CONTROL]
    weights = np.ones(len(src))
    for _ in range(6):
        center = np.average(src, axis=0, weights=weights)
        target = np.average(targets, axis=0, weights=weights)
        u, _, v = np.linalg.svd(
            (src - center).T @ ((targets - target) * weights[:, None])
        )
        rotation = u @ np.diag([1, 1, np.linalg.det(u @ v)]) @ v
        offset = target - scale * center @ rotation
        residual = np.linalg.norm(
            scale * src @ rotation + offset - targets, axis=1
        )
        weights = 0.025 / np.maximum(residual, 0.025)
    report.append(f"Scale {scale:.7f}, stripe separation {width:.4f} m")
    for name, error in zip(CONTROL, residual, strict=True):
        report.append(f"{name} registration {error * 1000:.1f} mm")
    if residual.max() > 0.12:
        message = f"Swapped or misplaced pick near {CONTROL[residual.argmax()]}"
        raise ValueError(message)
    pose = Similarity(
        translation=tuple(offset),
        scale=float(scale),
        rotation=tuple(
            Rotation.from_matrix(rotation.T).as_quat(scalar_first=True)
        ),
    )
    above = transform(pose.matrix(), np.array(d.picks["above"]))
    if above[2] < 0.1 or above[0] < field.length / 4:
        message = "Reflected or swapped ends. Pick above the positive goal."
        raise ValueError(message)
    if d.width_check and abs(width / d.width_check - 1) > 0.01:
        message = "Independent width differs by over 1%"
        raise ValueError(message)
    return pose, field
