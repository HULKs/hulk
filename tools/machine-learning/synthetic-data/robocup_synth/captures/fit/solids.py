"""Measured goal sections, obstruction footprints and camera bounds."""

from itertools import pairwise

import numpy as np
import trimesh
from scipy.ndimage import label
from scipy.optimize import linprog
from scipy.spatial import ConvexHull, KDTree

from ...fields import Field
from ...scene.venue import GOAL_END
from ..survey import Survey
from ..venue import Similarity
from .registration import ENDS, POSTS, Draft, Polygon, transform


def hull(polygon: Polygon) -> ConvexHull:
    xy = np.array(polygon)
    if len(xy) < 3 or np.linalg.matrix_rank(xy - xy[0]) < 2:
        message = "Pick at least three corners of a safe footprint"
        raise ValueError(message)
    shape = ConvexHull(xy)
    if len(shape.vertices) != len(xy):
        message = "Use a convex footprint. Split complex obstacles."
        raise ValueError(message)
    return shape


def coverage(d: Draft) -> np.ndarray:
    planes = hull(d.coverage).equations
    lo, hi = d.heights
    bounds = np.c_[planes[:, :2], np.zeros(len(planes)), planes[:, 2]]
    all_planes = np.vstack(
        [
            bounds,
            [0, 0, -1, lo],
            [0, 0, 1, -hi],
            np.array(d.planes).reshape(-1, 4),
        ]
    )
    normals = all_planes[:, :3]
    if (
        lo < 0
        or not linprog(
            np.zeros(3),
            normals,
            -all_planes[:, 3] - 1e-4 * np.linalg.norm(normals, axis=1),
            bounds=(None, None),
            method="highs",
        ).success
    ):
        message = "Empty camera coverage. Check hull, planes and heights."
        raise ValueError(message)
    return all_planes


def tube(points: np.ndarray, radius: float) -> trimesh.Trimesh:
    pieces = [
        trimesh.creation.cylinder(
            radius=radius, segment=np.stack((a, b)), sections=20
        )
        for a, b in pairwise(points)
    ]
    if not pieces or any(p is None for p in pieces):
        message = "Supply distinct tube endpoints"
        raise ValueError(message)
    return sum(pieces[1:], pieces[0])


def post(
    name: str,
    seed: np.ndarray,
    white: np.ndarray,
    floor: Survey,
    field: Field,
) -> tuple[np.ndarray, float]:
    # Exclude ground stripes and the crossbar before fitting each section.
    h = field.goal_height + field.post_diameter / 2
    z = floor.height_at(seed[None, :2])[0]
    nearby = white[
        (
            np.linalg.norm(white[:, :2] - seed[:2], axis=1)
            < field.post_diameter * 1.35
        )
        & (white[:, 2] > z + 0.08)
        & (white[:, 2] < z + h - 0.08)
    ]
    centers = []
    radii = []
    for group in np.array_split(nearby[nearby[:, 2].argsort()], 4):
        if len(group) < 3 or np.ptp(group[:, 2]) < h / 20:
            message = (
                f"{name} unsupported ({len(nearby)} points). Use hand or omit."
            )
            raise ValueError(message)
        lo, hi = np.quantile(group[:, :2], [0.05, 0.95], axis=0)
        centers.append([*(lo + hi) / 2, group[:, 2].mean()])
        radii.append(np.mean(hi - lo) / 2)
    mid = np.array(centers)
    ends = np.column_stack(
        [np.polyval(np.polyfit(mid[:, 2], v, 1), [z, z + h]) for v in mid.T[:2]]
    )
    base = floor.height_at(ends[:1])[0]
    axis = np.vstack((np.r_[ends[0], base], mid, np.r_[ends[1], base + h]))
    radius = float(np.median(radii))
    if radius < field.post_diameter / 4:
        radius = field.post_diameter / 2
    return axis, radius


def obstacles(d: Draft, floor: Survey) -> dict:
    if GOAL_END.keys() & d.blockers.keys() or set(POSTS) & d.rails.keys():
        message = "Reserved goal part name. Rename the blocker or rail."
        raise ValueError(message)
    if (d.blockers.keys() & d.rails.keys()) or (
        d.meshes.keys() & (d.blockers.keys() | d.rails.keys())
    ):
        message = (
            "Use distinct names for obstacles, supports and supplied meshes"
        )
        raise ValueError(message)
    meshes: dict = {k: trimesh.Trimesh(v, f) for k, (v, f) in d.meshes.items()}
    for key, (polygon, height) in d.blockers.items():
        xy = np.array(polygon)[hull(polygon).vertices]
        base = np.c_[xy, floor.height_at(xy)]
        meshes[key] = trimesh.convex.convex_hull(
            np.vstack((base, base + np.array([0, 0, height])))
        )
    for key, runs in d.rails.items():
        meshes[key] = trimesh.util.concatenate(
            [tube(np.array(p), r) for r, p in runs]
        )
    return meshes


