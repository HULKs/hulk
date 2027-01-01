"""Create the release catalog from a complete, serial K1 simulation."""

import json
import platform
import sys
from collections import Counter, defaultdict
from collections.abc import Iterable, Iterator
from dataclasses import replace
from itertools import groupby
from pathlib import Path

import numpy as np
import scipy
from scipy.spatial import KDTree
from scipy.spatial.transform import Rotation

from ..fields import FIELDS
from ..storage import digest
from . import DATA, SPLITS, Pose
from .visual import Rig, transform

# At most one sample from each subinterval. Avoid overweighting motions
# just because their policy spends longer in a particular phase.
QUOTAS = {
    "standing": {"steady": 1},
    "walking": {"start": 7, "cruise": 7, "stop": 6},
    "kicking": {"windup": 7, "strike": 2, "follow_through": 7, "recovery": 8},
    "falling": {"falling": 18},
    "getting_up": {"getting_up": 20},
    "lying": {"lying": 1},
    "random": {"random": 20},
}
FAMILY = {
    phase: family for family, phases in QUOTAS.items() for phase in phases
}
SUPPORT = {None: 0, "Left": 1, "Right": 2, "Both": 3}
TICK_SECONDS = 0.002
JOINT_Q = slice(7, 29)
JOINT_V = slice(6, 28)
BALL_Q = slice(29, 32)
BALL_V = slice(28, 31)
FIELD_RADII = [field.ball_radius for field in FIELDS.values()]
EPISODES_PER_RADIUS = 40  # Ten initializations at each of four frictions.
STATIC_EPISODES = 120


def split(episode: int) -> str:
    # Each batch of ten shares a radius and friction coefficient.
    return SPLITS[max(0, episode % 10 - 7)]


def remove_yaw(body: np.ndarray) -> np.ndarray:
    yaw = np.arctan2(body[1, 0], body[0, 0])
    return Rotation.from_euler("z", -yaw).as_matrix()


def decode(row: dict, phase: str) -> Pose:
    q = np.asarray(row["q"], dtype=float)
    v = np.asarray(row["v"], dtype=float)
    if (
        q.shape != (36,)
        or v.shape != (34,)
        or not np.isfinite(q).all()
        or not np.isfinite(v).all()
        or abs(np.linalg.norm(q[3:7]) - 1) > 1e-6
    ):
        message = "Invalid K1 sample"
        raise ValueError(message)
    body = Rotation.from_quat(q[3:7], scalar_first=True).as_matrix()
    local = remove_yaw(body)
    root = np.eye(4)
    root[:3, :3] = local @ body
    root[2, 3] = q[2]
    # Free joint angular velocity is already body-local.
    velocity = np.r_[local @ v[:3], v[3:6]]
    family = FAMILY[phase]
    kick = family == "kicking"
    return Pose(
        row["episode"],
        split(row["episode"]),
        family,
        phase,
        row["tick"] * TICK_SECONDS,
        root,
        q[JOINT_Q],
        velocity,
        v[JOINT_V],
        SUPPORT[row["support"]],
        row["radius"] if kick else 0.0,
        local @ (q[BALL_Q] - [q[0], q[1], 0]) if kick else None,
        local @ v[BALL_V] if kick else None,
    )


def kick_motion(rig: Rig, frames: np.ndarray, pose: Pose) -> Pose:
    """Speed of the foot centre on the side nearest the ball."""
    if pose.ball_position is None:
        return pose
    distances = np.linalg.norm(
        frames[rig.feet, :3, 3] - pose.ball_position, axis=1
    )
    link = rig.feet[distances.argmin()]
    points = rig.hulls[link]
    centre = transform(
        frames[link], (points.min(axis=0) + points.max(axis=0)) / 2
    )
    velocity = pose.velocity[:3] + np.cross(
        pose.root[:3, :3] @ pose.velocity[3:], centre - pose.root[:3, 3]
    )
    while link:
        axis = frames[link, :3, :3] @ rig.axes[link - 1]
        velocity += pose.rates[link - 1] * np.cross(
            axis, centre - frames[link, :3, 3]
        )
        link = rig.parents[link - 1]
    return replace(
        pose,
        ankle_distance=float(distances.min()),
        foot_speed=float(np.linalg.norm(velocity)),
    )


