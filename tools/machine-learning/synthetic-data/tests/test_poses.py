import json
from pathlib import Path

import numpy as np
import pytest
from robocup_synth.poses import DATA, motion_key, read_catalog
from robocup_synth.poses.build import (
    decode,
    distinct,
    phases,
    split,
    write_catalog,
)
from robocup_synth.poses.visual import Drive, Rig, collision_pairs, separated


def sample(episode: int = 8, tick: int = 500, phase: str = "strike") -> dict:
    half = 0.5**0.5
    return {
        "q": [
            4,
            3,
            0.55,
            half,
            0,
            0,
            half,
            *range(22),
            4,
            3.2,
            0.11,
            1,
            0,
            0,
            0,
        ],
        "v": [0, 2, 0, 3, 4, 5, *range(10, 32), 0, 4, 0, 0, 0, 0],
        "episode": episode,
        "tick": tick,
        "phase": phase,
        "support": "Left",
        "radius": 0.11,
    }


def test_simulator_to_catalog(tmp_path: Path) -> None:
    header = {"joints": [str(i) for i in range(22)], "seed": 42}
    poses = [decode(sample(), phase) for phase in ("strike", "cruise")]
    write_catalog(tmp_path, header, poses)
    first = read_catalog(tmp_path)
    kick, walk = first.poses
    assert kick.time == 1.0
    assert kick.support == 1
    assert kick.phase == "strike"
    assert kick.split == walk.split == "val"
    assert walk.ball_position is None and walk.ball_velocity is None
    assert kick.ball_radius == 0.11
    assert kick.ball_position is not None and kick.ball_velocity is not None
    expected = np.eye(4)
    expected[2, 3] = 0.55
    np.testing.assert_allclose(kick.root, expected, atol=1e-8)
    np.testing.assert_allclose(kick.velocity, [2, 0, 0, 3, 4, 5], atol=1e-8)
    np.testing.assert_allclose(kick.ball_position, [0.2, 0, 0.11], atol=1e-8)
    np.testing.assert_allclose(kick.ball_velocity, [4, 0, 0], atol=1e-8)
    np.testing.assert_array_equal(kick.joints, np.arange(22))
    np.testing.assert_array_equal(kick.rates, np.arange(10, 32))
    write_catalog(tmp_path, header, poses)
    assert read_catalog(tmp_path).digest == first.digest
    path = tmp_path / "catalog.npz"
    path.write_bytes(path.read_bytes() + b"changed")
    with pytest.raises(ValueError, match="digest"):
        read_catalog(tmp_path)


def test_admission_checks_every_joint_across_families() -> None:
    poses = []
    for i, phase, delta in [
        (7, "start", 0.0),
        (8, "steady", 0.0049),
        (9, "getting_up", 0.011),
    ]:
        row = sample(i)
        row["q"][28] += delta
        poses.append(decode(row, phase))
    assert [p.split for p in distinct(poses)] == ["train", "test"]
    assert split(18) == split(8) and split(29) == split(9)
    row = sample()
    row["v"][0] = np.nan
    with pytest.raises(ValueError, match="Invalid K1"):
        decode(row, "steady")


def test_contact_and_descent_gate_phases() -> None:
    miss = sample(tick=480, phase="kicking")
    assert not phases([miss])
    rows = [
        miss,
        sample(),
        sample(tick=540, phase="kicking"),
        sample(tick=660, phase="kicking"),
    ]
    assert list(phases(rows)) == [
        "windup",
        "strike",
        "follow_through",
        "recovery",
    ]
    fall = sample(phase="falling")
    fall["q"][2] = 0.25
    assert not phases([fall])
    fall["q"][3:7] = [0.5**0.5, 0.5**0.5, 0.0, 0.0]
    fall["v"][:6] = [0] * 6
    assert not phases([fall])
    fall["v"][2] = -1.0
    assert "falling" in phases([fall])


def test_hull_overlap_and_joint_housings() -> None:
    cube = np.indices((2, 2, 2)).reshape(3, -1).T.astype(float)
    assert separated(cube, cube + np.array([0.997, 0, 0]))
    assert not separated(cube, cube + np.array([0.995, 0, 0]))
    a, b = collision_pairs(np.array([0, 1, 2]))
    assert list(zip(a, b, strict=True)) == [(0, 3)]


