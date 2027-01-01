"""Label one view using its own RGB, depth and segment images."""

import numpy as np
import trimesh

from ..records import Scene
from ..scene.field import CLASSES
from . import ball, robots
from .field import INCOMPLETE, Landmarks, cut_post, fragment
from .geometry import Pitch
from .release import release
from .robots import RobotModel
from .validate import validate
from .view import View, region
from .write import write_view

__all__ = [
    "Pitch",
    "RobotModel",
    "View",
    "annotate",
    "release",
    "validate",
    "write_view",
]


def _outline(view: View, entry: dict, scale: float) -> float:
    """Median RGB step across the silhouette in the developed image."""
    step = max(1, round(2 * scale))
    roi = region(entry["visible_bbox"], 2 * step)
    mask = np.isin(view.ids[roi], view.instances[entry["id"]])
    rgb = view.rgb[roi].astype(np.int16)
    differences = []
    for axis in (0, 1):
        m, c = mask.swapaxes(0, axis), rgb.swapaxes(0, axis)
        boundary = m[step:] != m[:-step]
        differences.append(c[step:][boundary] - c[:-step][boundary])
    contrast = np.abs(np.concatenate(differences)).max(axis=1)
    return float(np.median(contrast)) if contrast.size else 0.0


def _post_fragment(view: View, entry: dict) -> bool:
    """Does the image crop leave too little shaft to trace?"""
    if entry.get("status") == "truncated":
        # Outside bases already require a long upright.
        return False
    x, y, u, v = entry["bbox"]
    if min(x, y, view.camera.width - u, view.camera.height - v) > 0:
        return False

    # Measure thickness across the long axis so lean does not widen a post.
    box = entry["visible_bbox"]
    mask = np.isin(view.ids[region(box)], view.instances[entry["id"]])
    h, w = mask.shape
    widths = mask.sum(axis=int(h >= w))
    peak = widths.max()
    # Even a short shaft can have two parallel sides, up to raster rounding.
    if len(widths) >= 2 * peak and widths.min() >= max(1, peak - 1):
        return False

    # Count full-width rows. A wedge contributes only part of its length.
    scale = view.camera.width / 544
    support = widths / peak
    if support.sum() < 15 * scale:
        return True

    # When the frame forms one whole side (up to a raster row), even a
    # large cap can have less than one post width of full-width support.
    along_edge = (box[0] == 0 and mask[:, 0].sum() >= h - 1) or (
        box[2] == view.camera.width and mask[:, -1].sum() >= h - 1
    )
    if h >= w and along_edge and widths.sum() < peak**2:
        return True

    # In a sparse mask cut by a foreground object, downweight thin strips
    # a second time so pixels along a limb cannot stand in for the shaft.
    return bool(
        support.mean() < 0.6
        and support @ support < 15 * scale
        and view.cut(entry["id"], box) is not None
    )


def _robot_at(view: View, x: float, y: float) -> str | None:
    part = view.parts.get(view.ids[int(y), int(x)])
    return part.owner if part and part.kind == "robot" else None


def _robot_fragment(view: View, entry: dict, scale: float, area: float) -> bool:
    # The stored pose box also encloses the feet. Use the original joints
    # and silhouette so this test is independent of that later expansion.
    joints = entry["keypoints"][: robots.DHRP_COUNT]
    feet = entry["keypoints"][robots.DHRP_COUNT :]
    shoe = any(v == 2 for _, _, v in feet)
    inside = sum(v > 0 for _, _, v in joints)
    if not shoe and inside <= len(joints) / 2:
        # A strip running along the border can have a strong outline even
        # when too little protrudes into the picture to resolve a limb.
        x, y, u, v = entry["visible_bbox"]
        w, h = u - x, v - y
        if (x == 0 or u == view.camera.width) and w <= 8 * scale and 3 * w <= h:
            return True
        if (
            (y == 0 or v == view.camera.height)
            and h <= 8 * scale
            and 3 * h <= w
        ):
            return True

    if area > 144:
        return False
    # Weight the linear size by the visible share of the original joints.
    seen = sum(v == 2 for _, _, v in joints)
    if np.sqrt(area) * seen >= 4 * robots.DHRP_COUNT:
        return False
    if entry["visible_pixels"] <= 144:
        return True
    contrast = _outline(view, entry, scale)
    # A foreground player can supply the outline of a tiny upper body.
    # Only raise the contrast requirement when both hips, knees and ankles
    # are hidden behind that same player.
    legs = joints[8:]
    if (
        not shoe
        and inside == len(joints)
        and area <= 64
        and contrast < 64
        and all(v == 1 for _, _, v in legs)
    ):
        owners = {_robot_at(view, x, y) for x, y, _ in legs}
        if (
            len(owners) == 1
            and None not in owners
            and entry["id"] not in owners
        ):
            return True
    return contrast < 32