def phases(rows: list[dict]) -> dict[str, list[Pose]]:
    # Require actual foot contact. Select the most energetic contact if
    # a dribble preceded the strike, preserving individual 2 ms samples.
    contacts = [r for r in rows if r["phase"] == "strike"]
    impact = (
        max(contacts, key=lambda r: np.linalg.norm(r["v"][BALL_V]))["tick"]
        if contacts
        else None
    )
    recovered = rows[-1]["q"][2] > 0.47
    groups = defaultdict(list)
    for row in rows:
        phase = row["phase"]
        if phase in {"kicking", "strike"}:
            if impact is None:
                continue
            elapsed = (row["tick"] - impact) * TICK_SECONDS
            if phase == "strike" and abs(elapsed) <= 0.04:
                phase = "strike"
            elif elapsed < 0:
                phase = "windup"
            elif elapsed < 0.2:
                phase = "follow_through"
            else:
                phase = "recovery"
        pose = decode(row, phase)
        if phase == "falling":
            # Require visible loss of balance and ongoing descent or rotation.
            moving = (
                pose.velocity[2] < -0.15
                or np.linalg.norm(pose.velocity[3:]) > 1.0
            )
            if (
                not moving
                or pose.root[2, 2] > np.cos(np.deg2rad(35))
                or pose.root[2, 3] > 0.41
            ):
                continue
        # Exclude resting on the ground before the policy starts rising.
        resting_low = pose.root[2, 3] < 0.15 and abs(pose.velocity[2]) < 0.1
        if phase == "getting_up" and (not recovered or resting_low):
            continue
        groups[phase].append(pose)
    return groups


def select(rig: Rig, rows: list[dict]) -> list[Pose]:
    accepted = []
    for phase, group in phases(rows).items():
        quota = QUOTAS[FAMILY[phase]][phase]
        if phase == "falling":
            # Valid frames cluster around impacts. Spread the samples over
            # the valid interval, even when much of the landing is clipped.
            valid = [
                p
                for p in group
                if rig.admit(p.root, p.joints, static=False) is not None
            ]
            indices = np.linspace(
                0, len(valid) - 1, min(len(valid), quota), dtype=int
            )
            accepted.extend(valid[i] for i in indices)
            continue
        for indices in np.array_split(
            np.arange(len(group)), min(quota, len(group))
        ):
            for i in sorted(indices, key=lambda i: abs(i - indices.mean())):
                pose = group[i]
                frames = rig.admit(pose.root, pose.joints, static=False)
                if frames is not None:
                    accepted.append(kick_motion(rig, frames, pose))
                    break
    return accepted


def static_poses(rig: Rig, rng: np.random.Generator, first: int) -> list[Pose]:
    result = []
    for i in range(STATIC_EPISODES):
        episode = first + i
        for kind in ("lying", "random"):
            count = 0
            for _ in range(200):
                if kind == "random":
                    joints = rng.uniform(*rig.limits.T)
                    rotation = Rotation.random(random_state=rng).as_matrix()
                else:
                    # Face up, face down and both flanks, with relaxed limbs.
                    direction = (i + i // 10) % 4
                    joints = resting(rig, rng)
                    if direction < 2:
                        # Tuck the lower arm and leg against the body.
                        side, sign = (
                            ("Right", -1) if direction == 0 else ("Left", 1)
                        )
                        joints[rig.names.index(side + "_Shoulder_Roll")] = (
                            -sign * rng.uniform(1.48, 1.60)
                        )
                        joints[rig.names.index(side + "_Hip_Roll")] = (
                            sign * rng.uniform(-0.05, 0.08)
                        )
                    rotation = rig.lying_rotation(joints, direction)
                    if abs(rotation[2, 2]) > np.sin(np.deg2rad(22)):
                        continue
                root = np.eye(4)
                root[:3, :3] = remove_yaw(rotation) @ rotation
                frames = rig.admit(root, joints, static=True)
                if frames is None or (
                    kind == "lying" and frames[0, 2, 3] > 0.21
                ):
                    continue
                result.append(
                    Pose(
                        episode,
                        split(episode),
                        kind,
                        kind,
                        0.0,
                        frames[0],
                        joints,
                        np.zeros(6),
                        np.zeros(22),
                        0,
                    )
                )
                count += 1
                if count == QUOTAS[kind][kind]:
                    break
    return result


def resting(rig: Rig, rng: np.random.Generator) -> np.ndarray:
    values = {
        "AAHead_yaw": rng.uniform(-0.9, 0.9),
        "Head_pitch": rng.uniform(-0.25, 0.25),
    }
    for side, sign in (("Left", 1), ("Right", -1)):
        knee = rng.uniform(0.04, 0.9)
        values.update(
            {
                f"A{side}_Shoulder_Pitch": rng.uniform(-1.3, 1.1),
                f"{side}_Shoulder_Roll": sign * rng.uniform(-1.4, -0.5),
                f"{side}_Elbow_Pitch": rng.uniform(-0.6, 0.6),
                f"{side}_Elbow_Yaw": sign * rng.uniform(-1.2, -0.1),
                f"{side}_Hip_Pitch": -knee / 2 + rng.uniform(-0.2, 0.2),
                f"{side}_Hip_Roll": sign * rng.uniform(0.0, 0.35),
                f"{side}_Hip_Yaw": rng.uniform(-0.3, 0.3),
                f"{side}_Knee_Pitch": knee,
                f"{side}_Ankle_Pitch": rng.uniform(-0.5, 0.1),
                f"{side}_Ankle_Roll": rng.uniform(-0.2, 0.2),
            }
        )
    return np.array([values[k] for k in rig.names])


def distinct(poses: list[Pose]) -> list[Pose]:
    # Compare every family, radius and episode together, independent of
    # the trunk orientation. Strictly stronger than cross-split exclusion.
    tree = KDTree(np.stack([pose.joints for pose in poses]))
    pairs = tree.query_pairs(0.005, p=np.inf, output_type="ndarray")
    drop = set(pairs[:, 1])
    return [pose for i, pose in enumerate(poses) if i not in drop]


def verify(poses: list[Pose], radii: list[float]) -> None:
    for s in SPLITS:
        pool = [p for p in poses if p.split == s]
        for family in QUOTAS:
            if not any(p.family == family for p in pool):
                message = f"No {family} poses for {s}"
                raise ValueError(message)
        for radius in radii:
            near = [
                p
                for p in pool
                if p.ball_radius == radius and p.ankle_distance <= 0.35
            ]
            if not (
                any(p.phase == "strike" for p in near)
                and any(p.foot_speed >= 1.5 for p in near)
                and any(
                    p.ball_velocity is not None
                    and np.linalg.norm(p.ball_velocity) >= 1
                    for p in near
                )
            ):
                message = f"Missing close kick coverage for {radius} in {s}"
                raise ValueError(message)


def write_catalog(folder: Path, header: dict, poses: list[Pose]) -> None:
    labels = {"split": SPLITS, "family": tuple(QUOTAS), "phase": tuple(FAMILY)}
    arrays = {}
    for key, names in labels.items():
        arrays[key] = np.array(
            [names.index(getattr(p, key)) for p in poses], np.uint8
        )
    for key in (
        "episode",
        "time",
        "root",
        "joints",
        "velocity",
        "rates",
        "support",
        "ball_radius",
        "ankle_distance",
        "foot_speed",
    ):
        arrays[key] = np.array([getattr(p, key) for p in poses])
    for key in ("ball_position", "ball_velocity"):
        arrays[key] = np.array(
            [getattr(p, key) if p.ball_radius else np.zeros(3) for p in poses]
        )
    path = folder / "catalog.npz"
    np.savez_compressed(path, allow_pickle=False, **arrays)
    record = {
        **header,
        "sha256": digest(path),
        "versions": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "scipy": scipy.__version__,
        },
        "families": list(QUOTAS),
        "phases": list(FAMILY),
        "splits": SPLITS,
        "counts": {
            s: Counter(p.family for p in poses if p.split == s) for s in SPLITS
        },
    }
    (folder / "catalog.json").write_text(json.dumps(record, indent=2) + "\n")


