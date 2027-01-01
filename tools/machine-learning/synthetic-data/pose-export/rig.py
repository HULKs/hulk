"""Measure the K1 visual master in its zero pose using tools/models' bpy."""

import json
import sys
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path
from typing import Any

import bpy as blender
import numpy as np
from robot_models.models import load
from robot_models.validate import driven_joints

# The Python module installs context and data at import time.
bpy: Any = blender


def local(node: Any, parent: Any) -> np.ndarray:
    return np.linalg.inv(np.array(parent.matrix_world)) @ np.array(
        node.matrix_world
    )


def mesh_points(obj: Any, owner: Any) -> np.ndarray:
    mesh = obj.to_mesh()
    points = np.empty(3 * len(mesh.vertices), np.float32)
    mesh.vertices.foreach_get("co", points)
    obj.to_mesh_clear()
    transform = local(obj, owner)
    return points.reshape(-1, 3) @ transform[:3, :3].T + transform[:3, 3]


def cable(obj: Any, hook: Any, links: list) -> dict:
    # Each ring of corrugation has one skinning weight. A bounding sphere
    # follows its centre even as the hook rotates partway around a joint.
    group = obj.vertex_groups[hook.vertex_group].index
    vertices = obj.data.vertices
    weights = np.array(
        [
            next((g.weight for g in v.groups if g.group == group), 0.0)
            for v in vertices
        ]
    ).reshape(-1, 24)
    matrix = local(obj, obj.parent)
    rings = (
        np.array([v.co[:] for v in vertices]) @ matrix[:3, :3].T + matrix[:3, 3]
    )
    rings = rings.reshape(-1, 24, 3)
    centres = rings.mean(axis=1)
    if np.ptp(weights, axis=1).max() > 1e-5:
        message = "Non-uniform K1 cable hook ring"
        raise ValueError(message)
    return {
        "parent": links.index(obj.parent),
        "target": links.index(hook.object),
        "bind": np.linalg.inv(local(hook.object, obj.parent)),
        "points": centres,
        "radius": np.linalg.norm(rings - centres[:, None], axis=2).max(),
        "weights": weights[:, 0],
    }


def extract(root: Any, links: list) -> dict:
    graph = bpy.context.evaluated_depsgraph_get()
    parts = defaultdict(list)
    rig = {}
    drives = {}
    for i in range(4):
        suffix = f".{i:03}" if i else ""
        side = "left" if i < 2 else "right"
        objects = bpy.data.objects
        crank = objects[
            ("Crank_Up" if i % 2 == 0 else "Crank_Down")
            + (".001" if i >= 2 else "")
        ]
        bearing = objects["Rod bearing" + suffix]
        socket = objects["Clevis" + suffix]
        shin = objects[side + "_knee_pitch_link"]
        foot = socket.parent
        drives[crank] = (f"crank{i}", shin)
        drives[bearing] = (f"shaft{i}", shin)
        rig[f"drive{i}"] = np.array(
            [local(o, shin)[:3, 3] for o in (crank, bearing, socket)]
            + [local(socket, foot)[:3, 3]]
        )
    n = 0
    for obj in root.children_recursive:
        if obj.hide_render or obj.type not in {"MESH", "CURVE"}:
            continue
        hook = next((m for m in obj.modifiers if m.type == "HOOK"), None)
        if hook:
            rig.update(
                {f"cable{n}_{k}": v for k, v in cable(obj, hook, links).items()}
            )
            n += 1
            continue
        owner = obj
        while owner not in links and owner not in drives:
            owner = owner.parent
        if owner in drives:
            name, owner = drives[owner]
        else:
            name = f"link{links.index(owner)}"
        parts[name].append(mesh_points(obj.evaluated_get(graph), owner))
    if n != 4:
        message = "Expected four motor cables"
        raise ValueError(message)
    return rig | {k: np.vstack(v) for k, v in parts.items()}


def main(path: Path) -> None:
    root = load("k1")
    for key in root.keys():  # noqa: SIM118 - bpy ID properties
        root[key] = 0.0
    root.update_tag()
    bpy.context.view_layer.update()
    joints = driven_joints(root)
    source = (
        Path(__file__).resolve().parents[3] / "simulator/assets/k1_robot.xml"
    )
    model = ET.parse(source)  # noqa: S314 - repository MJCF
    names = [e.attrib["name"] for e in model.findall(".//worldbody//joint")][1:]
    links = [root]
    limits = []
    axes = []
    parents = []
    offsets = []
    for name in names:
        key = name.lstrip("A").lower()
        link, axis = joints[f'["{key}"]']
        stop = root.id_properties_ui(key).as_dict()
        limits.append((stop["min"], stop["max"]))
        parents.append(links.index(link.parent))
        axes.append(np.eye(3)[axis])
        offsets.append(local(link, link.parent)[:3, 3])
        links.append(link)
    path.with_suffix(".json").write_text(
        json.dumps(dict(zip(names, limits, strict=True)))
    )
    np.savez(
        path,
        names=names,
        limits=limits,
        axes=axes,
        parents=parents,
        offsets=offsets,
        **extract(root, links),
    )


if __name__ == "__main__":
    main(Path(sys.argv[1]))