def test_ankle_cannot_stretch_or_cross_the_floor() -> None:
    frames = np.tile(np.eye(4), (2, 1, 1))
    pivot, bearing, socket = np.array(
        [[0, 0, 0.5], [0.1, 0, 0.5], [0.1, 0, 0.1]]
    )
    drive = Drive(
        0,
        1,
        np.stack([pivot, bearing, socket, socket]),
        bearing[None],
        socket[None],
    )
    assert drive.floor(frames) == pytest.approx(0.1)
    frames[:, 2, 3] = -0.2
    assert drive.floor(frames) < 0
    frames[1, 2, 3] = -1.0
    assert drive.floor(frames) == -np.inf


def test_visual_stops_and_floor(tmp_path: Path) -> None:
    cube = np.indices((2, 2, 2)).reshape(3, -1).T.astype(float) * 0.01
    parts = {f"link{i}": cube for i in range(5)}
    names = [
        f"{side}_{joint}"
        for side in ("Left", "Right")
        for joint in ("Knee_Pitch", "Ankle_Roll")
    ]
    for i in range(4):
        parts[f"drive{i}"] = np.array(
            [[0, 0, 0.5], [0.1, 0, 0.5], [0.1, 0, 0.1], [0.1, 0, 0.1]]
        )
        parts[f"crank{i}"] = cube + np.array([0, 0, 0.5])
        parts[f"shaft{i}"] = cube + np.array([0.1, 0, 0.1])
        parts[f"cable{i}_parent"] = 0
        parts[f"cable{i}_target"] = 1
        parts[f"cable{i}_bind"] = np.eye(4)
        parts[f"cable{i}_points"] = np.array([[0.0, 0.0, 0.1]])
        parts[f"cable{i}_weights"] = np.array([0.5])
        parts[f"cable{i}_radius"] = 0.01
    path = tmp_path / "rig.npz"
    np.savez(
        path,
        names=names,
        limits=[[-1, 1]] * 4,
        axes=[[1, 0, 0]] * 4,
        parents=[0, 1, 0, 3],
        offsets=[[0, 1, 0], [0, 0, 0], [0, -1, 0], [0, 0, 0]],
        **parts,
    )
    rig = Rig(path)
    for direction in range(4):
        rotation = rig.lying_rotation(np.zeros(4), direction)
        assert abs(rotation[2, 2]) < 1e-8
    root = np.eye(4)
    root[2, 3] = -0.003
    zero = np.zeros(4)
    assert rig.admit(root, zero, static=False) is None
    root[2, 3] = 0.03
    assert rig.admit(root, zero, static=False) is None
    frames = rig.admit(root, zero, static=True)
    assert frames is not None
    assert frames[0, 2, 3] == pytest.approx(0.001)
    assert rig.admit(frames[0], zero, static=False) is not None
    assert rig.admit(frames[0], np.array([1.01, 0, 0, 0]), static=False) is None


def test_mirrored_motion_never_crosses_splits() -> None:
    from robocup_synth.poses.build import verify
    from robocup_synth.scene.observer import measurements

    poses = read_catalog().poses
    radii = json.loads((DATA / "catalog.json").read_bytes())["radii"]
    verify(list(poses), radii)
    owners = {}
    episodes = {}
    bodies = set()
    for pose in poses:
        assert episodes.setdefault(pose.episode, pose.split) == pose.split
        key = motion_key(pose.joints)
        assert owners.setdefault(key, pose.split) == pose.split
        bodies.add(motion_key(pose.joints[2:]))
    data = measurements()
    for joints, owner in zip(data["joints"], data["split"], strict=True):
        key = motion_key(joints)
        assert key not in bodies
        assert owners.setdefault(key, owner) == owner


def test_mirrored_key_swaps_limbs_and_reverses_yaw_and_roll() -> None:
    left = np.zeros(22)
    left[[0, 3, 10, 12]] = [0.2, 0.3, 0.4, 0.5]
    right = np.zeros(22)
    right[[0, 7, 16, 18]] = [-0.2, -0.3, 0.4, -0.5]
    assert motion_key(left) == motion_key(right)
    right[7] += 0.01
    assert motion_key(left) != motion_key(right)
