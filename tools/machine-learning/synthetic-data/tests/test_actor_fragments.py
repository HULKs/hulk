"""Small actor silhouettes at the image edge and behind another player."""

import numpy as np
import pytest
from robocup_synth.camera import Camera
from robocup_synth.labels import View, _small_fragment, robots
from robocup_synth.records import Part


def frame(width: int) -> View:
    camera = Camera(width, 120, 0.01, 100, np.eye(4), np.eye(3))
    ids = np.zeros((camera.height, width), np.uint16)
    parts = {
        1: Part("back", "head", "robot", "back", "head"),
        2: Part("front", "arm", "robot", "front", "arm"),
        3: Part("bib", "jersey", "robot", "front", "trunk"),
        4: Part("ball", "", "ball", "ball", None),
    }
    rgb = np.zeros((*ids.shape, 3), np.uint8)
    return View(camera, rgb, np.ones(ids.shape), ids, parts)


def robot(view: View, box: list[int], joints: list) -> dict:
    x, y, u, v = box
    view.ids[y:v, x:u] = 1
    view.rgb[y:v, x:u] = 45
    return {
        "class_name": "Robot",
        "id": "back",
        "visible_pixels": (u - x) * (v - y),
        "visible_bbox": box,
        "bbox": box,
        "keypoints": joints + [[0, 0, 0]] * (18 - len(joints)),
    }


@pytest.mark.parametrize("width, thickness", [(544, 7), (1280, 15)])
def test_border_strip_parallel_to_edge(width: int, thickness: int) -> None:
    view = frame(width)
    joints = [[2, 20, 2], [3, 35, 2]]
    entry = robot(view, [0, 10, thickness, 70], joints)
    assert _small_fragment(view, entry)
    entry["keypoints"][14] = [4, 45, 2]
    assert not _small_fragment(view, entry)
    horizontal = robot(view, [20, 0, 80, thickness], [[30, 2, 2]])
    assert _small_fragment(view, horizontal)
    # A limb extending into the frame has a different silhouette.
    limb = robot(view, [0, 80, 60, 80 + thickness], [[30, 82, 2]])
    assert not _small_fragment(view, limb)


def test_tiny_rear_player_needs_independent_outline() -> None:
    view = frame(1280)
    joints = [[45, y, 2] for y in range(10, 22, 2)]
    joints += [[45, y, 1] for y in range(30, 70, 5)]
    entry = robot(view, [40, 10, 52, 26], joints)
    assert not _small_fragment(view, entry)
    view.ids[26:50, 40:52] = 2
    assert not _small_fragment(view, entry)
    view.ids[50:70, 40:52] = 3
    assert _small_fragment(view, entry)
    entry["keypoints"][14] = [55, 75, 1]
    robots.include_feet(entry)
    assert _small_fragment(view, entry)
    entry["keypoints"][9][2] = 2
    assert not _small_fragment(view, entry)
    entry["keypoints"][9][2] = 1
    view.rgb[view.ids == 1] = 120
    assert not _small_fragment(view, entry)


def test_ball_sliver_at_jersey() -> None:
    view = frame(544)
    entry = {
        "id": "ball",
        "class_name": "Ball",
        "projected_bbox": [20, 20, 32, 32],
        "visible_pixels": 32,
        "visible_bbox": [20, 22, 24, 30],
        "truncated": False,
    }
    view.ids[22:30, 20:24] = 4
    assert not _small_fragment(view, entry)
    view.ids[20:32, 24:32] = 3
    assert _small_fragment(view, entry)
    assert not _small_fragment(view, dict(entry, truncated=True))
    # Preserve a wider arc and a small distant disc.
    arc = dict(entry, visible_bbox=[20, 22, 27, 30], visible_pixels=34)
    assert not _small_fragment(view, arc)
    disc = dict(
        entry,
        projected_bbox=[20, 22, 24, 26],
        visible_bbox=[20, 22, 24, 26],
        visible_pixels=12,
    )
    assert not _small_fragment(view, disc)