def _ball_fragment(view: View, entry: dict, area: float) -> bool:
    box = entry["projected_bbox"] or entry["bbox"]
    width, height = np.subtract(box[2:], box[:2])
    count = entry["visible_pixels"]
    if area <= 25 and (entry["truncated"] or count < 0.45 * width * height):
        return True
    if entry["projected_bbox"] is None or entry["truncated"]:
        return False
    # A thin sliver beside a player can follow the player's outline.
    # Keep small complete discs and arcs resolved at native resolution.
    x, y, u, v = entry["visible_bbox"]
    if min(u - x, v - y) > 5 or count >= 0.25 * width * height:
        return False
    return _robot_at(view, box[0] + width / 2, box[1] + height / 2) is not None


def _small_fragment(view: View, entry: dict) -> bool:
    """Require evidence of shape when little of the object survives."""
    scale = view.camera.width / 544
    count = entry["visible_pixels"]
    area = count / scale**2
    if entry["class_name"] == "Robot":
        return _robot_fragment(view, entry, scale, area)
    if entry["class_name"] == "GoalPost" and _post_fragment(view, entry):
        return True
    if area > 144:
        return False
    if entry["class_name"] == "Ball":
        return _ball_fragment(view, entry, area)

    contrast = _outline(view, entry, scale)
    if count > 144 and contrast >= 32:
        return False
    x, y, u, v = entry["visible_bbox"]
    edge = x == 0 or y == 0 or u == view.camera.width or v == view.camera.height
    return contrast < 8 or (edge and v - y <= 20 * scale)


def _blocked(view: View, entry: dict, diameter: float) -> bool:
    """Does a nearer solid break up the silhouette?"""
    kind = entry["class_name"]
    box = entry.get("projected_bbox") or entry["bbox"]
    visible = entry["visible_bbox"]
    extent = [
        *np.minimum(box[:2], visible[:2]),
        *np.maximum(box[2:], visible[2:]),
    ]
    cut = view.cut(entry["id"], extent)
    if cut is None:
        return False
    mask, ids, _ = cut
    if kind == "GoalPost":
        return not cut_post(view, entry, mask, diameter)
    if kind == "Robot":
        return not robots.coherent(view, entry, mask, ids, extent)
    return entry["projected_bbox"] is not None and mask.sum() < (
        np.pi * np.prod(np.subtract(box[2:], box[:2])) / 16
    )


def _ignore(entry: dict) -> dict:
    kind = entry["class_name"]
    visible = entry["visible_bbox"]
    rejected = {k: entry[k] for k in ("id", "class_name", "class_id", "task")}
    if kind == "GoalPost":
        rejected["world_keypoints"] = entry["world_keypoints"]
        return fragment(rejected, visible, entry["visible_pixels"])
    return {
        **rejected,
        "reason": "unrecognizable_" + kind.lower(),
        "bbox": visible,
        "keypoints": [],
    }


# Smear lengths in units of visible thickness. A thin upright remains
# traceable for longer than a player or ball against a busy background.
SMEAR = {"GoalPost": 7, "Robot": 3.5, "Ball": 2.5}


