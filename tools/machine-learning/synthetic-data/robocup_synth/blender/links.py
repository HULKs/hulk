"""Provision rigid parts from the converter's exact material records."""

import json
import math
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path

import numpy as np
import trimesh
from scipy.spatial import KDTree
from scipy.spatial.transform import Rotation

from .. import PROJECT, gltf

Z_UP = np.array(
    [[1, 0, 0, 0], [0, 0, -1, 0], [0, 1, 0, 0], [0, 0, 0, 1]], float
)
CATALOG = PROJECT / "poses/catalog.json"
K1_MODEL = PROJECT.parents[1] / "simulator/assets/k1_robot.xml"
HAND_TIP = 0.203


def _k1_links() -> dict[str, ET.Element]:
    # The simulator stores exact pivots. A rounded GLB offset can change
    # a cable's tangent, particularly close to a connector.
    model = ET.parse(K1_MODEL)  # noqa: S314 - repository MJCF
    return {
        joint.attrib["name"].lstrip("A").lower(): body
        for body in model.findall(".//worldbody//body")
        if (joint := body.find("joint")) is not None
    }


def _mount(kind: str, joint: str) -> np.ndarray:
    """Fixed cant of the Booster joint housings, independent of saved pose."""
    if kind == "T1" and joint.endswith("shoulder_pitch"):
        return Rotation.from_euler("y", 0.00088113).as_matrix()
    if kind == "T2":
        side, _, part = joint.partition("_")
        angle = {
            "shoulder_pitch": 0.13963,
            "shoulder_roll": -0.13963,
            "hip_pitch": -0.2618,
            "hip_roll": 0.2618,
        }.get(part, 0)
        return Rotation.from_euler(
            "x", angle if side == "left" else -angle
        ).as_matrix()
    return np.eye(3)


def _graph(
    kind: str, scene: trimesh.Scene, controls: dict
) -> tuple[dict, dict]:
    k1 = kind == "K1"
    links = {kind: "Trunk" if k1 else "trunk"}
    names = (
        json.loads(CATALOG.read_bytes())["joints"]
        if k1
        else [key + "_joint" for key in controls["joints"]]
    )
    keys = [
        name.lstrip("A").lower() if k1 else name.removesuffix("_joint")
        for name in names
    ]
    bodies = _k1_links() if k1 else {}
    joints = []
    for key in keys:
        node, axis = controls["joints"][key]
        parent = scene.graph.transforms.parents[node]
        links[node] = bodies[key].attrib["name"] if k1 else node
        origin = np.eye(4)
        origin[:3, 3] = (Z_UP @ scene.graph.get(node, parent)[0])[:3, 3]
        if k1:
            xyz = bodies[key].get("pos", "0 0 0")
            pivot = np.fromstring(xyz, sep=" ")
            if not np.allclose(pivot, origin[:3, 3], atol=1e-6, rtol=0):
                raise ValueError(key)
            origin[:3, 3] = pivot
        origin[:3, :3] = _mount(kind, key)
        joints.append(
            {
                "link": links[node],
                "parent": links[parent],
                "origin": origin.tolist(),
                "axis": axis,
                "limits": controls["limits"][key],
            }
        )
    return {
        "names": names,
        "joints": joints,
        "owners": {},
        "files": {},
        "rods": [],
        "cables": [],
    }, links


