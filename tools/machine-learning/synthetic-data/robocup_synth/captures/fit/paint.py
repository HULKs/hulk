"""Measure the carpet, then the tape, then local intersections."""

import numpy as np
from scipy.ndimage import gaussian_filter, median_filter
from scipy.spatial import KDTree

from ...fields import Field
from ...labels.geometry import ARMS, edges, length, normals
from ...labels.lines import SAMPLE_STEP
from ...scene.field import markings
from ..review import sample
from ..survey import Survey, valid_ribbon
from .registration import POSTS, Draft

GRID = 0.04


def green_points(data: np.ndarray) -> np.ndarray:
    r, g, b = data[:, 3:].T
    return (g > r - 0.05) & (g > b + 0.025)


def contrast(low: np.ndarray) -> np.ndarray:
    """Compare a 15 mm patch to its 13 cm neighbourhood across shadows."""
    pitch = 0.02
    xy = low[:, :2]
    i, j = np.floor((xy - xy.min(0)) / pitch).astype(int).T
    # Red and blue separate tape from both green and olive carpet.
    cells = np.zeros((i.max() + 1, j.max() + 1, 2))
    np.add.at(
        cells, (i, j), np.c_[(low[:, 3] + low[:, 5]) / 2, np.ones(len(low))]
    )

    def mean(radius: float) -> np.ndarray:
        value, count = gaussian_filter(cells, radius / pitch, axes=(0, 1))[
            i, j
        ].T
        return value / count

    return mean(0.015) - mean(0.13)


