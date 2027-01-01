"""Small articulated fixtures independent of Blender and packaged meshes."""

import json
from dataclasses import replace
from pathlib import Path

import numpy as np
import pytest
import trimesh
from robocup_synth.blender.links import _graph, split
from robocup_synth.records import Robot
from robocup_synth.scene.rig import Rig, _ankle, _sleeves
from scipy.spatial.transform import Rotation
from trimesh.visual import TextureVisuals
from trimesh.visual.material import PBRMaterial


def test_joint_graph_and_local_visual(tmp_path: Path) -> None:
    scene = trimesh.Scene()
    scene.graph.update(frame_to="T2")
    link = "left_shoulder_pitch_link"
    matrix = np.eye(4)
    matrix[:3, 3] = [1, 2, 3]
    scene.graph.update(frame_to=link, frame_from="T2", matrix=matrix)
    mesh = trimesh.creation.box(extents=[1, 2, 3])
    mesh.visual = TextureVisuals(material=PBRMaterial(name="Paint"))
    scene.add_geometry(mesh, parent_node_name=link)
    path = tmp_path / "fixture.glb"
    scene.export(path)
    controls = {
        "joints": {"left_shoulder_pitch": [link, 1]},
        "limits": {"left_shoulder_pitch": [-1, 1]},
        "tracks": {},
        "cables": {},
    }
    path.with_suffix(".json").write_text(json.dumps(controls))
    split("T2", path, tmp_path)
    rig = Rig("T2", tmp_path, json.loads((tmp_path / "rig.json").read_bytes()))
    assert rig.names == ("left_shoulder_pitch_joint",)
    assert rig.owners == {link: link}
    np.testing.assert_allclose(rig.meshes[link].extents, [1, 3, 2])
    np.testing.assert_allclose(rig.meshes[link].centroid, 0, atol=1e-8)
    robot = Robot(
        "r", "T2", "", "", "", "", None, (4, 5, 6), (0, 0, 0, 1), (0.5,), ""
    )
    pose = rig.transforms(robot)[link]
    np.testing.assert_allclose(pose[:3, 3], [3, 8, 8])
    expected = Rotation.from_euler("ZXY", [np.pi, 0.13963, 0.5]).as_matrix()
    np.testing.assert_allclose(pose[:3, :3], expected, atol=1e-10)
    for angle in (np.nan, 1.01):
        with pytest.raises(ValueError, match="Joint limit"):
            rig.links(replace(robot, joints=(angle,)))


def test_k1_motor_pivots() -> None:
    scene = trimesh.Scene()
    scene.graph.update(frame_to="K1")
    matrix = np.eye(4)
    matrix[:3, 3] = [0.0056, 0.2149, 0]
    scene.graph.update(frame_to="yaw", frame_from="K1", matrix=matrix)
    controls = {
        "joints": {"head_yaw": ["yaw", 2]},
        "limits": {"head_yaw": [-1, 1]},
    }
    matrix[1, 3] += 0.002
    scene.graph.update(frame_to="yaw", frame_from="K1", matrix=matrix)
    with pytest.raises(ValueError, match="head_yaw"):
        _graph("K1", scene, controls)


def test_ankle_and_cable_connectors() -> None:
    # A translated foot rotates the crank by 30 degrees. The rod stays vertical.
    rod = {
        "pivot": [0, 0, 0],
        "bearing": [1, 0, 0],
        "socket": [1, 0, -2],
        "anchor": [1, 0, -2, 1],
        "track": [0, 0, -1],
    }
    foot = np.eye(4)
    foot[:3, 3] = [np.sqrt(3) / 2 - 1, 0, -0.5]
    crank, shaft = _ankle(rod, foot)
    np.testing.assert_allclose(
        crank[:3, :3], Rotation.from_euler("y", np.pi / 6).as_matrix()
    )
    np.testing.assert_allclose(shaft @ rod["anchor"], foot @ rod["anchor"])
    joint = [1, 0, 0, 1]
    np.testing.assert_allclose(crank @ joint, shaft @ joint)
    hook = {
        "points": [[0, 0, 0], [1, 1, 0], [2, 0, 0]],
        "weights": [1, 0, 0],
        "bind": np.eye(4),
        "bezier": True,
        "length": 0.2,
        "count": 26,
    }
    sleeves = _sleeves(hook, foot)
    np.testing.assert_allclose(sleeves[0] @ [0, 0, -0.1, 1], foot[:, 3])
    np.testing.assert_allclose(
        sleeves[-1] @ [0, 0, 0.1, 1], [2, 0, 0, 1], atol=1e-12
    )
    np.testing.assert_allclose(np.linalg.det(sleeves), 1)
    assert (
        np.max(np.linalg.norm(np.diff(sleeves[:, :3, 3], axis=0), axis=1)) < 0.2
    )
