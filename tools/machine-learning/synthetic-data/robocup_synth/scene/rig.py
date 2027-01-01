"""Articulated Booster visuals in local metres. Every pass uses the same FK."""

import json
import math
from functools import cache
from pathlib import Path

import numpy as np
import trimesh
from scipy.spatial.transform import Rotation

from .. import blender
from ..assets import Lookup
from ..blender.links import HAND_TIP
from ..records import ROBOTS, Robot

# Local heel X, toe X and shared Z (metres). Centres of the shoe end
# profiles, 10 mm inside each mesh extremum along the sole.
SHOE_ENDS = {
    "K1": (-0.056, 0.109, -0.021),
    "T1": (-0.092, 0.113, -0.019),
    "T2": (-0.055, 0.140, -0.022),
}


def _anchors(kind: str) -> list:
    """DHRP joints followed by the right and left heel/toe pairs."""
    head = "aahead" if kind == "T1" else "head"
    zero = (0, 0, 0)
    k1 = kind == "K1"
    result = [
        ("Head_2", (0.063, 0, 0.094))
        if k1
        else (head + "_pitch_link", (0.065, 0, 0.08)),
        ("Head_1" if k1 else head + "_yaw_link", zero),
    ]
    for side, sign in (("right", -1), ("left", 1)):
        shoulder = (
            side.title() + "_Arm_2" if k1 else side + "_shoulder_roll_link"
        )
        elbow = side + ("_hand_link" if k1 else "_elbow_yaw_link")
        result.extend([(shoulder, zero), (elbow, zero)])
        result.append(
            (side + "_wrist_roll_link", zero)
            if kind == "T2"
            else (elbow, (0, sign * (0.16 if k1 else 0.19), 0))
        )
    for side in ("right", "left"):
        leg = (
            (
                side.title() + "_Hip_Roll",
                side.title() + "_Shank",
                side + "_foot_link",
            )
            if k1
            else tuple(
                side + "_" + joint + "_link"
                for joint in ("hip_roll", "knee_pitch", "ankle_roll")
            )
        )
        result.extend((link, zero) for link in leg)
    heel, toe, height = SHOE_ENDS[kind]
    for side in ("right", "left"):
        foot = side + ("_foot_link" if k1 else "_ankle_roll_link")
        result.extend((foot, (x, 0, height)) for x in (heel, toe))
    return result


def _track(axis: np.ndarray, direction: np.ndarray) -> np.ndarray:
    # Shortest swing, without extra rotation around the shaft.
    scalar = np.linalg.norm(axis) * np.linalg.norm(direction) + axis @ direction
    return Rotation.from_quat([*np.cross(axis, direction), scalar]).as_matrix()


