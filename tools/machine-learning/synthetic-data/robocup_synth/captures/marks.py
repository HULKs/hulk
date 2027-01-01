"""Measured supports and evidence in a single rectified training view."""

import cv2
import numpy as np

from ..labels.geometry import ARMS, Pitch, branches, centerline, normals
from ..labels.view import View, remap
from ..scene.field import CLASSES
from .venue import Venue


def stripes(ribbons: dict) -> list[dict]:
    return [
        {"id": name, "kind": "ribbon", "edges": edges}
        for name, edges in ribbons.items()
        if not name.startswith(("penalty_-1_", "penalty_1_"))
    ]


def check_crossings(anchors: dict, ribbons: dict, declared: dict) -> None:
    """Require the same two readings at fit and when loading a survey."""
    lines = [centerline(line, 0) for line in stripes(ribbons)]
    classes = {n: kind for kind, n in ARMS.items()}
    measured = {}
    for name, (kind, point) in anchors.items():
        if kind not in ARMS:
            continue
        count = len(branches(lines, point))
        if kind == "XSpot" and count == 4:
            through = [
                line
                for line in lines
                if np.linalg.norm(line - point, axis=1).min() <= 0.025
                and len(branches([line], point)) == 2
            ]
            if len(through) != 2:
                message = f"{name} needs two through lines"
                raise ValueError(message)
        if count not in classes:
            message = f"{name} has {count} arms. Check strokes or omit it."
            raise ValueError(message)
        if classes[count] != kind:
            if f"{name}/{classes[count]}" in anchors:
                message = f"Duplicate alternative ID at {name}"
                raise ValueError(message)
            measured[name] = classes[count]
    if declared != measured:
        message = f"Check strokes or set ignore_crossings to {measured}"
        raise ValueError(message)


def pitch(venue: Venue) -> Pitch:
    survey = venue.survey
    anchors = [
        {
            "id": name,
            "class_id": CLASSES.index(kind),
            "class_name": kind,
            "position": point.tolist(),
        }
        for name, (kind, point) in survey.anchors.items()
    ]
    paint = survey.paint()
    meshes = {"markings": paint.vertices[paint.faces]}
    for name, (kind, _) in survey.anchors.items():
        if kind == "GoalPost":
            post = survey.solids[name]
            meshes[name] = post.vertices[post.faces]
        elif kind == "CenterSpot":
            # The halfway stripe must not enlarge the transverse mark's box.
            edges = survey.ribbons["center_0"]
            quads = np.concatenate((edges[:-1], edges[1:]), axis=1)
            meshes[name] = quads[:, [[0, 2, 1], [2, 3, 1]]].reshape(-1, 3, 3)
    return Pitch(
        anchors,
        venue.manifest.field,
        stripes(survey.ribbons),
        meshes,
        venue.halfway_edges(),
        venue.manifest.ignore_crossings,
    )