def layers(
    data: np.ndarray, field: Field, boxes: tuple = ()
) -> tuple[np.ndarray, np.ndarray, np.ndarray, float]:
    """Estimate a local tangent plane. Reject upright samples."""
    x, y, z, r, g, b = data.T
    low = (
        (abs(z) < 0.12)
        & (abs(x) < field.length / 2 + 0.5)
        & (abs(y) < field.width / 2 + 0.5)
    )
    green = green_points(data)
    for a, bound in boxes:
        green |= ((data[:, :3] >= a) & (data[:, :3] <= bound)).all(1)
    turf = data[low & green, :3]
    if len(turf) < 24:
        message = "Too few green carpet samples near the picked plane"
        raise ValueError(message)
    w, h = (int(s / 2 / GRID) for s in (field.length, field.width))
    grid = np.mgrid[-h : h + 1, -w : w + 1][::-1].reshape(2, -1).T * GRID
    tree = KDTree(turf[:, :2])
    # Estimate fine texture relative to nearby carpet, away from white tape.
    # A local median suppresses both slow lighting gradients and outliers.
    stride = max(1, len(turf) // 10_000)
    green_codes = g[low & green]
    neighbours = tree.query(turf[::stride, :2], k=9)[1]
    local_green = np.median(green_codes[neighbours], axis=1)
    fine = float(
        np.median(
            abs(green_codes[::stride] - local_green)
            / np.maximum(local_green, 0.1)
        )
    )
    heights = []
    for group in np.array_split(grid, 1 + len(grid) // 8192):
        distance, idx = tree.query(group, 24)
        if distance[:, 0].max() > 0.35:
            message = f"Unsupported floor near {group[distance[:, 0].argmax()]}"
            raise ValueError(message)
        hood = turf[idx]
        dz = hood[:, :, 2]
        keep = abs(dz - np.median(dz, axis=1)[:, None]) < 0.02
        basis = np.concatenate(
            (hood[:, :, :2] - group[:, None], np.ones((*dz.shape, 1))), -1
        )
        weighted = np.swapaxes(basis * keep[:, :, None], 1, 2)
        fit = np.linalg.solve(
            weighted @ basis + 1e-8 * np.eye(3), weighted @ dz[:, :, None]
        )
        median = np.median(dz, axis=1)
        heights.append(np.clip(fit[:, 2, 0], median - 0.005, median + 0.005))
    carpet = median_filter(
        np.concatenate(heights).reshape(2 * h + 1, 2 * w + 1), 3
    )
    threshold = np.median(data[low, 3]) + 0.16
    bright = (r > threshold) & (np.minimum(g, b) > r - 0.18)
    local = contrast(data[low])
    bright[low] = (
        (local > 0.05)
        & ((g - b)[low] < 0.14)
        & (r[low] > np.median(g[low]) + 0.02)
    )
    # For local support in shadow, compare to neighbouring carpet only.
    return carpet, data[bright, :3], data[low, :3][local > 0.025], fine


def trace(
    tree: KDTree,
    line: dict,
    width: float,
    interval: tuple[float, float],
    report: list[str],
) -> np.ndarray:
    name = line["id"]
    lo, hi = interval
    n = max(5, int(np.ceil((hi - lo) * length(line) / SAMPLE_STEP)) + 1)
    left, right = edges(line, width, np.linspace(lo, hi, n))[:, :, :2]
    axis = (left + right) / 2
    normals = (right - left) / width
    ends = np.full((n, 2), np.nan)
    radius = max(0.10, width * 1.6)
    for i, (p, v) in enumerate(zip(axis, normals, strict=True)):
        local = tree.data[tree.query_ball_point(p, radius)] - p
        d = local[abs(local @ [-v[1], v[0]]) < 0.03] @ v
        if not len(d):
            continue
        a, b = np.quantile(d, [0.05, 0.95])
        # Ignore junctions and multiple ridges. A single row of splats
        # resolves only the axis, so retain the measured tape width.
        if b - a > 1.4 * width or abs(a + b) > 1.65 * radius:
            continue
        if b - a < width * 0.35:
            a, b = np.mean(d) + np.array([-0.5, 0.5]) * width
        ends[i] = a, b
    good = np.flatnonzero(np.isfinite(ends[:, 0]))
    ring = name == "center_circle" and interval == (0, 1)
    report.append(f"{name} support {len(good)}/{n}")
    holes = np.diff(np.r_[-1, good, n])
    if len(good) < n * 0.4 or (holes.max() - 1) * SAMPLE_STEP > max(
        0.15, width * 2
    ):
        p = axis[np.r_[0, good + 1][holes.argmax()]]
        message = f"unsupported {len(good)}/{n} near {p}. Use omit or hand."
        raise ValueError(message)
    for j in (0, 1):
        ends[:, j] = np.interp(
            np.arange(n), good, ends[good, j], period=n - 1 if ring else None
        )
    if not ring and n > 12:
        ends[:3], ends[-3:] = ends[3], ends[-4]
    ends = median_filter(ends, (7, 1), mode="wrap" if ring else "nearest")
    if ring:
        ends[-1] = ends[0]
    return axis[:, None] + normals[:, None] * ends[:, :, None]


def junction(
    seed: np.ndarray, ribbons: dict[str, np.ndarray], width: float
) -> np.ndarray:
    # Each nearby axis constrains one coordinate, including on the circle.
    point = seed.copy()
    for _ in range(3):
        directions, values = [], []
        for pair in ribbons.values():
            centers = pair[:, :, :2].mean(1)
            dist = np.linalg.norm(centers - point, axis=1)
            i = dist.argmin()
            if dist[i] > max(0.095, width):
                continue
            normal = np.diff(pair[i, :, :2], axis=0)[0]
            normal /= np.linalg.norm(normal)
            directions.append(normal)
            values.append(centers[i] @ normal)
        if len(values) < 2 or np.linalg.matrix_rank(directions) < 2:
            message = f"Missing arm at {seed}"
            raise ValueError(message)
        point = np.linalg.lstsq(directions, values, rcond=None)[0]
    return point


def strokes(d: Draft, field: Field) -> tuple[list, list, set]:
    marks, lines = markings(field)
    stripes = {s["id"] for s in lines}
    for m in marks:
        if (
            m["class_name"] not in ("CenterSpot", "PenaltySpot")
            or m["id"] in d.omit
        ):
            continue
        angle = field.mark_angle if m["id"] != "center" else 0
        c, s = np.cos(angle), np.sin(angle)
        for arm, axis in enumerate(np.array([[c, s], [-s, c]])):
            if m["id"] == "center" and arm:
                continue
            a, b = (
                m["position"][:2]
                + np.array([-0.5, 0.5])[:, None] * field.mark_diameter * axis
            )
            lines.append(
                {
                    "id": f"{m['id']}_{arm}",
                    "kind": "segment",
                    "start": a,
                    "end": b,
                }
            )
    names = {line["id"] for line in lines}
    parts = {
        f"{k}_{i}" for k, cuts in d.gaps.items() for i in range(len(cuts) + 1)
    }
    goals = {*POSTS, "crossbar_-1", "crossbar_1"}
    allowed = (names - d.gaps.keys()) | parts
    unknown = d.omit - allowed - goals - {m["id"] for m in marks}
    unknown |= d.omit & (d.meshes.keys() | d.rails.keys())
    unknown |= {k for k, cuts in d.gaps.items() if not cuts}
    manual = d.ribbons.keys() | d.hand.keys()
    unknown |= manual & (d.blockers.keys() | d.rails.keys())
    unknown |= d.gaps.keys() - names | d.ribbons.keys() - allowed
    unknown |= d.hand.keys() - allowed - set(POSTS)
    unknown |= (
        manual & (d.omit | d.meshes.keys()) | d.hand.keys() & d.ribbons.keys()
    )
    if unknown:
        message = f"Unknown or conflicting marks {unknown}"
        raise ValueError(message)
    return marks, lines, stripes


def manual(d: Draft, key: str, floor: Survey, width: float) -> np.ndarray:
    if key in d.ribbons:
        pair = np.asarray(d.ribbons[key])
        if not valid_ribbon(pair):
            raise ValueError(key)
        stations = np.vstack((pair, sample(pair)))
        xy = stations[:, :, :2]
        w = np.linalg.norm(xy[:, 1] - xy[:, 0], axis=1)
        if np.max(abs(stations[:, :, 2] - floor.painted(xy)[:, :, 2])) > 0.02:
            message = f"{key} edges off the local floor"
            raise ValueError(message)
    else:
        w, points = d.hand[key]
        axis = sample(np.array(points)[:, :2])
        if len(axis) < 2:
            raise ValueError(key)
        xy = axis[:, None] + normals(axis)[:, None] * np.array(
            [[-w / 2], [w / 2]]
        )
        pair = floor.painted(xy)
    if np.any(abs(w - width) > width / 2):
        message = f"{key} width inconsistent with {width:.3f} m"
        raise ValueError(message)
    return pair


def extend_tips(
    kind: str,
    point: np.ndarray,
    ends: list,
    tree: KDTree,
    floor: Survey,
) -> None:
    if kind not in ARMS:
        return
    for tip in ends:
        edge = tip[0, :, :2]
        start = edge.mean(0)
        delta = point[:2] - start
        toward = start - tip[1, :, :2].mean(0)
        gap = np.linalg.norm(delta)
        if (
            gap <= 0.095
            and toward @ delta > 0.999 * gap * np.linalg.norm(toward)
            and tree.query(np.linspace(start, point[:2], 5))[0].max() <= 0.025
        ):
            tip[:] = floor.painted(np.linspace(edge + delta, tip[-1, :, :2], 4))


def survey_paint(
    d: Draft,
    field: Field,
    floor: Survey,
    white: np.ndarray,
    report: list[str],
    issues: list[str],
) -> tuple[dict, dict]:
    xyz = white[abs(white[:, 2]) < 0.15]
    tape = xyz[abs(xyz[:, 2] - floor.height_at(xyz[:, :2])) < 0.035, :2]
    tree = KDTree(tape)
    marks, lines, stripes = strokes(d, field)
    ribbons = {}
    ends = []
    for line in lines:
        name = line["id"]
        cuts = np.r_[0, np.asarray(d.gaps.get(name, [])).ravel(), 1]
        if np.any(np.diff(cuts) <= 0) or (
            len(cuts) > 2 and name in {"center_line", "center_0"}
        ):
            message = f"Invalid gaps on {name}"
            raise ValueError(message)
        width = field.line_width if name in stripes else field.mark_stroke
        width = width or field.line_width
        for i, interval in enumerate(cuts.reshape(-1, 2)):
            key = f"{name}_{i}" if len(cuts) > 2 else name
            if key in d.omit:
                continue
            if key in d.ribbons or key in d.hand:
                ribbons[key] = manual(d, key, floor, width)
                continue
            try:
                xy = trace(tree, line, width, tuple(interval), report)
            except ValueError as exc:
                issues.append(f"{key} {exc}")
                continue
            pair = ribbons[key] = floor.painted(xy)
            # Never extend a hand measurement or bridge a declared gap.
            ends.extend(
                tip
                for j, tip in enumerate((pair[:4], pair[:-5:-1]))
                if interval[j] == j and line["kind"] == "segment"
            )
    anchors = {}
    axes = ribbons | {key: sample(ribbons[key]) for key in d.ribbons}
    for m in marks:
        name, kind = m["id"], m["class_name"]
        if kind == "GoalPost" or name in d.omit:
            continue
        try:
            xy = junction(
                np.array(m["position"][:2], float), axes, field.line_width
            )
            point = np.r_[xy, floor.height_at(xy[None])]
            extend_tips(kind, point, ends, tree, floor)
        except ValueError as exc:
            message = f"{name} {exc}. Check strokes or omit this anchor."
            issues.append(message)
            continue
        anchors[name] = (kind, point)
    return ribbons, anchors
