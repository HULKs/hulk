"""Export the team's visual masters and the constraints that GLB omits."""

import json
from pathlib import Path
from typing import Any

import numpy as np

from .validate import driven_joints


def _path(obj: Any, hook: Any) -> tuple[np.ndarray, np.ndarray, float]:
    local = obj.parent.matrix_world.inverted() @ obj.matrix_world
    if obj.type == "MESH":
        # The K1 corrugations are 24-vertex rings. One hook weight per ring.
        vertices = obj.data.vertices
        rings = np.array([local @ v.co for v in vertices]).reshape(-1, 24, 3)
        center = rings.mean(axis=1)
        radius = np.linalg.norm(rings - center[:, None], axis=2)
        if radius.max() / radius.min() > 1.2:
            message = f"Unexpected cable topology on {obj.name}"
            raise ValueError(message)
        group = obj.vertex_groups[hook.vertex_group].index
        weights = np.array(
            [
                next((g.weight for g in v.groups if g.group == group), 0.0)
                for v in vertices
            ]
        ).reshape(-1, 24)
        return center[::5], weights[::5].mean(axis=1), float(radius.mean())

    # The T2 hook moves the first point. Blender recomputes AUTO handles.
    if list(hook.vertex_indices) != [0, 1, 2]:
        message = f"Unexpected curve hook on {obj.name}"
        raise ValueError(message)
    a, b, c = obj.data.splines[0].bezier_points
    if any(
        p.handle_left_type != "AUTO" or p.handle_right_type != "AUTO"
        for p in (a, b, c)
    ):
        message = f"Unexpected handles on {obj.name}"
        raise ValueError(message)
    points = np.array([local @ p.co for p in (a, b, c)])
    return points, np.array([1.0, 0.0, 0.0]), obj.data.bevel_depth


def controls(root: Any, path: Path) -> None:
    kind = root.name
    joints = {
        key[2:-2]: (obj.name, axis)
        for key, (obj, axis) in driven_joints(root).items()
    }
    limits = {}
    for key in joints:
        bounds = root.id_properties_ui(key).as_dict()
        limits[key] = (bounds["min"], bounds["max"])
    links = {kind, *(obj for obj, _ in joints.values())}
    cables = {}
    tracks = {}
    for obj in root.children_recursive:
        for constraint in obj.constraints:
            if constraint.type == "DAMPED_TRACK":
                basis = obj.matrix_parent_inverse @ obj.matrix_basis
                axis = {
                    "TRACK_NEGATIVE_Z": -basis.col[2].xyz,
                    "TRACK_Y": basis.col[1].xyz,
                }
                tracks[obj.name] = list(axis[constraint.track_axis])
        for hook in obj.modifiers:
            if hook.type != "HOOK":
                continue
            if {obj.parent.name, hook.object.name} - links:
                message = f"{obj.name} needs two driven links"
                raise ValueError(message)
            points, weights, radius = _path(obj, hook)
            cables[obj.name] = {
                "parent": obj.parent.name,
                "target": hook.object.name,
                "bezier": obj.type == "CURVE",
                "points": points.tolist(),
                "weights": weights.tolist(),
                "radius": radius,
            }
    path.write_text(
        json.dumps(
            {
                "joints": joints,
                "limits": limits,
                "cables": cables,
                "tracks": tracks,
            },
            indent=2,
        )
        + "\n"
    )
