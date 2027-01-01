import json
from dataclasses import replace

import numpy as np
import pytest
from robocup_synth.poses import build
from test_poses import sample


def test_extra_episodes_follow_static_sources() -> None:
    radii = [*build.FIELD_RADII, 0.105, 0.09]
    rows = [
        {
            "episode": i,
            "radius": radii[i // 40],
            "phase": "getting_up" if i < 120 else "kicking",
            "tick": 1190,
        }
        for i in range(200)
    ]
    rows.append({"episodes": 200})

    def ids() -> list[int]:
        groups = build.episodes(map(json.dumps, rows), radii)
        return [group[0]["episode"] for group in groups]

    assert ids() == [*range(120), *range(240, 320)]
    rows[120]["radius"] = 0.11
    with pytest.raises(ValueError, match="radius"):
        ids()
    rows[120].update(radius=0.105, phase="getting_up")
    with pytest.raises(ValueError, match="episode"):
        ids()
    rows[120].update(phase="strike", tick=1180)
    with pytest.raises(ValueError, match="episode"):
        ids()


def test_extra_radius_requires_close_impacts_in_every_split() -> None:
    poses = []
    for i in (0, 8, 9):
        for phases in build.QUOTAS.values():
            poses.append(build.decode(sample(i), next(iter(phases))))
        kick = build.decode(sample(240 + i), "strike")
        poses.append(
            replace(
                kick, ball_radius=0.105, ankle_distance=0.35, foot_speed=1.5
            )
        )
    radii = [0.105]
    build.verify(poses, radii)
    for change in (
        {"phase": "windup"},
        {"ball_radius": 0.11},
        {"ankle_distance": 0.351},
        {"foot_speed": 1.49},
        {"ball_velocity": np.zeros(3)},
    ):
        with pytest.raises(ValueError, match=r"0\.105 in test"):
            build.verify([*poses[:-1], replace(poses[-1], **change)], radii)