def _drives(
    kind: str, scene: trimesh.Scene, controls: dict, links: dict, data: dict
) -> dict:
    def local(node: str, parent: str) -> np.ndarray:
        return Z_UP @ scene.graph.get(node, parent)[0] @ Z_UP.T

    driven = {}
    for i in range(len(controls["tracks"])):
        side = "left" if i < 2 else "right"
        suffix = f".{i:03}" if i else ""
        tag = (".001" if i >= 2 else "") if kind == "K1" else "_" + side.title()
        crank = ("Crank_Down" if i % 2 else "Crank_Up") + tag
        rod = (
            "Rod bearing" + suffix
            if kind == "K1"
            else ("Link_Short" if i % 2 else "Link_Long") + tag
        )
        socket = ("Clevis" if kind == "K1" else "Rod end") + suffix
        knee, foot = side + "_knee_pitch_link", side + "_ankle_roll_link"
        driven[crank], driven[rod] = f"crank_{i}", f"rod_{i}"
        joint = local(crank, knee)
        data["rods"].append(
            {
                "parent": links[knee],
                "target": links[foot],
                "pivot": joint[:3, 3].tolist(),
                "track": (joint[:3, :3] @ controls["tracks"][rod]).tolist(),
                "bearing": local(rod, knee)[:3, 3].tolist(),
                "socket": local(socket, knee)[:3, 3].tolist(),
                "anchor": local(socket, foot)[:, 3].tolist(),
            }
        )
    for i, (name, hook) in enumerate(controls["cables"].items()):
        parent, target = hook["parent"], hook["target"]
        length = np.linalg.norm(np.diff(hook["points"], axis=0), axis=1).sum()
        # Overlap by at least a third to hide seams on tight bends.
        sleeve = 4 * hook["radius"]
        hook.update(
            parent=links[parent],
            target=links[target],
            bind=np.linalg.inv(local(target, parent)).tolist(),
            length=sleeve,
            count=math.ceil(1.6 * length / sleeve),
        )
        driven[name] = f"loom_{i}"
        data["cables"].append(hook)
    return driven


def _finish(mesh: trimesh.Trimesh, link: str) -> None:
    normals = mesh.vertex_normals.copy()
    missing = np.linalg.norm(normals, axis=1) < 1e-6
    if missing.any():
        # Boolean cuts can leave zero normals. Stay on this same finish.
        nearest = KDTree(mesh.vertices[~missing]).query(mesh.vertices[missing])[
            1
        ]
        normals[missing] = normals[~missing][nearest]
    if link == "Trunk" and np.allclose(
        mesh.bounds[:, 2], [-0.1095, -0.0065], atol=2e-6
    ):
        # Extend the straight hip collar to the 22-motor pivot.
        z = mesh.vertices[:, 2]
        z[z < -0.00651] -= 0.015
    mesh.vertex_normals = normals


def split(kind: str, source: Path, folder: Path) -> None:
    """Bake rigid transforms without round-tripping any material via Trimesh."""
    scene, parts = gltf.load(source)
    controls = json.loads(source.with_suffix(".json").read_bytes())
    data, links = _graph(kind, scene, controls)
    driven = _drives(kind, scene, controls, links, data)
    groups = defaultdict(list)
    for node in scene.graph.nodes_geometry:
        parent, drive = node, None
        while parent not in links:
            drive = drive or driven.get(parent)
            parent = scene.graph.transforms.parents[parent]
        owner = links[parent]
        matrix, key = scene.graph.get(node, parent)
        part = parts[str(key)]
        mesh = part.mesh.copy()
        transform = Z_UP @ matrix
        if (
            owner.endswith("_hand_link")
            and part.material["name"] == "Elastomer"
        ):
            owner = owner.replace("_link", "_end_ball")
            transform[1, 3] -= (
                HAND_TIP if owner.startswith("left") else -HAND_TIP
            )
        target = drive or owner
        if target.startswith("loom_"):
            hook = data["cables"][int(target.split("_")[1])]
            mesh = trimesh.creation.capsule(
                radius=hook["radius"], height=hook["length"], count=[8, 12]
            )
            mesh.apply_translation(-mesh.bounds.mean(axis=0))
            item = gltf.Primitive(
                mesh, part.material, mesh.vertices[:, :2] / 0.032
            )
        else:
            mesh.apply_transform(transform)
            _finish(mesh, owner)
            tangent = part.tangent
            if tangent is not None:
                tangent = tangent.copy()
                tangent[:, :3] = tangent[:, :3] @ transform[:3, :3].T
                tangent[:, :3] /= np.linalg.norm(
                    tangent[:, :3], axis=1, keepdims=True
                )
            item = gltf.Primitive(mesh, part.material, part.uv, tangent)
        groups[target].append(item)
        data["owners"][target] = owner

    for target, items in groups.items():
        filename = f"{target}.glb"
        gltf.write(folder / filename, items)
        if target.startswith("loom_"):
            hook = data["cables"][int(target.split("_")[1])]
            owner = data["owners"].pop(target)
            for j in range(hook["count"]):
                name = f"{target}_{j}"
                data["owners"][name] = owner
                data["files"][name] = filename
        else:
            data["files"][target] = filename
    (folder / "rig.json").write_text(json.dumps(data))