def ignores(venue: Venue, view: View) -> list[dict]:
    """Enclose each recorded sphere with a 1.5 px filter margin."""
    c = view.camera
    k = c.intrinsics
    result = []
    for i, sphere in enumerate(venue.manifest.ignore):
        center = c.optical(np.asarray(sphere.center))
        radius = sphere.radius + 1.5 * np.linalg.norm(center) / min(
            k[0, 0], k[1, 1]
        )
        if center[2] + radius <= c.near or center[2] - radius >= c.far:
            continue
        limits = np.array([c.width, c.height])
        offsets = np.array([-radius, radius])
        z = np.maximum(c.near, center[2] + offsets)
        xy = (center[:2, None, None] + offsets[:, None]) / z
        uv = xy * k.diagonal()[:2, None, None] + k[:2, 2, None, None]
        lo = np.maximum(0, np.floor(uv.min(axis=(1, 2)))).astype(int)
        hi = np.minimum(limits, np.ceil(uv.max(axis=(1, 2)))).astype(int)
        if (hi <= lo).any():
            continue
        # Keep a stride-eight cell even for a sliver at the crop boundary.
        size = np.maximum(hi - lo, int(np.ceil(9 * max(1, c.width / 544))))
        lo = ((lo + hi - size) // 2).clip(0, limits - size)
        result.append(
            {
                "id": f"recorded_{i}",
                "class": sphere.class_name,
                "bbox": np.r_[lo, lo + size].tolist(),
                "ignore_source": "recorded_object",
            }
        )
    return result


def wings(view: View, visible: np.ndarray, halfway: np.ndarray) -> bool:
    """Back-project surviving paint beyond either measured halfway edge."""
    y, x = np.where(visible & (view.depth > 0))
    xyz = view.world(x, y)
    left, right = (
        np.interp(xyz[:, 1], edge[:, 1], edge[:, 0])
        for edge in halfway.swapaxes(0, 1)
    )
    return bool(((xyz[:, 0] < left) | (xyz[:, 0] > right)).any())


def displaced(view: View, position: list, paint: np.ndarray) -> bool:
    """Look for a better match to the central 20 cm of tape at 5 mm steps."""
    camera = view.camera
    basis, depth = camera.project(position + np.diag([0.05, 0.05, 0]))
    if (
        depth.min() <= camera.near
        or np.linalg.svd(basis[:2] - basis[2], compute_uv=False).min() < 2
    ):
        return False
    y, x = np.mgrid[-40:41, -40:41] * 0.005
    uv, depth = camera.project(
        position + np.stack((x, y, np.zeros_like(x)), axis=-1)
    )
    inside = np.asarray(
        ((uv >= 0) & (uv < [camera.width, camera.height])).all(axis=-1)
    )
    core = np.s_[20:61, 20:61]
    if depth.min() <= camera.near or not inside[core].all():
        return False
    u, v = uv[core].astype(int).transpose(2, 0, 1)
    shape = paint[v, u].astype("f")
    if shape.std() < 0.15:
        return False
    u, v = (uv - 0.5).astype("f").transpose(2, 0, 1)
    tile = cv2.remap(view.rgb, u, v, cv2.INTER_LINEAR)
    score = cv2.matchTemplate(
        cv2.cvtColor(tile, cv2.COLOR_RGB2GRAY).astype("f"),
        cv2.GaussianBlur(shape, (0, 0), 1.2),
        cv2.TM_CCOEFF_NORMED,
    )
    i, j = np.unravel_index(score.argmax(), score.shape)
    # A strong match at zero can wander under blur. Otherwise veto a
    # confident improvement at half a standard stripe width (25 mm).
    shift = np.hypot(i - 20, j - 20)
    return bool(
        inside[i : i + 41, j : j + 41].all()
        and shift >= 5
        and (shift >= 7 or score[20, 20] < 0.72)
        and score[i, j] >= 0.72
        and score[i, j] - score[20, 20] > 0.12
    )


def continuous(
    view: View, ground: np.ndarray, paint: np.ndarray, model: Pitch, point: dict
) -> bool:
    """Recover a faint core only if every outgoing measured arm has a ridge."""
    count = ARMS.get(point["class_name"])
    if not count:
        return False
    arms = []
    for line in model.lines:
        pairs = np.asarray(line["edges"])
        distance = np.linalg.norm(
            pairs.mean(axis=1) - point["position"], axis=1
        )
        if distance.min() > 0.04:
            continue
        # Probe beyond the support square so another stroke cannot supply
        # the reference. Keep disjoint ribbons and opposite arms separate.
        index = np.arange(len(distance)) - distance.argmin()
        for sign in (-1, 1):
            arm = pairs[
                (index * sign > 0) & (distance >= 0.16) & (distance <= 0.38)
            ]
            if len(arm) >= 5:
                arms.append(arm)
    if len(arms) != count:
        return False
    gray = cv2.cvtColor(view.rgb, cv2.COLOR_RGB2GRAY)
    for arm in arms:
        edges, z = view.camera.project(arm)
        if (z <= view.camera.near).any():
            return False
        centers = edges.mean(axis=1) - 0.5
        normal = normals(centers)
        width = np.abs(((edges[:, 1] - edges[:, 0]) * normal).sum(axis=1))
        flank = (
            normal
            * np.maximum(width / 2 + 2, 5 * view.camera.width / 544)[:, None]
        )
        sites = np.stack(
            (centers, centers - flank, centers + flank), axis=1
        ).astype("f")
        u, v = sites.transpose(2, 0, 1)
        values = remap(gray, u, v, cv2.INTER_LINEAR).astype(float)
        turf = remap(ground.view("u1"), u, v, cv2.INTER_NEAREST) > 0
        stripe = remap(paint.view("u1"), u, v, cv2.INTER_NEAREST)[:, 0] > 0
        surface = stripe | ((width < 1) & turf[:, 0])
        rise = values[:, :1] - values[:, 1:]
        valid = surface & turf[:, 1:].all(axis=1) & (rise.mean(axis=1) >= 3)
        if (
            valid.mean() < 0.55
            or (valid & (rise.min(axis=1) > 0)).mean() < 0.5
            or len(np.unique(np.rint(centers[valid]), axis=0)) < 3
        ):
            return False
    return True