def _ankle(rod: dict, foot: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Close the fixed-length linkage on its authored branch in shin space."""
    pivot, bearing, socket = np.array(
        [rod[k] for k in ("pivot", "bearing", "socket")]
    )
    tip = (foot @ rod["anchor"])[:3]
    arm, span, shaft = bearing - pivot, tip - pivot, socket - bearing
    # Expand |span - Ry(angle) arm|² = |shaft|², clamping at full travel.
    x, y, z = arm
    cosine, sine = x * span[0] + z * span[2], z * span[0] - x * span[2]
    reach = (arm @ arm + span @ span - shaft @ shaft) / 2 - y * span[1]
    branch = z * (socket[0] - pivot[0]) - x * (socket[2] - pivot[2])
    offset = math.acos(np.clip(reach / math.hypot(cosine, sine), -1, 1))
    angle = math.atan2(sine, cosine) - math.copysign(offset, branch)
    turn = Rotation.from_euler("y", angle).as_matrix()
    end = pivot + turn @ arm
    # Cancel the saved damped track before applying the moved one.
    track = np.asarray(rod["track"])
    swing = _track(turn @ track, tip - end) @ turn @ _track(track, shaft).T
    crank, link = np.eye(4), np.eye(4)
    crank[:3, :3], crank[:3, 3] = turn, pivot - turn @ pivot
    link[:3, :3], link[:3, 3] = swing, end - swing @ bearing
    return crank, link


def _path(hook: dict, relative: np.ndarray) -> np.ndarray:
    points = np.asarray(hook["points"])
    move = relative @ hook["bind"]
    delta = points @ move[:3, :3].T + move[:3, 3] - points
    curve = points + np.asarray(hook["weights"])[:, None] * delta
    if not hook["bezier"]:
        return curve
    # Blender AUTO handles follow the bisector with chord/2.5614 length.
    a, b, c = curve
    left, right = b - a, c - b
    l1, l2 = np.linalg.norm(left), np.linalg.norm(right)
    tangent = left / l1 + right / l2
    factor = 2.5614
    handle = tangent / (np.linalg.norm(tangent) * factor)
    t = np.linspace(0, 1, 33)
    basis = np.column_stack(
        ((1 - t) ** 3, 3 * t * (1 - t) ** 2, 3 * t * t * (1 - t), t**3)
    )
    first = basis @ np.array([a, a + left / factor, b - l1 * handle, b])
    second = basis @ np.array([b, b + l2 * handle, c - right / factor, c])
    return np.vstack((first[:-1], second))


def _sleeves(
    hook: dict, relative: np.ndarray, *, fold: bool = False
) -> np.ndarray:
    path = _path(hook, relative)
    if fold:
        # Swing the neck loop sideways about the plug chord, preserving
        # both connectors and the full cable length behind the head.
        axis = path[-1] - path[0]
        swing = Rotation.from_rotvec(math.pi / 2 * axis / np.linalg.norm(axis))
        path = path[0] + swing.apply(path - path[0])
    arc = np.r_[0, np.cumsum(np.linalg.norm(np.diff(path, axis=0), axis=1))]
    length = hook["length"]
    starts = np.linspace(0, arc[-1] - length, hook["count"])
    a, b = np.stack(
        [np.interp([starts, starts + length], arc, col) for col in path.T],
        axis=-1,
    )
    z = b - a
    z /= np.linalg.norm(z, axis=1)[:, None]
    x = np.cross(np.eye(3)[np.argmin(abs(z), axis=1)], z)
    x /= np.linalg.norm(x, axis=1)[:, None]
    frames = np.tile(np.eye(4), (len(z), 1, 1))
    frames[:, :3, :3] = np.stack([x, np.cross(z, x), z], axis=-1)
    frames[:, :3, 3] = (a + b) / 2
    # Keep both plugs seated even when a tight bend shortens the chord.
    frames[0, :3, 3] = a[0] + z[0] * length / 2
    frames[-1, :3, 3] = b[-1] - z[-1] * length / 2
    return frames


class Rig:
    def __init__(self, kind: str, folder: Path, data: dict) -> None:
        self.robot_type = kind
        self.root_link = "Trunk" if kind == "K1" else "trunk"
        self.anchors = _anchors(kind)
        self.names = tuple(data["names"])
        self.parents = {j["link"]: j["parent"] for j in data["joints"]}
        self.limits = np.array([j["limits"] for j in data["joints"]])
        self.axes = np.eye(3)[[j["axis"] for j in data["joints"]]]
        self.origins = np.array([j["origin"] for j in data["joints"]])
        self.rods = data["rods"]
        self.cables = data["cables"]
        self.owners = data["owners"]
        self.files = {k: folder / v for k, v in data["files"].items()}
        unique = {
            p: trimesh.load_mesh(p, process=False, skip_materials=True)
            for p in set(self.files.values())
        }
        self.meshes = {k: unique[p] for k, p in self.files.items()}

    def surface_links(self, index: int) -> tuple[str, ...]:
        name, offset = self.anchors[index]
        return (name,) if any(offset) else (name, self.parents[name])

    def links(self, robot: Robot) -> dict[str, np.ndarray]:
        """World transforms of rigid links only, for placement."""
        angles = np.asarray(robot.joints)
        if robot.model != self.robot_type or angles.shape != (len(self.names),):
            raise ValueError(robot.id)
        valid = (angles >= self.limits[:, 0] - 1e-7) & (
            angles <= self.limits[:, 1] + 1e-7
        )
        if not valid.all():
            message = f"Joint limit: {self.names[valid.argmin()]}"
            raise ValueError(message)
        root = np.eye(4)
        root[:3, 3] = robot.position
        root[:3, :3] = Rotation.from_quat(
            robot.rotation, scalar_first=True
        ).as_matrix()
        poses = {self.root_link: root}
        local = self.origins.copy()
        local[:, :3, :3] = (
            local[:, :3, :3]
            @ Rotation.from_rotvec(self.axes * angles[:, None]).as_matrix()
        )
        for (link, parent), matrix in zip(
            self.parents.items(), local, strict=True
        ):
            poses[link] = poses[parent] @ matrix
        if self.robot_type == "K1":
            for side, sign in (("left", 1), ("right", -1)):
                tip = np.eye(4)
                tip[1, 3] = sign * HAND_TIP
                poses[side + "_hand_end_ball"] = (
                    poses[side + "_hand_link"] @ tip
                )
        return poses

    def transforms(self, robot: Robot) -> dict[str, np.ndarray]:
        poses = self.links(robot)
        for i, rod in enumerate(self.rods):
            parent = poses[rod["parent"]]
            crank, shaft = _ankle(
                rod, np.linalg.inv(parent) @ poses[rod["target"]]
            )
            poses[f"crank_{i}"] = parent @ crank
            poses[f"rod_{i}"] = parent @ shaft
        for i, hook in enumerate(self.cables):
            parent = poses[hook["parent"]]
            local = _sleeves(
                hook,
                np.linalg.inv(parent) @ poses[hook["target"]],
                fold=robot.model == "T2"
                and robot.family == "lying"
                and parent[2, 0] > 0,
            )
            for j, matrix in enumerate(parent @ local):
                poses[f"loom_{i}_{j}"] = matrix
        return poses


@cache
def _model(name: str) -> Rig:
    folder = blender.rig(name)
    return Rig(name, folder, json.loads((folder / "rig.json").read_bytes()))


def model(name: str, lookup: Lookup) -> Rig:
    if name not in ROBOTS:
        raise ValueError(name)
    lookup(name + "-bib")
    return _model(name)