def episodes(stream: Iterable[str], radii: list[float]) -> Iterator[list[dict]]:
    if radii[: len(FIELD_RADII)] != FIELD_RADII:
        message = "Expected the procedural field radii first"
        raise ValueError(message)
    groups = groupby(map(json.loads, stream), key=lambda r: r.get("episode"))
    count = 0
    for index, radius in enumerate(radii):
        for _ in range(EPISODES_PER_RADIUS):
            episode, group = next(groups, (None, ()))
            rows = list(group)
            if episode != count or any(r["radius"] != radius for r in rows):
                message = f"Expected episode {count} at radius {radius}"
                raise ValueError(message)
            if index < len(FIELD_RADII):
                complete = rows[-1]["phase"] == "getting_up"
            else:
                # Scheduled kicks end at 2.38 s. Contact can add later ticks.
                complete = rows[-1]["tick"] >= 1190 and all(
                    r["phase"] in {"kicking", "strike"} for r in rows
                )
                # Leave the static episode IDs and split assignment intact.
                for row in rows:
                    row["episode"] += STATIC_EPISODES
            if not complete:
                message = f"Truncated or invalid episode {episode}"
                raise ValueError(message)
            yield rows
            count += 1
    if [r for _, group in groups for r in group] != [{"episodes": count}]:
        message = "Incomplete simulation"
        raise ValueError(message)


def build(rig_path: Path, raw: Path, output: Path) -> None:
    rig = Rig(rig_path)
    poses = []
    with raw.open() as stream:
        header = json.loads(next(stream))
        if tuple(header["joints"]) != rig.names:
            message = "K1 joint order differs from visual rig"
            raise ValueError(message)
        radii = header["radii"]
        first_static = len(FIELD_RADII) * EPISODES_PER_RADIUS
        for count, rows in enumerate(episodes(stream, radii), start=1):
            poses.extend(select(rig, rows))
            if count == first_static:
                rng = np.random.default_rng(header["seed"])
                poses.extend(static_poses(rig, rng, first_static))
    poses = distinct(poses)
    verify(poses, radii)
    write_catalog(output, header, poses)


if __name__ == "__main__":
    build(Path(sys.argv[1]), Path(sys.argv[2]), DATA)