def measured_post(d: Draft, name: str, meshes: dict) -> np.ndarray:
    if name in d.hand:
        diameter, points = d.hand[name]
        axis = np.array(points)
        meshes[name] = tube(axis, diameter / 2)
        return axis
    v = meshes[name].vertices
    z = v[:, 2]
    return np.array(
        [v[z < z.min() + 0.01].mean(0), v[z > z.max() - 0.01].mean(0)]
    )


def bar_support(ends: np.ndarray, white: np.ndarray, field: Field) -> int:
    if len(ends) != 2:
        return 0
    mid = np.linspace(*ends, 12)[1:-1]
    return int(
        np.count_nonzero(KDTree(white).query(mid)[0] <= field.post_diameter)
    )


def geometry(
    d: Draft,
    pose: Similarity,
    field: Field,
    floor: Survey,
    white: np.ndarray,
    anchors: dict,
    report: list[str],
    issues: list[str],
) -> tuple[dict, dict]:
    missing = set(POSTS) - d.omit - d.picks.keys()
    if missing:
        raise ValueError(sorted(missing))
    meshes = obstacles(d, floor)
    tops = {}
    for end in ENDS:
        bar = f"crossbar_{end}"
        for side in ENDS:
            name = f"post_{end}_{side}"
            if name in d.omit:
                continue
            seed = transform(pose.matrix(), np.array(d.picks[name]))
            if seed[0] * end <= 0 or seed[1] * side <= 0:
                message = f"Swapped post base {name}. Check both signs."
                raise ValueError(message)
            if name in d.hand or name in d.meshes:
                axis = measured_post(d, name, meshes)
            else:
                try:
                    axis, radius = post(name, seed, white, floor, field)
                except ValueError as exc:
                    issues.append(str(exc))
                    continue
                meshes[name] = tube(axis, radius)
                report.append(f"{name} diameter {2 * radius:.4f} m")
            anchors[name] = ("GoalPost", axis[0])
            tops[name + "_top"] = axis[-1]
        if bar not in meshes and bar not in d.omit:
            ends = np.array(
                [tops[k] for s in ENDS if (k := f"post_{end}_{s}_top") in tops]
            )
            count = bar_support(ends, white, field)
            if count < 10:
                issues.append(
                    f"{bar} unsupported {count}/10. Supply rails or omit."
                )
                continue
            meshes[bar] = tube(ends, field.post_diameter / 2)
    missing_ends = set(ENDS) - {GOAL_END.get(k) for k in meshes}
    issues.extend(f"Missing goal survey for end {end}" for end in missing_ends)
    return triangles(meshes), tops


def triangles(meshes: dict) -> dict:
    arrays = {}
    for key, mesh in meshes.items():
        if not mesh.is_volume:
            message = f"Expected closed solid {key}"
            raise ValueError(message)
        arrays["vertices." + key] = np.asarray(mesh.vertices)
        arrays["faces." + key] = np.asarray(mesh.faces)
    return arrays


def lights(data: np.ndarray, field: Field) -> np.ndarray:
    """Group adjacent ceiling highlights in 20 cm plan cells."""
    high = data[
        (data[:, 2] > field.goal_height + 0.3)
        & (data[:, 3:].min(1) > 0.85)
        & (abs(data[:, 0]) < field.length)
        & (abs(data[:, 1]) < field.width)
    ]
    if not len(high):
        message = "No ceiling highlights. Supply measured lamps."
        raise ValueError(message)
    i, j = np.floor((high[:, :2] - high[:, :2].min(0)) / 0.2).astype(int).T
    cells = np.zeros((i.max() + 1, j.max() + 1))
    cells[i, j] = 1
    labels, count = label(cells)
    lamps = []
    for index in range(1, count + 1):
        samples = high[labels[i, j] == index]
        if len(samples) >= 5:
            xyzrgb = np.median(samples, axis=0)
            lamps.append([*xyzrgb, len(samples) / len(high), 1])
    if not lamps:
        message = "No supported lights. Supply measured lamps."
        raise ValueError(message)
    return np.array(lamps)
