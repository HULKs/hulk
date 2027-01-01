"""Per-task and combined detection targets with class-specific ignores."""

import cv2
import numpy as np

from ..records import Scene
from .robots import ground_point
from .view import View, bounds

CLASSES = (
    "Ball",
    "GoalPost",
    "LSpot",
    "PenaltySpot",
    "Robot",
    "TSpot",
    "XSpot",
    "CenterSpot",
)


def pad(view: View, box: list, point: list) -> list:
    """Cover the closest stride-eight cell, including after downsampling."""
    x, y, v = point
    if not v:
        return box
    r = 4 * max(1, view.camera.width / 544)
    return [
        max(0, min(box[0], x - r)),
        max(0, min(box[1], y - r)),
        min(view.camera.width, max(box[2], x + r)),
        min(view.camera.height, max(box[3], y + r)),
    ]


def center(box: list) -> list:
    x, y, u, v = box
    return [(x + u) / 2, (y + v) / 2, 1]


def actor_ignores(
    view: View, scene: Scene, poses: dict, rejected: list[dict]
) -> list[dict]:
    """Prefer visible pixels. Fall back to the ball centre or link origins."""
    result = []
    for a in rejected:
        name, kind = a["id"], a["class_name"]
        if kind not in {"Ball", "Robot"}:
            continue
        indices = view.instances.get(name, [])
        if view.counts[indices].any():
            box = bounds(np.isin(view.ids, indices))
            source = "visible_pixels"
        else:
            # Moving cable and drive meshes have no skeletal anchors.
            points = (
                [scene.ball.position]
                if kind == "Ball" and scene.ball
                else [
                    t[:3, 3]
                    for link, t in poses[name].items()
                    if not link.startswith(("loom_", "crank_", "rod_"))
                ]
            )
            uv, z = view.camera.project(np.asarray(points))
            valid = (
                (z > view.camera.near)
                & (z < view.camera.far)
                & ((uv >= 0) & (uv < view.ids.shape[::-1])).all(axis=1)
            )
            if not valid.any():
                continue
            box = [
                *uv[valid].min(axis=0).tolist(),
                *uv[valid].max(axis=0).tolist(),
            ]
            source = "projected_anchors"
        result.append(
            {
                "id": name,
                "class": kind,
                "bbox": pad(view, box, center(box)),
                "ignore_source": source,
            }
        )
    return result


def _row(view: View, class_id: int, box: list, points: list) -> str:
    w, h = view.camera.width, view.camera.height
    x, y, u, v = box
    values = [(x + u) / (2 * w), (y + v) / (2 * h), (u - x) / w, (v - y) / h]
    for px, py, visibility in points:
        values.extend([px / w, py / h, visibility])
    return f"{class_id} " + " ".join(f"{n:.9f}" for n in values)


def task_rows(view: View, decisions: dict, actors: list[dict]) -> dict:
    """Keep all robot joints in pose rows and only boxes in actor ignores."""
    tasks = {
        task: {"labels": [], "ignore": []}
        for task in ("robot_pose", "goal_pose")
    }
    for goal in decisions.get("goals", []):
        ignore = goal["supervision"] == "ignore"
        tasks["goal_pose"]["ignore" if ignore else "labels"].append(
            _row(view, 0, goal["bbox"], [] if ignore else goal["keypoints"])
        )
    for a in decisions["annotations"]:
        if a["task"] == "robot_pose":
            tasks["robot_pose"]["labels"].append(
                _row(view, a["class_id"], a["bbox"], a["keypoints"])
            )
    for actor in actors:
        if actor["class"] == "Robot":
            tasks["robot_pose"]["ignore"].append(
                _row(view, 0, actor["bbox"], [])
            )
    return tasks


def rows(
    view: View, scene: Scene, decisions: dict, actors: list[dict]
) -> tuple[list[str], list[str]]:
    """Robot feet and ball centres have no occlusion test. Mask hidden bases."""
    w, h = view.camera.width, view.camera.height
    heights = decisions.get("ground_z", {})
    bases = {
        r.id: ground_point(
            r.model, decisions["link_poses"][r.id], heights.get(r.id, 0.0)
        )
        for r in scene.robots
    }
    if scene.ball:
        bases["ball"] = list(scene.ball.position)

    def row(kind: str, box: list, point: list) -> str:
        return _row(view, CLASSES.index(kind), box, [point])

    labels, ignore = [], []
    for entry in decisions["annotations"]:
        point = [0, 0, 0]
        box = entry["bbox"]
        if entry["id"] in bases:
            box = entry["visible_bbox"]
            uv, z = view.camera.project(np.asarray([bases[entry["id"]]], float))
            if z[0] > view.camera.near and ((uv >= 0) & (uv <= [w, h])).all():
                point = [*uv[0], 2]
        elif entry["visibility"] != "occluded":
            point = entry["keypoints"][0]
        labels.append(row(entry["class_name"], box, point))
    for entry in decisions["rejected"]:
        if entry.get("keypoints"):
            point = entry["keypoints"][0]
            ignore.append(
                row(entry["class_name"], pad(view, entry["bbox"], point), point)
            )
    for actor in actors:
        ignore.append(row(actor["class"], actor["bbox"], center(actor["bbox"])))
    return labels, ignore


def line_ignores(view: View) -> list[dict]:
    """Dilated contours of neighbouring paint for the polyline targets."""
    values = [
        i
        for i, part in view.parts.items()
        if part.kind == "line_paint"
        and part.owner
        and part.owner.startswith("neighbour_")
    ]
    if not view.counts[values].any():
        return []
    mask = np.isin(view.ids, values).view(np.uint8)
    radius = max(1, round(3 * view.camera.width / 544))
    expanded = cv2.dilate(mask, np.ones((2 * radius + 1,) * 2, np.uint8))
    outlines, _ = cv2.findContours(
        expanded, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE
    )
    return [
        {
            "reason": "neighbouring_field",
            "polygon": (
                cv2.approxPolyDP(line, 1.0, closed=True)[:, 0] + 0.5
            ).tolist(),
        }
        for line in outlines
    ]