def _lost_to_motion(view: View, entry: dict, exposure: dict) -> bool:
    kind = entry["class_name"]
    optics = exposure.get("optics", {})
    length = optics.get("motion_length_px", 0)
    angle = optics.get("motion_angle", 0)
    # The moving foot alone does not displace the rest of a player.
    if kind == "Ball" and exposure.get("ball_blur", 0) > length:
        length, angle = exposure["ball_blur"], exposure["ball_angle"]
    if length < SMEAR[kind]:
        return False

    box = entry["visible_bbox"]
    x, y, u, v = box
    mask = np.isin(view.ids[y:v, x:u], view.instances[entry["id"]])
    rows, cols = np.nonzero(mask)
    # Bin the silhouette across the sweep. Each pixel sees the thickness of
    # its own scan line, so a few stray pixels cannot hide a solid torso.
    dx, dy = np.cos(angle), np.sin(angle)
    across = cols * dy - rows * dx
    counts = np.bincount(np.rint(across - across.min()).astype(int))
    if length * len(rows) < SMEAR[kind] * (counts @ counts):
        return False

    rows += y
    cols += x
    color = view.rgb[rows, cols].astype(float)
    if kind == "GoalPost":
        # Look for a bright shaft against both sides beyond the smear.
        du, dv = np.rint([length * dx, length * dy]).astype(int)

        def side(sign: int) -> np.ndarray:
            r = (rows + sign * dv).clip(0, view.camera.height - 1)
            c = (cols + sign * du).clip(0, view.camera.width - 1)
            return view.rgb[r, c]

        bright = color - np.maximum(side(-1), side(1))
        return bool(np.percentile(bright.max(axis=1), 75) < 5)

    # Keep a contrasting streak, including one distinguished only by hue.
    pad = max(2, min(12, round(min(u - x, v - y) / 2)))
    local = view.rgb[region(box, pad)].reshape(-1, 3)
    difference = np.median(color, axis=0) - np.median(local, axis=0)
    return bool(abs(difference).max() < (10 if kind == "Ball" else 5))


def annotate(
    view: View,
    pitch: Pitch,
    scene: Scene,
    poses: dict,
    models: dict[str, RobotModel],
    balls: dict[str, trimesh.Trimesh],
    *,
    exposure: dict | None = None,
) -> dict:
    """Emit landmarks, ball, players and net recoveries in order."""
    field = Landmarks(view, pitch)
    decisions = []
    for point in pitch.landmarks:
        entry = field.decide(point)
        decisions.append(entry)
        if entry.get("reason") == INCOMPLETE:
            name = entry["id"]
            kind = pitch.ignore_crossings[name]
            decisions.append(
                {
                    **entry,
                    "id": f"{name}/{kind}",
                    "alternative_of": name,
                    "class_name": kind,
                    "class_id": CLASSES.index(kind),
                }
            )
    if spec := scene.ball:
        decisions.append(ball.label(view, spec, balls[spec.asset_id]))
    kinds = {r.id: r.model for r in scene.robots}
    for name, pose in poses.items():
        decisions.append(models[kinds[name]].label(view, name, pose))

    positives = [a for a in decisions if "reason" not in a]
    rejected = [a for a in decisions if "reason" in a]
    positives.sort(key=lambda a: a["id"] in field.recovered)
    accepted = []
    for entry in positives:
        if entry["class_name"] in SMEAR and (
            _small_fragment(view, entry)
            or _blocked(view, entry, pitch.dimensions.post_diameter)
        ):
            rejected.append(_ignore(entry))
        elif (
            exposure
            and entry["class_name"] in SMEAR
            and _lost_to_motion(view, entry, exposure)
        ):
            lost = {**entry, "reason": "motion_blur", "keypoints": []}
            if entry["class_name"] == "GoalPost":
                lost.update(
                    supervision="ignore",
                    status="unresolvable",
                    keypoints=[[0, 0, 0]],
                )
            rejected.append(lost)
        else:
            if entry["class_name"] == "Robot":
                robots.include_feet(entry)
            accepted.append(entry)
    adjacent = field.neighbours(scene.neighbours)
    return {
        "annotations": accepted,
        "rejected": rejected + adjacent,
        "neighbour_features": [a["id"] for a in adjacent],
    }
