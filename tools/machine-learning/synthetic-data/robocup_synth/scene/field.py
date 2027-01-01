"""Pitch axes for labels and paint, in metres relative to the centre."""

from dataclasses import replace
from math import ceil, cos, pi, sin, tau

import numpy as np

from ..fields import PAINT_HEIGHT, Field

CLASSES = ("GoalPost", "LSpot", "PenaltySpot", "TSpot", "XSpot", "CenterSpot")


def restyle(field: Field, seed: int) -> Field:
    """Vary the stroke and choose a disc or the more common painted cross."""
    rng = np.random.default_rng([seed, 7138])
    if field.line_width < 0.08 and rng.random() < 0.7:
        field = field.restroke(round(float(rng.uniform(0.05, 0.09)), 3))
    if rng.random() >= 0.8:
        size = field.mark_diameter * rng.uniform(1, 1.6)
        return replace(field, mark_diameter=round(float(size), 3))
    if rng.random() < 0.15:
        size = field.mark_diameter
        stroke = min(field.line_width, 0.12, 0.6 * size)
    else:
        # Measured crosses cluster around 21.5 cm, with a long upper tail.
        size = float(np.clip(0.215 * np.exp(rng.normal(0, 0.2)), 0.15, 0.4))
        stroke = field.line_width * rng.uniform(0.6, 1.05)
        stroke = float(np.clip(stroke, size / 4.6, size / 2.6))
    return replace(
        field,
        mark_shape="cross",
        mark_diameter=round(size, 3),
        mark_stroke=round(stroke, 3),
        mark_angle=round(float(np.clip(rng.normal(0, 0.03), -0.09, 0.09)), 4),
    )


def _point(points: list, name: str, kind: str, x: float, y: float) -> None:
    points.append(
        {
            "id": name,
            "class_name": kind,
            "class_id": CLASSES.index(kind),
            "position": [x, y, 0],
        }
    )


def _segment(lines: list, name: str, start: list, end: list) -> None:
    lines.append({"id": name, "kind": "segment", "start": start, "end": end})


def _arc(
    lines: list, name: str, center: list, radius: float, a: float, b: float
) -> None:
    lines.append(
        {
            "id": name,
            "kind": "arc",
            "center": center,
            "radius": radius,
            "start_angle": a,
            "end_angle": b,
        }
    )


def markings(field: Field) -> tuple[list[dict], list[dict]]:
    """Ground landmarks and stroke axes. Dimensions include both line edges."""
    w = field.line_width
    hx, hy = field.length / 2, field.width / 2
    gx, gy = hx - w / 2, hy - w / 2
    points, lines = [], []

    for sy in (-1, 1):
        _segment(lines, f"sideline_{sy}", [-hx, sy * gy], [hx, sy * gy])
        _point(points, f"halfway_{sy}", "TSpot", 0, sy * gy)
    for sx in (-1, 1):
        x = sx * gx
        _segment(lines, f"goal_line_{sx}", [x, -gy], [x, gy])
        for sy in (-1, 1):
            _point(points, f"corner_{sx}_{sy}", "LSpot", x, sy * gy)
        for area, depth, width in (
            ("goal_area", field.goal_area_length, field.goal_area_width),
            (
                "penalty_area",
                field.penalty_area_length,
                field.penalty_area_width,
            ),
        ):
            front = sx * (hx - depth + w / 2)
            half = (width - w) / 2
            _segment(lines, f"{area}_front_{sx}", [front, -half], [front, half])
            for sy in (-1, 1):
                y = sy * half
                _segment(lines, f"{area}_side_{sx}_{sy}", [x, y], [front, y])
                _point(points, f"{area}_front_{sx}_{sy}", "LSpot", front, y)
                _point(points, f"{area}_back_{sx}_{sy}", "TSpot", x, y)
        _point(
            points,
            f"penalty_{sx}",
            "PenaltySpot",
            sx * (hx - field.penalty_distance),
            0,
        )
        post = (field.goal_width + field.post_diameter) / 2
        for sy in (-1, 1):
            _point(points, f"post_{sx}_{sy}", "GoalPost", x, sy * post)
    _segment(lines, "center_line", [0, -gy], [0, gy])
    radius = (field.center_diameter - w) / 2
    _arc(lines, "center_circle", [0, 0], radius, 0, tau)
    for sy in (-1, 1):
        _point(points, f"circle_{sy}", "XSpot", 0, sy * radius)
    _point(points, "center", "CenterSpot", 0, 0)
    if field.corner_radius:
        corners = ((-1, -1), (1, -1), (1, 1), (-1, 1))
        for i, (sx, sy) in enumerate(corners):
            _arc(
                lines,
                f"corner_arc_{sx}_{sy}",
                [sx * hx, sy * hy],
                field.corner_radius,
                i * pi / 2,
                (i + 1) * pi / 2,
            )
    return points, lines


