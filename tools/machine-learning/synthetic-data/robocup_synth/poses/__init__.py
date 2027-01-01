"""Checked K1 poses for placement. Lengths in metres, angles in radians."""

import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np
from scipy.cluster.hierarchy import DisjointSet

from .. import PROJECT
from ..records import SPLITS
from ..storage import digest

DATA = PROJECT / "poses"


@dataclass(frozen=True, slots=True)
class Pose:
    episode: int
    split: str
    family: str
    phase: str
    time: float
    root: np.ndarray
    joints: np.ndarray
    velocity: np.ndarray
    rates: np.ndarray
    support: int
    ball_radius: float = 0.0
    ball_position: np.ndarray | None = None
    ball_velocity: np.ndarray | None = None
    ankle_distance: float = 0.0
    foot_speed: float = 0.0


@dataclass(frozen=True, slots=True)
class Catalog:
    """The row index identifies a pose within this digest."""

    digest: str
    joints: tuple[str, ...]
    poses: tuple[Pose, ...]


def motion_key(joints: np.ndarray) -> bytes:
    """Canonical K1 joint angles in centiradians, including the reflection."""
    angles = np.rint(joints.astype(float) * 100).astype("<i2")
    body = angles[-20:]
    # Swap the four arm and six leg motors and reverse roll and yaw.
    mirror = body[[4, 5, 6, 7, 0, 1, 2, 3, *range(14, 20), *range(8, 14)]]
    mirror[[1, 3, 5, 7, 9, 10, 13, 15, 16, 19]] *= -1
    if len(angles) == 22:
        mirror = np.r_[-angles[0], angles[1], mirror]
    return min(angles.tobytes(), mirror.tobytes())


def _splits(arrays: dict[str, np.ndarray]) -> dict[int, str]:
    """Keep entire episodes together, including transitive motion matches."""
    episodes = arrays["episode"].tolist()
    groups = DisjointSet(episodes)
    first = {}
    for episode, angles in zip(episodes, arrays["joints"], strict=True):
        other = first.setdefault(motion_key(angles), episode)
        groups.merge(episode, other)
    original = dict(zip(episodes, arrays["split"], strict=True))
    return {
        episode: SPLITS[original[min(group)]]
        for group in groups.subsets()
        for episode in group
    }


def read_catalog(directory: Path = DATA) -> Catalog:
    record = json.loads((directory / "catalog.json").read_bytes())
    path = directory / "catalog.npz"
    key = digest(path)
    if key != record["sha256"]:
        message = "Unexpected K1 pose catalog digest"
        raise ValueError(message)
    with np.load(path, allow_pickle=False) as data:
        arrays = {name: data[name] for name in data.files}
    for array in arrays.values():
        array.flags.writeable = False
    splits = _splits(arrays)
    poses = []
    for i, episode in enumerate(arrays["episode"]):
        radius = float(arrays["ball_radius"][i])
        poses.append(
            Pose(
                int(episode),
                splits[int(episode)],
                record["families"][arrays["family"][i]],
                record["phases"][arrays["phase"][i]],
                float(arrays["time"][i]),
                arrays["root"][i],
                arrays["joints"][i],
                arrays["velocity"][i],
                arrays["rates"][i],
                int(arrays["support"][i]),
                radius,
                arrays["ball_position"][i] if radius else None,
                arrays["ball_velocity"][i] if radius else None,
                float(arrays["ankle_distance"][i]),
                float(arrays["foot_speed"][i]),
            )
        )
    return Catalog(key, tuple(record["joints"]), tuple(poses))
