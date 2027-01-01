import numpy as np
import pytest
from robocup_synth.records import CameraPose
from robocup_synth.scene.observer import camera


def test_left_eye_modes() -> None:
    pose = CameraPose((2, 3, 1), (0.5, 0.5, 0.5, 0.5), 1, 0)
    # The small mode turns the lens to the stereo pair. The large one keeps
    # the lens direction and uses the wide undistorted projection.
    low = (0.029213820, -0.000168736, 0.999573171)
    for width, height, focal, centre, ray in (
        (544, 448, 215.928810, (251.582469, 235.645745), low),
        (1280, 1088, 491.77, (625.20, 531.84), (0, 0, 1)),
    ):
        view = camera(pose, width, height)
        np.testing.assert_allclose(np.diag(view.intrinsics), [focal, focal, 1])
        np.testing.assert_allclose(view.pos, pose.position)
        # One metre along raw Z, which is field X after the cyclic turn.
        pixel, depth = view.project(np.array([3, 3, 1]))
        assert depth == pytest.approx(ray[2])
        offset = np.array(ray[:2]) * focal / depth
        np.testing.assert_allclose(pixel, np.add(centre, offset), atol=1e-6)


def test_wide_view_samples_only_valid_native_pixels() -> None:
    import json

    import cv2
    from robocup_synth.poses import DATA

    pose = CameraPose((0, 0, 0), (1, 0, 0, 0), 0, 0)
    view = camera(pose, 1280, 1088)
    native = json.loads((DATA / "x5.json").read_bytes())["native"]
    projection = view.intrinsics.copy()
    projection[:2, 2] -= 0.5
    x, y = cv2.initUndistortRectifyMap(
        np.reshape(native["left_k"], (3, 3)),
        np.array(native["left_d"]),
        np.eye(3),
        projection,
        (view.width, view.height),
        cv2.CV_32FC1,
    )
    # The first two rows and columns can be blank.
    assert 2 <= x.min() < x.max() <= view.width - 1
    assert 2 <= y.min() < y.max() <= view.height - 1
