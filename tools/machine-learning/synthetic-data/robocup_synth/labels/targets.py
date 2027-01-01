"""Semantic and instance masks, match attributes and metric anchors."""

import numpy as np

from ..clothing.equipment import COLORS as BIB_COLORS
from ..records import ROBOTS, Robot, Scene
from .robots import ground_point
from .training import CLASSES, pad
from .view import View

SEMANTIC = (
    "background",
    "invalid_lens",
    "turf",
    "line_paint",
    "floor",
    "goal_post",
    "goal_net",
    "ball",
    "robot",
    "person",
    "border_object",
    "own_body",
)
STUFF = ("background", "invalid_lens", "floor", "turf", "line_paint")
MODELS = ROBOTS
TEAMS = ("a", "b")
COLORS = tuple(BIB_COLORS)
SCHEMA = {
    "version": "targets.v1",
    "semantic_classes": SEMANTIC,
    "semantic_ignore_id": SEMANTIC.index("invalid_lens"),
    "instance_zero": STUFF,
    "object_classes": CLASSES,
    "models": MODELS,
    "teams": TEAMS,
    "colors": COLORS,
    "bbox": "xyxy pixel edges, exclusive maximum",
    "camera_xyz_m": "OpenCV right, down, forward",
    "range_m": "Euclidean distance from camera optical centre",
    "ground_range_m": "horizontal distance from camera position in field XY",
}


def masks(
    ids: np.ndarray, table: dict
) -> tuple[np.ndarray, np.ndarray, list, dict]:
    """Assign one local ID per visible (class, owner), sorted across links."""
    counts = np.bincount(ids.ravel())
    semantic = np.zeros(len(counts), np.uint8)
    instance = np.zeros(len(counts), np.uint16)
    groups: dict[tuple[str, str], list[int]] = {}
    torso = {}
    for value in np.flatnonzero(counts):
        kind, owner, link = table[str(value)]
        semantic[value] = SEMANTIC.index(kind)
        if kind in STUFF:
            continue
        if not owner:
            message = f"Unowned segment {value} of class {kind}"
            raise ValueError(message)
        groups.setdefault((kind, owner), []).append(int(value))
        if kind == "robot" and link in {"trunk", "Trunk", "jersey"}:
            torso[owner] = torso.get(owner, 0) + int(counts[value])
    instances = []
    for i, ((kind, owner), values) in enumerate(sorted(groups.items()), 1):
        instance[values] = i
        instances.append(
            {
                "instance_id": i,
                "class": kind,
                "id": owner,
                "pixels": int(counts[values].sum()),
            }
        )
    return semantic[ids], instance[ids], instances, torso


def attributes(robot: Robot, torso: int) -> dict:
    color = number = None
    if robot.jersey:
        color, _, value = robot.jersey.split("/")[:3]
        number = int(value)
    return {
        "model": robot.model,
        "model_id": MODELS.index(robot.model),
        "team": robot.team,
        "team_id": TEAMS.index(robot.team) if robot.team in TEAMS else None,
        "role": robot.role,
        "goalkeeper": robot.role == "goalkeeper" if robot.role else None,
        "jersey_number": number,
        "color": color,
        "color_id": COLORS.index(color) if color else None,
        "torso_pixels": torso,
    }


def kits(scene: Scene) -> dict:
    """Describe only the players actually present in this match."""
    teams = {}
    for robot in scene.robots:
        if not robot.jersey or robot.team not in TEAMS:
            continue
        color, design, number = robot.jersey.split("/")[:3]
        kit = teams.setdefault(robot.team, {"design": design, "numbers": []})
        role = "goalkeeper" if robot.role == "goalkeeper" else "outfield"
        kit[role + "_color"] = color
        kit["numbers"].append(int(number))
    return {"teams": teams}


def objects(
    view: View, scene: Scene, data: dict, instances: list, torso: dict
) -> list:
    """Join decisions to their visible instances and physical anchors."""
    visible = {i["id"]: i["instance_id"] for i in instances}
    ignores = {a["id"]: a for a in data["actor_ignores"]}
    robots = {r.id: r for r in scene.robots}
    anchors = {
        p["id"]: (
            "post_base" if p["class_name"] == "GoalPost" else "field_mark",
            p["position"],
        )
        for p in data["ideal_field_landmarks"]
    }
    for robot in scene.robots:
        z = data.get("ground_z", {}).get(robot.id, 0)
        point = ground_point(robot.model, data["link_poses"][robot.id], z)
        anchors[robot.id] = ("robot_ground", point)
    if scene.ball:
        anchors["ball"] = ("ball_center", scene.ball.position)
    result = []
    for a in data["annotations"] + data["rejected"]:
        name, kind = a["id"], a["class_name"]
        obj = {
            "id": name,
            "class": kind,
            "class_id": CLASSES.index(kind),
            "instance_id": visible.get(name, 0),
            "supervision": "none" if "reason" in a else "positive",
            **{k: a[k] for k in ("reason", "visibility") if k in a},
        }
        if name in robots:
            obj.update(attributes(robots[name], torso.get(name, 0)))
        source = a.get("alternative_of", name)
        if source in anchors:
            anchor, point = anchors[source]
            xyz = np.asarray(point, float)
            delta = xyz - view.camera.pos
            obj.update(
                anchor=anchor,
                field_xyz_m=xyz.tolist(),
                camera_xyz_m=view.camera.optical(xyz).tolist(),
                range_m=float(np.linalg.norm(delta)),
                ground_range_m=float(np.linalg.norm(delta[:2])),
            )
        if "reason" not in a:
            obj["bbox"] = (
                a["visible_bbox"] if kind in {"Ball", "Robot"} else a["bbox"]
            )
        elif name in ignores:
            obj.update(ignores[name], supervision="ignore")
        elif a.get("keypoints"):
            obj.update(
                supervision="ignore",
                bbox=pad(view, a["bbox"], a["keypoints"][0]),
            )
        result.append(obj)
    return result
