"""Measure achieved ball cases on sharp segments at each resolution."""

from dataclasses import asdict

import numpy as np
from scipy.spatial import KDTree

from ..camera import Camera
from ..fields import FIELDS, Field
from ..records import Scene, ShoePair
from .view import View

NEAR_FEET = "small_ball_near_feet"


def distance(view: View, pixels: np.ndarray) -> float | None:
    if not len(pixels) or not view.count("ball"):
        return None
    return float(KDTree(np.argwhere(view.mask("ball"))).query(pixels)[0].min())


def fraction(
    camera: Camera, point: np.ndarray, radius: float, count: int
) -> float:
    """Approximate projected area analytically, including off-axis views."""
    x, y, z = camera.optical(point)
    if z <= radius:
        return 0.0
    k = camera.intrinsics
    area = (
        np.pi
        * radius**2
        * k[0, 0]
        * k[1, 1]
        * np.sqrt(x * x + y * y + z * z - radius**2)
        / (z * z - radius**2) ** 1.5
    )
    return min(1.0, float(count / area))


def shoe(view: View, pair: ShoePair, *, present: bool) -> dict:
    prefix = f"people/{pair.person_id}/"
    values = [
        i for i, part in view.parts.items() if part.name.startswith(prefix)
    ]
    y, x = np.nonzero(np.isin(view.ids, values))
    z = view.depth[y, x]
    camera = view.camera
    rays = camera.rays(np.column_stack([x, y]) + 0.5)
    height = camera.pos[2] + z * (rays @ camera.world_to_camera[:3, 2])
    pixels = np.column_stack([y, x])[
        (z > 0) & (height >= -0.02) & (height <= 0.12)
    ]
    return {
        **asdict(pair),
        "ball_present": present,
        "shoe_pixels": len(pixels),
        "distance_px": distance(view, pixels),
    }


def foot(
    view: View, robot: str, link: str, point: np.ndarray, radius: float
) -> dict:
    """Intersect the selected foot's rays with the near face of the ball."""
    side = link.lower().split("_")[0]
    names = {side + "_foot_link", side + "_ankle_roll_link"}
    values = [
        i
        for i in view.instances.get(robot, [])
        if (view.parts[i].owner_link or "").lower() in names
    ]
    pixels = np.argwhere(np.isin(view.ids, values))
    y, x = pixels.T
    rays = view.camera.rays(pixels[:, ::-1] + 0.5)
    centre = view.camera.optical(point)
    a = (rays**2).sum(axis=1)
    b = rays @ centre
    disc = b**2 - a * (centre @ centre - radius**2)
    z = (b - np.sqrt(np.maximum(0, disc))) / a
    covered = (disc >= 0) & (view.depth[y, x] > 0) & (view.depth[y, x] < z)
    return {
        "foot_pixels": len(pixels),
        "foot_distance_px": distance(view, pixels),
        "foot_occlusion_fraction": fraction(
            view.camera, point, radius, int(covered.sum())
        ),
    }


def locations(field: Field, point: np.ndarray) -> list[str]:
    """Use nominal field dimensions independent of paint width and post type."""
    x, y, _ = np.abs(point)
    behind = x - field.length / 2
    goal = field.goal_width / 2
    cases = []
    if abs(behind) <= 0.85 and y <= goal + 0.55:
        cases.append("goal_mouth")
    if 0 < behind < 2 and y < goal:
        cases.append("in_goal")
        if "goal_mouth" not in cases:
            cases.append("goal_mouth")
    if abs(y - field.width / 2) <= 0.60:
        cases.append("sideline")
    return cases


def measure(
    view: View,
    scene: Scene,
    poses: dict,
    annotations: list[dict],
    *,
    focal_544: float,
    ball_blur: float,
    foot_blur: float,
) -> dict:
    """Blur lengths come from the exposure pass in output pixels."""
    planned = scene.frame.target
    label = next((a for a in annotations if a["id"] == "ball"), None)
    result = {"planned": planned, "labelled": label is not None, "cases": []}
    if scene.foot_view:
        result["foot_view"] = asdict(scene.foot_view)
    ball = scene.ball
    if pair := scene.shoe_pair:
        result["shoe_pair"] = shoe(view, pair, present=bool(ball))
    if label is None or ball is None:
        if planned:
            result["miss"] = "unlabelled"
        return result

    point = np.asarray(ball.position)
    radius = ball.radius
    box = label["visible_bbox"]
    width = int(box[2] - box[0])
    normalized = float(width * (focal_544 / view.camera.intrinsics[0, 0]))
    cases = locations(FIELDS[scene.frame.division], point)
    result.update(
        cases=cases,
        width_px=width,
        width_at_544=normalized,
        cropped=label["truncated"],
        ball_blur_px=ball_blur,
        visible_fraction_estimate=fraction(
            view.camera, point, radius, label["visible_pixels"]
        ),
    )
    nearest = min(
        (
            (float(np.linalg.norm(matrix[:3, 3] - point)), robot, link)
            for robot, links in poses.items()
            for link, matrix in links.items()
            if "ankle_roll" in link.lower()
            or link.lower().endswith("ankle_cross")
        ),
        default=None,
    )
    small = 5 <= normalized <= 15
    if nearest:
        gap, robot, link = nearest
        result.update(ankle_distance_m=gap, robot_id=robot, ankle_link=link)
        if gap <= 0.35 or planned == NEAR_FEET:
            result.update(foot(view, robot, link, point, radius))
            target = scene.foot_view
            if target and robot == target.robot_id and link == target.link:
                result["foot_blur_px"] = foot_blur
        if small and gap <= 0.35:
            cases.append(NEAR_FEET)
    if planned and planned not in cases:
        result["miss"] = (
            ("ankle" if small else "width")
            if planned == NEAR_FEET
            else "location"
        )
    return result
