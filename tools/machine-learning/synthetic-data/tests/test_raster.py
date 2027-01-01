"""Sharp depth at output pixel centres and strict part ordering."""

import os
from contextlib import nullcontext
from dataclasses import replace
from unittest.mock import Mock

import cv2
import numpy as np
import pytest
from robocup_synth.camera import Camera
from robocup_synth.fields import FIELDS
from robocup_synth.prepared import Instance, Layout, PreparedScene
from robocup_synth.records import VIEWS, Part
from robocup_synth.render import calibration, image, raster

software = pytest.mark.skipif(
    os.getenv("LIBGL_ALWAYS_SOFTWARE") != "true"
    or "mesa" not in os.getenv("__EGL_VENDOR_LIBRARY_FILENAMES", ""),
    reason="Requires explicitly selected software Mesa EGL",
)


def test_clip_planes_and_optical_pixel_centres() -> None:
    cam = Camera(
        32,
        16,
        0.25,
        8,
        np.eye(4),
        np.array([[12, 0, 16], [0, 12, 8], [0, 0, 1]]),
    )
    pixels = np.array([[0.5, 0.5], [31.5, 15.5], [10.5, 9.5]])
    points = cam.rays(pixels) * np.array([[cam.near], [cam.far], [1]])
    clip = np.column_stack([points, np.ones(3)]) @ raster._projection(cam).T
    x, y, z = (clip[:, :3] / clip[:, 3:]).T
    np.testing.assert_allclose(16 * (1 + x), pixels[:, 0])
    np.testing.assert_allclose(8 * (1 - y), pixels[:, 1])
    np.testing.assert_allclose(z[:2], [-1, 1], atol=1e-6)


@software
def test_sparse_depth_and_ownership(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GLCONTEXT_DEVICE_INDEX", "0")
    triangle = np.array(
        [[[-2, -2, 0], [0, 2, 0], [2, -2, 0]]], dtype=np.float32
    )
    parts = tuple(
        Instance(Part(name, "", kind, None, None), None, mesh)
        for name, kind, mesh in [
            ("nets", "net", 0),
            ("markings", "paint", 0),
            ("jersey", "robot", 1),
            ("observer/arm", "own_body", 1),
            ("blade", "ground", 0),
        ]
    )
    poses = np.tile(np.eye(4), (4, len(parts), 1, 1))
    poses[:, :, 2, 3] = [2, 2, 1, 0.05, 0.01]
    active = np.ones((4, len(parts)), bool)
    active[:2, 3] = False
    active[1, 0] = False
    active[3] = False
    scene = PreparedScene(
        Layout((), FIELDS["small"], parts),
        poses,
        active,
        (triangle, triangle[:, ::-1]),
    )
    camera = Camera(
        8, 4, 0.03, 20, np.eye(4), np.array([[6, 0, 4], [0, 6, 2], [0, 0, 1]])
    )
    x, y = np.meshgrid(np.arange(8), np.arange(3, -1, -1))
    texels = np.stack([x, y], axis=-1).astype("i4")
    monkeypatch.setattr(raster, "_samples", lambda cam: (cam, texels))
    with raster.batch(scene) as batch:
        for i, (expected, z) in enumerate([(1, 2), (2, 2), (4, 0.05), (0, 20)]):
            depth, ids, surfaces = batch.draw(i, camera)
            assert surfaces is None
            assert ids[2, 4] == expected
            assert depth[2, 4] == pytest.approx(z, rel=1e-4)
            assert depth.flags.owndata and ids.flags.owndata
            if i == 0:
                assert ids[0, 0] == 1 and ids[-1, 0] == 0

        # A visible stadium floor can occupy the last depth bin. Its
        # reconstructed Z must still pass the image writer's far-plane check.
        camera = replace(camera, far=100)
        poses[0, :2, :3, :3] *= 100
        for z in (99.9, 99.99):
            poses[0, :2, 2, 3] = z
            depth, ids, surfaces = batch.draw(0, camera)
            if z == 99.9:
                assert ids[2, 4] == 1
            assert np.all(depth[ids != 0] <= camera.far)


@software
def test_sphere_picks_against_mesh_depth(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Analytic hits and green discs in both padded native buffers."""
    monkeypatch.setenv("GLCONTEXT_DEVICE_INDEX", "0")
    views = calibration.cameras()
    native = tuple(
        image.render_camera(camera, scale)
        for camera, (_, _, scale) in zip(views, VIEWS, strict=True)
    )
    centers = calibration._targets(views[0]).transforms[0, :, :3, 3]
    radius = calibration.RADIUS

    def render(i: int) -> np.ndarray:
        camera = native[i]
        rgb = np.zeros((camera.height, camera.width, 3), np.uint8)
        for point in centers:
            pixel, z = camera.project(point)
            r = round(radius * camera.intrinsics[1, 1] / z)
            cv2.circle(rgb, tuple(pixel.astype(int)), r, (0, 255, 0), -1)
        return rgb

    def pick(i: int, x: int, y: int) -> tuple[int, np.ndarray]:
        camera = native[i]
        ray = camera.rays(np.array([x + 0.5, y + 0.5]))
        ray = ray @ camera.world_to_camera[:3, :3]
        for label, point in enumerate(centers, 1):
            delta = camera.pos - point
            roots = np.roots(
                [ray @ ray, 2 * ray @ delta, delta @ delta - radius**2]
            )
            if np.isrealobj(roots):
                return label, camera.pos + ray * roots.min()
        pytest.fail("No sphere on pick ray")

    runtime = Mock()
    scene = Mock(render=render, pick=pick)

    runtime.load.return_value = nullcontext(scene)
    calibration.verify(runtime, views, native)