def _fan(xy: list, z: float = PAINT_HEIGHT) -> np.ndarray:
    vertices = np.column_stack((xy, np.full(len(xy), z)))
    i = np.arange(1, len(xy) - 1)
    return vertices[np.column_stack((np.zeros_like(i), i, i + 1))]


def ground(field: Field) -> np.ndarray:
    x, y = field.length / 2 + field.border, field.width / 2 + field.border
    return _fan([(-x, -y), (x, -y), (x, y), (-x, y)], 0)


def spot(field: Field, x: float = 0) -> np.ndarray:
    """Align the centre cross with the halfway line, leaving a short dash."""
    r = field.mark_diameter / 2
    if field.mark_shape == "disc":
        return _fan(
            [
                (x + r * cos(i * tau / 64), r * sin(i * tau / 64))
                for i in range(64)
            ]
        )
    angle = field.mark_angle if x else 0
    c, s = cos(angle), sin(angle)
    half = field.mark_stroke / 2
    reach = (r - half * abs(s)) / c
    return np.concatenate(
        [
            _fan(
                [
                    (x + (u * c - v * s), u * s + v * c)
                    for u, v in ((-a, -b), (a, -b), (a, b), (-a, b))
                ]
            )
            for a, b in ((reach, half), (half, reach))
        ]
    )


def _stroke(line: dict, half: float) -> np.ndarray:
    if line["kind"] == "segment":
        x, y = line["start"]
        u, v = line["end"]
        # Horizontal box edges cover the joints at both ends.
        margin = half if "_side_" in line["id"] or x == u else 0
        left, right = min(x, u) - margin, max(x, u) + margin
        bottom, top = (y, v) if x == u else (y - half, v + half)
        return _fan(
            [(left, bottom), (right, bottom), (right, top), (left, top)]
        )
    start = line["start_angle"]
    sweep = line["end_angle"] - start
    count = max(8, ceil(sweep / (pi / 128)))  # Sub-millimetre chord error.
    angle = start + sweep * np.arange(count + 1) / count
    axis = np.column_stack((np.cos(angle), np.sin(angle)))
    inner, outer = [
        line["center"] + axis * (line["radius"] + d) for d in (-half, half)
    ]
    quads = np.stack((inner[:-1], outer[:-1], outer[1:], inner[1:]), axis=1)
    xy = quads[:, [[0, 1, 2], [0, 2, 3]]].reshape(-1, 3, 2)
    return np.dstack((xy, np.full(xy.shape[:2], PAINT_HEIGHT)))


def paint(field: Field) -> np.ndarray:
    """Raster triangles, including penalty spots and the centre mark."""
    points, lines = markings(field)
    strokes = [_stroke(line, field.line_width / 2) for line in lines]
    for point in points:
        if point["class_name"] in ("CenterSpot", "PenaltySpot"):
            strokes.append(spot(field, point["position"][0]))
    return np.concatenate(strokes)
